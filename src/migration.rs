//! Portable one-time migration from legacy UKL Display v1.x `rgb_config.json`.
//!
//! Strictly avoids hardcoded personal paths: checks only an adjacent `rgb_config.json`
//! next to the executable, an explicit `--import <path>` CLI argument, or a user-selected
//! file from the Settings UI.

use crate::config::{
    Config, HotkeyActionKind, HotkeyEntry, IndicatorConfig, IndicatorsConfig, LayoutProfile,
    LEGACY_CONFIG_FILENAME, ProfileSnapshot, UiTheme, WindowBackdrop, normalize_hex_color,
};
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub fn import_legacy_file(path: &Path) -> Result<Config> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("Failed to read legacy config {}", path.display()))?;
    import_legacy_json(raw.trim_start_matches('\u{feff}'))
}

pub fn try_auto_import_adjacent(app_dir: &Path) -> Option<Config> {
    let legacy = app_dir.join(LEGACY_CONFIG_FILENAME);
    if !legacy.is_file() {
        return None;
    }
    match import_legacy_file(&legacy) {
        Ok(cfg) => {
            crate::log_info!("migration", "Auto-imported legacy {}", legacy.display());
            Some(cfg)
        }
        Err(e) => {
            crate::log_warn!(
                "migration",
                "Failed to auto-import {}: {e}",
                legacy.display()
            );
            None
        }
    }
}

pub fn import_legacy_json(raw: &str) -> Result<Config> {
    let root: Value = serde_json::from_str(raw).context("Legacy config is not valid JSON")?;
    let obj = root
        .as_object()
        .context("Legacy config root is not a JSON object")?;

    let mut cfg = Config::default();

    if let Some(lang) = obj.get("language").and_then(Value::as_str) {
        cfg.language = lang.to_string();
    }
    if let Some(theme) = obj.get("ui_theme").and_then(Value::as_str) {
        cfg.ui_theme = match theme {
            "light" => UiTheme::Light,
            "dark" => UiTheme::Dark,
            _ => UiTheme::System,
        };
    }
    if let Some(backdrop) = obj.get("window_backdrop").and_then(Value::as_str) {
        cfg.window_backdrop = match backdrop {
            "normal" => WindowBackdrop::Normal,
            "mica" => WindowBackdrop::Mica,
            "acrylic" => WindowBackdrop::Acrylic,
            _ => WindowBackdrop::Acrylic,
        };
    }
    if let Some(autostart) = obj.get("autostart").and_then(Value::as_bool) {
        cfg.autostart = autostart;
    }
    if let Some(ns) = obj.get("night_start").and_then(Value::as_u64) {
        cfg.night_start = ns.min(23) as u8;
    }
    if let Some(ne) = obj.get("night_end").and_then(Value::as_u64) {
        cfg.night_end = ne.min(23) as u8;
    }

    if let Some(layouts) = obj.get("layouts").and_then(Value::as_object) {
        let parsed = parse_layouts(layouts);
        if !parsed.is_empty() {
            cfg.layouts = parsed;
        }
    }

    cfg.indicators = parse_indicators(obj, &cfg.indicators);

    if let Some(profiles) = obj.get("profiles").and_then(Value::as_object) {
        for (name, pval) in profiles {
            if let Some(pobj) = pval.as_object() {
                let layouts = pobj
                    .get("layouts")
                    .and_then(Value::as_object)
                    .map(parse_layouts)
                    .unwrap_or_else(|| cfg.layouts.clone());
                let indicators = parse_indicators(pobj, &cfg.indicators);
                let night_start = pobj
                    .get("night_start")
                    .and_then(Value::as_u64)
                    .map(|v| v.min(23) as u8)
                    .unwrap_or(cfg.night_start);
                let night_end = pobj
                    .get("night_end")
                    .and_then(Value::as_u64)
                    .map(|v| v.min(23) as u8)
                    .unwrap_or(cfg.night_end);
                cfg.profiles.insert(
                    name.clone(),
                    ProfileSnapshot {
                        layouts,
                        indicators,
                        device_indicators: BTreeMap::new(),
                        device_effects: BTreeMap::new(),
                        night_start,
                        night_end,
                    },
                );
            }
        }
    }
    if let Some(active) = obj.get("active_profile").and_then(Value::as_str) {
        cfg.active_profile = active.to_string();
    }

    if let Some(hks) = obj.get("hotkeys").and_then(Value::as_array) {
        cfg.hotkeys = hks
            .iter()
            .filter_map(|item| {
                let o = item.as_object()?;
                let combo = o.get("combo")?.as_str()?.trim().to_string();
                if combo.is_empty() {
                    return None;
                }
                let action = match o.get("action")?.as_str()? {
                    "launch" => HotkeyActionKind::Launch,
                    "send_keys" => HotkeyActionKind::SendKeys,
                    "suspend" => HotkeyActionKind::Suspend,
                    "shell" => HotkeyActionKind::Shell,
                    _ => return None,
                };
                let arg = o
                    .get("arg")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                Some(HotkeyEntry { combo, action, arg })
            })
            .collect();
    }

    // Preserve device_name for optional OpenRGB backend, but keep OpenRGB disabled by default.
    if let Some(dev) = obj.get("device_name").and_then(Value::as_str) {
        cfg.backend.openrgb.device_name = dev.to_string();
    }
    cfg.backend.openrgb.enabled = false;

    cfg.validate_and_normalize();
    Ok(cfg)
}

fn parse_layouts(map: &serde_json::Map<String, Value>) -> BTreeMap<String, LayoutProfile> {
    let mut out = BTreeMap::new();
    for (lid, val) in map {
        if let Some(hex) = val.as_str() {
            out.insert(
                lid.clone(),
                LayoutProfile {
                    color: normalize_hex_color(hex, "#FFFFFF"),
                    day: 100,
                    night: 30,
                },
            );
        } else if let Some(o) = val.as_object() {
            let color = o
                .get("color")
                .and_then(Value::as_str)
                .map(|c| normalize_hex_color(c, "#FFFFFF"))
                .unwrap_or_else(|| "#FFFFFF".to_string());
            let day = o
                .get("day")
                .and_then(Value::as_u64)
                .map(|v| v.min(100) as u8)
                .unwrap_or(100);
            let night = o
                .get("night")
                .and_then(Value::as_u64)
                .map(|v| v.min(100) as u8)
                .unwrap_or(30);
            out.insert(lid.clone(), LayoutProfile { color, day, night });
        }
    }
    out
}

fn parse_one_indicator(
    obj: &serde_json::Map<String, Value>,
    prefix: &str,
    fallback: &IndicatorConfig,
) -> IndicatorConfig {
    let enabled = obj
        .get(&format!("{prefix}_enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(fallback.enabled);
    let color = obj
        .get(&format!("{prefix}_color"))
        .and_then(Value::as_str)
        .map(|c| normalize_hex_color(c, &fallback.color))
        .unwrap_or_else(|| fallback.color.clone());
    let keys = obj
        .get(&format!("{prefix}_keys"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| fallback.keys.clone());
    IndicatorConfig {
        enabled,
        color,
        keys,
    }
}

fn parse_indicators(
    obj: &serde_json::Map<String, Value>,
    fallback: &IndicatorsConfig,
) -> IndicatorsConfig {
    IndicatorsConfig {
        caps: parse_one_indicator(obj, "caps", &fallback.caps),
        num: parse_one_indicator(obj, "num", &fallback.num),
        scroll: parse_one_indicator(obj, "scroll", &fallback.scroll),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_legacy_v120_config() {
        let sample = r##"{
            "language": "en",
            "ui_theme": "system",
            "window_backdrop": "acrylic",
            "night_start": 21,
            "night_end": 7,
            "device_name": "AULA F75",
            "caps_enabled": true,
            "caps_color": "#FF0B05",
            "caps_keys": ["Key: Escape", "Key: F1"],
            "num_enabled": false,
            "autostart": true,
            "hotkeys": [
                {"combo": "Win+`", "action": "launch", "arg": "tools\\app.exe"}
            ],
            "layouts": {
                "1": {"color": "#35A28C", "day": 79, "night": 59},
                "2": {"color": "#FF6E4B", "day": 87, "night": 59}
            }
        }"##;
        let cfg = import_legacy_json(sample).unwrap();
        assert_eq!(cfg.language, "en");
        assert_eq!(cfg.window_backdrop, WindowBackdrop::Acrylic);
        assert_eq!(cfg.night_start, 21);
        assert_eq!(cfg.night_end, 7);
        assert_eq!(cfg.layouts["1"].day, 79);
        assert_eq!(cfg.layouts["2"].color, "#FF6E4B");
        assert_eq!(cfg.indicators.caps.keys, vec!["Key: Escape", "Key: F1"]);
        assert_eq!(cfg.hotkeys.len(), 1);
        assert_eq!(cfg.hotkeys[0].combo, "Win+`");
        assert!(!cfg.backend.openrgb.enabled);
        assert_eq!(cfg.backend.openrgb.device_name, "AULA F75");
    }
}

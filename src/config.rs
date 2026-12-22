//! Application configuration schema, validation, portable paths, and atomic persistence.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const CONFIG_VERSION: u32 = 2;
pub const CONFIG_FILENAME: &str = "config.json";
pub const LEGACY_CONFIG_FILENAME: &str = "rgb_config.json";
pub const LOG_FILENAME: &str = "ukl_display.log";

/// High-contrast default palette assigned automatically to detected Windows keyboard layouts.
pub const DEFAULT_LAYOUT_PALETTE: &[&str] = &[
    "#00B4D8", // Cyan
    "#FF6B35", // Vivid Orange
    "#A855F7", // Purple
    "#2ECC71", // Emerald
    "#FFD60A", // Yellow
    "#FF2D55", // Rose
    "#3B82F6", // Royal Blue
    "#14B8A6", // Teal
];
pub const DEFAULT_LAYOUT_DAY: u8 = 85;
pub const DEFAULT_LAYOUT_NIGHT: u8 = 55;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UiTheme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum WindowBackdrop {
    Normal,
    Mica,
    #[default]
    Acrylic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyActionKind {
    Launch,
    SendKeys,
    Suspend,
    Shell,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutProfile {
    pub color: String,
    pub day: u8,
    pub night: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndicatorConfig {
    pub enabled: bool,
    pub color: String,
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndicatorsConfig {
    pub caps: IndicatorConfig,
    pub num: IndicatorConfig,
    pub scroll: IndicatorConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceEffectConfig {
    #[serde(default = "default_effect_id")]
    pub effect_id: String,
    #[serde(default)]
    pub params: BTreeMap<String, serde_json::Value>,
}

fn default_effect_id() -> String {
    "static".to_string()
}

impl Default for DeviceEffectConfig {
    fn default() -> Self {
        Self {
            effect_id: default_effect_id(),
            params: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileSnapshot {
    pub layouts: BTreeMap<String, LayoutProfile>,
    pub indicators: IndicatorsConfig,
    #[serde(default)]
    pub device_indicators: BTreeMap<String, IndicatorsConfig>,
    #[serde(default)]
    pub device_effects: BTreeMap<String, DeviceEffectConfig>,
    pub night_start: u8,
    pub night_end: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyEntry {
    pub combo: String,
    pub action: HotkeyActionKind,
    #[serde(default)]
    pub arg: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenRgbConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_openrgb_host")]
    pub host: String,
    #[serde(default = "default_openrgb_port")]
    pub port: u16,
    #[serde(default)]
    pub device_name: String,
}

fn default_openrgb_host() -> String {
    "127.0.0.1".to_string()
}

fn default_openrgb_port() -> u16 {
    6742
}

impl Default for OpenRgbConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: default_openrgb_host(),
            port: default_openrgb_port(),
            device_name: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendConfig {
    #[serde(default = "default_active_driver")]
    pub active_driver: String,
    #[serde(default = "default_idle_pause_seconds")]
    pub idle_pause_seconds: u32,
    #[serde(default)]
    pub openrgb: OpenRgbConfig,
}

fn default_active_driver() -> String {
    "auto".to_string()
}

fn default_idle_pause_seconds() -> u32 {
    55
}

impl Default for BackendConfig {
    fn default() -> Self {
        Self {
            active_driver: default_active_driver(),
            idle_pause_seconds: default_idle_pause_seconds(),
            openrgb: OpenRgbConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub version: u32,
    pub language: String,
    pub ui_theme: UiTheme,
    pub window_backdrop: WindowBackdrop,
    pub autostart: bool,
    pub night_start: u8,
    pub night_end: u8,
    pub layouts: BTreeMap<String, LayoutProfile>,
    pub indicators: IndicatorsConfig,
    #[serde(default)]
    pub device_indicators: BTreeMap<String, IndicatorsConfig>,
    #[serde(default)]
    pub device_effects: BTreeMap<String, DeviceEffectConfig>,
    pub profiles: BTreeMap<String, ProfileSnapshot>,
    pub active_profile: String,
    pub hotkeys: Vec<HotkeyEntry>,
    pub backend: BackendConfig,
}

impl Default for IndicatorsConfig {
    fn default() -> Self {
        Self {
            caps: IndicatorConfig {
                enabled: true,
                color: "#FF0B05".to_string(),
                keys: vec![
                    "Key: Escape",
                    "Key: F1",
                    "Key: F2",
                    "Key: F3",
                    "Key: F4",
                    "Key: F5",
                    "Key: F6",
                    "Key: F7",
                    "Key: F8",
                    "Key: F9",
                    "Key: F10",
                    "Key: F11",
                    "Key: F12",
                    "Key: `",
                    "Key: 1",
                    "Key: 2",
                    "Key: 3",
                    "Key: 4",
                    "Key: 5",
                    "Key: 6",
                    "Key: 7",
                    "Key: 8",
                    "Key: 9",
                    "Key: 0",
                    "Key: -",
                    "Key: =",
                    "Key: Backspace",
                    "Key: Up Arrow",
                    "Key: Down Arrow",
                    "Key: Left Arrow",
                    "Key: Right Arrow",
                ]
                .into_iter()
                .map(String::from)
                .collect(),
            },
            num: IndicatorConfig {
                enabled: false,
                color: "#00FF00".to_string(),
                keys: vec!["Key: Num Lock".to_string()],
            },
            scroll: IndicatorConfig {
                enabled: false,
                color: "#FFAA00".to_string(),
                keys: vec!["Key: Scroll Lock".to_string()],
            },
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            language: "en".to_string(),
            ui_theme: UiTheme::System,
            window_backdrop: WindowBackdrop::Acrylic,
            autostart: false,
            night_start: 21,
            night_end: 7,
            layouts: BTreeMap::new(),
            indicators: IndicatorsConfig::default(),
            device_indicators: BTreeMap::new(),
            device_effects: BTreeMap::new(),
            profiles: BTreeMap::new(),
            active_profile: String::new(),
            hotkeys: Vec::new(),
            backend: BackendConfig::default(),
        }
    }
}

pub fn normalize_hex_color(value: &str, fallback: &str) -> String {
    let s = value.trim();
    if s.len() == 7
        && s.starts_with('#')
        && s.as_bytes()[1..].iter().all(|b| b.is_ascii_hexdigit())
    {
        return s.to_ascii_uppercase();
    }
    fallback.to_string()
}

fn normalize_indicators(ind: &mut IndicatorsConfig) {
    ind.caps.color = normalize_hex_color(&ind.caps.color, "#FF0B05");
    ind.num.color = normalize_hex_color(&ind.num.color, "#00FF00");
    ind.scroll.color = normalize_hex_color(&ind.scroll.color, "#FFAA00");
}

impl Config {
    /// Build a fresh initial configuration populated from the OS keyboard layouts.
    pub fn from_system_layouts(layout_ids: &[u16]) -> Self {
        let mut cfg = Self::default();
        cfg.merge_system_layouts(layout_ids);
        cfg.validate_and_normalize();
        cfg
    }

    /// Pick the first color from `DEFAULT_LAYOUT_PALETTE` not yet used in `self.layouts`.
    pub fn pick_next_palette_color(&self) -> String {
        for &hex in DEFAULT_LAYOUT_PALETTE {
            if !self
                .layouts
                .values()
                .any(|lp| lp.color.eq_ignore_ascii_case(hex))
            {
                return hex.to_string();
            }
        }
        DEFAULT_LAYOUT_PALETTE[self.layouts.len() % DEFAULT_LAYOUT_PALETTE.len()].to_string()
    }

    /// Add any newly installed Windows keyboard layouts with contrasting default colors,
    /// preserving all existing user-configured layouts. Returns the number of added layouts.
    pub fn merge_system_layouts(&mut self, layout_ids: &[u16]) -> usize {
        let mut added = 0usize;
        for &lid in layout_ids {
            if lid == 0 {
                continue;
            }
            let key = lid.to_string();
            if self.layouts.contains_key(&key) {
                continue;
            }
            let color = self.pick_next_palette_color();
            self.layouts.insert(
                key,
                LayoutProfile {
                    color,
                    day: DEFAULT_LAYOUT_DAY,
                    night: DEFAULT_LAYOUT_NIGHT,
                },
            );
            added += 1;
        }
        added
    }

    pub fn validate_and_normalize(&mut self) {
        self.version = CONFIG_VERSION;
        if self.language != "ru" && self.language != "en" {
            self.language = "en".to_string();
        }
        self.night_start = self.night_start.min(23);
        self.night_end = self.night_end.min(23);

        for lp in self.layouts.values_mut() {
            lp.color = normalize_hex_color(&lp.color, "#FFFFFF");
            lp.day = lp.day.min(100);
            lp.night = lp.night.min(100);
        }

        normalize_indicators(&mut self.indicators);
        for dev_ind in self.device_indicators.values_mut() {
            normalize_indicators(dev_ind);
        }

        for snap in self.profiles.values_mut() {
            snap.night_start = snap.night_start.min(23);
            snap.night_end = snap.night_end.min(23);
            for lp in snap.layouts.values_mut() {
                lp.color = normalize_hex_color(&lp.color, "#FFFFFF");
                lp.day = lp.day.min(100);
                lp.night = lp.night.min(100);
            }
            normalize_indicators(&mut snap.indicators);
            for dev_ind in snap.device_indicators.values_mut() {
                normalize_indicators(dev_ind);
            }
        }

        self.hotkeys.retain(|h| !h.combo.trim().is_empty());
        for hk in &mut self.hotkeys {
            hk.combo = hk.combo.trim().to_string();
        }

        if self.backend.active_driver.trim().is_empty() {
            self.backend.active_driver = "auto".to_string();
        }
        self.backend.idle_pause_seconds = self.backend.idle_pause_seconds.min(3600);
        if self.backend.openrgb.host.trim().is_empty() {
            self.backend.openrgb.host = default_openrgb_host();
        }
        if self.backend.openrgb.port == 0 {
            self.backend.openrgb.port = default_openrgb_port();
        }
    }

    /// Effective lock indicators for a specific keyboard driver.
    /// Per-key boards inherit the legacy `indicators` defaults; solid-only boards default to
    /// Caps Lock enabled and Num/Scroll disabled so an always-on Num Lock doesn't override layouts.
    pub fn indicators_for_device(&self, driver_id: &str, per_key: bool) -> IndicatorsConfig {
        if !driver_id.is_empty()
            && let Some(existing) = self.device_indicators.get(driver_id)
        {
            return existing.clone();
        }
        if per_key {
            self.indicators.clone()
        } else {
            IndicatorsConfig {
                caps: IndicatorConfig {
                    enabled: true,
                    color: self.indicators.caps.color.clone(),
                    keys: Vec::new(),
                },
                num: IndicatorConfig {
                    enabled: false,
                    color: self.indicators.num.color.clone(),
                    keys: Vec::new(),
                },
                scroll: IndicatorConfig {
                    enabled: false,
                    color: self.indicators.scroll.color.clone(),
                    keys: Vec::new(),
                },
            }
        }
    }

    pub fn indicators_mut_for_device(
        &mut self,
        driver_id: &str,
        per_key: bool,
    ) -> &mut IndicatorsConfig {
        if driver_id.is_empty() {
            return &mut self.indicators;
        }
        if !self.device_indicators.contains_key(driver_id) {
            let init = self.indicators_for_device(driver_id, per_key);
            self.device_indicators.insert(driver_id.to_string(), init);
        }
        self.device_indicators
            .get_mut(driver_id)
            .expect("inserted above")
    }

    pub fn effect_for_device(&self, driver_id: &str) -> DeviceEffectConfig {
        if !driver_id.is_empty()
            && let Some(existing) = self.device_effects.get(driver_id)
        {
            return existing.clone();
        }
        DeviceEffectConfig::default()
    }

    pub fn effect_mut_for_device(&mut self, driver_id: &str) -> &mut DeviceEffectConfig {
        let key = if driver_id.is_empty() {
            "default"
        } else {
            driver_id
        };
        self.device_effects.entry(key.to_string()).or_default()
    }

    pub fn snapshot_profile(&self) -> ProfileSnapshot {
        ProfileSnapshot {
            layouts: self.layouts.clone(),
            indicators: self.indicators.clone(),
            device_indicators: self.device_indicators.clone(),
            device_effects: self.device_effects.clone(),
            night_start: self.night_start,
            night_end: self.night_end,
        }
    }

    pub fn apply_profile(&mut self, name: &str) -> bool {
        if let Some(snap) = self.profiles.get(name).cloned() {
            self.layouts = snap.layouts;
            self.indicators = snap.indicators;
            if !snap.device_indicators.is_empty() {
                self.device_indicators = snap.device_indicators;
            }
            if !snap.device_effects.is_empty() {
                self.device_effects = snap.device_effects;
            }
            self.night_start = snap.night_start;
            self.night_end = snap.night_end;
            self.active_profile = name.to_string();
            true
        } else {
            false
        }
    }

    pub fn load_or_default(path: &Path) -> Result<Self> {
        if !path.exists() {
            let mut cfg = Self::default();
            cfg.validate_and_normalize();
            return Ok(cfg);
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("Failed to read config {}", path.display()))?;
        let trimmed = raw.trim_start_matches('\u{feff}');
        match serde_json::from_str::<Self>(trimmed) {
            Ok(mut cfg) => {
                cfg.validate_and_normalize();
                Ok(cfg)
            }
            Err(e) => {
                let backup = path.with_extension("json.corrupt");
                let _ = fs::copy(path, &backup);
                crate::log_warn!(
                    "config",
                    "Corrupted config backed up to {}: {e}",
                    backup.display()
                );
                let mut cfg = Self::default();
                cfg.validate_and_normalize();
                Ok(cfg)
            }
        }
    }

    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        let mut clean = self.clone();
        clean.validate_and_normalize();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&clean)?;
        let tmp = path.with_extension("json.tmp");
        {
            use std::io::Write;
            let mut f = fs::File::create(&tmp)?;
            f.write_all(json.as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, path).or_else(|_| {
            // Fallback if rename hits transient AV lock
            let _ = fs::remove_file(path);
            fs::rename(&tmp, path)
        })?;
        Ok(())
    }
}

pub fn app_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

pub fn drivers_dir(base: &Path) -> PathBuf {
    let direct = base.join("drivers");
    if direct.is_dir() {
        return direct;
    }
    // Support running from cargo target/debug or target/release during development
    for anc in base.ancestors().skip(1).take(3) {
        let candidate = anc.join("drivers");
        if candidate.is_dir() {
            return candidate;
        }
    }
    direct
}

pub fn webview_user_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("ukl-display").join("WebView2")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_clamps_invalid_values() {
        let mut cfg = Config::default();
        cfg.language = "zz".into();
        cfg.night_start = 99;
        cfg.night_end = 42;
        cfg.layouts.insert(
            "1".into(),
            LayoutProfile {
                color: "bad".into(),
                day: 250,
                night: 150,
            },
        );
        cfg.backend.idle_pause_seconds = 99999;
        cfg.backend.openrgb.port = 0;
        cfg.validate_and_normalize();

        assert_eq!(cfg.language, "en");
        assert_eq!(cfg.night_start, 23);
        assert_eq!(cfg.night_end, 23);
        assert_eq!(cfg.layouts["1"].color, "#FFFFFF");
        assert_eq!(cfg.layouts["1"].day, 100);
        assert_eq!(cfg.layouts["1"].night, 100);
        assert_eq!(cfg.backend.idle_pause_seconds, 3600);
        assert_eq!(cfg.backend.openrgb.port, 6742);
    }

    #[test]
    fn generates_distinct_palette_for_detected_layouts() {
        let mut cfg = Config::from_system_layouts(&[1, 2, 3]);
        assert_eq!(cfg.layouts.len(), 3);
        assert_ne!(cfg.layouts["1"].color, cfg.layouts["2"].color);
        assert_ne!(cfg.layouts["2"].color, cfg.layouts["3"].color);

        // Rescan preserves existing colors and only adds new layouts
        cfg.layouts.get_mut("1").unwrap().color = "#123456".into();
        let added = cfg.merge_system_layouts(&[1, 2, 4]);
        assert_eq!(added, 1);
        assert_eq!(cfg.layouts["1"].color, "#123456");
        assert!(cfg.layouts.contains_key("4"));
    }

    #[test]
    fn atomic_save_and_reload_roundtrip() {
        let dir = std::env::temp_dir().join(format!("ukld_cfg_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join(CONFIG_FILENAME);
        let cfg = Config::default();
        cfg.save_atomic(&path).unwrap();
        let loaded = Config::load_or_default(&path).unwrap();
        assert_eq!(cfg, loaded);
        let _ = fs::remove_dir_all(&dir);
    }
}

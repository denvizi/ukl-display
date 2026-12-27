//! Pure domain model: RGB math, day/night schedule, lock indicators, and frame computation.

use crate::config::{Config, DEFAULT_LAYOUT_DAY, DEFAULT_LAYOUT_NIGHT, DEFAULT_LAYOUT_PALETTE};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    #[allow(dead_code)]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        let s = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
        if s.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&s[0..2], 16).ok()?;
        let g = u8::from_str_radix(&s[2..4], 16).ok()?;
        let b = u8::from_str_radix(&s[4..6], 16).ok()?;
        Some(Self { r, g, b })
    }

    #[allow(dead_code)]
    pub fn to_hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// Integer brightness scaling compatible with UKL Display v1.2.0.
    pub fn scale_percent(self, percent: u8) -> Self {
        let p = percent.min(100) as u32;
        Self {
            r: ((self.r as u32 * p) / 100) as u8,
            g: ((self.g as u32 * p) / 100) as u8,
            b: ((self.b as u32 * p) / 100) as u8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LockStates {
    pub caps: bool,
    pub num: bool,
    pub scroll: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IndicatorKind {
    Caps,
    Num,
    Scroll,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyOverlay {
    pub keys: Vec<String>,
    pub color: Rgb,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderFrame {
    /// Fast path: entire board in one solid RGB color (1x 20B packet on 2.4 GHz).
    Solid(Rgb),
    /// Base color + ordered indicator overlays (later overlays win on overlap).
    PerKey {
        base: Rgb,
        overlays: Vec<KeyOverlay>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewOverride {
    Full(String),
    Indicator { kind: IndicatorKind, hex: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionState {
    Connected,
    #[default]
    Waiting,
    Offline,
    Sleeping,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TransportKind {
    Wired,
    Wireless,
    Tcp,
    #[default]
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceStatus {
    pub driver_id: String,
    pub driver_name: String,
    pub transport_id: String,
    pub transport_kind: TransportKind,
    pub state: ConnectionState,
    pub per_key: bool,
    pub battery_pct: Option<u8>,
    pub charging: Option<bool>,
    pub last_error: Option<String>,
    pub idle_paused: bool,
}

impl Default for DeviceStatus {
    fn default() -> Self {
        Self {
            driver_id: String::new(),
            driver_name: String::new(),
            transport_id: String::new(),
            transport_kind: TransportKind::None,
            state: ConnectionState::Waiting,
            per_key: true,
            battery_pct: None,
            charging: None,
            last_error: None,
            idle_paused: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyCell {
    pub label: Option<String>,
    pub name: Option<String>,
    pub width: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct KeyMap {
    pub rows: Vec<Vec<KeyCell>>,
    pub extra_keys: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectParamOption {
    pub value: String,
    pub label: String,
    #[serde(default)]
    pub label_ru: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectParamKind {
    Slider,
    Toggle,
    Select,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectParamSpec {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub label_ru: String,
    pub kind: EffectParamKind,
    #[serde(default)]
    pub min: f64,
    #[serde(default)]
    pub max: f64,
    #[serde(default)]
    pub step: f64,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub default: serde_json::Value,
    #[serde(default)]
    pub options: Vec<EffectParamOption>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub name_ru: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub description_ru: String,
    #[serde(default)]
    pub fps: u32,
    #[serde(default)]
    pub fps_wireless: Option<u32>,
    #[serde(default)]
    pub params: Vec<EffectParamSpec>,
}

impl EffectSpec {
    pub fn static_default() -> Self {
        Self {
            id: "static".to_string(),
            name: "Static".to_string(),
            name_ru: "Статика".to_string(),
            description: "Solid color per layout (0% idle CPU)".to_string(),
            description_ru: "Статичный цвет по раскладке (0% CPU в простое)".to_string(),
            fps: 0,
            fps_wireless: None,
            params: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepTimeoutOption {
    pub seconds: u32,
    pub label: String,
    #[serde(default)]
    pub label_ru: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SleepTimeoutSpec {
    pub transports: Vec<String>,
    pub options: Vec<SleepTimeoutOption>,
}

impl SleepTimeoutSpec {
    pub fn supports_transport(&self, transport_id: &str) -> bool {
        if self.options.is_empty() {
            return false;
        }
        self.transports.is_empty() || self.transports.iter().any(|t| t == transport_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SleepTimeoutState {
    pub supported: bool,
    pub available: bool,
    pub required_transport: Option<String>,
    pub current_seconds: Option<u32>,
    pub options: Vec<SleepTimeoutOption>,
}

/// True if local hour `0..23` falls inside `[start, end)` (supports midnight wrap like `21..7`).
pub fn is_night_hour(hour: u8, start: u8, end: u8) -> bool {
    if start == end {
        return false;
    }
    if start > end {
        hour >= start || hour < end
    } else {
        hour >= start && hour < end
    }
}

/// Exact milliseconds until the next day/night boundary (`night_start:00` or `night_end:00`).
pub fn ms_until_next_boundary(
    hour: u8,
    minute: u8,
    second: u8,
    start: u8,
    end: u8,
) -> Option<u32> {
    if start == end {
        return None;
    }
    let now_s = hour as u32 * 3600 + minute as u32 * 60 + second as u32;
    let day_s = 24 * 3600u32;
    let mut best_s = day_s;
    for target_h in [start, end] {
        let target_s = (target_h.min(23) as u32) * 3600;
        let diff = if target_s > now_s {
            target_s - now_s
        } else {
            day_s - now_s + target_s
        };
        if diff > 0 && diff < best_s {
            best_s = diff;
        }
    }
    // Add +1s margin so local hour has definitely ticked over when timer fires
    Some((best_s.saturating_add(1)).saturating_mul(1000))
}

/// Deterministic contrasting fallback color for layouts added to Windows after initial config.
pub fn fallback_layout_color(layout_id: u16) -> Rgb {
    let hex = DEFAULT_LAYOUT_PALETTE[(layout_id as usize) % DEFAULT_LAYOUT_PALETTE.len()];
    Rgb::from_hex(hex).unwrap_or(Rgb::new(255, 255, 255))
}

pub fn compute_frame(
    cfg: &Config,
    driver_id: &str,
    per_key: bool,
    layout_id: u16,
    is_night: bool,
    locks: LockStates,
    preview: Option<&PreviewOverride>,
) -> Option<RenderFrame> {
    let lid_str = layout_id.to_string();
    let layout = cfg.layouts.get(&lid_str);
    let default_brightness = if is_night {
        DEFAULT_LAYOUT_NIGHT
    } else {
        DEFAULT_LAYOUT_DAY
    };
    let brightness = layout
        .map(|l| if is_night { l.night } else { l.day })
        .unwrap_or(default_brightness);
    let indicators = cfg.indicators_for_device(driver_id, per_key);

    if let Some(ov) = preview {
        return match ov {
            PreviewOverride::Full(hex) => {
                let rgb = Rgb::from_hex(hex)?.scale_percent(brightness);
                Some(RenderFrame::Solid(rgb))
            }
            PreviewOverride::Indicator { kind, hex } => {
                let col = Rgb::from_hex(hex)?.scale_percent(brightness);
                if !per_key {
                    return Some(RenderFrame::Solid(col));
                }
                let base_rgb = layout
                    .and_then(|l| Rgb::from_hex(&l.color))
                    .unwrap_or_else(|| fallback_layout_color(layout_id));
                let base = base_rgb.scale_percent(brightness);
                let keys = match kind {
                    IndicatorKind::Caps => indicators.caps.keys.clone(),
                    IndicatorKind::Num => indicators.num.keys.clone(),
                    IndicatorKind::Scroll => indicators.scroll.keys.clone(),
                };
                if keys.is_empty() {
                    Some(RenderFrame::Solid(base))
                } else {
                    Some(RenderFrame::PerKey {
                        base,
                        overlays: vec![KeyOverlay { keys, color: col }],
                    })
                }
            }
        };
    }

    let base_unscaled = if let Some(lp) = layout {
        Rgb::from_hex(&lp.color).unwrap_or_else(|| fallback_layout_color(layout_id))
    } else if layout_id != 0 {
        // Graceful fallback if the user added/switched to a Windows layout not yet saved in config
        fallback_layout_color(layout_id)
    } else if let Some(first) = cfg.layouts.values().next() {
        Rgb::from_hex(&first.color).unwrap_or(Rgb::new(255, 255, 255))
    } else {
        Rgb::new(255, 255, 255)
    };
    let base = base_unscaled.scale_percent(brightness);

    if !per_key {
        // Solid-only keyboards tint the whole board with the highest-priority active indicator
        // (Caps > Num > Scroll).
        let priority = [
            (&indicators.caps, locks.caps),
            (&indicators.num, locks.num),
            (&indicators.scroll, locks.scroll),
        ];
        for (ind, active) in priority {
            if ind.enabled && active
                && let Some(c) = Rgb::from_hex(&ind.color)
            {
                return Some(RenderFrame::Solid(c.scale_percent(brightness)));
            }
        }
        return Some(RenderFrame::Solid(base));
    }

    let mut overlays = Vec::new();
    let specs = [
        (&indicators.caps, locks.caps),
        (&indicators.num, locks.num),
        (&indicators.scroll, locks.scroll),
    ];
    for (ind, active) in specs {
        if ind.enabled && active && !ind.keys.is_empty() {
            if let Some(c) = Rgb::from_hex(&ind.color) {
                overlays.push(KeyOverlay {
                    keys: ind.keys.clone(),
                    color: c.scale_percent(brightness),
                });
            }
        }
    }

    if overlays.is_empty() {
        Some(RenderFrame::Solid(base))
    } else {
        Some(RenderFrame::PerKey { base, overlays })
    }
}

/// Resolve a keyboard layout display name dynamically via WinAPI (`LCIDToLocaleName` + `GetLocaleInfoEx`).
pub fn layout_display_name(lid: &str) -> String {
    if let Ok(id) = lid.parse::<u16>() {
        if let Some(name) = crate::win32::events::resolve_layout_display_name(id) {
            return name;
        }
        return format!("Layout 0x{id:04X}");
    }
    format!("Layout {lid}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn night_hour_handles_midnight_wrap() {
        assert!(is_night_hour(21, 21, 7));
        assert!(is_night_hour(23, 21, 7));
        assert!(is_night_hour(0, 21, 7));
        assert!(is_night_hour(6, 21, 7));
        assert!(!is_night_hour(7, 21, 7));
        assert!(!is_night_hour(14, 21, 7));
        assert!(!is_night_hour(20, 21, 7));
    }

    #[test]
    fn next_boundary_calculation() {
        // 20:59:00 with night_start=21 -> 60s + 1s margin = 61_000 ms
        assert_eq!(ms_until_next_boundary(20, 59, 0, 21, 7), Some(61_000));
        // 06:59:30 with night_end=7 -> 30s + 1s margin = 31_000 ms
        assert_eq!(ms_until_next_boundary(6, 59, 30, 21, 7), Some(31_000));
    }

    fn sample_cfg() -> Config {
        let mut cfg = Config::default();
        cfg.layouts.insert(
            "1".into(),
            crate::config::LayoutProfile {
                color: "#35A28C".into(),
                day: 82,
                night: 60,
            },
        );
        cfg
    }

    #[test]
    fn compute_frame_solid_vs_caps_overlay() {
        let cfg = sample_cfg();
        let solid = compute_frame(&cfg, "aula_f75", true, 1, false, LockStates::default(), None)
            .unwrap();
        assert_eq!(solid, RenderFrame::Solid(Rgb::new(43, 132, 114)));

        let with_caps = compute_frame(
            &cfg,
            "aula_f75",
            true,
            1,
            false,
            LockStates {
                caps: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        match with_caps {
            RenderFrame::PerKey { base, overlays } => {
                assert_eq!(base, Rgb::new(43, 132, 114));
                assert_eq!(overlays.len(), 1);
                assert_eq!(overlays[0].color, Rgb::new(209, 9, 4));
                assert_eq!(overlays[0].keys.len(), 31);
            }
            _ => panic!("expected PerKey when Caps Lock is active on per-key keyboard"),
        }
    }

    #[test]
    fn compute_frame_solid_only_board_supports_caps_and_per_device_isolation() {
        let mut cfg = sample_cfg();

        // On solid-only R85 HE, Num Lock defaults to OFF so it never masks layout colors
        let with_num_only = compute_frame(
            &cfg,
            "attack_shark_r85he",
            false,
            1,
            false,
            LockStates {
                num: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(with_num_only, RenderFrame::Solid(Rgb::new(43, 132, 114)));

        // Caps Lock defaults to ON and tints the full board in solid mode
        let with_caps = compute_frame(
            &cfg,
            "attack_shark_r85he",
            false,
            1,
            false,
            LockStates {
                caps: true,
                num: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(with_caps, RenderFrame::Solid(Rgb::new(209, 9, 4)));

        // Editing R85 HE caps color does NOT affect AULA F75
        cfg.indicators_mut_for_device("attack_shark_r85he", false)
            .caps
            .color = "#0000FF".into();
        let r85_caps = compute_frame(
            &cfg,
            "attack_shark_r85he",
            false,
            1,
            false,
            LockStates {
                caps: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(r85_caps, RenderFrame::Solid(Rgb::new(0, 0, 209)));
        assert_eq!(cfg.indicators_for_device("aula_f75", true).caps.color, "#FF0B05");

        // Indicator color picker preview on solid-only board renders solid preview color
        let prev = compute_frame(
            &cfg,
            "attack_shark_r85he",
            false,
            1,
            false,
            LockStates::default(),
            Some(&PreviewOverride::Indicator {
                kind: IndicatorKind::Caps,
                hex: "#FF00FF".into(),
            }),
        )
        .unwrap();
        assert_eq!(prev, RenderFrame::Solid(Rgb::new(209, 0, 209)));
    }

    #[test]
    fn compute_frame_falls_back_gracefully_for_unconfigured_layout() {
        let cfg = Config::default();
        let frame = compute_frame(&cfg, "aula_f75", true, 42, false, LockStates::default(), None);
        assert!(frame.is_some());
    }
}

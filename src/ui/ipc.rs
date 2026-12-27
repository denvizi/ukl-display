//! Typed JSON IPC protocol between the lazy WebView2 Settings UI and the Rust core.

use crate::backend::DriverSummary;
use crate::config::{
    Config, DeviceEffectConfig, HotkeyEntry, IndicatorsConfig, UiTheme, WindowBackdrop,
};
use crate::model::{
    DeviceStatus, EffectSpec, IndicatorKind, KeyMap, LockStates, SleepTimeoutState,
    layout_display_name,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize)]
pub struct UiSnapshot {
    pub version: String,
    pub config: Config,
    pub indicators: IndicatorsConfig,
    pub effects: Vec<EffectSpec>,
    pub active_effect: DeviceEffectConfig,
    pub sleep_timeout: SleepTimeoutState,
    pub locale: HashMap<String, String>,
    pub dark_effective: bool,
    pub active_layout: String,
    pub is_night: bool,
    pub locks: LockStates,
    pub status: DeviceStatus,
    pub keymap: KeyMap,
    pub drivers: Vec<DriverSummary>,
    pub hotkey_errors: Vec<String>,
    pub layout_names: HashMap<String, String>,
    pub paths: UiPaths,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiPaths {
    pub config_path: String,
    pub drivers_dir: String,
}

impl UiSnapshot {
    pub fn build_layout_names(cfg: &Config) -> HashMap<String, String> {
        let mut map = HashMap::new();
        for lid in cfg.layouts.keys() {
            map.insert(lid.clone(), layout_display_name(lid));
        }
        map
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum UiCommand {
    Ready,
    Reconnect,
    ReloadDrivers,
    ImportLegacyDialog,
    BrowseFileForHotkey {
        index: usize,
    },
    SetNightHours {
        start: u8,
        end: u8,
    },
    SetLayoutColor {
        lid: String,
        color: String,
    },
    SetLayoutBrightness {
        lid: String,
        field: String,
        value: u8,
    },
    AddCurrentLayout,
    RescanLayouts,
    DeleteLayout {
        lid: String,
    },
    SetIndicatorEnabled {
        kind: IndicatorKind,
        enabled: bool,
    },
    SetIndicatorColor {
        kind: IndicatorKind,
        color: String,
    },
    SetIndicatorKeys {
        kind: IndicatorKind,
        keys: Vec<String>,
    },
    SetDeviceEffect {
        effect_id: String,
    },
    SetDeviceEffectParam {
        key: String,
        value: serde_json::Value,
    },
    ResetDeviceEffectParams,
    SetSleepTimeout {
        seconds: u32,
    },
    PreviewFull {
        color: String,
    },
    PreviewIndicator {
        kind: IndicatorKind,
        color: String,
    },
    EndPreview,
    SetLanguage {
        lang: String,
    },
    SetTheme {
        theme: UiTheme,
    },
    SetBackdrop {
        backdrop: WindowBackdrop,
    },
    SetAutostart {
        enabled: bool,
    },
    SetBackendSettings {
        active_driver: String,
        idle_pause_seconds: u32,
        openrgb_enabled: bool,
        openrgb_host: String,
        openrgb_port: u16,
        openrgb_device_name: String,
    },
    SaveProfile {
        name: String,
    },
    ApplyProfile {
        name: String,
    },
    DeleteProfile {
        name: String,
    },
    SaveHotkeys {
        hotkeys: Vec<HotkeyEntry>,
    },
}

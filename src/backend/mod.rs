//! Pluggable RGB backend abstraction (`RgbBackend`), worker commands, and status events.

pub mod lua_driver;
pub mod openrgb;
pub mod worker;

use crate::config::Config;
use crate::model::{
    DeviceStatus, EffectSpec, KeyMap, KeyOverlay, RenderFrame, Rgb, SleepTimeoutState,
    TransportKind,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriverSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub source: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TransportSpec {
    pub id: String,
    pub kind: TransportKind,
    pub priority: u32,
    pub vid: u16,
    pub pid: u16,
    pub usage_page: Option<u16>,
    pub usage: Option<u16>,
    pub input_len: Option<u16>,
    pub output_len: Option<u16>,
    pub feature_len: Option<u16>,
    #[allow(dead_code)]
    pub report_id: Option<u8>,
    pub keepalive_ms: u64,
    pub min_frame_gap_ms: u64,
    pub idle_pause: bool,
    pub async_events: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ProbeOutcome {
    pub ok: bool,
    pub online: bool,
    pub battery: Option<u8>,
    pub charging: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct AsyncDriverEvent {
    pub online: Option<bool>,
    pub battery: Option<u8>,
    pub charging: Option<bool>,
}

/// Commands sent from the Win32 main thread / UI to the dedicated RGB worker thread.
#[derive(Debug)]
pub enum WorkerCommand {
    ApplyFrame(Option<RenderFrame>),
    UpdateConfig(Config),
    HotplugChanged,
    ForceReconnect,
    ReloadDrivers,
    WakeFromIdle,
    SetSleepTimeout(u32),
    PowerSuspend,
    PowerResume,
    /// Internal packet pushed by `AsyncHidReader` (never sent by UI).
    HidPushPacket(Vec<u8>),
    /// Emitted when `AsyncHidReader` exits unexpectedly (USB detach / I/O error).
    HidReaderDisconnected,
    Shutdown,
}

/// Events emitted by the RGB worker back to the main thread / tray / lazy WebView2 UI.
#[derive(Debug, Clone)]
pub enum WorkerEvent {
    StatusChanged(DeviceStatus),
    KeyMapChanged(KeyMap),
    EffectsCatalogChanged(Vec<EffectSpec>),
    SleepTimeoutChanged(SleepTimeoutState),
    DriversCatalogChanged(Vec<DriverSummary>),
}

/// Common trait implemented by built-in backends (e.g., OpenRGB TCP) and adaptable to C-ABI plugins.
pub trait RgbBackend: Send {
    #[allow(dead_code)]
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn keymap(&self) -> KeyMap;
    fn apply_solid(&mut self, rgb: Rgb) -> anyhow::Result<()>;
    fn apply_per_key(&mut self, base: Rgb, overlays: &[KeyOverlay]) -> anyhow::Result<()>;
    fn restore(&mut self) -> anyhow::Result<()>;
}

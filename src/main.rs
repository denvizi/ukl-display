#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backend;
mod config;
mod hid;
mod i18n;
mod logging;
mod migration;
mod model;
mod ui;
mod win32;

use crate::backend::worker::RgbWorkerHandle;
use crate::backend::{DriverSummary, WorkerCommand, WorkerEvent};
use crate::config::{
    CONFIG_FILENAME, Config, DEFAULT_LAYOUT_DAY, DEFAULT_LAYOUT_NIGHT, LOG_FILENAME, app_dir,
    drivers_dir,
};
use crate::model::{
    DeviceStatus, EffectSpec, IndicatorKind, KeyMap, LockStates, PreviewOverride, RenderFrame,
    SleepTimeoutState, compute_frame, is_night_hour, ms_until_next_boundary,
};
use crate::ui::ipc::{UiCommand, UiPaths, UiSnapshot};
use crate::ui::window::{LazySettingsWindow, WM_APP_SETTINGS_CLOSED, WM_APP_SETTINGS_RESIZED};
use crate::win32::backdrop::resolve_dark;
use crate::win32::events::{
    FOCUS_LATE_MS, FOCUS_SETTLE_MS, HidDeviceNotification, LAYOUT_FAST_MS, LAYOUT_LATE_MS,
    LOCK_CHECK_MS, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
    WM_APP_FOCUS_CHANGED, WM_APP_SHOW_SETTINGS, WM_APP_UI_IPC, WM_APP_WORKER_EVENT, WinEventHooks,
    current_layout_id, current_lock_states, current_non_transient_foreground,
    installed_system_layouts, is_layout_switch_trigger, is_lock_vk, local_hms, parse_raw_keyboard,
    pick_open_file, register_keyboard_raw_input,
};
use crate::win32::hotkeys::{MOD_NOREPEAT, parse_combo};
use crate::win32::tray::{
    ID_TRAY_EXIT, ID_TRAY_OPEN, ID_TRAY_RECONNECT, TrayIcon, WM_TRAYICON,
};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, DefWindowProcW, DispatchMessageW,
    FindWindowW, GetMessageW, HWND_MESSAGE, KillTimer, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SetTimer, TranslateMessage, WM_COMMAND,
    WM_DEVICECHANGE, WM_HOTKEY, WM_INPUT, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_POWERBROADCAST,
    WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMECHANGE, WM_TIMER, WNDCLASSW,
};
use windows::core::PCWSTR;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const HOST_CLASS: &str = "UKLDisplayV2_HostWindow";
const SINGLE_INSTANCE_MUTEX: &str = "Local\\UKLDisplayV2_SingleInstance";

const WM_APP_PUSH_SNAPSHOT: u32 = 0x8000 + 8;
const WM_APP_APPLY_APPEARANCE: u32 = 0x8000 + 9;

static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
static SETTINGS_OPEN: AtomicBool = AtomicBool::new(false);
static IDLE_PAUSED: AtomicBool = AtomicBool::new(false);

const TIMER_LOCK_CHECK: usize = 1;
const TIMER_LAYOUT_FAST: usize = 2;
const TIMER_LAYOUT_LATE: usize = 3;
const TIMER_HOTPLUG_DEBOUNCE: usize = 4;
const TIMER_DAY_NIGHT: usize = 5;
const TIMER_FOCUS_SETTLE: usize = 6;
const TIMER_FOCUS_LATE: usize = 7;

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

struct AppState {
    host_hwnd: HWND,
    config_path: PathBuf,
    drivers_dir: PathBuf,
    config: Config,
    active_layout: u16,
    last_fg_hwnd: isize,
    is_night: bool,
    locks: LockStates,
    preview: Option<PreviewOverride>,
    last_frame: Option<RenderFrame>,
    status: DeviceStatus,
    keymap: KeyMap,
    effects: Vec<EffectSpec>,
    sleep_timeout: SleepTimeoutState,
    drivers: Vec<DriverSummary>,
    hotkey_map: HashMap<i32, config::HotkeyEntry>,
    hotkey_errors: Vec<String>,
    tray: TrayIcon,
    worker: Option<RgbWorkerHandle>,
    worker_events: Arc<Mutex<VecDeque<WorkerEvent>>>,
    ipc_queue: Arc<Mutex<VecDeque<UiCommand>>>,
    opening_settings: bool,
    snapshot_pending: bool,
    _hooks: Option<WinEventHooks>,
    _dev_notify: Option<HidDeviceNotification>,
}

thread_local! {
    static APP: RefCell<Option<AppState>> = const { RefCell::new(None) };
    // Kept separate from APP so out-of-proc WebView2 COM calls NEVER execute while APP is borrowed!
    static SETTINGS_WIN: RefCell<Option<LazySettingsWindow>> = const { RefCell::new(None) };
}

impl AppState {
    fn save_config(&self) {
        if let Err(e) = self.config.save_atomic(&self.config_path) {
            log_warn!("config", "Failed to save config: {e:#}");
        }
    }

    fn push_frame_if_changed(&mut self, force: bool) {
        let frame = compute_frame(
            &self.config,
            &self.status.driver_id,
            self.status.per_key,
            self.active_layout,
            self.is_night,
            self.locks,
            self.preview.as_ref(),
        );
        if force || frame != self.last_frame {
            self.last_frame = frame.clone();
            if let Some(ref w) = self.worker {
                let _ = w.tx.send(WorkerCommand::ApplyFrame(frame));
            }
        }
    }

    fn refresh_layout_and_locks(&mut self, check_layout: bool, check_locks: bool) {
        let mut changed = false;
        if check_layout
            && let Some(lid) = current_layout_id()
            && lid != self.active_layout
        {
            self.active_layout = lid;
            changed = true;
        }
        if check_locks {
            let locks = current_lock_states();
            if locks != self.locks {
                self.locks = locks;
                changed = true;
            }
        }
        if changed {
            self.push_frame_if_changed(false);
            self.request_ui_snapshot();
        }
    }

    fn update_day_night_and_arm_timer(&mut self) {
        let (h, m, s) = local_hms();
        let night = is_night_hour(h, self.config.night_start, self.config.night_end);
        let changed = night != self.is_night;
        self.is_night = night;
        unsafe {
            let _ = KillTimer(Some(self.host_hwnd), TIMER_DAY_NIGHT);
            if let Some(ms) = ms_until_next_boundary(
                h,
                m,
                s,
                self.config.night_start,
                self.config.night_end,
            ) {
                let _ = SetTimer(Some(self.host_hwnd), TIMER_DAY_NIGHT, ms, None);
            }
        }
        if changed {
            self.push_frame_if_changed(false);
            self.request_ui_snapshot();
        }
    }

    fn reload_hotkeys(&mut self) {
        unsafe {
            for &id in self.hotkey_map.keys() {
                let _ = UnregisterHotKey(Some(self.host_hwnd), id);
            }
        }
        self.hotkey_map.clear();
        self.hotkey_errors.clear();

        let mut next_id = 1i32;
        for entry in &self.config.hotkeys {
            if let Some((mods, vk)) = parse_combo(&entry.combo) {
                if mods != 0 {
                    let ok = unsafe {
                        RegisterHotKey(
                            Some(self.host_hwnd),
                            next_id,
                            HOT_KEY_MODIFIERS(mods | MOD_NOREPEAT),
                            vk,
                        )
                        .is_ok()
                    };
                    if ok {
                        self.hotkey_map.insert(next_id, entry.clone());
                        next_id += 1;
                    } else {
                        self.hotkey_errors.push(entry.combo.clone());
                    }
                } else {
                    self.hotkey_errors.push(entry.combo.clone());
                }
            } else if !entry.combo.trim().is_empty() {
                self.hotkey_errors.push(entry.combo.clone());
            }
        }
    }

    fn apply_imported_config(&mut self, imported: Config) {
        self.config = imported;
        self.save_config();
        self.reload_hotkeys();
        self.update_day_night_and_arm_timer();
        if let Some(ref w) = self.worker {
            let _ = w.tx.send(WorkerCommand::UpdateConfig(self.config.clone()));
        }
        self.request_apply_appearance();
        self.push_frame_if_changed(true);
        self.request_ui_snapshot();
    }

    fn build_snapshot(&self) -> UiSnapshot {
        UiSnapshot {
            version: APP_VERSION.to_string(),
            config: self.config.clone(),
            indicators: self
                .config
                .indicators_for_device(&self.status.driver_id, self.status.per_key),
            effects: self.effects.clone(),
            active_effect: self.config.effect_for_device(&self.status.driver_id),
            sleep_timeout: self.sleep_timeout.clone(),
            locale: i18n::locale_map(&self.config.language),
            dark_effective: resolve_dark(self.config.ui_theme),
            active_layout: self.active_layout.to_string(),
            is_night: self.is_night,
            locks: self.locks,
            status: self.status.clone(),
            keymap: self.keymap.clone(),
            drivers: self.drivers.clone(),
            hotkey_errors: self.hotkey_errors.clone(),
            layout_names: UiSnapshot::build_layout_names(&self.config),
            paths: UiPaths {
                config_path: self.config_path.display().to_string(),
                drivers_dir: self.drivers_dir.display().to_string(),
            },
        }
    }

    /// Asynchronously schedules pushing a UI snapshot AFTER the current `APP` borrow ends.
    /// Skips posting completely when the lazy Settings window is closed in tray.
    fn request_ui_snapshot(&mut self) {
        if !SETTINGS_OPEN.load(Ordering::Relaxed) {
            return;
        }
        if !self.snapshot_pending {
            self.snapshot_pending = true;
            unsafe {
                let _ = PostMessageW(
                    Some(self.host_hwnd),
                    WM_APP_PUSH_SNAPSHOT,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    fn request_apply_appearance(&self) {
        unsafe {
            let _ = PostMessageW(
                Some(self.host_hwnd),
                WM_APP_APPLY_APPEARANCE,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    fn process_worker_events(&mut self) {
        let drained: Vec<WorkerEvent> = {
            if let Ok(mut q) = self.worker_events.lock() {
                q.drain(..).collect()
            } else {
                Vec::new()
            }
        };
        if drained.is_empty() {
            return;
        }
        let mut device_changed = false;
        for ev in drained {
            match ev {
                WorkerEvent::StatusChanged(st) => {
                    if st.driver_id != self.status.driver_id || st.per_key != self.status.per_key {
                        device_changed = true;
                    }
                    IDLE_PAUSED.store(st.idle_paused, Ordering::Relaxed);
                    self.status = st;
                    self.tray.update_status(&self.config.language, &self.status);
                }
                WorkerEvent::KeyMapChanged(km) => {
                    self.keymap = km;
                }
                WorkerEvent::EffectsCatalogChanged(effs) => {
                    self.effects = effs;
                }
                WorkerEvent::SleepTimeoutChanged(st) => {
                    self.sleep_timeout = st;
                }
                WorkerEvent::DriversCatalogChanged(list) => {
                    self.drivers = list;
                }
            }
        }
        if device_changed {
            self.push_frame_if_changed(true);
        }
        self.request_ui_snapshot();
    }

    fn handle_ui_command(&mut self, cmd: UiCommand) {
        match cmd {
            UiCommand::Ready => {
                self.request_ui_snapshot();
            }
            UiCommand::Reconnect => {
                if let Some(ref w) = self.worker {
                    let _ = w.tx.send(WorkerCommand::ForceReconnect);
                }
            }
            UiCommand::ReloadDrivers => {
                if let Some(ref w) = self.worker {
                    let _ = w.tx.send(WorkerCommand::ReloadDrivers);
                }
            }
            UiCommand::ImportLegacyDialog | UiCommand::BrowseFileForHotkey { .. } => {
                // Handled outside APP RefCell borrow in process_ipc_commands_safe()
            }
            UiCommand::SetNightHours { start, end } => {
                self.config.night_start = start.min(23);
                self.config.night_end = end.min(23);
                self.save_config();
                self.update_day_night_and_arm_timer();
                self.push_frame_if_changed(false);
                self.request_ui_snapshot();
            }
            UiCommand::SetLayoutColor { lid, color } => {
                if let Some(lp) = self.config.layouts.get_mut(&lid) {
                    lp.color = config::normalize_hex_color(&color, &lp.color);
                    self.save_config();
                    self.push_frame_if_changed(false);
                    self.request_ui_snapshot();
                }
            }
            UiCommand::SetLayoutBrightness { lid, field, value } => {
                if let Some(lp) = self.config.layouts.get_mut(&lid) {
                    let v = value.min(100);
                    if field == "day" {
                        lp.day = v;
                    } else if field == "night" {
                        lp.night = v;
                    }
                    self.save_config();
                    self.push_frame_if_changed(false);
                }
            }
            UiCommand::AddCurrentLayout => {
                if self.active_layout != 0 {
                    let lid = self.active_layout.to_string();
                    if !self.config.layouts.contains_key(&lid) {
                        let color = self.config.pick_next_palette_color();
                        self.config.layouts.insert(
                            lid,
                            config::LayoutProfile {
                                color,
                                day: DEFAULT_LAYOUT_DAY,
                                night: DEFAULT_LAYOUT_NIGHT,
                            },
                        );
                        self.save_config();
                        self.push_frame_if_changed(true);
                        self.request_ui_snapshot();
                    }
                }
            }
            UiCommand::RescanLayouts => {
                let mut detected = installed_system_layouts();
                if self.active_layout != 0 && !detected.contains(&self.active_layout) {
                    detected.push(self.active_layout);
                }
                let added = self.config.merge_system_layouts(&detected);
                if added > 0 {
                    self.save_config();
                }
                self.push_frame_if_changed(true);
                self.request_ui_snapshot();
            }
            UiCommand::DeleteLayout { lid } => {
                self.config.layouts.remove(&lid);
                self.save_config();
                self.push_frame_if_changed(true);
                self.request_ui_snapshot();
            }
            UiCommand::SetIndicatorEnabled { kind, enabled } => {
                let ind = self
                    .config
                    .indicators_mut_for_device(&self.status.driver_id, self.status.per_key);
                match kind {
                    IndicatorKind::Caps => ind.caps.enabled = enabled,
                    IndicatorKind::Num => ind.num.enabled = enabled,
                    IndicatorKind::Scroll => ind.scroll.enabled = enabled,
                }
                self.save_config();
                self.push_frame_if_changed(true);
                self.request_ui_snapshot();
            }
            UiCommand::SetIndicatorColor { kind, color } => {
                let dev_ind = self
                    .config
                    .indicators_mut_for_device(&self.status.driver_id, self.status.per_key);
                let ind = match kind {
                    IndicatorKind::Caps => &mut dev_ind.caps,
                    IndicatorKind::Num => &mut dev_ind.num,
                    IndicatorKind::Scroll => &mut dev_ind.scroll,
                };
                ind.color = config::normalize_hex_color(&color, &ind.color);
                self.save_config();
                self.push_frame_if_changed(false);
                self.request_ui_snapshot();
            }
            UiCommand::SetIndicatorKeys { kind, keys } => {
                let ind = self
                    .config
                    .indicators_mut_for_device(&self.status.driver_id, self.status.per_key);
                match kind {
                    IndicatorKind::Caps => ind.caps.keys = keys,
                    IndicatorKind::Num => ind.num.keys = keys,
                    IndicatorKind::Scroll => ind.scroll.keys = keys,
                }
                self.save_config();
                self.push_frame_if_changed(false);
                self.request_ui_snapshot();
            }
            UiCommand::SetDeviceEffect { effect_id } => {
                let eff = self.config.effect_mut_for_device(&self.status.driver_id);
                if eff.effect_id != effect_id {
                    eff.effect_id = effect_id;
                    eff.params.clear();
                    if let Some(spec) = self.effects.iter().find(|e| e.id == eff.effect_id) {
                        for p in &spec.params {
                            eff.params.insert(p.key.clone(), p.default.clone());
                        }
                    }
                    self.save_config();
                    if let Some(ref w) = self.worker {
                        let _ = w.tx.send(WorkerCommand::UpdateConfig(self.config.clone()));
                    }
                    self.push_frame_if_changed(true);
                    self.request_ui_snapshot();
                }
            }
            UiCommand::SetDeviceEffectParam { key, value } => {
                let eff = self.config.effect_mut_for_device(&self.status.driver_id);
                eff.params.insert(key, value);
                self.save_config();
                if let Some(ref w) = self.worker {
                    let _ = w.tx.send(WorkerCommand::UpdateConfig(self.config.clone()));
                }
            }
            UiCommand::ResetDeviceEffectParams => {
                let eff = self.config.effect_mut_for_device(&self.status.driver_id);
                eff.params.clear();
                if let Some(spec) = self.effects.iter().find(|e| e.id == eff.effect_id) {
                    for p in &spec.params {
                        eff.params.insert(p.key.clone(), p.default.clone());
                    }
                }
                self.save_config();
                if let Some(ref w) = self.worker {
                    let _ = w.tx.send(WorkerCommand::UpdateConfig(self.config.clone()));
                }
                self.push_frame_if_changed(true);
                self.request_ui_snapshot();
            }
            UiCommand::SetSleepTimeout { seconds } => {
                // Keep 2.4G idle keepalive pause slightly AFTER hardware LED sleep (+2s) so the
                // board turns off cleanly from the layout color without flashing onboard white first.
                if self.config.backend.idle_pause_seconds > 0 && seconds >= 30 {
                    let suggested = seconds.saturating_add(2).min(3600);
                    if self.config.backend.idle_pause_seconds != suggested {
                        self.config.backend.idle_pause_seconds = suggested;
                        self.save_config();
                        if let Some(ref w) = self.worker {
                            let _ = w.tx.send(WorkerCommand::UpdateConfig(self.config.clone()));
                        }
                    }
                }
                if let Some(ref w) = self.worker {
                    let _ = w.tx.send(WorkerCommand::SetSleepTimeout(seconds));
                }
            }
            UiCommand::PreviewFull { color } => {
                self.preview = Some(PreviewOverride::Full(color));
                self.push_frame_if_changed(false);
            }
            UiCommand::PreviewIndicator { kind, color } => {
                self.preview = Some(PreviewOverride::Indicator { kind, hex: color });
                self.push_frame_if_changed(false);
            }
            UiCommand::EndPreview => {
                if self.preview.take().is_some() {
                    self.push_frame_if_changed(false);
                }
            }
            UiCommand::SetLanguage { lang } => {
                self.config.language = if lang == "ru" { "ru".into() } else { "en".into() };
                self.save_config();
                self.tray.update_status(&self.config.language, &self.status);
                self.request_ui_snapshot();
            }
            UiCommand::SetTheme { theme } => {
                self.config.ui_theme = theme;
                self.save_config();
                self.request_apply_appearance();
                self.request_ui_snapshot();
            }
            UiCommand::SetBackdrop { backdrop } => {
                self.config.window_backdrop = backdrop;
                self.save_config();
                self.request_apply_appearance();
                self.request_ui_snapshot();
            }
            UiCommand::SetAutostart { enabled } => {
                self.config.autostart = win32::autostart::set_enabled(enabled);
                self.save_config();
                self.request_ui_snapshot();
            }
            UiCommand::SetBackendSettings {
                active_driver,
                idle_pause_seconds,
                openrgb_enabled,
                openrgb_host,
                openrgb_port,
                openrgb_device_name,
            } => {
                self.config.backend.active_driver = active_driver;
                self.config.backend.idle_pause_seconds = idle_pause_seconds;
                self.config.backend.openrgb.enabled = openrgb_enabled;
                self.config.backend.openrgb.host = openrgb_host;
                self.config.backend.openrgb.port = openrgb_port;
                self.config.backend.openrgb.device_name = openrgb_device_name;
                self.config.validate_and_normalize();
                self.save_config();
                if let Some(ref w) = self.worker {
                    let _ = w.tx.send(WorkerCommand::UpdateConfig(self.config.clone()));
                }
                self.request_ui_snapshot();
            }
            UiCommand::SaveProfile { name } => {
                let clean = name.trim().to_string();
                if !clean.is_empty() {
                    let snap = self.config.snapshot_profile();
                    self.config.profiles.insert(clean.clone(), snap);
                    self.config.active_profile = clean;
                    self.save_config();
                    self.request_ui_snapshot();
                }
            }
            UiCommand::ApplyProfile { name } => {
                if self.config.apply_profile(&name) {
                    self.save_config();
                    self.update_day_night_and_arm_timer();
                    self.push_frame_if_changed(true);
                    self.request_ui_snapshot();
                }
            }
            UiCommand::DeleteProfile { name } => {
                self.config.profiles.remove(&name);
                if self.config.active_profile == name {
                    self.config.active_profile.clear();
                }
                self.save_config();
                self.request_ui_snapshot();
            }
            UiCommand::SaveHotkeys { hotkeys } => {
                self.config.hotkeys = hotkeys;
                self.config.validate_and_normalize();
                self.save_config();
                self.reload_hotkeys();
                self.request_ui_snapshot();
            }
        }
    }

    fn shutdown(&mut self) {
        if self.preview.take().is_some() {
            self.push_frame_if_changed(true);
        }
        unsafe {
            for &id in self.hotkey_map.keys() {
                let _ = UnregisterHotKey(Some(self.host_hwnd), id);
            }
        }
        self.hotkey_map.clear();
        self._hooks = None;
        self._dev_notify = None;
        self.tray.remove();
        if let Some(w) = self.worker.take() {
            w.shutdown();
        }
    }
}

fn push_ui_snapshot_safe() {
    let has_window = SETTINGS_WIN.with(|w| w.try_borrow().map(|g| g.is_some()).unwrap_or(false));
    let snap = APP.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let app = guard.as_mut()?;
        app.snapshot_pending = false;
        if !has_window {
            return None;
        }
        Some(app.build_snapshot())
    });
    if let Some(snap) = snap {
        SETTINGS_WIN.with(|w| {
            if let Ok(guard) = w.try_borrow()
                && let Some(ref win) = *guard
            {
                win.push_snapshot(&snap);
            }
        });
    }
}

fn apply_settings_appearance_safe() {
    let params = APP.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return None;
        };
        guard
            .as_ref()
            .map(|app| (app.config.ui_theme, app.config.window_backdrop))
    });
    if let Some((theme, backdrop)) = params {
        SETTINGS_WIN.with(|w| {
            if let Ok(guard) = w.try_borrow()
                && let Some(ref win) = *guard
            {
                win.apply_appearance(theme, backdrop);
            }
        });
    }
}

/// Opens or focuses the lazy WebView2 window WITHOUT holding `APP` borrowed across COM/Win32 calls.
fn open_or_focus_settings_safe() {
    let already_open = SETTINGS_WIN.with(|w| {
        if let Ok(guard) = w.try_borrow()
            && let Some(ref win) = *guard
        {
            win.focus();
            return true;
        }
        false
    });
    if already_open {
        push_ui_snapshot_safe();
        return;
    }

    let params = APP.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let app = guard.as_mut()?;
        if app.opening_settings {
            return None;
        }
        app.opening_settings = true;
        Some((
            app.host_hwnd,
            app.config.ui_theme,
            app.config.window_backdrop,
            Arc::clone(&app.ipc_queue),
        ))
    });

    if let Some((host_hwnd, theme, backdrop, ipc_queue)) = params {
        let res = LazySettingsWindow::open(host_hwnd, theme, backdrop, ipc_queue);
        APP.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(ref mut app) = *guard
            {
                app.opening_settings = false;
            }
        });
        match res {
            Ok(win) => {
                SETTINGS_OPEN.store(true, Ordering::Relaxed);
                SETTINGS_WIN.with(|w| {
                    if let Ok(mut guard) = w.try_borrow_mut() {
                        *guard = Some(win);
                    }
                });
            }
            Err(e) => {
                log_err!("ui", "Failed to open lazy WebView2 settings window: {e:#}");
            }
        }
    }
}

/// Destroys the lazy WebView2 window WITHOUT holding `APP` or `SETTINGS_WIN` borrowed across `DestroyWindow`.
fn close_settings_safe() {
    SETTINGS_OPEN.store(false, Ordering::Relaxed);
    APP.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(ref mut app) = *guard
            && app.preview.take().is_some()
        {
            app.push_frame_if_changed(true);
        }
    });
    let win = SETTINGS_WIN.with(|w| w.try_borrow_mut().ok().and_then(|mut g| g.take()));
    if let Some(win) = win {
        win.destroy();
        log_info!("ui", "Destroyed WebView2 settings window (back to tray)");
    }
}

fn current_dialog_owner() -> Option<HWND> {
    let settings_hwnd = SETTINGS_WIN.with(|w| {
        w.try_borrow()
            .ok()
            .and_then(|g| g.as_ref().map(|win| win.hwnd()))
    });
    if settings_hwnd.is_some() {
        return settings_hwnd;
    }
    APP.with(|cell| cell.try_borrow().ok().and_then(|g| g.as_ref().map(|a| a.host_hwnd)))
}

/// Coalesces consecutive preview IPC commands so rapid slider drags never flood the worker.
fn coalesce_ipc_commands(raw: Vec<UiCommand>) -> Vec<UiCommand> {
    let mut out: Vec<UiCommand> = Vec::with_capacity(raw.len());
    for cmd in raw {
        let is_preview = matches!(
            cmd,
            UiCommand::PreviewFull { .. } | UiCommand::PreviewIndicator { .. }
        );
        if is_preview
            && out.last().is_some_and(|prev| {
                matches!(
                    prev,
                    UiCommand::PreviewFull { .. } | UiCommand::PreviewIndicator { .. }
                )
            })
        {
            *out.last_mut().unwrap() = cmd;
        } else {
            out.push(cmd);
        }
    }
    out
}

/// Drains queued WebView2 IPC commands, running modal file dialogs outside `APP` borrows.
fn process_ipc_commands_safe() {
    let raw_cmds: Vec<UiCommand> = APP.with(|cell| {
        let Ok(guard) = cell.try_borrow() else {
            return Vec::new();
        };
        let Some(ref app) = *guard else {
            return Vec::new();
        };
        if let Ok(mut q) = app.ipc_queue.lock() {
            q.drain(..).collect()
        } else {
            Vec::new()
        }
    });
    let cmds = coalesce_ipc_commands(raw_cmds);

    for cmd in cmds {
        match cmd {
            UiCommand::ImportLegacyDialog => {
                if let Some(owner) = current_dialog_owner()
                    && let Some(path) = pick_open_file(
                        owner,
                        "Import legacy rgb_config.json",
                        &[("JSON", "*.json")],
                    )
                {
                    match migration::import_legacy_file(&path) {
                        Ok(imported) => {
                            APP.with(|cell| {
                                if let Ok(mut guard) = cell.try_borrow_mut()
                                    && let Some(ref mut app) = *guard
                                {
                                    app.apply_imported_config(imported);
                                }
                            });
                        }
                        Err(e) => log_warn!("migration", "Import failed: {e:#}"),
                    }
                }
            }
            UiCommand::BrowseFileForHotkey { index } => {
                if let Some(owner) = current_dialog_owner()
                    && let Some(path) = pick_open_file(
                        owner,
                        "Select program",
                        &[("Executables", "*.exe;*.bat;*.cmd;*.lnk"), ("All files", "*.*")],
                    )
                {
                    let p_str = path.display().to_string();
                    SETTINGS_WIN.with(|w| {
                        if let Ok(guard) = w.try_borrow()
                            && let Some(ref win) = *guard
                        {
                            win.push_browse_result(index, &p_str);
                        }
                    });
                }
            }
            other => {
                APP.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(ref mut app) = *guard
                    {
                        app.handle_ui_command(other);
                    }
                });
            }
        }
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let tb_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
    if tb_msg != 0 && msg == tb_msg {
        APP.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(ref mut app) = *guard
            {
                app.tray.re_add(&app.config.language, &app.status);
            }
        });
        return LRESULT(0);
    }

    match msg {
        WM_INPUT => {
            if let Some(ev) = parse_raw_keyboard(lparam) {
                let needs_wake = IDLE_PAUSED.load(Ordering::Relaxed);
                let lock_key = is_lock_vk(ev.vkey);
                let layout_key = is_layout_switch_trigger(ev.vkey, ev.is_key_up);
                if needs_wake || lock_key || layout_key {
                    APP.with(|cell| {
                        if let Ok(mut guard) = cell.try_borrow_mut()
                            && let Some(ref mut app) = *guard
                        {
                            // Wake 2.4G keepalive immediately on ANY keyboard input if idle-paused
                            if needs_wake
                                && app.status.idle_paused
                                && let Some(ref w) = app.worker
                            {
                                IDLE_PAUSED.store(false, Ordering::Relaxed);
                                let _ = w.tx.send(WorkerCommand::WakeFromIdle);
                            }
                            if lock_key {
                                app.refresh_layout_and_locks(false, true);
                                unsafe {
                                    let _ = SetTimer(Some(hwnd), TIMER_LOCK_CHECK, LOCK_CHECK_MS, None);
                                }
                            }
                            if layout_key {
                                // Immediate 0ms check + 1ms/30ms follow-ups for async TSF/ctfmon updates
                                app.refresh_layout_and_locks(true, false);
                                unsafe {
                                    let _ = SetTimer(Some(hwnd), TIMER_LAYOUT_FAST, LAYOUT_FAST_MS, None);
                                    let _ = SetTimer(Some(hwnd), TIMER_LAYOUT_LATE, LAYOUT_LATE_MS, None);
                                }
                            }
                        }
                    });
                }
            }
            // MSDN requires calling DefWindowProcW after processing WM_INPUT to free HRAWINPUT
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        WM_APP_FOCUS_CHANGED => {
            // Distinguish real cross-window switches from same-window focus noise
            // (e.g. Win+Space language popup closing or Alt menu bar focus):
            // - Transient shell overlay (Win+Space popup, Alt+Tab switcher): ignore completely.
            // - Same top-level window (fg == last_fg_hwnd): refresh immediately (0ms + 1ms/30ms).
            // - Different top-level window (fg != last_fg_hwnd): never read at 0ms; cancel fast
            //   timers and wait for ctfmon.exe / TSF settle (55ms + 130ms) to avoid color flash.
            if let Some(fg) = current_non_transient_foreground() {
                let same_window = APP.with(|cell| {
                    if let Ok(mut guard) = cell.try_borrow_mut()
                        && let Some(ref mut app) = *guard
                    {
                        if fg == app.last_fg_hwnd {
                            app.refresh_layout_and_locks(true, false);
                            return true;
                        }
                        app.last_fg_hwnd = fg;
                    }
                    false
                });
                unsafe {
                    if same_window {
                        let _ = SetTimer(Some(hwnd), TIMER_LAYOUT_FAST, LAYOUT_FAST_MS, None);
                        let _ = SetTimer(Some(hwnd), TIMER_LAYOUT_LATE, LAYOUT_LATE_MS, None);
                    } else {
                        let _ = KillTimer(Some(hwnd), TIMER_LAYOUT_FAST);
                        let _ = KillTimer(Some(hwnd), TIMER_LAYOUT_LATE);
                        let _ = SetTimer(Some(hwnd), TIMER_FOCUS_SETTLE, FOCUS_SETTLE_MS, None);
                        let _ = SetTimer(Some(hwnd), TIMER_FOCUS_LATE, FOCUS_LATE_MS, None);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_TIMER => {
            let id = wparam.0;
            unsafe {
                let _ = KillTimer(Some(hwnd), id);
            }
            APP.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(ref mut app) = *guard
                {
                    match id {
                        TIMER_LOCK_CHECK => app.refresh_layout_and_locks(false, true),
                        TIMER_LAYOUT_FAST
                        | TIMER_LAYOUT_LATE
                        | TIMER_FOCUS_SETTLE
                        | TIMER_FOCUS_LATE => app.refresh_layout_and_locks(true, false),
                        TIMER_HOTPLUG_DEBOUNCE => {
                            if let Some(ref w) = app.worker {
                                let _ = w.tx.send(WorkerCommand::HotplugChanged);
                            }
                        }
                        TIMER_DAY_NIGHT => app.update_day_night_and_arm_timer(),
                        _ => {}
                    }
                }
            });
            return LRESULT(0);
        }
        WM_DEVICECHANGE => {
            if wparam.0 == DBT_DEVICEARRIVAL as usize
                || wparam.0 == DBT_DEVICEREMOVECOMPLETE as usize
            {
                unsafe {
                    let _ = SetTimer(Some(hwnd), TIMER_HOTPLUG_DEBOUNCE, 150, None);
                }
            }
            return LRESULT(1);
        }
        WM_POWERBROADCAST => {
            APP.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(ref mut app) = *guard
                {
                    if wparam.0 == PBT_APMSUSPEND {
                        if let Some(ref w) = app.worker {
                            let _ = w.tx.send(WorkerCommand::PowerSuspend);
                        }
                    } else if wparam.0 == PBT_APMRESUMEAUTOMATIC
                        || wparam.0 == PBT_APMRESUMESUSPEND
                    {
                        app.update_day_night_and_arm_timer();
                        if let Some(ref w) = app.worker {
                            let _ = w.tx.send(WorkerCommand::PowerResume);
                        }
                    }
                }
            });
            return LRESULT(1);
        }
        WM_TIMECHANGE => {
            APP.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(ref mut app) = *guard
                {
                    app.update_day_night_and_arm_timer();
                }
            });
            return LRESULT(0);
        }
        WM_SETTINGCHANGE => {
            apply_settings_appearance_safe();
            push_ui_snapshot_safe();
            return LRESULT(0);
        }
        WM_HOTKEY => {
            let id = wparam.0 as i32;
            APP.with(|cell| {
                if let Ok(guard) = cell.try_borrow()
                    && let Some(ref app) = *guard
                    && let Some(entry) = app.hotkey_map.get(&id)
                {
                    win32::actions::spawn_action(entry.action, entry.arg.clone());
                }
            });
            return LRESULT(0);
        }
        WM_TRAYICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                open_or_focus_settings_safe();
            } else if ev == WM_RBUTTONUP {
                let info = APP.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|g| g.as_ref().map(|a| (a.host_hwnd, a.config.language.clone())))
                });
                if let Some((host, lang)) = info {
                    TrayIcon::show_context_menu_for(host, &lang);
                }
            }
            return LRESULT(0);
        }
        WM_COMMAND => {
            let cmd_id = wparam.0 & 0xFFFF;
            match cmd_id {
                ID_TRAY_OPEN => open_or_focus_settings_safe(),
                ID_TRAY_RECONNECT => {
                    APP.with(|cell| {
                        if let Ok(guard) = cell.try_borrow()
                            && let Some(ref app) = *guard
                            && let Some(ref w) = app.worker
                        {
                            let _ = w.tx.send(WorkerCommand::ForceReconnect);
                        }
                    });
                }
                ID_TRAY_EXIT => {
                    unsafe { PostQuitMessage(0) };
                }
                _ => {}
            }
            return LRESULT(0);
        }
        WM_APP_SHOW_SETTINGS => {
            open_or_focus_settings_safe();
            return LRESULT(0);
        }
        WM_APP_WORKER_EVENT => {
            APP.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(ref mut app) = *guard
                {
                    app.process_worker_events();
                }
            });
            return LRESULT(0);
        }
        WM_APP_UI_IPC => {
            process_ipc_commands_safe();
            return LRESULT(0);
        }
        WM_APP_PUSH_SNAPSHOT => {
            push_ui_snapshot_safe();
            return LRESULT(0);
        }
        WM_APP_APPLY_APPEARANCE => {
            apply_settings_appearance_safe();
            return LRESULT(0);
        }
        WM_APP_SETTINGS_RESIZED => {
            SETTINGS_WIN.with(|w| {
                if let Ok(guard) = w.try_borrow()
                    && let Some(ref win) = *guard
                {
                    win.resize_webview();
                }
            });
            return LRESULT(0);
        }
        WM_APP_SETTINGS_CLOSED => {
            close_settings_safe();
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let start_minimized = args.iter().any(|a| a == "--minimized");
    let import_arg: Option<PathBuf> = args
        .windows(2)
        .find(|w| w[0] == "--import")
        .map(|w| PathBuf::from(&w[1]));

    // Single-instance check: if already running, signal existing instance to open settings
    let mutex_name = to_wide(SINGLE_INSTANCE_MUTEX);
    let mutex_handle = unsafe { CreateMutexW(None, false, PCWSTR(mutex_name.as_ptr())).ok() };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let cls = to_wide(HOST_CLASS);
        if let Ok(existing) = unsafe { FindWindowW(PCWSTR(cls.as_ptr()), PCWSTR::null()) }
            && !existing.0.is_null()
        {
            unsafe {
                let _ = PostMessageW(Some(existing), WM_APP_SHOW_SETTINGS, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(h) = mutex_handle {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
        return;
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let base_dir = app_dir();
    let cfg_path = base_dir.join(CONFIG_FILENAME);
    let drv_dir = drivers_dir(&base_dir);
    logging::init(&base_dir.join(LOG_FILENAME));
    log_info!(
        "main",
        "UKL Display v{APP_VERSION} starting (minimized={start_minimized}, drivers={})",
        drv_dir.display()
    );

    let system_layouts = installed_system_layouts();
    let mut cfg = if let Some(imp_path) = import_arg {
        match migration::import_legacy_file(&imp_path) {
            Ok(c) => {
                let _ = c.save_atomic(&cfg_path);
                c
            }
            Err(e) => {
                log_warn!("migration", "--import failed: {e:#}");
                Config::load_or_default(&cfg_path)
                    .unwrap_or_else(|_| Config::from_system_layouts(&system_layouts))
            }
        }
    } else if !cfg_path.exists() {
        if let Some(c) = migration::try_auto_import_adjacent(&base_dir) {
            let _ = c.save_atomic(&cfg_path);
            c
        } else {
            let c = Config::from_system_layouts(&system_layouts);
            let _ = c.save_atomic(&cfg_path);
            c
        }
    } else {
        let mut c = Config::load_or_default(&cfg_path)
            .unwrap_or_else(|_| Config::from_system_layouts(&system_layouts));
        if c.layouts.is_empty() && !system_layouts.is_empty() {
            c.merge_system_layouts(&system_layouts);
            let _ = c.save_atomic(&cfg_path);
        }
        c
    };
    cfg.autostart = win32::autostart::is_enabled();

    // Create hidden Win32 host window (handles Raw Input, WM_HOTKEY, WM_DEVICECHANGE, WM_POWERBROADCAST, Tray)
    let hmod = unsafe { GetModuleHandleW(PCWSTR::null()).expect("GetModuleHandleW") };
    let host_cls_w = to_wide(HOST_CLASS);
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hmod.into(),
            lpszClassName: PCWSTR(host_cls_w.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
    }

    // Use top-level hidden window (NOT HWND_MESSAGE) so we receive WM_POWERBROADCAST & WM_DEVICECHANGE!
    let host_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(host_cls_w.as_ptr()),
            PCWSTR(host_cls_w.as_ptr()),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hmod.into()),
            None,
        )
        .expect("CreateWindowExW host failed")
    };
    let _ = HWND_MESSAGE; // kept documented why we intentionally chose hidden top-level over HWND_MESSAGE

    let tb_w = to_wide("TaskbarCreated");
    let tb_msg = unsafe { RegisterWindowMessageW(PCWSTR(tb_w.as_ptr())) };
    TASKBAR_CREATED_MSG.store(tb_msg, Ordering::Relaxed);

    if !register_keyboard_raw_input(host_hwnd) {
        log_warn!("events", "Failed to register keyboard Raw Input");
    }
    let hooks = WinEventHooks::install(host_hwnd);
    let dev_notify = HidDeviceNotification::register(host_hwnd);
    let tray = TrayIcon::create(host_hwnd);

    let worker_events = Arc::new(Mutex::new(VecDeque::new()));
    let events_for_worker = Arc::clone(&worker_events);
    let host_raw = host_hwnd.0 as isize;
    let worker = RgbWorkerHandle::spawn(cfg.clone(), drv_dir.clone(), move |ev| {
        if let Ok(mut q) = events_for_worker.lock() {
            q.push_back(ev);
        }
        unsafe {
            let _ = PostMessageW(
                Some(HWND(host_raw as *mut _)),
                WM_APP_WORKER_EVENT,
                WPARAM(0),
                LPARAM(0),
            );
        }
    });

    let active_layout = current_layout_id()
        .or_else(|| system_layouts.first().copied())
        .unwrap_or(0);
    let locks = current_lock_states();
    let (h, _, _) = local_hms();
    let is_night = is_night_hour(h, cfg.night_start, cfg.night_end);

    let mut state = AppState {
        host_hwnd,
        config_path: cfg_path,
        drivers_dir: drv_dir,
        config: cfg,
        active_layout,
        last_fg_hwnd: current_non_transient_foreground().unwrap_or(0),
        is_night,
        locks,
        preview: None,
        last_frame: None,
        status: DeviceStatus::default(),
        keymap: KeyMap::default(),
        effects: vec![EffectSpec::static_default()],
        sleep_timeout: SleepTimeoutState::default(),
        drivers: Vec::new(),
        hotkey_map: HashMap::new(),
        hotkey_errors: Vec::new(),
        tray,
        worker: Some(worker),
        worker_events,
        ipc_queue: Arc::new(Mutex::new(VecDeque::new())),
        opening_settings: false,
        snapshot_pending: false,
        _hooks: Some(hooks),
        _dev_notify: dev_notify,
    };

    state.reload_hotkeys();
    state.update_day_night_and_arm_timer();
    state.push_frame_if_changed(true);

    APP.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });

    if !start_minimized {
        open_or_focus_settings_safe();
    }

    // Standard Win32 blocking message loop (0% CPU when idle; .0 > 0 handles -1 error safely)
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Take ownership BEFORE calling destroy/shutdown so RefCell guards are dropped first!
    let win = SETTINGS_WIN.with(|w| w.borrow_mut().take());
    if let Some(win) = win {
        win.destroy();
    }
    let app = APP.with(|cell| cell.borrow_mut().take());
    if let Some(mut app) = app {
        app.shutdown();
    }

    unsafe {
        CoUninitialize();
        if let Some(h) = mutex_handle {
            let _ = CloseHandle(h);
        }
    }
}

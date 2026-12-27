//! Dedicated RGB worker thread: manages Lua HID drivers, optional OpenRGB TCP client,
//! strict AsyncHidReader lifecycle, OS suspend/resume, and wireless idle keepalive pause.

use crate::backend::lua_driver::LuaDriverRegistry;
use crate::backend::openrgb::OpenRgbClient;
use crate::backend::{RgbBackend, TransportSpec, WorkerCommand, WorkerEvent};
use crate::config::Config;
use crate::hid::{AsyncHidReader, HidIo, WinHidDevice, enumerate_hid};
use crate::model::{
    ConnectionState, DeviceStatus, EffectSpec, RenderFrame, SleepTimeoutState, TransportKind,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

struct ActiveLuaConn {
    driver_idx: usize,
    transport: TransportSpec,
    device_path: String,
    device: WinHidDevice,
    async_reader: Option<AsyncHidReader>,
    online: bool,
    battery_pct: Option<u8>,
    charging: Option<bool>,
    sleep_timeout_secs: Option<u32>,
}

impl ActiveLuaConn {
    fn is_reader_healthy(&self) -> bool {
        if !self.transport.async_events {
            return true;
        }
        self.async_reader
            .as_ref()
            .is_some_and(|r| r.is_alive())
    }

    /// Strictly stop + join AsyncHidReader BEFORE any synchronous hid.read, reconnect, or drop!
    fn stop_async_reader(&mut self) {
        if let Some(reader) = self.async_reader.take() {
            reader.stop();
        }
        self.device.set_async_reader_active(false);
    }

    fn start_async_reader_if_needed(&mut self, tx_self: &Sender<WorkerCommand>) {
        if !self.transport.async_events || self.async_reader.is_some() {
            return;
        }
        let Some(raw_h) = self.device.raw_handle_for_async() else {
            return;
        };
        let pkt_len = self.transport.input_len.unwrap_or(20) as usize;
        self.device.set_async_reader_active(true);
        let tx_pkt = tx_self.clone();
        let tx_disc = tx_self.clone();
        match AsyncHidReader::start(
            raw_h,
            pkt_len,
            move |pkt| {
                let _ = tx_pkt.send(WorkerCommand::HidPushPacket(pkt));
            },
            move || {
                let _ = tx_disc.send(WorkerCommand::HidReaderDisconnected);
            },
        ) {
            Ok(reader) => {
                self.async_reader = Some(reader);
            }
            Err(e) => {
                self.device.set_async_reader_active(false);
                crate::log_warn!("worker", "Failed to start AsyncHidReader: {e:#}");
            }
        }
    }
}

impl Drop for ActiveLuaConn {
    fn drop(&mut self) {
        self.stop_async_reader();
    }
}

enum ActiveBackend {
    None,
    Lua(ActiveLuaConn),
    OpenRgb(OpenRgbClient),
}

pub struct RgbWorkerHandle {
    pub tx: Sender<WorkerCommand>,
    stop_flag: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl RgbWorkerHandle {
    pub fn spawn<F>(
        initial_config: Config,
        drivers_dir: PathBuf,
        on_event: F,
    ) -> Self
    where
        F: Fn(WorkerEvent) + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<WorkerCommand>();
        let tx_self = tx.clone();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);

        let join = thread::Builder::new()
            .name("rgb-worker".into())
            .spawn(move || {
                let mut runner = WorkerRunner {
                    cfg: initial_config,
                    drivers_dir,
                    registry: LuaDriverRegistry {
                        drivers: Vec::new(),
                        summaries: Vec::new(),
                    },
                    active: ActiveBackend::None,
                    desired_frame: None,
                    last_sent_frame: None,
                    frame_dirty: false,
                    last_tx: None,
                    effect_epoch: Instant::now(),
                    retry_at: None,
                    retry_attempts: 0,
                    last_error: None,
                    idle_paused: false,
                    suspended: false,
                    last_status: DeviceStatus::default(),
                    stop_flag: stop_clone,
                    tx_self,
                    on_event: Box::new(on_event),
                };
                runner.run(rx);
            })
            .expect("Failed to spawn rgb-worker thread");

        Self {
            tx,
            stop_flag,
            join: Some(join),
        }
    }

    pub fn shutdown(mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _ = self.tx.send(WorkerCommand::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

struct WorkerRunner {
    cfg: Config,
    drivers_dir: PathBuf,
    registry: LuaDriverRegistry,
    active: ActiveBackend,
    desired_frame: Option<RenderFrame>,
    last_sent_frame: Option<RenderFrame>,
    frame_dirty: bool,
    last_tx: Option<Instant>,
    effect_epoch: Instant,
    retry_at: Option<Instant>,
    retry_attempts: u8,
    last_error: Option<String>,
    idle_paused: bool,
    suspended: bool,
    last_status: DeviceStatus,
    stop_flag: Arc<AtomicBool>,
    tx_self: Sender<WorkerCommand>,
    on_event: Box<dyn Fn(WorkerEvent) + Send>,
}

/// Result of draining all currently queued worker commands with strict latest-wins frame coalescing.
struct CoalescedBatch {
    shutdown: bool,
    control: Vec<WorkerCommand>,
    latest_frame: Option<Option<RenderFrame>>,
    was_timeout: bool,
}

fn coalesce_batch(first: Option<WorkerCommand>, rx: &Receiver<WorkerCommand>) -> CoalescedBatch {
    let mut batch = CoalescedBatch {
        shutdown: false,
        control: Vec::new(),
        latest_frame: None,
        was_timeout: first.is_none(),
    };

    let mut push_cmd = |cmd: WorkerCommand| match cmd {
        WorkerCommand::Shutdown => {
            batch.shutdown = true;
        }
        WorkerCommand::ApplyFrame(frame) => {
            // Strict latest-wins: discard all intermediate frames/previews
            batch.latest_frame = Some(frame);
        }
        other => {
            batch.control.push(other);
        }
    };

    if let Some(c) = first {
        push_cmd(c);
    }
    while let Ok(c) = rx.try_recv() {
        batch.was_timeout = false;
        push_cmd(c);
    }
    batch
}

impl WorkerRunner {
    fn run(&mut self, rx: Receiver<WorkerCommand>) {
        self.reload_drivers();
        self.discover_and_connect(false);

        loop {
            // Flush pending dirty frame as soon as transport pacing window opens,
            // re-draining the channel right before TX so we always transmit the freshest frame!
            if self.can_send_frame_now() {
                if self.drain_and_apply_pending(&rx) {
                    self.disconnect_active(true);
                    break;
                }
                if self.can_send_frame_now() {
                    self.send_desired_frame(true);
                }
            }

            let timeout = self.next_wait_timeout();
            let first = match timeout {
                None => match rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => break,
                },
                Some(dur) => match rx.recv_timeout(dur) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
            };

            let batch = coalesce_batch(first, &rx);
            if batch.shutdown {
                self.disconnect_active(true);
                break;
            }
            self.apply_batch(batch.control, batch.latest_frame);

            if batch.was_timeout && !self.suspended {
                if let Some(deadline) = self.retry_at
                    && Instant::now() >= deadline
                {
                    self.retry_at = None;
                    self.discover_and_connect(true);
                } else if !self.frame_dirty {
                    // Keepalive wake-up (ONLY armed while connected & not idle!)
                    self.on_keepalive_tick();
                }
            }
        }
    }

    fn drain_and_apply_pending(&mut self, rx: &Receiver<WorkerCommand>) -> bool {
        let batch = coalesce_batch(None, rx);
        if batch.shutdown {
            return true;
        }
        if !batch.control.is_empty() || batch.latest_frame.is_some() {
            self.apply_batch(batch.control, batch.latest_frame);
        }
        false
    }

    fn apply_batch(
        &mut self,
        control: Vec<WorkerCommand>,
        latest_frame: Option<Option<RenderFrame>>,
    ) {
        for cmd in control {
            self.handle_control_command(cmd);
        }
        if let Some(frame) = latest_frame {
            let changed = self.desired_frame != frame;
            self.desired_frame = frame;
            if !self.suspended && self.idle_paused && changed {
                // A new frame (layout switch via mouse click or live color preview) wakes from idle_pause!
                self.idle_paused = false;
                self.emit_status();
            }
            if self.desired_frame != self.last_sent_frame {
                self.frame_dirty = self.desired_frame.is_some();
            } else {
                self.frame_dirty = false;
            }
        }
    }

    fn handle_control_command(&mut self, cmd: WorkerCommand) {
        match cmd {
            WorkerCommand::UpdateConfig(new_cfg) => {
                let backend_changed = self.cfg.backend != new_cfg.backend;
                let active_drv_id = match &self.active {
                    ActiveBackend::Lua(conn) => {
                        Some(self.registry.drivers[conn.driver_idx].id.clone())
                    }
                    _ => None,
                };
                let old_eff = active_drv_id
                    .as_deref()
                    .map(|id| self.cfg.effect_for_device(id));
                let new_eff = active_drv_id
                    .as_deref()
                    .map(|id| new_cfg.effect_for_device(id));
                self.cfg = new_cfg;
                if backend_changed && !self.suspended {
                    self.retry_attempts = 0;
                    self.discover_and_connect(true);
                } else if old_eff != new_eff {
                    if old_eff.as_ref().map(|e| &e.effect_id)
                        != new_eff.as_ref().map(|e| &e.effect_id)
                    {
                        self.effect_epoch = Instant::now();
                    }
                    self.idle_paused = false;
                    self.last_sent_frame = None;
                    if self.desired_frame.is_some() {
                        self.frame_dirty = true;
                    }
                }
            }
            WorkerCommand::HotplugChanged => {
                if !self.suspended {
                    self.retry_attempts = 0;
                    self.discover_and_connect(false);
                }
            }
            WorkerCommand::HidReaderDisconnected => {
                if !self.suspended {
                    crate::log_info!("worker", "AsyncHidReader detached — re-probing");
                    self.retry_attempts = 0;
                    self.discover_and_connect(true);
                }
            }
            WorkerCommand::ForceReconnect => {
                if !self.suspended {
                    self.idle_paused = false;
                    self.retry_attempts = 0;
                    self.last_error = None;
                    self.discover_and_connect(true);
                }
            }
            WorkerCommand::ReloadDrivers => {
                self.disconnect_active(true);
                self.reload_drivers();
                if !self.suspended {
                    self.retry_attempts = 0;
                    self.discover_and_connect(true);
                }
            }
            WorkerCommand::WakeFromIdle => {
                if self.idle_paused && !self.suspended {
                    self.idle_paused = false;
                    self.emit_status();
                    if self.desired_frame.is_some() {
                        self.frame_dirty = true;
                    }
                }
            }
            WorkerCommand::SetSleepTimeout(seconds) => {
                self.handle_set_sleep_timeout(seconds);
            }
            WorkerCommand::PowerSuspend => {
                crate::log_info!("worker", "OS suspend: stopping AsyncHidReader & closing HID");
                self.suspended = true;
                self.retry_at = None;
                self.disconnect_active(false);
                self.emit_status();
            }
            WorkerCommand::PowerResume => {
                crate::log_info!("worker", "OS resume: re-probing devices");
                self.suspended = false;
                self.idle_paused = false;
                self.retry_attempts = 0;
                self.discover_and_connect(true);
                // On Modern Standby (S0ix), USB HID bus may take 1-2s to re-enumerate
                if matches!(self.active, ActiveBackend::None) {
                    self.schedule_retry();
                }
            }
            WorkerCommand::HidPushPacket(pkt) => {
                self.handle_hid_push(&pkt);
            }
            WorkerCommand::ApplyFrame(_) | WorkerCommand::Shutdown => {}
        }
    }

    fn remaining_frame_pacing(&self) -> Duration {
        let min_gap_ms = match &self.active {
            ActiveBackend::Lua(conn) if conn.online => conn.transport.min_frame_gap_ms,
            _ => 0,
        };
        if min_gap_ms == 0 {
            return Duration::ZERO;
        }
        match self.last_tx {
            Some(prev) => Duration::from_millis(min_gap_ms).saturating_sub(prev.elapsed()),
            None => Duration::ZERO,
        }
    }

    fn is_transport_ready_for_tx(&self) -> bool {
        if self.suspended || self.idle_paused || self.desired_frame.is_none() {
            return false;
        }
        match &self.active {
            ActiveBackend::Lua(conn) => conn.online,
            ActiveBackend::OpenRgb(_) => true,
            ActiveBackend::None => false,
        }
    }

    fn can_send_frame_now(&self) -> bool {
        self.frame_dirty
            && self.is_transport_ready_for_tx()
            && self.remaining_frame_pacing().is_zero()
    }

    fn reload_drivers(&mut self) {
        self.registry =
            LuaDriverRegistry::load_from_dir(&self.drivers_dir, Arc::clone(&self.stop_flag));
        (self.on_event)(WorkerEvent::DriversCatalogChanged(
            self.registry.summaries.clone(),
        ));
    }

    fn disconnect_active(&mut self, call_restore: bool) {
        let prev = std::mem::replace(&mut self.active, ActiveBackend::None);
        match prev {
            ActiveBackend::Lua(mut conn) => {
                // Strictly stop AsyncHidReader BEFORE restore/drop
                conn.stop_async_reader();
                if call_restore
                    && let Some(drv) = self.registry.drivers.get(conn.driver_idx)
                {
                    let _ = drv.restore(&conn.transport.id, &conn.device);
                }
            }
            ActiveBackend::OpenRgb(mut client) => {
                if call_restore {
                    let _ = client.restore();
                }
            }
            ActiveBackend::None => {}
        }
        self.last_tx = None;
        self.last_sent_frame = None;
    }

    fn discover_and_connect(&mut self, force: bool) {
        // Before touching HID, check if we already have the highest-priority valid transport
        let hid_list = enumerate_hid();
        let wanted = self.cfg.backend.active_driver.clone();

        // Build ordered candidates: (priority, driver_idx, transport, device_path)
        let mut candidates: Vec<(u32, usize, TransportSpec, String)> = Vec::new();
        if wanted != "openrgb" {
            for (d_idx, drv) in self.registry.drivers.iter().enumerate() {
                if wanted != "auto" && drv.id != wanted {
                    continue;
                }
                for tr in &drv.transports {
                    for dev in &hid_list {
                        if dev.vid != tr.vid || dev.pid != tr.pid {
                            continue;
                        }
                        if tr.usage_page.is_some_and(|up| dev.usage_page != up) {
                            continue;
                        }
                        if tr.usage.is_some_and(|u| dev.usage != u) {
                            continue;
                        }
                        if tr.input_len.is_some_and(|n| dev.input_len != n) {
                            continue;
                        }
                        if tr.output_len.is_some_and(|n| dev.output_len != n) {
                            continue;
                        }
                        if tr.feature_len.is_some_and(|n| dev.feature_len != n) {
                            continue;
                        }
                        candidates.push((tr.priority, d_idx, tr.clone(), dev.path.clone()));
                    }
                }
            }
        }
        candidates.sort_by_key(|c| c.0);

        // If already connected to the exact same top candidate and reader is healthy, keep it
        if !force
            && let ActiveBackend::Lua(ref conn) = self.active
            && let Some((_, top_d, top_tr, top_path)) = candidates.first()
            && conn.driver_idx == *top_d
            && conn.transport.id == top_tr.id
            && conn.device_path == *top_path
            && conn.is_reader_healthy()
        {
            return;
        }

        // Always stop active AsyncHidReader & drop old handles BEFORE opening/probing!
        self.disconnect_active(false);
        self.retry_at = None;
        self.last_error = None;

        let mut standby_conn: Option<ActiveLuaConn> = None;
        let mut had_probe_failure = false;

        for (_, d_idx, tr, path) in candidates {
            let Ok(dev) = WinHidDevice::open(&path) else {
                had_probe_failure = true;
                continue;
            };
            let drv = &self.registry.drivers[d_idx];
            match drv.probe(&tr.id, &dev) {
                Ok(outcome) if outcome.ok => {
                    if outcome.online {
                        if let Err(e) = drv.init(&tr.id, &dev) {
                            crate::log_warn!("worker", "Driver '{}' init failed: {e:#}", drv.id);
                            had_probe_failure = true;
                            continue;
                        }
                        let sleep_timeout_secs = if drv.sleep_timeout_spec_for(&tr.id).is_some() {
                            match drv.get_sleep_timeout(&tr.id, &dev) {
                                Ok(v) => v,
                                Err(e) => {
                                    crate::log_warn!(
                                        "worker",
                                        "Driver '{}' get_sleep_timeout failed: {e:#}",
                                        drv.id
                                    );
                                    None
                                }
                            }
                        } else {
                            None
                        };
                        let mut conn = ActiveLuaConn {
                            driver_idx: d_idx,
                            transport: tr,
                            device_path: path,
                            device: dev,
                            async_reader: None,
                            online: true,
                            battery_pct: outcome.battery,
                            charging: outcome.charging,
                            sleep_timeout_secs,
                        };
                        // Start AsyncHidReader STRICTLY AFTER probe(), init(), and get_sleep_timeout()!
                        conn.start_async_reader_if_needed(&self.tx_self);
                        let km = drv.keymap.clone();
                        let effs = drv.effects.clone();
                        crate::log_info!(
                            "worker",
                            "Connected '{}' via '{}' (online=true, battery={:?}, charging={:?}, sleep_s={:?})",
                            drv.id,
                            conn.transport.id,
                            conn.battery_pct,
                            conn.charging,
                            conn.sleep_timeout_secs
                        );
                        self.active = ActiveBackend::Lua(conn);
                        self.effect_epoch = Instant::now();
                        self.retry_attempts = 0;
                        (self.on_event)(WorkerEvent::KeyMapChanged(km));
                        (self.on_event)(WorkerEvent::EffectsCatalogChanged(effs));
                        self.emit_sleep_timeout();
                        self.emit_status();
                        // allow_reprobe = false breaks any mutual recursion with discover_and_connect!
                        self.send_desired_frame(false);
                        return;
                    } else if tr.async_events && standby_conn.is_none() {
                        // Keep offline 2.4G dongle open in standby so AsyncHidReader catches wake!
                        let mut conn = ActiveLuaConn {
                            driver_idx: d_idx,
                            transport: tr,
                            device_path: path,
                            device: dev,
                            async_reader: None,
                            online: false,
                            battery_pct: outcome.battery,
                            charging: outcome.charging,
                            sleep_timeout_secs: None,
                        };
                        conn.start_async_reader_if_needed(&self.tx_self);
                        crate::log_info!(
                            "worker",
                            "Standby '{}' via '{}' (online=false, waiting for async wake)",
                            drv.id,
                            conn.transport.id
                        );
                        standby_conn = Some(conn);
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    had_probe_failure = true;
                    crate::log_warn!("worker", "probe({}, {}) err: {e:#}", drv.id, tr.id);
                }
            }
        }

        // Optional OpenRGB TCP fallback (STRICTLY skipped if openrgb.enabled == false!)
        if self.cfg.backend.openrgb.enabled && (wanted == "auto" || wanted == "openrgb") {
            let ocfg = &self.cfg.backend.openrgb;
            match OpenRgbClient::connect(&ocfg.host, ocfg.port, &ocfg.device_name) {
                Ok(client) => {
                    let km = client.keymap();
                    self.active = ActiveBackend::OpenRgb(client);
                    self.retry_attempts = 0;
                    (self.on_event)(WorkerEvent::KeyMapChanged(km));
                    (self.on_event)(WorkerEvent::EffectsCatalogChanged(vec![
                        EffectSpec::static_default(),
                    ]));
                    self.emit_sleep_timeout();
                    self.emit_status();
                    self.send_desired_frame(false);
                    return;
                }
                Err(e) => {
                    crate::log_warn!("openrgb", "OpenRGB TCP connect failed: {e:#}");
                }
            }
        }

        // Fall back to standby 2.4G dongle (listening for 0x0A [02 01] online push)
        if let Some(conn) = standby_conn {
            let km = self.registry.drivers[conn.driver_idx].keymap.clone();
            let effs = self.registry.drivers[conn.driver_idx].effects.clone();
            self.active = ActiveBackend::Lua(conn);
            (self.on_event)(WorkerEvent::KeyMapChanged(km));
            (self.on_event)(WorkerEvent::EffectsCatalogChanged(effs));
            if had_probe_failure {
                // E.g. USB-C just arrived and wasn't ready for 0x84 yet — retry shortly
                self.schedule_retry();
            }
        } else {
            (self.on_event)(WorkerEvent::EffectsCatalogChanged(vec![
                EffectSpec::static_default(),
            ]));
            if had_probe_failure {
                self.schedule_retry();
            }
        }
        self.emit_sleep_timeout();
        self.emit_status();
    }

    fn handle_hid_push(&mut self, pkt: &[u8]) {
        let mut became_online = false;
        let mut status_dirty = false;

        if let ActiveBackend::Lua(ref mut conn) = self.active {
            let drv = &self.registry.drivers[conn.driver_idx];
            match drv.on_event(&conn.transport.id, pkt) {
                Ok(Some(ev)) => {
                    if let Some(on) = ev.online
                        && on != conn.online
                    {
                        conn.online = on;
                        became_online = on;
                        status_dirty = true;
                        crate::log_info!("worker", "Async HID online -> {on}");
                    }
                    if let Some(bat) = ev.battery
                        && conn.battery_pct != Some(bat)
                    {
                        conn.battery_pct = Some(bat);
                        status_dirty = true;
                    }
                    if let Some(chg) = ev.charging
                        && conn.charging != Some(chg)
                    {
                        conn.charging = Some(chg);
                        status_dirty = true;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    crate::log_warn!("worker", "Lua on_event error: {e:#}");
                }
            }
        }

        if became_online {
            self.idle_paused = false;
        }
        if status_dirty {
            self.emit_status();
            self.emit_sleep_timeout();
        }
        if became_online && !self.suspended {
            // Stop AsyncHidReader BEFORE invoking driver's on_reconnect / get_sleep_timeout
            // (prevents concurrent hid.read race)
            let mut sleep_updated = false;
            if let ActiveBackend::Lua(ref mut conn) = self.active {
                let drv = &self.registry.drivers[conn.driver_idx];
                let need_reconnect = drv.has_on_reconnect();
                let need_sleep = conn.sleep_timeout_secs.is_none()
                    && drv.sleep_timeout_spec_for(&conn.transport.id).is_some();
                if need_reconnect || need_sleep {
                    conn.stop_async_reader();
                    if need_reconnect
                        && let Err(e) = drv.on_reconnect(&conn.transport.id, &conn.device)
                    {
                        crate::log_warn!("worker", "Lua on_reconnect error: {e:#}");
                    }
                    if need_sleep {
                        match drv.get_sleep_timeout(&conn.transport.id, &conn.device) {
                            Ok(v) => {
                                conn.sleep_timeout_secs = v;
                                sleep_updated = true;
                            }
                            Err(e) => {
                                crate::log_warn!("worker", "Lua get_sleep_timeout error: {e:#}");
                            }
                        }
                    }
                    conn.start_async_reader_if_needed(&self.tx_self);
                }
            }
            if sleep_updated {
                self.emit_sleep_timeout();
            }
            if self.desired_frame.is_some() {
                self.frame_dirty = true;
            }
        }
    }

    fn handle_set_sleep_timeout(&mut self, seconds: u32) {
        if self.suspended {
            return;
        }
        let mut updated = false;
        if let ActiveBackend::Lua(ref mut conn) = self.active
            && conn.online
        {
            let drv = &self.registry.drivers[conn.driver_idx];
            if drv.sleep_timeout_spec_for(&conn.transport.id).is_some() {
                // Strictly stop AsyncHidReader BEFORE synchronous read-modify-write!
                conn.stop_async_reader();
                match drv.set_sleep_timeout(&conn.transport.id, &conn.device, seconds) {
                    Ok(()) => {
                        conn.sleep_timeout_secs = Some(seconds);
                        updated = true;
                        crate::log_info!(
                            "worker",
                            "Updated '{}' ({}) hardware sleep timeout to {}s",
                            drv.id,
                            conn.transport.id,
                            seconds
                        );
                    }
                    Err(e) => {
                        crate::log_warn!(
                            "worker",
                            "Failed to set sleep timeout ({}s) on '{}': {e:#}",
                            seconds,
                            drv.id
                        );
                    }
                }
                conn.start_async_reader_if_needed(&self.tx_self);
            }
        }
        if updated {
            self.emit_sleep_timeout();
            if self.desired_frame.is_some() {
                self.frame_dirty = true;
            }
        }
    }

    fn emit_sleep_timeout(&self) {
        let state = match &self.active {
            ActiveBackend::Lua(conn) => {
                let drv = &self.registry.drivers[conn.driver_idx];
                if let Some(ref spec) = drv.sleep_timeout
                    && !spec.options.is_empty()
                {
                    let on_supported_transport = spec.supports_transport(&conn.transport.id);
                    let available = conn.online && on_supported_transport;
                    let required_transport = if !on_supported_transport {
                        spec.transports.first().map(|req_id| {
                            match drv.transports.iter().find(|t| t.id == *req_id).map(|t| t.kind) {
                                Some(TransportKind::Wireless) => "2.4 GHz".to_string(),
                                Some(TransportKind::Wired) => "USB".to_string(),
                                _ => req_id.clone(),
                            }
                        })
                    } else {
                        None
                    };
                    SleepTimeoutState {
                        supported: true,
                        available,
                        required_transport,
                        current_seconds: if available {
                            conn.sleep_timeout_secs
                        } else {
                            None
                        },
                        options: spec.options.clone(),
                    }
                } else {
                    SleepTimeoutState::default()
                }
            }
            _ => SleepTimeoutState::default(),
        };
        (self.on_event)(WorkerEvent::SleepTimeoutChanged(state));
    }

    fn schedule_retry(&mut self) {
        if self.retry_attempts >= 4 {
            return;
        }
        let delay_secs = match self.retry_attempts {
            0 => 2,
            1 => 4,
            2 => 8,
            _ => 15,
        };
        self.retry_attempts = self.retry_attempts.saturating_add(1);
        self.retry_at = Some(Instant::now() + Duration::from_secs(delay_secs));
    }

    fn on_keepalive_tick(&mut self) {
        // Before sending wireless keepalive, check one-shot GetLastInputInfo() (includes mouse!)
        if let ActiveBackend::Lua(ref conn) = self.active
            && conn.online
            && conn.transport.idle_pause
            && self.cfg.backend.idle_pause_seconds > 0
        {
            let idle_s = system_idle_seconds();
            if idle_s >= self.cfg.backend.idle_pause_seconds as f64 {
                if !self.idle_paused {
                    crate::log_info!(
                        "worker",
                        "Entering 2.4G idle keepalive pause after {idle_s:.1}s (letting radio sleep)"
                    );
                    self.idle_paused = true;
                    self.emit_status();
                }
                return;
            }
        }
        self.send_desired_frame(true);
    }

    fn active_animated_effect(
        &self,
    ) -> Option<(String, u32, BTreeMap<String, serde_json::Value>)> {
        let ActiveBackend::Lua(conn) = &self.active else {
            return None;
        };
        if !conn.online {
            return None;
        }
        let drv = &self.registry.drivers[conn.driver_idx];
        let eff_cfg = self.cfg.effect_for_device(&drv.id);
        if eff_cfg.effect_id == "static" {
            return None;
        }
        let spec = drv.effect_spec(&eff_cfg.effect_id)?;
        let is_wireless = conn.transport.kind == TransportKind::Wireless;
        if is_wireless {
            let ws = eff_cfg
                .params
                .get("wireless_static")
                .and_then(|v| v.as_bool())
                .or_else(|| {
                    spec.params
                        .iter()
                        .find(|p| p.key == "wireless_static")
                        .and_then(|p| p.default.as_bool())
                })
                .unwrap_or(false);
            if ws {
                return None;
            }
        }
        let fps = if is_wireless {
            spec.fps_wireless.unwrap_or(spec.fps)
        } else {
            spec.fps
        };
        if fps == 0 {
            return None;
        }
        Some((eff_cfg.effect_id, fps, eff_cfg.params))
    }

    fn send_desired_frame(&mut self, allow_reprobe: bool) {
        let Some(frame) = self.desired_frame.clone() else {
            self.frame_dirty = false;
            return;
        };

        let animated = self.active_animated_effect();
        let elapsed_ms = self.effect_epoch.elapsed().as_millis() as u64;

        let tx_res: Option<anyhow::Result<()>> = match &mut self.active {
            ActiveBackend::Lua(conn) => {
                if !conn.online {
                    return;
                }
                let drv = &self.registry.drivers[conn.driver_idx];
                let r = if let Some((ref eff_id, _, ref params)) = animated {
                    match &frame {
                        RenderFrame::Solid(rgb) => drv.render_effect(
                            &conn.transport.id,
                            &conn.device,
                            eff_id,
                            params,
                            elapsed_ms,
                            *rgb,
                            &[],
                        ),
                        RenderFrame::PerKey { base, overlays } => drv.render_effect(
                            &conn.transport.id,
                            &conn.device,
                            eff_id,
                            params,
                            elapsed_ms,
                            *base,
                            overlays,
                        ),
                    }
                } else {
                    match &frame {
                        RenderFrame::Solid(rgb) => {
                            drv.set_color(&conn.transport.id, &conn.device, *rgb)
                        }
                        RenderFrame::PerKey { base, overlays } => {
                            drv.set_keys(&conn.transport.id, &conn.device, *base, overlays)
                        }
                    }
                };
                Some(r)
            }
            ActiveBackend::OpenRgb(client) => {
                let r = match &frame {
                    RenderFrame::Solid(rgb) => client.apply_solid(*rgb),
                    RenderFrame::PerKey { base, overlays } => client.apply_per_key(*base, overlays),
                };
                Some(r)
            }
            ActiveBackend::None => None,
        };

        match tx_res {
            Some(Ok(())) => {
                self.last_tx = Some(Instant::now());
                self.last_sent_frame = Some(frame);
                self.frame_dirty = false;
                self.retry_attempts = 0;
                if self.last_error.take().is_some() {
                    self.emit_status();
                }
            }
            Some(Err(e)) => {
                self.last_sent_frame = None;
                if allow_reprobe {
                    crate::log_warn!("worker", "Frame TX error: {e:#}; re-probing once");
                    // discover_and_connect calls send_desired_frame(false), preventing recursion
                    self.discover_and_connect(true);
                } else {
                    crate::log_warn!("worker", "Frame TX failed after re-probe: {e:#}; backing off");
                    self.frame_dirty = false;
                    self.last_error = Some(e.to_string());
                    self.schedule_retry();
                    self.emit_status();
                }
            }
            None => {}
        }
    }

    fn next_wait_timeout(&self) -> Option<Duration> {
        if self.suspended {
            return None; // Sleep indefinitely on channel -> 0% CPU!
        }
        let mut best: Option<Duration> = None;
        if let Some(deadline) = self.retry_at {
            let rem = deadline
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(10));
            best = Some(rem);
        }
        // Non-blocking pacing wake-up for a pending dirty frame (never blocks channel draining!)
        if self.frame_dirty && self.is_transport_ready_for_tx() {
            let pacing = self.remaining_frame_pacing().max(Duration::from_millis(1));
            best = Some(match best {
                Some(b) => b.min(pacing),
                None => pacing,
            });
        }
        if !self.idle_paused && self.desired_frame.is_some() {
            let interval_ms = if let Some((_, fps, _)) = self.active_animated_effect() {
                let min_gap = match &self.active {
                    ActiveBackend::Lua(conn) => conn.transport.min_frame_gap_ms,
                    _ => 20,
                };
                Some((1000 / (fps.max(1) as u64)).max(min_gap).max(16))
            } else {
                match &self.active {
                    ActiveBackend::Lua(conn) if conn.online && conn.transport.keepalive_ms > 0 => {
                        Some(conn.transport.keepalive_ms)
                    }
                    ActiveBackend::OpenRgb(_) => Some(10_000),
                    _ => None,
                }
            };
            if let Some(ms) = interval_ms {
                let period = Duration::from_millis(ms);
                let rem = match self.last_tx {
                    None => Duration::from_millis(10),
                    Some(prev) => period
                        .saturating_sub(prev.elapsed())
                        .max(Duration::from_millis(5)),
                };
                best = Some(match best {
                    Some(b) => b.min(rem),
                    None => rem,
                });
            }
        }
        best
    }

    fn emit_status(&mut self) {
        let status = match &self.active {
            ActiveBackend::None => DeviceStatus {
                state: if self.suspended {
                    ConnectionState::Sleeping
                } else if self.last_error.is_some() {
                    ConnectionState::Error
                } else {
                    ConnectionState::Waiting
                },
                last_error: self.last_error.clone(),
                ..Default::default()
            },
            ActiveBackend::Lua(conn) => {
                let drv = &self.registry.drivers[conn.driver_idx];
                let state = if self.suspended || self.idle_paused {
                    ConnectionState::Sleeping
                } else if self.last_error.is_some() {
                    ConnectionState::Error
                } else if conn.online {
                    ConnectionState::Connected
                } else {
                    ConnectionState::Offline
                };
                DeviceStatus {
                    driver_id: drv.id.clone(),
                    driver_name: drv.name.clone(),
                    transport_id: conn.transport.id.clone(),
                    transport_kind: conn.transport.kind,
                    state,
                    per_key: drv.per_key,
                    battery_pct: conn.battery_pct,
                    charging: conn.charging,
                    last_error: self.last_error.clone(),
                    idle_paused: self.idle_paused,
                }
            }
            ActiveBackend::OpenRgb(client) => DeviceStatus {
                driver_id: "openrgb".into(),
                driver_name: client.name().to_string(),
                transport_id: "tcp".into(),
                transport_kind: TransportKind::Tcp,
                state: if self.last_error.is_some() {
                    ConnectionState::Error
                } else {
                    ConnectionState::Connected
                },
                per_key: true,
                battery_pct: None,
                charging: None,
                last_error: self.last_error.clone(),
                idle_paused: false,
            },
        };
        if status != self.last_status {
            self.last_status = status.clone();
            (self.on_event)(WorkerEvent::StatusChanged(status));
        }
    }
}

/// One-shot Win32 idle time (covers both keyboard AND mouse without mouse Raw Input spam).
pub fn system_idle_seconds() -> f64 {
    unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut lii).as_bool() {
            let elapsed_ms = GetTickCount().wrapping_sub(lii.dwTime);
            elapsed_ms as f64 / 1000.0
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Rgb;

    #[test]
    fn coalesce_batch_keeps_only_latest_frame_and_preserves_control_cmds() {
        let (tx, rx) = mpsc::channel();
        for r in 1u8..=100 {
            tx.send(WorkerCommand::ApplyFrame(Some(RenderFrame::Solid(
                Rgb::new(r, 10, 20),
            ))))
            .unwrap();
            if r == 50 {
                tx.send(WorkerCommand::HotplugChanged).unwrap();
            }
        }
        tx.send(WorkerCommand::WakeFromIdle).unwrap();

        let first = rx.try_recv().ok();
        let batch = coalesce_batch(first, &rx);
        assert!(!batch.shutdown);
        assert!(!batch.was_timeout);
        assert_eq!(batch.control.len(), 2);
        assert_eq!(
            batch.latest_frame,
            Some(Some(RenderFrame::Solid(Rgb::new(100, 10, 20))))
        );
    }

    #[test]
    fn coalesce_batch_sets_shutdown_immediately() {
        let (tx, rx) = mpsc::channel();
        tx.send(WorkerCommand::ApplyFrame(Some(RenderFrame::Solid(
            Rgb::new(1, 2, 3),
        ))))
        .unwrap();
        tx.send(WorkerCommand::Shutdown).unwrap();
        tx.send(WorkerCommand::ApplyFrame(Some(RenderFrame::Solid(
            Rgb::new(9, 9, 9),
        ))))
        .unwrap();

        let first = rx.try_recv().ok();
        let batch = coalesce_batch(first, &rx);
        assert!(batch.shutdown);
    }
}

//! Sandboxed Lua 5.4 scriptable HID driver runtime (`drivers/*.lua`) powered by `mlua` (vendored).
//!
//! Security & stability guarantees:
//! - Dangerous Lua stdlibs (`io`, `os`, `package`, `debug`, `dofile`, `loadfile`) are removed.
//! - Every callback runs with a VM instruction budget (`MAX_LUA_INSTRUCTIONS`) to stop infinite loops.
//! - Errors are isolated in `anyhow::Result` so a faulty script never panics or crashes the daemon.

use crate::backend::{AsyncDriverEvent, DriverSummary, ProbeOutcome, TransportSpec};
use crate::hid::HidIo;
use crate::model::{
    EffectParamKind, EffectParamOption, EffectParamSpec, EffectSpec, KeyCell, KeyMap, KeyOverlay,
    Rgb, SleepTimeoutOption, SleepTimeoutSpec, TransportKind,
};
use anyhow::{Context, Result, anyhow, bail};
use mlua::{Function, HookTriggers, Lua, LuaOptions, RegistryKey, StdLib, Table, Value, VmState};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_LUA_INSTRUCTIONS: u64 = 2_000_000;
const HOOK_STEP: u32 = 20_000;

pub struct LoadedLuaDriver {
    pub id: String,
    pub name: String,
    pub version: String,
    #[allow(dead_code)]
    pub source_path: PathBuf,
    pub transports: Vec<TransportSpec>,
    pub keymap: KeyMap,
    pub effects: Vec<EffectSpec>,
    pub sleep_timeout: Option<SleepTimeoutSpec>,
    pub per_key: bool,
    lua: Lua,
    #[allow(dead_code)]
    stop_flag: Arc<AtomicBool>,
    instruction_budget: Arc<AtomicU64>,
    fn_set_color: Option<RegistryKey>,
    fn_set_keys: Option<RegistryKey>,
    fn_render_effect: Option<RegistryKey>,
    fn_on_event: Option<RegistryKey>,
    has_on_reconnect_fn: bool,
    ctx_tables: HashMap<String, RegistryKey>,
}

pub struct LuaDriverRegistry {
    pub drivers: Vec<LoadedLuaDriver>,
    pub summaries: Vec<DriverSummary>,
}

impl LuaDriverRegistry {
    pub fn load_from_dir(dir: &Path, stop_flag: Arc<AtomicBool>) -> Self {
        let mut drivers = Vec::new();
        let mut summaries = Vec::new();

        let mut files: Vec<PathBuf> = fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("lua"))
                        .unwrap_or(false)
            })
            .collect();
        files.sort();

        for path in files {
            let file_label = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            match LoadedLuaDriver::load_file(&path, Arc::clone(&stop_flag)) {
                Ok(drv) => {
                    crate::log_info!(
                        "lua",
                        "Loaded driver '{}' ({} v{}) from {} ({} transport(s))",
                        drv.id,
                        drv.name,
                        drv.version,
                        file_label,
                        drv.transports.len()
                    );
                    summaries.push(DriverSummary {
                        id: drv.id.clone(),
                        name: drv.name.clone(),
                        version: drv.version.clone(),
                        source: file_label,
                        error: None,
                    });
                    drivers.push(drv);
                }
                Err(e) => {
                    crate::log_err!("lua", "Failed to load driver {}: {e:#}", file_label);
                    summaries.push(DriverSummary {
                        id: file_label.clone(),
                        name: file_label.clone(),
                        version: String::new(),
                        source: file_label,
                        error: Some(format!("{e:#}")),
                    });
                }
            }
        }

        Self { drivers, summaries }
    }
}

impl LoadedLuaDriver {
    pub fn load_file(path: &Path, stop_flag: Arc<AtomicBool>) -> Result<Self> {
        let code = fs::read_to_string(path)
            .with_context(|| format!("Cannot read Lua driver {}", path.display()))?;
        Self::load_source(&code, path.to_path_buf(), stop_flag)
    }

    pub fn load_source(
        code: &str,
        source_path: PathBuf,
        stop_flag: Arc<AtomicBool>,
    ) -> Result<Self> {
        // Strict sandbox: ONLY safe base/string/table/math/utf8 libraries. No io/os/package/debug.
        let safe_libs = StdLib::TABLE | StdLib::STRING | StdLib::UTF8 | StdLib::MATH;
        let lua = Lua::new_with(safe_libs, LuaOptions::default())
            .map_err(|e| anyhow!("Lua init failed: {e}"))?;
        // Cap Lua VM heap at 16 MiB so a buggy script cannot OOM-abort the daemon
        let _ = lua.set_memory_limit(16 * 1024 * 1024);

        // Strip file/bytecode-loading globals even from base
        {
            let g = lua.globals();
            for forbidden in [
                "load", "dofile", "loadfile", "require", "io", "os", "package", "debug",
            ] {
                let _ = g.set(forbidden, Value::Nil);
            }
        }

        // Install instruction-count watchdog hook
        let budget = Arc::new(AtomicU64::new(MAX_LUA_INSTRUCTIONS));
        let budget_hook = Arc::clone(&budget);
        lua.set_hook(
            HookTriggers::new().every_nth_instruction(HOOK_STEP),
            move |_lua, _debug| {
                let prev = budget_hook.fetch_sub(
                    HOOK_STEP.min(budget_hook.load(Ordering::Relaxed) as u32) as u64,
                    Ordering::Relaxed,
                );
                if prev <= HOOK_STEP as u64 {
                    return Err(mlua::Error::RuntimeError(
                        "Lua driver exceeded instruction budget (infinite loop guard)".into(),
                    ));
                }
                Ok(VmState::Continue)
            },
        );

        // Expose `util` module globally to the script
        install_util_module(&lua, &source_path, Arc::clone(&stop_flag))?;

        budget.store(MAX_LUA_INSTRUCTIONS, Ordering::Relaxed);
        let module: Table = lua
            .load(code)
            .set_name(source_path.to_string_lossy())
            .set_mode(mlua::ChunkMode::Text)
            .eval()
            .map_err(|e| anyhow!("Lua evaluation failed: {e}"))?;

        let id: String = module
            .get("id")
            .map_err(|_| anyhow!("Driver manifest missing string field 'id'"))?;
        let name: String = module.get("name").unwrap_or_else(|_| id.clone());
        let version: String = module
            .get("version")
            .unwrap_or_else(|_| "0.0.0".to_string());

        let transports = parse_transports(&module)?;
        if transports.is_empty() {
            bail!("Driver '{id}' declared no transports");
        }
        let keymap = parse_keymap(&module);
        let effects = parse_effects(&module);
        let sleep_timeout = parse_sleep_timeout(&module);
        let has_set_keys = module.get::<Function>("set_keys").is_ok();
        let per_key = module
            .get::<Table>("capabilities")
            .ok()
            .and_then(|caps| caps.get::<Option<bool>>("per_key").ok().flatten())
            .unwrap_or(has_set_keys);

        // Pre-cache hot-path Lua callbacks and per-transport `ctx` tables in the Lua registry
        // so every frame/event avoids repeated module/function/table allocations.
        let fn_set_color = module
            .get::<Option<Function>>("set_color")
            .ok()
            .flatten()
            .and_then(|f| lua.create_registry_value(f).ok());
        let fn_set_keys = module
            .get::<Option<Function>>("set_keys")
            .ok()
            .flatten()
            .and_then(|f| lua.create_registry_value(f).ok());
        let fn_render_effect = module
            .get::<Option<Function>>("render_effect")
            .ok()
            .flatten()
            .and_then(|f| lua.create_registry_value(f).ok());
        let fn_on_event = module
            .get::<Option<Function>>("on_event")
            .ok()
            .flatten()
            .and_then(|f| lua.create_registry_value(f).ok());
        let has_on_reconnect_fn = module.get::<Option<Function>>("on_reconnect").ok().flatten().is_some();

        let mut ctx_tables = HashMap::with_capacity(transports.len());
        for tr in &transports {
            if let Ok(ctx) = make_ctx_table(&lua, &tr.id)
                && let Ok(key) = lua.create_registry_value(ctx)
            {
                ctx_tables.insert(tr.id.clone(), key);
            }
        }

        // Store the module table in registry so lifecycle callbacks can access it cleanly
        lua.set_named_registry_value("driver_module", module)
            .map_err(|e| anyhow!("Failed to store driver module: {e}"))?;

        Ok(Self {
            id,
            name,
            version,
            source_path,
            transports,
            keymap,
            effects,
            sleep_timeout,
            per_key,
            lua,
            stop_flag,
            instruction_budget: budget,
            fn_set_color,
            fn_set_keys,
            fn_render_effect,
            fn_on_event,
            has_on_reconnect_fn,
            ctx_tables,
        })
    }

    fn reset_budget(&self) {
        self.instruction_budget
            .store(MAX_LUA_INSTRUCTIONS, Ordering::Relaxed);
    }

    fn module(&self) -> Result<Table> {
        self.lua
            .named_registry_value("driver_module")
            .map_err(|e| anyhow!("Driver module missing: {e}"))
    }

    pub fn probe(&self, transport_id: &str, hid: &dyn HidIo) -> Result<ProbeOutcome> {
        self.reset_budget();
        let module = self.module()?;
        let Ok(func) = module.get::<Function>("probe") else {
            return Ok(ProbeOutcome {
                ok: true,
                online: true,
                ..Default::default()
            });
        };

        self.lua
            .scope(|scope| {
                let hid_tbl = make_hid_table(&self.lua, scope, hid)?;
                let val: Value = func.call((transport_id, hid_tbl))?;
                match val {
                    Value::Boolean(b) => Ok(ProbeOutcome {
                        ok: b,
                        online: b,
                        ..Default::default()
                    }),
                    Value::Table(t) => Ok(ProbeOutcome {
                        ok: t.get("ok").unwrap_or(false),
                        online: t.get("online").unwrap_or(true),
                        battery: t.get::<Option<u8>>("battery").unwrap_or(None),
                        charging: t.get::<Option<bool>>("charging").unwrap_or(None),
                    }),
                    _ => Ok(ProbeOutcome::default()),
                }
            })
            .map_err(|e| anyhow!("Lua probe('{transport_id}') failed: {e}"))
    }

    pub fn init(&self, transport_id: &str, hid: &dyn HidIo) -> Result<()> {
        self.call_lifecycle("init", transport_id, hid)
    }

    pub fn has_on_reconnect(&self) -> bool {
        self.has_on_reconnect_fn
    }

    fn ctx_table(&self, transport_id: &str) -> mlua::Result<Table> {
        if let Some(key) = self.ctx_tables.get(transport_id) {
            return self.lua.registry_value::<Table>(key);
        }
        make_ctx_table(&self.lua, transport_id)
    }

    pub fn on_reconnect(&self, transport_id: &str, hid: &dyn HidIo) -> Result<()> {
        self.call_lifecycle("on_reconnect", transport_id, hid)
    }

    pub fn restore(&self, transport_id: &str, hid: &dyn HidIo) -> Result<()> {
        self.call_lifecycle("restore", transport_id, hid)
    }

    fn call_lifecycle(&self, fn_name: &str, transport_id: &str, hid: &dyn HidIo) -> Result<()> {
        self.reset_budget();
        let module = self.module()?;
        let Ok(func) = module.get::<Function>(fn_name) else {
            return Ok(());
        };
        self.lua
            .scope(|scope| {
                let ctx = make_ctx_table(&self.lua, transport_id)?;
                let hid_tbl = make_hid_table(&self.lua, scope, hid)?;
                let _: Value = func.call((ctx, hid_tbl))?;
                Ok(())
            })
            .map_err(|e| anyhow!("Lua {fn_name}('{transport_id}') failed: {e}"))
    }

    pub fn set_color(&self, transport_id: &str, hid: &dyn HidIo, rgb: Rgb) -> Result<()> {
        self.reset_budget();
        let Some(ref key) = self.fn_set_color else {
            bail!("Driver '{}' missing set_color()", self.id);
        };
        let func: Function = self
            .lua
            .registry_value(key)
            .map_err(|e| anyhow!("Driver '{}' set_color registry lookup failed: {e}", self.id))?;
        self.lua
            .scope(|scope| {
                let ctx = self.ctx_table(transport_id)?;
                let hid_tbl = make_hid_table(&self.lua, scope, hid)?;
                let _: Value = func.call((ctx, hid_tbl, rgb.r, rgb.g, rgb.b))?;
                Ok(())
            })
            .map_err(|e| anyhow!("Lua set_color failed: {e}"))
    }

    pub fn set_keys(
        &self,
        transport_id: &str,
        hid: &dyn HidIo,
        base: Rgb,
        overlays: &[KeyOverlay],
    ) -> Result<()> {
        self.reset_budget();
        let Some(ref key) = self.fn_set_keys else {
            // Fallback to solid base color if driver only implements set_color
            return self.set_color(transport_id, hid, base);
        };
        let func: Function = self
            .lua
            .registry_value(key)
            .map_err(|e| anyhow!("Driver '{}' set_keys registry lookup failed: {e}", self.id))?;
        self.lua
            .scope(|scope| {
                let ctx = self.ctx_table(transport_id)?;
                let hid_tbl = make_hid_table(&self.lua, scope, hid)?;

                let base_tbl = self.lua.create_table()?;
                base_tbl.set("r", base.r)?;
                base_tbl.set("g", base.g)?;
                base_tbl.set("b", base.b)?;

                let ov_list = self.lua.create_table()?;
                for (i, ov) in overlays.iter().enumerate() {
                    let entry = self.lua.create_table()?;
                    let col = self.lua.create_table()?;
                    col.set("r", ov.color.r)?;
                    col.set("g", ov.color.g)?;
                    col.set("b", ov.color.b)?;
                    entry.set("color", col)?;

                    let keys = self.lua.create_table()?;
                    for (ki, kname) in ov.keys.iter().enumerate() {
                        keys.set(ki + 1, kname.as_str())?;
                    }
                    entry.set("keys", keys)?;
                    ov_list.set(i + 1, entry)?;
                }

                let _: Value = func.call((ctx, hid_tbl, base_tbl, ov_list))?;
                Ok(())
            })
            .map_err(|e| anyhow!("Lua set_keys failed: {e}"))
    }

    pub fn effect_spec(&self, id: &str) -> Option<&EffectSpec> {
        self.effects.iter().find(|e| e.id == id)
    }

    pub fn sleep_timeout_spec_for(&self, transport_id: &str) -> Option<&SleepTimeoutSpec> {
        self.sleep_timeout
            .as_ref()
            .filter(|sp| sp.supports_transport(transport_id))
    }

    pub fn get_sleep_timeout(&self, transport_id: &str, hid: &dyn HidIo) -> Result<Option<u32>> {
        self.reset_budget();
        let module = self.module()?;
        let Ok(func) = module.get::<Function>("get_sleep_timeout") else {
            return Ok(None);
        };
        self.lua
            .scope(|scope| {
                let ctx = self.ctx_table(transport_id)?;
                let hid_tbl = make_hid_table(&self.lua, scope, hid)?;
                let val: Value = func.call((ctx, hid_tbl))?;
                match val {
                    Value::Integer(n) if n >= 0 => Ok(Some(n as u32)),
                    Value::Number(f) if f >= 0.0 => Ok(Some(f.round() as u32)),
                    _ => Ok(None),
                }
            })
            .map_err(|e| anyhow!("Lua get_sleep_timeout('{transport_id}') failed: {e}"))
    }

    pub fn set_sleep_timeout(&self, transport_id: &str, hid: &dyn HidIo, seconds: u32) -> Result<()> {
        self.reset_budget();
        let module = self.module()?;
        let func: Function = module
            .get("set_sleep_timeout")
            .map_err(|_| anyhow!("Driver '{}' missing set_sleep_timeout()", self.id))?;
        self.lua
            .scope(|scope| {
                let ctx = self.ctx_table(transport_id)?;
                let hid_tbl = make_hid_table(&self.lua, scope, hid)?;
                let val: Value = func.call((ctx, hid_tbl, seconds))?;
                if matches!(val, Value::Boolean(false)) {
                    return Err(mlua::Error::RuntimeError(
                        "set_sleep_timeout returned false".into(),
                    ));
                }
                Ok(())
            })
            .map_err(|e| anyhow!("Lua set_sleep_timeout('{transport_id}', {seconds}) failed: {e}"))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_effect(
        &self,
        transport_id: &str,
        hid: &dyn HidIo,
        effect_id: &str,
        params: &BTreeMap<String, serde_json::Value>,
        elapsed_ms: u64,
        base: Rgb,
        overlays: &[KeyOverlay],
    ) -> Result<()> {
        self.reset_budget();
        let Some(ref key) = self.fn_render_effect else {
            return if overlays.is_empty() {
                self.set_color(transport_id, hid, base)
            } else {
                self.set_keys(transport_id, hid, base, overlays)
            };
        };
        let func: Function = self
            .lua
            .registry_value(key)
            .map_err(|e| anyhow!("Driver '{}' render_effect registry lookup failed: {e}", self.id))?;
        let spec = self.effect_spec(effect_id);
        self.lua
            .scope(|scope| {
                let ctx = self.ctx_table(transport_id)?;
                let hid_tbl = make_hid_table(&self.lua, scope, hid)?;

                let params_tbl = self.lua.create_table()?;
                if let Some(sp) = spec {
                    for p in &sp.params {
                        let val = params.get(&p.key).unwrap_or(&p.default);
                        params_tbl.set(p.key.as_str(), json_to_lua(&self.lua, val)?)?;
                    }
                }
                for (k, v) in params {
                    params_tbl.set(k.as_str(), json_to_lua(&self.lua, v)?)?;
                }

                let base_tbl = self.lua.create_table()?;
                base_tbl.set("r", base.r)?;
                base_tbl.set("g", base.g)?;
                base_tbl.set("b", base.b)?;

                let ov_list = self.lua.create_table()?;
                for (i, ov) in overlays.iter().enumerate() {
                    let entry = self.lua.create_table()?;
                    let col = self.lua.create_table()?;
                    col.set("r", ov.color.r)?;
                    col.set("g", ov.color.g)?;
                    col.set("b", ov.color.b)?;
                    entry.set("color", col)?;

                    let keys = self.lua.create_table()?;
                    for (ki, kname) in ov.keys.iter().enumerate() {
                        keys.set(ki + 1, kname.as_str())?;
                    }
                    entry.set("keys", keys)?;
                    ov_list.set(i + 1, entry)?;
                }

                let _: Value = func.call((
                    ctx,
                    hid_tbl,
                    effect_id,
                    params_tbl,
                    elapsed_ms,
                    base_tbl,
                    ov_list,
                ))?;
                Ok(())
            })
            .map_err(|e| anyhow!("Lua render_effect('{effect_id}') failed: {e}"))
    }

    pub fn on_event(&self, transport_id: &str, packet: &[u8]) -> Result<Option<AsyncDriverEvent>> {
        self.reset_budget();
        let Some(ref key) = self.fn_on_event else {
            return Ok(None);
        };
        let func: Function = self
            .lua
            .registry_value(key)
            .map_err(|e| anyhow!("Driver '{}' on_event registry lookup failed: {e}", self.id))?;
        let ctx = self
            .ctx_table(transport_id)
            .map_err(|e| anyhow!("ctx_table failed: {e}"))?;
        let pkt_str = self
            .lua
            .create_string(packet)
            .map_err(|e| anyhow!("create_string failed: {e}"))?;
        let val: Value = func
            .call((ctx, pkt_str))
            .map_err(|e| anyhow!("Lua on_event failed: {e}"))?;
        match val {
            Value::Table(t) => Ok(Some(AsyncDriverEvent {
                online: t.get::<Option<bool>>("online").unwrap_or(None),
                battery: t.get::<Option<u8>>("battery").unwrap_or(None),
                charging: t.get::<Option<bool>>("charging").unwrap_or(None),
            })),
            _ => Ok(None),
        }
    }
}

fn make_ctx_table(lua: &Lua, transport_id: &str) -> mlua::Result<Table> {
    let ctx = lua.create_table()?;
    ctx.set("transport_id", transport_id)?;
    Ok(ctx)
}

fn make_hid_table<'scope, 'env>(
    lua: &Lua,
    scope: &'scope mlua::Scope<'scope, 'env>,
    hid: &'env dyn HidIo,
) -> mlua::Result<Table> {
    let tbl = lua.create_table()?;

    let write_fn = scope.create_function(move |_, (data, timeout_ms): (mlua::String, Option<u32>)| {
        let bytes = data.as_bytes();
        hid.write(&bytes, timeout_ms.unwrap_or(500))
            .map_err(|e| mlua::Error::RuntimeError(e.to_string()))
    })?;
    tbl.set("write", write_fn)?;

    let read_fn = scope.create_function(move |lua, (len, timeout_ms): (usize, Option<u32>)| {
        if len == 0 || len > 65_536 {
            return Err(mlua::Error::RuntimeError(
                "hid.read len must be in 1..=65536".into(),
            ));
        }
        match hid
            .read(len, timeout_ms.unwrap_or(200))
            .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?
        {
            Some(bytes) => Ok(Value::String(lua.create_string(&bytes)?)),
            None => Ok(Value::Nil),
        }
    })?;
    tbl.set("read", read_fn)?;

    let send_feat_fn = scope.create_function(move |_, data: mlua::String| {
        let bytes = data.as_bytes();
        hid.send_feature(&bytes)
            .map_err(|e| mlua::Error::RuntimeError(e.to_string()))
    })?;
    tbl.set("send_feature", send_feat_fn)?;

    let get_feat_fn = scope.create_function(move |lua, (report_id, len): (u8, usize)| {
        if len == 0 || len > 65_536 {
            return Err(mlua::Error::RuntimeError(
                "hid.get_feature len must be in 1..=65536".into(),
            ));
        }
        let bytes = hid
            .get_feature(report_id, len)
            .map_err(|e| mlua::Error::RuntimeError(e.to_string()))?;
        Ok(Value::String(lua.create_string(&bytes)?))
    })?;
    tbl.set("get_feature", get_feat_fn)?;

    Ok(tbl)
}

fn install_util_module(lua: &Lua, source_path: &Path, stop_flag: Arc<AtomicBool>) -> Result<()> {
    let util = lua
        .create_table()
        .map_err(|e| anyhow!("create util table failed: {e}"))?;

    let stop_for_sleep = Arc::clone(&stop_flag);
    let sleep_fn = lua
        .create_function(move |_, ms: u64| {
            let capped = ms.min(2_000);
            if capped == 0 {
                return Ok(());
            }
            let deadline = Instant::now() + Duration::from_millis(capped);
            while !stop_for_sleep.load(Ordering::Relaxed) {
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                // On Windows, thread::sleep() quantizes to ~15.6 ms by default.
                // Use OS sleep only when >16 ms remain; finish sub-quantum gaps precisely.
                if rem > Duration::from_millis(16) {
                    std::thread::sleep((rem - Duration::from_millis(16)).min(Duration::from_millis(10)));
                } else if rem > Duration::from_micros(250) {
                    std::thread::yield_now();
                } else {
                    std::hint::spin_loop();
                }
            }
            Ok(())
        })
        .map_err(|e| anyhow!("create sleep_ms failed: {e}"))?;
    util.set("sleep_ms", sleep_fn)
        .map_err(|e| anyhow!("set sleep_ms failed: {e}"))?;

    let tag = source_path
        .file_stem()
        .map(|s| format!("lua:{}", s.to_string_lossy()))
        .unwrap_or_else(|| "lua".to_string());
    let log_fn = lua
        .create_function(move |_, (level, msg): (String, String)| {
            let lvl = match level.to_ascii_uppercase().as_str() {
                "WARN" | "WARNING" => "WARN",
                "ERR" | "ERROR" => "ERROR",
                _ => "INFO",
            };
            crate::logging::write_log(lvl, &tag, &msg);
            Ok(())
        })
        .map_err(|e| anyhow!("create log failed: {e}"))?;
    util.set("log", log_fn)
        .map_err(|e| anyhow!("set log failed: {e}"))?;

    let now_fn = lua
        .create_function(|_, ()| {
            let ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            Ok(ms)
        })
        .map_err(|e| anyhow!("create now_ms failed: {e}"))?;
    util.set("now_ms", now_fn)
        .map_err(|e| anyhow!("set now_ms failed: {e}"))?;

    lua.globals()
        .set("util", util)
        .map_err(|e| anyhow!("set global util failed: {e}"))?;
    Ok(())
}

fn parse_transports(module: &Table) -> Result<Vec<TransportSpec>> {
    let tbl: Table = module
        .get("transports")
        .map_err(|_| anyhow!("Driver manifest missing 'transports' table"))?;
    let mut out = Vec::new();
    for entry in tbl.sequence_values::<Table>() {
        let t = entry.map_err(|e| anyhow!("Invalid transport entry: {e}"))?;
        let id: String = t
            .get("id")
            .map_err(|_| anyhow!("Transport missing 'id'"))?;
        let kind_str: String = t.get("kind").unwrap_or_else(|_| "wired".into());
        let kind = match kind_str.as_str() {
            "wireless" => TransportKind::Wireless,
            "tcp" => TransportKind::Tcp,
            _ => TransportKind::Wired,
        };
        let vid: u16 = t
            .get("vid")
            .map_err(|_| anyhow!("Transport '{id}' missing 'vid'"))?;
        let pid: u16 = t
            .get("pid")
            .map_err(|_| anyhow!("Transport '{id}' missing 'pid'"))?;
        out.push(TransportSpec {
            id,
            kind,
            priority: t.get("priority").unwrap_or(100),
            vid,
            pid,
            usage_page: t.get::<Option<u16>>("usage_page").unwrap_or(None),
            usage: t.get::<Option<u16>>("usage").unwrap_or(None),
            input_len: t.get::<Option<u16>>("input_len").unwrap_or(None),
            output_len: t.get::<Option<u16>>("output_len").unwrap_or(None),
            feature_len: t.get::<Option<u16>>("feature_len").unwrap_or(None),
            report_id: t.get::<Option<u8>>("report_id").unwrap_or(None),
            keepalive_ms: t.get("keepalive_ms").unwrap_or(0),
            min_frame_gap_ms: t.get("min_frame_gap_ms").unwrap_or(0),
            idle_pause: t.get("idle_pause").unwrap_or(false),
            async_events: t.get("async_events").unwrap_or(false),
        });
    }
    out.sort_by_key(|t| t.priority);
    Ok(out)
}

fn parse_keymap(module: &Table) -> KeyMap {
    let Ok(km) = module.get::<Table>("keymap") else {
        return KeyMap::default();
    };
    let mut rows = Vec::new();
    if let Ok(rows_tbl) = km.get::<Table>("rows") {
        for r_val in rows_tbl.sequence_values::<Table>().flatten() {
            let mut row = Vec::new();
            for cell_tbl in r_val.sequence_values::<Table>().flatten() {
                row.push(KeyCell {
                    label: cell_tbl.get::<Option<String>>("label").unwrap_or(None),
                    name: cell_tbl.get::<Option<String>>("name").unwrap_or(None),
                    width: cell_tbl.get::<f32>("width").unwrap_or(1.0),
                });
            }
            if !row.is_empty() {
                rows.push(row);
            }
        }
    }
    let mut extra_keys = Vec::new();
    if let Ok(ex_tbl) = km.get::<Table>("extra_keys") {
        for k in ex_tbl.sequence_values::<String>().flatten() {
            extra_keys.push(k);
        }
    }
    KeyMap { rows, extra_keys }
}

fn lua_to_json(v: Value) -> serde_json::Value {
    match v {
        Value::Boolean(b) => serde_json::Value::Bool(b),
        Value::Integer(i) => serde_json::Value::from(i),
        Value::Number(f) => serde_json::Number::from_f64(f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        Value::String(s) => serde_json::Value::String(s.to_string_lossy()),
        _ => serde_json::Value::Null,
    }
}

fn json_to_lua(lua: &Lua, v: &serde_json::Value) -> mlua::Result<Value> {
    match v {
        serde_json::Value::Bool(b) => Ok(Value::Boolean(*b)),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(Value::Integer(i))
            } else if let Some(f) = n.as_f64() {
                Ok(Value::Number(f))
            } else {
                Ok(Value::Nil)
            }
        }
        serde_json::Value::String(s) => Ok(Value::String(lua.create_string(s)?)),
        _ => Ok(Value::Nil),
    }
}

fn parse_effects(module: &Table) -> Vec<EffectSpec> {
    let mut out = Vec::new();
    if let Ok(tbl) = module.get::<Table>("effects") {
        for entry in tbl.sequence_values::<Table>().flatten() {
            let Ok(id) = entry.get::<String>("id") else {
                continue;
            };
            let name = entry.get::<String>("name").unwrap_or_else(|_| id.clone());
            let name_ru = entry.get::<String>("name_ru").unwrap_or_else(|_| name.clone());
            let description = entry.get::<String>("description").unwrap_or_default();
            let description_ru = entry
                .get::<String>("description_ru")
                .unwrap_or_else(|_| description.clone());
            let fps = entry.get::<u32>("fps").unwrap_or(0);
            let fps_wireless = entry.get::<Option<u32>>("fps_wireless").unwrap_or(None);

            let mut params = Vec::new();
            if let Ok(ptbl) = entry.get::<Table>("params") {
                for p in ptbl.sequence_values::<Table>().flatten() {
                    let Ok(key) = p.get::<String>("key") else {
                        continue;
                    };
                    let kind_str = p.get::<String>("kind").unwrap_or_else(|_| "slider".into());
                    let kind = match kind_str.as_str() {
                        "toggle" => EffectParamKind::Toggle,
                        "select" => EffectParamKind::Select,
                        _ => EffectParamKind::Slider,
                    };
                    let label = p.get::<String>("label").unwrap_or_else(|_| key.clone());
                    let label_ru = p.get::<String>("label_ru").unwrap_or_else(|_| label.clone());
                    let min = p.get::<f64>("min").unwrap_or(0.0);
                    let max = p.get::<f64>("max").unwrap_or(100.0);
                    let step = p.get::<f64>("step").unwrap_or(1.0);
                    let unit = p.get::<String>("unit").unwrap_or_default();
                    let default = p
                        .get::<Value>("default")
                        .map(lua_to_json)
                        .unwrap_or(serde_json::Value::Null);

                    let mut options = Vec::new();
                    if let Ok(otbl) = p.get::<Table>("options") {
                        for o in otbl.sequence_values::<Table>().flatten() {
                            if let Ok(val) = o.get::<String>("value") {
                                let olbl = o.get::<String>("label").unwrap_or_else(|_| val.clone());
                                let olbl_ru = o
                                    .get::<String>("label_ru")
                                    .unwrap_or_else(|_| olbl.clone());
                                options.push(EffectParamOption {
                                    value: val,
                                    label: olbl,
                                    label_ru: olbl_ru,
                                });
                            }
                        }
                    }

                    params.push(EffectParamSpec {
                        key,
                        label,
                        label_ru,
                        kind,
                        min,
                        max,
                        step,
                        unit,
                        default,
                        options,
                    });
                }
            }

            out.push(EffectSpec {
                id,
                name,
                name_ru,
                description,
                description_ru,
                fps,
                fps_wireless,
                params,
            });
        }
    }

    if !out.iter().any(|e| e.id == "static") {
        out.insert(0, EffectSpec::static_default());
    }
    out
}

fn parse_sleep_timeout(module: &Table) -> Option<SleepTimeoutSpec> {
    let tbl = module.get::<Table>("sleep_timeout").ok()?;
    let mut transports = Vec::new();
    if let Ok(tr_tbl) = tbl.get::<Table>("transports") {
        for tr in tr_tbl.sequence_values::<String>().flatten() {
            transports.push(tr);
        }
    }
    let mut options = Vec::new();
    if let Ok(opt_tbl) = tbl.get::<Table>("options") {
        for entry in opt_tbl.sequence_values::<Table>().flatten() {
            let Ok(seconds) = entry.get::<u32>("seconds") else {
                continue;
            };
            let label = entry
                .get::<String>("label")
                .unwrap_or_else(|_| format!("{seconds}s"));
            let label_ru = entry
                .get::<String>("label_ru")
                .unwrap_or_else(|_| label.clone());
            options.push(SleepTimeoutOption {
                seconds,
                label,
                label_ru,
            });
        }
    }
    if options.is_empty() {
        return None;
    }
    Some(SleepTimeoutSpec {
        transports,
        options,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct MockHid {
        writes: Mutex<Vec<Vec<u8>>>,
        features_sent: Mutex<Vec<Vec<u8>>>,
        reads: Mutex<VecDeque<Vec<u8>>>,
        feature_reply: Mutex<Option<Vec<u8>>>,
        feature_replies: Mutex<VecDeque<Vec<u8>>>,
    }

    impl MockHid {
        fn new() -> Self {
            Self {
                writes: Mutex::new(Vec::new()),
                features_sent: Mutex::new(Vec::new()),
                reads: Mutex::new(VecDeque::new()),
                feature_reply: Mutex::new(None),
                feature_replies: Mutex::new(VecDeque::new()),
            }
        }
    }

    impl HidIo for MockHid {
        fn write(&self, data: &[u8], _timeout_ms: u32) -> Result<usize> {
            self.writes.lock().unwrap().push(data.to_vec());
            Ok(data.len())
        }
        fn read(&self, _len: usize, _timeout_ms: u32) -> Result<Option<Vec<u8>>> {
            Ok(self.reads.lock().unwrap().pop_front())
        }
        fn send_feature(&self, data: &[u8]) -> Result<()> {
            self.features_sent.lock().unwrap().push(data.to_vec());
            Ok(())
        }
        fn get_feature(&self, _report_id: u8, _len: usize) -> Result<Vec<u8>> {
            if let Some(next) = self.feature_replies.lock().unwrap().pop_front() {
                return Ok(next);
            }
            self.feature_reply
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| anyhow!("no mock feature reply"))
        }
    }

    fn aula_driver() -> LoadedLuaDriver {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("drivers")
            .join("aula_f75.lua");
        LoadedLuaDriver::load_file(&p, Arc::new(AtomicBool::new(false))).unwrap()
    }

    #[test]
    fn aula_24g_solid_packet_matches_hardware_verified_bytes() {
        let drv = aula_driver();
        let mock = MockHid::new();
        drv.set_color("wireless_24g", &mock, Rgb::new(255, 0, 0))
            .unwrap();
        let writes = mock.writes.lock().unwrap();
        assert_eq!(writes.len(), 1);
        let expected: Vec<u8> = vec![
            0x13, 0x88, 0x01, 0x00, 0x23, 0xFF, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xBE,
        ];
        assert_eq!(writes[0], expected);
    }

    #[test]
    fn aula_24g_caps_overlay_produces_7_valid_chunks() {
        let drv = aula_driver();
        let mock = MockHid::new();
        let cfg = crate::config::Config::default();
        let overlay = KeyOverlay {
            keys: cfg.indicators.caps.keys.clone(),
            color: Rgb::new(255, 11, 5),
        };
        drv.set_keys("wireless_24g", &mock, Rgb::new(53, 162, 140), &[overlay])
            .unwrap();
        let writes = mock.writes.lock().unwrap();
        // 2 color groups * 4B header + 80 keys = 88B payload -> ceil(88/14) = 7 chunks!
        assert_eq!(writes.len(), 7);
        for (i, pkt) in writes.iter().enumerate() {
            assert_eq!(pkt.len(), 20);
            assert_eq!(pkt[0], 0x13);
            assert_eq!(pkt[1], 0x88);
            assert_eq!(pkt[2], 7);
            assert_eq!(pkt[3], i as u8);
            assert_eq!(pkt[4] >> 4, 1); // sub = 1
            let sum = pkt[..19].iter().fold(0u8, |a, &b| a.wrapping_add(b));
            assert_eq!(pkt[19], sum);
        }
    }

    #[test]
    fn aula_wired_frame_has_exact_fixed_header_and_interleaved_rgb() {
        let drv = aula_driver();
        let mock = MockHid::new();
        let overlay = KeyOverlay {
            keys: vec!["Key: Escape".into()], // index 0
            color: Rgb::new(255, 0, 0),
        };
        drv.set_keys("wired", &mock, Rgb::new(0, 100, 200), &[overlay])
            .unwrap();
        let sent = mock.features_sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].len(), 520);
        assert_eq!(&sent[0][..8], &[0x06, 0x08, 0x00, 0x00, 0x01, 0x00, 0x7A, 0x01]);
        // Index 0 (Escape) -> Red
        assert_eq!(&sent[0][8..11], &[255, 0, 0]);
        // Index 1 (`) -> Base
        assert_eq!(&sent[0][11..14], &[0, 100, 200]);
    }

    #[test]
    fn aula_24g_async_push_events_decode_online_and_battery() {
        let drv = aula_driver();
        let online_pkt = [
            0x13, 0x0A, 0x01, 0x00, 0x04, 0x02, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x25,
        ];
        let ev1 = drv.on_event("wireless_24g", &online_pkt).unwrap().unwrap();
        assert_eq!(ev1.online, Some(true));

        let bat_charging = [
            0x13, 0x0A, 0x01, 0x00, 0x04, 0x05, 0x64, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x9B,
        ];
        let ev2 = drv
            .on_event("wireless_24g", &bat_charging)
            .unwrap()
            .unwrap();
        assert_eq!(ev2.battery, Some(100));
        assert_eq!(ev2.charging, Some(true));
    }

    #[test]
    fn sandbox_blocks_os_io_and_infinite_loops() {
        let bad_os = r#"
            return {
                id = "bad", transports = {{ id="t", vid=1, pid=1 }},
                set_color = function() return os.execute("calc") end
            }
        "#;
        let drv = LoadedLuaDriver::load_source(
            bad_os,
            PathBuf::from("bad.lua"),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let mock = MockHid::new();
        assert!(drv.set_color("t", &mock, Rgb::new(1, 2, 3)).is_err());

        let inf = r#"
            return {
                id = "inf", transports = {{ id="t", vid=1, pid=1 }},
                set_color = function() while true do end end
            }
        "#;
        let drv_inf = LoadedLuaDriver::load_source(
            inf,
            PathBuf::from("inf.lua"),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let err = drv_inf
            .set_color("t", &mock, Rgb::new(1, 2, 3))
            .unwrap_err();
        assert!(err.to_string().contains("instruction budget"));
    }

    fn r85he_driver() -> LoadedLuaDriver {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("drivers")
            .join("attack_shark_r85he.lua");
        LoadedLuaDriver::load_file(&p, Arc::new(AtomicBool::new(false))).unwrap()
    }

    fn pad65(prefix: &[u8]) -> Vec<u8> {
        let mut v = vec![0u8; 65];
        v[..prefix.len()].copy_from_slice(prefix);
        v
    }

    #[test]
    fn r85he_probe_accepts_only_model_0c33() {
        let drv = r85he_driver();
        let mock = MockHid::new();
        // Real hardware 0x8F response from Attack Shark R85 HE (model_id = 0x0C33 = 3123, fw 0x0511)
        mock.feature_replies
            .lock()
            .unwrap()
            .push_back(pad65(&[0x00, 0x8F, 0x33, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x11, 0x05]));
        let ok = drv.probe("wired", &mock).unwrap();
        assert!(ok.ok);
        assert!(ok.online);

        // Another 3151:5029 keyboard (e.g. model_id = 0x0B37) must be rejected
        mock.feature_replies
            .lock()
            .unwrap()
            .push_back(pad65(&[0x00, 0x8F, 0x37, 0x0B, 0x00, 0x00, 0x00, 0x00, 0x11, 0x05]));
        let rej = drv.probe("wired", &mock).unwrap();
        assert!(!rej.ok);
    }

    #[test]
    fn r85he_set_color_matches_official_pcap_bytes_and_caps_pure_white() {
        let drv = r85he_driver();
        let mock = MockHid::new();

        // Exact frame captured from official iot_driver_v215.exe: 0e 66 77 6f 00 00 00 a5
        drv.set_color("wired", &mock, Rgb::new(0x66, 0x77, 0x6F))
            .unwrap();
        // Pure #FFFFFF must clamp to #FAFAFA (250, 250, 250, ck=0x03)
        drv.set_color("wired", &mock, Rgb::new(255, 255, 255))
            .unwrap();

        let sent = mock.features_sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].len(), 65);
        assert_eq!(&sent[0][..9], &[0x00, 0x0E, 0x66, 0x77, 0x6F, 0x00, 0x00, 0x00, 0xA5]);
        assert_eq!(&sent[1][..9], &[0x00, 0x0E, 0xFA, 0xFA, 0xFA, 0x00, 0x00, 0x00, 0x03]);
    }

    #[test]
    fn r85he_init_and_restore_preserves_user_effect_and_skips_redundant_flash_write() {
        // Case 1: User starts in static/custom effect 0x10 -> init enters Mode 21 once, restore reverts 0x10
        let drv = r85he_driver();
        let mock = MockHid::new();
        {
            let mut q = mock.feature_replies.lock().unwrap();
            q.push_back(pad65(&[0x00, 0x85, 0x00])); // LED master ON
            q.push_back(pad65(&[0x00, 0x87, 0x10, 0x02, 0x04, 0x07, 0x4C, 0x00, 0xFF]));
        }
        drv.init("wired", &mock).unwrap();
        drv.restore("wired", &mock).unwrap();

        let sent = mock.features_sent.lock().unwrap();
        // 0: GET_LEDONOFF (85), 1: GET_LEDPARAM (87), 2: SET_LEDPARAM Mode 21 (07 15 ...), 3: restore 07 10 ...
        assert_eq!(sent.len(), 4);
        assert_eq!(&sent[2][..10], &[0x00, 0x07, 0x15, 0x04, 0x04, 0x00, 0x00, 0x00, 0x00, 0xDB]);
        assert_eq!(&sent[3][..9], &[0x00, 0x07, 0x10, 0x02, 0x04, 0x07, 0x4C, 0x00, 0xFF]);
        let expected_ck = 0xFFu8.wrapping_sub(
            sent[3][1..9].iter().fold(0u8, |a, &b| a.wrapping_add(b)),
        );
        assert_eq!(sent[3][9], expected_ck);

        // Case 2: Already in Mode 21 (15 04 04 00) -> init sends ZERO 0x07 Flash writes!
        let drv2 = r85he_driver();
        let mock2 = MockHid::new();
        {
            let mut q = mock2.feature_replies.lock().unwrap();
            q.push_back(pad65(&[0x00, 0x85, 0x00]));
            q.push_back(pad65(&[0x00, 0x87, 0x15, 0x04, 0x04, 0x00, 0xFA, 0xFF, 0xFA]));
        }
        drv2.init("wired", &mock2).unwrap();
        let sent2 = mock2.features_sent.lock().unwrap();
        assert_eq!(sent2.len(), 2); // Only 0x85 + 0x87 read-only queries, zero 0x07 writes!
    }

    #[test]
    fn aula_starlight_effect_renders_wired_and_stays_within_24g_200b_budget() {
        let drv = aula_driver();
        assert!(drv.effects.iter().any(|e| e.id == "starlight"));
        let star = drv.effect_spec("starlight").unwrap();
        assert!(star.fps >= 20);
        assert!(star.params.iter().any(|p| p.key == "speed"));

        let mut params = BTreeMap::new();
        params.insert("speed".into(), serde_json::json!(100));
        params.insert("density".into(), serde_json::json!(70));
        params.insert("min_brightness".into(), serde_json::json!(45));
        params.insert("sparkle".into(), serde_json::json!(25));

        let overlay = KeyOverlay {
            keys: vec!["Key: Escape".into()], // index 0
            color: Rgb::new(255, 0, 0),
        };

        // Wired: single 520B RAM-only 0x08 report with Caps/Escape overlay preserved on top
        let mock_w = MockHid::new();
        drv.render_effect(
            "wired",
            &mock_w,
            "starlight",
            &params,
            1234,
            Rgb::new(40, 160, 220),
            &[overlay.clone()],
        )
        .unwrap();
        let sent_w = mock_w.features_sent.lock().unwrap();
        assert_eq!(sent_w.len(), 1);
        assert_eq!(sent_w[0].len(), 520);
        assert_eq!(&sent_w[0][..8], &[0x06, 0x08, 0x00, 0x00, 0x01, 0x00, 0x7A, 0x01]);
        assert_eq!(&sent_w[0][8..11], &[255, 0, 0]); // Overlay Escape strictly on top!

        // Wireless 2.4G: quantized into <= 6 star levels + 1 overlay -> fits strictly <= 200B (<= 15 chunks)
        let mock_24 = MockHid::new();
        drv.render_effect(
            "wireless_24g",
            &mock_24,
            "starlight",
            &params,
            1234,
            Rgb::new(40, 160, 220),
            &[overlay],
        )
        .unwrap();
        let writes = mock_24.writes.lock().unwrap();
        assert!(writes.len() >= 2 && writes.len() <= 15);
        for pkt in writes.iter() {
            assert_eq!(pkt.len(), 20);
            assert_eq!(pkt[0], 0x13);
            assert_eq!(pkt[1], 0x88);
            let sum = pkt[..19].iter().fold(0u8, |a, &b| a.wrapping_add(b));
            assert_eq!(pkt[19], sum);
        }
    }

    #[test]
    fn r85he_ram_effects_emit_valid_0e_packets_only() {
        let drv = r85he_driver();
        assert!(drv.effects.iter().any(|e| e.id == "breathing"));
        assert!(drv.effects.iter().any(|e| e.id == "hue_drift"));

        let mock = MockHid::new();
        let params = BTreeMap::new();
        drv.render_effect("wired", &mock, "breathing", &params, 900, Rgb::new(80, 120, 255), &[])
            .unwrap();
        drv.render_effect("wired", &mock, "hue_drift", &params, 900, Rgb::new(80, 120, 255), &[])
            .unwrap();

        let sent = mock.features_sent.lock().unwrap();
        assert_eq!(sent.len(), 2);
        for pkt in sent.iter() {
            assert_eq!(pkt.len(), 65);
            assert_eq!(pkt[0], 0x00);
            assert_eq!(pkt[1], 0x0E); // Strictly RAM-only 0x0E!
            let sum = pkt[1..8].iter().fold(0u8, |a, &b| a.wrapping_add(b));
            assert_eq!(pkt[8], 0xFFu8.wrapping_sub(sum));
        }
    }

    #[test]
    fn hid_disconnect_errors_propagate_cleanly_without_abort() {
        struct FailingHid;
        impl HidIo for FailingHid {
            fn write(&self, _data: &[u8], _timeout_ms: u32) -> Result<usize> {
                bail!("HID WriteFile failed: device disconnected (err=1167)")
            }
            fn read(&self, _len: usize, _timeout_ms: u32) -> Result<Option<Vec<u8>>> {
                bail!("HID ReadFile failed: device disconnected (err=1167)")
            }
            fn send_feature(&self, _data: &[u8]) -> Result<()> {
                bail!("HidD_SetFeature failed (err=1167)")
            }
            fn get_feature(&self, _report_id: u8, _len: usize) -> Result<Vec<u8>> {
                bail!("HidD_GetFeature failed (err=1167)")
            }
        }

        let drv = aula_driver();
        let hid = FailingHid;
        assert!(drv.probe("wired", &hid).is_err());
        assert!(drv.set_color("wired", &hid, Rgb::new(10, 20, 30)).is_err());
        assert!(drv.set_color("wireless_24g", &hid, Rgb::new(10, 20, 30)).is_err());
        assert!(
            drv.render_effect(
                "wired",
                &hid,
                "starlight",
                &BTreeMap::new(),
                500,
                Rgb::new(10, 20, 30),
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn aula_24g_sleep_timeout_read_modify_write_changes_only_byte_24() {
        let drv = aula_driver();
        assert!(drv.sleep_timeout_spec_for("wireless_24g").is_some());
        assert!(drv.sleep_timeout_spec_for("wired").is_none());

        fn make_44_chunks(cfg128: &[u8]) -> Vec<Vec<u8>> {
            let total = cfg128.len().div_ceil(14);
            let mut pkts = Vec::with_capacity(total);
            for ci in 0..total {
                let start = ci * 14;
                let end = (start + 14).min(cfg128.len());
                let chunk = &cfg128[start..end];
                let mut pkt = vec![0u8; 20];
                pkt[0] = 0x13;
                pkt[1] = 0x44;
                pkt[2] = total as u8;
                pkt[3] = ci as u8;
                pkt[4] = chunk.len() as u8;
                pkt[5..5 + chunk.len()].copy_from_slice(chunk);
                pkt[19] = pkt[..19].iter().fold(0u8, |a, &b| a.wrapping_add(b));
                pkts.push(pkt);
            }
            pkts
        }

        let mut cfg_before = vec![0u8; 128];
        cfg_before[14] = 0x01; // 2.4G marker
        cfg_before[24] = 2;    // 60s
        cfg_before[126] = 0x5A;
        cfg_before[127] = 0xA5;

        let mut cfg_after = cfg_before.clone();
        cfg_after[24] = 10;    // 300s (5 min)

        // 1. Test get_sleep_timeout
        let mock_get = MockHid::new();
        {
            let mut q = mock_get.reads.lock().unwrap();
            for p in make_44_chunks(&cfg_before) {
                q.push_back(p);
            }
        }
        // Note: read_24g_config_44 drains stale packets until hid.read returns None,
        // so push one None-triggering empty gap by testing via a fresh MockHid?
        // Actually MockHid pops immediately until empty — let's test with a dedicated state:
        // If reads has 10 packets, the initial drain loop (up to 8 reads) would consume 8!
        // Instead verify via a stateful mock that queues 0x44 reply when 0x44 is written.
        struct Stateful24gHid {
            cfg: Mutex<Vec<u8>>,
            writes: Mutex<Vec<Vec<u8>>>,
            rx: Mutex<VecDeque<Vec<u8>>>,
        }
        impl HidIo for Stateful24gHid {
            fn write(&self, data: &[u8], _timeout_ms: u32) -> Result<usize> {
                self.writes.lock().unwrap().push(data.to_vec());
                if data.len() == 20 && data[0] == 0x13 && data[1] == 0x44 {
                    let cfg = self.cfg.lock().unwrap().clone();
                    let mut q = self.rx.lock().unwrap();
                    for p in make_44_chunks(&cfg) {
                        q.push_back(p);
                    }
                } else if data.len() == 20 && data[0] == 0x13 && data[1] == 0x04 {
                    let idx = data[3] as usize;
                    let plen = (data[4] & 0x0F) as usize;
                    let mut cfg = self.cfg.lock().unwrap();
                    let off = idx * 14;
                    cfg[off..off + plen].copy_from_slice(&data[5..5 + plen]);
                    self.rx.lock().unwrap().push_back(data.to_vec());
                }
                Ok(data.len())
            }
            fn read(&self, _len: usize, _timeout_ms: u32) -> Result<Option<Vec<u8>>> {
                Ok(self.rx.lock().unwrap().pop_front())
            }
            fn send_feature(&self, _data: &[u8]) -> Result<()> {
                Ok(())
            }
            fn get_feature(&self, _report_id: u8, len: usize) -> Result<Vec<u8>> {
                Ok(vec![0u8; len])
            }
        }

        let shid = Stateful24gHid {
            cfg: Mutex::new(cfg_before.clone()),
            writes: Mutex::new(Vec::new()),
            rx: Mutex::new(VecDeque::new()),
        };

        assert_eq!(drv.get_sleep_timeout("wireless_24g", &shid).unwrap(), Some(60));
        drv.set_sleep_timeout("wireless_24g", &shid, 300).unwrap();
        assert_eq!(drv.get_sleep_timeout("wireless_24g", &shid).unwrap(), Some(300));
        assert_eq!(*shid.cfg.lock().unwrap(), cfg_after);

        // Reject unsupported values without writing to device
        assert!(drv.set_sleep_timeout("wireless_24g", &shid, 77).is_err());
    }
}

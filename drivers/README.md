# Writing Lua 5.4 HID Drivers for UKL Display

UKL Display loads keyboard drivers dynamically from `drivers/*.lua` next to `ukl-display.exe`. You can add support for a new keyboard, tweak timings, or add RAM-only effects **without recompiling** the application — drop a `.lua` file into `drivers/` and click **Reload drivers** in **Settings**.

---

## Table of Contents

1. [Architecture & Lifecycle](#architecture--lifecycle)
2. [Driver Manifest Schema](#driver-manifest-schema)
   - [Top-Level Fields](#top-level-fields)
   - [`transports`](#transports)
   - [`capabilities`](#capabilities)
   - [`keymap`](#keymap)
   - [`effects`](#effects)
   - [`sleep_timeout`](#sleep_timeout)
3. [Callback Reference](#callback-reference)
4. [Sandbox & Built-in APIs](#sandbox--built-in-apis)
5. [Windows HID & Hardware Safety Rules](#windows-hid--hardware-safety-rules)
6. [Complete Minimal Template](#complete-minimal-template)
7. [Debugging & Testing](#debugging--testing)

---

## Architecture & Lifecycle

Each `.lua` file runs inside its own isolated **Lua 5.4** VM on the dedicated `rgb-worker` thread. The script must return a single Lua table (the driver manifest).

### Connection & Frame Lifecycle

```text
1. Load `drivers/*.lua` (alphabetical order)
2. Enumerate all Windows HID interfaces (`SetupDi` + `HidP_GetCaps`)
3. Match candidate transports sorted by `priority` (ascending: 1 beats 2)
4. Open HID handle (`CreateFileW` with `FILE_FLAG_OVERLAPPED`)
5. Call `probe(transport_id, hid)`
   ├─ `{ ok = false }`               -> close handle, try next candidate
   ├─ `{ ok = true, online = false }` -> if `async_events = true`, keep in Standby
   │                                     and start `AsyncHidReader` waiting for wake
   └─ `{ ok = true, online = true }`  -> call `init(ctx, hid)`
                                      -> call `get_sleep_timeout(ctx, hid)` (if `sleep_timeout` declared)
                                      -> start `AsyncHidReader` (if `async_events = true`)
                                      -> emit KeyMap / Effects / SleepTimeout / Status to UI
                                      -> send current frame immediately
6. Steady-state loop (latest-value coalescing):
   ├─ Layout / lock / preview change -> `set_color` or `set_keys` (or `render_effect`)
   ├─ Active animated effect         -> `render_effect` at `fps` / `fps_wireless`
   ├─ `keepalive_ms > 0` (idle)      -> re-send current frame (paused after `idle_pause_seconds`
   │                                    when `idle_pause = true`)
   ├─ User changes Sleep Timeout     -> stop `AsyncHidReader` → `set_sleep_timeout(ctx, hid, secs)`
   │                                    → restart `AsyncHidReader` → emit SleepTimeout to UI
   └─ Unsolicited HID input packet   -> `on_event(ctx, packet)`
      └─ if `online` flips false→true:
         stop `AsyncHidReader` → `on_reconnect` / `get_sleep_timeout` → restart `AsyncHidReader` → re-send frame
7. Error / USB detach / OS suspend / Clean exit:
   ├─ TX error       -> stop `AsyncHidReader`, re-probe once; on repeated failure back off (2s, 4s, 8s, 15s)
   ├─ OS suspend     -> stop `AsyncHidReader`, close HID handle (no `restore`)
   └─ Exit / Reload  -> stop `AsyncHidReader`, call `restore(ctx, hid)`, close HID handle
```

> **Hot-path caching:** `set_color`, `set_keys`, `render_effect`, `on_event`, and per-transport `ctx` tables are cached in the Lua registry at load time so frame updates avoid repeated table lookups.

---

## Driver Manifest Schema

### Top-Level Fields

| Field | Type | Required | Description |
| :--- | :--- | :---: | :--- |
| `id` | `string` | **Yes** | Unique snake_case driver ID (e.g. `"my_board_75"`). Used in `config.json` for per-device indicators/effects and driver selection. |
| `name` | `string` | No | Human-readable display name shown in UI and tray tooltip. Defaults to `id`. |
| `version` | `string` | No | Driver version string (e.g. `"1.0.0"`). Defaults to `"0.0.0"`. |
| `transports` | `table[]` | **Yes** | Non-empty array of HID transport descriptors. |
| `capabilities` | `table` | No | Declares per-key, solid fast-path, and battery capabilities. |
| `keymap` | `table` | No | Physical keyboard layout for the interactive key picker modal in Settings. |
| `effects` | `table[]` | No | Declarative list of RAM-only effects dynamically rendered in the UI. `"static"` is added automatically if omitted. |
| `sleep_timeout` | `table` | No | Optional declarative hardware sleep-timeout selector (`transports`, `options`). When declared by the connected driver, UKL Display renders a dedicated Sleep Timeout card on the Home page. |

### `transports`

UKL Display enumerates every present Windows HID top-level collection and matches it against each transport entry. All specified filter fields must match; omitted (`nil`) filter fields act as wildcards.

| Field | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `id` | `string` | *(req)* | Transport identifier passed to callbacks (e.g. `"wired"`, `"wireless_24g"`). |
| `kind` | `string` | `"wired"` | `"wired"` or `"wireless"`. Affects UI badge, `fps_wireless`, and `wireless_static`. |
| `priority` | `integer` | `100` | Selection order (smaller wins; e.g. `1` for USB-C, `2` for 2.4 GHz dongle). |
| `vid` | `integer` | *(req)* | 16-bit USB Vendor ID (e.g. `0x258A`). |
| `pid` | `integer` | *(req)* | 16-bit USB Product ID (e.g. `0x010C`). |
| `usage_page` | `integer?` | `nil` | HID `HIDP_CAPS.UsagePage` filter (e.g. `0xFF00`, `0xFF02`, `0xFFFF`). |
| `usage` | `integer?` | `nil` | HID `HIDP_CAPS.Usage` filter (e.g. `0x0002`). |
| `input_len` | `integer?` | `nil` | Exact `InputReportByteLength` (including Report ID byte). Also sets `AsyncHidReader` read buffer size (defaults to `20` if omitted). |
| `output_len` | `integer?` | `nil` | Exact `OutputReportByteLength` (including Report ID byte). |
| `feature_len` | `integer?` | `nil` | Exact `FeatureReportByteLength` (including Report ID byte). |
| `report_id` | `integer?` | `nil` | Optional metadata for documentation/debugging. |
| `keepalive_ms` | `integer` | `0` | Periodic frame refresh interval in ms. Set `> 0` if the keyboard's RAM override times out and reverts to onboard lighting (e.g. `800`). Set `0` if the keyboard holds RAM color indefinitely. |
| `min_frame_gap_ms` | `integer` | `0` | Minimum pacing interval in ms between consecutive frame transmissions. Protects slow HID endpoints from saturation while preserving latest-wins coalescing. |
| `idle_pause` | `boolean` | `false` | When `true`, pauses `keepalive_ms` after `idle_pause_seconds` of OS inactivity (`GetLastInputInfo`) so wireless keyboards can enter radio sleep. Any keypress or layout change wakes immediately. |
| `async_events` | `boolean` | `false` | When `true`, starts `AsyncHidReader` (kernel-blocking overlapped `ReadFile` thread) after `init()` and dispatches incoming packets to `on_event(ctx, packet)`. |

### `capabilities`

| Field | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `per_key` | `boolean` | `true` if `set_keys` exists | When `true`, lock indicators (Caps/Num/Scroll) highlight user-selected keys via `set_keys`. When `false`, the highest-priority active lock indicator tints the entire board via `set_color` (and the UI hides the per-key picker). |
| `solid_fast_path` | `boolean` | `false` | Informational flag indicating fast single-packet solid color support. |
| `battery` | `boolean` | `false` | Informational flag indicating battery reporting support. |

### `keymap`

Defines the visual keyboard layout in the Settings key picker:

```lua
keymap = {
  rows = {
    {
      { label = "Esc", name = "Key: Escape", width = 1 },
      { width = 0.5 }, -- spacer (no `name`)
      { label = "F1",  name = "Key: F1",     width = 1 },
    },
  },
  extra_keys = {},
}
```

- `label` *(string?)*: text shown on the keycap button.
- `name` *(string?)*: canonical key identifier passed in `overlays[i].keys` (follows OpenRGB naming, e.g. `"Key: Escape"`, `"Key: Caps Lock"`, `"Key: Space"`, `"Key: Left Shift"`). Omit `name` to render a horizontal gap of `width` units.
- `width` *(number)*: key width in standard 1U units (default `1.0`).

### `effects`

Each entry in `effects` is automatically rendered in the Settings UI:

```lua
effects = {
  {
    id = "breathing",
    name = "Breathing",
    name_ru = "Дыхание", -- optional localized label
    description = "Smooth pulse in active layout color",
    description_ru = "Плавное дыхание в цвете раскладки",
    fps = 24,            -- target FPS on wired transport (0 = static)
    fps_wireless = 12,   -- optional lower FPS on wireless transport
    params = {
      {
        key = "speed",
        label = "Speed",
        label_ru = "Скорость",
        kind = "slider", -- "slider" | "toggle" | "select"
        min = 15, max = 200, step = 5, unit = "%", default = 80,
      },
      {
        key = "direction",
        label = "Direction",
        kind = "select",
        default = "right",
        options = {
          { value = "right", label = "Left → Right" },
          { value = "left",  label = "Right → Left" },
        },
      },
      -- Special parameter key recognized by the worker:
      -- When `true` on a `kind = "wireless"` transport, the worker automatically
      -- falls back to static `set_color`/`set_keys` to save battery.
      {
        key = "wireless_static",
        label = "Static on 2.4 GHz (battery saver)",
        kind = "toggle",
        default = false,
      },
    },
  },
}
```

### `sleep_timeout`

Declares hardware LED sleep-timeout presets for keyboards that support configuring sleep timeout over HID (rendered as a compact card below **Night Mode** on the Home page):

```lua
sleep_timeout = {
  -- Restrict to specific transport IDs (omit or leave empty `{}` to allow all transports).
  -- When connected on another transport (e.g. USB-C while `wireless_24g` is required),
  -- the UI displays a clear "Connect via 2.4 GHz" badge instead of the dropdown.
  transports = { "wireless_24g" },
  options = {
    { seconds = 60,   label = "1 min",   label_ru = "1 мин" },
    { seconds = 180,  label = "3 min",   label_ru = "3 мин" },
    { seconds = 300,  label = "5 min",   label_ru = "5 мин" },
    { seconds = 600,  label = "10 min",  label_ru = "10 мин" },
    { seconds = 1200, label = "20 min",  label_ru = "20 мин" },
  },
}
```

- When the user changes the timeout in the UI and `idle_pause_seconds > 0`, UKL Display automatically aligns `idle_pause_seconds` to `seconds + 2` so the keyboard turns off cleanly from the layout color before keepalive pauses.
- If the active driver does not declare `sleep_timeout`, the card is hidden completely.

---

## Callback Reference

Every callback receives `ctx = { transport_id = "<id>" }` (except `probe`, which receives `transport_id` directly) and `hid` (except `on_event`, which runs purely on the received byte string).

### `probe(transport_id, hid)` *(optional)*
Validates that the matched HID interface is actually your keyboard and checks whether it is online.
- **If omitted:** treated as `{ ok = true, online = true }`.
- **Return value:**
  - `boolean`: `true` → `{ ok = true, online = true }`, `false` → `{ ok = false }`.
  - `table`:
    ```lua
    return {
      ok = true,          -- required: does this device belong to this driver?
      online = true,      -- optional (default true): false puts async_events dongle in Standby
      battery = 85,       -- optional integer (0..100)
      charging = false,   -- optional boolean
    }
    ```
- `hid.read()` **is allowed** here (`AsyncHidReader` is not running yet).

### `init(ctx, hid)` *(optional)*
Called once after `probe()` returns `ok = true, online = true`, **before** `AsyncHidReader` starts. Use it to switch the keyboard into volatile RAM / screen-sync mode (only if needed) and snapshot the user's original lighting state for `restore()`.

### `set_color(ctx, hid, r, g, b)` *(required)*
Fast path for setting the entire keyboard to a single solid RGB color (`r`, `g`, `b` are integers `0..255`, already scaled by day/night brightness).

### `set_keys(ctx, hid, base_rgb, overlays)` *(optional)*
Per-key frame with active lock-indicator overlays. If omitted, UKL Display falls back to `set_color(ctx, hid, base_rgb.r, base_rgb.g, base_rgb.b)`.
- `base_rgb`: `{ r = 0..255, g = 0..255, b = 0..255 }`
- `overlays`: array of `{ keys = { "Key: Escape", ... }, color = { r = ..., g = ..., b = ... } }` in priority order (later overlays overwrite earlier ones on overlapping keys).

### `render_effect(ctx, hid, effect_id, params, elapsed_ms, base_rgb, overlays)` *(optional)*
Called periodically while a non-static effect is selected (`fps > 0`).
- `effect_id` *(string)*: selected effect ID.
- `params` *(table)*: key-value map populated with defaults from `effects[].params` plus user overrides.
- `elapsed_ms` *(integer)*: monotonic milliseconds since effect start/device connect.
- `base_rgb`, `overlays`: same format as `set_keys` (when no indicators are active, `overlays` is an empty table `{}`).

### `on_event(ctx, packet)` *(optional)*
Called when `AsyncHidReader` receives an unsolicited input report (`async_events = true`).
- `packet` *(string)*: raw binary Lua string of received bytes (use `string.byte(packet, i)` — 1-based indexing!).
- **Return value:** `nil` to ignore, or a table with any subset of `{ online = bool?, battery = int?, charging = bool? }`.

### `on_reconnect(ctx, hid)` *(optional)*
Called when `on_event` transitions `online` from `false` to `true`. UKL Display automatically **stops and joins `AsyncHidReader` before** calling `on_reconnect` and **restarts it after**, so synchronous `hid.read()` / `hid.get_feature()` is safe here.

### `restore(ctx, hid)` *(optional)*
Called on clean application exit, driver reload, or backend switch. Use it to restore any lighting mode changed in `init()`. If your hardware auto-reverts when keepalive packets stop, simply `return true`.

### `get_sleep_timeout(ctx, hid)` & `set_sleep_timeout(ctx, hid, seconds)` *(optional)*
Optional callbacks paired with the `sleep_timeout` manifest table for keyboards whose hardware LED sleep timeout can be configured over HID:
- `get_sleep_timeout(ctx, hid) -> integer | nil`: called on connect (before `AsyncHidReader` starts) and on wake if not yet known; returns the current hardware timeout in seconds (or `nil` if unavailable).
- `set_sleep_timeout(ctx, hid, seconds) -> boolean`: called when the user selects a new timeout in the UI. UKL Display automatically **stops and joins `AsyncHidReader` before** invoking it and **restarts it after**, so synchronous `hid.read()` is safe. Returning `false` or raising an error keeps the previous value and logs a warning. Always perform strict Read-Modify-Write validation (check length, magic bytes, and transport marker) before writing device config blocks.

---

## Sandbox & Built-in APIs

### `hid` Object (passed to I/O callbacks)

| Function | Signature | Notes |
| :--- | :--- | :--- |
| `hid.write` | `hid.write(data, timeout_ms?) -> bytes_written` | Win32 overlapped `WriteFile`. `data` is a binary Lua string; `timeout_ms` defaults to `500`. |
| `hid.read` | `hid.read(len, timeout_ms?) -> string \| nil` | Win32 overlapped `ReadFile`. `len` in `1..=65536`; `timeout_ms` defaults to `200`. Returns `nil` on timeout. **Throws an error if called while `AsyncHidReader` is active.** |
| `hid.send_feature` | `hid.send_feature(data)` | Win32 `HidD_SetFeature`. First byte must be the Report ID (`0x00` if unnumbered). |
| `hid.get_feature` | `hid.get_feature(report_id, len) -> string` | Win32 `HidD_GetFeature`. `len` in `1..=65536`. Returns a binary Lua string of length `len`. |

All `hid.*` functions raise a Lua error on Win32 I/O failure (e.g. USB disconnect). Do not swallow fatal I/O errors in `set_color`/`set_keys`/`render_effect` — letting them propagate signals `rgb-worker` to re-probe cleanly.

### Global `util` Module

| Function | Signature | Notes |
| :--- | :--- | :--- |
| `util.sleep_ms` | `util.sleep_ms(ms)` | Interruptible precision sleep (capped at `2000` ms). Breaks immediately on app shutdown. Uses sub-quantum timing on Windows so short gaps (e.g. `3` ms) do not inflate to `15.6` ms. |
| `util.log` | `util.log(level, msg)` | Appends to `ukl_display.log` under `[lua:<filename>]`. `level`: `"INFO"`, `"WARN"`, or `"ERROR"`. |
| `util.now_ms` | `util.now_ms() -> integer` | Current UNIX timestamp in milliseconds. |

### Security & Resource Limits

- **Allowed Lua stdlibs:** `table`, `string`, `utf8`, `math` (plus safe base functions like `ipairs`, `pairs`, `tonumber`, `tostring`, `type`, `pcall`, `select`, `error`).
- **Removed globals:** `io`, `os`, `package`, `debug`, `load`, `dofile`, `loadfile`, `require`.
- **Text-only loading:** Lua bytecode is rejected (`ChunkMode::Text`).
- **Memory limit:** 16 MiB per driver VM.
- **Instruction watchdog:** 2,000,000 VM instructions per callback invocation (prevents infinite loops from freezing the worker).

---

## Windows HID & Hardware Safety Rules

1. **Strictly RAM-only on the hot path:** Never send Flash/EEPROM commit commands, profile writes, macro/keymap opcodes, or firmware/reset commands in `set_color`, `set_keys`, or `render_effect`. Layout switching happens hundreds of times a day and would wear out MCU Flash.
2. **Fingerprint shared VID:PID families in `probe()`:** Many keyboards share OEM VID:PID pairs (e.g. RongYuan / Compx / Sinowealth). Always issue a read-only version/model query in `probe()` and verify the exact model ID or magic bytes before returning `{ ok = true }`.
3. **Include the Report ID byte on Windows:** Every buffer passed to `hid.write` or `hid.send_feature` must start with the 1-byte Report ID (use `0x00` if the HID descriptor does not use numbered reports) and match the exact `output_len` / `feature_len` reported by Windows.
4. **Minimize allocations in `set_color` / `render_effect`:** Precompute lookup tables, padding strings (`string.rep("\0", ...)`), and reusable buffers at module load time instead of allocating per frame.
5. **Respect wireless MTU & chunk gaps:** Multi-packet 2.4 GHz frames should keep total payload compact and use the smallest reliable inter-chunk pause (e.g. `2–5` ms) so Caps Lock and layout switches stay snappy.

---

## Complete Minimal Template

Save as `drivers/example_keyboard.lua` and adapt the VID/PID, filter fields, and packet format:

```lua
-- Example RAM-only solid-color driver template
local REPORT_ID = 0x00
local REPORT_LEN = 65
local TAIL_PAD = string.rep("\0", REPORT_LEN - 5)

local function build_rgb_packet(r, g, b)
  -- Byte 1: Report ID, Byte 2: Live RAM RGB command, Bytes 3..5: R, G, B
  return string.char(REPORT_ID, 0x0E, r & 0xFF, g & 0xFF, b & 0xFF) .. TAIL_PAD
end

return {
  id = "example_keyboard",
  name = "Example Keyboard",
  version = "1.0.0",

  transports = {
    {
      id = "wired",
      kind = "wired",
      priority = 1,
      vid = 0x1234,
      pid = 0x5678,
      usage_page = 0xFF00,
      usage = 0x0001,
      feature_len = REPORT_LEN,
      report_id = REPORT_ID,
      keepalive_ms = 0,
      min_frame_gap_ms = 12,
      idle_pause = false,
      async_events = false,
    },
  },

  capabilities = {
    per_key = false,
    solid_fast_path = true,
    battery = false,
  },

  probe = function(transport_id, hid)
    if transport_id ~= "wired" then
      return { ok = false }
    end
    -- Replace with a read-only device/model check if your VID:PID is shared
    return { ok = true, online = true }
  end,

  init = function(_ctx, _hid)
    -- Optional: switch once into volatile live-RGB mode
    return true
  end,

  set_color = function(_ctx, hid, r, g, b)
    hid.send_feature(build_rgb_packet(r, g, b))
    return true
  end,

  restore = function(_ctx, _hid)
    -- Optional: revert onboard lighting mode on clean exit
    return true
  end,
}
```

For full real-world examples (per-key matrix mapping, 2.4 GHz chunked packets, async battery/online push decoding, RAM effects, and safe pre-session state restore), inspect the bundled drivers:
- [`aula_f75.lua`](aula_f75.lua) — dual-mode USB-C + 2.4 GHz, per-key overlays, async events, `starlight` / `breathing` / `wave` effects.
- [`attack_shark_r85he.lua`](attack_shark_r85he.lua) — 8 kHz wired USB, strict `0x8F` model-ID fingerprinting, Mode 21 Screen Sync with automatic `restore()`.

---

## Debugging & Testing

1. **Check `ukl_display.log`** next to `ukl-display.exe` — syntax errors, probe rejections, and `util.log(...)` messages appear immediately after clicking **Reload drivers** in Settings.
2. **Capture USB HID traffic** with Wireshark + USBPcap while toggling static colors or screen-sync mode in the vendor's official software to verify exact `UsagePage`, report lengths, checksums, and RAM-only opcodes.
3. **Unit-test without hardware:** `src/backend/lua_driver.rs` includes a `MockHid` harness so you can validate packet bytes, checksums, probe filtering, and disconnect handling via `cargo test`.

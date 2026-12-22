-- Attack Shark R85 HE Native RAM-Only Driver for UKL Display v2
--
-- Verified on hardware against official Attack Shark Driver v4 (iot_driver_v215.exe)
-- and passive USBPcap capture (VID=0x3151, PID=0x5029, Model ID=0x0C33 / 3123, RY5088):
--   * Wired USB 8 kHz (3151:5029, MI_02, UP=0xFFFF, U=0x0002, Feat=65, Report ID 0x00):
--       - Read-only 0x8F (GET_USB_VERSION) validates model_id == 0x0C33 (R85 HE) so other
--         ~99 RongYuan 3151:5029 models are never touched.
--       - Init switches once (only if needed) into Mode 21 (0x15, LightScreenColor) via 0x07.
--       - Volatile RAM-only 0x0E (FEA_CMD_SET_WINDOS): single 65B Feature Report, ~3ms,
--         ZERO Flash writes (verified 0x05/0x0F SettingsAck = 0 across all live frames).
--       - Restore reverts the user's pre-session 0x87 LED effect on clean exit.
--       - NEVER sends magnetic/Hall-Effect opcodes (0x65, 0x1B..0x1E), KB options (0x09),
--         keymatrix/macros (0x0A, 0x0B), UserPic Flash writes (0x0C), or reset/boot (0x01/0x02/0x7F/0xC5).

local REPORT_ID = 0x00
local REPORT_LEN = 65

local MODEL_ID_R85HE = 0x0C33 -- 3123 ("ry5088_sg9047_1m_8k" / "R85HE")

local CMD_SET_LEDONOFF = 0x05
local CMD_SET_LEDPARAM = 0x07
local CMD_SET_WINDOS   = 0x0E
local CMD_GET_LEDONOFF = 0x85
local CMD_GET_LEDPARAM = 0x87
local CMD_GET_VERSION  = 0x8F

local MODE_SCREEN_SYNC = 0x15 -- 21 (LightScreenColor)

-- Saved pre-session 0x87 payload (7 bytes) for clean restore() on exit
local saved_led = nil

-- Physical 79-key ANSI_79_SG9047 layout for UI preview
local KEYMAP_ROWS = {
  {
    { label = "Esc", name = "Key: Escape", width = 1 },
    { width = 0.5 },
    { label = "F1", name = "Key: F1", width = 1 }, { label = "F2", name = "Key: F2", width = 1 },
    { label = "F3", name = "Key: F3", width = 1 }, { label = "F4", name = "Key: F4", width = 1 },
    { width = 0.25 },
    { label = "F5", name = "Key: F5", width = 1 }, { label = "F6", name = "Key: F6", width = 1 },
    { label = "F7", name = "Key: F7", width = 1 }, { label = "F8", name = "Key: F8", width = 1 },
    { width = 0.25 },
    { label = "F9", name = "Key: F9", width = 1 }, { label = "F10", name = "Key: F10", width = 1 },
    { label = "F11", name = "Key: F11", width = 1 }, { label = "F12", name = "Key: F12", width = 1 },
  },
  {
    { label = "`", name = "Key: `", width = 1 }, { label = "1", name = "Key: 1", width = 1 },
    { label = "2", name = "Key: 2", width = 1 }, { label = "3", name = "Key: 3", width = 1 },
    { label = "4", name = "Key: 4", width = 1 }, { label = "5", name = "Key: 5", width = 1 },
    { label = "6", name = "Key: 6", width = 1 }, { label = "7", name = "Key: 7", width = 1 },
    { label = "8", name = "Key: 8", width = 1 }, { label = "9", name = "Key: 9", width = 1 },
    { label = "0", name = "Key: 0", width = 1 }, { label = "-", name = "Key: -", width = 1 },
    { label = "=", name = "Key: =", width = 1 }, { label = "⌫", name = "Key: Backspace", width = 2 },
    { width = 0.25 },
    { label = "Del", name = "Key: Delete", width = 1 },
  },
  {
    { label = "Tab", name = "Key: Tab", width = 1.5 },
    { label = "Q", name = "Key: Q", width = 1 }, { label = "W", name = "Key: W", width = 1 },
    { label = "E", name = "Key: E", width = 1 }, { label = "R", name = "Key: R", width = 1 },
    { label = "T", name = "Key: T", width = 1 }, { label = "Y", name = "Key: Y", width = 1 },
    { label = "U", name = "Key: U", width = 1 }, { label = "I", name = "Key: I", width = 1 },
    { label = "O", name = "Key: O", width = 1 }, { label = "P", name = "Key: P", width = 1 },
    { label = "[", name = "Key: [", width = 1 }, { label = "]", name = "Key: ]", width = 1 },
    { label = "\\", name = "Key: \\", width = 1.5 },
    { width = 0.25 },
    { label = "PgUp", name = "Key: Page Up", width = 1 },
  },
  {
    { label = "Caps", name = "Key: Caps Lock", width = 1.75 },
    { label = "A", name = "Key: A", width = 1 }, { label = "S", name = "Key: S", width = 1 },
    { label = "D", name = "Key: D", width = 1 }, { label = "F", name = "Key: F", width = 1 },
    { label = "G", name = "Key: G", width = 1 }, { label = "H", name = "Key: H", width = 1 },
    { label = "J", name = "Key: J", width = 1 }, { label = "K", name = "Key: K", width = 1 },
    { label = "L", name = "Key: L", width = 1 }, { label = ";", name = "Key: ;", width = 1 },
    { label = "'", name = "Key: '", width = 1 }, { label = "Enter", name = "Key: Enter", width = 2.25 },
    { width = 0.25 },
    { label = "PgDn", name = "Key: Page Down", width = 1 },
  },
  {
    { label = "Shift", name = "Key: Left Shift", width = 2.25 },
    { label = "Z", name = "Key: Z", width = 1 }, { label = "X", name = "Key: X", width = 1 },
    { label = "C", name = "Key: C", width = 1 }, { label = "V", name = "Key: V", width = 1 },
    { label = "B", name = "Key: B", width = 1 }, { label = "N", name = "Key: N", width = 1 },
    { label = "M", name = "Key: M", width = 1 }, { label = ",", name = "Key: ,", width = 1 },
    { label = ".", name = "Key: .", width = 1 }, { label = "/", name = "Key: /", width = 1 },
    { label = "Shift", name = "Key: Right Shift", width = 1.75 },
    { width = 0.25 },
    { label = "↑", name = "Key: Up Arrow", width = 1 },
  },
  {
    { label = "Ctrl", name = "Key: Left Control", width = 1.25 },
    { label = "Win", name = "Key: Left Windows", width = 1.25 },
    { label = "Alt", name = "Key: Left Alt", width = 1.25 },
    { label = "Space", name = "Key: Space", width = 6.25 },
    { label = "Fn", name = "Key: Fn", width = 1 },
    { label = "Ctrl", name = "Key: Right Control", width = 1 },
    { width = 0.25 },
    { label = "←", name = "Key: Left Arrow", width = 1 },
    { label = "↓", name = "Key: Down Arrow", width = 1 },
    { label = "→", name = "Key: Right Arrow", width = 1 },
  },
}

local function clamp_u8(v)
  v = math.floor((tonumber(v) or 0) + 0.5)
  if v < 0 then return 0 end
  if v > 255 then return 255 end
  return v
end

local function rgb_to_hsv(r, g, b)
  r, g, b = r / 255.0, g / 255.0, b / 255.0
  local mx = math.max(r, g, b)
  local mn = math.min(r, g, b)
  local d = mx - mn
  local h = 0.0
  if d > 1e-6 then
    if mx == r then
      h = ((g - b) / d) % 6.0
    elseif mx == g then
      h = (b - r) / d + 2.0
    else
      h = (r - g) / d + 4.0
    end
    h = h * 60.0
    if h < 0 then h = h + 360.0 end
  end
  local s = (mx > 1e-6) and (d / mx) or 0.0
  return h, s, mx
end

local function hsv_to_rgb(h, s, v)
  h = h % 360.0
  local c = v * s
  local x = c * (1.0 - math.abs(((h / 60.0) % 2.0) - 1.0))
  local m = v - c
  local r, g, b = 0, 0, 0
  if h < 60 then r, g, b = c, x, 0
  elseif h < 120 then r, g, b = x, c, 0
  elseif h < 180 then r, g, b = 0, c, x
  elseif h < 240 then r, g, b = 0, x, c
  elseif h < 300 then r, g, b = x, 0, c
  else r, g, b = c, 0, x end
  return clamp_u8((r + m) * 255.0), clamp_u8((g + m) * 255.0), clamp_u8((b + m) * 255.0)
end

-- Build 65-byte Feature Report with Bit7 checksum at byte index 9 (1-based, i.e. buf[8])
local function build_bit7(cmd, a1, a2, a3, a4, a5, a6)
  local b1 = cmd & 0xFF
  local b2 = (a1 or 0) & 0xFF
  local b3 = (a2 or 0) & 0xFF
  local b4 = (a3 or 0) & 0xFF
  local b5 = (a4 or 0) & 0xFF
  local b6 = (a5 or 0) & 0xFF
  local b7 = (a6 or 0) & 0xFF
  local ck = (0xFF - ((b1 + b2 + b3 + b4 + b5 + b6 + b7) & 0xFF)) & 0xFF
  return string.char(REPORT_ID, b1, b2, b3, b4, b5, b6, b7, ck) .. string.rep("\0", REPORT_LEN - 9)
end

local function send_ram_rgb(hid, r, g, b)
  r = clamp_u8(r)
  g = clamp_u8(g)
  b = clamp_u8(b)
  if r == 255 and g == 255 and b == 255 then
    r, g, b = 250, 250, 250
  end
  hid.send_feature(build_bit7(CMD_SET_WINDOS, r, g, b))
end

-- Build 65-byte Feature Report with Bit8 checksum at byte index 10 (1-based, i.e. buf[9])
local function build_bit8(cmd, a1, a2, a3, a4, a5, a6, a7)
  local b1 = cmd & 0xFF
  local b2 = (a1 or 0) & 0xFF
  local b3 = (a2 or 0) & 0xFF
  local b4 = (a3 or 0) & 0xFF
  local b5 = (a4 or 0) & 0xFF
  local b6 = (a5 or 0) & 0xFF
  local b7 = (a6 or 0) & 0xFF
  local b8 = (a7 or 0) & 0xFF
  local ck = (0xFF - ((b1 + b2 + b3 + b4 + b5 + b6 + b7 + b8) & 0xFF)) & 0xFF
  return string.char(REPORT_ID, b1, b2, b3, b4, b5, b6, b7, b8, ck) .. string.rep("\0", REPORT_LEN - 10)
end

-- Send read-only GET command and extract payload bytes (handles optional echoed cmd checksum)
local function query_get(hid, cmd)
  hid.send_feature(build_bit7(cmd))
  util.sleep_ms(15)
  local rep = hid.get_feature(REPORT_ID, REPORT_LEN)
  if type(rep) ~= "string" or #rep < 10 then
    return nil
  end
  if string.byte(rep, 2) ~= (cmd & 0xFF) then
    return nil
  end
  local echo_ck = (0xFF - (cmd & 0xFF)) & 0xFF
  local start_idx = (string.byte(rep, 3) == echo_ck) and 4 or 3
  return string.sub(rep, start_idx)
end

local function ensure_screen_sync_mode(hid)
  -- 1. If master backlight is in power-save/off (0x01), turn it back on (0x00)
  local onoff = query_get(hid, CMD_GET_LEDONOFF)
  if onoff and #onoff >= 1 and string.byte(onoff, 1) == 0x01 then
    hid.send_feature(build_bit7(CMD_SET_LEDONOFF, 0x00))
    util.sleep_ms(30)
  end

  -- 2. Snapshot current 0x87 LED parameters once for restore(), and enter Mode 21 only if needed
  local led = query_get(hid, CMD_GET_LEDPARAM)
  if led and #led >= 7 then
    local eff, spd, bri, opt, r, g, b = string.byte(led, 1, 7)
    if saved_led == nil and eff ~= MODE_SCREEN_SYNC then
      saved_led = { eff, spd, bri, opt, r, g, b }
      util.log("INFO", string.format(
        "Saved R85 HE LED state: eff=0x%02X spd=%d bri=%d opt=0x%02X rgb=#%02X%02X%02X",
        eff, spd, bri, opt, r, g, b
      ))
    end
    if eff == MODE_SCREEN_SYNC and bri == 4 and opt == 0x00 then
      -- Already in Mode 21 with full brightness & opt=0 -> 0 Flash writes!
      return
    end
  end

  -- Switch once into Mode 21 (LightScreenColor): exact bytes from iot_driver_v215.exe
  hid.send_feature(build_bit8(CMD_SET_LEDPARAM, MODE_SCREEN_SYNC, 0x04, 0x04, 0x00, 0x00, 0x00, 0x00))
  util.sleep_ms(55)
end

return {
  id = "attack_shark_r85he",
  name = "Attack Shark R85 HE",
  version = "1.0.0",
  transports = {
    {
      id = "wired",
      kind = "wired",
      priority = 1,
      vid = 0x3151,
      pid = 0x5029,
      usage_page = 0xFFFF,
      usage = 0x0002,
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
  effects = {
    {
      id = "static",
      name = "Static",
      name_ru = "Статика",
      description = "Solid layout color (0% idle CPU, RAM-only)",
      description_ru = "Статичный цвет раскладки (0% CPU в простое, чистый RAM)",
      fps = 0,
      params = {},
    },
    {
      id = "breathing",
      name = "Breathing",
      name_ru = "Дыхание",
      description = "Smooth whole-board breathing in active layout color (RAM-only 0x0E, 0 Flash writes)",
      description_ru = "Плавное дыхание всей клавиатуры в цвете раскладки (чистый RAM 0x0E, 0 записей во Flash)",
      fps = 25,
      params = {
        { key = "speed", label = "Speed", label_ru = "Скорость", kind = "slider", min = 15, max = 200, step = 5, unit = "%", default = 80 },
        { key = "min_brightness", label = "Minimum glow", label_ru = "Мин. яркость", kind = "slider", min = 10, max = 85, step = 5, unit = "%", default = 30 },
      },
    },
    {
      id = "hue_drift",
      name = "Hue Drift",
      name_ru = "Перелив оттенка",
      description = "Gentle hue shimmer around active layout color (RAM-only 0x0E, 0 Flash writes)",
      description_ru = "Мягкое качание оттенка вокруг цвета текущей раскладки (чистый RAM 0x0E, 0 записей во Flash)",
      fps = 25,
      params = {
        { key = "speed", label = "Speed", label_ru = "Скорость", kind = "slider", min = 15, max = 200, step = 5, unit = "%", default = 75 },
        { key = "range", label = "Hue shift", label_ru = "Амплитуда оттенка", kind = "slider", min = 5, max = 60, step = 5, unit = "°", default = 20 },
      },
    },
  },
  keymap = {
    rows = KEYMAP_ROWS,
    extra_keys = {},
  },

  probe = function(transport_id, hid)
    if transport_id ~= "wired" then
      return { ok = false }
    end
    local ver = query_get(hid, CMD_GET_VERSION)
    if not ver or #ver < 2 then
      return { ok = false }
    end
    local lo, hi = string.byte(ver, 1, 2)
    local model_id = lo + hi * 256
    if model_id ~= MODEL_ID_R85HE then
      util.log("DEBUG", string.format("Ignoring 3151:5029 device with model_id=0x%04X (expected 0x%04X)", model_id, MODEL_ID_R85HE))
      return { ok = false }
    end
    return { ok = true, online = true }
  end,

  init = function(ctx, hid)
    ensure_screen_sync_mode(hid)
  end,

  on_reconnect = function(ctx, hid)
    ensure_screen_sync_mode(hid)
  end,

  set_color = function(ctx, hid, r, g, b)
    send_ram_rgb(hid, r, g, b)
  end,

  render_effect = function(ctx, hid, effect_id, params, elapsed_ms, base_rgb, _overlays)
    local t = (elapsed_ms or 0) / 1000.0
    local br, bg, bb = base_rgb.r & 0xFF, base_rgb.g & 0xFF, base_rgb.b & 0xFF

    if effect_id == "breathing" then
      local spd = (tonumber(params.speed) or 80) / 100.0
      local min_f = (tonumber(params.min_brightness) or 30) / 100.0
      local w = 0.5 - 0.5 * math.cos(t * spd * 1.8)
      local mul = min_f + (1.0 - min_f) * w
      send_ram_rgb(hid, br * mul, bg * mul, bb * mul)
      return true
    end

    if effect_id == "hue_drift" then
      local spd = (tonumber(params.speed) or 75) / 100.0
      local range = tonumber(params.range) or 20
      local h, s, v = rgb_to_hsv(br, bg, bb)
      local shift = math.sin(t * spd * 1.4) * range
      local r, g, b = hsv_to_rgb(h + shift, s, v)
      send_ram_rgb(hid, r, g, b)
      return true
    end

    send_ram_rgb(hid, br, bg, bb)
    return true
  end,

  restore = function(ctx, hid)
    if saved_led and saved_led[1] ~= MODE_SCREEN_SYNC then
      hid.send_feature(build_bit8(
        CMD_SET_LEDPARAM,
        saved_led[1], saved_led[2], saved_led[3], saved_led[4],
        saved_led[5], saved_led[6], saved_led[7]
      ))
      util.sleep_ms(45)
      saved_led = nil
    end
  end,
}

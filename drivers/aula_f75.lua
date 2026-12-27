-- AULA F75 Native RAM-Only Driver for UKL Display v2
--
-- Verified on hardware against official OemDrv.exe (BYCOMBO4 v2.0, CDev3632 & CDevG5KB):
--   * Wired USB-C (258A:010C, MI_01&Col06, UP=0xFF00, Feat=520, Report ID 0x06):
--       - Read-only 0x84 config check (validates 5A A5 signature)
--       - Volatile RAM-only 0x08 live frame (`06 08 00 00 01 00 7A 01` + 126 interleaved RGB)
--       - NEVER varies the 0x08 header; NEVER writes to Flash!
--   * Wireless 2.4 GHz (3554:FA09, MI_01&Col01, UP=0xFF02, U=0x0002, Out=20/In=20, Report ID 0x13):
--       - Read-only 0x07 GET_ONLINE + 0x4A battery/charging query
--       - Volatile RAM-only 0x88: sub=2 (1x 20B solid color) and sub=1 (per-key groups <= 200B)
--       - Async push events 0x0A: [02 00/01] online/offline, [05 pct pwr] battery & USB charging
--       - NEVER sends 0x04/0x02/0x09 (Flash) or 0x06 (Factory Reset)!

local REPORT_ID_24G = 0x13
local CMD_24G_SET_LED = 0x04
local CMD_24G_ONLINE = 0x07
local CMD_24G_EVENT = 0x0A
local CMD_24G_GET_LED = 0x44
local CMD_24G_BATTERY = 0x4A
local CMD_24G_LIVE = 0x88
local MAX_24G_PAYLOAD = 200
local CHUNK_24G_GAP_MS = 3

-- Official AULA F75 wireless LED sleep values (SleepHW = seconds / 30, from KB.ini)
local VALID_SLEEP_HW = {
  [2] = true, [3] = true, [4] = true, [6] = true, [8] = true,
  [10] = true, [20] = true, [30] = true, [40] = true,
}

local REPORT_ID_WIRED = 0x06
local WIRED_REPORT_LEN = 520
local WIRED_LIVE_HEADER = string.char(0x06, 0x08, 0x00, 0x00, 0x01, 0x00, 0x7A, 0x01)
local WIRED_READ_LED_HEADER = string.char(0x06, 0x84, 0x00, 0x00, 0x01, 0x00, 0x80, 0x00)

-- Canonical OpenRGB LED name -> AULA F75 hardware matrix index (from KB.ini, with 53=RAlt, 59=Fn)
local KEY_INDEX = {
  -- Row 1: Esc, F1..F12
  ["Key: Escape"] = 0,
  ["Key: F1"] = 12, ["Key: F2"] = 18, ["Key: F3"] = 24, ["Key: F4"] = 30,
  ["Key: F5"] = 36, ["Key: F6"] = 42, ["Key: F7"] = 48, ["Key: F8"] = 54,
  ["Key: F9"] = 60, ["Key: F10"] = 66, ["Key: F11"] = 72, ["Key: F12"] = 78,

  -- Row 2: `, 1..0, -, =, Backspace, Delete
  ["Key: `"] = 1,
  ["Key: 1"] = 7,  ["Key: 2"] = 13, ["Key: 3"] = 19, ["Key: 4"] = 25, ["Key: 5"] = 31,
  ["Key: 6"] = 37, ["Key: 7"] = 43, ["Key: 8"] = 49, ["Key: 9"] = 55, ["Key: 0"] = 61,
  ["Key: -"] = 67, ["Key: ="] = 73, ["Key: Backspace"] = 79, ["Key: Delete"] = 85,

  -- Row 3: Tab, Q..P, [, ], \, Page Up
  ["Key: Tab"] = 2,
  ["Key: Q"] = 8,  ["Key: W"] = 14, ["Key: E"] = 20, ["Key: R"] = 26, ["Key: T"] = 32,
  ["Key: Y"] = 38, ["Key: U"] = 44, ["Key: I"] = 50, ["Key: O"] = 56, ["Key: P"] = 62,
  ["Key: ["] = 68, ["Key: ]"] = 74, ["Key: \\"] = 80, ["Key: Page Up"] = 86,

  -- Row 4: Caps Lock, A..L, ;, ', Enter, Page Down
  ["Key: Caps Lock"] = 3,
  ["Key: A"] = 9,  ["Key: S"] = 15, ["Key: D"] = 21, ["Key: F"] = 27, ["Key: G"] = 33,
  ["Key: H"] = 39, ["Key: J"] = 45, ["Key: K"] = 51, ["Key: L"] = 57,
  ["Key: ;"] = 63, ["Key: '"] = 69, ["Key: Enter"] = 81, ["Key: Page Down"] = 87,

  -- Row 5: LShift, Z..M, ,, ., /, RShift, Up, End
  ["Key: Left Shift"] = 4,
  ["Key: Z"] = 10, ["Key: X"] = 16, ["Key: C"] = 22, ["Key: V"] = 28, ["Key: B"] = 34,
  ["Key: N"] = 40, ["Key: M"] = 46, ["Key: ,"] = 52, ["Key: ."] = 58, ["Key: /"] = 64,
  ["Key: Right Shift"] = 70, ["Key: Up Arrow"] = 82, ["Key: End"] = 88,

  -- Row 6: LCtrl, LWin, LAlt, Space, RAlt, Fn, RCtrl, Left, Down, Right
  ["Key: Left Control"] = 5, ["Key: Left Windows"] = 11, ["Key: Left Alt"] = 17,
  ["Key: Space"] = 35,
  ["Key: Right Alt"] = 53, ["Key: Fn"] = 59, ["Key: Right Control"] = 59,
  ["Key: Left Arrow"] = 77, ["Key: Down Arrow"] = 83, ["Key: Right Arrow"] = 89,
}

-- Deduplicated list of all 80 active hardware matrix indices
local ALL_INDICES = {
  0, 12, 18, 24, 30, 36, 42, 48, 54, 60, 66, 72, 78, 88,
  1, 7, 13, 19, 25, 31, 37, 43, 49, 55, 61, 67, 73, 79, 85,
  2, 8, 14, 20, 26, 32, 38, 44, 50, 56, 62, 68, 74, 80, 86,
  3, 9, 15, 21, 27, 33, 39, 45, 51, 57, 63, 69, 81,
  4, 10, 16, 22, 28, 34, 40, 46, 52, 58, 64, 70, 82,
  5, 11, 17, 35, 53, 59, 77, 83, 89, 87,
}
table.sort(ALL_INDICES)

-- Physical 75% keymap for the Settings UI interactive key picker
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
    { label = "End", name = "Key: End", width = 1 },
  },
  {
    { label = "Ctrl", name = "Key: Left Control", width = 1.25 },
    { label = "Win", name = "Key: Left Windows", width = 1.25 },
    { label = "Alt", name = "Key: Left Alt", width = 1.25 },
    { label = "Space", name = "Key: Space", width = 6.25 },
    { label = "Alt", name = "Key: Right Alt", width = 1 },
    { label = "Fn", name = "Key: Fn", width = 1 },
    { width = 0.25 },
    { label = "←", name = "Key: Left Arrow", width = 1 },
    { label = "↓", name = "Key: Down Arrow", width = 1 },
    { label = "→", name = "Key: Right Arrow", width = 1 },
  },
}

local function checksum_24g(bytes19)
  local s = 0
  for i = 1, 19 do
    s = (s + string.byte(bytes19, i)) & 0xFF
  end
  return s
end

local function build_24g_frame(cmd, total, index, sub, chunk)
  local plen = #chunk
  local header = string.char(
    REPORT_ID_24G,
    cmd & 0xFF,
    total & 0xFF,
    index & 0xFF,
    ((sub << 4) | plen) & 0xFF
  )
  local pad = string.rep("\0", 14 - plen)
  local body19 = header .. chunk .. pad
  return body19 .. string.char(checksum_24g(body19))
end

local function verify_24g_packet(pkt)
  if type(pkt) ~= "string" or #pkt ~= 20 then
    return false
  end
  if string.byte(pkt, 1) ~= REPORT_ID_24G then
    return false
  end
  return checksum_24g(pkt) == string.byte(pkt, 20)
end

local WIRED_TAIL_PAD = string.rep("\0", WIRED_REPORT_LEN - 8 - 126 * 3)
local ACTIVE_INDEX_SET = {}
for _, idx in ipairs(ALL_INDICES) do
  ACTIVE_INDEX_SET[idx] = true
end

local WIRED_PARTS_BUF = {}
local function build_wired_frame(colors_by_idx)
  -- 8-byte fixed header + 126 * 3 interleaved RGB + 134 zero bytes = 520 bytes
  WIRED_PARTS_BUF[1] = WIRED_LIVE_HEADER
  for idx = 0, 125 do
    local c = colors_by_idx[idx]
    if c then
      WIRED_PARTS_BUF[idx + 2] = string.char(c[1] & 0xFF, c[2] & 0xFF, c[3] & 0xFF)
    else
      WIRED_PARTS_BUF[idx + 2] = "\0\0\0"
    end
  end
  WIRED_PARTS_BUF[128] = WIRED_TAIL_PAD
  return table.concat(WIRED_PARTS_BUF, "", 1, 128)
end

local function build_wired_solid_frame(r, g, b)
  local rgb3 = string.char(r & 0xFF, g & 0xFF, b & 0xFF)
  WIRED_PARTS_BUF[1] = WIRED_LIVE_HEADER
  for idx = 0, 125 do
    WIRED_PARTS_BUF[idx + 2] = ACTIVE_INDEX_SET[idx] and rgb3 or "\0\0\0"
  end
  WIRED_PARTS_BUF[128] = WIRED_TAIL_PAD
  return table.concat(WIRED_PARTS_BUF, "", 1, 128)
end

local function send_24g_solid(hid, r, g, b)
  local pkt = build_24g_frame(CMD_24G_LIVE, 1, 0, 2, string.char(r & 0xFF, g & 0xFF, b & 0xFF))
  hid.write(pkt, 500)
end

-- Read 128-byte 2.4 GHz LED config block via 0x44 (validates length, 5A A5 magic, and byte[14]==0x01)
local function read_24g_config_44(hid)
  for _ = 1, 8 do
    if not hid.read(20, 15) then break end
  end
  hid.write(build_24g_frame(CMD_24G_GET_LED, 1, 0, 0, ""), 400)
  local chunks = {}
  local received = 0
  local total = nil
  for _ = 1, 24 do
    local p = hid.read(20, 180)
    if not p then
      if total and received >= total then break end
    elseif verify_24g_packet(p) and string.byte(p, 2) == CMD_24G_GET_LED then
      total = string.byte(p, 3) & 0x7F
      local idx = string.byte(p, 4)
      local plen = string.byte(p, 5) & 0x0F
      if chunks[idx] == nil then
        received = received + 1
      end
      chunks[idx] = string.sub(p, 6, 5 + plen)
      if received >= total then break end
    end
  end
  if not total or received < total then
    return nil
  end
  local parts = {}
  for i = 0, total - 1 do
    if not chunks[i] then return nil end
    parts[#parts + 1] = chunks[i]
  end
  local cfg = table.concat(parts)
  if #cfg ~= 128 then return nil end
  -- 1-based Lua indices: byte 15 (0-based 14) must be 0x01 for 2.4G; bytes 127..128 must be 5A A5
  if string.byte(cfg, 15) ~= 0x01 or string.byte(cfg, 127) ~= 0x5A or string.byte(cfg, 128) ~= 0xA5 then
    return nil
  end
  return cfg
end

local function clamp_u8(v)
  v = math.floor(v + 0.5)
  if v < 0 then return 0 end
  if v > 255 then return 255 end
  return v
end

-- Precomputed per-key deterministic star seeds + physical column (idx // 6)
local KEY_STAR = {}
for _, idx in ipairs(ALL_INDICES) do
  local h1 = (idx * 2654435761) & 0xFFFFFFFF
  local h2 = ((idx + 17) * 1597334677) & 0xFFFFFFFF
  KEY_STAR[idx] = {
    phase = (h1 % 6283) / 1000.0,
    freq = 0.65 + ((h2 % 1000) / 1000.0) * 0.75,
    col = idx // 6,
  }
end

local function apply_overlays(map, overlays)
  if overlays then
    for _, ov in ipairs(overlays) do
      local col = { ov.color.r & 0xFF, ov.color.g & 0xFF, ov.color.b & 0xFF }
      for _, key_name in ipairs(ov.keys) do
        local idx = KEY_INDEX[key_name]
        if idx ~= nil then
          map[idx] = col
        end
      end
    end
  end
  return map
end

local function resolve_colors(base_rgb, overlays)
  local map = {}
  local br, bg, bb = base_rgb.r & 0xFF, base_rgb.g & 0xFF, base_rgb.b & 0xFF
  for _, idx in ipairs(ALL_INDICES) do
    map[idx] = { br, bg, bb }
  end
  return apply_overlays(map, overlays)
end

local function send_color_map(ctx, hid, colors, fallback_rgb)
  if ctx.transport_id == "wired" then
    hid.send_feature(build_wired_frame(colors))
    return true
  end

  if ctx.transport_id == "wireless_24g" then
    local groups = {}
    local order = {}
    for _, idx in ipairs(ALL_INDICES) do
      local c = colors[idx]
      local key = (c[1] << 16) | (c[2] << 8) | c[3]
      local grp = groups[key]
      if not grp then
        grp = { r = c[1], g = c[2], b = c[3], indices = {} }
        groups[key] = grp
        order[#order + 1] = grp
      end
      grp.indices[#grp.indices + 1] = idx
    end

    if #order == 1 then
      send_24g_solid(hid, order[1].r, order[1].g, order[1].b)
      return true
    end

    local parts = {}
    local total_len = 0
    for _, grp in ipairs(order) do
      local n = #grp.indices
      total_len = total_len + 4 + n
      parts[#parts + 1] = string.char(grp.r, grp.g, grp.b, n)
      for i = 1, n do
        parts[#parts + 1] = string.char(grp.indices[i])
      end
    end

    if total_len > MAX_24G_PAYLOAD then
      send_24g_solid(hid, fallback_rgb.r, fallback_rgb.g, fallback_rgb.b)
      return true
    end

    local payload = table.concat(parts)
    local total_chunks = (#payload + 13) // 14
    for ci = 0, total_chunks - 1 do
      local start_pos = ci * 14 + 1
      local chunk = string.sub(payload, start_pos, start_pos + 13)
      hid.write(build_24g_frame(CMD_24G_LIVE, total_chunks, ci, 1, chunk), 500)
      if ci + 1 < total_chunks then
        util.sleep_ms(CHUNK_24G_GAP_MS)
      end
    end
    return true
  end

  return false
end

return {
  id = "aula_f75",
  name = "AULA F75",
  version = "1.0.0",
  transports = {
    {
      id = "wired",
      kind = "wired",
      priority = 1,
      vid = 0x258A,
      pid = 0x010C,
      usage_page = 0xFF00,
      feature_len = WIRED_REPORT_LEN,
      report_id = REPORT_ID_WIRED,
      keepalive_ms = 800,
      min_frame_gap_ms = 16,
      idle_pause = false,
      async_events = false,
    },
    {
      id = "wireless_24g",
      kind = "wireless",
      priority = 2,
      vid = 0x3554,
      pid = 0xFA09,
      usage_page = 0xFF02,
      usage = 0x0002,
      output_len = 20,
      input_len = 20,
      report_id = REPORT_ID_24G,
      keepalive_ms = 800,
      min_frame_gap_ms = 4,
      idle_pause = true,
      async_events = true,
    },
  },
  capabilities = {
    per_key = true,
    solid_fast_path = true,
    battery = true,
  },
  sleep_timeout = {
    transports = { "wireless_24g" },
    options = {
      { seconds = 60,   label = "1 min",   label_ru = "1 мин" },
      { seconds = 90,   label = "1.5 min", label_ru = "1.5 мин" },
      { seconds = 120,  label = "2 min",   label_ru = "2 мин" },
      { seconds = 180,  label = "3 min",   label_ru = "3 мин" },
      { seconds = 240,  label = "4 min",   label_ru = "4 мин" },
      { seconds = 300,  label = "5 min",   label_ru = "5 мин" },
      { seconds = 600,  label = "10 min",  label_ru = "10 мин" },
      { seconds = 900,  label = "15 min",  label_ru = "15 мин" },
      { seconds = 1200, label = "20 min",  label_ru = "20 мин" },
    },
  },
  effects = {
    {
      id = "static",
      name = "Static",
      name_ru = "Статика",
      description = "Solid layout color (0% idle CPU)",
      description_ru = "Статичный цвет раскладки (0% CPU в простое)",
      fps = 0,
      params = {},
    },
    {
      id = "starlight",
      name = "Starlight",
      name_ru = "Звёздное небо",
      description = "Gentle per-key twinkling stars tinted by your active layout (RAM-only, 0 Flash writes)",
      description_ru = "Клавиши мягко мерцают как звёзды в цвете текущей раскладки (чистый RAM, 0 записей во Flash)",
      fps = 24,
      fps_wireless = 9,
      params = {
        { key = "speed", label = "Speed", label_ru = "Скорость мерцания", kind = "slider", min = 15, max = 200, step = 5, unit = "%", default = 100 },
        { key = "density", label = "Star density", label_ru = "Плотность звёзд", kind = "slider", min = 15, max = 100, step = 5, unit = "%", default = 55 },
        { key = "min_brightness", label = "Base glow", label_ru = "Фоновая яркость", kind = "slider", min = 15, max = 90, step = 5, unit = "%", default = 45 },
        { key = "sparkle", label = "White glint", label_ru = "Блик к белому", kind = "slider", min = 0, max = 60, step = 5, unit = "%", default = 20 },
        { key = "wireless_static", label = "Static on 2.4 GHz (battery saver)", label_ru = "Статика на 2.4 GHz (экономия батареи)", kind = "toggle", default = false },
      },
    },
    {
      id = "breathing",
      name = "Breathing",
      name_ru = "Дыхание",
      description = "Smooth rhythmic pulse in active layout color (RAM-only)",
      description_ru = "Плавное дыхание всей клавиатуры в цвете текущей раскладки (чистый RAM)",
      fps = 24,
      fps_wireless = 12,
      params = {
        { key = "speed", label = "Speed", label_ru = "Скорость", kind = "slider", min = 15, max = 200, step = 5, unit = "%", default = 80 },
        { key = "min_brightness", label = "Minimum glow", label_ru = "Мин. яркость", kind = "slider", min = 10, max = 85, step = 5, unit = "%", default = 30 },
        { key = "wireless_static", label = "Static on 2.4 GHz (battery saver)", label_ru = "Статика на 2.4 GHz (экономия батареи)", kind = "toggle", default = false },
      },
    },
    {
      id = "wave",
      name = "Soft Wave",
      name_ru = "Мягкая волна",
      description = "Flowing brightness wave across the keyboard in active layout color (RAM-only)",
      description_ru = "Плавный перелив волны по клавишам в цвете текущей раскладки (чистый RAM)",
      fps = 24,
      fps_wireless = 9,
      params = {
        { key = "speed", label = "Speed", label_ru = "Скорость", kind = "slider", min = 15, max = 200, step = 5, unit = "%", default = 90 },
        { key = "min_brightness", label = "Base glow", label_ru = "Фоновая яркость", kind = "slider", min = 15, max = 90, step = 5, unit = "%", default = 40 },
        {
          key = "direction",
          label = "Direction",
          label_ru = "Направление",
          kind = "select",
          default = "right",
          options = {
            { value = "right", label = "Left → Right", label_ru = "Слева направо" },
            { value = "left", label = "Right → Left", label_ru = "Справа налево" },
          },
        },
        { key = "wireless_static", label = "Static on 2.4 GHz (battery saver)", label_ru = "Статика на 2.4 GHz (экономия батареи)", kind = "toggle", default = false },
      },
    },
  },
  keymap = {
    rows = KEYMAP_ROWS,
    extra_keys = {},
  },

  probe = function(transport_id, hid)
    if transport_id == "wired" then
      local req = WIRED_READ_LED_HEADER .. string.rep("\0", WIRED_REPORT_LEN - 8)
      hid.send_feature(req)
      util.sleep_ms(25)
      local rep = hid.get_feature(REPORT_ID_WIRED, WIRED_REPORT_LEN)
      if not rep or #rep < 136 then
        return { ok = false }
      end
      if string.byte(rep, 1) ~= REPORT_ID_WIRED or string.byte(rep, 2) ~= 0x84 then
        return { ok = false }
      end
      -- 128-byte config block starts at byte 9 (1-based) -> magic 5A A5 at bytes 135..136
      if string.byte(rep, 135) == 0x5A and string.byte(rep, 136) == 0xA5 then
        return { ok = true, online = true }
      end
      return { ok = false }
    end

    if transport_id == "wireless_24g" then
      -- Drain any stale buffered packets before querying 0x07
      for _ = 1, 8 do
        local stale = hid.read(20, 15)
        if not stale then break end
      end

      hid.write(build_24g_frame(CMD_24G_ONLINE, 1, 0, 0, ""), 400)
      local online = nil
      for _ = 1, 6 do
        local p = hid.read(20, 120)
        if not p then break end
        if verify_24g_packet(p) and (string.byte(p, 2) & 0x7F) == CMD_24G_ONLINE then
          online = (string.byte(p, 6) == 1)
          break
        end
      end
      if online == nil then
        return { ok = false }
      end

      local battery = nil
      local charging = nil
      if online then
        hid.write(build_24g_frame(CMD_24G_BATTERY, 1, 0, 0, ""), 400)
        for _ = 1, 6 do
          local p = hid.read(20, 120)
          if not p then break end
          if verify_24g_packet(p) and (string.byte(p, 2) & 0x7F) == CMD_24G_BATTERY then
            battery = string.byte(p, 6)
            charging = (string.byte(p, 7) == 0x10)
            break
          end
        end
      end
      return { ok = true, online = online, battery = battery, charging = charging }
    end

    return { ok = false }
  end,

  init = function(_ctx, _hid)
    -- No Flash writes or mode switching required; 0x88 / 0x08 override onboard effects directly.
    return true
  end,

  set_color = function(ctx, hid, r, g, b)
    if ctx.transport_id == "wired" then
      hid.send_feature(build_wired_solid_frame(r, g, b))
      return true
    end

    if ctx.transport_id == "wireless_24g" then
      send_24g_solid(hid, r, g, b)
      return true
    end
    return false
  end,

  set_keys = function(ctx, hid, base_rgb, overlays)
    local colors = resolve_colors(base_rgb, overlays)
    return send_color_map(ctx, hid, colors, base_rgb)
  end,

  render_effect = function(ctx, hid, effect_id, params, elapsed_ms, base_rgb, overlays)
    local t = (elapsed_ms or 0) / 1000.0
    local br, bg, bb = base_rgb.r & 0xFF, base_rgb.g & 0xFF, base_rgb.b & 0xFF
    local is_wireless = (ctx.transport_id == "wireless_24g")
    local has_overlays = overlays and (#overlays > 0)

    if effect_id == "breathing" then
      local spd = (tonumber(params.speed) or 80) / 100.0
      local min_f = (tonumber(params.min_brightness) or 30) / 100.0
      local w = 0.5 - 0.5 * math.cos(t * spd * 1.8)
      local mul = min_f + (1.0 - min_f) * w
      local c = { clamp_u8(br * mul), clamp_u8(bg * mul), clamp_u8(bb * mul) }
      if is_wireless and not has_overlays then
        send_24g_solid(hid, c[1], c[2], c[3])
        return true
      end
      local map = {}
      for _, idx in ipairs(ALL_INDICES) do
        map[idx] = c
      end
      apply_overlays(map, overlays)
      return send_color_map(ctx, hid, map, base_rgb)
    end

    if effect_id == "starlight" then
      local spd = (tonumber(params.speed) or 100) / 100.0
      local density = (tonumber(params.density) or 55) / 100.0
      local min_f = (tonumber(params.min_brightness) or 45) / 100.0
      local sparkle_f = (tonumber(params.sparkle) or 20) / 100.0
      local peak_lum = math.max(br, bg, bb)
      local thresh = 1.0 - density * 0.85
      if thresh < 0.08 then thresh = 0.08 end
      local inv_span = 1.0 / (1.0 - thresh)

      -- On 2.4 GHz quantize into 6 brightness steps so payload stays <= 116B (limit 200B)
      local quant_palette = nil
      if is_wireless then
        quant_palette = {}
        for s = 0, 5 do
          local frac = s / 5.0
          local mul = min_f + (1.0 - min_f) * frac
          local sp = (s >= 4) and (sparkle_f * ((s - 3) / 2.0)) or 0.0
          local r = clamp_u8(br * mul * (1.0 - sp) + peak_lum * sp)
          local g = clamp_u8(bg * mul * (1.0 - sp) + peak_lum * sp)
          local b = clamp_u8(bb * mul * (1.0 - sp) + peak_lum * sp)
          quant_palette[s] = { r, g, b }
        end
      end

      local map = {}
      for _, idx in ipairs(ALL_INDICES) do
        local st = KEY_STAR[idx]
        local w = 0.5 + 0.5 * math.sin(t * spd * 2.1 * st.freq + st.phase)
        local spark = 0.0
        if w > thresh then
          local norm = (w - thresh) * inv_span
          spark = norm * norm
        end
        local level = 0.22 * w + 0.78 * spark
        if is_wireless then
          local step = math.floor(level * 5.0 + 0.5)
          if step < 0 then step = 0 elseif step > 5 then step = 5 end
          map[idx] = quant_palette[step]
        else
          local mul = min_f + (1.0 - min_f) * level
          local sp = spark * sparkle_f
          local r = clamp_u8(br * mul * (1.0 - sp) + peak_lum * sp)
          local g = clamp_u8(bg * mul * (1.0 - sp) + peak_lum * sp)
          local b = clamp_u8(bb * mul * (1.0 - sp) + peak_lum * sp)
          map[idx] = { r, g, b }
        end
      end
      apply_overlays(map, overlays)
      return send_color_map(ctx, hid, map, base_rgb)
    end

    if effect_id == "wave" then
      local spd = (tonumber(params.speed) or 90) / 100.0
      local min_f = (tonumber(params.min_brightness) or 40) / 100.0
      local dir = (params.direction == "left") and 1.0 or -1.0

      local quant_palette = nil
      if is_wireless then
        quant_palette = {}
        for s = 0, 5 do
          local mul = min_f + (1.0 - min_f) * (s / 5.0)
          quant_palette[s] = { clamp_u8(br * mul), clamp_u8(bg * mul), clamp_u8(bb * mul) }
        end
      end

      local map = {}
      for _, idx in ipairs(ALL_INDICES) do
        local col = KEY_STAR[idx].col
        local w = 0.5 + 0.5 * math.sin(col * 0.45 + dir * t * spd * 2.8)
        if is_wireless then
          local step = math.floor(w * 5.0 + 0.5)
          if step < 0 then step = 0 elseif step > 5 then step = 5 end
          map[idx] = quant_palette[step]
        else
          local mul = min_f + (1.0 - min_f) * w
          map[idx] = { clamp_u8(br * mul), clamp_u8(bg * mul), clamp_u8(bb * mul) }
        end
      end
      apply_overlays(map, overlays)
      return send_color_map(ctx, hid, map, base_rgb)
    end

    -- Fallback: static
    local colors = resolve_colors(base_rgb, overlays)
    return send_color_map(ctx, hid, colors, base_rgb)
  end,

  on_event = function(ctx, pkt)
    if ctx.transport_id ~= "wireless_24g" then
      return nil
    end
    if not verify_24g_packet(pkt) then
      return nil
    end
    local cmd = string.byte(pkt, 2)
    if cmd == CMD_24G_EVENT then
      local etype = string.byte(pkt, 6)
      if etype == 0x02 then
        return { online = (string.byte(pkt, 7) == 1) }
      elseif etype == 0x05 then
        return {
          battery = string.byte(pkt, 7),
          charging = (string.byte(pkt, 8) == 0x10),
        }
      end
    elseif (cmd & 0x7F) == CMD_24G_ONLINE then
      return { online = (string.byte(pkt, 6) == 1) }
    end
    return nil
  end,

  on_reconnect = function(_ctx, _hid)
    return true
  end,

  get_sleep_timeout = function(ctx, hid)
    if ctx.transport_id ~= "wireless_24g" then
      return nil
    end
    local cfg = read_24g_config_44(hid)
    if not cfg then
      return nil
    end
    -- 1-based index 25 == 0-based byte[24] (SleepHW in 30s steps)
    local hw = string.byte(cfg, 25)
    if not hw or hw == 0 then
      return nil
    end
    return hw * 30
  end,

  set_sleep_timeout = function(ctx, hid, seconds)
    if ctx.transport_id ~= "wireless_24g" then
      return false
    end
    if type(seconds) ~= "number" or (seconds % 30) ~= 0 then
      return false
    end
    local hw = seconds // 30
    if not VALID_SLEEP_HW[hw] then
      return false
    end

    -- Strict Read-Modify-Write on the same 2.4G transport (never write wired block!)
    local before = read_24g_config_44(hid)
    if not before then
      return false
    end
    if string.byte(before, 25) == hw then
      return true
    end

    local payload = string.sub(before, 1, 24) .. string.char(hw) .. string.sub(before, 26, 128)
    local total_chunks = (#payload + 13) // 14
    for _ = 1, 8 do
      if not hid.read(20, 15) then break end
    end
    for ci = 0, total_chunks - 1 do
      local start_pos = ci * 14 + 1
      local chunk = string.sub(payload, start_pos, start_pos + 13)
      hid.write(build_24g_frame(CMD_24G_SET_LED, total_chunks, ci, 0, chunk), 500)
      if ci + 1 < total_chunks then
        util.sleep_ms(15)
      end
    end
    -- Drain echoed ACKs
    for _ = 1, total_chunks do
      if not hid.read(20, 120) then break end
    end
    util.sleep_ms(120)

    local after = read_24g_config_44(hid)
    return after ~= nil and string.byte(after, 25) == hw
  end,

  restore = function(_ctx, _hid)
    -- Strictly RAM-only: stopping 0x88 / 0x08 lets the keyboard auto-revert in ~1.5-2s.
    return true
  end,
}

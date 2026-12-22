//! Lightweight optional OpenRGB SDK TCP client (std::net::TcpStream, zero tokio overhead).
//!
//! Disabled by default in `Config.backend.openrgb.enabled = false` — when disabled,
//! this module is never instantiated and opens zero sockets / spawns zero processes.

use crate::backend::RgbBackend;
use crate::model::{KeyCell, KeyMap, KeyOverlay, Rgb};
use anyhow::{Context, Result, anyhow, bail};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

const ORGB_MAGIC: &[u8; 4] = b"ORGB";
const PKT_REQUEST_CONTROLLER_COUNT: u32 = 0;
const PKT_REQUEST_CONTROLLER_DATA: u32 = 1;
const PKT_REQUEST_PROTOCOL_VERSION: u32 = 40;
const PKT_SET_CLIENT_NAME: u32 = 50;
const PKT_UPDATE_LEDS: u32 = 1050;
const PKT_UPDATE_MODE: u32 = 1101;
const DEVICE_TYPE_KEYBOARD: i32 = 5;

struct ParsedController {
    index: u32,
    name: String,
    device_type: i32,
    direct_mode_idx: Option<usize>,
    direct_mode_raw: Option<Vec<u8>>,
    led_names: Vec<String>,
    keymap: KeyMap,
}

pub struct OpenRgbClient {
    stream: TcpStream,
    controller_idx: u32,
    device_name: String,
    led_names: Vec<String>,
    led_index_map: HashMap<String, usize>,
    keymap: KeyMap,
}

impl OpenRgbClient {
    pub fn connect(host: &str, port: u16, preferred_name: &str) -> Result<Self> {
        let addr: SocketAddr = format!("{host}:{port}")
            .to_socket_addrs()
            .context("Invalid OpenRGB host:port")?
            .next()
            .ok_or_else(|| anyhow!("Cannot resolve OpenRGB address {host}:{port}"))?;

        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800))
            .with_context(|| format!("Cannot connect to OpenRGB SDK at {addr}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(1200)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(1200)));
        let _ = stream.set_nodelay(true);

        // Negotiate protocol v3 (widely supported) + set client name
        send_packet(&mut stream, 0, PKT_REQUEST_PROTOCOL_VERSION, &3u32.to_le_bytes())?;
        let (_, ver_payload) = recv_packet(&mut stream)?;
        let proto_ver = if ver_payload.len() >= 4 {
            u32::from_le_bytes(ver_payload[0..4].try_into().unwrap()).min(3)
        } else {
            2
        };

        let mut name_bytes = b"UKLDisplay2\0".to_vec();
        send_packet(&mut stream, 0, PKT_SET_CLIENT_NAME, &name_bytes)?;
        name_bytes.clear();

        // Enumerate controllers
        send_packet(&mut stream, 0, PKT_REQUEST_CONTROLLER_COUNT, &[])?;
        let (_, cnt_payload) = recv_packet(&mut stream)?;
        if cnt_payload.len() < 4 {
            bail!("Invalid OpenRGB controller count reply");
        }
        let count = u32::from_le_bytes(cnt_payload[0..4].try_into().unwrap());

        let mut keyboards = Vec::new();
        for idx in 0..count {
            let req = if proto_ver >= 1 {
                proto_ver.to_le_bytes().to_vec()
            } else {
                Vec::new()
            };
            send_packet(&mut stream, idx, PKT_REQUEST_CONTROLLER_DATA, &req)?;
            let (_, data) = recv_packet(&mut stream)?;
            if let Ok(ctrl) = parse_controller(idx, &data, proto_ver) {
                let is_kbd = ctrl.device_type == DEVICE_TYPE_KEYBOARD
                    || ctrl.name.to_ascii_lowercase().contains("keyboard")
                    || ctrl.name.to_ascii_lowercase().contains("kbd");
                if is_kbd {
                    keyboards.push(ctrl);
                }
            }
        }

        if keyboards.is_empty() {
            bail!("No keyboard found on OpenRGB server ({count} device(s) total)");
        }

        let chosen = if !preferred_name.trim().is_empty() {
            keyboards
                .iter()
                .position(|k| k.name.eq_ignore_ascii_case(preferred_name.trim()))
                .unwrap_or(0)
        } else {
            0
        };
        let ctrl = keyboards.swap_remove(chosen);

        // Best-effort switch to Direct mode
        if let (Some(mode_idx), Some(mode_raw)) = (ctrl.direct_mode_idx, ctrl.direct_mode_raw) {
            let mut payload = Vec::with_capacity(8 + mode_raw.len());
            let total_size = (8 + mode_raw.len()) as u32;
            payload.extend_from_slice(&total_size.to_le_bytes());
            payload.extend_from_slice(&(mode_idx as i32).to_le_bytes());
            payload.extend_from_slice(&mode_raw);
            let _ = send_packet(&mut stream, ctrl.index, PKT_UPDATE_MODE, &payload);
        }

        let led_index_map = ctrl
            .led_names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.clone(), i))
            .collect();

        Ok(Self {
            stream,
            controller_idx: ctrl.index,
            device_name: ctrl.name,
            led_names: ctrl.led_names,
            led_index_map,
            keymap: ctrl.keymap,
        })
    }

    fn send_colors(&mut self, colors: &[Rgb]) -> Result<()> {
        let count = colors.len() as u16;
        let data_size = (4 + 2 + colors.len() * 4) as u32;
        let mut payload = Vec::with_capacity(data_size as usize);
        payload.extend_from_slice(&data_size.to_le_bytes());
        payload.extend_from_slice(&count.to_le_bytes());
        for c in colors {
            payload.extend_from_slice(&[c.r, c.g, c.b, 0]);
        }
        send_packet(&mut self.stream, self.controller_idx, PKT_UPDATE_LEDS, &payload)
    }
}

impl RgbBackend for OpenRgbClient {
    fn id(&self) -> &str {
        "openrgb"
    }
    fn name(&self) -> &str {
        &self.device_name
    }
    fn keymap(&self) -> KeyMap {
        self.keymap.clone()
    }
    fn apply_solid(&mut self, rgb: Rgb) -> Result<()> {
        let colors = vec![rgb; self.led_names.len()];
        self.send_colors(&colors)
    }
    fn apply_per_key(&mut self, base: Rgb, overlays: &[KeyOverlay]) -> Result<()> {
        let mut colors = vec![base; self.led_names.len()];
        for ov in overlays {
            for k in &ov.keys {
                if let Some(&idx) = self.led_index_map.get(k) {
                    colors[idx] = ov.color;
                }
            }
        }
        self.send_colors(&colors)
    }
    fn restore(&mut self) -> Result<()> {
        Ok(())
    }
}

fn send_packet(stream: &mut TcpStream, dev_idx: u32, pkt_id: u32, payload: &[u8]) -> Result<()> {
    let mut hdr = [0u8; 16];
    hdr[0..4].copy_from_slice(ORGB_MAGIC);
    hdr[4..8].copy_from_slice(&dev_idx.to_le_bytes());
    hdr[8..12].copy_from_slice(&pkt_id.to_le_bytes());
    hdr[12..16].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    stream.write_all(&hdr)?;
    if !payload.is_empty() {
        stream.write_all(payload)?;
    }
    Ok(())
}

fn recv_packet(stream: &mut TcpStream) -> Result<(u32, Vec<u8>)> {
    let mut hdr = [0u8; 16];
    stream.read_exact(&mut hdr)?;
    if &hdr[0..4] != ORGB_MAGIC {
        bail!("Invalid OpenRGB magic header");
    }
    let pkt_id = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
    let len = u32::from_le_bytes(hdr[12..16].try_into().unwrap()) as usize;
    if len > 4 * 1024 * 1024 {
        bail!("OpenRGB packet too large ({len} bytes)");
    }
    let mut buf = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut buf)?;
    }
    Ok((pkt_id, buf))
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn u16(&mut self) -> Result<u16> {
        if self.pos + 2 > self.buf.len() {
            bail!("Unexpected EOF reading u16");
        }
        let v = u16::from_le_bytes(self.buf[self.pos..self.pos + 2].try_into().unwrap());
        self.pos += 2;
        Ok(v)
    }
    fn u32(&mut self) -> Result<u32> {
        if self.pos + 4 > self.buf.len() {
            bail!("Unexpected EOF reading u32");
        }
        let v = u32::from_le_bytes(self.buf[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        Ok(v)
    }
    fn i32(&mut self) -> Result<i32> {
        Ok(self.u32()? as i32)
    }
    fn skip(&mut self, n: usize) -> Result<()> {
        if self.pos + n > self.buf.len() {
            bail!("Unexpected EOF skipping {n}");
        }
        self.pos += n;
        Ok(())
    }
    fn string(&mut self) -> Result<String> {
        let len = self.u16()? as usize;
        if self.pos + len > self.buf.len() {
            bail!("Unexpected EOF reading string");
        }
        let raw = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        let trimmed = raw.strip_suffix(&[0]).unwrap_or(raw);
        Ok(String::from_utf8_lossy(trimmed).into_owned())
    }
}

fn parse_controller(index: u32, data: &[u8], proto_ver: u32) -> Result<ParsedController> {
    let mut c = Cursor::new(data);
    let _data_size = c.u32()?;
    let device_type = c.i32()?;
    let name = c.string()?;
    if proto_ver >= 1 {
        let _vendor = c.string()?;
    }
    let _desc = c.string()?;
    let _version = c.string()?;
    let _serial = c.string()?;
    let _location = c.string()?;

    let num_modes = c.u16()? as usize;
    let _active_mode = c.i32()?;
    let mut direct_mode_idx = None;
    let mut direct_mode_raw = None;
    for mi in 0..num_modes {
        let start = c.pos;
        let mode_name = c.string()?;
        let _mode_value = c.i32()?;
        let _mode_flags = c.u32()?;
        let _speed_min = c.u32()?;
        let _speed_max = c.u32()?;
        if proto_ver >= 3 {
            let _br_min = c.u32()?;
            let _br_max = c.u32()?;
        }
        let _colors_min = c.u32()?;
        let _colors_max = c.u32()?;
        let _speed = c.u32()?;
        if proto_ver >= 3 {
            let _brightness = c.u32()?;
        }
        let _direction = c.u32()?;
        let _color_mode = c.u32()?;
        let num_colors = c.u16()? as usize;
        c.skip(num_colors * 4)?;
        if direct_mode_idx.is_none() && mode_name.to_ascii_lowercase().contains("direct") {
            direct_mode_idx = Some(mi);
            direct_mode_raw = Some(data[start..c.pos].to_vec());
        }
    }

    let num_zones = c.u16()? as usize;
    let mut zone_matrices: Vec<(usize, u32, u32, Vec<u32>)> = Vec::new();
    let mut led_offset = 0usize;
    for _ in 0..num_zones {
        let _zname = c.string()?;
        let _ztype = c.i32()?;
        let _zmin = c.u32()?;
        let _zmax = c.u32()?;
        let zcount = c.u32()? as usize;
        let matrix_len = c.u16()? as usize;
        if matrix_len > 0 {
            let m_start = c.pos;
            let height = c.u32()?;
            let width = c.u32()?;
            let cells = (height as usize).saturating_mul(width as usize);
            let mut map = Vec::with_capacity(cells);
            for _ in 0..cells {
                map.push(c.u32()?);
            }
            c.pos = m_start + matrix_len;
            zone_matrices.push((led_offset, height, width, map));
        }
        led_offset += zcount;
    }

    let num_leds = c.u16()? as usize;
    let mut led_names = Vec::with_capacity(num_leds);
    for _ in 0..num_leds {
        let lname = c.string()?;
        let _lval = c.u32()?;
        led_names.push(lname);
    }

    let mut rows = Vec::new();
    for (start_idx, h, w, map) in zone_matrices {
        for r in 0..(h as usize) {
            let mut row = Vec::new();
            for col in 0..(w as usize) {
                let cell = map[r * (w as usize) + col];
                if cell == 0xFFFF_FFFF {
                    row.push(KeyCell {
                        label: None,
                        name: None,
                        width: 1.0,
                    });
                } else {
                    let gi = start_idx + cell as usize;
                    if let Some(lname) = led_names.get(gi) {
                        let short = lname.strip_prefix("Key: ").unwrap_or(lname).to_string();
                        row.push(KeyCell {
                            label: Some(short),
                            name: Some(lname.clone()),
                            width: 1.0,
                        });
                    }
                }
            }
            if !row.is_empty() {
                rows.push(row);
            }
        }
    }

    Ok(ParsedController {
        index,
        name,
        device_type,
        direct_mode_idx,
        direct_mode_raw,
        led_names,
        keymap: KeyMap {
            rows,
            extra_keys: Vec::new(),
        },
    })
}

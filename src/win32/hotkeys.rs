//! Layout-independent hotkey combo parser & normalizer for Win32 `RegisterHotKey`.

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

const MODIFIER_VKS: &[u32] = &[
    0x10, 0x11, 0x12, 0x5B, 0x5C, 0x5D, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5,
];

fn punct_to_vk(token: &str) -> Option<u32> {
    Some(match token {
        ";" => 0xBA,
        "=" => 0xBB,
        "," => 0xBC,
        "-" => 0xBD,
        "." => 0xBE,
        "/" => 0xBF,
        "`" => 0xC0,
        "[" => 0xDB,
        "\\" => 0xDC,
        "]" => 0xDD,
        "'" => 0xDE,
        _ => return None,
    })
}

#[allow(dead_code)]
fn vk_to_punct(vk: u32) -> Option<&'static str> {
    Some(match vk {
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        _ => return None,
    })
}

fn named_to_vk(lower: &str) -> Option<u32> {
    Some(match lower {
        "space" => 0x20,
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "esc" | "escape" => 0x1B,
        "backspace" | "bs" => 0x08,
        "delete" | "del" => 0x2E,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "up" => 0x26,
        "down" => 0x28,
        "left" => 0x25,
        "right" => 0x27,
        "printscreen" | "prtsc" => 0x2C,
        "pause" => 0x13,
        "capslock" => 0x14,
        "numlock" => 0x90,
        "scrolllock" => 0x91,
        "plus" => 0xBB,
        "minus" => 0xBD,
        _ => return None,
    })
}

pub fn main_key_vk(token: &str) -> Option<u32> {
    let t = token.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(vk) = punct_to_vk(t) {
        return Some(vk);
    }
    let low = t.to_ascii_lowercase();
    if low.len() == 1 {
        let ch = low.as_bytes()[0].to_ascii_uppercase();
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            return Some(ch as u32);
        }
    }
    if let Some(rest) = low.strip_prefix('f')
        && let Ok(n) = rest.parse::<u32>()
        && (1..=24).contains(&n)
    {
        return Some(0x70 + (n - 1));
    }
    named_to_vk(&low)
}

/// Parse `"Ctrl+Shift+M"` or `"Win+\`"` into `(modifiers_mask, vk)`.
pub fn parse_combo(combo: &str) -> Option<(u32, u32)> {
    let trimmed = combo.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut mods = 0u32;
    let mut main_vk: Option<u32> = None;

    for raw_part in trimmed.split('+') {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "ctl" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "super" | "meta" | "cmd" => mods |= MOD_WIN,
            _ => {
                let vk = main_key_vk(part)?;
                if main_vk.is_some() {
                    return None;
                }
                main_vk = Some(vk);
            }
        }
    }

    let vk = main_vk?;
    if MODIFIER_VKS.contains(&vk) {
        return None;
    }
    Some((mods, vk))
}

#[allow(dead_code)]
pub fn vk_to_display(vk: u32) -> Option<String> {
    if MODIFIER_VKS.contains(&vk) {
        return None;
    }
    if (0x30..=0x39).contains(&vk) || (0x41..=0x5A).contains(&vk) {
        return Some((vk as u8 as char).to_string());
    }
    if (0x60..=0x69).contains(&vk) {
        return Some(((0x30 + (vk - 0x60)) as u8 as char).to_string());
    }
    if (0x70..=0x87).contains(&vk) {
        return Some(format!("F{}", vk - 0x70 + 1));
    }
    if let Some(p) = vk_to_punct(vk) {
        return Some(p.to_string());
    }
    let name = match vk {
        0x20 => "Space",
        0x0D => "Enter",
        0x09 => "Tab",
        0x1B => "Esc",
        0x08 => "Backspace",
        0x2E => "Delete",
        0x2D => "Insert",
        0x24 => "Home",
        0x23 => "End",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x26 => "Up",
        0x28 => "Down",
        0x25 => "Left",
        0x27 => "Right",
        0x2C => "PrintScreen",
        0x13 => "Pause",
        _ => return None,
    };
    Some(name.to_string())
}

#[allow(dead_code)]
pub fn normalize_combo(combo: &str) -> Option<String> {
    let (mods, vk) = parse_combo(combo)?;
    let mut parts = Vec::new();
    if mods & MOD_CONTROL != 0 {
        parts.push("Ctrl".to_string());
    }
    if mods & MOD_ALT != 0 {
        parts.push("Alt".to_string());
    }
    if mods & MOD_SHIFT != 0 {
        parts.push("Shift".to_string());
    }
    if mods & MOD_WIN != 0 {
        parts.push("Win".to_string());
    }
    parts.push(vk_to_display(vk)?);
    Some(parts.join("+"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_user_hotkeys() {
        assert_eq!(parse_combo("Ctrl+Shift+M"), Some((MOD_CONTROL | MOD_SHIFT, b'M' as u32)));
        assert_eq!(parse_combo("Win+`"), Some((MOD_WIN, 0xC0)));
        assert_eq!(parse_combo("Shift+Win+`"), Some((MOD_SHIFT | MOD_WIN, 0xC0)));
        assert_eq!(normalize_combo("shift + win + `"), Some("Shift+Win+`".into()));
    }
}

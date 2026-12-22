//! Global hotkey action execution: `launch`, `send_keys`, `suspend`, `shell`.
//!
//! `send_keys` explicitly checks physical modifier keys via `GetAsyncKeyState` and
//! releases any still-held modifiers from `WM_HOTKEY` before synthesizing `SendInput`.

use crate::config::HotkeyActionKind;
use crate::win32::hotkeys::main_key_vk;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SUSPEND_RESUME};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput,
    VIRTUAL_KEY, VK_CONTROL, VK_DELETE, VK_DIVIDE, VK_DOWN, VK_END, VK_HOME, VK_INSERT,
    VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NEXT, VK_NUMLOCK, VK_PRIOR,
    VK_RCONTROL, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SNAPSHOT, VK_UP,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SW_SHOWNORMAL,
};
use windows::core::{PCSTR, PCWSTR};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static SUSPENDED_PIDS: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();

fn suspended_set() -> &'static Mutex<HashSet<u32>> {
    SUSPENDED_PIDS.get_or_init(|| Mutex::new(HashSet::new()))
}

pub fn spawn_action(action: HotkeyActionKind, arg: String) {
    let _ = thread::Builder::new()
        .name("hotkey-action".into())
        .spawn(move || {
            if let Err(e) = execute_action(action, &arg) {
                crate::log_warn!("actions", "Hotkey action {:?} failed: {e}", action);
            }
        });
}

fn execute_action(action: HotkeyActionKind, arg: &str) -> anyhow::Result<()> {
    let trimmed = arg.trim();
    match action {
        HotkeyActionKind::Launch => run_launch(trimmed),
        HotkeyActionKind::SendKeys => run_send_keys(trimmed),
        HotkeyActionKind::Suspend => run_suspend_toggle(trimmed),
        HotkeyActionKind::Shell => run_shell(trimmed),
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn parse_launch_line(line: &str) -> (String, Vec<String>) {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;

    for ch in line.trim().chars() {
        if in_quotes {
            if ch == '"' {
                in_quotes = false;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    if tokens.is_empty() {
        return (String::new(), Vec::new());
    }
    let path = tokens.remove(0);
    (path, tokens)
}

fn looks_like_url(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    low.starts_with("http://")
        || low.starts_with("https://")
        || low.starts_with("mailto:")
        || low.contains("://")
}

fn run_launch(arg: &str) -> anyhow::Result<()> {
    let com_ok = unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok()
    };
    for raw_line in arg.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let (path, args) = parse_launch_line(line);
        if path.is_empty() {
            continue;
        }
        if !args.is_empty() && !looks_like_url(&path) {
            if let Err(e) = Command::new(&path).args(&args).spawn() {
                crate::log_warn!("actions", "launch spawn '{path}' failed: {e}");
            }
        } else {
            let verb = to_wide("open");
            let file = to_wide(&path);
            let hinst = unsafe {
                ShellExecuteW(
                    None,
                    PCWSTR(verb.as_ptr()),
                    PCWSTR(file.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                )
            };
            if (hinst.0 as isize) <= 32 {
                crate::log_warn!(
                    "actions",
                    "ShellExecuteW failed for '{path}' (code={})",
                    hinst.0 as isize
                );
            }
        }
    }
    if com_ok {
        unsafe { CoUninitialize() };
    }
    Ok(())
}

fn run_shell(command: &str) -> anyhow::Result<()> {
    if command.is_empty() {
        return Ok(());
    }
    let _ = Command::new("cmd")
        .raw_arg("/C")
        .raw_arg(command)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    Ok(())
}

fn run_suspend_toggle(exe_name: &str) -> anyhow::Result<()> {
    let self_pid = std::process::id();
    let pids: Vec<u32> = if exe_name.is_empty() {
        foreground_pid()
            .into_iter()
            .filter(|&p| p != self_pid)
            .collect()
    } else {
        pids_by_name(exe_name)
            .into_iter()
            .filter(|&p| p != self_pid)
            .collect()
    };
    if pids.is_empty() {
        crate::log_info!("actions", "suspend: target process not found ({exe_name})");
        return Ok(());
    }

    let mut set = suspended_set().lock().unwrap();
    let resume = pids.iter().any(|p| set.contains(p));
    for pid in pids {
        if resume {
            if nt_process_call(pid, b"NtResumeProcess\0") {
                set.remove(&pid);
            }
        } else if nt_process_call(pid, b"NtSuspendProcess\0") {
            set.insert(pid);
        }
    }
    Ok(())
}

fn foreground_pid() -> Option<u32> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 { Some(pid) } else { None }
    }
}

fn pids_by_name(exe_name: &str) -> Vec<u32> {
    let mut target = exe_name.to_ascii_lowercase();
    if !target.ends_with(".exe") {
        target.push_str(".exe");
    }
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
                if name == target {
                    out.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    out
}

fn nt_process_call(pid: u32, proc_name: &[u8]) -> bool {
    type NtProcFn = unsafe extern "system" fn(windows::Win32::Foundation::HANDLE) -> i32;
    unsafe {
        let ntdll_name = to_wide("ntdll.dll");
        let Ok(ntdll) = GetModuleHandleW(PCWSTR(ntdll_name.as_ptr())) else {
            return false;
        };
        let Some(sym) = GetProcAddress(ntdll, PCSTR(proc_name.as_ptr())) else {
            return false;
        };
        let func: NtProcFn = std::mem::transmute(sym);
        let Ok(handle) = OpenProcess(PROCESS_SUSPEND_RESUME, false, pid) else {
            return false;
        };
        let status = func(handle);
        let _ = CloseHandle(handle);
        status == 0
    }
}

fn parse_plus_modifier(part: &str) -> Option<u16> {
    match part.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(VK_CONTROL.0),
        "alt" => Some(VK_MENU.0),
        "shift" => Some(VK_SHIFT.0),
        "win" | "super" | "cmd" => Some(VK_LWIN.0),
        _ => None,
    }
}

/// Tokenize both `"Ctrl+Shift+Esc"` and AHK-style `"^!{Esc}"` / `"+{Tab}"` / `"^c"` specs.
pub fn tokenize_send_keys(spec: &str) -> Vec<(Vec<u16>, u16)> {
    let s = spec.trim();
    if s.is_empty() {
        return Vec::new();
    }
    if s.contains('+') && !s.contains(['^', '!', '#', '{', '}']) {
        let parts: Vec<&str> = s.split('+').map(|p| p.trim()).collect();
        if parts.len() >= 2 && parts[..parts.len() - 1].iter().all(|p| parse_plus_modifier(p).is_some()) {
            let mods: Vec<u16> = parts[..parts.len() - 1]
                .iter()
                .filter_map(|p| parse_plus_modifier(p))
                .collect();
            if let Some(vk) = main_key_vk(parts[parts.len() - 1]) {
                return vec![(mods, vk as u16)];
            }
        }
    }

    let mut events = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut pending_mods = Vec::new();
    while i < chars.len() {
        match chars[i] {
            '^' => {
                pending_mods.push(VK_CONTROL.0);
                i += 1;
            }
            '!' => {
                pending_mods.push(VK_MENU.0);
                i += 1;
            }
            '+' => {
                pending_mods.push(VK_SHIFT.0);
                i += 1;
            }
            '#' => {
                pending_mods.push(VK_LWIN.0);
                i += 1;
            }
            '{' => {
                if let Some(end_rel) = chars[i + 1..].iter().position(|&c| c == '}') {
                    let name: String = chars[i + 1..i + 1 + end_rel].iter().collect();
                    if let Some(vk) = main_key_vk(&name) {
                        events.push((std::mem::take(&mut pending_mods), vk as u16));
                    } else {
                        pending_mods.clear();
                    }
                    i = i + 2 + end_rel;
                } else {
                    break;
                }
            }
            ch => {
                let mut buf = [0u8; 4];
                if let Some(vk) = main_key_vk(ch.encode_utf8(&mut buf)) {
                    events.push((std::mem::take(&mut pending_mods), vk as u16));
                } else {
                    pending_mods.clear();
                }
                i += 1;
            }
        }
    }
    events
}

fn is_extended_vk(vk: u16) -> bool {
    matches!(
        VIRTUAL_KEY(vk),
        VK_RCONTROL
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
            | VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_LEFT
            | VK_UP
            | VK_RIGHT
            | VK_DOWN
            | VK_DIVIDE
            | VK_NUMLOCK
            | VK_SNAPSHOT
    )
}

fn kb_input(vk: u16, key_up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    if is_extended_vk(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn run_send_keys(spec: &str) -> anyhow::Result<()> {
    let events = tokenize_send_keys(spec);
    if events.is_empty() {
        return Ok(());
    }

    // Release any physical modifiers still held from the triggering WM_HOTKEY!
    let physical_mods = [
        VK_LCONTROL.0,
        VK_RCONTROL.0,
        VK_LMENU.0,
        VK_RMENU.0,
        VK_LSHIFT.0,
        VK_RSHIFT.0,
        VK_LWIN.0,
        VK_RWIN.0,
    ];
    let mut release_inputs = Vec::new();
    let mut needs_menu_mask = false;
    unsafe {
        for vk in physical_mods {
            if (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 {
                if vk == VK_LWIN.0 || vk == VK_RWIN.0 || vk == VK_LMENU.0 || vk == VK_RMENU.0 {
                    needs_menu_mask = true;
                }
                release_inputs.push(kb_input(vk, true));
            }
        }
        if !release_inputs.is_empty() {
            // Unassigned mask key (0xE8) suppresses Start Menu / Alt menu bar activation on release
            if needs_menu_mask {
                let mut masked = Vec::with_capacity(release_inputs.len() + 2);
                masked.push(kb_input(0xE8, false));
                masked.push(kb_input(0xE8, true));
                masked.extend(release_inputs);
                release_inputs = masked;
            }
            SendInput(&release_inputs, std::mem::size_of::<INPUT>() as i32);
            thread::sleep(Duration::from_millis(15));
        }

        let mut seq = Vec::new();
        for (mods, vk) in events {
            for &m in &mods {
                seq.push(kb_input(m, false));
            }
            seq.push(kb_input(vk, false));
            seq.push(kb_input(vk, true));
            for &m in mods.iter().rev() {
                seq.push(kb_input(m, true));
            }
        }
        if !seq.is_empty() {
            SendInput(&seq, std::mem::size_of::<INPUT>() as i32);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_launch_line_with_quotes_and_args() {
        let (path, args) = parse_launch_line(r#""apps\browser\app.exe" -no-remote -P"#);
        assert_eq!(path, r"apps\browser\app.exe");
        assert_eq!(args, vec!["-no-remote", "-P"]);
    }

    #[test]
    fn tokenizes_plus_and_ahk_send_keys() {
        let plus = tokenize_send_keys("Ctrl+Shift+Esc");
        assert_eq!(plus, vec![(vec![VK_CONTROL.0, VK_SHIFT.0], 0x1B)]);

        let ahk = tokenize_send_keys("^!{Esc}^c");
        assert_eq!(
            ahk,
            vec![
                (vec![VK_CONTROL.0, VK_MENU.0], 0x1B),
                (vec![VK_CONTROL.0], b'C' as u16),
            ]
        );

        let ahk_shift = tokenize_send_keys("+{Tab}^+{Esc}");
        assert_eq!(
            ahk_shift,
            vec![
                (vec![VK_SHIFT.0], 0x09),
                (vec![VK_CONTROL.0, VK_SHIFT.0], 0x1B),
            ]
        );
    }
}

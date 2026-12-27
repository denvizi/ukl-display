//! Strictly event-driven Win32 input, focus/layout, hotplug, power, and file-dialog helpers.
//!
//! Incorporates all engineering guarantees:
//! 1. Raw Input registers ONLY keyboard (`UsagePage=0x01, Usage=0x06, RIDEV_INPUTSINK`) — NO mouse!
//! 2. Layout ID uses `GetGUIThreadInfo(0)` (`hwndFocus`/`hwndActive`) with fallback to `GetForegroundWindow()`.
//! 3. `EVENT_OBJECT_FOCUS` filters strictly `idObject == OBJID_CLIENT` and deduplicates consecutive HWNDs.
//! 4. OS power events (`PBT_APMSUSPEND` / `PBT_APMRESUMEAUTOMATIC`) are forwarded cleanly.

use crate::model::LockStates;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Devices::HumanInterfaceDevice::HidD_GetHidGuid;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Globalization::{
    GetLocaleInfoEx, LCIDToLocaleName, LOCALE_SENGLISHDISPLAYNAME, LOCALE_SLOCALIZEDDISPLAYNAME,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardLayout, GetKeyboardLayoutList, HKL,
};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RAWKEYBOARD, RID_INPUT,
    RIDEV_INPUTSINK, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DBT_DEVTYP_DEVICEINTERFACE, DEV_BROADCAST_DEVICEINTERFACE_W, DEVICE_NOTIFY_WINDOW_HANDLE,
    EVENT_OBJECT_FOCUS, EVENT_SYSTEM_FOREGROUND, EnumChildWindows, GUITHREADINFO, GetClassNameW,
    GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, HDEVNOTIFY, IsWindow,
    OBJID_CLIENT, PostMessageW, RI_KEY_BREAK, RegisterDeviceNotificationW,
    UnregisterDeviceNotification, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

pub const WM_APP_FOCUS_CHANGED: u32 = 0x8000 + 2;
pub const WM_APP_WORKER_EVENT: u32 = 0x8000 + 3;
pub const WM_APP_SHOW_SETTINGS: u32 = 0x8000 + 4;
pub const WM_APP_UI_IPC: u32 = 0x8000 + 5;

/// One-shot timer delays (ms):
/// - Lock key toggle: 1ms follow-up after immediate 0ms check.
/// - Keyboard layout switch (Alt+Shift / Ctrl+Shift / Win+Space): immediate 0ms + 1ms/30ms follow-ups.
/// - Window/focus switch: debounced 55ms + 130ms settle (NO 0ms read!) so ctfmon.exe / TSF
///   finishes syncing the new thread's HKL before we touch the keyboard LEDs (prevents color flicker).
pub const LOCK_CHECK_MS: u32 = 1;
pub const LAYOUT_FAST_MS: u32 = 1;
pub const LAYOUT_LATE_MS: u32 = 30;
pub const FOCUS_SETTLE_MS: u32 = 55;
pub const FOCUS_LATE_MS: u32 = 130;

pub const PBT_APMSUSPEND: usize = 0x0004;
pub const PBT_APMRESUMESUSPEND: usize = 0x0007;
pub const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;

static HOOK_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static LAST_HOOK_HWND: AtomicIsize = AtomicIsize::new(0);

#[derive(Debug, Clone, Copy)]
pub struct RawKeyboardEvent {
    pub vkey: u16,
    pub is_key_up: bool,
}

/// Register keyboard-only Raw Input (`UsagePage=0x01, Usage=0x06`, `RIDEV_INPUTSINK`).
/// Mouse (`Usage=0x02`) is intentionally NOT registered to avoid high-DPI polling floods.
pub fn register_keyboard_raw_input(hwnd: HWND) -> bool {
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x06,
        dwFlags: RIDEV_INPUTSINK,
        hwndTarget: hwnd,
    };
    unsafe {
        RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32).is_ok()
    }
}

pub fn parse_raw_keyboard(lparam: LPARAM) -> Option<RawKeyboardEvent> {
    unsafe {
        let hraw = HRAWINPUT(lparam.0 as *mut _);
        let mut size = 0u32;
        let hdr_sz = std::mem::size_of::<RAWINPUTHEADER>() as u32;
        if GetRawInputData(hraw, RID_INPUT, None, &mut size, hdr_sz) != 0 {
            return None;
        }
        let min_kb_sz = std::mem::size_of::<RAWINPUTHEADER>() + std::mem::size_of::<RAWKEYBOARD>();
        if (size as usize) < min_kb_sz || (size as usize) > std::mem::size_of::<RAWINPUT>() {
            return None;
        }
        let mut raw = std::mem::MaybeUninit::<RAWINPUT>::zeroed();
        let written = GetRawInputData(
            hraw,
            RID_INPUT,
            Some(raw.as_mut_ptr() as *mut _),
            &mut size,
            hdr_sz,
        );
        if written == u32::MAX || (written as usize) < min_kb_sz {
            return None;
        }
        let raw = raw.assume_init();
        if raw.header.dwType != 1 {
            // RIM_TYPEKEYBOARD == 1
            return None;
        }
        let kb = raw.data.keyboard;
        let is_key_up = (kb.Flags as u32 & RI_KEY_BREAK) != 0;
        Some(RawKeyboardEvent {
            vkey: kb.VKey,
            is_key_up,
        })
    }
}

pub fn is_lock_vk(vk: u16) -> bool {
    matches!(vk, 0x14 | 0x90 | 0x91)
}

fn is_vk_down(vk: i32) -> bool {
    unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
}

fn is_shift_down() -> bool {
    is_vk_down(0x10) || is_vk_down(0xA0) || is_vk_down(0xA1)
}

fn is_ctrl_down() -> bool {
    is_vk_down(0x11) || is_vk_down(0xA2) || is_vk_down(0xA3)
}

fn is_alt_down() -> bool {
    is_vk_down(0x12) || is_vk_down(0xA4) || is_vk_down(0xA5)
}

fn is_win_down() -> bool {
    is_vk_down(0x5B) || is_vk_down(0x5C)
}

/// Returns true when a raw keyboard event actually corresponds to a Windows layout switch combo.
/// - On key-down: triggers ONLY when a real layout-switch pair is held (Alt+Shift, Ctrl+Shift,
///   Win+Space, or Grave), avoiding false triggers on plain Alt (Alt+Tab) or Ctrl (Ctrl+C).
/// - On key-up: triggers on Shift/Alt/Ctrl/Win/Space (when Win held) to catch release-triggered
///   switches like Alt+Shift or Ctrl+Shift.
pub fn is_layout_switch_trigger(vk: u16, is_key_up: bool) -> bool {
    match vk {
        // Shift: on key-down only if Alt or Ctrl is also held; always on key-up
        0x10 | 0xA0 | 0xA1 => is_key_up || is_alt_down() || is_ctrl_down(),
        // Ctrl: on key-down only if Shift is also held; always on key-up
        0x11 | 0xA2 | 0xA3 => is_key_up || is_shift_down(),
        // Alt: on key-down only if Shift is also held (never on lone Alt for Alt+Tab!); always on key-up
        0x12 | 0xA4 | 0xA5 => is_key_up || is_shift_down(),
        // Win: on key-up (closes Win+Space switcher)
        0x5B | 0x5C => is_key_up,
        // Space: only when Win is held (Win+Space switches on key-down!)
        0x20 => is_win_down(),
        // Grave accent (`): some Windows configs bind layout switch to Grave / Alt+Grave
        0xC0 => !is_key_up || is_shift_down() || is_ctrl_down() || is_alt_down(),
        _ => false,
    }
}

/// Zero-allocation ASCII comparison against a UTF-16 window class name buffer.
fn utf16_eq_ascii(buf: &[u16], ascii: &str) -> bool {
    let bytes = ascii.as_bytes();
    buf.len() == bytes.len() && buf.iter().zip(bytes).all(|(&w, &b)| w == b as u16)
}

/// Transient/system shell windows whose thread HKL lags behind or has no user layout.
fn is_transient_shell_class_utf16(cls: &[u16]) -> bool {
    utf16_eq_ascii(cls, "ForegroundStaging")
        || utf16_eq_ascii(cls, "MultitaskingViewFrame")
        || utf16_eq_ascii(cls, "TaskSwitcherWnd")
        || utf16_eq_ascii(cls, "TaskListThumbnailWnd")
        || utf16_eq_ascii(cls, "Shell_TrayWnd")
        || utf16_eq_ascii(cls, "Shell_SecondaryTrayWnd")
        || utf16_eq_ascii(cls, "NotifyIconOverflowWindow")
        || utf16_eq_ascii(cls, "XamlExplorerHostIslandWindow")
}

struct UwpChildSearch {
    host_pid: u32,
    core_window_tid: u32,
    fallback_tid: u32,
}

unsafe extern "system" fn enum_uwp_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = unsafe { &mut *(lparam.0 as *mut UwpChildSearch) };
    let mut pid = 0u32;
    let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if tid == 0 || pid == 0 || pid == state.host_pid {
        return BOOL(1);
    }
    let mut buf = [0u16; 64];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len > 0 && utf16_eq_ascii(&buf[..len as usize], "Windows.UI.Core.CoreWindow") {
        state.core_window_tid = tid;
        return BOOL(0); // Found exact UWP CoreWindow, stop enumeration
    }
    if state.fallback_tid == 0 {
        state.fallback_tid = tid;
    }
    BOOL(1)
}

/// Resolve the real UWP CoreWindow thread HKL hosted inside `ApplicationFrameWindow`.
unsafe fn layout_id_for_uwp_frame(fg: HWND, host_pid: u32) -> Option<u16> {
    let mut search = UwpChildSearch {
        host_pid,
        core_window_tid: 0,
        fallback_tid: 0,
    };
    let _ = unsafe {
        EnumChildWindows(
            Some(fg),
            Some(enum_uwp_child_proc),
            LPARAM(&mut search as *mut UwpChildSearch as isize),
        )
    };
    let tid = if search.core_window_tid != 0 {
        search.core_window_tid
    } else {
        search.fallback_tid
    };
    if tid == 0 {
        return None;
    }
    unsafe { layout_id_for_tid(tid) }
}

/// Returns the current foreground top-level HWND as `isize`, or `None` if it is null,
/// invalid, or a transient shell overlay (like Task Switcher or Win+Space language popup).
pub fn current_non_transient_foreground() -> Option<isize> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || !IsWindow(Some(fg)).as_bool() {
            return None;
        }
        let mut cls_buf = [0u16; 64];
        let cls_len = GetClassNameW(fg, &mut cls_buf).max(0) as usize;
        if is_transient_shell_class_utf16(&cls_buf[..cls_len]) {
            return None;
        }
        Some(fg.0 as isize)
    }
}

/// Read current foreground keyboard layout ID with zero heap allocations on the hot path:
/// - Skips transient shell overlay windows to prevent color flicker.
/// - Handles UWP (`ApplicationFrameWindow` -> `Windows.UI.Core.CoreWindow`) by resolving the
///   hosted app thread's HKL instead of `ApplicationFrameHost.exe`.
/// - Handles classic consoles (`ConsoleWindowClass`) and Windows Terminal via foreground thread HKL.
/// - Uses `GetGUIThreadInfo(0)` (`hwndFocus`/`hwndActive`) with fallback to `GetForegroundWindow()`.
pub fn current_layout_id() -> Option<u16> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || !IsWindow(Some(fg)).as_bool() {
            return None;
        }

        let mut cls_buf = [0u16; 64];
        let cls_len = GetClassNameW(fg, &mut cls_buf).max(0) as usize;
        let cls = &cls_buf[..cls_len];
        if is_transient_shell_class_utf16(cls) {
            return None;
        }

        let mut fg_pid = 0u32;
        let fg_tid = GetWindowThreadProcessId(fg, Some(&mut fg_pid));

        // UWP apps live inside ApplicationFrameHost; query the hosted CoreWindow's thread directly.
        if utf16_eq_ascii(cls, "ApplicationFrameWindow")
            && fg_pid != 0
            && let Some(lid) = layout_id_for_uwp_frame(fg, fg_pid)
        {
            return Some(lid);
        }

        // Classic Windows Console & Windows Terminal own their input layout on the foreground thread.
        if (utf16_eq_ascii(cls, "ConsoleWindowClass")
            || utf16_eq_ascii(cls, "CASCADIA_HOSTING_WINDOW_CLASS"))
            && fg_tid != 0
            && let Some(lid) = layout_id_for_tid(fg_tid)
        {
            return Some(lid);
        }

        let mut gui = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let target_hwnd = if GetGUIThreadInfo(0, &mut gui).is_ok()
            || (fg_tid != 0 && GetGUIThreadInfo(fg_tid, &mut gui).is_ok())
        {
            if !gui.hwndFocus.0.is_null() && IsWindow(Some(gui.hwndFocus)).as_bool() {
                gui.hwndFocus
            } else if !gui.hwndActive.0.is_null() && IsWindow(Some(gui.hwndActive)).as_bool() {
                gui.hwndActive
            } else {
                fg
            }
        } else {
            fg
        };

        if let Some(lid) = layout_id_for_hwnd(target_hwnd) {
            return Some(lid);
        }
        if fg != target_hwnd
            && fg_tid != 0
            && let Some(lid) = layout_id_for_tid(fg_tid)
        {
            return Some(lid);
        }
        None
    }
}

unsafe fn layout_id_for_tid(tid: u32) -> Option<u16> {
    if tid == 0 {
        return None;
    }
    let hkl = unsafe { GetKeyboardLayout(tid) };
    if hkl.0.is_null() {
        return None;
    }
    let lid = (hkl.0 as usize & 0xFFFF) as u16;
    if lid != 0 { Some(lid) } else { None }
}

unsafe fn layout_id_for_hwnd(hwnd: HWND) -> Option<u16> {
    if hwnd.0.is_null() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return None;
    }
    let tid = unsafe { GetWindowThreadProcessId(hwnd, None) };
    unsafe { layout_id_for_tid(tid) }
}

/// Enumerate all keyboard layouts currently installed in Windows via `GetKeyboardLayoutList`.
/// Returns deduplicated non-zero LANGIDs in OS order.
pub fn installed_system_layouts() -> Vec<u16> {
    unsafe {
        let count = GetKeyboardLayoutList(None);
        if count <= 0 {
            return Vec::new();
        }
        let mut hkls = vec![HKL::default(); count as usize];
        let written = GetKeyboardLayoutList(Some(&mut hkls));
        if written <= 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(written as usize);
        for hkl in &hkls[..written as usize] {
            let lid = (hkl.0 as usize & 0xFFFF) as u16;
            if lid != 0 && !out.contains(&lid) {
                out.push(lid);
            }
        }
        out
    }
}

/// Resolve a human-readable display name for a Windows LANGID/LCID using
/// `LCIDToLocaleName` + `GetLocaleInfoEx` (zero hardcoded language tables).
pub fn resolve_layout_display_name(lid: u16) -> Option<String> {
    if lid == 0 {
        return None;
    }
    unsafe {
        let mut locale_buf = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
        let len = LCIDToLocaleName(lid as u32, Some(&mut locale_buf), 0);
        if len <= 1 {
            return None;
        }
        let locale_ptr = PCWSTR(locale_buf.as_ptr());

        let mut name_buf = [0u16; 128];
        for lctype in [LOCALE_SLOCALIZEDDISPLAYNAME, LOCALE_SENGLISHDISPLAYNAME] {
            let n = GetLocaleInfoEx(locale_ptr, lctype, Some(&mut name_buf));
            if n > 1 {
                let s = String::from_utf16_lossy(&name_buf[..(n as usize - 1)]);
                if !s.trim().is_empty() {
                    return Some(s);
                }
            }
        }
        let fallback_tag = String::from_utf16_lossy(&locale_buf[..(len as usize - 1)]);
        if !fallback_tag.trim().is_empty() {
            Some(fallback_tag)
        } else {
            None
        }
    }
}

pub fn current_lock_states() -> LockStates {
    unsafe {
        LockStates {
            caps: (GetKeyState(0x14) & 1) != 0,
            num: (GetKeyState(0x90) & 1) != 0,
            scroll: (GetKeyState(0x91) & 1) != 0,
        }
    }
}

pub fn local_hms() -> (u8, u8, u8) {
    let st = unsafe { GetLocalTime() };
    (st.wHour as u8, st.wMinute as u8, st.wSecond as u8)
}

pub struct WinEventHooks {
    fg_hook: HWINEVENTHOOK,
    focus_hook: HWINEVENTHOOK,
}

impl WinEventHooks {
    pub fn install(target_hwnd: HWND) -> Self {
        HOOK_TARGET_HWND.store(target_hwnd.0 as isize, Ordering::SeqCst);
        LAST_HOOK_HWND.store(0, Ordering::SeqCst);
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        unsafe {
            let fg_hook = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(win_event_proc),
                0,
                0,
                flags,
            );
            let focus_hook = SetWinEventHook(
                EVENT_OBJECT_FOCUS,
                EVENT_OBJECT_FOCUS,
                None,
                Some(win_event_proc),
                0,
                0,
                flags,
            );
            Self {
                fg_hook,
                focus_hook,
            }
        }
    }
}

impl Drop for WinEventHooks {
    fn drop(&mut self) {
        unsafe {
            if !self.fg_hook.is_invalid() {
                let _ = UnhookWinEvent(self.fg_hook);
            }
            if !self.focus_hook.is_invalid() {
                let _ = UnhookWinEvent(self.focus_hook);
            }
        }
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    // Filter EVENT_OBJECT_FOCUS strictly to OBJID_CLIENT to avoid noisy child-control spam
    if event == EVENT_OBJECT_FOCUS && id_object != OBJID_CLIENT.0 {
        return;
    }
    let cur = hwnd.0 as isize;
    if cur == 0 {
        return;
    }
    let prev = LAST_HOOK_HWND.swap(cur, Ordering::Relaxed);
    if prev == cur && event == EVENT_OBJECT_FOCUS {
        return;
    }
    let target = HOOK_TARGET_HWND.load(Ordering::Relaxed);
    if target != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(target as *mut _)),
                WM_APP_FOCUS_CHANGED,
                WPARAM(event as usize),
                LPARAM(cur),
            );
        }
    }
}

pub struct HidDeviceNotification {
    handle: HDEVNOTIFY,
}

impl HidDeviceNotification {
    pub fn register(hwnd: HWND) -> Option<Self> {
        unsafe {
            let filter = DEV_BROADCAST_DEVICEINTERFACE_W {
                dbcc_size: std::mem::size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
                dbcc_devicetype: DBT_DEVTYP_DEVICEINTERFACE.0,
                dbcc_reserved: 0,
                dbcc_classguid: HidD_GetHidGuid(),
                dbcc_name: [0],
            };
            RegisterDeviceNotificationW(
                windows::Win32::Foundation::HANDLE(hwnd.0),
                &filter as *const _ as *const _,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            )
            .ok()
            .map(|handle| Self { handle })
        }
    }
}

impl Drop for HidDeviceNotification {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = UnregisterDeviceNotification(self.handle);
            }
        }
    }
}

/// Native Win32 file picker dialog (`GetOpenFileNameW`) for legacy import & hotkey program browse.
pub fn pick_open_file(owner: HWND, title: &str, filter_pairs: &[(&str, &str)]) -> Option<PathBuf> {
    let mut filter_w: Vec<u16> = Vec::new();
    for (desc, pat) in filter_pairs {
        filter_w.extend(OsStr::new(desc).encode_wide());
        filter_w.push(0);
        filter_w.extend(OsStr::new(pat).encode_wide());
        filter_w.push(0);
    }
    filter_w.push(0);

    let title_w: Vec<u16> = OsStr::new(title)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut file_buf = vec![0u16; 1024];

    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter_w.as_ptr()),
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title_w.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };

    if unsafe { GetOpenFileNameW(&mut ofn).as_bool() } {
        let len = file_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(file_buf.len());
        Some(PathBuf::from(String::from_utf16_lossy(&file_buf[..len])))
    } else {
        None
    }
}

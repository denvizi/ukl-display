//! Native Windows system tray icon (`Shell_NotifyIconW`) with dynamic status/battery tooltip.

use crate::i18n;
use crate::model::{ConnectionState, DeviceStatus, TransportKind};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos, HICON, IDI_APPLICATION,
    IMAGE_ICON, LR_DEFAULTSIZE, LR_SHARED, LoadIconW, LoadImageW, MF_SEPARATOR, MF_STRING,
    PostMessageW, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu, WM_NULL,
};
use windows::core::PCWSTR;

pub const WM_TRAYICON: u32 = 0x8000 + 1; // WM_APP + 1
pub const ID_TRAY_OPEN: usize = 1001;
pub const ID_TRAY_RECONNECT: usize = 1002;
pub const ID_TRAY_EXIT: usize = 1003;

const TRAY_UID: u32 = 1;

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn load_app_icon() -> HICON {
    unsafe {
        if let Ok(hmod) = GetModuleHandleW(PCWSTR::null()) {
            // winresource embeds the main icon at ordinal ID 1
            if let Ok(h) = LoadImageW(
                Some(hmod.into()),
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                0,
                0,
                LR_DEFAULTSIZE | LR_SHARED,
            ) && !h.0.is_null()
            {
                return HICON(h.0);
            }
        }
        LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
    }
}

pub struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
    owned_icon: bool,
    added: bool,
}

impl TrayIcon {
    pub fn create(hwnd: HWND) -> Self {
        let icon = load_app_icon();
        let mut tray = Self {
            hwnd,
            icon,
            owned_icon: false,
            added: false,
        };
        let mut nid = tray.base_nid();
        set_tip(&mut nid.szTip, "UKL Display");
        unsafe {
            tray.added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
        }
        tray
    }

    fn base_nid(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAYICON,
            hIcon: self.icon,
            ..Default::default()
        }
    }

    pub fn update_status(&self, lang: &str, status: &DeviceStatus) {
        if !self.added {
            return;
        }
        let state_label = match status.state {
            ConnectionState::Connected => i18n::tr(lang, "status_connected"),
            ConnectionState::Waiting => i18n::tr(lang, "status_waiting"),
            ConnectionState::Offline => i18n::tr(lang, "status_offline"),
            ConnectionState::Sleeping => i18n::tr(lang, "status_sleeping"),
            ConnectionState::Error => i18n::tr(lang, "status_error"),
        };
        let tip = if status.driver_name.is_empty() {
            format!("UKL Display — {state_label}")
        } else {
            let tr_label = match status.transport_kind {
                TransportKind::Wired => "USB-C",
                TransportKind::Wireless => "2.4 GHz",
                TransportKind::Tcp => "OpenRGB",
                TransportKind::None => "",
            };
            let bat = match (status.battery_pct, status.charging) {
                (Some(pct), Some(true)) => format!(" · {pct}% ⚡"),
                (Some(pct), _) => format!(" · {pct}%"),
                _ => String::new(),
            };
            if tr_label.is_empty() {
                format!("UKL Display — {} ({state_label}{bat})", status.driver_name)
            } else {
                format!("UKL Display — {} ({tr_label} · {state_label}{bat})", status.driver_name)
            }
        };
        let mut nid = self.base_nid();
        set_tip(&mut nid.szTip, &tip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn show_context_menu_for(hwnd: HWND, lang: &str) {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let open_lbl = to_wide(&i18n::tr(lang, "tray_open"));
            let recon_lbl = to_wide(&i18n::tr(lang, "tray_reconnect"));
            let exit_lbl = to_wide(&i18n::tr(lang, "tray_exit"));

            let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN, PCWSTR(open_lbl.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_RECONNECT, PCWSTR(recon_lbl.as_ptr()));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_EXIT, PCWSTR(exit_lbl.as_ptr()));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                Some(0),
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
        }
    }

    pub fn re_add(&mut self, lang: &str, status: &DeviceStatus) {
        let mut nid = self.base_nid();
        set_tip(&mut nid.szTip, "UKL Display");
        unsafe {
            self.added = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
        }
        self.update_status(lang, status);
    }

    pub fn remove(&mut self) {
        if self.added {
            let nid = self.base_nid();
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.remove();
        if self.owned_icon && !self.icon.is_invalid() {
            unsafe {
                let _ = DestroyIcon(self.icon);
            }
        }
    }
}

fn set_tip(dst: &mut [u16; 128], text: &str) {
    dst.fill(0);
    for (i, ch) in text.encode_utf16().take(127).enumerate() {
        dst[i] = ch;
    }
}

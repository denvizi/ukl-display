//! Windows 11 DWM backdrop (Acrylic / Mica / Normal) & immersive dark mode helpers.

use crate::config::{UiTheme, WindowBackdrop};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmExtendFrameIntoClientArea,
    DwmSetWindowAttribute,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::core::PCWSTR;

pub fn is_system_dark_theme() -> bool {
    let sub: Vec<u16> = OsStr::new(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let val: Vec<u16> = OsStr::new("AppsUseLightTheme")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(sub.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return true;
        }
        let mut data = 1u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let mut rtype = REG_VALUE_TYPE::default();
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val.as_ptr()),
            None,
            Some(&mut rtype),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if ok { data == 0 } else { true }
    }
}

pub fn resolve_dark(theme: UiTheme) -> bool {
    match theme {
        UiTheme::Dark => true,
        UiTheme::Light => false,
        UiTheme::System => is_system_dark_theme(),
    }
}

pub fn apply_window_backdrop(hwnd: HWND, backdrop: WindowBackdrop, dark: bool) {
    unsafe {
        let dark_val: i32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_val as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );

        // Extend glass frame into entire client area so transparent WebView2 reveals DWM material
        let margins = match backdrop {
            WindowBackdrop::Normal => MARGINS {
                cxLeftWidth: 0,
                cxRightWidth: 0,
                cyTopHeight: 0,
                cyBottomHeight: 0,
            },
            WindowBackdrop::Mica | WindowBackdrop::Acrylic => MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            },
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        // DWMSBT_NONE = 1, DWMSBT_MAINWINDOW (Mica) = 2, DWMSBT_TRANSIENTWINDOW (Acrylic) = 3
        let sbt: u32 = match backdrop {
            WindowBackdrop::Normal => 1,
            WindowBackdrop::Mica => 2,
            WindowBackdrop::Acrylic => 3,
        };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &sbt as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

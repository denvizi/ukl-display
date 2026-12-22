//! Lazy Win32 Settings window hosting `wry` WebView2 directly via `raw-window-handle` (no tao/winit).
//!
//! Lifecycle:
//! - Created ONLY when user opens Settings from tray (or launches without `--minimized`).
//! - Uses `%LOCALAPPDATA%\ukl-display\WebView2` as WebView2 `user_data_folder`.
//! - On close (`WM_CLOSE`), drops BOTH `WebView` AND `WebContext` and destroys the Win32 HWND,
//!   completely terminating all `msedgewebview2.exe` child processes while in tray!

use crate::config::{UiTheme, WindowBackdrop, webview_user_data_dir};
use crate::ui::ipc::{UiCommand, UiSnapshot};
use crate::win32::backdrop::{apply_window_backdrop, resolve_dark};
use crate::win32::events::WM_APP_UI_IPC;
use crate::win32::tray::load_app_icon;
use anyhow::{Context, Result, anyhow};
use raw_window_handle::{HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::num::NonZeroIsize;
use std::os::windows::ffi::OsStrExt;
use std::sync::{Arc, Mutex, Once};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect,
    GetSystemMetrics, IDC_ARROW, IsIconic, LoadCursorW, PostMessageW, RegisterClassW, SM_CXSCREEN,
    SM_CYSCREEN, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow, WM_CLOSE, WM_DESTROY,
    WM_GETMINMAXINFO, WM_SIZE, WNDCLASSW, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
};
use windows::core::PCWSTR;
use wry::dpi::{LogicalPosition, PhysicalSize};
use wry::{Rect, WebContext, WebView, WebViewBuilder};

const INDEX_HTML: &str = include_str!("../../assets/ui/index.html");
const STYLES_CSS: &str = include_str!("../../assets/ui/styles.css");
const APP_JS: &str = include_str!("../../assets/ui/app.js");

const SETTINGS_CLASS: &str = "UKLDisplayV2_SettingsWindow";
const DEFAULT_W: i32 = 1080;
const DEFAULT_H: i32 = 760;
const MIN_W: i32 = 860;
const MIN_H: i32 = 600;

static REGISTER_CLASS_ONCE: Once = Once::new();
pub const WM_APP_SETTINGS_CLOSED: u32 = 0x8000 + 6;
pub const WM_APP_SETTINGS_RESIZED: u32 = 0x8000 + 7;

struct Win32ParentHandle {
    hwnd: HWND,
}

impl HasWindowHandle for Win32ParentHandle {
    fn window_handle(&self) -> std::result::Result<WindowHandle<'_>, raw_window_handle::HandleError> {
        let nz = NonZeroIsize::new(self.hwnd.0 as isize)
            .ok_or(raw_window_handle::HandleError::Unavailable)?;
        let handle = Win32WindowHandle::new(nz);
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }
}

pub struct LazySettingsWindow {
    hwnd: HWND,
    webview: Option<WebView>,
    web_context: Option<WebContext>,
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn build_inlined_html() -> String {
    INDEX_HTML
        .replace("/*__STYLES_CSS__*/", STYLES_CSS)
        .replace("/*__APP_JS__*/", APP_JS)
}

impl LazySettingsWindow {
    pub fn open(
        host_hwnd: HWND,
        theme: UiTheme,
        backdrop: WindowBackdrop,
        ipc_queue: Arc<Mutex<VecDeque<UiCommand>>>,
    ) -> Result<Self> {
        let hmod = unsafe { GetModuleHandleW(PCWSTR::null()) }?;
        let class_w = to_wide(SETTINGS_CLASS);

        REGISTER_CLASS_ONCE.call_once(|| unsafe {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(settings_wnd_proc),
                hInstance: hmod.into(),
                hIcon: load_app_icon(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                lpszClassName: PCWSTR(class_w.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        });

        let (sx, sy) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let w = DEFAULT_W.min((sx - 80).max(MIN_W));
        let h = DEFAULT_H.min((sy - 80).max(MIN_H));
        let x = ((sx - w) / 2).max(20);
        let y = ((sy - h) / 2).max(20);

        let title_w = to_wide("UKL Display");
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_APPWINDOW,
                PCWSTR(class_w.as_ptr()),
                PCWSTR(title_w.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                x,
                y,
                w,
                h,
                None,
                None,
                Some(hmod.into()),
                Some(host_hwnd.0 as *const _),
            )
            .context("CreateWindowExW failed for settings window")?
        };

        let dark = resolve_dark(theme);
        apply_window_backdrop(hwnd, backdrop, dark);

        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        let cw = (rc.right - rc.left).max(1) as u32;
        let ch = (rc.bottom - rc.top).max(1) as u32;

        let user_data = webview_user_data_dir();
        let _ = std::fs::create_dir_all(&user_data);
        let mut web_context = WebContext::new(Some(user_data));

        let host_raw = host_hwnd.0 as isize;
        let html = build_inlined_html();
        let parent = Win32ParentHandle { hwnd };

        let webview = match WebViewBuilder::with_web_context(&mut web_context)
            .with_transparent(true)
            .with_background_color((0, 0, 0, 0))
            .with_bounds(Rect {
                position: LogicalPosition::new(0, 0).into(),
                size: PhysicalSize::new(cw, ch).into(),
            })
            .with_html(html)
            .with_ipc_handler(move |req| {
                let body = req.body();
                match serde_json::from_str::<UiCommand>(body) {
                    Ok(cmd) => {
                        if let Ok(mut q) = ipc_queue.lock() {
                            q.push_back(cmd);
                        }
                        unsafe {
                            let _ = PostMessageW(
                                Some(HWND(host_raw as *mut _)),
                                WM_APP_UI_IPC,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    Err(e) => {
                        crate::log_warn!("ui", "Invalid IPC command: {e} | body={body}");
                    }
                }
            })
            .build_as_child(&parent)
        {
            Ok(wv) => wv,
            Err(e) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return Err(anyhow!("WebView2 build_as_child failed: {e}"));
            }
        };

        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }

        Ok(Self {
            hwnd,
            webview: Some(webview),
            web_context: Some(web_context),
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn focus(&self) {
        unsafe {
            if IsIconic(self.hwnd).as_bool() {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
            } else {
                let _ = ShowWindow(self.hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
    }

    pub fn apply_appearance(&self, theme: UiTheme, backdrop: WindowBackdrop) {
        apply_window_backdrop(self.hwnd, backdrop, resolve_dark(theme));
    }

    pub fn resize_webview(&self) {
        if let Some(ref wv) = self.webview {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(self.hwnd, &mut rc);
            }
            let cw = (rc.right - rc.left).max(1) as u32;
            let ch = (rc.bottom - rc.top).max(1) as u32;
            let _ = wv.set_bounds(Rect {
                position: LogicalPosition::new(0, 0).into(),
                size: PhysicalSize::new(cw, ch).into(),
            });
        }
    }

    pub fn push_snapshot(&self, snapshot: &UiSnapshot) {
        if let Some(ref wv) = self.webview
            && let Ok(json) = serde_json::to_string(snapshot)
        {
            let script = format!("window.__ukldState && window.__ukldState({json});");
            let _ = wv.evaluate_script(&script);
        }
    }

    pub fn push_browse_result(&self, index: usize, path: &str) {
        if let Some(ref wv) = self.webview
            && let Ok(path_json) = serde_json::to_string(path)
        {
            let script = format!("window.__ukldBrowseResult && window.__ukldBrowseResult({index}, {path_json});");
            let _ = wv.evaluate_script(&script);
        }
    }

    /// Completely destroy WebView, WebContext, and Win32 HWND (terminates msedgewebview2.exe!).
    pub fn destroy(mut self) {
        self.destroy_inner();
    }

    fn destroy_inner(&mut self) {
        // Drop WebView FIRST, then WebContext, THEN DestroyWindow!
        let _ = self.webview.take();
        let _ = self.web_context.take();
        if !self.hwnd.0.is_null() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

impl Drop for LazySettingsWindow {
    fn drop(&mut self) {
        self.destroy_inner();
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::{
        CREATESTRUCTW, GWLP_USERDATA, GetWindowLongPtrW, MINMAXINFO, SetWindowLongPtrW,
        WM_NCCREATE,
    };

    unsafe {
        if msg == WM_NCCREATE {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }

        let host_raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA);

        match msg {
            WM_GETMINMAXINFO => {
                let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize.x = MIN_W;
                mmi.ptMinTrackSize.y = MIN_H;
                LRESULT(0)
            }
            WM_SIZE => {
                if host_raw != 0 {
                    let _ = PostMessageW(
                        Some(HWND(host_raw as *mut _)),
                        WM_APP_SETTINGS_RESIZED,
                        wparam,
                        lparam,
                    );
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                // Delegate full WebView + WebContext + HWND destruction to host window
                if host_raw != 0 {
                    let _ = PostMessageW(
                        Some(HWND(host_raw as *mut _)),
                        WM_APP_SETTINGS_CLOSED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                LRESULT(0)
            }
            WM_DESTROY => LRESULT(0),
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

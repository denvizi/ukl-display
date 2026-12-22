//! Native Win32 HID enumeration, overlapped R/W, feature reports, and safe async reader.
//!
//! Strict lifecycle guarantee (zero race with synchronous `read`):
//! `AsyncHidReader` must only be started AFTER `probe()`/`init()` finish, and must be
//! stopped + joined BEFORE any `on_reconnect()`, re-`probe()`, suspend, or handle close.

use anyhow::{Context, Result, anyhow, bail};
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData, HidD_GetAttributes,
    HidD_GetFeature, HidD_GetHidGuid, HidD_GetPreparsedData, HidD_SetFeature, HidP_GetCaps,
    PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadFile,
    WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::PCWSTR;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HidDeviceInfo {
    pub path: String,
    pub vid: u16,
    pub pid: u16,
    pub version: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub input_len: u16,
    pub output_len: u16,
    pub feature_len: u16,
}

/// Read-only enumeration of all present HID top-level collections (`dwDesiredAccess = 0`).
pub fn enumerate_hid() -> Vec<HidDeviceInfo> {
    let mut out = Vec::new();
    unsafe {
        let hid_guid = HidD_GetHidGuid();
        let Ok(dev_info) = SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        ) else {
            return out;
        };
        if dev_info.is_invalid() {
            return out;
        }

        let mut idx = 0u32;
        loop {
            let mut if_data = SP_DEVICE_INTERFACE_DATA {
                cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            if SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, idx, &mut if_data).is_err() {
                break;
            }
            idx += 1;

            let mut req_size = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &if_data,
                None,
                0,
                Some(&mut req_size),
                None,
            );
            if (req_size as usize) < std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() {
                continue;
            }

            let words = (req_size as usize).div_ceil(std::mem::size_of::<u32>());
            let mut buf = vec![0u32; words];
            let detail_ptr = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail_ptr).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &if_data,
                Some(detail_ptr),
                req_size,
                None,
                None,
            )
            .is_err()
            {
                continue;
            }

            let path_ptr = &(*detail_ptr).DevicePath as *const u16;
            let mut len = 0usize;
            while *path_ptr.add(len) != 0 {
                len += 1;
            }
            let path = OsString::from_wide(std::slice::from_raw_parts(path_ptr, len))
                .to_string_lossy()
                .into_owned();

            // Query-only open (desired_access = 0): never sends I/O and never fails on OS kbd/mouse
            let wide: Vec<u16> = OsString::from(&path)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let Ok(h) = CreateFileW(
                PCWSTR(wide.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                Default::default(),
                None,
            ) else {
                continue;
            };
            if h == INVALID_HANDLE_VALUE {
                continue;
            }

            let mut attr = HIDD_ATTRIBUTES {
                Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
                ..Default::default()
            };
            if HidD_GetAttributes(h, &mut attr) {
                let mut ppd = PHIDP_PREPARSED_DATA::default();
                if HidD_GetPreparsedData(h, &mut ppd) {
                    let mut caps = HIDP_CAPS::default();
                    if HidP_GetCaps(ppd, &mut caps) == HIDP_STATUS_SUCCESS {
                        out.push(HidDeviceInfo {
                            path,
                            vid: attr.VendorID,
                            pid: attr.ProductID,
                            version: attr.VersionNumber,
                            usage_page: caps.UsagePage,
                            usage: caps.Usage,
                            input_len: caps.InputReportByteLength,
                            output_len: caps.OutputReportByteLength,
                            feature_len: caps.FeatureReportByteLength,
                        });
                    }
                    let _ = HidD_FreePreparsedData(ppd);
                }
            }
            let _ = CloseHandle(h);
        }

        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }
    out
}

/// Abstract HID I/O trait so Lua driver unit tests can inject a deterministic mock!
pub trait HidIo: Send {
    fn write(&self, data: &[u8], timeout_ms: u32) -> Result<usize>;
    fn read(&self, len: usize, timeout_ms: u32) -> Result<Option<Vec<u8>>>;
    fn send_feature(&self, data: &[u8]) -> Result<()>;
    fn get_feature(&self, report_id: u8, len: usize) -> Result<Vec<u8>>;
    /// Raw Win32 handle (usize) for optional `AsyncHidReader`; `None` for mocks.
    fn raw_handle_for_async(&self) -> Option<usize> {
        None
    }
}

pub struct WinHidDevice {
    handle: HANDLE,
    write_event: HANDLE,
    read_event: HANDLE,
    async_reader_active: Arc<AtomicBool>,
}

// Win32 file handles are safe to move across threads when ownership/synchronization is enforced.
unsafe impl Send for WinHidDevice {}

impl WinHidDevice {
    pub fn open(path: &str) -> Result<Self> {
        let wide: Vec<u16> = OsString::from(path)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                None,
            )
            .with_context(|| format!("CreateFileW failed for {path}"))?
        };
        if handle == INVALID_HANDLE_VALUE {
            bail!("CreateFileW returned INVALID_HANDLE_VALUE for {path}");
        }
        let write_event = unsafe {
            CreateEventW(None, true, false, PCWSTR::null())
                .context("CreateEventW failed for HID write event")
        };
        let write_event = match write_event {
            Ok(ev) => ev,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(e);
            }
        };
        let read_event = unsafe {
            CreateEventW(None, true, false, PCWSTR::null())
                .context("CreateEventW failed for HID read event")
        };
        let read_event = match read_event {
            Ok(ev) => ev,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(write_event);
                    let _ = CloseHandle(handle);
                }
                return Err(e);
            }
        };
        Ok(Self {
            handle,
            write_event,
            read_event,
            async_reader_active: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn set_async_reader_active(&self, active: bool) {
        self.async_reader_active.store(active, Ordering::SeqCst);
    }
}

impl Drop for WinHidDevice {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            unsafe {
                let _ = CancelIoEx(self.handle, None);
                let _ = CloseHandle(self.handle);
            }
        }
        if !self.write_event.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.write_event);
            }
        }
        if !self.read_event.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.read_event);
            }
        }
    }
}

impl HidIo for WinHidDevice {
    fn write(&self, data: &[u8], timeout_ms: u32) -> Result<usize> {
        unsafe {
            let _ = ResetEvent(self.write_event);
            let mut ov = OVERLAPPED {
                hEvent: self.write_event,
                ..Default::default()
            };
            let mut written = 0u32;
            let res = WriteFile(self.handle, Some(data), Some(&mut written), Some(&mut ov));
            match res {
                Ok(()) => Ok(written as usize),
                Err(e) => {
                    if GetLastError() == ERROR_IO_PENDING {
                        let wait = WaitForSingleObject(self.write_event, timeout_ms);
                        if wait == WAIT_OBJECT_0 {
                            let mut n = 0u32;
                            GetOverlappedResult(self.handle, &ov, &mut n, false)
                                .map(|_| n as usize)
                                .map_err(|err| anyhow!("GetOverlappedResult write failed: {err}"))
                        } else {
                            let _ = CancelIoEx(self.handle, Some(&ov));
                            let mut n = 0u32;
                            // MUST wait until kernel finishes unwinding OVERLAPPED before dropping stack `ov`
                            let _ = GetOverlappedResult(self.handle, &ov, &mut n, true);
                            Err(anyhow!("HID WriteFile timed out after {timeout_ms} ms"))
                        }
                    } else {
                        Err(anyhow!("HID WriteFile failed: {e}"))
                    }
                }
            }
        }
    }

    fn read(&self, len: usize, timeout_ms: u32) -> Result<Option<Vec<u8>>> {
        if self.async_reader_active.load(Ordering::SeqCst) {
            bail!("Synchronous hid.read() is forbidden while AsyncHidReader is active");
        }
        if len == 0 || len > 65_536 {
            bail!("hid.read len must be in 1..=65536");
        }
        unsafe {
            let _ = ResetEvent(self.read_event);
            let mut ov = OVERLAPPED {
                hEvent: self.read_event,
                ..Default::default()
            };
            let mut buf = vec![0u8; len];
            let mut nread = 0u32;
            let res = ReadFile(self.handle, Some(&mut buf), Some(&mut nread), Some(&mut ov));
            match res {
                Ok(()) => {
                    buf.truncate(nread as usize);
                    Ok(Some(buf))
                }
                Err(e) => {
                    if GetLastError() == ERROR_IO_PENDING {
                        let wait = WaitForSingleObject(self.read_event, timeout_ms);
                        if wait == WAIT_OBJECT_0 {
                            let mut n = 0u32;
                            match GetOverlappedResult(self.handle, &ov, &mut n, false) {
                                Ok(()) => {
                                    buf.truncate(n as usize);
                                    Ok(Some(buf))
                                }
                                Err(err) => Err(anyhow!("GetOverlappedResult read failed: {err}")),
                            }
                        } else {
                            let _ = CancelIoEx(self.handle, Some(&ov));
                            let mut n = 0u32;
                            // MUST wait until kernel finishes unwinding OVERLAPPED before dropping `buf` & `ov`
                            let _ = GetOverlappedResult(self.handle, &ov, &mut n, true);
                            Ok(None)
                        }
                    } else {
                        Err(anyhow!("HID ReadFile failed: {e}"))
                    }
                }
            }
        }
    }

    fn send_feature(&self, data: &[u8]) -> Result<()> {
        let ok = unsafe {
            HidD_SetFeature(self.handle, data.as_ptr() as *const _, data.len() as u32)
        };
        if !ok {
            let err = unsafe { GetLastError() };
            bail!("HidD_SetFeature failed (err={})", err.0);
        }
        Ok(())
    }

    fn get_feature(&self, report_id: u8, len: usize) -> Result<Vec<u8>> {
        if len == 0 || len > 65_536 {
            bail!("get_feature len must be in 1..=65536");
        }
        let mut buf = vec![0u8; len];
        buf[0] = report_id;
        let ok = unsafe {
            HidD_GetFeature(self.handle, buf.as_mut_ptr() as *mut _, buf.len() as u32)
        };
        if !ok {
            let err = unsafe { GetLastError() };
            bail!("HidD_GetFeature failed (err={})", err.0);
        }
        Ok(buf)
    }

    fn raw_handle_for_async(&self) -> Option<usize> {
        Some(self.handle.0 as usize)
    }
}

/// Dedicated kernel-blocking overlapped `ReadFile` thread for unsolicited HID push reports.
/// Sleeps at 0% CPU in `WaitForMultipleObjects` until either a packet arrives or `stop()` is called.
pub struct AsyncHidReader {
    cancel_event: usize,
    stop_flag: Arc<AtomicBool>,
    alive_flag: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl AsyncHidReader {
    pub fn start<F, D>(
        raw_handle: usize,
        packet_len: usize,
        on_packet: F,
        on_disconnect: D,
    ) -> Result<Self>
    where
        F: Fn(Vec<u8>) + Send + 'static,
        D: FnOnce() + Send + 'static,
    {
        let cancel_ev = unsafe {
            CreateEventW(None, true, false, PCWSTR::null())
                .context("CreateEventW failed for AsyncHidReader cancel")?
        };
        let cancel_raw = cancel_ev.0 as usize;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let alive_flag = Arc::new(AtomicBool::new(true));
        let stop_clone = Arc::clone(&stop_flag);
        let alive_clone = Arc::clone(&alive_flag);

        let spawn_res = thread::Builder::new()
            .name("hid-async-reader".into())
            .spawn(move || {
                let handle = HANDLE(raw_handle as *mut _);
                let cancel_h = HANDLE(cancel_raw as *mut _);
                let Ok(io_ev) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
                    alive_clone.store(false, Ordering::SeqCst);
                    if !stop_clone.load(Ordering::SeqCst) {
                        on_disconnect();
                    }
                    return;
                };
                let mut buf = vec![0u8; packet_len.clamp(1, 65_536)];
                let mut detached = false;

                while !stop_clone.load(Ordering::SeqCst) {
                    let mut ov = OVERLAPPED {
                        hEvent: io_ev,
                        ..Default::default()
                    };
                    let mut nread = 0u32;
                    let res = unsafe {
                        ReadFile(handle, Some(&mut buf), Some(&mut nread), Some(&mut ov))
                    };
                    match res {
                        Ok(()) => {
                            if nread > 0 {
                                on_packet(buf[..nread as usize].to_vec());
                            }
                        }
                        Err(_) => {
                            let err = unsafe { GetLastError() };
                            if err != ERROR_IO_PENDING {
                                detached = true;
                                break;
                            }
                            let handles = [io_ev, cancel_h];
                            let wait = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                            if wait == WAIT_OBJECT_0 {
                                let mut n = 0u32;
                                match unsafe { GetOverlappedResult(handle, &ov, &mut n, false) } {
                                    Ok(()) => {
                                        if n > 0 {
                                            on_packet(buf[..n as usize].to_vec());
                                        }
                                    }
                                    Err(_) => {
                                        detached = true;
                                        break;
                                    }
                                }
                            } else {
                                // Cancel requested — MUST wait for kernel to unwind OVERLAPPED before dropping `buf`/`ov`/`io_ev`
                                unsafe {
                                    let _ = CancelIoEx(handle, Some(&ov));
                                    let mut n = 0u32;
                                    let _ = GetOverlappedResult(handle, &ov, &mut n, true);
                                }
                                break;
                            }
                        }
                    }
                }
                unsafe {
                    let _ = CloseHandle(io_ev);
                }
                alive_clone.store(false, Ordering::SeqCst);
                if detached && !stop_clone.load(Ordering::SeqCst) {
                    on_disconnect();
                }
            });

        let join = match spawn_res {
            Ok(j) => j,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(cancel_ev);
                }
                return Err(e).context("Failed to spawn AsyncHidReader thread");
            }
        };

        Ok(Self {
            cancel_event: cancel_raw,
            stop_flag,
            alive_flag,
            join: Some(join),
        })
    }

    pub fn is_alive(&self) -> bool {
        self.alive_flag.load(Ordering::SeqCst)
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if self.cancel_event != 0 {
            unsafe {
                let _ = SetEvent(HANDLE(self.cancel_event as *mut _));
            }
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        if self.cancel_event != 0 {
            unsafe {
                let _ = CloseHandle(HANDLE(self.cancel_event as *mut _));
            }
            self.cancel_event = 0;
        }
    }
}

impl Drop for AsyncHidReader {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

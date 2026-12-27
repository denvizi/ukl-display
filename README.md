# UKL Display

Ultra-lightweight, event-driven Windows RGB keyboard layout & lock-indicator daemon written in Rust, with sandboxed Lua 5.4 HID drivers and a lazy-loaded WebView2 Fluent UI.

## Features

- **Instant layout & lock-key reaction** — keyboard-only Win32 Raw Input (`RIDEV_INPUTSINK`) + `SetWinEventHook`, immediate 0 ms check with short follow-up settle timers, UWP (`ApplicationFrameWindow` → `CoreWindow`) and console (`ConsoleWindowClass` / Windows Terminal) support.
- **Zero-lag worker pipeline** — dedicated RGB worker thread with latest-value coalescing, redundant-frame suppression, and reusable Win32 overlapped I/O events.
- **Automatic Windows layout detection** — no hardcoded languages; on first launch UKL Display enumerates all installed Windows keyboard layouts via `GetKeyboardLayoutList`, resolves native display names via `LCIDToLocaleName` / `GetLocaleInfoEx`, and assigns a high-contrast default palette. Includes one-click **Rescan layouts** and graceful fallback if layouts are added or removed later.
- **Modular Lua 5.4 HID drivers (`drivers/*.lua`)** — RAM-only lighting (zero Flash wear on supported boards), declarative lighting effects & hardware sleep-timeout controls, sandboxed with memory and instruction limits. Included out of the box:
  - **AULA F75** (Wired USB-C & Wireless 2.4 GHz, per-key overlays, battery/charging push events, RAM effects, 2.4 GHz hardware sleep-timeout control)
  - **Attack Shark R85 HE** (Wired USB 8 kHz, RAM-only Screen Sync mode, automatic restore on exit)
  - **OpenRGB SDK (TCP)** optional fallback backend
- **Lazy Fluent Settings UI** — lives in the system tray at ~0% idle CPU; WebView2 is created only when you open Settings and destroyed completely when closed.
- **Day/Night brightness schedule**, **Caps/Num/Scroll Lock indicators**, **Profiles**, and **Global Hotkeys**.

## Quick Start

1. Download the latest `ukl-display-v*-win-x64.zip` from [Releases](../../releases).
2. Extract `ukl-display.exe` and the `drivers/` folder together into any directory.
3. Run `ukl-display.exe` (or `ukl-display.exe --minimized` to start directly in the system tray).

## Building from Source

Requirements: Windows 10/11 (x64) and Rust 1.85+ (edition 2024).

```powershell
cargo test
cargo build --release
```

Place the compiled `ukl-display.exe` next to the `drivers/` directory.

## Writing a Custom Driver

See [drivers/README.md](drivers/README.md) for the Lua 5.4 driver manifest and callback API.

## License

[MIT](LICENSE)

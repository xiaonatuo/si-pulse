#![windows_subsystem = "windows"]

mod app;
mod config;
mod metrics;
mod model;
mod render;
mod shell;
mod taskbar;

use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

/// 在创建监控条和榜单前启用每台显示器独立的 DPI 缩放。
fn main() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if let Err(message) = app::run() {
        app::report(&message);
    }
}

#![windows_subsystem = "windows"]

mod app;
mod config;
mod metrics;
mod model;
mod render;
mod shell;
mod taskbar;
mod taskmgr;

use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

/// 仅导航子进程在此提前返回，避免创建第二个托盘图标或修改监控设置。
fn main() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if taskmgr::run_helper() {
        return;
    }
    if let Err(message) = app::run() {
        app::report(&message);
    }
}

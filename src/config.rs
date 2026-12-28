//! 当前用户的显示偏好。开机自启独立管理，不随普通设置写入。

use crate::model::{Position, Settings};
use std::{mem::size_of, ptr::null_mut};
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{
            RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_BINARY, RRF_RT_REG_BINARY,
            RRF_RT_REG_DWORD,
        },
    },
};

const KEY: PCWSTR = w!("Software\\TaskbarMonitor");
const VALUE: PCWSTR = w!("SettingsV1");

/// 一次读写显隐、位置类型、横纵坐标、颜色和透明度，不依赖 Rust 结构体布局。
type Record = [u32; 6];

/// 任务栏使用系统颜色模式，它可以与应用程序的浅色或深色偏好不同。
pub fn light_taskbar() -> bool {
    let mut light = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut light as *mut u32).cast(),
            &mut bytes,
        )
    };
    status == ERROR_SUCCESS && light != 0
}

/// 只读取当前用户的偏好；首次启动或记录不完整时使用模型默认值。
pub fn load() -> Settings {
    let mut record: Record = [0; 6];
    let mut size = size_of::<Record>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            KEY,
            VALUE,
            RRF_RT_REG_BINARY,
            null_mut(),
            record.as_mut_ptr().cast(),
            &mut size,
        )
    };
    let [visible, mode, x, y, color, transparency] = record;
    // 拒绝截断或越界的记录，避免把无效透明度交给绘制代码。
    if status != ERROR_SUCCESS
        || size != size_of::<Record>() as u32
        || visible > 1
        || color > 0xffffff
        || transparency > 100
    {
        return Settings::default();
    }
    // 独立悬浮保留坐标的符号位，支持位于主屏左侧或上方的显示器。
    let position = match mode {
        0 => Position::Left,
        1 => Position::Right,
        2 => Position::Floating {
            x: x as i32,
            y: y as i32,
        },
        _ => return Settings::default(),
    };
    Settings {
        visible: visible != 0,
        position,
        color,
        transparency: transparency as u8,
    }
}

/// 保存用户选择的位置，不记录自动避让时的临时坐标。
pub fn save(settings: &Settings) -> Result<(), String> {
    let (mode, x, y) = match settings.position {
        Position::Left => (0, 0, 0),
        Position::Right => (1, 0, 0),
        Position::Floating { x, y } => (2, x, y),
    };
    let record: Record = [
        u32::from(settings.visible),
        mode,
        x as u32,
        y as u32,
        settings.color,
        u32::from(settings.transparency),
    ];
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            KEY,
            VALUE,
            REG_BINARY,
            record.as_ptr().cast(),
            size_of::<Record>() as u32,
        )
    };
    // 写入失败由主窗口告知用户，不把失败误报为已保存。
    if status != ERROR_SUCCESS {
        return Err(format!("无法保存显示设置（错误 {status}）"));
    }
    Ok(())
}

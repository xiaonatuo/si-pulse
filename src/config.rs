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
const VALUE: PCWSTR = w!("SettingsV2");
const FOLLOW_SYSTEM: u32 = u32::MAX;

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
    // 即使截断部分碰巧为零，也不能将其当成有效设置。
    if status != ERROR_SUCCESS || size != size_of::<Record>() as u32 {
        return Settings::default();
    }
    decode(record)
}

/// 两种位置均保留坐标的符号位；跟随系统的标记不占用任何有效颜色。
fn decode([visible, mode, x, y, color, transparency]: Record) -> Settings {
    // 损坏的记录整条作废，避免越界透明度或非 RGB 颜色进入绘制代码。
    if visible > 1 || transparency > 100 || (color > 0xffffff && color != FOLLOW_SYSTEM) {
        return Settings::default();
    }
    let (x, y) = (x as i32, y as i32);
    let position = match mode {
        0 | 1 => Position::Taskbar {
            right: mode == 1,
            x,
            y,
        },
        2 => Position::Floating { x, y },
        _ => return Settings::default(),
    };
    Settings {
        visible: visible != 0,
        position,
        color: (color != FOLLOW_SYSTEM).then_some(color),
        transparency: transparency as u8,
    }
}

/// 保存用户选择的位置和显示器，不记录自动避让时的临时坐标。
fn encode(settings: &Settings) -> Record {
    let (x, y) = settings.position.coordinates();
    let mode = match settings.position {
        Position::Taskbar { right, .. } => u32::from(right),
        Position::Floating { .. } => 2,
    };
    [
        u32::from(settings.visible),
        mode,
        x as u32,
        y as u32,
        settings.color.unwrap_or(FOLLOW_SYSTEM),
        u32::from(settings.transparency),
    ]
}

/// 始终将完整设置写入同一个二进制值。
pub fn save(settings: &Settings) -> Result<(), String> {
    let record = encode(settings);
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 显式验证字段次序、白色与跟随系统的区别，以及跨屏坐标的符号位。
    #[test]
    fn v2_round_trip() {
        let defaults = Settings::default();
        assert_eq!(encode(&defaults), [1, 1, 0, 0, u32::MAX, 15]);
        assert_eq!(decode(encode(&defaults)), defaults);
        for (mode, position, color, transparency) in [
            (
                0,
                Position::Taskbar {
                    right: false,
                    x: 3840,
                    y: -9,
                },
                Some(0xffffff),
                0,
            ),
            (
                1,
                Position::Taskbar {
                    right: true,
                    x: 3840,
                    y: -9,
                },
                None,
                85,
            ),
            (
                2,
                Position::Floating { x: -100, y: -9 },
                Some(0x123456),
                100,
            ),
        ] {
            let settings = Settings {
                visible: false,
                position,
                color,
                transparency,
            };
            let record = encode(&settings);
            let (x, y) = position.coordinates();
            assert_eq!(
                record,
                [
                    0,
                    mode,
                    x as u32,
                    y as u32,
                    color.unwrap_or(u32::MAX),
                    u32::from(transparency)
                ]
            );
            assert_eq!(decode(record), settings);
        }
    }

    /// 任一字段越界都不能保留损坏记录中的隐藏状态。
    #[test]
    fn rejects_invalid_v2_fields() {
        for (index, value) in [(0, 2), (1, 3), (4, 0x1000000), (5, 101)] {
            let mut record = [0; 6];
            record[index] = value;
            assert_eq!(decode(record), Settings::default());
        }
    }
}

//! 当前用户的显示偏好。开机自启独立管理，不随普通设置写入。

use crate::model::{Position, Settings};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    mem::size_of,
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::ERROR_SUCCESS,
        System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
    },
};

const FILE_NAME: &str = "settings.bin";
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

/// 只接受绝对路径，无法确定用户主目录时不回退到工作目录。
fn settings_dir() -> io::Result<PathBuf> {
    std::env::home_dir()
        .filter(|home| home.is_absolute())
        .map(|home| home.join(".SiPulse"))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "无法确定用户主目录"))
}

/// 首次启动或无法读取设置时使用模型默认值，不创建目录。
pub fn load() -> Settings {
    settings_dir()
        .map(|dir| load_from(&dir))
        .unwrap_or_default()
}

/// 读取六个小端整数，再探读一个字节，拒绝截断或带多余内容的文件。
fn load_from(dir: &Path) -> Settings {
    let Ok(mut file) = File::open(dir.join(FILE_NAME)) else {
        return Settings::default();
    };
    let mut bytes = [[0u8; 4]; 6];
    if file.read_exact(bytes.as_flattened_mut()).is_err() || !matches!(file.read(&mut [0]), Ok(0)) {
        return Settings::default();
    }
    decode(bytes.map(u32::from_le_bytes))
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

/// 写入失败由主窗口告知用户，不把失败误报为已保存。
pub fn save(settings: &Settings) -> Result<(), String> {
    settings_dir()
        .and_then(|dir| save_to(&dir, settings))
        .map_err(|error| format!("无法保存显示设置（{error}）"))
}

/// 临时文件与设置文件位于同一目录，完整写入、同步并关闭后才替换原文件。
fn save_to(dir: &Path, settings: &Settings) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let (temp, mut file) = create_temp(dir)?;
    let bytes = encode(settings).map(u32::to_le_bytes);
    let written = file
        .write_all(bytes.as_flattened())
        .and_then(|_| file.sync_all());
    drop(file);

    let result = written.and_then(|_| fs::rename(&temp, dir.join(FILE_NAME)));
    // 失败时只清理本次独占创建的文件，保留原设置和最初的错误。
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

/// 同名临时文件可能仍在使用，只换名重试，不覆盖或删除已有文件。
fn create_temp(dir: &Path) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    for attempt in 0..8 {
        let path = dir.join(format!("settings.{pid}.{attempt}.tmp"));
        match File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    /// 每个测试独占临时目录，不读取或改写真实的用户偏好。
    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("SiPulse-{}-{name}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    /// 首次读取不建目录，修改时写入完整记录，退出删除目录后恢复默认。
    #[test]
    fn settings_file_round_trip_and_reset() {
        let root = test_dir("用户目录");
        let dir = root.join(".SiPulse");
        let defaults = Settings::default();
        assert_eq!(load_from(&dir), defaults);
        assert!(!dir.exists());

        let custom = Settings {
            visible: false,
            position: Position::Floating { x: -9, y: 3840 },
            color: Some(0x123456),
            transparency: 85,
        };
        save_to(&dir, &custom).unwrap();
        let expected = [0u32, 2, (-9i32) as u32, 3840, 0x123456, 85].map(u32::to_le_bytes);
        assert_eq!(
            fs::read(dir.join("settings.bin")).unwrap(),
            expected.as_flattened()
        );
        assert_eq!(load_from(&dir), custom);
        save_to(&dir, &defaults).unwrap();
        assert_eq!(load_from(&dir), defaults);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(load_from(&dir), defaults);
        fs::remove_dir(root).unwrap();
    }

    /// 截断、尾部多余数据、字段越界均不得意外隐藏监控条。
    #[test]
    fn rejects_damaged_files() {
        let dir = test_dir("damaged");
        let mut bytes = [0; 25];
        for len in [0, 23, 25, 24] {
            if len == 24 {
                bytes[20] = 101;
            }
            fs::write(dir.join(FILE_NAME), &bytes[..len]).unwrap();
            assert_eq!(load_from(&dir), Settings::default());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    /// 临时文件重名时保留外部文件；目录冲突或目标被占用时保留已保存的偏好。
    #[test]
    fn failed_save_preserves_files() {
        let dir = test_dir("conflict");
        let other = dir.join(format!("settings.{}.0.tmp", std::process::id()));
        fs::write(&other, b"existing").unwrap();
        let saved = Settings {
            visible: false,
            ..Settings::default()
        };
        assert!(save_to(&other, &saved).is_err());
        save_to(&dir, &saved).unwrap();
        // Windows 下打开目标且不共享删除权限，模拟替换失败。
        let locked = File::options()
            .read(true)
            .share_mode(0)
            .open(dir.join(FILE_NAME))
            .unwrap();
        assert!(save_to(&dir, &Settings::default()).is_err());
        drop(locked);
        assert_eq!(load_from(&dir), saved);
        assert_eq!(fs::read(&other).unwrap(), b"existing");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    /// 显式验证字段次序、白色与跟随系统的区别，以及跨屏坐标的符号位。
    #[test]
    fn record_round_trip() {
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
    fn rejects_invalid_record_fields() {
        for (index, value) in [(0, 2), (1, 3), (4, 0x1000000), (5, 101)] {
            let mut record = [0; 6];
            record[index] = value;
            assert_eq!(decode(record), Settings::default());
        }
    }
}

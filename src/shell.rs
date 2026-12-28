//! 通知区图标、监控条共用的原生菜单，以及当前用户的开机自启。

use crate::{
    config,
    model::{Position, Settings},
    render, taskbar,
};
use std::{
    env,
    mem::{forget, size_of, size_of_val},
    os::windows::ffi::OsStrExt,
    ptr::{null, null_mut},
};
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS,
            ERROR_UNSUPPORTED_TYPE, HWND, POINT,
        },
        System::Registry::{
            RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ,
            RRF_NOEXPAND, RRF_RT_REG_SZ,
        },
        UI::{
            Controls::Dialogs::{
                ChooseColorW, CommDlgExtendedError, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW,
            },
            Shell::{
                Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
                NOTIFYICONDATAW,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, PostMessageW,
                SetForegroundWindow, TrackPopupMenu, HICON, HMENU, MF_CHECKED, MF_POPUP,
                MF_SEPARATOR, MF_STRING, MF_UNCHECKED, TPM_NONOTIFY, TPM_RETURNCMD,
                TPM_RIGHTBUTTON, WM_APP, WM_NULL,
            },
        },
    },
};

/// 保留传统回调格式：主窗口从 lParam 直接读取鼠标消息。
pub const TRAY_MESSAGE: u32 = WM_APP + 17;

/// 主窗口负责保存和应用显示偏好；进入独立悬浮时由它确定初始坐标。
pub enum Action {
    None,
    Exit,
    Apply(Settings),
    Float,
}

/// 增删通知区图标使用相同的窗口和标识。
fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

/// 启动和资源管理器重启后均可调用，图标句柄仍归调用方所有。
pub fn add_icon(hwnd: HWND, icon: HICON) -> bool {
    let mut data = NOTIFYICONDATAW {
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: TRAY_MESSAGE,
        hIcon: icon,
        ..icon_data(hwnd)
    };
    for (slot, value) in data
        .szTip
        .iter_mut()
        .zip("任务栏监控 - CPU 与内存".encode_utf16())
    {
        *slot = value;
    }
    // 重复收到 TaskbarCreated 时已有图标只需更新，不切换到新版回调格式。
    unsafe { Shell_NotifyIconW(NIM_ADD, &data) != 0 || Shell_NotifyIconW(NIM_MODIFY, &data) != 0 }
}

/// 仅在退出时移除，隐藏监控条不影响通知区入口。
pub fn remove_icon(hwnd: HWND) {
    unsafe { Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd)) };
}

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_NAME: PCWSTR = w!("TaskbarMonitor");

/// 原样保留 Windows 路径的宽字符，命令只含带双引号的当前程序路径。
fn startup_command() -> Result<Vec<u16>, String> {
    let path = env::current_exe().map_err(|e| format!("无法获取程序路径：{e}"))?;
    let mut command = vec![b'"' as u16];
    command.extend(path.as_os_str().encode_wide());
    command.extend([b'"' as u16, 0]);
    Ok(command)
}

/// 只有值不存在才视为关闭。类型、内容或长度不符的同名项一律保留。
fn startup_enabled(key: PCWSTR, command: &[u16]) -> Result<bool, String> {
    let mut data = vec![0u16; command.len()];
    let mut size = size_of_val(command) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            RUN_NAME,
            RRF_RT_REG_SZ | RRF_NOEXPAND,
            null_mut(),
            data.as_mut_ptr().cast(),
            &mut size,
        )
    };
    match status {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(false),
        ERROR_SUCCESS if size as usize == size_of_val(command) && data == command => Ok(true),
        ERROR_SUCCESS | ERROR_MORE_DATA | ERROR_UNSUPPORTED_TYPE => {
            Err("已有同名开机自启项不属于当前程序，未作修改。".into())
        }
        _ => Err(format!("无法读取开机自启设置（错误 {status}）")),
    }
}

/// 只在用户选择自启菜单项时修改 Run，操作前重新确认菜单打开期间值未被替换。
fn set_startup(key: PCWSTR, enabled: bool) -> Result<(), String> {
    let command = startup_command()?;
    if startup_enabled(key, &command)? == enabled {
        return Ok(());
    }
    let status = if enabled {
        // Windows 的 Run 命令行最多 260 个字符，不写入无法完整执行的路径。
        if command.len() - 1 > 260 {
            return Err("程序路径过长，无法设置开机自启。".into());
        }
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                key,
                RUN_NAME,
                REG_SZ,
                command.as_ptr().cast(),
                size_of_val(command.as_slice()) as u32,
            )
        }
    } else {
        // 只删除刚核对过的本程序值，保留 Run 键和其他启动项。
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, RUN_NAME) }
    };
    if status != ERROR_SUCCESS {
        return Err(format!("无法更改开机自启设置（错误 {status}）"));
    }
    Ok(())
}

/// 持有尚未交给父菜单的弹出菜单，构建中途失败也会释放句柄。
struct Popup(HMENU);

impl Drop for Popup {
    /// 销毁根菜单时，系统一并销毁已挂接的子菜单。
    fn drop(&mut self) {
        unsafe { DestroyMenu(self.0) };
    }
}

impl Popup {
    /// 创建空的原生弹出菜单。
    fn new() -> Result<Self, String> {
        let handle = unsafe { CreatePopupMenu() };
        if handle.is_null() {
            return Err("无法创建弹出菜单。".into());
        }
        Ok(Self(handle))
    }

    /// AppendMenuW 在调用时复制标题，不持有临时字符串。
    fn append(&self, flags: u32, id: usize, label: &str) -> Result<(), String> {
        let text: Vec<u16> = label.encode_utf16().chain([0]).collect();
        if unsafe { AppendMenuW(self.0, flags, id, text.as_ptr()) } == 0 {
            return Err("无法添加菜单项。".into());
        }
        Ok(())
    }

    /// 勾选状态反映当前用户设置，而非监控条临时避让后的位置。
    fn item(&self, id: usize, label: &str, checked: bool) -> Result<(), String> {
        let mark = if checked { MF_CHECKED } else { MF_UNCHECKED };
        self.append(MF_STRING | mark, id, label)
    }

    /// 仅在挂接成功后将子菜单所有权转交父菜单。
    fn submenu(&self, label: &str, child: Popup) -> Result<(), String> {
        self.append(MF_POPUP, child.0 as usize, label)?;
        forget(child);
        Ok(())
    }

    /// 使用屏幕坐标跟踪菜单，关闭后释放句柄，再执行所选命令。
    fn show(self, hwnd: HWND) -> Result<usize, String> {
        let mut point = POINT::default();
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return Err("无法获取鼠标位置。".into());
        }
        // 通知区菜单需先激活所有者并在关闭后投递空消息，保证点击外部可关闭。
        unsafe {
            SetForegroundWindow(hwnd);
            let id = TrackPopupMenu(
                self.0,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                point.x,
                point.y,
                0,
                hwnd,
                null(),
            );
            PostMessageW(hwnd, WM_NULL, 0, 0);
            Ok(id as usize)
        }
    }
}

const STARTUP: usize = 1;
const VISIBILITY: usize = 2;
const LEFT: usize = 3;
const RIGHT: usize = 4;
const FLOAT: usize = 5;
const CUSTOM_COLOR: usize = 6;
const EXIT: usize = 7;
const FOLLOW_SYSTEM: usize = 8;
const COLOR_BASE: usize = 10;
const TRANSPARENCY_BASE: usize = 20;
const COLORS: [(&str, u32); 4] = [
    ("深蓝色", 0x10243e),
    ("深灰色", 0x303030),
    ("黑色", 0x000000),
    ("白色", 0xffffff),
];
const LEVELS: [u8; 7] = [0, 15, 30, 50, 70, 85, 100];

/// 从设置副本生成菜单，子菜单与命令处理共用预设列表。
fn build_menu(settings: Settings, startup: bool) -> Result<Popup, String> {
    let root = Popup::new()?;
    root.item(STARTUP, "开机自启", startup)?;
    let visibility = if settings.visible {
        "隐藏实时监控"
    } else {
        "显示实时监控"
    };
    root.item(VISIBILITY, visibility, false)?;

    let position = Popup::new()?;
    // 勾选只看位置类型和偏好侧，不因所在屏幕或临时避让而改变。
    let side = match settings.position {
        Position::Taskbar { right, .. } => Some(right),
        Position::Floating { .. } => None,
    };
    position.item(LEFT, "任务栏左侧", side == Some(false))?;
    position.item(RIGHT, "任务栏右侧", side == Some(true))?;
    position.item(FLOAT, "独立悬浮", side.is_none())?;
    root.submenu("显示位置", position)?;

    let colors = Popup::new()?;
    colors.item(FOLLOW_SYSTEM, "跟随系统", settings.color.is_none())?;
    for (i, &(name, rgb)) in COLORS.iter().enumerate() {
        colors.item(COLOR_BASE + i, name, Some(rgb) == settings.color)?;
    }
    let custom = settings
        .color
        .is_some_and(|color| !COLORS.iter().any(|&(_, rgb)| rgb == color));
    colors.item(CUSTOM_COLOR, "自定义颜色…", custom)?;
    root.submenu("悬浮背景颜色", colors)?;

    let levels = Popup::new()?;
    for (i, &level) in LEVELS.iter().enumerate() {
        levels.item(
            TRANSPARENCY_BASE + i,
            &format!("{level}%"),
            level == settings.transparency,
        )?;
    }
    root.submenu("悬浮背景透明度", levels)?;
    root.append(MF_SEPARATOR, 0, "")?;
    root.item(EXIT, "退出", false)?;
    Ok(root)
}

/// 模型的 0xRRGGBB 和系统 COLORREF 的 0xBBGGRR 互转。
fn swap_red_blue(rgb: u32) -> u32 {
    rgb.swap_bytes() >> 8
}

/// 使用系统颜色选择器，取消时不改动原设置。
fn choose_color(hwnd: HWND, rgb: u32) -> Result<Option<u32>, String> {
    let mut palette = [0xffffff; 16];
    let mut dialog = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        rgbResult: swap_red_blue(rgb),
        lpCustColors: palette.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN,
        ..Default::default()
    };
    if unsafe { ChooseColorW(&mut dialog) } != 0 {
        return Ok(Some(swap_red_blue(dialog.rgbResult)));
    }
    // 返回零既可能是用户取消，也可能是系统对话框无法打开。
    match unsafe { CommDlgExtendedError() } {
        0 => Ok(None),
        code => Err(format!("无法选择背景颜色（错误 {code}）")),
    }
}

/// 菜单切换左右时保留当前屏幕；只有副屏未启用任务栏时才改用主屏原点。
fn menu_taskbar(current: Position, id: usize, has_taskbar: bool) -> Position {
    let (x, y) = if has_taskbar {
        current.coordinates()
    } else {
        (0, 0)
    };
    Position::Taskbar {
        right: id == RIGHT,
        x,
        y,
    }
}

/// 两个入口共用此函数。进入原生菜单消息循环前先复制设置，不借用窗口状态。
pub fn menu(hwnd: HWND, settings: &Settings) -> Result<Action, String> {
    let mut settings = *settings;
    // 自启项无法读取时仍允许使用其他功能，只有点击该项才报告错误。
    let startup = startup_command().and_then(|command| startup_enabled(RUN_KEY, &command));
    let id = build_menu(settings, matches!(startup, Ok(true)))?.show(hwnd)?;
    match id {
        STARTUP => {
            set_startup(RUN_KEY, !startup?)?;
            return Ok(Action::None);
        }
        VISIBILITY => settings.visible = !settings.visible,
        LEFT | RIGHT => {
            let current = settings.position;
            settings.position = menu_taskbar(current, id, taskbar::has_taskbar(current));
        }
        FLOAT => return Ok(Action::Float),
        FOLLOW_SYSTEM => settings.color = None,
        CUSTOM_COLOR => {
            let initial = settings
                .color
                .unwrap_or_else(|| render::palette(config::light_taskbar()).background);
            // 取消不能把跟随系统变成当前主题的固定颜色。
            let Some(rgb) = choose_color(hwnd, initial)? else {
                return Ok(Action::None);
            };
            settings.color = Some(rgb);
        }
        EXIT => return Ok(Action::Exit),
        id if (COLOR_BASE..COLOR_BASE + COLORS.len()).contains(&id) => {
            settings.color = Some(COLORS[id - COLOR_BASE].1);
        }
        id if (TRANSPARENCY_BASE..TRANSPARENCY_BASE + LEVELS.len()).contains(&id) => {
            settings.transparency = LEVELS[id - TRANSPARENCY_BASE];
        }
        // 用户点击菜单外部或按 Esc 时，TrackPopupMenu 返回零。
        _ => return Ok(Action::None),
    }
    Ok(Action::Apply(settings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Registry::RegDeleteKeyW;

    /// 副屏有任务栏时沿用所在屏，否则回主屏；两种情况均保留菜单选择的左右侧。
    #[test]
    fn menu_uses_primary_only_without_secondary_taskbar() {
        let current = Position::Floating { x: 3840, y: 1040 };
        for (id, right) in [(LEFT, false), (RIGHT, true)] {
            for (enabled, x, y) in [(true, 3840, 1040), (false, 0, 0)] {
                assert_eq!(
                    menu_taskbar(current, id, enabled),
                    Position::Taskbar { right, x, y }
                );
            }
        }
    }

    /// 使用独立临时键验证带引号的启动路径、重复开关以及同名值保护，绝不写入真实 Run。
    #[test]
    fn startup_round_trip() {
        let key: Vec<u16> = format!("Software\\TaskbarMonitor-Test-{}", std::process::id())
            .encode_utf16()
            .chain([0])
            .collect();
        let path = key.as_ptr();
        let command = startup_command().unwrap();
        assert_eq!(command.first(), Some(&34));
        assert!(command.ends_with(&[34, 0]));
        assert!(!startup_enabled(path, &command).unwrap());
        set_startup(path, true).unwrap();
        set_startup(path, true).unwrap();
        assert!(startup_enabled(path, &command).unwrap());
        assert!(startup_enabled(path, &[65, 0]).is_err());
        set_startup(path, false).unwrap();
        assert!(!startup_enabled(path, &command).unwrap());
        assert_eq!(
            unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, path) },
            ERROR_SUCCESS
        );
    }
}

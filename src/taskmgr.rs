//! 只导航系统任务管理器。普通进程和按次授权的子进程各自验证窗口身份。

use crate::model::Metric;
use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use std::{env, process::Command, thread};
use windows::core::Result as WinResult;
use windows::Win32::Foundation::{E_ACCESSDENIED, HWND as UiaHwnd};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;
use windows_sys::core::w;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_CANCELLED, HANDLE, HWND, MAX_PATH,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    WaitForSingleObject, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CPU_ARG: &str = "--taskmgr-cpu";
const MEMORY_ARG: &str = "--taskmgr-memory";
const PERFORMANCE: &str = "PerformanceItem";
const TITLE: &str = "resourceTitle";

/// 只接受一个固定参数。子进程不启动任务管理器、不再次提权，也不进入监控主循环。
pub fn run_helper() -> bool {
    let mut args = env::args_os().skip(1);
    if args.len() != 1 {
        return false;
    }
    let metric = match args.next().as_ref().and_then(|s| s.to_str()) {
        Some(CPU_ARG) => Metric::Cpu,
        Some(MEMORY_ARG) => Metric::Memory,
        _ => return false,
    };
    // 退出码用于区分“成功启动辅助进程”和“已确认切到目标页”。
    if !navigate(metric, true) {
        std::process::exit(1);
    }
    true
}

/// 由监控条的后台线程调用；等待窗口、COM 查询和授权对话框均不占用界面线程。
pub fn open(metric: Metric) {
    navigate(metric, false);
}

/// 只在普通导航失败且存在权限差异时询问一次。拒绝或取消不关闭任务管理器。
fn navigate(metric: Metric, helper: bool) -> bool {
    let (button, names): (&str, &[&str]) = match metric {
        Metric::Cpu => ("dashSidebarCpuButton", &["CPU"]),
        Metric::Memory => ("dashSidebarMemoryButton", &["内存", "Memory"]),
    };
    let Some(window) = task_manager(helper) else {
        message(
            "未找到可验证的系统任务管理器窗口，无法导航。",
            MB_ICONWARNING,
        );
        return false;
    };
    let permission_gap = !helper
        && unsafe { elevation(GetCurrentProcess()) } == Ok(false)
        && matches!(
            elevation(window.process),
            Ok(true) | Err(ERROR_ACCESS_DENIED)
        );
    let (result, activated) = unsafe {
        // 保留正常窗口的最大化状态，只还原最小化的窗口。
        if IsIconic(window.hwnd) != 0 {
            ShowWindowAsync(window.hwnd, SW_RESTORE);
        }
        let activated = SetForegroundWindow(window.hwnd) != 0;
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            message("无法初始化 Windows 界面自动化服务。", MB_ICONWARNING);
            return false;
        }
        // 所有自动化对象在返回时已释放，再反初始化当前线程的 COM。
        let result = select_metric(&window, button, names, permission_gap);
        CoUninitialize();
        (result, activated || GetForegroundWindow() == window.hwnd)
    };
    if matches!(result, Ok(true)) {
        // Windows 的前台窗口策略可能拒绝切换，即使自动化本身成功。
        if !activated {
            message(
                "已选中目标性能图，但未能切到前台，请手动切换到任务管理器。",
                MB_ICONWARNING,
            );
        }
        return true;
    }
    let target = format!("性能 → {}", names[0]);
    let denied = result.is_err_and(|e| e.code() == E_ACCESSDENIED);
    if permission_gap
        || (!helper && denied && unsafe { elevation(GetCurrentProcess()) } == Ok(false))
    {
        let question = format!(
            "当前权限无法确认任务管理器已选中“{target}”。\n是否请求管理员权限，仅执行本次导航？\n选择“否”将保留任务管理器，供你手动选择。"
        );
        if message(&question, MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION) == IDYES {
            request_helper(metric);
        }
        return false;
    }
    message(
        &format!("未能确认任务管理器已选中“{target}”，请手动选择。"),
        MB_ICONWARNING,
    );
    false
}

/// 持有已核验路径的进程句柄，导航期间还要核对自动化元素所属的进程。
struct TaskWindow {
    hwnd: HWND,
    pid: u32,
    process: HANDLE,
}

impl Drop for TaskWindow {
    /// 包括路径不匹配的候选窗口在内，均释放查询句柄。
    fn drop(&mut self) {
        unsafe { CloseHandle(self.process) };
    }
}

/// 不依赖环境变量、搜索路径或窗口标题；仅普通进程可按系统绝对路径启动一次。
fn task_manager(helper: bool) -> Option<TaskWindow> {
    let mut dir = [0; MAX_PATH as usize];
    let len = unsafe { GetSystemDirectoryW(dir.as_mut_ptr(), dir.len() as u32) } as usize;
    if len == 0 || len >= dir.len() {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(&dir[..len])).join("Taskmgr.exe");
    let existing = find_window(&path);
    if existing.is_some() || helper {
        return existing;
    }
    // 不等待独立运行的任务管理器退出，立即释放创建进程返回的句柄。
    drop(Command::new(&path).spawn().ok()?);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(6) {
        thread::sleep(Duration::from_millis(100));
        if let Some(window) = find_window(&path) {
            return Some(window);
        }
    }
    None
}

/// 类名只用于筛选。无法读取映像路径或不是系统目录中的 Taskmgr.exe 时跳过。
fn find_window(path: &Path) -> Option<TaskWindow> {
    let mut hwnd = null_mut();
    loop {
        let mut pid = 0;
        unsafe {
            hwnd = FindWindowExW(null_mut(), hwnd, w!("TaskManagerWindow"), null());
            if hwnd.is_null() {
                return None;
            }
            if IsWindowVisible(hwnd) == 0 || GetWindowThreadProcessId(hwnd, &mut pid) == 0 {
                continue;
            }
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                continue;
            }
            let window = TaskWindow { hwnd, pid, process };
            let mut image = [0; MAX_PATH as usize];
            let mut len = image.len() as u32;
            if QueryFullProcessImageNameW(process, 0, image.as_mut_ptr(), &mut len) != 0
                && OsString::from_wide(&image[..len as usize])
                    .eq_ignore_ascii_case(path.as_os_str())
            {
                return Some(window);
            }
        }
    }
}

/// 只读查询令牌，区分未提升、已提升和系统拒绝查询。
fn elevation(process: HANDLE) -> Result<bool, u32> {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return Err(GetLastError());
        }
        let mut info = TOKEN_ELEVATION::default();
        let mut len = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut info as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let result = if ok == 0 {
            Err(GetLastError())
        } else {
            Ok(info.TokenIsElevated != 0)
        };
        CloseHandle(token);
        result
    }
}

/// 每次重新查询当前窗口；页面切换后旧的元素可能已经失效。
unsafe fn select_metric(
    window: &TaskWindow,
    button: &str,
    names: &[&str],
    permission_gap: bool,
) -> WinResult<bool> {
    let ui: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
    ui.SetConnectionTimeout(1500)?;
    ui.SetTransactionTimeout(2000)?;
    let mut conditions = Vec::new();
    for id in [PERFORMANCE, button, TITLE] {
        conditions.push(Some(ui.CreatePropertyCondition(
            UIA_AutomationIdPropertyId,
            &VARIANT::from(id),
        )?));
    }
    let condition = ui.CreateOrConditionFromNativeArray(&conditions)?;
    let mut page_requested = false;
    let mut metric_requested = false;
    let mut step = || -> WinResult<bool> {
        let root = ui.ElementFromHandle(UiaHwnd(window.hwnd))?;
        if root.CurrentProcessId()? as u32 != window.pid {
            return Ok(false);
        }
        let items = root.FindAll(TreeScope_Descendants, &condition)?;
        let mut page = None;
        let mut metric = None;
        let mut target_visible = false;
        for index in 0..items.Length()? {
            let item = items.GetElement(index)?;
            if item.CurrentProcessId()? as u32 != window.pid || item.CurrentIsOffscreen()?.as_bool()
            {
                continue;
            }
            let id = item.CurrentAutomationId()?.to_string();
            if id == PERFORMANCE {
                page = Some(item);
            } else if id == button {
                metric = Some(item);
            } else if id == TITLE {
                target_visible |= names.contains(&item.CurrentName()?.to_string().trim());
            }
        }
        // 必须先确认“性能”已选中，不能把进程表里的 CPU、内存列当成性能图。
        let Some(page) = page else {
            return Ok(false);
        };
        let selection = page
            .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)?;
        if !selection.CurrentIsSelected()?.as_bool() {
            if !page_requested {
                selection.Select()?;
                page_requested = true;
            }
            return Ok(false);
        }
        // 24H2 的图表按钮只有 Invoke，没有选中状态；必须以详情区当前可见的标题验收。
        if target_visible {
            return Ok(true);
        }
        if let Some(item) = metric {
            if !metric_requested {
                item.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?
                    .Invoke()?;
                metric_requested = true;
            }
        }
        Ok(false)
    };
    let start = Instant::now();
    // 权限不同且普通自动化看不到控件时，避免每次点击都等待完整超时时间。
    let timeout = if permission_gap {
        Duration::from_millis(450)
    } else {
        Duration::from_secs(5)
    };
    while start.elapsed() < timeout {
        match step() {
            Ok(true) => return Ok(true),
            Err(error) if error.code() == E_ACCESSDENIED => return Err(error),
            // 启动或刷新时可能暂时无元素；有界等待，不把一次操作成功当成已选中。
            _ => thread::sleep(Duration::from_millis(150)),
        }
    }
    Ok(false)
}

/// 仅用系统 runas 启动当前程序和固定参数，不接收路径、命令或窗口句柄。
fn request_helper(metric: Metric) {
    let Ok(exe) = env::current_exe() else {
        message("无法确定本程序路径，未请求授权。", MB_ICONWARNING);
        return;
    };
    let arg = match metric {
        Metric::Cpu => CPU_ARG,
        Metric::Memory => MEMORY_ARG,
    };
    let exe: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
    let arg: Vec<_> = arg.encode_utf16().chain([0]).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: exe.as_ptr(),
        lpParameters: arg.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    unsafe {
        // UAC 取消是用户主动选择，不再追问或重试。
        if ShellExecuteExW(&mut info) == 0 {
            if GetLastError() != ERROR_CANCELLED {
                message(
                    "无法启动本次导航，请在任务管理器中手动选择。",
                    MB_ICONWARNING,
                );
            }
        } else if !info.hProcess.is_null() {
            // 等待在后台线程进行，保证一次只会有一个切页请求。
            WaitForSingleObject(info.hProcess, INFINITE);
            CloseHandle(info.hProcess);
        }
    }
}

/// 在本次导航线程显示提示，不改变监控条窗口状态。
fn message(text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let text: Vec<_> = text.encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(
            null_mut(),
            text.as_ptr(),
            w!("任务栏监控"),
            style | MB_SETFOREGROUND,
        )
    }
}

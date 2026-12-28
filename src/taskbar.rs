//! 所有位置均为物理屏幕像素。只读取任务栏布局，不调整资源管理器的窗口。

use crate::{model::Position, render};
use std::cell::RefCell;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{channel, sync_channel, Receiver, SyncSender};
use std::time::{Duration, Instant};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility as uia;
use windows_sys::core::w;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetClassNameW, GetForegroundWindow, GetWindowRect, IsWindowVisible,
};

const GAP: i32 = 4;
const SNAP: u32 = 12;
type Span = (i32, i32);

/// 任务栏模式跟随主屏；独立模式即使在任务栏隐藏时也使用自己的显示器。
pub fn locate(position: Position, dpi: u32) -> Option<(i32, i32, bool)> {
    if let Position::Floating { x, y } = position {
        return Some(dock(monitor(x, y)?.rcWork, x, y, dpi));
    }
    let (width, height) = render::size(dpi, false);
    let screen = monitor(0, 0)?;
    let hwnd = unsafe { FindWindowW(w!("Shell_TrayWnd"), null()) };
    let bar = visible_rect(hwnd)?;
    let work = screen.rcWork;
    // 自动隐藏时工作区延伸到屏幕底部；不要跟随正在滑出屏幕的任务栏。
    if bar.top >= screen.rcMonitor.bottom
        || bar.bottom <= work.top
        || (bar.bottom > screen.rcMonitor.bottom && screen.rcMonitor.bottom - bar.top < height)
        || fullscreen(screen.rcMonitor)
    {
        return None;
    }

    let right = position == Position::Right;
    let visible_height = bar.bottom.min(screen.rcMonitor.bottom) - bar.top;
    if height <= visible_height {
        if let Some(layout) = Layout::read(hwnd, bar) {
            if let Some(x) = READER.with_borrow_mut(|r| r.find_space(layout, width, right)) {
                return Some((x, bar.top + (visible_height - height) / 2, false));
            }
        }
    }
    // 两侧放不下，或当前布局还未确认时，宁可贴在上方也不覆盖按钮。
    let max_x = (work.right - width).max(work.left);
    let x = if right { max_x - GAP } else { work.left + GAP };
    let y = (bar.top.min(work.bottom) - height).max(work.top);
    Some((x.clamp(work.left, max_x), y, false))
}

/// 拖动时允许停在工作区内部，只有接近边缘才吸附。
pub fn drag(x: i32, y: i32, width: i32, height: i32) -> (i32, i32) {
    let Some(screen) = monitor(x + width / 2, y + height / 2) else {
        return (x, y);
    };
    let work = screen.rcWork;
    let axis = |value: i32, min: i32, end: i32, size: i32| {
        let max = end.saturating_sub(size).max(min);
        let value = value.clamp(min, max);
        let edge = if value - min <= max - value { min } else { max };
        if value.abs_diff(edge) <= SNAP {
            edge
        } else {
            value
        }
    };
    (
        axis(x, work.left, work.right, width),
        axis(y, work.top, work.bottom, height),
    )
}

/// 保存边缘上的吸附点，不存窗口左上角，避免宽高互换后跳到相邻屏幕。
pub fn anchor(r: RECT) -> Position {
    let (x, y) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let Some(screen) = monitor(x, y) else {
        return Position::Floating { x, y };
    };
    let work = screen.rcWork;
    let edges = [
        (r.left - work.left, work.left, y),
        (work.right - r.right, work.right - 1, y),
        (r.top - work.top, x, work.top),
        (work.bottom - r.bottom, x, work.bottom - 1),
    ];
    let (_, x, y) = edges.into_iter().min_by_key(|e| e.0).unwrap();
    Position::Floating { x, y }
}

/// 工作区不含任务栏。左右两侧竖向排列，上下两侧横向排列。
fn dock(work: RECT, x: i32, y: i32, dpi: u32) -> (i32, i32, bool) {
    let x = x.clamp(work.left, work.right - 1);
    let y = y.clamp(work.top, work.bottom - 1);
    let (left, right) = (x - work.left, work.right - 1 - x);
    let (top, bottom) = (y - work.top, work.bottom - 1 - y);
    let vertical = left.min(right) <= top.min(bottom);
    let (w, h) = render::size(dpi, vertical);
    let xmax = (work.right - w).max(work.left);
    let ymax = (work.bottom - h).max(work.top);
    if vertical {
        (
            if left <= right { work.left } else { xmax },
            (y - h / 2).clamp(work.top, ymax),
            true,
        )
    } else {
        (
            (x - w / 2).clamp(work.left, xmax),
            if top <= bottom { work.top } else { ymax },
            false,
        )
    }
}

/// 每次取最新工作区，以便响应任务栏、显示器和分辨率变化。
fn monitor(x: i32, y: i32) -> Option<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let handle = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        (GetMonitorInfoW(handle, &mut info) != 0).then_some(info)
    }
}

/// 资源管理器重启或窗口隐藏期间不使用无效矩形。
fn visible_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe {
        (!hwnd.is_null()
            && IsWindowVisible(hwnd) != 0
            && GetWindowRect(hwnd, &mut rect) != 0
            && rect.left < rect.right
            && rect.top < rect.bottom)
            .then_some(rect)
    }
}

/// 前台应用覆盖整个主屏时让出位置，排除同样铺满屏幕的桌面。
fn fullscreen(screen: RECT) -> bool {
    let hwnd = unsafe { GetForegroundWindow() };
    let Some(rect) = visible_rect(hwnd) else {
        return false;
    };
    if rect.left > screen.left
        || rect.top > screen.top
        || rect.right < screen.right
        || rect.bottom < screen.bottom
    {
        return false;
    }
    let mut class = [0u16; 32];
    let len = unsafe { GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32) };
    !matches!(
        String::from_utf16_lossy(&class[..len as usize]).as_str(),
        "Progman" | "WorkerW"
    )
}

/// 原生窗口仅用来确定边界和检测布局变化，任务列表宿主并不包含全部按钮。
#[derive(Clone, Copy, PartialEq)]
struct Layout {
    hwnd: usize,
    x: Span,
    y: Span,
    tray: Span,
    tasks: Option<Span>,
}

impl Layout {
    /// 用句柄和几何位置区分任务栏重建、托盘伸缩和任务按钮增减。
    fn read(hwnd: HWND, bar: RECT) -> Option<Self> {
        let child = |parent, class| unsafe { FindWindowExW(parent, null_mut(), class, null()) };
        let tray = visible_rect(child(hwnd, w!("TrayNotifyWnd")))?;
        let rebar = child(hwnd, w!("ReBarWindow32"));
        let parent = if rebar.is_null() { hwnd } else { rebar };
        let tasks = visible_rect(child(parent, w!("MSTaskSwWClass")));
        Some(Self {
            hwnd: hwnd as usize,
            x: (bar.left, bar.right),
            y: (bar.top, bar.bottom),
            tray: (tray.left, tray.right),
            tasks: tasks.map(|r| (r.left, r.right)),
        })
    }
}

/// 空闲区间已经扣除托盘和可见控件，左右首选位置按任务列表中心区分。
struct Snapshot {
    layout: Layout,
    at: Instant,
    gaps: Vec<Span>,
}

impl Snapshot {
    /// 每一侧取最靠外的空位；首选侧空间不足时交换，不改变用户偏好。
    fn choose(&self, width: i32, prefer_right: bool) -> Option<i32> {
        let (a, b) = self.layout.tasks.unwrap_or(self.layout.x);
        let center = a + (b - a) / 2;
        let (mut left, mut right) = (None, None);
        for &(start, end) in &self.gaps {
            if end - start < width {
                continue;
            }
            if start + (end - start) / 2 < center {
                left.get_or_insert(start);
            } else {
                right = Some(end - width);
            }
        }
        if prefer_right {
            right.or(left)
        } else {
            left.or(right)
        }
    }
}

thread_local! {
    /// 独立模式不会启动采集；退出界面线程时关闭通道，让后台线程释放 COM。
    static READER: RefCell<Reader> = RefCell::new(Reader::new());
}

/// 界面线程只发非阻塞请求、读取最近一次结果，不等待跨进程的辅助功能调用。
struct Reader {
    requests: SyncSender<Layout>,
    results: Receiver<Snapshot>,
    last: Option<Snapshot>,
}

impl Reader {
    /// 最多排队一次采集；后台线程不可用时仍可安全地显示在任务栏上方。
    fn new() -> Self {
        let (requests, pending) = sync_channel(1);
        let (finished, results) = channel();
        let _ = std::thread::Builder::new()
            .name("taskbar".into())
            .spawn(move || unsafe {
                if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                    return;
                }
                if let Ok(client) = CoCreateInstance::<_, uia::IUIAutomation2>(
                    &uia::CUIAutomation8,
                    None,
                    CLSCTX_INPROC_SERVER,
                ) {
                    let _ = client.SetConnectionTimeout(500);
                    let _ = client.SetTransactionTimeout(800);
                    for layout in pending {
                        let at = Instant::now();
                        let gaps = read_gaps(&client, layout).unwrap_or_default();
                        if finished.send(Snapshot { layout, at, gaps }).is_err() {
                            break;
                        }
                    }
                }
                CoUninitialize();
            });
        Self {
            requests,
            results,
            last: None,
        }
    }

    /// 布局变化立即作废；布局稳定时低频复查无独立窗口的小组件等控件。
    fn find_space(&mut self, layout: Layout, width: i32, right: bool) -> Option<i32> {
        if let Some(snapshot) = self.results.try_iter().last() {
            self.last = Some(snapshot);
        }
        let current = self.last.as_ref().filter(|s| s.layout == layout);
        if current.is_none_or(|s| s.at.elapsed() >= Duration::from_secs(3)) {
            let _ = self.requests.try_send(layout);
        }
        current
            .filter(|s| s.at.elapsed() < Duration::from_secs(5))?
            .choose(width, right)
    }
}

/// 一次批量读取任务栏自身的辅助功能树，不读取其他应用，也不逐个跨进程查属性。
fn read_gaps(client: &uia::IUIAutomation2, layout: Layout) -> windows::core::Result<Vec<Span>> {
    let mut occupied = vec![layout.tray];
    let mut has_button = false;
    unsafe {
        let hwnd = windows::Win32::Foundation::HWND(layout.hwnd as HWND);
        let root = client.ElementFromHandle(hwnd)?;
        let cache = client.CreateCacheRequest()?;
        cache.SetAutomationElementMode(uia::AutomationElementMode_None)?;
        cache.AddProperty(uia::UIA_BoundingRectanglePropertyId)?;
        cache.AddProperty(uia::UIA_ControlTypePropertyId)?;
        cache.AddProperty(uia::UIA_IsOffscreenPropertyId)?;
        let controls = root.FindAllBuildCache(
            uia::TreeScope_Descendants,
            &client.ControlViewCondition()?,
            &cache,
        )?;
        for i in 0..controls.Length()? {
            let element = controls.GetElement(i)?;
            let kind = element.CachedControlType()?;
            // 宿主和分组可覆盖整条任务栏，实际占用以其中可见控件为准。
            if matches!(
                kind,
                uia::UIA_PaneControlTypeId
                    | uia::UIA_GroupControlTypeId
                    | uia::UIA_ListControlTypeId
                    | uia::UIA_ToolBarControlTypeId
                    | uia::UIA_WindowControlTypeId
            ) || element.CachedIsOffscreen()?.as_bool()
            {
                continue;
            }
            let rect = element.CachedBoundingRectangle()?;
            let left = rect.left.max(layout.x.0);
            let right = rect.right.min(layout.x.1);
            if left >= right || rect.bottom <= layout.y.0 || rect.top >= layout.y.1 {
                continue;
            }
            if matches!(
                kind,
                uia::UIA_ButtonControlTypeId | uia::UIA_ListItemControlTypeId
            ) && (right <= layout.tray.0 || left >= layout.tray.1)
            {
                has_button = true;
            }
            occupied.push((left, right));
        }
    }
    // 只取得托盘或空树时不能认定整条任务栏都是空闲的。
    if !has_button {
        return Ok(Vec::new());
    }
    occupied.sort_unstable();
    let mut start = layout.x.0 + GAP;
    let mut gaps = Vec::new();
    for (left, right) in occupied.into_iter().chain([(layout.x.1, layout.x.1)]) {
        if start < left - GAP {
            gaps.push((start, left - GAP));
        }
        start = start.max(right + GAP);
    }
    Ok(gaps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_then_dock_on_nearest_edge() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let snap = |x, y| dock(area, x, y, 96);
        assert_eq!(snap(700, 1031), (630, 996, false));
        assert_eq!(snap(1919, 243), (1872, 191, true));
        assert_eq!(snap(0, 80), (0, 28, true));
        assert_eq!(snap(640, 0), (570, 0, false));
        let other = RECT {
            left: -1920,
            right: 0,
            ..area
        };
        assert_eq!(dock(other, -1, 700, 144), (-72, 622, true));
    }

    #[test]
    fn prefers_free_side_before_falling_back_above() {
        let mut snapshot = Snapshot {
            layout: Layout {
                hwnd: 0,
                x: (0, 1920),
                y: (1032, 1080),
                tray: (1600, 1920),
                tasks: Some((872, 1004)),
            },
            at: Instant::now(),
            gaps: vec![(4, 824), (1097, 1596)],
        };
        assert_eq!(snapshot.choose(216, true), Some(1380));
        assert_eq!(snapshot.choose(216, false), Some(4));
        snapshot.gaps.pop();
        assert_eq!(snapshot.choose(216, true), Some(4));
        snapshot.gaps[0] = (4, 204);
        assert_eq!(snapshot.choose(216, true), None);
    }
}

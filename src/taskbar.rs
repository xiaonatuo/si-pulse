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
    GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowRect,
    GetWindowThreadProcessId, IsWindowVisible, WindowFromPoint, GA_ROOT,
};

const GAP: i32 = 4;
const SNAP: u32 = 12;
type Span = (i32, i32);

/// 主显示器左上角始终是虚拟桌面原点，其他屏幕使用屏幕中心作为持久锚点。
fn primary(bounds: RECT) -> bool {
    bounds.left == 0 && bounds.top == 0
}

/// 从左、上边界算起，负坐标屏幕和正坐标屏幕使用同一中点规则。
fn center(r: RECT) -> POINT {
    POINT {
        x: r.left + (r.right - r.left) / 2,
        y: r.top + (r.bottom - r.top) / 2,
    }
}

/// 只认目标屏幕底部的横向任务栏；自动隐藏后仅剩的边缘不作为落点。
fn bottom_bar(bounds: RECT, bar: RECT) -> Option<RECT> {
    let mid = center(bar);
    if !(bounds.left..bounds.right).contains(&mid.x)
        || !(bounds.top..bounds.bottom).contains(&mid.y)
        || bar.top < bounds.top
        || bar.bottom < bounds.bottom
        || bar.right - bar.left <= bar.bottom - bar.top
    {
        return None;
    }
    Some(RECT {
        left: bar.left.max(bounds.left),
        right: bar.right.min(bounds.right),
        top: bar.top,
        bottom: bounds.bottom,
    })
}

/// 枚举同类任务栏窗口，包含已自动隐藏或暂时被全屏窗口遮挡的任务栏。
fn bar_windows(is_primary: bool) -> impl Iterator<Item = HWND> {
    let class = if is_primary {
        w!("Shell_TrayWnd")
    } else {
        w!("Shell_SecondaryTrayWnd")
    };
    let mut hwnd = null_mut();
    std::iter::from_fn(move || {
        hwnd = unsafe { FindWindowExW(null_mut(), hwnd, class, null()) };
        (!hwnd.is_null()).then_some(hwnd)
    })
}

/// 主副任务栏同属资源管理器。进程号为零会监听所有进程，查询失败时不能使用。
pub fn process_id() -> Option<u32> {
    let hwnd = bar_windows(true).next()?;
    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    (thread != 0 && pid != 0).then_some(pid)
}

/// 菜单选屏只看任务栏窗口归属，不因自动隐藏或全屏遮挡而丢失副屏偏好。
pub fn has_taskbar(position: Position) -> bool {
    let (x, y) = position.coordinates();
    let target = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    let main = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTONEAREST) };
    // 主屏始终保留；多个副屏共用窗口类名，必须核对是否属于目标屏。
    target == main
        || bar_windows(false)
            .any(|hwnd| unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) == target })
}

/// 拖放和定位仍只使用目标屏幕上可见的底部任务栏。
fn find_bar(bounds: RECT) -> Option<(HWND, RECT)> {
    for hwnd in bar_windows(primary(bounds)) {
        if let Some(bar) = visible_rect(hwnd).and_then(|r| bottom_bar(bounds, r)) {
            return Some((hwnd, bar));
        }
    }
    None
}

/// 同一屏幕的边界、可悬浮区域和可见任务栏，用于定位和松手决策。
struct Screen {
    bounds: RECT,
    work: RECT,
    bar: Option<(HWND, RECT)>,
}

impl Screen {
    /// 全屏应用覆盖任务栏时不进入任务栏；自动隐藏的任务栏展开时也要为它留位。
    fn at(point: POINT) -> Option<Self> {
        let info = monitor(point)?;
        let bounds = info.rcMonitor;
        let mut work = info.rcWork;
        let bar = find_bar(bounds).filter(|_| !fullscreen(bounds));
        if let Some((_, rect)) = bar {
            work.bottom = work.bottom.min(rect.top);
        }
        Some(Self { bounds, work, bar })
    }

    /// 只有目标屏的任务栏能遮挡监控条；上移避让后两者仅边缘相接，不算重叠。
    fn bar_overlaps(&self, hwnd: HWND, window: RECT) -> bool {
        self.bar.is_some_and(|(target, bar)| {
            target == hwnd
                && window.left < bar.right
                && window.right > bar.left
                && window.top < bar.bottom
                && window.bottom > bar.top
        })
    }

    /// 预览和松手都按真实指针命中可见任务栏，右、下边界不属于窗口。
    fn hit_bar(&self, at: POINT) -> Option<(RECT, Position)> {
        let (_, bar) = self.bar?;
        if !(bar.left..bar.right).contains(&at.x) || !(bar.top..bar.bottom).contains(&at.y) {
            return None;
        }
        let point = if primary(self.bounds) {
            POINT::default()
        } else {
            center(self.bounds)
        };
        let position = Position::Taskbar {
            right: at.x >= center(bar).x,
            x: point.x,
            y: point.y,
        };
        Some((bar, position))
    }

    /// 菜单请求没有落点，始终返回独立悬浮；拖动则以松手时的命中结果为准。
    fn anchor(&self, window: RECT, released: Option<POINT>) -> Position {
        if let Some((_, position)) = released.and_then(|at| self.hit_bar(at)) {
            return position;
        }
        // 等距时底边优先横排，上方角落仍优先吸附左右侧竖排。
        let work = self.work;
        let p = center(window);
        let edges = [
            (work.bottom - window.bottom, p.x, work.bottom - 1),
            (window.left - work.left, work.left, p.y),
            (work.right - window.right, work.right - 1, p.y),
            (window.top - work.top, p.x, work.top),
        ];
        let (_, x, y) = edges.into_iter().min_by_key(|e| e.0).unwrap();
        Position::Floating { x, y }
    }
}

/// 只查原生窗口，不触发空位采集。消息排队期间前台或遮挡关系可能已经改变。
pub fn foreground_covers_strip(position: Position, foreground: HWND, strip: HWND) -> bool {
    let Position::Taskbar { x, y, .. } = position else {
        return false;
    };
    let Some(window) = visible_rect(strip) else {
        return false;
    };
    let Some((_, bar)) = Screen::at(POINT { x, y })
        .filter(|screen| screen.bar_overlaps(foreground, window))
        .and_then(|screen| screen.bar)
    else {
        return false;
    };
    // 同一次点击可能多次重排，交叠处已露出监控条时不再置顶。任务栏子窗口按根窗口判断。
    let point = center(RECT {
        left: window.left.max(bar.left),
        top: window.top.max(bar.top),
        right: window.right.min(bar.right),
        bottom: window.bottom.min(bar.bottom),
    });
    unsafe {
        GetForegroundWindow() == foreground
            && GetAncestor(WindowFromPoint(point), GA_ROOT) == foreground
    }
}

/// 常规定位直接使用安全位置；仅拖动松手时需要区分等待快照和确认放不下。
pub struct Placement {
    pub point: POINT,
    pub vertical: bool,
    pub pending: bool,
}

impl Placement {
    /// 悬浮、已确认的空位和上移避让都无须等待。
    fn ready((x, y, vertical): (i32, i32, bool)) -> Self {
        Self {
            point: POINT { x, y },
            vertical,
            pending: false,
        }
    }
}

/// 定位和避让只使用保存点所在的屏幕，显示器断开时使用最近的可用屏幕。
pub fn locate(position: Position, dpi: u32) -> Option<Placement> {
    let (x, y) = position.coordinates();
    let screen = Screen::at(POINT { x, y })?;
    let Position::Taskbar { right, .. } = position else {
        return Some(Placement::ready(dock(screen.work, x, y, dpi)));
    };
    let (width, height) = render::size(dpi, false);
    let (hwnd, bar) = screen.bar?;
    let visible_height = bar.bottom - bar.top;
    let mut target = Placement::ready(above(screen.work, width, height, right));
    // 高度不足时直接上移，不请求无法使用的空位快照。
    if height <= visible_height {
        if let Some(layout) = Layout::read(hwnd, bar, primary(screen.bounds)) {
            READER.with_borrow_mut(|reader| {
                let Some(snapshot) = reader.snapshot(layout) else {
                    target.pending = true;
                    return;
                };
                // 有效快照没有空位时保留上移位置，不再等第二份结果。
                if let Some(x) = snapshot.choose(width, right) {
                    target.point = POINT {
                        x,
                        y: bar.top + (visible_height - height) / 2,
                    };
                }
            });
        }
    }
    Some(target)
}

/// 等待期间只查结果通道；收到结果后再按当前屏幕和任务栏布局核对快照。
pub fn snapshot_arrived() -> bool {
    READER.with_borrow_mut(Reader::receive)
}

/// 两侧放不下或布局尚未确认时，贴在目标屏任务栏上方，不覆盖按钮。
fn above(work: RECT, width: i32, height: i32, right: bool) -> (i32, i32, bool) {
    let max_x = (work.right - width).max(work.left);
    let x = if right { max_x - GAP } else { work.left + GAP };
    let y = (work.bottom - height).max(work.top);
    (x.clamp(work.left, max_x), y, false)
}

/// 起拖时的抓取点和窗口不随预览改变，跨屏或切换方向不会累积偏移。
#[derive(Default)]
pub struct DragOrigin {
    pub point: POINT,
    pub window: RECT,
    pub vertical: bool,
}

impl DragOrigin {
    /// 只查询指针所在屏的原生窗口，不在移动路径上查找任务栏空位。
    pub fn preview(&self, at: POINT, dpi: u32) -> (POINT, bool, Position) {
        self.preview_on(Screen::at(at).as_ref(), at, dpi)
    }

    /// 按新尺寸换算原抓取点；临时位置只用于显示和预热，松手时另行决定停靠边。
    fn preview_on(&self, screen: Option<&Screen>, at: POINT, dpi: u32) -> (POINT, bool, Position) {
        let hit = screen.and_then(|s| s.hit_bar(at));
        let vertical = self.vertical && hit.is_none();
        let (width, height) = render::size(dpi, vertical);
        let r = self.window;
        let x = at.x - (self.point.x - r.left) * width / (r.right - r.left).max(1);
        // 入栏后只跟随横坐标，不受任务按钮或空位左右侧的影响。
        if let Some((bar, position)) = hit {
            let x = x.clamp(bar.left, (bar.right - width).max(bar.left));
            let y = bar.top + (bar.bottom - bar.top - height) / 2;
            return (POINT { x, y }, false, position);
        }
        // 离栏立即恢复原方向和工作区吸附；读屏失败时仍按原抓取点跟随。
        let y = at.y - (self.point.y - r.top) * height / (r.bottom - r.top).max(1);
        let (x, y) = screen.map_or((x, y), |s| clamp_drag(s.work, x, y, width, height));
        (POINT { x, y }, vertical, Position::Floating { x, y })
    }
}

/// 拖动时允许停在工作区内部，只有接近边缘才吸附。
fn clamp_drag(work: RECT, x: i32, y: i32, width: i32, height: i32) -> (i32, i32) {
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

/// 落点使用未经窗口钳制的屏幕坐标，强制独立悬浮时才用窗口中心选屏。
pub fn anchor(r: RECT, released: Option<POINT>) -> Position {
    let point = released.unwrap_or_else(|| center(r));
    let Some(screen) = Screen::at(point) else {
        return Position::Floating {
            x: point.x,
            y: point.y,
        };
    };
    screen.anchor(r, released)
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
fn monitor(point: POINT) -> Option<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        let handle = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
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

/// 前台应用覆盖目标屏时让出位置，排除同样铺满屏幕的桌面。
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
    tray: Option<Span>,
    tasks: Option<Span>,
}

impl Layout {
    /// 用句柄和几何位置区分任务栏重建、托盘伸缩和任务按钮增减。
    fn read(hwnd: HWND, bar: RECT, primary: bool) -> Option<Self> {
        let child = |parent, class| unsafe { FindWindowExW(parent, null_mut(), class, null()) };
        // 主屏以原生通知区为界，副屏没有该窗口时由辅助功能树确认时钟。
        let (tray, tasks) = if primary {
            let tray = visible_rect(child(hwnd, w!("TrayNotifyWnd")))?;
            let rebar = child(hwnd, w!("ReBarWindow32"));
            let parent = if rebar.is_null() { hwnd } else { rebar };
            (
                Some((tray.left, tray.right)),
                visible_rect(child(parent, w!("MSTaskSwWClass"))),
            )
        } else {
            let worker = child(hwnd, w!("WorkerW"));
            let tasks = if worker.is_null() {
                None
            } else {
                visible_rect(child(worker, w!("MSTaskListWClass")))
            };
            (None, tasks)
        };
        Some(Self {
            hwnd: hwnd as usize,
            x: (bar.left, bar.right),
            y: (bar.top, bar.bottom),
            tray,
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
    /// 只有任务栏定位或预热才请求采集；退出界面线程时关闭通道，让后台线程释放 COM。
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

    /// 非阻塞地保留最新结果，不因等待定时器到期而重复请求采集。
    fn receive(&mut self) -> bool {
        let Some(snapshot) = self.results.try_iter().last() else {
            return false;
        };
        self.last = Some(snapshot);
        true
    }

    /// 布局变化立即作废；布局稳定时低频复查无独立窗口的小组件等控件。
    fn snapshot(&mut self, layout: Layout) -> Option<&Snapshot> {
        self.receive();
        let current = self.last.as_ref().filter(|s| s.layout == layout);
        if current.is_none_or(|s| s.at.elapsed() >= Duration::from_secs(3)) {
            let _ = self.requests.try_send(layout);
        }
        current.filter(|s| s.at.elapsed() < Duration::from_secs(5))
    }
}

/// 一次批量读取任务栏自身的辅助功能树，不读取其他应用，也不逐个跨进程查属性。
fn read_gaps(client: &uia::IUIAutomation2, layout: Layout) -> windows::core::Result<Vec<Span>> {
    let mut occupied: Vec<_> = layout.tray.into_iter().collect();
    let mut has_button = false;
    let mut has_tray = layout.tray.is_some();
    unsafe {
        let hwnd = windows::Win32::Foundation::HWND(layout.hwnd as HWND);
        let root = client.ElementFromHandle(hwnd)?;
        let cache = client.CreateCacheRequest()?;
        cache.SetAutomationElementMode(uia::AutomationElementMode_None)?;
        cache.AddProperty(uia::UIA_BoundingRectanglePropertyId)?;
        cache.AddProperty(uia::UIA_ControlTypePropertyId)?;
        cache.AddProperty(uia::UIA_IsOffscreenPropertyId)?;
        // 仅副屏需要根据控件类名识别没有独立窗口的时钟。
        if layout.tray.is_none() {
            cache.AddProperty(uia::UIA_ClassNamePropertyId)?;
        }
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
            let button = matches!(
                kind,
                uia::UIA_ButtonControlTypeId | uia::UIA_ListItemControlTypeId
            );
            if let Some((start, end)) = layout.tray {
                has_button |= button && (right <= start || left >= end);
            } else {
                // 副屏的时钟也是按钮，不能仅凭它认定已经取得任务列表。
                let class = element.CachedClassName()?.to_string();
                has_tray |= class == "SystemTray.OmniButton";
                has_button |= button && !class.starts_with("SystemTray.");
            }
            occupied.push((left, right));
        }
    }
    // 托盘、时钟或任务按钮缺失时，不把未经确认的区域当成空位。
    if !has_button || !has_tray {
        return Ok(Vec::new());
    }
    Ok(free_spans(layout.x, occupied))
}

/// 合并重叠的控件区间，在任务栏边缘、按钮和时钟旁都保留间隔。
fn free_spans(bounds: Span, mut occupied: Vec<Span>) -> Vec<Span> {
    occupied.sort_unstable();
    let mut start = bounds.0 + GAP;
    let mut gaps = Vec::new();
    for (left, right) in occupied.into_iter().chain([(bounds.1, bounds.1)]) {
        if start < left - GAP {
            gaps.push((start, left - GAP));
        }
        start = start.max(right + GAP);
    }
    gaps
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造具有底部任务栏的屏幕，不依赖测试机的显示器数量或缩放。
    fn screen(left: i32, top: i32, right: i32, bottom: i32, bar_top: i32) -> Screen {
        let bounds = RECT {
            left,
            top,
            right,
            bottom,
        };
        let bar = RECT {
            top: bar_top,
            ..bounds
        };
        Screen {
            bounds,
            work: RECT {
                bottom: bar_top,
                ..bounds
            },
            bar: Some((null_mut(), bottom_bar(bounds, bar).unwrap())),
        }
    }

    /// 只有实际覆盖监控条的那条任务栏切到前台时才需要恢复层级。
    #[test]
    fn only_the_overlapping_taskbar_can_cover_the_strip() {
        let mut secondary = screen(1920, -1071, 5760, 1089, 1041);
        let mut handles = [0u8; 2];
        let [primary, target] = handles.each_mut().map(|h| std::ptr::from_mut(h).cast());
        secondary.bar.as_mut().unwrap().0 = target;
        let strip = RECT {
            left: 5539,
            top: 1047,
            right: 5679,
            bottom: 1083,
        };
        assert!(secondary.bar_overlaps(target, strip));
        assert!(!secondary.bar_overlaps(primary, strip));
        // 上移避让、相邻屏幕和已隐藏的任务栏都不应触发置顶。
        let above = RECT {
            top: 1005,
            bottom: 1041,
            ..strip
        };
        let adjacent = RECT {
            left: 1780,
            right: 1920,
            ..strip
        };
        assert!(!secondary.bar_overlaps(target, above));
        assert!(!secondary.bar_overlaps(target, adjacent));
        secondary.bar = None;
        assert!(!secondary.bar_overlaps(target, strip));
    }

    /// 窗口已经被限制在工作区内时，只有松手的真实指针坐标决定是否进栏和左右侧。
    #[test]
    fn release_uses_visible_bar_and_full_width_midpoint() {
        for (screen, mid, x, y) in [
            (screen(0, 0, 1920, 1080, 1032), 960, 0, 0),
            (screen(1920, -1071, 5760, 1089, 1041), 3840, 3840, 9),
        ] {
            let bar = screen.bar.unwrap().1;
            let (left, top) = clamp_drag(screen.work, mid - 70, bar.top - 8, 140, 36);
            assert_eq!(top, bar.top - 36);
            let window = RECT {
                left,
                top,
                right: left + 140,
                bottom: top + 36,
            };
            let release = |x, y| screen.anchor(window, Some(POINT { x, y }));
            let floating = Position::Floating {
                x: mid,
                y: bar.top - 1,
            };
            let side = |right| Position::Taskbar { right, x, y };
            assert_eq!(release(mid - 1, bar.top - 1), floating);
            assert_eq!(release(mid - 1, bar.top), side(false));
            assert_eq!(release(mid, bar.top), side(true));
            assert_eq!(release(bar.left, bar.bottom - 1), side(false));
            assert_eq!(release(bar.right - 1, bar.bottom - 1), side(true));
            assert_eq!(release(bar.right, bar.top), floating);
            assert_eq!(release(mid, bar.bottom), floating);
            // 移入后再离开或显式选择悬浮，都横排贴在任务栏上方。
            assert_eq!(release(mid, bar.top - 1), floating);
            assert_eq!(screen.anchor(window, None), floating);
            assert_eq!(dock(screen.work, mid, bar.top - 1, 96), (left, top, false));
        }
    }

    /// 按住跨过任务栏上沿就切换样式，栏内只跟随横坐标，移出后仍按原抓取点拖动。
    #[test]
    fn preview_tracks_the_pointer_before_release() {
        let screen = screen(0, 0, 1920, 1080, 1032);
        let origin = DragOrigin {
            point: POINT { x: 624, y: 416 },
            window: RECT {
                left: 600,
                top: 400,
                right: 740,
                bottom: 436,
            },
            vertical: false,
        };
        let preview = |x, y| {
            let (p, vertical, position) = origin.preview_on(Some(&screen), POINT { x, y }, 96);
            assert!(!vertical);
            (p.x, p.y, position)
        };
        let side = |right| Position::Taskbar { right, x: 0, y: 0 };
        let floating = |x, y| (x, y, Position::Floating { x, y });
        assert_eq!(preview(959, 1032), (935, 1038, side(false)));
        assert_eq!(preview(960, 1079), (936, 1038, side(true)));
        assert_eq!(preview(800, 1031), floating(776, 996));
        assert_eq!(preview(0, 1032), (0, 1038, side(false)));
        assert_eq!(preview(1919, 1040), (1780, 1038, side(true)));
        assert_eq!(preview(624, 416), floating(600, 400));
    }

    /// 跨屏时按新尺寸换算抓取点，竖排进栏转横排，离栏后恢复；无任务栏时保持悬浮。
    #[test]
    fn vertical_preview_scales_across_displays_and_restores() {
        let mut other = screen(-2560, -360, 0, 1080, 1008);
        let origin = DragOrigin {
            point: POINT { x: 24, y: 352 },
            window: RECT {
                left: 0,
                top: 300,
                right: 48,
                bottom: 404,
            },
            vertical: true,
        };
        let at = POINT { x: -1280, y: 1008 };
        let (p, vertical, target) = origin.preview_on(Some(&other), at, 144);
        assert_eq!((p.x, p.y, vertical), (-1385, 1017, false));
        assert_eq!(
            target,
            Position::Taskbar {
                right: true,
                x: -1280,
                y: 360
            }
        );
        let (p, vertical, _) = origin.preview_on(Some(&other), POINT { x: -800, y: 600 }, 144);
        assert_eq!((p.x, p.y, vertical), (-836, 522, true));
        other.bar = None;
        let (_, vertical, target) = origin.preview_on(Some(&other), at, 144);
        assert!(vertical && matches!(target, Position::Floating { .. }));
    }

    /// 四角到相邻两边等距时，只有底边优先于左右侧。
    #[test]
    fn only_bottom_wins_corner_ties() {
        let screen = screen(0, 0, 1920, 1080, 1032);
        let corner = |left, top| {
            let r = RECT {
                left,
                top,
                right: left + 140,
                bottom: top + 36,
            };
            screen.anchor(r, Some(center(r)))
        };
        for (left, x) in [(0, 0), (1780, 1919)] {
            assert_eq!(corner(left, 0), Position::Floating { x, y: 18 });
            assert_eq!(
                corner(left, 996),
                Position::Floating {
                    x: left + 70,
                    y: 1031
                }
            );
        }
    }

    /// 从竖排拖至底边仍可切入任务栏，侧边停靠和强制悬浮不能误进栏。
    #[test]
    fn vertical_drag_is_not_a_taskbar_hit_test() {
        let screen = screen(0, 0, 1920, 1080, 1032);
        let mut r = RECT {
            left: 0,
            top: 400,
            right: 48,
            bottom: 504,
        };
        assert_eq!(
            screen.anchor(r, Some(POINT { x: 2, y: 430 })),
            Position::Floating { x: 0, y: 452 }
        );
        r.top = 928;
        r.bottom = 1032;
        assert_eq!(
            screen.anchor(r, Some(POINT { x: 2, y: 1031 })),
            Position::Floating { x: 24, y: 1031 }
        );
        assert_eq!(
            screen.anchor(r, Some(POINT { x: 2, y: 1032 })),
            Position::Taskbar {
                right: false,
                x: 0,
                y: 0
            }
        );
        assert_eq!(
            screen.anchor(r, None),
            Position::Floating { x: 24, y: 1031 }
        );
    }

    /// 相邻屏、顶部、侧边和自动隐藏后的任务栏均不是当前屏的可见底部任务栏。
    #[test]
    fn only_visible_bottom_bar_on_target_screen_qualifies() {
        let target = screen(1920, -1071, 5760, 1089, 1041);
        let bar = target.bar.unwrap().1;
        for other in [
            RECT {
                left: -1920,
                right: 0,
                ..bar
            },
            RECT {
                top: -1071,
                bottom: -1023,
                ..bar
            },
            RECT {
                top: -1071,
                right: 1968,
                ..bar
            },
            RECT {
                top: 1087,
                bottom: 1135,
                ..bar
            },
        ] {
            assert!(bottom_bar(target.bounds, other).is_none());
        }
    }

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

    /// 等待帧只收结果，不能重复发起查询；已返回的空快照须与尚无数据区分。
    #[test]
    fn waiting_for_a_snapshot_does_not_repeat_the_layout_request() {
        let layout = Layout {
            hwnd: 1,
            x: (0, 1920),
            y: (1032, 1080),
            tray: Some((1600, 1920)),
            tasks: Some((872, 1004)),
        };
        let (requests, pending) = sync_channel(1);
        let (finished, results) = channel();
        let mut reader = Reader {
            requests,
            results,
            last: None,
        };
        assert!(reader.snapshot(layout).is_none());
        assert!(pending.try_recv().unwrap() == layout);
        assert!(!reader.receive());
        assert!(pending.try_recv().is_err());
        finished
            .send(Snapshot {
                layout,
                at: Instant::now(),
                gaps: vec![],
            })
            .unwrap();
        assert!(reader.receive());
        assert_eq!(reader.snapshot(layout).unwrap().choose(140, true), None);
        assert!(pending.try_recv().is_err());
        // 换屏后不能把旧屏的无空位结果套用到新屏。
        let other = Layout { hwnd: 2, ..layout };
        assert!(reader.snapshot(other).is_none());
        assert!(pending.try_recv().unwrap() == other);
    }

    #[test]
    fn prefers_free_side_before_falling_back_above() {
        let mut snapshot = Snapshot {
            layout: Layout {
                hwnd: 0,
                x: (0, 1920),
                y: (1032, 1080),
                tray: Some((1600, 1920)),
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

    /// 副屏没有原生通知区，空位需绕开按钮和时钟，换侧与上移均不得跳到主屏。
    #[test]
    fn secondary_clock_and_buttons_reserve_space() {
        let target = screen(1920, -1071, 5760, 1089, 1041);
        let layout = Layout {
            hwnd: 0,
            x: (1920, 5760),
            y: (1041, 1089),
            tray: None,
            tasks: Some((3686, 3995)),
        };
        let snapshot = Snapshot {
            layout,
            at: Instant::now(),
            gaps: free_spans(layout.x, vec![(5683, 5752), (3686, 3995)]),
        };
        assert_eq!(snapshot.choose(140, false), Some(1924));
        assert_eq!(snapshot.choose(140, true), Some(5539));
        assert_eq!(snapshot.choose(1700, true), Some(1924));
        assert_eq!(snapshot.choose(1800, true), None);
        assert_eq!(above(target.work, 140, 36, true), (5616, 1005, false));
        assert_eq!(above(target.work, 140, 36, false), (1924, 1005, false));
    }
}

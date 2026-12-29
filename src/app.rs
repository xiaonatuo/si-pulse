use crate::{
    config,
    metrics::Sampler,
    model::{Metric, Position, Sample, Settings},
    render::{self, BarFrame, Icon},
    shell::{self, Action},
    taskbar,
};
use std::{
    cell::{Cell, RefCell},
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST},
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{
            Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
            HiDpi::*,
            Input::{Ime::ImmDisableIME, KeyboardAndMouse::*},
            WindowsAndMessaging::*,
        },
    },
};

const CLASS: PCWSTR = w!("SiPulse.Strip");
const RESTORE: u32 = WM_APP + 21;
const CHECK_PANEL: u32 = WM_APP + 22;
const CHECK_TASKBAR: u32 = WM_APP + 23;
const TICK: usize = 1;
const PANEL_TIMER: usize = 2;
const PRESS_TIMER: usize = 3;
const MOTION_TIMER: usize = 4;
const SNAPSHOT_WAIT: Duration = Duration::from_millis(300);
const INTERVAL: Duration = Duration::from_secs(1);
const FIRST_CPU: Duration = Duration::from_millis(200);

thread_local! {
    // 所有窗口操作都在消息线程内完成，模态菜单重入时不重复借用状态。
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    // 进程外事件回到注册线程，只取监听句柄和投递目标，不借用应用状态。
    static TASKBAR_HOOK: Cell<Option<(HWINEVENTHOOK, HWND)>> = const { Cell::new(None) };
}

/// 任务栏切到前台后还会提升层级。只在桌面窗口重排时投递当时的前台窗口。
unsafe extern "system" fn desktop_reordered(
    hook: HWINEVENTHOOK,
    _: u32,
    hwnd: HWND,
    object: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    if object != OBJID_CLIENT || hwnd != GetDesktopWindow() {
        return;
    }
    if let Some((_, bar)) = TASKBAR_HOOK.get() {
        let foreground = GetForegroundWindow();
        PostMessageW(bar, CHECK_TASKBAR, hook as WPARAM, foreground as LPARAM);
    }
}

/// 任务栏重建和退出都在原注册线程注销，已投递的旧事件由消息处理器丢弃。
fn unhook_taskbar() {
    if let Some((hook, _)) = TASKBAR_HOOK.take() {
        unsafe { UnhookWinEvent(hook) };
    }
}

/// 报错只在需要用户处理时弹出，定时器错误不反复打断用户。
pub fn report(message: &str) {
    let msg: Vec<u16> = message.encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(
            null_mut(),
            msg.as_ptr(),
            w!("SiPulse"),
            MB_OK | MB_ICONWARNING,
        )
    };
}

fn rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r) };
    r
}

/// 无法读取屏幕坐标时不使用默认原点拖动窗口。
fn cursor() -> Option<POINT> {
    let mut point = POINT::default();
    (unsafe { GetCursorPos(&mut point) } != 0).then_some(point)
}

/// 鼠标消息的两个坐标都是有符号的 16 位值，副屏可以在主屏左侧或上方。
fn unpack_point(packed: u32) -> POINT {
    POINT {
        x: packed as i16 as i32,
        y: (packed >> 16) as i16 as i32,
    }
}

/// 取消息产生时的屏幕位置，不用已经移动过的窗口换算客户区坐标。
fn message_point() -> POINT {
    unpack_point(unsafe { GetMessagePos() })
}

/// GetAsyncKeyState 读取物理按键，交换左右键后主键是物理右键。
fn primary_down() -> bool {
    unsafe {
        let key = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
            VK_RBUTTON
        } else {
            VK_LBUTTON
        };
        GetAsyncKeyState(key.into()) < 0
    }
}

/// 两种显示模式都使用保存点所在显示器的缩放，掉屏时与布局一起回退到最近屏幕。
fn dpi_for(position: Position) -> u32 {
    let (x, y) = position.coordinates();
    dpi_at(POINT { x, y })
}

/// 拖动时按指针选屏，不能用尚未跨屏的窗口矩形判断缩放。
fn dpi_at(point: POINT) -> u32 {
    let mut dx = 0;
    let mut dy = 0;
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) < 0 {
            dx = GetDpiForSystem();
        }
    }
    dx.clamp(96, 480)
}

/// 原地置顶不激活窗口，只有常规显示路径可以附加显示标志。
fn raise(hwnd: HWND, flags: SET_WINDOW_POS_FLAGS) {
    unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | flags,
        );
    }
}

/// 显示和刷新本身不激活窗口，只有确认单击后才单独给榜单焦点。
fn show(hwnd: HWND, visible: bool) {
    unsafe {
        if visible {
            raise(hwnd, SWP_SHOWWINDOW);
        } else if IsWindowVisible(hwnd) != 0 {
            ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// 榜单没有子控件，必须同时是前台窗口和本线程的键盘焦点窗口。
fn panel_focused(hwnd: HWND) -> bool {
    unsafe { GetForegroundWindow() == hwnd && GetFocus() == hwnd }
}

/// 仅在原生单击收尾且已释放应用状态借用后调用，切换指标时不重复激活。
fn focus_panel(hwnd: HWND) {
    unsafe {
        if GetForegroundWindow() != hwnd {
            SetForegroundWindow(hwnd);
        }
        // 系统可能拒绝切换前台，不能再用 SetFocus 强行激活。
        if GetForegroundWindow() == hwnd && GetFocus() != hwnd {
            SetFocus(hwnd);
        }
        // 未能获焦的窗口收不到失焦通知，交给主循环一并收起。
        if !panel_focused(hwnd) {
            PostMessageW(hwnd, CHECK_PANEL, 0, 0);
        }
    }
}

/// 从按下到释放共用一次捕获，拖动越过阈值后不再还原为单击。
struct Press {
    origin: taskbar::DragOrigin,
    target: Option<Metric>,
    // 越过系统阈值后才有预览；回到起点也不再判为单击。
    preview: Option<Position>,
    waiting_up: bool,
}

impl Press {
    /// 只有原生松键命中按下时的同一指标才算单击；轮询兜底不提供命中目标。
    fn clicked(&self, released: Option<Metric>) -> Option<Metric> {
        self.target
            .filter(|&metric| self.preview.is_none() && released == Some(metric))
    }

    /// 未拖动时给原生松键消息留一轮时间，避免异步键态先变化而吞掉单击。
    fn release_due(&mut self, down: bool) -> bool {
        if self.waiting_up {
            return true;
        }
        if down {
            return false;
        }
        self.waiting_up = true;
        self.preview.is_some()
    }
}

/// 松手后先等目标任务栏的快照，再向固定终点滑动。菜单期间不保留旧时钟。
enum Motion {
    Waiting(Instant),
    Sliding(Slide),
    Paused,
}

/// 只移动已绘制的横排窗口，横纵坐标共用同一条缓出曲线。
struct Slide {
    from: POINT,
    to: POINT,
    start: Instant,
    duration: Duration,
}

impl Slide {
    /// 按移动较远的一轴把时长限制在 120～220 毫秒，原地松手不启动定时器。
    fn new(from: POINT, to: POINT, start: Instant) -> Option<Self> {
        let distance = from.x.abs_diff(to.x).max(from.y.abs_diff(to.y));
        if distance == 0 {
            return None;
        }
        Some(Self {
            from,
            to,
            start,
            duration: Duration::from_millis(120 + u64::from(distance.min(800) / 8)),
        })
    }

    /// 用实际经过时间做三次缓出；消息延迟时直接追上进度，末帧精确落在终点。
    fn frame(&self, now: Instant) -> (POINT, bool) {
        let elapsed = now.saturating_duration_since(self.start);
        if elapsed >= self.duration {
            return (self.to, true);
        }
        let remaining = 1.0 - elapsed.as_secs_f64() / self.duration.as_secs_f64();
        let weight = remaining * remaining * remaining;
        let axis = |from: i32, to: i32| {
            (f64::from(to) + (f64::from(from) - f64::from(to)) * weight).round() as i32
        };
        let point = POINT {
            x: axis(self.from.x, self.to.x),
            y: axis(self.from.y, self.to.y),
        };
        (point, false)
    }
}

/// 榜单独占进程采样、排行和刷新时间，收起时一起释放。
struct Panel {
    metric: Metric,
    sampler: Sampler,
    sample: Sample,
    next_sample: Instant,
    // 整机定时器只在锚点、缩放或主题变化时重绘榜单，换榜或新采样时清空。
    drawn: Option<([i32; 4], u32, render::Palette)>,
}

impl Panel {
    /// 切换指标复用当前快照；首次请求 CPU 可提前刷新，重复单击不能推迟原定时间。
    fn select(&mut self, metric: Metric, now: Instant) {
        if self.metric != metric {
            self.metric = metric;
            self.drawn = None;
        }
        if metric == Metric::Cpu && self.sample.cpu_rows.is_empty() {
            self.next_sample = self.next_sample.min(now + FIRST_CPU);
        }
    }
}

/// 监控条定时采集整机数据，通知区图标不随监控条显隐销毁。
struct App {
    bar: HWND,
    popup: HWND,
    dpi: u32,
    vertical: bool,
    tray: Icon,
    tray_registered: bool,
    taskbar_created: u32,
    settings: Settings,
    sampler: Sampler,
    sample: Sample,
    last_bar: Option<BarFrame>,
    panel: Option<Panel>,
    press: Option<Press>,
    motion: Option<Motion>,
    menu_open: bool,
}

impl App {
    /// 自启时 Explorer 可能尚未完成初始化，未注册成功时由定时器继续添加。
    fn register_tray(&mut self) {
        self.tray_registered = shell::add_icon(self.bar, self.tray.0);
        // 托盘重试时复用已有监听；无法取得任务栏进程或注册失败时仍由秒级布局维护。
        if TASKBAR_HOOK.get().is_some() {
            return;
        }
        let Some(pid) = taskbar::process_id() else {
            return;
        };
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_REORDER,
                EVENT_OBJECT_REORDER,
                null_mut(),
                Some(desktop_reordered),
                pid,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if !hook.is_null() {
            TASKBAR_HOOK.set(Some((hook, self.bar)));
        }
    }

    /// 只恢复可见监控条的层级，不改变榜单焦点，也不干预菜单、拾色和拖动动画。
    fn check_taskbar(&self, hook: HWINEVENTHOOK, foreground: HWND) {
        if TASKBAR_HOOK.get() != Some((hook, self.bar))
            || !self.settings.visible
            || self.menu_open
            || self.press.is_some()
            || self.motion.is_some()
        {
            return;
        }
        if taskbar::foreground_covers_strip(self.settings.position, foreground, self.bar) {
            raise(self.bar, 0);
        }
    }

    /// 初次打开只取一次快照，内存可立即显示，CPU 在等待提示期间积累差分。
    fn open_panel(&mut self, metric: Metric) {
        let panel = self.panel.get_or_insert_with(|| {
            let mut sampler = Sampler::for_panel();
            let sample = sampler.sample();
            Panel {
                metric,
                sampler,
                sample,
                next_sample: Instant::now() + INTERVAL,
                drawn: None,
            }
        });
        panel.select(metric, Instant::now());
        self.repaint();
        self.arm_panel_timer();
    }

    /// 按剩余时间重设同一个定时器；向上取整，避免不足一毫秒时提前触发。
    fn arm_panel_timer(&mut self) {
        let Some(panel) = &self.panel else { return };
        let delay = panel.next_sample.saturating_duration_since(Instant::now());
        // 定时器创建失败时不能留下永远不更新的榜单。
        if unsafe { SetTimer(self.bar, PANEL_TIMER, delay.as_millis() as u32 + 1, None) } == 0 {
            self.dismiss();
        }
    }

    /// 旧定时器消息可能在关闭后甚至下次打开后抵达，不能提前消费新的采样窗口。
    fn tick_panel(&mut self) {
        let Some(panel) = &mut self.panel else { return };
        if !panel_focused(self.popup) || unsafe { IsWindowVisible(self.popup) } == 0 {
            self.dismiss();
            return;
        }
        let now = Instant::now();
        if now >= panel.next_sample {
            panel.next_sample = now + INTERVAL;
            panel.sample = panel.sampler.sample();
            panel.drawn = None;
            self.paint_panel(render::palette(config::light_taskbar()));
        }
        self.arm_panel_timer();
    }

    /// 先丢弃榜单状态再隐藏窗口，拖动时可在新位置一并清除选中标记。
    fn hide_panel(&mut self) -> bool {
        if self.panel.take().is_none() {
            return false;
        }
        unsafe { KillTimer(self.bar, PANEL_TIMER) };
        show(self.popup, false);
        true
    }

    /// 任务栏可能已经自动隐藏，清除选中标记不能让监控条重新出现。
    fn dismiss(&mut self) {
        if self.hide_panel() && unsafe { IsWindowVisible(self.bar) } != 0 {
            self.repaint();
        }
    }

    /// 手动隐藏时停掉整机采集。图标丢失期间临时保留监控条，避免没有恢复入口。
    fn tick(&mut self) {
        if !self.tray_registered {
            self.register_tray();
        }
        if self.settings.visible || !self.tray_registered {
            self.sample = self.sampler.sample();
        }
        self.layout();
    }

    /// 字体、工作区等系统设置不完全体现在读数和颜色中，恢复窗口时也强制重绘。
    fn refresh_layout(&mut self) {
        // 显示器、工作区或任务栏重建后，旧终点和等待中的布局都不再适用。
        self.stop_motion();
        self.last_bar = None;
        if let Some(panel) = &mut self.panel {
            panel.drawn = None;
        }
        // 屏幕或缩放变化时即使鼠标未动，也按新工作区和指针位置重算预览。
        if self
            .press
            .as_ref()
            .is_some_and(|press| press.preview.is_some())
        {
            if let Some(at) = cursor() {
                self.drag_to(at, false);
                return;
            }
        }
        self.layout();
    }

    /// 拖动预览只覆盖本次显示的位置偏好，取消捕获后自动恢复原设置。
    fn display_position(&self) -> Position {
        self.press
            .as_ref()
            .and_then(|press| press.preview)
            .unwrap_or(self.settings.position)
    }

    /// 继续每秒定位和维护置顶，不能因为数字未变就跳过空位更新。
    fn layout(&mut self) {
        if self.press.is_some() || self.menu_open {
            // 拖动或菜单打开时只在原位刷新可见的监控条，不重新定位。
            if unsafe { IsWindowVisible(self.bar) } != 0 {
                // 长按或菜单打开期间按原有秒级节奏更新目标任务栏快照，不采用避让位置。
                let position = self.display_position();
                if matches!(position, Position::Taskbar { .. }) {
                    let _ = taskbar::locate(position, self.dpi);
                }
                self.repaint();
            }
            return;
        }
        if !self.settings.visible && self.tray_registered {
            self.stop_motion();
            self.last_bar = None;
            show(self.bar, false);
            self.dismiss();
            return;
        }
        // 秒级采样仍在原位刷新，不抢先定位，也不提前取走等待中的快照。
        if self.motion.is_some() {
            self.repaint();
            return;
        }
        let dpi = dpi_for(self.settings.position);
        self.dpi = dpi;
        let Some(target) = taskbar::locate(self.settings.position, dpi) else {
            self.last_bar = None;
            show(self.bar, false);
            // 任务栏自动隐藏不代表榜单失焦，仍按监控条最后的位置刷新榜单。
            if self.panel.is_some() && panel_focused(self.popup) {
                self.paint_panel(render::palette(config::light_taskbar()));
            } else {
                self.dismiss();
            }
            return;
        };
        self.vertical = target.vertical;
        self.paint(target.point);
    }

    /// 每帧只读取一次系统主题，确保监控条和已经打开的榜单同步刷新。
    fn paint(&mut self, point: POINT) {
        let colors = render::palette(config::light_taskbar());
        let settings = Settings {
            position: self.display_position(),
            ..self.settings
        };
        let frame = BarFrame::new(
            point,
            self.dpi,
            self.vertical,
            colors.bar_style(&settings),
            &self.sample,
            self.panel.as_ref().map(|panel| panel.metric),
        );
        // 只有上次提交成功、仍可见且未被直接移动的同一画面才能复用。
        let unchanged = self.last_bar.as_ref() == Some(&frame)
            && unsafe { IsWindowVisible(self.bar) } != 0
            && frame.matches_rect(rect(self.bar));
        let ok = unchanged || render::bar(self.bar, &frame);
        self.last_bar = ok.then_some(frame);
        // 菜单和颜色选择器运行期间只更新分层图像，不把监控条提到它们上方。
        if self.menu_open {
            return;
        }
        show(self.bar, ok);
        if ok {
            self.paint_panel(colors);
        } else {
            self.dismiss();
        }
    }

    /// 隐藏监控条不会清空窗口矩形，榜单可沿用同一锚点和当前主题独立重绘。
    fn paint_panel(&mut self, colors: render::Palette) {
        let Some(panel) = &mut self.panel else { return };
        let anchor = rect(self.bar);
        let layout = (
            [anchor.left, anchor.top, anchor.right, anchor.bottom],
            self.dpi,
            colors,
        );
        if panel.drawn != Some(layout) {
            if !render::panel(
                self.popup,
                anchor,
                self.dpi,
                &panel.sample,
                panel.metric,
                colors,
            ) {
                self.dismiss();
                return;
            }
            panel.drawn = Some(layout);
        }
        show(self.popup, true);
        // 显示失败的窗口无法获得焦点，不能留到下次定时器自行弹出。
        if unsafe { IsWindowVisible(self.popup) } == 0 {
            self.dismiss();
        }
    }

    /// 原地更新监控条，不改变拖动中的位置和方向。
    fn repaint(&mut self) {
        let r = rect(self.bar);
        self.paint(POINT {
            x: r.left,
            y: r.top,
        });
    }

    /// 非前台窗口的鼠标捕获可能收不到窗口外消息，仅在按住期间补查。
    fn start_press(&mut self, target: Option<Metric>) {
        let point = message_point();
        // 定时器创建失败时不进入可能无法退出的按住状态。
        if unsafe { SetTimer(self.bar, PRESS_TIMER, 16, None) } == 0 {
            return;
        }
        // 直接接管正在经过的窗口，不先把它移到旧终点。
        self.stop_motion();
        self.press = Some(Press {
            origin: taskbar::DragOrigin {
                point,
                window: rect(self.bar),
                vertical: self.vertical,
            },
            target,
            preview: None,
            waiting_up: false,
        });
        unsafe { SetCapture(self.bar) };
    }

    /// 首次观察到拖动松键时，最后一次移动和落点共用同一次取样，不推断单击目标。
    fn poll_press(&mut self) {
        let down = primary_down();
        let at = cursor();
        if let Some(point) = at {
            self.drag_to(point, false);
        }
        if self
            .press
            .as_mut()
            .is_some_and(|press| press.release_due(down))
        {
            self.end_press(None, at);
        }
    }

    /// 使用系统的拖动阈值；越过一次后即使鼠标回到原点也不会触发单击。
    fn drag_to(&mut self, at: POINT, native_release: bool) {
        let Some(press) = &mut self.press else { return };
        // 等待原生松键期间忽略后续移动，但仍须用原生落点判断是否越过阈值。
        if press.waiting_up && !native_release {
            return;
        }
        // 未越过阈值时保留榜单和原样式，不因指针碰到任务栏边界就开始拖动。
        if press.preview.is_none() {
            let start = press.origin.point;
            if (at.x - start.x).abs() < unsafe { GetSystemMetricsForDpi(SM_CXDRAG, self.dpi) }
                && (at.y - start.y).abs() < unsafe { GetSystemMetricsForDpi(SM_CYDRAG, self.dpi) }
            {
                return;
            }
        }
        let dpi = dpi_at(at);
        let (point, vertical, position) = press.origin.preview(at, dpi);
        let previous = press.preview.replace(position);
        let old = previous.unwrap_or(self.settings.position);
        let in_bar = matches!(position, Position::Taskbar { .. });
        let switched = in_bar != matches!(old, Position::Taskbar { .. });
        // 只在入栏或换屏时预热快照，同一任务栏内跨过中点也无需重新查询。
        if in_bar && (previous.is_none() || switched || old.coordinates() != position.coordinates())
        {
            let _ = taskbar::locate(position, dpi);
        }
        let deselect = previous.is_none() && self.hide_panel();
        // 样式、方向或缩放变化时在目标位置一次提交新画面，平移复用现有分层图像。
        if deselect
            || switched
            || self.vertical != vertical
            || self.dpi != dpi
            || self.last_bar.is_none()
        {
            self.dpi = dpi;
            self.vertical = vertical;
            self.paint(point);
            return;
        }
        self.move_bar(point);
    }

    /// 拖动和滑动共用纯平移，像素坐标未变时不重复提交或提升窗口。
    fn move_bar(&self, point: POINT) {
        let current = rect(self.bar);
        if current.left == point.x && current.top == point.y {
            return;
        }
        unsafe {
            SetWindowPos(
                self.bar,
                HWND_TOPMOST,
                point.x,
                point.y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE,
            );
        }
    }

    /// 匹配不到有效快照时保留松手位置，超时才采用常规定位的上移避让点。
    fn plan_motion(&self, deadline: Instant) -> Option<Motion> {
        let target = taskbar::locate(self.settings.position, self.dpi)?;
        let now = Instant::now();
        if target.pending && now < deadline {
            return Some(Motion::Waiting(deadline));
        }
        let window = rect(self.bar);
        let from = POINT {
            x: window.left,
            y: window.top,
        };
        Slide::new(from, target.point, now).map(Motion::Sliding)
    }

    /// 仅在有等待或滑动时开定时器；创建失败时让随后的常规布局直接完成定位。
    fn start_motion(&mut self) {
        let Some(motion) = self.plan_motion(Instant::now() + SNAPSHOT_WAIT) else {
            return;
        };
        if unsafe { SetTimer(self.bar, MOTION_TIMER, 16, None) } != 0 {
            self.motion = Some(motion);
        }
    }

    /// 先清状态再停表，迟到的定时器消息不能恢复已取消的滑动。
    fn stop_motion(&mut self) -> bool {
        if self.motion.take().is_none() {
            return false;
        }
        unsafe { KillTimer(self.bar, MOTION_TIMER) };
        true
    }

    /// 等待期间只轮询结果通道，滑动期间不再探测任务栏或重绘分层图像。
    fn tick_motion(&mut self) {
        match &self.motion {
            Some(Motion::Waiting(deadline)) => {
                if Instant::now() < *deadline && !taskbar::snapshot_arrived() {
                    return;
                }
                // 其他屏幕返回的快照不能延长本次等待。
                if let Some(next) = self.plan_motion(*deadline) {
                    self.motion = Some(next);
                } else {
                    self.stop_motion();
                    self.layout();
                }
            }
            Some(Motion::Sliding(slide)) => {
                let (point, done) = slide.frame(Instant::now());
                self.move_bar(point);
                if done {
                    self.stop_motion();
                }
            }
            Some(Motion::Paused) | None => {}
        }
    }

    /// 先取走按下状态，避免迟到的松键或捕获变化重复收尾。
    fn take_press(&mut self) -> Option<Press> {
        let press = self.press.take()?;
        unsafe {
            KillTimer(self.bar, PRESS_TIMER);
            // 捕获可能已经转交其他窗口，不能释放新所有者的捕获。
            if GetCapture() == self.bar {
                ReleaseCapture();
            }
        }
        Some(press)
    }

    /// 原生松键与轮询共用拖动收尾，只有有效单击才返回要激活的榜单窗口。
    fn end_press(&mut self, released: Option<Metric>, at: Option<POINT>) -> Option<HWND> {
        let press = self.take_press()?;
        if let Some(metric) = press.clicked(released) {
            self.open_panel(metric);
            return self.panel.as_ref().map(|_| self.popup);
        }
        // 拖动使用收尾时的真实屏幕位置，跨指标松键或漏收单击不改变选择。
        if press.preview.is_some() {
            // 轮询读不到落点时恢复原偏好，不能误当作菜单的强制悬浮操作。
            if at.is_some() {
                self.settle(at);
            } else {
                self.layout();
            }
        }
        None
    }

    /// 拖动按真实落点选择任务栏或悬浮；菜单强制独立悬浮时不传落点。
    fn settle(&mut self, released: Option<POINT>) {
        let mut settings = self.settings;
        settings.position = taskbar::anchor(rect(self.bar), released);
        // 只有真实落点命中任务栏才滑动；先保存偏好，避免写盘时间吃掉动画。
        if matches!(settings.position, Position::Taskbar { .. }) {
            self.settings = settings;
            self.save();
            self.start_motion();
            self.layout();
        } else {
            self.apply(settings);
        }
    }

    fn apply(&mut self, settings: Settings) {
        let restored = settings.visible && !self.settings.visible;
        self.settings = settings;
        if restored {
            // 隐藏期间停止采样，恢复后重新建立差分基线。
            self.sampler = Sampler::default();
            self.sample = self.sampler.sample();
        }
        self.layout();
        self.save();
    }

    /// 只写入用户选择的偏好，等待、滑动和自动换侧均不另存坐标。
    fn save(&self) {
        if let Err(error) = config::save(&self.settings) {
            report(&error);
        }
    }

    fn restore(&mut self) {
        if !self.settings.visible {
            self.apply(Settings {
                visible: true,
                ..self.settings
            });
        } else {
            self.refresh_layout();
        }
    }

    /// 退出原生菜单和颜色选择器的消息循环后再应用结果。
    fn finish_menu(&mut self, result: Result<Action, String>) {
        self.menu_open = false;
        // 未改变位置和显隐时从当前位置重新选空位，不补走菜单打开期间的时间。
        let resume = self.motion.take().is_some()
            && match &result {
                Ok(Action::None) | Err(_) => true,
                Ok(Action::Apply(settings)) => {
                    settings.position == self.settings.position
                        && settings.visible == self.settings.visible
                }
                Ok(Action::Float | Action::Exit) => false,
            };
        if resume {
            self.start_motion();
        }
        match result {
            Ok(Action::None) => self.layout(),
            Ok(Action::Exit) => unsafe { PostQuitMessage(0) },
            Ok(Action::Apply(settings)) => self.apply(settings),
            Ok(Action::Float) => self.settle(None),
            Err(error) => report(&error),
        }
    }

    /// 按下与松开都按消息中的客户区坐标判断指标。
    fn hit(&self, lp: LPARAM) -> Option<Metric> {
        let at = unpack_point(lp as u32);
        render::hit(at.x, at.y, self.dpi, self.vertical)
    }

    /// 只截获监控条自己的消息。窗口移动和菜单内部产生的同步消息交给系统。
    fn dispatch(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_TIMER if wp == TICK => self.tick(),
            WM_TIMER if wp == PANEL_TIMER => self.tick_panel(),
            WM_TIMER if wp == PRESS_TIMER => self.poll_press(),
            WM_TIMER if wp == MOTION_TIMER => self.tick_motion(),
            WM_MOUSEMOVE if self.press.is_some() => self.drag_to(message_point(), false),
            WM_LBUTTONDOWN if !self.menu_open => self.start_press(self.hit(lp)),
            WM_CAPTURECHANGED | WM_CANCELMODE if self.take_press().is_some() => self.layout(),
            shell::TRAY_MESSAGE if !self.menu_open && lp as u32 == WM_LBUTTONDBLCLK => {
                self.restore()
            }
            RESTORE => self.restore(),
            CHECK_TASKBAR => self.check_taskbar(wp as HWINEVENTHOOK, lp as HWND),
            WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE | WM_THEMECHANGED
            | WM_FONTCHANGE => self.refresh_layout(),
            m if m != 0 && m == self.taskbar_created => {
                unhook_taskbar();
                self.register_tray();
                self.refresh_layout();
            }
            _ => return None,
        }
        Some(0)
    }
}

/// 监控条和通知区共用菜单入口，模态消息循环期间允许采样定时器重入。
unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as LRESULT,
        WM_CLOSE | WM_DESTROY => {
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    let handled = APP.with(|cell| {
        let mut state = cell.try_borrow_mut().ok()?;
        let app = state.as_mut()?;
        if msg == WM_LBUTTONUP {
            // 先按原生消息落点结束捕获，再释放借用，避免激活榜单时同步重入。
            let at = message_point();
            let released = app.hit(lp);
            app.drag_to(at, true);
            let popup = app.end_press(released, Some(at));
            drop(state);
            if let Some(hwnd) = popup {
                focus_panel(hwnd);
            }
            return Some(0);
        }
        let open_menu = msg == WM_RBUTTONUP
            || (msg == shell::TRAY_MESSAGE && matches!(lp as u32, WM_RBUTTONUP | WM_CONTEXTMENU));
        if !open_menu {
            return app.dispatch(msg, wp, lp);
        }
        // 拖动中或已有菜单时忽略两个入口的重复请求。
        if app.press.is_some() || app.menu_open {
            return Some(0);
        }
        app.menu_open = true;
        // 模态消息循环中保持原地刷新，位置或显示环境改变时可直接丢弃暂停标记。
        if app.stop_motion() {
            app.motion = Some(Motion::Paused);
        }
        app.dismiss();
        let settings = app.settings;
        // 不让可变借用跨越 TrackPopupMenu 和 ChooseColorW。
        drop(state);
        let result = shell::menu(hwnd, &settings);
        cell.try_borrow_mut().ok()?.as_mut()?.finish_menu(result);
        Some(0)
    });
    handled.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
}

/// 榜单失焦可能由同步窗口调用触发，只投递消息，不在窗口过程中借用应用状态。
unsafe extern "system" fn panel_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if matches!(msg, WM_KILLFOCUS | WM_CLOSE)
        || (msg == WM_ACTIVATE && wp & 0xffff == WA_INACTIVE as WPARAM)
    {
        PostMessageW(hwnd, CHECK_PANEL, msg as WPARAM, 0);
        // Alt+F4 只收起榜单，不销毁可复用的窗口或退出监控程序。
        if msg == WM_CLOSE {
            return 0;
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// 监控条不激活；榜单独立接收鼠标和键盘焦点，不穿透到下方应用。
fn create_window(panel: bool) -> Result<HWND, String> {
    unsafe {
        let class = WNDCLASSW {
            hInstance: GetModuleHandleW(null()),
            lpfnWndProc: if panel {
                Some(panel_proc)
            } else {
                Some(window_proc)
            },
            lpszClassName: if panel { w!("SiPulse.Ranking") } else { CLASS },
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(format!("注册窗口失败：{}", std::io::Error::last_os_error()));
        }
        let flags = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        let hwnd = CreateWindowExW(
            flags | if panel { 0 } else { WS_EX_NOACTIVATE },
            class.lpszClassName,
            if panel {
                w!("SiPulse - 进程占用排行")
            } else {
                w!("SiPulse")
            },
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            class.hInstance,
            null(),
        );
        if hwnd.is_null() {
            return Err(format!("创建窗口失败：{}", std::io::Error::last_os_error()));
        }
        Ok(hwnd)
    }
}

/// 以当前登录会话为界保证单实例。再次启动可以找回已隐藏的监控条。
pub fn run() -> Result<(), String> {
    unsafe {
        let mutex = CreateMutexW(null(), 0, w!("Local\\SiPulse.SingleInstance"));
        if mutex.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let hwnd = FindWindowW(CLASS, null());
            if !hwnd.is_null() {
                PostMessageW(hwnd, RESTORE, 0, 0);
            }
            CloseHandle(mutex);
            return Ok(());
        }
        // 界面无需自由文本输入，颜色对话框只需数字。仅禁用当前界面线程的输入法，
        // 减少榜单获焦后保留的内存；禁用失败也继续启动。
        ImmDisableIME(0);
        let bar = create_window(false)?;
        let popup = create_window(true)?;
        let settings = config::load();
        let dpi = dpi_for(settings.position);
        let mut app = App {
            bar,
            popup,
            dpi,
            vertical: false,
            settings,
            tray: Icon::load(GetSystemMetrics(SM_CXSMICON))?,
            tray_registered: false,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            sampler: Sampler::default(),
            sample: Sample::default(),
            last_bar: None,
            panel: None,
            press: None,
            motion: None,
            menu_open: false,
        };
        if SetTimer(bar, TICK, INTERVAL.as_millis() as u32, None) == 0 {
            return Err("无法启动采样定时器".into());
        }
        app.tick();
        APP.with(|cell| cell.replace(Some(app)));
        let mut message = MSG::default();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            if message.hwnd == popup && message.message == CHECK_PANEL {
                // 旧的失焦消息不能关闭已经重新获得焦点的榜单；主动关闭不受此限制。
                if message.wParam == WM_CLOSE as WPARAM || !panel_focused(popup) {
                    APP.with(|cell| {
                        if let Some(app) = cell.borrow_mut().as_mut() {
                            app.dismiss();
                        }
                    });
                }
                continue;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        unhook_taskbar();
        KillTimer(bar, TICK);
        KillTimer(bar, PANEL_TIMER);
        KillTimer(bar, PRESS_TIMER);
        KillTimer(bar, MOTION_TIMER);
        shell::remove_icon(bar);
        APP.with(|cell| cell.take());
        DestroyWindow(popup);
        DestroyWindow(bar);
        CloseHandle(mutex);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 原地松手不启动动画；近距离移动较快，跨大半个屏幕时仍在限定时间内完成。
    #[test]
    fn slide_duration_is_bounded_and_zero_distance_skips_motion() {
        let start = Instant::now();
        let from = POINT { x: -1900, y: 1047 };
        assert!(Slide::new(from, from, start).is_none());
        let near = Slide::new(from, POINT { x: -1899, ..from }, start).unwrap();
        let far = Slide::new(from, POINT { x: -4, ..from }, start).unwrap();
        assert_eq!(near.duration, Duration::from_millis(120));
        assert_eq!(far.duration, Duration::from_millis(220));
    }

    /// 左右移动和上移避让使用相同进度；延迟的定时器必须精确停在终点。
    #[test]
    fn slide_eases_out_without_overshooting() {
        let start = Instant::now();
        let a = POINT { x: -980, y: 1047 };
        let b = POINT { x: -180, y: 1007 };
        for (from, to) in [(a, b), (b, a)] {
            let slide = Slide::new(from, to, start).unwrap();
            let mut last = from;
            for part in 0..=8 {
                let (p, done) = slide.frame(start + slide.duration * part / 8);
                assert_eq!(done, part == 8);
                for (pos, prev, end) in [(p.x, last.x, to.x), (p.y, last.y, to.y)] {
                    assert!((prev.min(end)..=prev.max(end)).contains(&pos));
                }
                // 三次缓出在时间过半时还剩八分之一的距离。
                if part == 4 {
                    assert_eq!(p.x.abs_diff(to.x), 100);
                    assert_eq!(p.y.abs_diff(to.y), 5);
                }
                last = p;
            }
            let (end, done) = slide.frame(start + Duration::from_secs(1));
            assert!(done);
            assert_eq!((last.x, last.y, end.x, end.y), (to.x, to.y, to.x, to.y));
        }
    }

    /// 首次 CPU 只提前一次刷新；来回切换既不重置等待时间，也不打断有效的秒级采样。
    #[test]
    fn switching_metrics_preserves_the_pending_cpu_window() {
        let now = Instant::now();
        let mut panel = Panel {
            metric: Metric::Memory,
            sampler: Sampler::default(),
            sample: Sample::default(),
            next_sample: now + INTERVAL,
            drawn: None,
        };
        panel.select(Metric::Memory, now);
        assert_eq!(panel.next_sample, now + Duration::from_secs(1));
        panel.select(Metric::Cpu, now);
        panel.select(Metric::Memory, now + Duration::from_millis(50));
        panel.select(Metric::Cpu, now + Duration::from_millis(100));
        assert_eq!(panel.next_sample, now + Duration::from_millis(200));

        panel.sample.cpu_rows.push(crate::model::Row {
            pid: 1,
            name: "进程".into(),
            percent: 10.0,
            bytes: 0,
        });
        panel.next_sample = now + INTERVAL;
        panel.select(Metric::Memory, now);
        panel.select(Metric::Cpu, now);
        assert_eq!(panel.next_sample, now + INTERVAL);
        assert_eq!(panel.sample.cpu_rows[0].pid, 1);
    }

    /// 原生消息必须对横纵坐标分别做符号扩展。
    #[test]
    fn mouse_coordinates_keep_both_signs() {
        let at = unpack_point(0xfffe_ffff);
        assert_eq!((at.x, at.y), (-1, -2));
        let at = unpack_point(0x0411_0f00);
        assert_eq!((at.x, at.y), (3840, 1041));
    }

    /// 同指标原生松键才选中；跨区、漏收松键或拖回原处都不能打开榜单。
    #[test]
    fn only_native_click_selects_matching_metric() {
        for (target, other) in [(Metric::Cpu, Metric::Memory), (Metric::Memory, Metric::Cpu)] {
            let mut press = Press {
                origin: taskbar::DragOrigin::default(),
                target: Some(target),
                preview: None,
                waiting_up: false,
            };
            assert_eq!(press.clicked(Some(target)), Some(target));
            assert_eq!(press.clicked(Some(other)), None);
            // 轮询先观察到松键时，仍允许随后抵达的原生消息确认单击。
            assert!(!press.release_due(false));
            assert_eq!(press.clicked(Some(target)), Some(target));
            assert_eq!(press.clicked(None), None);

            let drag = Press {
                preview: Some(Position::Floating { x: 0, y: 0 }),
                waiting_up: false,
                ..press
            };
            assert_eq!(drag.clicked(Some(target)), None);
            assert_eq!(drag.clicked(None), None);
        }
    }

    /// 仅验证松键时序，不创建窗口。
    #[test]
    fn release_waits_for_native_click_but_not_drag() {
        let mut click = Press {
            origin: taskbar::DragOrigin::default(),
            target: Some(Metric::Cpu),
            preview: None,
            waiting_up: false,
        };
        assert!(!click.release_due(true));
        assert!(!click.release_due(false));
        assert!(click.release_due(false));

        let mut drag = Press {
            preview: Some(Position::Floating { x: 0, y: 0 }),
            waiting_up: false,
            ..click
        };
        assert!(!drag.release_due(true));
        assert!(drag.release_due(false));
    }
}

use crate::{
    config,
    metrics::Sampler,
    model::{Metric, Position, Sample, Settings},
    render::{self, Icon},
    shell::{self, Action},
    taskbar, taskmgr,
};
use std::{
    cell::RefCell,
    mem::size_of,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
};
use windows_sys::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::*,
        Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST},
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{
            Controls::WM_MOUSELEAVE, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*,
        },
    },
};

const CLASS: PCWSTR = w!("TaskbarMonitor.Strip");
const RESTORE: u32 = WM_APP + 21;
const TICK: usize = 1;
const HOVER: usize = 2;
const PRESS_TIMER: usize = 3;
static NAVIGATING: AtomicBool = AtomicBool::new(false);

thread_local! {
    // 所有窗口操作都在消息线程内完成，模态菜单重入时不重复借用状态。
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// 报错只在需要用户处理时弹出，定时器错误不反复打断用户。
pub fn report(message: &str) {
    let msg: Vec<u16> = message.encode_utf16().chain([0]).collect();
    unsafe {
        MessageBoxW(
            null_mut(),
            msg.as_ptr(),
            w!("任务栏监控"),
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
    let mut dx = 0;
    let mut dy = 0;
    let (x, y) = position.coordinates();
    unsafe {
        let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) < 0 {
            dx = GetDpiForSystem();
        }
    }
    dx.clamp(96, 480)
}

/// 不激活前台，允许用户一边输入一边查看进程占用。
fn show(hwnd: HWND, visible: bool) {
    unsafe {
        if visible {
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        } else if IsWindowVisible(hwnd) != 0 {
            ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// 一次只允许一个任务管理器导航操作，避免快速连点时同时出现多个授权窗口。
fn navigate(metric: Metric) {
    if NAVIGATING.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        taskmgr::open(metric);
        NAVIGATING.store(false, Ordering::Release);
    });
}

struct Press {
    point: POINT,
    origin: RECT,
    target: Option<Metric>,
    moved: bool,
    waiting_up: bool,
}

impl Press {
    /// 未拖动时给原生松键消息留一轮时间，避免异步键态先变化而吞掉单击。
    fn release_due(&mut self, down: bool) -> bool {
        if self.waiting_up {
            return true;
        }
        if down {
            return false;
        }
        self.waiting_up = true;
        self.moved
    }
}

/// 两个窗口共用同一帧采样，通知区图标不随监控条显隐销毁。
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
    hover: Option<Metric>,
    pending: Option<Metric>,
    press: Option<Press>,
    menu_open: bool,
}

impl App {
    /// 自启时 Explorer 可能尚未完成初始化，未注册成功时由定时器继续添加。
    fn register_tray(&mut self) {
        self.tray_registered = shell::add_icon(self.bar, self.tray.0);
    }

    fn dismiss(&mut self) {
        unsafe { KillTimer(self.bar, HOVER) };
        self.pending = None;
        self.hover = None;
        show(self.popup, false);
    }

    /// 手动隐藏时停掉进程采集。图标丢失期间临时保留监控条，避免没有恢复入口。
    fn tick(&mut self) {
        if !self.tray_registered {
            self.register_tray();
        }
        if self.settings.visible || !self.tray_registered {
            self.sample = self.sampler.sample();
        }
        self.layout();
    }

    fn layout(&mut self) {
        if self.press.is_some() || self.menu_open {
            // 拖动或菜单打开时只在原位刷新可见的监控条，不重新定位。
            if unsafe { IsWindowVisible(self.bar) } != 0 {
                self.repaint();
            }
            return;
        }
        if !self.settings.visible && self.tray_registered {
            self.dismiss();
            show(self.bar, false);
            return;
        }
        let dpi = dpi_for(self.settings.position);
        self.dpi = dpi;
        let Some((x, y, vertical)) = taskbar::locate(self.settings.position, dpi) else {
            self.dismiss();
            show(self.bar, false);
            return;
        };
        self.vertical = vertical;
        self.paint(POINT { x, y });
    }

    /// 每帧只读取一次系统主题，确保监控条和已经打开的榜单同步刷新。
    fn paint(&self, point: POINT) {
        let colors = render::palette(config::light_taskbar());
        let ok = render::bar(
            self.bar,
            point,
            self.dpi,
            self.vertical,
            colors.bar_style(&self.settings),
            &self.sample,
            self.hover,
        );
        // 菜单和颜色选择器运行期间只更新分层图像，不把监控条提到它们上方。
        if self.menu_open {
            return;
        }
        show(self.bar, ok);
        if let Some(metric) = self.hover {
            let drawn = ok
                && render::panel(
                    self.popup,
                    rect(self.bar),
                    self.dpi,
                    &self.sample,
                    metric,
                    colors,
                );
            show(self.popup, drawn);
        }
    }

    /// 悬停短暂延时，鼠标掠过时不闪烁；在两个指标之间移动时直接切换。
    fn mouse_move(&mut self, next: Option<Metric>) {
        if self.press.is_some() {
            self.drag_to(message_point());
            return;
        }
        if self.pending == next {
            return;
        }
        let switch = self.hover.is_some();
        self.pending = next;
        unsafe {
            KillTimer(self.bar, HOVER);
            let mut track = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.bar,
                dwHoverTime: 0,
            };
            TrackMouseEvent(&mut track);
            if next.is_some() && !switch {
                SetTimer(self.bar, HOVER, 160, None);
                return;
            }
        }
        self.display_hover();
    }

    fn display_hover(&mut self) {
        unsafe { KillTimer(self.bar, HOVER) };
        self.hover = self.pending;
        if self.hover.is_none() {
            show(self.popup, false);
        }
        self.repaint();
    }

    /// 原地更新监控条，不改变拖动中的位置和方向。
    fn repaint(&self) {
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
        self.dismiss();
        self.press = Some(Press {
            point,
            origin: rect(self.bar),
            target,
            moved: false,
            waiting_up: false,
        });
        unsafe { SetCapture(self.bar) };
    }

    /// 首次观察到拖动松键时，最后一次移动和落点共用同一次取样，不推断单击目标。
    fn poll_press(&mut self) {
        let down = primary_down();
        let at = cursor();
        if let Some(point) = at {
            self.drag_to(point);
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
    fn drag_to(&mut self, at: POINT) {
        let Some(press) = &mut self.press else { return };
        // 已观察到松键后，等待消息期间的鼠标移动不再计入拖动。
        if press.waiting_up {
            return;
        }
        let (dx, dy) = (at.x - press.point.x, at.y - press.point.y);
        let r = press.origin;
        unsafe {
            if !press.moved
                && dx.abs() < GetSystemMetricsForDpi(SM_CXDRAG, self.dpi)
                && dy.abs() < GetSystemMetricsForDpi(SM_CYDRAG, self.dpi)
            {
                return;
            }
            press.moved = true;
            let (x, y) = taskbar::drag(
                at,
                r.left + dx,
                r.top + dy,
                r.right - r.left,
                r.bottom - r.top,
            );
            // 鼠标停住时，轮询不重复移动或提升窗口。
            let current = rect(self.bar);
            if current.left == x && current.top == y {
                return;
            }
            SetWindowPos(
                self.bar,
                HWND_TOPMOST,
                x,
                y,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE,
            );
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

    /// 拖动统一吸附保存；只有原生松键命中按下时的同一指标才导航。
    fn end_press(&mut self, released: Option<Metric>, at: Option<POINT>) {
        let Some(press) = self.take_press() else {
            return;
        };
        if press.moved {
            self.settle(at);
        } else if let Some(metric) = press.target {
            if released == Some(metric) {
                navigate(metric);
            }
        }
    }

    /// 拖动按真实落点选择任务栏或悬浮；菜单强制独立悬浮时不传落点。
    fn settle(&mut self, released: Option<POINT>) {
        let mut settings = self.settings;
        settings.position = taskbar::anchor(rect(self.bar), released);
        self.apply(settings);
    }

    fn apply(&mut self, settings: Settings) {
        let restored = settings.visible && !self.settings.visible;
        self.settings = settings;
        if restored {
            // 隐藏期间停止采样，恢复后重新建立差分基线。
            self.sampler = Sampler::new();
            self.sample = self.sampler.sample();
        }
        self.layout();
        if let Err(error) = config::save(&settings) {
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
            self.layout();
        }
    }

    /// 退出原生菜单和颜色选择器的消息循环后再应用结果。
    fn finish_menu(&mut self, result: Result<Action, String>) {
        self.menu_open = false;
        match result {
            Ok(Action::None) => self.layout(),
            Ok(Action::Exit) => unsafe { PostQuitMessage(0) },
            Ok(Action::Apply(settings)) => self.apply(settings),
            Ok(Action::Float) => self.settle(None),
            Err(error) => report(&error),
        }
    }

    /// 只截获监控条自己的消息。窗口移动和菜单内部产生的同步消息交给系统。
    fn dispatch(&mut self, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        let hit = || {
            let at = unpack_point(lp as u32);
            render::hit(at.x, at.y, self.dpi, self.vertical)
        };
        match msg {
            WM_TIMER if wp == TICK => self.tick(),
            WM_TIMER if wp == PRESS_TIMER => self.poll_press(),
            WM_TIMER if wp == HOVER && self.pending.is_some() => self.display_hover(),
            WM_MOUSEMOVE if !self.menu_open => self.mouse_move(hit()),
            WM_MOUSELEAVE if !self.menu_open && self.press.is_none() => {
                self.dismiss();
                self.layout();
            }
            WM_LBUTTONDOWN if !self.menu_open => self.start_press(hit()),
            WM_LBUTTONUP => {
                // 原生消息优先使用自身的落点，即使处理时鼠标已经离开任务栏。
                let at = message_point();
                let released = hit();
                self.drag_to(at);
                self.end_press(released, Some(at));
            }
            WM_CAPTURECHANGED | WM_CANCELMODE if self.take_press().is_some() => self.layout(),
            shell::TRAY_MESSAGE if !self.menu_open && lp as u32 == WM_LBUTTONDBLCLK => {
                self.restore()
            }
            RESTORE => self.restore(),
            WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE | WM_THEMECHANGED => self.layout(),
            m if m != 0 && m == self.taskbar_created => {
                self.register_tray();
                self.layout();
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

/// 榜单是独立的鼠标穿透窗口，不参与监控条的菜单和拖动处理。
fn create_window(panel: bool) -> Result<HWND, String> {
    unsafe {
        let class = WNDCLASSW {
            hInstance: GetModuleHandleW(null()),
            lpfnWndProc: if panel {
                Some(DefWindowProcW)
            } else {
                Some(window_proc)
            },
            lpszClassName: if panel {
                w!("TaskbarMonitor.Ranking")
            } else {
                CLASS
            },
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(format!("注册窗口失败：{}", std::io::Error::last_os_error()));
        }
        let flags = WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        let hwnd = CreateWindowExW(
            flags | if panel { WS_EX_TRANSPARENT } else { 0 },
            class.lpszClassName,
            if panel {
                w!("进程占用排行")
            } else {
                w!("任务栏监控")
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
        let mutex = CreateMutexW(null(), 0, w!("Local\\TaskbarMonitor.SingleInstance"));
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
            sampler: Sampler::new(),
            sample: Sample::default(),
            hover: None,
            pending: None,
            press: None,
            menu_open: false,
        };
        if SetTimer(bar, TICK, 1000, None) == 0 {
            return Err("无法启动采样定时器".into());
        }
        app.tick();
        APP.with(|cell| cell.replace(Some(app)));
        let mut message = MSG::default();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        KillTimer(bar, TICK);
        KillTimer(bar, PRESS_TIMER);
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

    /// 原生消息必须对横纵坐标分别做符号扩展。
    #[test]
    fn mouse_coordinates_keep_both_signs() {
        let at = unpack_point(0xfffe_ffff);
        assert_eq!((at.x, at.y), (-1, -2));
        let at = unpack_point(0x0411_0f00);
        assert_eq!((at.x, at.y), (3840, 1041));
    }

    /// 仅验证松键时序，不创建窗口或调用导航。
    #[test]
    fn release_waits_for_native_click_but_not_drag() {
        let mut click = Press {
            point: POINT::default(),
            origin: RECT::default(),
            target: Some(Metric::Cpu),
            moved: false,
            waiting_up: false,
        };
        assert!(!click.release_due(true));
        assert!(!click.release_due(false));
        assert!(click.release_due(false));

        let mut drag = Press {
            moved: true,
            waiting_up: false,
            ..click
        };
        assert!(!drag.release_due(true));
        assert!(drag.release_due(false));
    }
}

use crate::model::{Metric, Position, Sample, Settings};
use std::{mem::size_of, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT, SIZE},
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::SystemParametersInfoForDpi, WindowsAndMessaging::*},
};

/// 布局统一用 96 DPI 下的逻辑像素，命中测试与绘制共享分界线。
const CELL: i32 = 70;
const LINE: i32 = 36;
const SIDE_WIDTH: i32 = 48;
const SIDE_ROW: i32 = 52;

/// 榜单直接使用系统配色，不继承悬浮监控条的手选颜色和透明度。
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub background: u32,
    text: u32,
    muted: u32,
    cpu: u32,
    memory: u32,
}

/// 浅色底用深色强调文字，深色底用明亮的蓝色和绿色。
pub fn palette(light: bool) -> Palette {
    if light {
        Palette {
            background: 0xf5f5f5,
            text: 0x131313,
            muted: 0x515151,
            cpu: 0x005aa6,
            memory: 0x006b47,
        }
    } else {
        Palette {
            background: 0x202020,
            text: 0xffffff,
            muted: 0xbfbfbf,
            cpu: 0x66caff,
            memory: 0x61f3cd,
        }
    }
}

/// 背景透明度仅作用于底色，图标和数值始终共享同一个前景色。
#[derive(Debug, PartialEq, Eq)]
pub struct BarStyle {
    background: u32,
    opacity: u32,
    text: u32,
}

impl Palette {
    /// 任务栏始终透明，独立悬浮可覆盖底色；最低不透明度保证空白处仍能接收鼠标。
    pub fn bar_style(self, settings: &Settings) -> BarStyle {
        if matches!(settings.position, Position::Taskbar { .. }) {
            return BarStyle {
                background: 0,
                opacity: 1,
                text: self.text,
            };
        }
        let background = settings.color.unwrap_or(self.background);
        // 手选时只看实际底色的亮度，不随系统外观变化。
        let brightness =
            (background >> 16) * 299 + ((background >> 8) & 255) * 587 + (background & 255) * 114;
        BarStyle {
            background,
            opacity: (255 * (100 - u32::from(settings.transparency)) / 100).max(1),
            text: palette(brightness > 155000).text,
        }
    }
}

pub fn px(n: i32, dpi: u32) -> i32 {
    (n * dpi as i32 + 48) / 96
}

/// 侧边按图标、占比、图标、占比依次向下排列。
fn dimensions(vertical: bool) -> (i32, i32) {
    if vertical {
        (SIDE_WIDTH, 2 * SIDE_ROW)
    } else {
        (2 * CELL, LINE)
    }
}

pub fn size(dpi: u32, vertical: bool) -> (i32, i32) {
    let (w, h) = dimensions(vertical);
    (px(w, dpi), px(h, dpi))
}

/// 拖动结束后按新方向区分指标，边界与分隔线使用相同的缩放规则。
pub fn hit(x: i32, y: i32, dpi: u32, vertical: bool) -> Option<Metric> {
    let (w, h) = size(dpi, vertical);
    if !(0..w).contains(&x) || !(0..h).contains(&y) {
        return None;
    }
    let first = if vertical {
        y < px(SIDE_ROW, dpi)
    } else {
        x < px(CELL, dpi)
    };
    if first {
        Some(Metric::Cpu)
    } else {
        Some(Metric::Memory)
    }
}

/// 直接从 EXE 加载最接近目标尺寸的图标，不依赖启动目录。
pub struct Icon(pub HICON);

impl Icon {
    pub fn load(size: i32) -> Result<Self, String> {
        let icon = unsafe {
            LoadImageW(
                GetModuleHandleW(std::ptr::null()),
                // 与 Win32 的 MAKEINTRESOURCEW(1) 一致，不是可解引用的地址。
                std::ptr::without_provenance(1),
                IMAGE_ICON,
                size,
                size,
                LR_DEFAULTCOLOR,
            )
        };
        if icon.is_null() {
            return Err("无法加载内嵌图标".into());
        }
        Ok(Self(icon))
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        unsafe { DestroyIcon(self.0) };
    }
}

/// 将背景和文字分开合成。分层窗口需要预乘透明度的 BGRA，不能直接使用 GDI 的颜色值。
fn mix(fg: u32, coverage: u32, back: u32) -> u32 {
    let blend = |shift: u32| {
        let f = (fg >> shift) & 255;
        let b = (back >> shift) & 255;
        ((f * coverage + b * (255 - coverage) + 127) / 255) << shift
    };
    blend(0) | blend(8) | blend(16) | blend(24)
}

/// 同一块 DIB 先充当灰度字形蒙版，提交时写入已经合成的图像。
struct Canvas {
    dpi: u32,
    font: LOGFONTW,
    size: SIZE,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    pixels: Vec<u32>,
}

impl Canvas {
    /// 用自上而下的位图，使窗口坐标与像素数组下标一致。
    fn new(w: i32, h: i32, dpi: u32, color: u32, alpha: u32) -> Option<Self> {
        let (width, height) = (px(w, dpi), px(h, dpi));
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits = null_mut();
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        if dc.is_null() {
            return None;
        }
        let bitmap =
            unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
        if bitmap.is_null() {
            unsafe { DeleteDC(dc) };
            return None;
        }
        let count = (width * height) as usize;
        let old = unsafe {
            let old = SelectObject(dc, bitmap);
            SetTextColor(dc, 0xffffff);
            SetBkMode(dc, TRANSPARENT as i32);
            std::ptr::write_bytes(bits.cast::<u32>(), 0, count);
            old
        };
        // 用系统状态文字的字体、字号和字重，按当前显示器缩放。读取失败时由 GDI 匹配默认字体。
        let mut metrics = NONCLIENTMETRICSW {
            cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        let mut font = unsafe {
            if SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS,
                metrics.cbSize,
                (&mut metrics as *mut NONCLIENTMETRICSW).cast(),
                0,
                dpi,
            ) != 0
            {
                metrics.lfStatusFont
            } else {
                LOGFONTW {
                    lfHeight: -px(12, dpi),
                    lfCharSet: DEFAULT_CHARSET,
                    ..Default::default()
                }
            }
        };
        font.lfQuality = ANTIALIASED_QUALITY;
        let mut image = Self {
            dpi,
            font,
            size: SIZE {
                cx: width,
                cy: height,
            },
            dc,
            bitmap,
            old,
            bits: bits.cast(),
            pixels: vec![mix(0xff000000 | color, alpha, 0); count],
        };
        // 只遍历四角像素，避免每次刷新对整个面板计算圆角距离。
        let radius = px(10, dpi);
        for y in 0..radius {
            for x in 0..radius {
                let dx = (radius - x) as f32 - 0.5;
                let dy = (radius - y) as f32 - 0.5;
                let edge = (radius as f32 + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
                let value = mix(0xff000000 | color, (edge * alpha as f32).round() as u32, 0);
                for j in [y, height - y - 1] {
                    for i in [x, width - x - 1] {
                        image.pixels[(j * width + i) as usize] = value;
                    }
                }
            }
        }
        Some(image)
    }

    /// 细分隔线和选中标记使用与文字独立的透明度。
    fn line(&mut self, bounds: [i32; 4], color: u32, alpha: u32) {
        let [x, y, right, bottom] = bounds.map(|v| px(v, self.dpi));
        for j in y..bottom {
            for i in x..right {
                let target = &mut self.pixels[(j * self.size.cx + i) as usize];
                *target = mix(0xff000000 | color, alpha, *target);
            }
        }
    }

    /// 18 像素网格绘制芯片引脚和内存条触点，所有笔画直接使用数值的前景色。
    fn glyph(&mut self, x: i32, y: i32, metric: Metric, color: u32) {
        let mut stroke = |a, b, c, d| self.line([x + a, y + b, x + c, y + d], color, 255);
        match metric {
            Metric::Cpu => {
                for p in [4, 8, 12] {
                    stroke(p, 0, p + 2, 3);
                    stroke(p, 15, p + 2, 18);
                    stroke(0, p, 3, p + 2);
                    stroke(15, p, 18, p + 2);
                }
                for i in [2, 6] {
                    stroke(i + 1, i, 17 - i, i + 1);
                    stroke(i + 1, 17 - i, 17 - i, 18 - i);
                    stroke(i, i + 1, i + 1, 17 - i);
                    stroke(17 - i, i + 1, 18 - i, 17 - i);
                }
            }
            Metric::Memory => {
                stroke(1, 3, 17, 4);
                stroke(0, 4, 1, 13);
                stroke(17, 4, 18, 13);
                stroke(0, 12, 18, 13);
                for p in [3, 7, 11] {
                    stroke(p, 6, p + 3, 10);
                }
                for p in [2, 5, 10, 13] {
                    stroke(p, 13, p + 2, 15);
                }
            }
        }
    }

    /// 使用灰度抗锯齿，确保透明背景上不出现彩边。长进程名在列宽内省略。
    fn text(&mut self, bounds: [i32; 4], value: &str, height: i32, color: u32, align: u32) {
        let [left, top, right, bottom] = bounds.map(|v| px(v, self.dpi));
        let mut rect = RECT {
            left,
            top,
            right,
            bottom,
        };
        let wide: Vec<u16> = value.encode_utf16().collect();
        unsafe {
            let mut style = self.font;
            // 监控条沿用原始字号；详情面板单独设置标题与表格字号。
            if height > 0 {
                style.lfHeight = -px(height, self.dpi);
                if height >= 15 {
                    style.lfWeight = FW_SEMIBOLD as i32;
                }
            }
            let font = CreateFontIndirectW(&style);
            let old = SelectObject(self.dc, font);
            DrawTextW(
                self.dc,
                wide.as_ptr(),
                wide.len() as i32,
                &mut rect,
                DT_NOPREFIX | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | align,
            );
            SelectObject(self.dc, old);
            DeleteObject(font);
            GdiFlush();
            // 所有绘制区域都在画布内；只在 GDI 完成之后借用底层像素。
            let mask = std::slice::from_raw_parts_mut(self.bits, self.pixels.len());
            for y in top..bottom {
                for x in left..right {
                    let i = (y * self.size.cx + x) as usize;
                    let a = mask[i] & 255;
                    if a != 0 {
                        self.pixels[i] = mix(color | 0xff000000, a, self.pixels[i]);
                        mask[i] = 0;
                    }
                }
            }
        }
    }

    /// 只更新图像和位置，定时刷新不改变窗口焦点。
    fn present(self, window: HWND, point: POINT) -> bool {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            std::ptr::copy_nonoverlapping(self.pixels.as_ptr(), self.bits, self.pixels.len());
            UpdateLayeredWindow(
                window,
                null_mut(),
                &point,
                &self.size,
                self.dc,
                &POINT::default(),
                0,
                &blend,
                ULW_ALPHA,
            ) != 0
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

/// 与原来的零位小数格式化一致，恰好在中间时取偶数。比较画面时无需分配字符串。
fn rounded(value: Option<f64>) -> Option<u8> {
    value.map(|p| p.round_ties_even() as u8)
}

/// 无效读数仍显示破折号，不能与有效的 0% 混淆。
fn percent(value: Option<u8>) -> String {
    value.map_or_else(|| "—".into(), |p| format!("{p}%"))
}

/// 只记录决定监控条最终画面和位置的输入，不持有位图或绘图资源。
#[derive(Debug, PartialEq, Eq)]
pub struct BarFrame {
    x: i32,
    y: i32,
    dpi: u32,
    vertical: bool,
    style: BarStyle,
    cpu: Option<u8>,
    memory: Option<u8>,
    selected: Option<Metric>,
}

impl BarFrame {
    /// 取整结果同时用于比较和绘制，读数的小数部分变化不一定需要重绘。
    pub fn new(
        at: POINT,
        dpi: u32,
        vertical: bool,
        style: BarStyle,
        sample: &Sample,
        selected: Option<Metric>,
    ) -> Self {
        Self {
            x: at.x,
            y: at.y,
            dpi,
            vertical,
            style,
            cpu: rounded(sample.cpu),
            memory: rounded(sample.memory),
            selected,
        }
    }

    /// 拖动会直接移动窗口，必须同时核对实际位置和缩放后的尺寸。
    pub fn matches_rect(&self, actual: RECT) -> bool {
        let (width, height) = size(self.dpi, self.vertical);
        actual.left == self.x
            && actual.top == self.y
            && actual.right == self.x + width
            && actual.bottom == self.y + height
    }
}

/// 监控条使用当前帧已经确定的背景和前景，绘制时不再读取系统设置。
pub fn bar(hwnd: HWND, frame: &BarFrame) -> bool {
    let style = &frame.style;
    let vertical = frame.vertical;
    let text = style.text;
    let (width, height) = dimensions(vertical);
    let Some(mut c) = Canvas::new(width, height, frame.dpi, style.background, style.opacity) else {
        return false;
    };
    for (index, amount, metric) in [
        (0, frame.cpu, Metric::Cpu),
        (1, frame.memory, Metric::Memory),
    ] {
        let (number, underline) = if vertical {
            let top = index * SIDE_ROW;
            c.glyph((SIDE_WIDTH - 18) / 2, top + 6, metric, text);
            (
                [1, top + 24, SIDE_WIDTH - 1, top + SIDE_ROW - 3],
                [10, top + SIDE_ROW - 4, SIDE_WIDTH - 10, top + SIDE_ROW - 2],
            )
        } else {
            let left = index * CELL;
            c.glyph(left + 8, 9, metric, text);
            (
                [left + 28, 0, left + CELL - 3, LINE],
                [left + 10, LINE - 4, left + CELL - 10, LINE - 2],
            )
        };
        c.text(number, &percent(amount), 0, text, DT_CENTER);
        // 下划线与当前打开的榜单对应，不随鼠标移动切换。
        if frame.selected == Some(metric) {
            c.line(underline, text, 180);
        }
    }
    if vertical {
        c.line([7, SIDE_ROW, SIDE_WIDTH - 7, SIDE_ROW + 1], text, 76);
    } else {
        c.line([CELL, 9, CELL + 1, LINE - 9], text, 76);
    }
    c.present(
        hwnd,
        POINT {
            x: frame.x,
            y: frame.y,
        },
    )
}

/// 优先在监控条上方显示，靠近屏幕上边缘时翻到下方，避免覆盖鼠标。
fn panel_origin(anchor: RECT, size: SIZE, margin: i32) -> POINT {
    let mut screen = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        GetMonitorInfoW(
            MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST),
            &mut screen,
        );
    }
    let work = screen.rcWork;
    // 竖向监控条旁边浮出榜单，边缘切换时不遮住任何一个指标。
    if anchor.bottom - anchor.top > anchor.right - anchor.left {
        let left = if anchor.left <= work.left {
            anchor.right + margin
        } else {
            anchor.left - size.cx - margin
        };
        return POINT {
            x: left.clamp(work.left, (work.right - size.cx).max(work.left)),
            y: ((anchor.top + anchor.bottom - size.cy) / 2)
                .clamp(work.top, (work.bottom - size.cy).max(work.top)),
        };
    }
    let above = anchor.top - size.cy - margin;
    let top = if above >= work.top {
        above
    } else {
        anchor.bottom + margin
    };
    POINT {
        x: ((anchor.left + anchor.right - size.cx) / 2)
            .clamp(work.left, (work.right - size.cx).max(work.left)),
        y: top.clamp(work.top, (work.bottom - size.cy).max(work.top)),
    }
}

/// 悬浮榜单按进程分别列出，同名进程可以通过 PID 区分。
pub fn panel(
    hwnd: HWND,
    anchor: RECT,
    dpi: u32,
    sample: &Sample,
    metric: Metric,
    colors: Palette,
) -> bool {
    let (title, total, rows, accent) = match metric {
        Metric::Cpu => ("CPU 占用前 10", sample.cpu, &sample.cpu_rows, colors.cpu),
        Metric::Memory => (
            "内存占用前 10",
            sample.memory,
            &sample.memory_rows,
            colors.memory,
        ),
    };
    let height = 86 + rows.len().max(1) as i32 * 28;
    let Some(mut c) = Canvas::new(364, height, dpi, colors.background, 252) else {
        return false;
    };
    c.text([16, 6, 257, 45], title, 16, colors.text, DT_LEFT);
    c.text(
        [260, 6, 347, 45],
        &percent(rounded(total)),
        20,
        accent,
        DT_RIGHT,
    );
    c.text([16, 45, 162, 70], "进程", 12, colors.muted, DT_LEFT);
    let memory = metric == Metric::Memory;
    let pid_right = if memory { 208 } else { 262 };
    c.text(
        [pid_right - 55, 45, pid_right, 70],
        "PID",
        12,
        colors.muted,
        DT_RIGHT,
    );
    if memory {
        c.text([211, 45, 288, 70], "内存", 12, colors.muted, DT_RIGHT);
    }
    c.text([289, 45, 347, 70], "占比", 12, colors.muted, DT_RIGHT);
    c.line([16, 70, 347, 71], colors.muted, 62);
    if rows.is_empty() {
        c.text(
            [16, 75, 347, 103],
            "等待有效的进程采样…",
            13,
            colors.muted,
            DT_LEFT,
        );
    }
    for (index, row) in rows.iter().enumerate() {
        let y = 75 + index as i32 * 28;
        c.text(
            [16, y, pid_right - 58, y + 28],
            &row.name,
            13,
            colors.text,
            DT_LEFT,
        );
        c.text(
            [pid_right - 55, y, pid_right, y + 28],
            &row.pid.to_string(),
            12,
            colors.muted,
            DT_RIGHT,
        );
        if memory {
            let mb = row.bytes as f64 / 1048576.0;
            let size = if mb >= 1024.0 {
                format!("{:.2} GB", mb / 1024.0)
            } else {
                format!("{mb:.0} MB")
            };
            c.text([210, y, 288, y + 28], &size, 12, colors.text, DT_RIGHT);
        }
        let ratio = format!("{:.1}%", row.percent);
        c.text([290, y, 347, y + 28], &ratio, 13, accent, DT_RIGHT);
    }
    let at = panel_origin(anchor, c.size, px(6, dpi));
    c.present(hwnd, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 画面只比较显示出的整数，仍需区分缺失值和选中标记。
    #[test]
    fn bar_frame_compares_displayed_values_and_selection() {
        let frame = |cpu, memory, selected| {
            BarFrame::new(
                POINT::default(),
                96,
                false,
                palette(true).bar_style(&Settings::default()),
                &Sample {
                    cpu,
                    memory,
                    ..Sample::default()
                },
                selected,
            )
        };
        let initial = frame(Some(2.1), Some(63.9), None);
        assert_eq!(initial, frame(Some(2.5), Some(64.5), None));
        assert_ne!(initial, frame(Some(2.6), Some(64.0), None));
        assert_ne!(initial, frame(Some(2.0), Some(64.6), None));
        assert_ne!(initial, frame(Some(2.0), Some(64.0), Some(Metric::Cpu)));
        assert_ne!(frame(None, None, None), frame(Some(0.0), None, None));
        for value in [0.5, 1.5, 2.5, 99.5] {
            assert_eq!(percent(rounded(Some(value))), format!("{value:.0}%"));
        }
    }

    /// 拖动后的实际位置或尺寸与目标不同，即使上一帧内容相同也不能跳过提交。
    #[test]
    fn bar_frame_requires_matching_window_bounds() {
        let frame = BarFrame::new(
            POINT { x: -100, y: 12 },
            144,
            true,
            palette(false).bar_style(&Settings::default()),
            &Sample::default(),
            None,
        );
        let mut actual = RECT {
            left: -100,
            top: 12,
            right: -28,
            bottom: 168,
        };
        assert!(frame.matches_rect(actual));
        actual.left += 1;
        actual.right += 1;
        assert!(!frame.matches_rect(actual));
        actual.left -= 1;
        assert!(!frame.matches_rect(actual));
    }

    /// 浅深两套配色均使用中性底色，正文、辅助文字和两种强调色与底色明暗相反。
    #[test]
    fn colors_follow_system_unless_floating_is_overridden() {
        let mut settings = Settings {
            position: Position::Floating { x: 0, y: 0 },
            ..Settings::default()
        };
        for light in [true, false] {
            let colors = palette(light);
            let bar = colors.bar_style(&settings);
            assert_eq!(bar.background, colors.background);
            assert_eq!(bar.text, colors.text);
            assert_eq!(bar.opacity, 216);
            assert_eq!(colors.background > 0x808080, light);
            for ink in [colors.text, colors.muted, colors.cpu, colors.memory] {
                assert_eq!(ink < colors.background, light);
            }
            assert_ne!(colors.cpu, colors.memory);
        }
        for rgb in [0, 0xffffff, 0x10243e] {
            settings.color = Some(rgb);
            let bar = palette(true).bar_style(&settings);
            assert_eq!(bar, palette(false).bar_style(&settings));
            assert_eq!(bar.background, rgb);
            assert_eq!(bar.text, palette(rgb == 0xffffff).text);
        }
    }

    /// 任务栏忽略手选色和透明度；全透明悬浮仍保留可命中的底色。
    #[test]
    fn taskbar_stays_transparent_and_floating_stays_hit_testable() {
        let mut settings = Settings {
            color: Some(0xffffff),
            transparency: 0,
            ..Settings::default()
        };
        for colors in [palette(true), palette(false)] {
            let bar = colors.bar_style(&settings);
            assert_eq!((bar.background, bar.opacity, bar.text), (0, 1, colors.text));
        }
        settings.position = Position::Floating { x: 0, y: 0 };
        assert_eq!(palette(false).bar_style(&settings).opacity, 255);
        settings.transparency = 100;
        assert_eq!(palette(false).bar_style(&settings).opacity, 1);
    }

    #[test]
    fn separates_metrics_at_each_scale() {
        for dpi in [96, 120, 144, 192] {
            let (x, y) = (px(CELL, dpi), px(SIDE_ROW, dpi));
            assert_eq!(hit(x - 1, 10, dpi, false), Some(Metric::Cpu));
            assert_eq!(hit(x, 10, dpi, false), Some(Metric::Memory));
            assert_eq!(hit(10, y - 1, dpi, true), Some(Metric::Cpu));
            assert_eq!(hit(10, y, dpi, true), Some(Metric::Memory));
            assert_eq!(hit(-1, 10, dpi, false), None);
            assert_eq!(hit(10, size(dpi, true).1, dpi, true), None);
        }
    }

    #[test]
    fn opaque_type_is_independent_of_background_alpha() {
        for alpha in [1, 128, 255] {
            let bg = mix(0xff0033ff, alpha, 0);
            assert_eq!(bg >> 24, alpha);
            assert_eq!(bg & 255, alpha);
            assert_eq!(mix(0xffffffee, 255, bg), 0xffffffee);
        }
    }
}

/// 监控条的两块指标，也是排行榜和任务管理器的选择依据。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    Cpu,
    Memory,
}

/// 进程占比以整机为基准，内存字节数使用私有工作集。
#[derive(Clone, Debug)]
pub struct Row {
    pub name: String,
    pub pid: u32,
    pub percent: f64,
    pub bytes: u64,
}

/// 百分比范围为 0 到 100。首次采样或读取失败时不伪造零值。
#[derive(Default)]
pub struct Sample {
    pub cpu: Option<f64>,
    pub memory: Option<f64>,
    pub cpu_rows: Vec<Row>,
    pub memory_rows: Vec<Row>,
}

/// 自动位置是用户偏好，空间不足时的临时避让不能覆盖该设置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Taskbar { right: bool, x: i32, y: i32 },
    Floating { x: i32, y: i32 },
}

impl Position {
    /// 任务栏保存目标屏内的点，独立悬浮保存工作区边缘的吸附点。
    pub fn coordinates(self) -> (i32, i32) {
        match self {
            Self::Taskbar { x, y, .. } | Self::Floating { x, y } => (x, y),
        }
    }
}

/// 颜色为空时跟随系统，手选颜色按 0xRRGGBB 存储；透明度从 0 到 100。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub visible: bool,
    pub position: Position,
    pub color: Option<u32>,
    pub transparency: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            visible: true,
            position: Position::Taskbar {
                right: true,
                x: 0,
                y: 0,
            },
            color: None,
            transparency: 15,
        }
    }
}

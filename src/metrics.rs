//! Windows 11 24H2 x64 采样。系统与进程的 CPU 时间单位均为 100 纳秒。

use crate::model::{Row, Sample};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::{size_of, size_of_val};
use windows_sys::Win32::Foundation::{STATUS_INFO_LENGTH_MISMATCH, UNICODE_STRING};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::GetActiveProcessorGroupCount;

const SYSTEM_PROCESS_INFORMATION: u32 = 5;
const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION: u32 = 8;

#[link(name = "ntdll")]
extern "system" {
    fn NtQuerySystemInformation(
        class: u32,
        output: *mut c_void,
        size: u32,
        written: *mut u32,
    ) -> i32;
    fn NtQuerySystemInformationEx(
        class: u32,
        input: *const c_void,
        input_size: u32,
        output: *mut c_void,
        size: u32,
        written: *mut u32,
    ) -> i32;
}

/// 监控条和榜单分别保存整机时间基线，默认只采集监控条需要的两项指标。
#[derive(Default)]
pub struct Sampler {
    previous_cpu: Option<CpuTimes>,
    processes: Option<ProcessHistory>,
}

/// 仅在榜单打开期间复用对齐的快照缓冲区和上次进程时间。
struct ProcessHistory {
    buffer: Vec<u64>,
    ticks: HashMap<(u32, u64), u64>,
}

impl Sampler {
    /// 独立采集榜单，关闭时连同缓冲区和差分基线一起释放。
    pub fn for_panel() -> Self {
        Self {
            processes: Some(ProcessHistory {
                buffer: vec![0; 128 * 1024],
                ticks: HashMap::new(),
            }),
            previous_cpu: None,
        }
    }

    /// 忙碌时间和总时间取同一对相邻读数；读取失败也要切断旧基线。
    fn update_cpu(&mut self, now: Option<CpuTimes>) -> Option<(u64, u64)> {
        let last = std::mem::replace(&mut self.previous_cpu, now)?;
        let now = now?;
        let total = now.total.checked_sub(last.total)?;
        let idle = now.idle.checked_sub(last.idle)?;
        (total != 0).then_some((total.checked_sub(idle)?, total))
    }

    /// 监控条到整机指标为止；榜单的两种排行共用一次进程快照。
    pub fn sample(&mut self) -> Sample {
        let cpu = self.update_cpu(cpu_times());
        let memory = physical_memory();
        let mut sample = Sample {
            cpu: cpu.and_then(|(used, total)| percent(used, total)),
            memory: memory.and_then(|(used, total)| percent(used, total)),
            ..Sample::default()
        };

        let Some(history) = &mut self.processes else {
            return sample;
        };
        // 快照失败时保留本次整机指标，但下次必须重新建立一对同步的基线。
        let Some(processes) = process_snapshot(&mut history.buffer) else {
            self.previous_cpu = None;
            history.ticks.clear();
            return sample;
        };
        if let Some((_, total)) = cpu {
            sample.cpu_rows = top_ten(&processes, total, |p| p.ticks_since(&history.ticks));
        }
        if let Some((_, total)) = memory {
            sample.memory_rows = top_ten(&processes, total, |p| Some(p.bytes));
        }
        history.ticks.clear();
        history
            .ticks
            .extend(processes.iter().map(|p| (p.id, p.ticks)));
        sample
    }
}

/// 快照与系统时间并非原子读取，边界处的微小偏差不能使占比超过 100%。
fn percent(used: u64, total: u64) -> Option<f64> {
    (total != 0).then(|| used.min(total) as f64 / total as f64 * 100.0)
}

/// 返回已用物理内存和总物理内存，单位均为字节。
fn physical_memory() -> Option<(u64, u64)> {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // 安全性：结构体已初始化并声明了实际长度，调用期间由本函数独占。
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    let total = status.ullTotalPhys;
    Some((total.checked_sub(status.ullAvailPhys)?, total))
}

#[derive(Clone, Copy, Default)]
struct CpuTimes {
    total: u64,
    idle: u64,
}

/// 对应 winternl.h 的 SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION。
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ProcessorTimes {
    idle: u64,
    kernel: u64,
    user: u64,
    _reserved: [u64; 3],
}

/// 每组最多 64 个逻辑处理器。逐组汇总，避免 GetSystemTimes 在多组机器上只返回一组。
fn cpu_times() -> Option<CpuTimes> {
    let groups = unsafe { GetActiveProcessorGroupCount() };
    let mut times = CpuTimes::default();
    let mut buffer = [ProcessorTimes::default(); 64];
    for group in 0..groups {
        let mut written = 0;
        // 安全性：输入为当前组号，输出容量为整个数组，两个缓冲区均活到调用结束。
        let status = unsafe {
            NtQuerySystemInformationEx(
                SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION,
                (&group as *const u16).cast(),
                size_of_val(&group) as u32,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer) as u32,
                &mut written,
            )
        };
        let bytes = written as usize;
        if status < 0 || bytes == 0 || !bytes.is_multiple_of(size_of::<ProcessorTimes>()) {
            return None;
        }
        for cpu in buffer.get(..bytes / size_of::<ProcessorTimes>())? {
            // 内核时间已包含空闲时间，只有计算忙碌时间时才扣除空闲部分。
            times.total += cpu.kernel + cpu.user;
            times.idle += cpu.idle;
        }
    }
    (groups != 0).then_some(times)
}

/// 只读取 SYSTEM_PROCESS_INFORMATION 至 PID 的前缀。目标系统上私有工作集在
/// 偏移 8，创建、用户和内核时间在偏移 32、40、48，均位于 SDK 的 Reserved1 内。
#[repr(C)]
struct ProcessHeader {
    next: u32,
    _threads: u32,
    private_working_set: u64,
    _reserved: [u64; 2],
    created: u64,
    user: u64,
    kernel: u64,
    image: UNICODE_STRING,
    _priority: i32,
    pid: usize,
}

/// 名称借用本帧快照，只有进入排行榜后才转换和分配字符串。
struct Process<'a> {
    id: (u32, u64),
    ticks: u64,
    bytes: u64,
    name: &'a [u16],
}

impl Process<'_> {
    /// PID 和创建时间必须同时匹配，不能把已退出进程的累计时间算到新进程。
    fn ticks_since(&self, previous: &HashMap<(u32, u64), u64>) -> Option<u64> {
        self.ticks.checked_sub(*previous.get(&self.id)?)
    }
}

/// 进程和线程数可能在查询间变化；按返回长度预留余量并限制重试次数。
fn process_snapshot(buffer: &mut Vec<u64>) -> Option<Vec<Process<'_>>> {
    for _ in 0..4 {
        let size = u32::try_from(size_of_val(buffer.as_slice())).ok()?;
        let mut written = 0;
        // 安全性：u64 缓冲区符合 x64 对齐，传入的字节数不超过已初始化的存储区。
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_PROCESS_INFORMATION,
                buffer.as_mut_ptr().cast(),
                size,
                &mut written,
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH {
            let bytes = written.max(size).checked_add(64 * 1024)?;
            let words = (bytes as usize).div_ceil(size_of::<u64>());
            buffer.try_reserve_exact(words - buffer.len()).ok()?;
            buffer.resize(words, 0);
            continue;
        }
        if status < 0 || written > size || written % 2 != 0 {
            return None;
        }
        // 安全性：仅借用已验证范围内的偶数字节；u64 的对齐满足 u16。
        let data = unsafe {
            std::slice::from_raw_parts(buffer.as_ptr().cast::<u16>(), written as usize / 2)
        };
        return parse_processes(data);
    }
    None
}

/// 按记录边界检查变长快照。名称指针只用于计算偏移，绝不直接解引用。
fn parse_processes(mut data: &[u16]) -> Option<Vec<Process<'_>>> {
    let mut processes = Vec::new();
    loop {
        let prefix = data.get(..size_of::<ProcessHeader>() / 2)?;
        // 安全性：前缀长度已校验，仅读取整数和原始指针，不要求源地址对齐。
        let header = unsafe { prefix.as_ptr().cast::<ProcessHeader>().read_unaligned() };
        let size = match header.next {
            0 => size_of_val(data),
            next => next as usize,
        };
        if size < size_of::<ProcessHeader>() || size % 2 != 0 {
            return None;
        }
        let (record, rest) = data.split_at_checked(size / 2)?;
        // PID 0 是空闲进程，不参与两榜。
        if header.pid != 0 {
            let image = header.image;
            let name = if image.Length == 0 {
                &[][..]
            } else {
                let offset = (image.Buffer as usize).checked_sub(record.as_ptr() as usize)?;
                if offset % 2 != 0 || image.Length % 2 != 0 || image.Length > image.MaximumLength {
                    return None;
                }
                record.get(offset / 2..)?.get(..image.Length as usize / 2)?
            };
            processes.push(Process {
                id: (u32::try_from(header.pid).ok()?, header.created),
                ticks: header.user.checked_add(header.kernel)?,
                bytes: header.private_working_set,
                name,
            });
        }
        if header.next == 0 {
            return Some(processes);
        }
        data = rest;
    }
}

/// 先按原始数值取前十，再换算百分比。同值按 PID 排序，避免每帧顺序变化。
fn top_ten(
    processes: &[Process<'_>],
    total: u64,
    value: impl Fn(&Process<'_>) -> Option<u64>,
) -> Vec<Row> {
    let mut scores: Vec<_> = processes
        .iter()
        .filter_map(|p| Some((value(p)?, p)))
        .collect();
    let order = |(score, p): &(u64, &Process<'_>)| (Reverse(*score), p.id.0);
    if scores.len() > 10 {
        scores.select_nth_unstable_by_key(10, order);
        scores.truncate(10);
    }
    scores.sort_unstable_by_key(order);
    scores
        .into_iter()
        .filter_map(|(score, p)| {
            let pid = p.id.0;
            Some(Row {
                pid,
                percent: percent(score, total)?,
                bytes: p.bytes,
                name: if p.name.is_empty() {
                    format!("PID {pid}")
                } else {
                    String::from_utf16_lossy(p.name)
                },
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 常驻采样既不创建进程历史，也不给两榜分配行空间。
    #[test]
    fn bar_sampling_has_no_process_state() {
        let mut sampler = Sampler::default();
        for _ in 0..2 {
            let sample = sampler.sample();
            assert!(sampler.processes.is_none());
            assert_eq!(sample.cpu_rows.capacity(), 0);
            assert_eq!(sample.memory_rows.capacity(), 0);
        }
    }

    /// 监控条秒级读数落在榜单的两次读数之间，不能截短榜单的整机分母。
    #[test]
    fn cpu_windows_are_independent_and_require_valid_deltas() {
        let mut bar = Sampler::default();
        let mut panel = Sampler::for_panel();
        let times = |total, idle| Some(CpuTimes { total, idle });
        assert_eq!(bar.update_cpu(times(100, 60)), None);
        assert_eq!(panel.update_cpu(times(190, 120)), None);
        assert_eq!(bar.update_cpu(times(200, 130)), Some((30, 100)));
        assert_eq!(panel.update_cpu(times(210, 136)), Some((4, 20)));
        // 总时间未增长、空闲增量超过总增量或缺了一帧，都不能产生有效占比。
        assert_eq!(panel.update_cpu(times(210, 136)), None);
        assert_eq!(panel.update_cpu(times(220, 147)), None);
        assert_eq!(panel.update_cpu(None), None);
        assert_eq!(panel.update_cpu(times(250, 160)), None);
    }

    /// PID 复用和计时回退都不参与 CPU 排名；同值跨过第十名时优先保留小 PID。
    #[test]
    fn cpu_ranking_checks_identity_and_breaks_ties_by_pid() {
        let previous = (1..=13).map(|pid| ((pid, 42), 30)).collect();
        let data: Vec<_> = (1..=13)
            .rev()
            .map(|pid| Process {
                id: (pid, if pid == 1 { 43 } else { 42 }),
                ticks: if pid == 2 { 10 } else { 50 },
                bytes: 0,
                name: &[],
            })
            .collect();
        let rows = top_ten(&data, 200, |p| p.ticks_since(&previous));
        assert!(rows.iter().map(|row| row.pid).eq(3..=12));
        assert!(rows.iter().all(|row| row.percent == 10.0));
    }

    /// 百分比使用整机分母，不能按前十进程总和归一化。
    #[test]
    fn ranks_only_the_ten_largest() {
        let data: Vec<_> = (1..=12)
            .map(|pid| Process {
                id: (pid, 42),
                name: &[],
                ticks: 0,
                bytes: pid as u64 * 25,
            })
            .collect();
        let rows = top_ten(&data, 1000, |p| Some(p.bytes));
        assert_eq!(rows.len(), 10);
        assert_eq!((rows[0].pid, rows[0].percent, rows[9].pid), (12, 30.0, 3));
        assert!(rows.windows(2).all(|r| r[0].percent >= r[1].percent));
        assert!(percent(4, 0).is_none());
    }

    /// 首帧无 CPU 基线，第二帧的每个榜单应有真实的进程标识及有效占比。
    #[test]
    fn collects_live_processes() {
        let mut sampler = Sampler::for_panel();
        let first = sampler.sample();
        assert!(first.cpu.is_none());
        assert!(first.cpu_rows.is_empty());
        assert_eq!(first.memory_rows.len(), 10);
        std::thread::sleep(std::time::Duration::from_millis(180));
        let s = sampler.sample();
        for value in [s.cpu, s.memory] {
            assert!((0.0..=100.0).contains(&value.unwrap()));
        }
        for rows in [s.cpu_rows, s.memory_rows] {
            assert_eq!(rows.len(), 10);
            assert!(rows.iter().all(|r| r.pid != 0 && !r.name.is_empty()));
            assert!(rows.windows(2).all(|r| r[0].percent >= r[1].percent));
        }
    }
}

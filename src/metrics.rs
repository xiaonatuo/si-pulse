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

/// 复用对齐的快照缓冲区。进程标识包含创建时间，避免 PID 复用造成错误差分。
pub struct Sampler {
    buffer: Vec<u64>,
    previous_cpu: Option<CpuTimes>,
    previous_processes: HashMap<(u32, u64), u64>,
}

impl Sampler {
    /// 首帧即可显示内存；CPU 需要两次相邻的有效采样。
    pub fn new() -> Self {
        Self {
            buffer: vec![0; 128 * 1024],
            previous_cpu: None,
            previous_processes: HashMap::new(),
        }
    }

    /// 每次仅查询一份进程快照，不打开进程句柄，也不假设定时器精确间隔一秒。
    pub fn sample(&mut self) -> Sample {
        let now = cpu_times();
        let processes = process_snapshot(&mut self.buffer);
        let memory = physical_memory();
        let cpu = now.zip(self.previous_cpu).and_then(|(now, last)| {
            let total = now.total.checked_sub(last.total)?;
            let idle = now.idle.checked_sub(last.idle)?;
            Some((total.checked_sub(idle)?, total))
        });
        self.previous_cpu = now;
        let mut sample = Sample {
            cpu: cpu.and_then(|(used, total)| percent(used, total)),
            memory: memory.and_then(|(used, total)| percent(used, total)),
            ..Sample::default()
        };

        // 快照失败时保留系统指标，丢弃旧进程基线，防止跨帧差分。
        let Some(processes) = processes else {
            self.previous_processes.clear();
            return sample;
        };
        if let Some((_, total)) = cpu {
            sample.cpu_rows = top_ten(&processes, total, |p| {
                p.ticks.checked_sub(*self.previous_processes.get(&p.id)?)
            });
        }
        if let Some((_, total)) = memory {
            sample.memory_rows = top_ten(&processes, total, |p| Some(p.bytes));
        }
        self.previous_processes.clear();
        self.previous_processes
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
        let mut sampler = Sampler::new();
        assert!(sampler.sample().cpu.is_none());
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

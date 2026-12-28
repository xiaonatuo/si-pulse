# SiPulse

**简体中文** · [English](README.en.md)

SiPulse 在 Windows 任务栏上显示 CPU 和物理内存占用率，每秒刷新。平时只显示两组图标和百分比，单击即可查看占用最高的 10 个进程。

![SiPulse 任务栏截图：CPU 64%，内存 62%](docs/images/taskbar.png)

<img src="docs/images/top-processes.png" width="744" alt="深色模式下的 CPU 排行和浅色模式下的内存排行，使用示例数据">

*左：CPU 占用前十。右：内存占用前十。进程数据为示例。*

> **测试范围：** 仅在 Windows 11 24H2 x64 上测试过。其他 Windows 版本及其他操作系统均未测试。

## 特性

- **轻量易用**：用 Rust 和原生 Win32 API 编写，单个 `SiPulse.exe` 即可运行，无需安装或预先配置。
- **进程排行**：显示进程名、进程 ID（PID）和占比。内存按私有工作集排名，另列占用大小。单击另一项直接切换，列表失去焦点时收起。
- **多屏任务栏**：拖入主屏或副屏任务栏，松手位置决定优先靠左或靠右。空间不足时自动换侧，两侧都放不下时贴在任务栏上方。
- **独立悬浮**：在任务栏外松手，监控条吸附到最近的工作区边缘，左右竖排、上下横排。
- **深浅主题**：任务栏内背景透明。悬浮窗和排行默认跟随系统主题，悬浮背景可单独设置颜色和透明度。

## 体积与资源占用

| x64 发布版大小 | 平均 CPU 占用 | 平均内存工作集 | 平均专用字节数 |
|---:|---:|---:|---:|
| 415 KiB | 0.11% | 30.78 MiB | 8.42 MiB |

在一台有 8 个逻辑处理器的电脑上，仅显示任务栏监控条，连续采样 30 秒。CPU 占比按整机计算，实际占用随硬件和系统负载变化。

## 使用

双击 `SiPulse.exe`，监控条默认出现在主屏任务栏右侧。右键监控条或通知区图标可调整位置、外观和开机自启。隐藏后暂停采样，双击通知区图标即可恢复。

设置保存在 `HKCU\Software\SiPulse`。开机自启仅对当前用户生效，默认关闭。移动程序前请先关闭自启，再从新位置启用。

## 从源码构建

在 Windows 上安装稳定版 Rust（MSVC x64）、Visual Studio C++ 构建工具和 Windows SDK。在项目根目录打开 PowerShell：

```powershell
$target = 'x86_64-pc-windows-msvc'
$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'
cargo test --release --locked --target $target -- --test-threads=1
cargo build --release --locked --target $target
```

构建产物：`target\x86_64-pc-windows-msvc\release\SiPulse.exe`，可单独复制运行。

## 许可证

[MIT](LICENSE)

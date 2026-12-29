# SiPulse

**简体中文** · [English](README.en.md)

SiPulse 在 Windows 任务栏上显示 CPU 和物理内存占用率，每秒刷新。平时只显示两组图标和百分比，单击即可查看占用最高的 10 个进程。

![SiPulse 任务栏截图：CPU 64%，内存 62%](docs/images/taskbar.png)

<img src="docs/images/top-processes.png" width="744" alt="深色模式下的 CPU 排行和浅色模式下的内存排行，使用示例数据">

*左：CPU 占用前十。右：内存占用前十。进程数据为示例。*

> **测试范围：** 仅在 Windows 11 24H2 x64 上测试过。其他 Windows 版本及其他操作系统均未测试。

## 特性

- **轻量**：单个 EXE 仅 420 KiB，免安装。
- **低资源占用**：任务栏常驻实测 30 秒，平均占用 0.03% CPU 和 2.7 MiB 内存（专用工作集）。
- **多屏适配**：支持主屏和副屏任务栏，自动避让图标和通知区。
- **深浅主题适配**：监控条和进程排行默认随系统切换配色。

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

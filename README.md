# SiPulse

**简体中文** · [English](README.en.md)

SiPulse 在 Windows 任务栏上显示 CPU 和物理内存占用率，每秒刷新。平时只显示两组图标和百分比，单击即可查看占用最高的 10 个进程。

![SiPulse 任务栏截图：CPU 64%，内存 62%](docs/images/taskbar.png)

<img src="docs/images/top-processes.png" width="744" alt="深色模式下的 CPU 排行和浅色模式下的内存排行，使用示例数据">

*左：CPU 占用前十。右：内存占用前十。进程数据为示例。*

> **测试范围：** 仅在 Windows 11 24H2 x64 上测试过。其他 Windows 版本及其他操作系统均未测试。

## 特性

- **轻量**：单个 EXE 仅 444.5 KiB，免安装。
- **低资源占用**：任务栏常驻实测 30 秒，平均占用 0.03% CPU 和 2.1 MiB 内存（专用工作集）。
- **多屏适配**：支持主屏和副屏任务栏，自动避让图标和通知区。
- **深浅主题适配**：监控条和进程排行默认随系统切换配色。

## 使用

[下载 SiPulse.exe](https://github.com/xiaonatuo/si-pulse/releases/latest/download/SiPulse.exe) 后双击运行，监控条默认出现在主屏任务栏右侧。右键监控条或通知区图标可调整位置、外观和开机自启。隐藏后暂停采样，双击通知区图标即可恢复。

将监控条拖入任务栏，监控条会水平跟随鼠标，松手后滑到空位。没有足够空间时，它会移到任务栏上方。拖出任务栏即恢复悬浮，松手后贴靠最近的工作区边缘。

修改显示设置时，SiPulse 会将偏好保存到 `%USERPROFILE%\.SiPulse\settings.bin`。退出后删除 `.SiPulse` 文件夹即可重置显示设置。

开机自启使用当前用户的 Windows 启动项，默认关闭。移动或删除程序前请先关闭自启，移动后可在新位置重新启用。

> **为什么 CPU 占用率有时与任务管理器不同？**
>
> SiPulse 显示的是相邻两次采样之间的平均 CPU 占用率。即使两个程序都每秒刷新，采样时刻也可能错开。负载快速变化时，同一时刻看到的两个读数就可能相差较大。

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

# SiPulse

**简体中文** · [English](README.en.md)

SiPulse 在 Windows 任务栏上显示 CPU 和物理内存占用率，每秒刷新。平时只显示两组图标和百分比，单击即可查看占用最高的 10 个进程。

![SiPulse 任务栏截图：CPU 64%，内存 62%](docs/images/taskbar.png)

<img src="docs/images/top-processes.png" width="744" alt="深色模式下的 CPU 排行和浅色模式下的内存排行，使用示例数据">

*左：CPU 占用前十。右：内存占用前十。进程数据为示例。*

> **测试范围：** 仅在 Windows 11 24H2 x64 上测试过。其他 Windows 版本及其他操作系统均未测试。

## 特性

- **单文件运行**：用 Rust 和原生 Win32 API 编写，x64 发布版约 420 KiB，无需安装或预先配置。
- **资源占用**：同机离屏测试 30 秒，监控条采样和绘制消耗的 CPU 周期较[优化前](https://github.com/xiaonatuo/si-pulse/commit/f0814c02297d8f4bc39ad1def0c1208fe9138f8a)减少约 83%，平均工作集从 11.53 MiB 降至 10.33 MiB。测试不含任务栏定位和通知区开销。
- **按需采样**：只在查看排行时读取进程数据，收起后释放缓存。监控条画面不变时跳过重绘。
- **进程排行**：显示进程名、进程 ID（PID）和占比。内存排行立即显示，按私有工作集排序并列出用量。首次打开 CPU 排行需约 0.2 秒采样。单击另一项切换，列表失去焦点时收起。
- **多屏任务栏**：拖入主屏或副屏任务栏，松手位置决定优先靠左或靠右。空间不足时自动换侧，两侧都放不下时贴在任务栏上方。
- **独立悬浮**：在任务栏外松手，监控条吸附到最近的工作区边缘，左右竖排、上下横排。
- **深浅主题**：任务栏内背景透明。悬浮窗和排行默认跟随系统主题，悬浮背景可单独设置颜色和透明度。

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

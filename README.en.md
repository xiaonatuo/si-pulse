# SiPulse

[简体中文](README.md) · **English**

SiPulse shows CPU and physical memory usage on the Windows taskbar, updated every second. The display is just two icons and two percentages. Click either metric to see the ten processes using the most CPU or memory.

![SiPulse on the Windows taskbar showing 64% CPU and 62% memory usage](docs/images/taskbar.png)

<img src="docs/images/top-processes.png" width="744" alt="CPU usage in dark mode and memory usage in light mode, shown with sample process data">

*Top processes by CPU (left) and memory (right). The lists use sample data.*

> **Tested only on Windows 11 24H2 x64.** Other Windows versions and operating systems have not been tested.

## Features

- **Lightweight:** A single 444.5 KiB executable, no installation required.
- **Low resource use:** SiPulse averaged 0.03% CPU and a 2.1 MiB private working set in a 30-second taskbar test.
- **Multi-monitor support:** Automatically avoids icons and the notification area on primary and secondary taskbars.
- **Light and dark themes:** The monitor and process lists follow the Windows theme by default.

## Usage

[Download SiPulse.exe](https://github.com/xiaonatuo/si-pulse/releases/latest/download/SiPulse.exe) and double-click it to run. By default, the monitor appears on the right side of the primary taskbar. Right-click it or its notification area icon to change the position, appearance, or startup settings. Hiding the monitor pauses sampling. Double-click the notification area icon to bring it back.

On the taskbar, the monitor follows the pointer horizontally as you drag it. When released, it slides into an open space or moves above the taskbar if there’s no room. Drag it off the taskbar to float it, then release it to snap to the nearest edge of the work area.

The interface is in Chinese. SiPulse saves display preferences to `%USERPROFILE%\.SiPulse\settings.bin` when you change them. To reset them, exit SiPulse and delete the `.SiPulse` folder.

Launch at sign-in (`开机自启`) uses a separate Windows startup entry for the current user and is off by default. Turn it off before moving or deleting the executable. After a move, you can re-enable it from the new location.

> **Why do SiPulse and Task Manager sometimes show different CPU usage percentages?**
>
> SiPulse shows average CPU usage between consecutive samples. Even if both apps refresh once a second, they may sample at different times. When CPU load changes rapidly, the two readings can differ noticeably.

## Build from source

On Windows, install stable Rust (MSVC x64), the Visual Studio C++ Build Tools, and the Windows SDK. Run these commands in PowerShell from the project root:

```powershell
$target = 'x86_64-pc-windows-msvc'
$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS = '-C target-feature=+crt-static'
cargo test --release --locked --target $target -- --test-threads=1
cargo build --release --locked --target $target
```

The standalone executable is `target\x86_64-pc-windows-msvc\release\SiPulse.exe`.

## License

[MIT](LICENSE)

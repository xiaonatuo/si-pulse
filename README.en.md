# SiPulse

[简体中文](README.md) · **English**

SiPulse shows CPU and physical memory usage on the Windows taskbar, updated every second. The display is just two icons and two percentages. Click either metric to see the ten processes using the most CPU or memory.

![SiPulse on the Windows taskbar showing 64% CPU and 62% memory usage](docs/images/taskbar.png)

<img src="docs/images/top-processes.png" width="744" alt="CPU usage in dark mode and memory usage in light mode, shown with sample process data">

*Top processes by CPU (left) and memory (right). The lists use sample data.*

> **Tested only on Windows 11 24H2 x64.** Other Windows versions and operating systems have not been tested.

## Features

- **Single executable:** Built with Rust and the native Win32 API. The x64 release is about 420 KiB and needs no installation or setup.
- **Resource use:** In a 30-second offscreen test on the same PC, sampling and drawing the monitor used about 83% fewer CPU cycles than in the [previous version](https://github.com/xiaonatuo/si-pulse/commit/f0814c02297d8f4bc39ad1def0c1208fe9138f8a). The average working set fell from 11.53 to 10.33 MiB. The test excluded taskbar placement and the notification area.
- **On-demand sampling:** SiPulse reads process data only while a list is open and releases the cache when it closes. It skips redraws when the display is unchanged.
- **Process lists:** See names, process IDs (PIDs), and usage percentages. The memory list immediately shows each process’s private working set, largest first. The first CPU ranking takes about 0.2 seconds to sample. Click the other metric to switch lists. The list closes when it loses focus.
- **Multiple monitors:** Drop the monitor on a taskbar to choose a display and a preferred side. If that side is full, SiPulse tries the other side, then moves just above the taskbar.
- **Floating mode:** Drop the monitor outside the taskbar to snap it to the nearest edge of the work area. It stacks vertically on the sides and runs horizontally along the top or bottom.
- **Light and dark themes:** The taskbar background is transparent. The floating monitor and process lists follow the system theme by default. You can customize the floating background color and transparency.

## Usage

Double-click `SiPulse.exe`. By default, the monitor appears on the right side of the primary taskbar. Right-click it or its notification area icon to change the position, appearance, or startup settings. Hiding the monitor pauses sampling. Double-click the notification area icon to bring it back.

The interface is in Chinese. Preferences are stored in `HKCU\Software\SiPulse`. Launch at sign-in (`开机自启`) applies to the current user and is off by default. Before moving the executable, turn it off and then re-enable it from the new location.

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

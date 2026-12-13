# SlimFrames

[![CI](https://github.com/AgentNoobff/SlimFrames/actions/workflows/ci.yml/badge.svg)](https://github.com/AgentNoobff/SlimFrames/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/AgentNoobff/SlimFrames)](https://github.com/AgentNoobff/SlimFrames/releases/latest)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Platform](https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20x64-0078D6)

A lightweight, headless Windows screen recorder and instant replay daemon in a ~1.3 MB standalone executable. Built in Rust as a minimal OBS and ShadowPlay alternative for low-end PCs, laptops, and integrated graphics (such as Intel UHD / QuickSync), SlimFrames runs silently in the system tray with no preview window, browser panels, or OpenGL UI loop.

## Quick Start

1. Download `slimframes.exe` from [GitHub Releases](https://github.com/AgentNoobff/SlimFrames/releases/latest).
2. Run `slimframes.exe` (no installer or Visual C++ Redistributable required).
3. Press `Alt+H` at any time to save the last 30 seconds as an MP4, or `Ctrl+Alt+R` to start and stop a full recording.

Videos are saved to `%USERPROFILE%\Videos` by default.

## Why SlimFrames

Most desktop recorders ship full studio interfaces, plugin runtimes, and live preview canvases that consume extra VRAM, CPU cycles, and disk space even when you only want instant replay or simple gameplay clips. SlimFrames keeps only the Windows capture and hardware encode path.

| Aspect | SlimFrames | Full Studio Recorders |
| --- | --- | --- |
| Distribution | Single ~1.3 MB `.exe` (static CRT) | Multi-hundred MB installer and dependencies |
| Interface | Native Win32 tray menu (`HWND_MESSAGE`) | Full GUI window with live preview rendering |
| Frame pipeline | DXGI / WGC texture directly to `ID3D11VideoProcessor` NV12 | Scene compositor with multiple sources and shaders |
| Replay + recording | Shares one active hardware encode session | Often duplicates work or stays heavy in background |
| Game scheduling | Optional normal CPU and GPU priority (`game_priority`) | Can compete with games when GPU-bound |

## Features

- **Low-overhead background daemon** uses a hidden Win32 message-only window (`HWND_MESSAGE`), system tray icon, and global hotkeys
- **GPU-resident video pipeline** captures screens and fullscreen games via DXGI Desktop Duplication (falling back to Windows Graphics Capture for individual windows), converts and scales via `ID3D11VideoProcessor`, draws a cached D3D11 cursor quad without GDI GPU interop, and encodes H.264 through Media Foundation (Intel QuickSync, NVIDIA NVENC, AMD AMF, or software fallback)
- **Instant replay and on-demand recording** keeps a rolling 30-second buffer in RAM while allowing full MP4 recordings on the same encoder session with no extra encode pass
- **Game-first priority mode** keeps normal CPU and WDDM GPU scheduling priority by default (`game_priority`) so recording does not starve foreground games
- **System and mic audio** records desktop audio via WASAPI loopback (`48 kHz` stereo AAC-LC) with optional microphone mixing and a built-in limiter
- **Crash-safe MP4 recordings** writes fragmented MP4 during capture and converts to standard seekable MP4 on finish, automatically repairing unfinished files on next launch
- **Capture-excluded feedback** shows a native GDI status pill marked `WDA_EXCLUDEFROMCAPTURE` so notifications never appear in your clips
- **Portable mode** activates automatically whenever a `settings.json` file exists next to `slimframes.exe`

## Default Hotkeys

- `Alt+H` saves the replay buffer (`Replay YYYY-MM-DD HH-MM-SS.mp4`)
- `Ctrl+Alt+R` starts or stops recording (`YYYY-MM-DD HH-MM-SS.mp4`)
- `Ctrl+Alt+P` pauses or resumes an active recording

All hotkeys can be changed or set to `null` in `settings.json` and reloaded live from the tray menu.

## Configuration

Right-click the tray icon and choose **Open Settings (settings.json)** to edit `%APPDATA%\slimframes\settings.json` (or `settings.json` next to `slimframes.exe` in portable mode), then click **Reload Settings**.

| Option | Default | Description |
| --- | --- | --- |
| `auto_replay` | `true` | Start the replay buffer on launch |
| `replay_seconds` | `30` | Replay buffer length in seconds (`5` to `600`) |
| `output_dir` | `%USERPROFILE%\Videos` | Folder where recordings and replays are saved |
| `fps` | `60` | Target frame rate (`1` to `240`) |
| `resolution` | `"P1080"` | Output height (`"Native"`, `"P1440"`, `"P1080"`, or `"P720"`) |
| `keyframe_interval` | `2` | Seconds between keyframes (`1` or `2`) |
| `quality` | `"Medium"` | Bitrate preset (`"Low"`, `"Medium"`, or `"High"`) |
| `stretch_16_9` | `false` | Stretch narrower sources to fill a 16:9 canvas |
| `cursor` | `true` | Draw the mouse cursor in captures |
| `cfr` | `false` | Emit keepalive frames at constant cadence instead of VFR |
| `game_priority` | `true` | Keep normal process and GPU priority so games are not preempted |
| `system_audio` | `true` | Capture desktop audio via WASAPI loopback |
| `system_volume` | `1.0` | System audio gain (`0.0` to `2.0`) |
| `system_device` | `null` | Specific render device ID, or `null` for Windows default |
| `mic` | `false` | Capture microphone audio |
| `mic_volume` | `1.0` | Microphone gain (`0.0` to `2.0`) |
| `mic_device` | `null` | Specific capture device ID, or `null` for Windows default |
| `source` | `{"type": "primary_monitor"}` | Capture target (`primary_monitor`, `monitor` with `index`, or `window` with `title_contains`) |
| `region` | `null` | Optional crop rectangle (`{"x", "y", "width", "height"}`) |
| `flash_hud` | `true` | Show the capture-excluded status pill |
| `toast_notifications` | `false` | Show Windows toast notifications on save |
| `hotkeys` | `Alt+H`, `Ctrl+Alt+R`, `Ctrl+Alt+P` | Global shortcuts for `save_replay`, `record`, `pause`, and `replay` |

## FAQ

**Does it work on integrated GPUs like Intel UHD Graphics?**
Yes. SlimFrames uses `ID3D11VideoProcessor` for GPU color conversion and scaling alongside Media Foundation hardware H.264 encoders such as Intel QuickSync, keeping 3D shader overhead low on integrated GPUs and quad-core CPUs.

**Does it work with NVIDIA and AMD GPUs too?**
Yes. Any Direct3D 11 GPU with a Media Foundation hardware H.264 encoder (QuickSync, NVENC, or AMF) is used automatically, falling back to the built-in Windows software H.264 encoder if none is exposed.

**Can it record exclusive fullscreen games?**
Yes. Monitor capture uses DXGI Desktop Duplication, and window capture automatically switches to DXGI Desktop Duplication whenever the target window fills its screen.

**What happens if SlimFrames or Windows crashes while recording?**
Recordings are written as fragmented MP4 during capture and converted in place to standard MP4 when stopped. If a recording is interrupted mid-write, SlimFrames repairs it up to the last complete fragment the next time it starts.

## Building from Source

SlimFrames requires Windows 10 or 11 (x86_64) and the `stable-x86_64-pc-windows-msvc` Rust toolchain pinned in [rust-toolchain.toml](rust-toolchain.toml).

```powershell
cargo test --locked
cargo build --release --locked
```

The release executable is written to `target\release\slimframes.exe`.

To run a headless capture and replay smoke test without launching the tray daemon, pass `--selftest` followed by duration in seconds, output path, and optional flags (`pause`, `720`, `replay`, `cfr`, `region`, `window=TEXT`).

```powershell
.\target\release\slimframes.exe --selftest 4 .\selftest.mp4 replay
```

## Contributing

Bug reports, feature suggestions, and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) before opening a PR.

## License

Licensed under the MIT License. See [LICENSE](LICENSE).

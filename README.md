<div align="center">

<img src="assets/icon.png" width="84" alt="SlimFrames icon" />

# SlimFrames

[Website](https://slimframes.antardip.dev/) · [Download for Windows](https://github.com/AgentNoobff/SlimFrames/releases/latest/download/slimframes.exe) · [Quick start guide](https://slimframes.antardip.dev/guide.html)

**The lightest screen recorder I could build for Windows.**

I play on integrated graphics. I wanted to save a good play without keeping a live preview running in the background. SlimFrames runs in the tray as a single 2.1 MB executable. Press `Alt+H` to save the last 30 seconds. The settings window only opens when you need it.

In my [1080p60 replay test](#comparison), SlimFrames used 3.3% CPU compared with 6.46% for OBS Studio on the same Core i3.

[![CI](https://github.com/AgentNoobff/SlimFrames/actions/workflows/ci.yml/badge.svg)](https://github.com/AgentNoobff/SlimFrames/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/AgentNoobff/SlimFrames)](https://github.com/AgentNoobff/SlimFrames/releases/latest)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Platform](https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20x64-0078D6)

</div>

## Quick Start

1. Download `slimframes.exe` from [GitHub Releases](https://github.com/AgentNoobff/SlimFrames/releases/latest).
2. Run `slimframes.exe` (no installer or Visual C++ Redistributable required).
3. Press `Alt+H` at any time to save the last 30 seconds as an MP4, or `Ctrl+Alt+R` to start and stop a full recording.

Videos are saved to `%USERPROFILE%\Videos` by default.

## Tray Interface

SlimFrames stays out of the way in the Windows notification area. The tray icon indicates the current state at a glance, and clicking it opens the menu with live recording timers, quick toggles for codec, quality, audio, and game capture, update checks, and access to the settings window.

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/tray-states-dark.png" />
  <img src="assets/tray-states.png" alt="SlimFrames tray icon states" />
</picture>

</div>

<div align="center">

<table>
  <thead>
    <tr>
      <th align="center">Replay Buffer Active</th>
      <th align="center">Recording Active</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td align="center"><img src="assets/tray-menu-replay.png" alt="Replay buffer tray menu" /></td>
      <td align="center"><img src="assets/tray-menu-recording.png" alt="Recording tray menu" /></td>
    </tr>
  </tbody>
</table>

</div>

## Settings Window

Clicking **Settings...** in the tray menu opens an on-demand native Direct2D settings window (`Ctrl+F` search, monitor and window source selection, interactive region crop overlay, hardware encoder and GPU routing controls, audio device pickers, game capture safe-list management, and live hotkey capture). Closing the window frees its UI resources while the tray daemon continues running.

<div align="center">

<table>
  <thead>
    <tr>
      <th align="center">General</th>
      <th align="center">Source</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td align="center"><img src="assets/settings-general.png" width="420" alt="SlimFrames General settings" /></td>
      <td align="center"><img src="assets/settings-source.png" width="420" alt="SlimFrames Source settings" /></td>
    </tr>
  </tbody>
</table>

<table>
  <thead>
    <tr>
      <th align="center">Video</th>
      <th align="center">Game Capture</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td align="center"><img src="assets/settings-video.png" width="420" alt="SlimFrames Video settings" /></td>
      <td align="center"><img src="assets/settings-game-capture.png" width="420" alt="SlimFrames Game Capture settings" /></td>
    </tr>
  </tbody>
</table>

</div>

## Comparison

Measured on Windows 11 with an Intel Core i3-8100 (4C/4T) and Intel UHD Graphics 630 at `1080p60` using identical settings in both apps (Intel QuickSync H.264, `12000` kbps VBR, `2`s keyframe interval, `0` B-frames, `48 kHz` WASAPI desktop audio, and a full `30`-second RAM replay buffer).

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/resource-usage-dark.png" />
  <img src="assets/resource-usage.png" alt="SlimFrames vs OBS Studio resource usage comparison at 1080p60" />
</picture>

</div>

<div align="center">

<table>
  <thead>
    <tr>
      <th align="left">Metric (1080p60 QuickSync, 12 Mbps VBR)</th>
      <th align="left">SlimFrames</th>
      <th align="left">OBS Studio 32.1.1</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td>Binary / install footprint</td>
      <td>~2.1 MB single <code>.exe</code></td>
      <td>Full studio install + browser runtime</td>
    </tr>
    <tr>
      <td>Idle CPU / RAM / GPU 3D</td>
      <td>0.00% / 19.6 MB / 0.0%</td>
      <td>2.51% / 152.4 MB / 8.2%</td>
    </tr>
    <tr>
      <td>Replay Buffer (30s full) CPU / RAM / GPU 3D</td>
      <td>3.30% / 221.6 MB / 21.3%</td>
      <td>6.46% / 207.6 MB / 44.3%</td>
    </tr>
    <tr>
      <td>Recording + Replay (60 fps) CPU / RAM / GPU 3D</td>
      <td>4.21% / 228.3 MB / 17.5%</td>
      <td>5.10% / 210.3 MB / 42.4%</td>
    </tr>
  </tbody>
</table>

</div>

With identical hardware settings (measured on `v0.1.0`), SlimFrames uses roughly half the CPU and half the 3D GPU overhead during replay buffering and eliminates idle background draw completely. Active replay RAM is slightly higher (~14 MB) because SlimFrames keeps a pre-allocated D3D11 NV12 ring on shared iGPU memory plus the full 30-second 12 Mbps packet ring in RAM. Starting a full MP4 recording on top of the active replay buffer reuses the same hardware encode session, adding roughly 0.9% CPU and 6.7 MB RAM.

## Architecture

Most desktop recorders run a full scene compositor and live preview canvas even when you only want background replay clips. SlimFrames keeps video frames in GPU memory from capture straight into the hardware encoder (NVENC, AMF, QuickSync/oneVPL, or Media Foundation), sharing the resulting H.264, HEVC, or AV1 packets between the RAM replay ring and the file muxer.

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/pipeline-dark.png" />
  <img src="assets/pipeline.png" alt="SlimFrames zero-readback GPU capture and encode pipeline" />
</picture>

</div>

## Features

- **Low-overhead background daemon** uses a hidden Win32 message-only window (`HWND_MESSAGE`), system tray icon, global hotkeys, and an on-demand Direct2D settings window
- **GPU-resident video pipeline** captures screens via DXGI Desktop Duplication, individual windows via Windows Graphics Capture, and supported OpenGL and Direct3D 10/11/12 games directly in-process via fast game capture, converts and scales via `ID3D11VideoProcessor` (with a pipelined staging bridge on multi-GPU setups), draws a cached D3D11 cursor quad without GDI GPU interop, and encodes H.264, HEVC, or AV1 through native NVIDIA NVENC, AMD AMF, Intel QuickSync or oneVPL VDEnc, or Media Foundation encoders (with automatic H.264 fallback)
- **Instant replay and on-demand recording** keeps a rolling 5 to 600 second buffer in RAM while allowing full MP4 recordings on the same encoder session with no extra encode pass
- **Game-first priority mode** keeps normal CPU and WDDM GPU scheduling priority by default (`game_priority`) so recording does not starve foreground games
- **System and mic audio** records desktop audio via WASAPI loopback (`48 kHz` stereo AAC-LC) with optional microphone mixing, per-device selection, separate MP4 audio tracks, and a built-in limiter
- **Crash-safe H.264 recordings** writes fragmented MP4 during H.264 capture and converts to standard seekable MP4 on finish, automatically repairing unfinished files on next launch (HEVC and AV1 write standard MP4 directly)
- **Capture-excluded feedback and updates** shows a native GDI status pill and update prompt marked `WDA_EXCLUDEFROMCAPTURE` so notifications never appear in your clips, with automatic GitHub release checks and self-updating (`auto_update`)
- **Portable mode** activates automatically whenever a `settings.json` file exists next to `slimframes.exe`

## Default Hotkeys

- `Alt+H` saves the replay buffer (`Replay YYYY-MM-DD HH-MM-SS.mp4`)
- `Ctrl+Alt+R` starts or stops recording (`YYYY-MM-DD HH-MM-SS.mp4`)
- `Ctrl+Alt+P` pauses or resumes an active recording

All hotkeys can be changed or set to `null` in `settings.json` and reloaded live from the tray menu.

## Configuration

Right-click or left-click the tray icon and choose **Settings...** to configure SlimFrames in the native settings UI, or edit `%APPDATA%\slimframes\settings.json` directly (or `settings.json` next to `slimframes.exe` in portable mode). A plain-language reference (`settings-guide.txt`) is generated in the same folder. Click **Reload Settings** in the tray menu after saving manual edits. You can keep `//` line notes inside `settings.json`, though changing options from the GUI or tray menu rewrites the file cleanly and clears custom comments.

| Option | Default | Description |
| --- | --- | --- |
| `auto_replay` | `true` | Start the replay buffer on launch |
| `replay_seconds` | `30` | Replay buffer length in seconds (`5` to `600`) |
| `output_dir` | `%USERPROFILE%\Videos` | Folder where recordings and replays are saved |
| `fps` | `60` | Target frame rate (`1` to `240`) |
| `resolution` | `"P1080"` | Output height (`"Native"`, `"P1440"`, `"P1080"`, or `"P720"`) |
| `keyframe_interval` | `2` | Seconds between keyframes (`1` or `2`) |
| `codec` | `"H264"` | Video encoder (`"H264"`, `"HEVC"`, or `"AV1"`, hardware required for HEVC and AV1) |
| `quality` | `"Medium"` | Preset (`"Low"`, `"Medium"`, `"High"`), custom bitrate (`{"bitrate_kbps": 15000}`), or constant quality (`{"cqp": 22}`) |
| `stretch_16_9` | `false` | Stretch narrower sources to fill a 16:9 canvas |
| `cursor` | `true` | Draw the mouse cursor in captures |
| `cfr` | `false` | Repeat duplicate frames at a constant cadence instead of variable frame rate |
| `game_priority` | `true` | Keep normal process and GPU priority so games are not preempted |
| `intel_fast_encode` | `true` | Legacy alias for enabling Intel QuickSync fixed-function VDEnc in `"auto"` mode |
| `encoder_backend` | `"auto"` | Encoder engine (`"auto"`, `"nvenc"`, `"amf"`, `"qsv"`, or `"mf"`) |
| `encoder_preset` | `"balanced"` | Speed vs quality balance (`"fast"`, `"balanced"`, or `"quality"`) |
| `encoder_gpu` | `"auto"` | Adapter routing policy (`"auto"`, `"display"`, or `"dedicated"`) |
| `game_capture` | `"safe_list"` | In-process fast game capture mode (`"safe_list"`, `"all_games"`, or `"off"`) |
| `game_capture_small_windows` | `true` | Keep fast game capture active with aspect-fit black bars when a game shrinks into a small window |
| `game_capture_apps` | `["javaw.exe"]` | Executable list allowed for automatic hooking in `"safe_list"` monitor capture mode |
| `opengl_capture_mode` | `"auto"` | OpenGL frame transfer method (`"auto"`, `"fast_gpu"`, or `"compatible"`) |
| `system_audio` | `true` | Capture desktop audio via WASAPI loopback |
| `system_volume` | `1.0` | System audio gain (`0.0` to `2.0`) |
| `system_device` | `null` | Specific render device ID, or `null` for Windows default |
| `mic` | `false` | Capture microphone audio |
| `mic_volume` | `1.0` | Microphone gain (`0.0` to `2.0`) |
| `mic_device` | `null` | Specific capture device ID, or `null` for Windows default |
| `audio_tracks` | `"mixed"` | MP4 audio layout (`"mixed"`, `"separate"`, or `"mixed_and_separate"`) |
| `source` | `{"type": "primary_monitor"}` | Capture target (`primary_monitor`, `monitor` with `index`, or `window` with `title_contains`) |
| `region` | `null` | Optional crop rectangle (`{"x", "y", "width", "height"}`) |
| `flash_hud` | `true` | Show the capture-excluded status pill |
| `toast_notifications` | `false` | Show Windows toast notifications on save |
| `auto_update` | `true` | Automatically download and install new releases from GitHub |
| `hotkeys` | `Alt+H`, `Ctrl+Alt+R`, `Ctrl+Alt+P` | Global shortcuts for `save_replay`, `record`, `pause`, and `replay` |

## Game Capture and Performance Settings

Windows screen capture forces extra desktop compositor copies on OpenGL games such as Minecraft Java, which hurts frame rates on integrated GPUs. SlimFrames avoids those extra copies by default while keeping normal desktop capture for everything else.

- **How `game_capture` works** When set to `"safe_list"` (default), SlimFrames activates fast in-process OpenGL and Direct3D 10/11/12 capture automatically whenever an allowed app like `javaw.exe` is focused, or when you explicitly target a window via `source`. Choosing `"all_games"` hooks any compatible foreground OpenGL or Direct3D 10/11/12 game, while `"off"` restricts SlimFrames strictly to Windows capture. Known kernel and user-mode anti-cheat modules and services are detected and skipped automatically.
- **Fullscreen, Alt+Tab, and small windows** During monitor capture, tabbing out of a hooked game returns seamlessly to Desktop Duplication within one or two frames without splitting your MP4 or stopping your replay buffer. When you shrink a hooked game into a small floating window (such as pressing `F11` in Minecraft), `"game_capture_small_windows": true` keeps fast game capture active and fits the game into your output resolution with clean black bars. Setting it to `false` switches back to Windows screen capture so your taskbar and background apps remain visible around the small window.
- **OpenGL transfer (`opengl_capture_mode`)** `"auto"` picks `"fast_gpu"` (Direct3D-OpenGL texture sharing) when supported and falls back to `"compatible"` (buffered transfers). `"fast_gpu"` gives the lowest GPU usage and highest throughput at 1080p on both Intel integrated graphics and NVIDIA/AMD GPUs. `"compatible"` can smooth frame pacing (1% lows) at 720p uncapped FPS on older Intel drivers at the cost of extra memory bandwidth at 1080p.
- **Intel Fast Encode (`intel_fast_encode`) and `game_priority`** Enabling `intel_fast_encode` moves QuickSync H.264 off 3D Execution Units onto Intel's dedicated fixed-function VDEnc engine, and `game_priority` keeps SlimFrames from preempting foreground games on Windows GPU scheduling.

## Codec Guide

Choose the codec from the tray **Codec** submenu or in `settings.json`. Options without a hardware encoder on your GPU stay disabled and fall back to H.264 if configured manually.

| Codec | Best For | Pros | Cons |
| --- | --- | --- | --- |
| **H.264 (AVC)** | Sharing clips (Discord, browsers, phones), long crash-safe recordings, older PCs | Plays everywhere natively with zero extensions, fastest editor timeline scrubbing, supports crash-safe fragmented MP4 recovery, always has a Windows software fallback | Largest files for a given visual quality, softer text and more blocking at lower bitrates or 1440p/4K, highest replay-buffer RAM usage |
| **HEVC (H.265)** | 1440p/4K or high-FPS local recording on GPUs from the last ~10 years (Intel 6th gen+, GTX 950+, RX 400+) | ~25 to 40% smaller files than H.264 at equal visual quality, sharper text and foliage, lowers replay-buffer RAM, available on most integrated GPUs | Built-in Windows players may require the Microsoft Store HEVC Video Extension (VLC/mpv/editors work out of the box), Discord and some browsers may fail to embed, writes standard MP4 without crash recovery, hardware encoder required |
| **AV1** | Archival, YouTube uploads, minimum file size and replay RAM on modern GPUs (RTX 40+, RX 7000+, Intel Arc / Core Ultra) | Best compression (~30 to 50% smaller than H.264, ~15 to 25% smaller than HEVC), royalty-free standard with YouTube and modern browser support, lowest replay-buffer RAM | Requires recent GPU hardware for real-time encoding (no software fallback), heavier decoding on older devices and editors, writes standard MP4 without crash recovery |

## FAQ

**Does it work on integrated GPUs like Intel UHD Graphics?**
Yes. SlimFrames uses `ID3D11VideoProcessor` for GPU color conversion and scaling alongside Media Foundation hardware H.264 encoders such as Intel QuickSync, keeping 3D shader overhead low on integrated GPUs and quad-core CPUs.

**Does it work with NVIDIA and AMD GPUs too?**
Yes. Direct NVIDIA NVENC (`nvEncodeAPI64.dll`), AMD AMF (`amfrt64.dll`), Intel QuickSync/oneVPL VDEnc, and Media Foundation hardware encoders are detected automatically at startup, with multi-GPU staging support for hybrid laptops and Media Foundation / H.264 fallback.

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

To run a headless capture and replay smoke test without launching the tray daemon, pass `--selftest` followed by duration in seconds, output path, and optional flags (`pause`, `720`, `replay`, `cfr`, `region`, `hevc`, `av1`, `cqp=N`, `bitrate=KBPS`, `backend=auto|nvenc|amf|qsv|mf`, `preset=fast|balanced|quality`, `gpu=auto|display|dedicated`, `mic`, `separate`, `both`, `noaudio`, `nocursor`, `nohook`, `hookall`, `pbo`, `interop`, `nosmallhook`, `window=TEXT`).

```powershell
.\slimframes.exe --selftest 4 .\selftest.mp4 replay
```

## Contributing

Bug reports, feature suggestions, and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) before opening a PR.

## License

Licensed under the MIT License. See [LICENSE](LICENSE).

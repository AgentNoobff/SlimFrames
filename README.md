<div align="center">

<img src="assets/icon.png" width="84" alt="SlimFrames icon" />

# SlimFrames

[Website](https://slimframes.antardip.dev/) · [Download for Windows](https://github.com/AgentNoobff/SlimFrames/releases/latest/download/slimframes.exe) · [Quick start guide](https://slimframes.antardip.dev/guide.html)

**The lightest screen recorder for Windows.**

SlimFrames opens Settings on launch and keeps running in the tray when you close the window. Press `Alt+H` to save the last 30 seconds.

In the [1080p60 replay test](#comparison), SlimFrames used 3.3% CPU compared with 6.46% for OBS Studio on the same Core i3.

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

Run `slimframes.exe` again or click **Settings...** in the tray menu to reopen Settings or bring the existing window forward. Use `Ctrl+F` to search for capture sources, cropping, encoders, GPU routing, audio devices, game capture, and hotkeys. Closing the window frees its UI resources and keeps recording and replay buffering active.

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
      <td>Single <code>.exe</code></td>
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
- **Game-first priority mode** keeps capture and encoding at normal priority by default (`game_priority`) so recording does not starve foreground games
- **System and mic audio** records desktop audio via WASAPI loopback (`48 kHz` stereo AAC-LC) with optional microphone mixing, per-device selection, separate MP4 audio tracks, and a built-in limiter
- **Crash-safe H.264 recordings** writes fragmented MP4 during H.264 capture and converts to standard seekable MP4 on finish, automatically repairing unfinished files on next launch (HEVC and AV1 write standard MP4 directly)
- **Capture-excluded feedback and updates** shows a native GDI status pill and update prompt marked `WDA_EXCLUDEFROMCAPTURE` so notifications never appear in your clips, with automatic GitHub release checks and self-updating (`auto_update`)
- **Portable mode** activates automatically whenever a `settings.json` file exists next to `slimframes.exe`. On first run, both modes register SlimFrames in Windows Startup; standard mode copies the EXE to LocalAppData, while portable mode registers it at its current location.

## Default Hotkeys

- `Alt+H` saves the replay buffer (`Replay YYYY-MM-DD HH-MM-SS.mp4`)
- `Ctrl+Alt+R` starts or stops recording (`YYYY-MM-DD HH-MM-SS.mp4`)
- `Ctrl+Alt+P` pauses or resumes an active recording

All hotkeys can be changed or set to `null` in `settings.json` and reloaded live from the tray menu.

In **Settings → Hotkeys**, adjust sound volume or set it to 0 to mute. Each action has **Preview**, **Browse**, and **Reset** controls. SlimFrames plays up to five seconds from the first audio track of an MP4, M4A, MP3, or WAV file. Keep the file in place. If Windows can't read it, SlimFrames uses the built-in sound.

**Audio → Desktop Audio → All outputs** captures audio across playback devices and excludes SlimFrames, including hotkey sounds and previews. This uses [Windows process loopback](https://learn.microsoft.com/en-us/samples/microsoft/windows-classic-samples/applicationloopbackaudio-sample/). If unavailable, SlimFrames captures the default device. Single-device capture mutes hotkey sounds while recording or buffering. A microphone can still pick up sound from speakers.

The built-in sounds are [CC0](https://creativecommons.org/publicdomain/zero/1.0/) clips from Freesound. Qvantor created [UI Toast Notification](https://freesound.org/people/Qvantor/sounds/878254/) for replay saves and [UI Pop-up Open](https://freesound.org/people/Qvantor/sounds/878253/) and [UI Pop-up Close](https://freesound.org/people/Qvantor/sounds/878252/) for the replay buffer. The recording tones are the fourth- and third-last effects in [On/Off sounds (with variation)](https://freesound.org/people/Teh_Bucket/sounds/625753/) by Teh_Bucket.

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
| `game_priority` | `true` | Keep normal scheduling priority and buffer short stalls |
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
| `system_device` | `null` | `null` for all outputs except SlimFrames, `"windows_default"` to follow the default playback device, or a specific device ID |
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
| `sounds` | `{"volume":70,"custom":{}}` | Hotkey volume (0 to 100) and optional file paths for `replay_saved`, `recording_started`, `recording_stopped`, `buffer_started`, and `buffer_stopped` |

## Uploads and sharing

Uploads are off by default. Open **Settings → Uploads** and enable **Upload saved replays**, **Upload completed recordings**, or both. A successful upload copies the link to your clipboard unless you turn that off. **Activity & clips** shows progress, cancellation, errors and your last 100 successful shares. **Play local** opens the original in SlimFrames. **Open link** opens the recipient's page.

Only new, successfully finalized MP4s are eligible. SlimFrames streams the original bytes and leaves the local file alone. Keep SlimFrames running until the queue finishes. Closing Settings leaves the tray app running. Exiting interrupts the queue. Files that finish saving during shutdown are queued once at next launch if the file and upload settings still match. If a server stops responding after it may have received the video, SlimFrames stops to avoid making another copy. Cancelling cannot retract a video a host has already received.

**Auto** needs no account or key. Anyone with a link may be able to view the recording. The first eligible host that accepts the clip wins. Hosts can apply additional IP limits, change retention or remove content. Browser playback depends on the original codec.

| Auto priority | Limits and expected lifetime |
| --- | --- |
| 1. [SAVEDLY](https://savedly.net/file-upload-api) | 90 MB per request, then website multipart protocol (undocumented and subject to change). 500/hour, 3,000/day, 200 GB/day. Expires after 7 inactive days. |
| 2. [Scuttled](https://scuttled.net/paste/about) | 50 MB, 200 MB/day. 30 to 180 days. |
| 3. [OkFile](https://ok26.org/en/) | Guest limit up to 1 GiB, 24 hours. The download link defaults to 10 downloads. SlimFrames shares the player. |
| 4. [Catbox](https://catbox.moe/tools.php) | 200 MB, 2 years inactive. Anonymous deletion is restricted. Respect commercial use and hotlinking restrictions. |
| 5. [Gofile](https://gofile.io/api) | Reuses a guest token. 10,000 items, 100 GB traffic per 30 days. 10 days without downloads. |
| 6. [Filebin](https://filebin.net/api) | About 5 days, subject to capacity. Anyone with the link can delete the bin. |
| 7. [Tmpfiles](https://tmpfiles.org/api) | 100 MB, 48 hours. |
| 8. [PixelVault](https://pixelvault.dev/docs/api/playground/) | 25 MB, 3/hour, 24 hours and about 200 MB playback. |

Auto and Custom are the available provider choices. Custom never falls back to an anonymous host. If settings from a pre-release build specified PixelStream or Vidlify, SlimFrames pauses both automatic upload options until you select a supported provider and re-enable uploads.

**Custom** supports HTTPS S3-compatible storage. For Cloudflare R2, enter your S3 endpoint, bucket, region `auto`, access key ID and secret, and leave path-style URLs enabled. **Test Connection** checks bucket access with HeadBucket. Uploading also requires write access. Set a public base URL mapped to the bucket root or explicitly enable 24-hour signed downloads with read access. SlimFrames checks the recipient URL before sharing. Treat signed links like passwords. Configure a bucket lifecycle policy for incomplete multipart uploads.

Windows DPAPI protects credential fields in `settings.json` and the separate `uploads.dat` beside it. This history includes links, local paths, host IDs, deletion tokens when available, guest access and quota counters. Keep both files private. Protected data is tied to your Windows user profile, including in portable mode.

## Game Capture and Performance Settings

With Game Priority enabled, monitor capture in Auto uses Windows desktop capture for Java on Intel HD, UHD and Iris graphics. This avoids the synchronous OpenGL handoff that can delay Minecraft on those GPUs. A monitor recording can include other visible windows. Select a Window source to limit capture to one app.

- **Game capture.** Safe List checks allowed apps and compatible foreground windows. All Games broadens the eligible set. Both check known anti-cheat services and modules before attaching. Off uses Windows capture only. Explicit window targets bypass the app list and still undergo safety checks.
- **Direct OpenGL capture.** Fast GPU requests a shared graphics context. The render callback submits a local copy when a free buffer is available. A worker performs the Direct3D transfer. If sharing fails, SlimFrames can use buffered transfers. Compatible selects that buffered method directly. Supported single-sample OpenGL sources scale down before transfer.
- **Game Priority.** Capture keeps the selected target rate during brief slowdowns. Variable-rate recording buffers up to eight pending images before discarding stale frames. The tray reports the replay capture path and encoder. Changing capture settings restarts replay and clears its history.
- **Optional performance log.** Set `SLIMFRAMES_PERF_LOG` to a writable file path before launch for one aggregate sample per second. Frame totals count source frames, encoder submissions and queue drops since session start. Timing fields give the upper edge of the 95th percentile bucket for host submission time and hook frame age in milliseconds, capped at 16. Zero indicates no samples. Neither measures game presentation timing. Logging is off by default.
- **Intel Fast Encode (`intel_fast_encode`) and `game_priority`** Enabling `intel_fast_encode` moves QuickSync H.264 off 3D Execution Units onto Intel's dedicated fixed-function VDEnc engine, and `game_priority` avoids boosting recorder priority above the game.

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

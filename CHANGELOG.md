# Changelog

All notable changes to SlimFrames will be documented in this file.

## [0.7.2] - 2026-12-31

### Fixed

- Switch NVENC async completion and EOS events to manual-reset and cache ready state so polling does not consume the signal before reading encoded frames.

## [0.7.1] - 2026-12-26

- Pause automatic uploads when migrating retired PixelStream or Vidlify settings until the user chooses Auto or Custom and re-enables uploads.

## [0.7.0] - 2026-12-24

- Add automatic uploading for saved replays and completed recordings with Auto fallback and custom S3-compatible storage.
- Add an Auto Upload settings tab with progress, cancel, history, clipboard link copy, and DPAPI-protected credentials.
- Register SlimFrames for Windows Startup on first run. Standard mode copies the EXE to LocalAppData; portable mode registers the EXE at its current location.
- Swap the built-in recording and replay buffer hotkey sounds and show Default for built-in sounds in Settings.

## [0.6.0] - 2026-12-23

- Show elapsed recording time and the configured replay length in the tray tooltip.
- Open Settings on launch and bring it forward when SlimFrames is already running.
- Add five customizable hotkey sounds with volume, previews, and reset controls.
- Capture all playback devices except SlimFrames by default. Single-device capture mutes the sounds.
- Refresh the app and website colors and smooth scrolling in Settings.
- Add a PowerShell diagnostic tool for recording stutter.

## [0.5.2] - 2026-12-22

### Fixed

- Fixed an access violation in the AMD AMF encoder caused by unloading `amfrt64.dll` before terminating and releasing the AMF component and context.
- Added VBV buffer size, HRD enforcement, and disabled filler data on AMD AMF VBR encoding, plus a low-latency fallback when the Fast preset rejects ultra-low-latency mode.
- Fixed an AMF `in_flight_count` leak when output extraction returns no packet, and increased AMF async depth from 4 to 6.
- Drained and released idle replay encoders before restarting sessions on settings changes so two hardware encoders do not overlap.
- Replaced the DXGI desktop duplication retry loop with rational deadline pacing, a 2 ms wake margin, and a bounded frame wait interval.
- Replaced constant-frame-rate keepalive injection with a drift-free rational slot grid to eliminate duplicate burst pairs and hold exact target frame rates.

### Added

- Added `fps=N` support to `--selftest` for testing custom frame rates from the CLI.

## [0.5.1] - 2026-12-21

### Fixed

- Removed automatic frame rate halving and kept capture and GPU threads at normal priority in Game Priority mode to stop heavy frame skipping.
- Buffered up to eight pending frames in variable-rate recording before dropping stale images, and tightened encoder polling from 5 ms to 2 ms.
- Adjusted desktop duplication to release frames before sleeping, wait up to 2 ms on acquisition, and preserve pacing phase across brief overruns.

## [0.5.0] - 2026-12-21

### Changed

- Game Priority now lowers capture worker and GPU device priority, drops stale queued frames and temporarily reduces variable-rate capture under sustained load.
- Auto monitor capture uses Windows capture for Java games on Intel HD, UHD and Iris graphics with Game Priority enabled. Monitor recordings can include other visible windows.
- Direct OpenGL capture moves GPU sharing to a worker and can downscale before transfer. Buffered capture uses rotating uploads and GPU orientation correction.
- Game detection runs in the background with fresh eligibility checks before attaching or resuming. Stalled hooks fall back to Windows capture.
- Desktop capture coalesces updates between frames. Recording writes run on a separate worker, and replay trimming uses a keyframe index.

### Added

- Replay status shows the active capture path and encoder. Optional aggregate timing logs are available through `SLIMFRAMES_PERF_LOG`.

## [0.4.2] - 2026-12-16

### Fixed

- Allow `sink_writer_muxes_av1_with_sequence_header` to pass with either `av1C` or raw sequence header OBU on Windows Server CI runners

## [0.4.1] - 2026-12-16

### Added

- Automatic GitHub release updater (`auto_update` enabled by default) using WinHTTP, SHA-256 verification via Windows CNG BCrypt, ZIP extraction, and detached self-replacement (`--apply-update`)
- Persistent, capture-excluded desktop update notification card with `Update Now` and dismiss actions
- Tray menu update item, `Auto Update` toggle, and Settings GUI update prompt banner and `General` controls

### Fixed

- Added automatic fallback from `av1C` to raw sequence header OBU in `Mp4::open` when older Windows Media Foundation `IMFSinkWriter` builds reject `av1C` blobs

## [0.4.0] - 2026-12-15

### Added

- Native NVIDIA NVENC backend (`nvEncodeAPI64.dll`, API 12.0) supporting H.264, HEVC, and AV1 with `Fast`, `Balanced`, and `Quality` presets, AQ, VBR/CQP, and ref-counted texture slot mapping
- Native AMD AMF backend (`amfrt64.dll`) supporting H.264, HEVC, and AV1 with usage-first configuration, VBR VBAQ/CAQ, per-submission DX11 surface wrapping, and replay-safe keyframe headers
- Intel oneVPL runtime discovery (`libmfx64-gen.dll` / `libmfx-gen.dll` with `libmfxhw64.dll` fallback) and AV1 LowPower encoding for Arc and Core Ultra GPUs
- Startup multi-adapter capability probing (`resolve_probe_report`), per-backend failure isolation, and 0 ms in-memory Settings/tray updates
- Multi-GPU adapter routing (`Auto`, `Display GPU`, `Dedicated GPU`) with same-GPU shared-handle forwarding, a 3-slot pipelined cross-GPU NV12 staging bridge, and game adapter LUID reporting over hook IPC v3
- Unified Settings cards for `Encoder Backend`, `Encoder Preset`, and `GPU Routing`, plus `--selftest` CLI flags (`backend=`, `preset=`, `gpu=`)

## [0.3.0] - 2026-12-15

### Added

- Native Direct2D Settings window accessible from the tray menu with search, hotkey capture, monitor and window source selection, audio device pickers, and an interactive region selection overlay
- DirectX and OpenGL game capture hook (`crates/hook`) with shared GPU texture IPC, anti-cheat safety filters, and seamless fallback to Desktop Duplication on Alt+Tab
- Intel Quick Sync Video (QSV VDEnc) hardware encoding path alongside Media Foundation

## [0.2.0] - 2026-12-15

### Added

- Hardware HEVC and AV1 video encoding via Media Foundation with GPU availability detection and automatic H.264 fallback
- Custom VBR bitrate (`{"bitrate_kbps": ...}`) and constant-quality CQP (`{"cqp": ...}`) modes alongside Low, Medium, and High presets
- Multi-track MP4 audio routing (`mixed`, `separate`, and `mixed_and_separate`) driven from the single mixer thread
- Tray submenus for Codec, Quality, and Audio settings with live reload support
- Extended `--selftest` flags for `hevc`, `av1`, `cqp=N`, `bitrate=KBPS`, `mic`, `separate`, `both`, and `noaudio`

## [0.1.0] - 2026-12-13

### Added

- Headless Windows system tray daemon with global hotkeys and live settings reload
- DXGI Desktop Duplication capture for monitors and exclusive fullscreen games, with Windows Graphics Capture fallback for individual windows
- GPU-resident D3D11 color conversion, scaling, cached cursor overlay, and Media Foundation H.264 hardware encoding
- Rolling in-memory instant replay buffer and concurrent on-demand MP4 recording
- WASAPI loopback and microphone audio capture with clock-paced mixing and soft limiter
- Crash-safe fragmented MP4 recording with automatic conversion and startup repair
- Game-first scheduling priority toggle (`game_priority`), capture-excluded GDI flash HUD, and optional Windows toast notifications
- Headless `--selftest` verification mode

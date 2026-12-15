# Changelog

All notable changes to SlimFrames will be documented in this file.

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

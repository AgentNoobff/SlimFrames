# Changelog

All notable changes to SlimFrames will be documented in this file.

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

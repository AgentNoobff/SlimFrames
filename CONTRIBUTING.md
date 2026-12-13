# Contributing to SlimFrames

Thanks for taking an interest in SlimFrames.

## Development Setup

SlimFrames is Windows-only and builds against the MSVC toolchain defined in [rust-toolchain.toml](rust-toolchain.toml).

1. Install [Rust](https://rustup.rs/) with the `stable-x86_64-pc-windows-msvc` toolchain.
2. Run the unit and platform tests from PowerShell.

```powershell
cargo test
```

Tests that require a hardware GPU video processor or desktop duplication session skip cleanly when running on headless CI runners.

3. Check that a release binary compiles cleanly.

```powershell
cargo build --release
```

## Submitting Changes

- Keep changes focused and small.
- Add unit tests for any pure logic changes (config parsing, MP4 box handling, audio mixing, or buffer timing).
- If you touch capture, D3D11, or Media Foundation paths, verify locally with `--selftest` on Windows before opening a pull request.
- Do not change unrelated formatting or comments in files you are not modifying.

# SlimFrames website

<!-- impeccable:product-schema 1 -->

## Platform

web

## Stack

Static HTML, CSS and JavaScript, following the existing antardip.dev site.
Serve the contents of `docs/` at `https://slimframes.antardip.dev/`.

## Users and purpose

Windows users evaluating a lightweight screen recorder need to understand
instant replay, get the standalone program and find the source.

## Capabilities and constraints

Lead with the direct Windows download and the GitHub repository. Keep
documentation, releases, issues, the MIT license and antardip.dev within
easy reach. The portfolio is a read-only design reference.

## Evidence on hand

- `README.md` describes supported systems and getting started.
- `src/config.rs` defines the default shortcuts and replay duration.
- `.github/workflows/release.yml` publishes `slimframes.exe` with each release.
- `LICENSE` covers SlimFrames. The website includes separate font licenses.

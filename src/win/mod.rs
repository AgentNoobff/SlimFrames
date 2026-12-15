//! Windows backend built on DXGI Desktop Duplication, Windows Graphics Capture,
//! Direct3D 11, Media Foundation, and WASAPI.

pub mod audio;
pub mod capture;
mod cursor;
mod duplication;
pub mod encoder;
pub mod hook;
pub mod hotkeys;
mod mf;
mod qsv;
pub mod sys;

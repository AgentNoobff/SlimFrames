//! Windows backend built on DXGI Desktop Duplication, Windows Graphics Capture,
//! Direct3D 11, Media Foundation, and WASAPI.

pub mod audio;
mod amf;
pub mod capture;
mod cursor;
mod duplication;
pub mod encoder;
pub mod hook;
pub mod hotkeys;
pub mod http;
mod mf;
mod nvenc;
mod qsv;
mod sounds;
pub mod sys;

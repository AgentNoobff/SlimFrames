//! Capture sources, recording settings, and placement helpers.

use crate::config::{EncoderBackend, EncoderPreset, GameCaptureMode, GpuPreference, OpenGlCaptureMode, Quality, Region, Resolution, SourceTarget, VideoCodec};
pub use crate::platform::capture::{Session, list_sources};

/// Returns the part of a `size` source that is recorded or captured (all of it without a region).
pub fn recorded_area(region: Option<Region>, size: (u32, u32)) -> Result<Option<Region>, String> {
    match region {
        None => Ok(None),
        Some(region) => region
            .fit(size)
            .map(Some)
            .ok_or_else(|| "the region no longer fits the source".to_owned()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SourceId {
    Monitor(isize),
    Window(isize),
}

#[derive(Clone, Debug)]
pub struct Source {
    pub id: SourceId,
    pub label: String,
}

/// Resolves a configured `SourceTarget` against currently available monitors/windows.
pub fn resolve_source(target: &SourceTarget) -> Result<Source, String> {
    let sources = list_sources();
    match target {
        SourceTarget::PrimaryMonitor => sources
            .into_iter()
            .find(|s| matches!(s.id, SourceId::Monitor(_)))
            .ok_or_else(|| "no display found".to_owned()),
        SourceTarget::Monitor { index } => sources
            .into_iter()
            .filter(|s| matches!(s.id, SourceId::Monitor(_)))
            .nth(*index)
            .ok_or_else(|| format!("display index {index} not found")),
        SourceTarget::Window { title_contains } => {
            let needle = title_contains.to_lowercase();
            sources
                .into_iter()
                .find(|s| matches!(s.id, SourceId::Window(_)) && s.label.to_lowercase().contains(&needle))
                .ok_or_else(|| format!("no window matching '{title_contains}' found"))
        }
    }
}

#[derive(Clone)]
pub struct RecordConfig {
    pub codec: VideoCodec,
    pub quality: Quality,
    pub resolution: Resolution,
    pub keyframe_interval: u32,
    pub stretch_16_9: bool,
    pub audio_tracks: usize,
    pub region: Option<Region>,
    pub qsv_low_power: bool,
    pub encoder_backend: EncoderBackend,
    pub encoder_preset: EncoderPreset,
    pub encoder_gpu: GpuPreference,
}

pub struct SessionOptions {
    pub source: SourceId,
    pub fps: u32,
    pub cursor: bool,
    pub cfr: bool,
    pub game_priority: bool,
    pub game_capture: GameCaptureMode,
    pub game_capture_small_windows: bool,
    pub game_capture_apps: Vec<String>,
    pub opengl_capture_mode: OpenGlCaptureMode,
    pub record: Option<RecordConfig>,
}

/// How a captured frame goes onto a recording `input` pixels in size.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Placement {
    /// The frame is the recording's size.
    Copy,
    /// Copy what fits from this corner of the frame, black where it does not cover.
    Crop((u32, u32)),
    /// Window resized while recording, scaled to fit.
    Scale,
}

/// Determines where a `frame`-sized picture goes (`region` is the top-left corner of the recorded region).
pub(crate) fn placement(frame: (u32, u32), input: (u32, u32), region: Option<(u32, u32)>) -> Placement {
    match region {
        Some((0, 0)) | None if frame == input => Placement::Copy,
        Some(origin) => Placement::Crop(origin),
        None if (frame.0 & !1, frame.1 & !1) == input => Placement::Crop((0, 0)),
        None => Placement::Scale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_region_that_no_longer_fits_is_refused_not_dropped() {
        let region = Region { x: 800, y: 100, width: 400, height: 300 };
        assert_eq!(recorded_area(None, (1920, 1080)), Ok(None));
        assert_eq!(recorded_area(Some(region), (1920, 1080)), Ok(Some(region)));
        assert!(recorded_area(Some(region), (640, 1080)).is_err());
    }

    #[test]
    fn an_odd_sized_frame_is_cropped_not_scaled() {
        assert_eq!(placement((1001, 701), (1000, 700), None), Placement::Crop((0, 0)));
        assert_eq!(placement((1000, 700), (1000, 700), None), Placement::Copy);
        assert_eq!(placement((1000, 700), (1000, 700), Some((0, 0))), Placement::Copy);
        assert_eq!(placement((1920, 1080), (1000, 700), Some((8, 4))), Placement::Crop((8, 4)));
        assert_eq!(placement((1200, 800), (1000, 700), None), Placement::Scale);
        assert_eq!(placement((999, 700), (1000, 700), None), Placement::Scale);
    }
}

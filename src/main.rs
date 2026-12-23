#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod capture;
mod config;
mod daemon;
mod hotkeys;
mod media;
mod mp4;
mod tray;
mod ui;
mod update_notice;
mod updater;
mod uploads;
mod win;
use win as platform;

use std::path::PathBuf;
use std::time::Duration;

const ICON_RGBA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/icon64.rgba"));

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--selftest") {
        platform::sys::attach_console();
        std::process::exit(match selftest(&args[2..]) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("selftest failed: {e}");
                1
            }
        });
    }
    if args.get(1).map(String::as_str) == Some("--apply-update") {
        if let Err(e) = updater::run_apply_update(&args[2..]) {
            platform::sys::flash(&format!("Update failed: {e}"), false);
            std::thread::sleep(Duration::from_secs(3));
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    let updated_tag = updater::cleanup_after_startup(&args);
    if let Err(e) = daemon::run(updated_tag) {
        platform::sys::flash(&format!("SlimFrames failed: {e}"), false);
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(1);
    }
}

/// Records the first monitor plus system audio without UI, using the same GPU pipeline as the daemon.
///
/// Usage is `--selftest [seconds] [out.mp4] [pause] [720] [replay] [region] [hevc|av1] [cqp=N|bitrate=KBPS] [mic] [separate|both] [noaudio] [noqsvlp] [window=TEXT]`.
fn selftest(args: &[String]) -> Result<(), String> {
    let seconds = selftest_seconds(args.first().map(String::as_str));
    let out = args.get(1).map_or_else(|| PathBuf::from("selftest.mp4"), PathBuf::from);
    let pause = args.iter().any(|a| a == "pause");
    let replay = args.iter().any(|a| a == "replay");
    let cfr = args.iter().any(|a| a == "cfr");
    let fps = args
        .iter()
        .find_map(|a| a.strip_prefix("fps=").and_then(|n| n.parse::<u32>().ok()))
        .map(|n| n.clamp(1, 240))
        .unwrap_or(60);
    let region = args.iter().any(|a| a == "region").then_some(config::Region { x: 480, y: 270, width: 960, height: 540 });
    let resolution = if args.iter().any(|a| a == "720") { config::Resolution::P720 } else { config::Resolution::P1080 };
    let codec = if args.iter().any(|a| a == "av1") {
        config::VideoCodec::AV1
    } else if args.iter().any(|a| a == "hevc") {
        config::VideoCodec::HEVC
    } else {
        config::VideoCodec::H264
    };
    let quality = args
        .iter()
        .find_map(|a| a.strip_prefix("cqp=").and_then(|n| n.parse::<u32>().ok()).map(config::Quality::Cqp))
        .or_else(|| args.iter().find_map(|a| a.strip_prefix("bitrate=").and_then(|n| n.parse::<u32>().ok()).map(config::Quality::BitrateKbps)))
        .unwrap_or(config::Quality::Medium);
    let no_audio = args.iter().any(|a| a == "noaudio");
    let use_mic = args.iter().any(|a| a == "mic");
    let separate = args.iter().any(|a| a == "separate");
    let both = args.iter().any(|a| a == "both");
    let qsv_low_power = !args.iter().any(|a| a == "noqsvlp");
    let encoder_backend = match args.iter().find_map(|a| a.strip_prefix("backend=")) {
        None | Some("auto") => config::EncoderBackend::Auto,
        Some("nvenc") => config::EncoderBackend::Nvenc,
        Some("amf") => config::EncoderBackend::Amf,
        Some("qsv") => config::EncoderBackend::Qsv,
        Some("mf") => config::EncoderBackend::Mf,
        Some(other) => return Err(format!("unknown backend '{other}' (expected auto, nvenc, amf, qsv, or mf)")),
    };
    let encoder_preset = match args.iter().find_map(|a| a.strip_prefix("preset=")) {
        None | Some("balanced") => config::EncoderPreset::Balanced,
        Some("fast") => config::EncoderPreset::Fast,
        Some("quality") => config::EncoderPreset::Quality,
        Some(other) => return Err(format!("unknown preset '{other}' (expected fast, balanced, or quality)")),
    };
    let encoder_gpu = match args.iter().find_map(|a| a.strip_prefix("gpu=")) {
        None | Some("auto") => config::GpuPreference::Auto,
        Some("display") => config::GpuPreference::Display,
        Some("dedicated") => config::GpuPreference::Dedicated,
        Some(other) => return Err(format!("unknown gpu '{other}' (expected auto, display, or dedicated)")),
    };
    let game_capture = if args.iter().any(|a| a == "nohook") {
        config::GameCaptureMode::Off
    } else if args.iter().any(|a| a == "hookall") {
        config::GameCaptureMode::AllGames
    } else {
        config::GameCaptureMode::SafeList
    };
    let opengl_capture_mode = if args.iter().any(|a| a == "pbo") {
        config::OpenGlCaptureMode::Compatible
    } else if args.iter().any(|a| a == "interop") {
        config::OpenGlCaptureMode::FastGpu
    } else {
        config::OpenGlCaptureMode::Auto
    };
    let game_capture_small_windows = !args.iter().any(|a| a == "nosmallhook");
    let cursor = !args.iter().any(|a| a == "nocursor");

    let window = args.iter().find_map(|a| a.strip_prefix("window="));
    let source = capture::list_sources()
        .into_iter()
        .find(|s| window.is_none_or(|w| matches!(s.id, capture::SourceId::Window(_)) && s.label.contains(w)))
        .ok_or("no capture sources")?;

    let mut inputs = Vec::new();
    let mut tracks = Vec::new();
    if !no_audio {
        let system = audio::Input::start(audio::InputKind::System, None, 1.0);
        inputs.push(system);
        if use_mic {
            let mic = audio::Input::start(audio::InputKind::Microphone, None, 1.0);
            inputs.push(mic);
            if both {
                tracks = vec![vec![0, 1], vec![0], vec![1]];
            } else if separate {
                tracks = vec![vec![0], vec![1]];
            } else {
                tracks = vec![vec![0, 1]];
            }
        } else {
            tracks = vec![vec![0]];
        }
    }
    let session = capture::Session::start(
        capture::SessionOptions {
            source: source.id,
            fps,
            cursor,
            cfr,
            game_priority: true,
            game_capture,
            game_capture_small_windows,
            game_capture_apps: config::default_game_capture_apps(),
            opengl_capture_mode,
            record: Some(capture::RecordConfig {
                codec,
                quality,
                resolution,
                keyframe_interval: 2,
                stretch_16_9: false,
                audio_tracks: tracks.len(),
                region,
                qsv_low_power,
                encoder_backend,
                encoder_preset,
                encoder_gpu,
            }),
        },
        None,
    )?;
    {
        let mut outputs = session.shared.outputs.lock().unwrap();
        outputs.start_file(out.clone());
        outputs.set_replay(replay.then_some(3));
    }
    let mixer = (!tracks.is_empty()).then(|| {
        let shared = session.shared.clone();
        let shared_inputs = inputs.iter().map(|i| i.shared.clone()).collect();
        audio::Mixer::start(
            shared_inputs,
            tracks,
            shared.encoder_ready.clone(),
            shared.clock.clone(),
            move |track, pcm| {
                if let Some(enc) = shared.encoder.read().unwrap().as_ref() {
                    enc.push_audio(track, pcm);
                }
            },
        )
    });
    let third = Duration::from_secs_f64(seconds / 3.0);
    std::thread::sleep(third);
    if pause {
        session.shared.outputs.lock().unwrap().set_file_paused(true);
    }
    std::thread::sleep(third);
    session.shared.outputs.lock().unwrap().set_file_paused(false);
    std::thread::sleep(third);
    let replay = replay.then(|| session.shared.outputs.lock().unwrap().replay());
    drop(mixer);

    let captured = session.shared.frames.load(std::sync::atomic::Ordering::Relaxed);
    let sizes = *session.shared.sizes.lock().unwrap();
    let fallback = session.shared.fallback_notice.lock().unwrap().take();
    let shared_ref = session.shared.clone();
    let (encoder, err) = session.stop();
    let hook_stats = shared_ref.hook_stats.lock().unwrap().take();
    let encoder = encoder.ok_or_else(|| err.unwrap_or_else(|| "no frames captured".into()))?;
    let (encoded, lagged) = encoder.stats();
    let encoder_name = encoder.name().to_owned();
    let adapter_name = encoder.adapter_name().to_owned();
    let active_backend = encoder.active_backend().label();
    let route_label = encoder.route_label();
    let active_codec = encoder.active_codec();
    encoder.finish().ok_or("nothing was recorded")?.finish()?;
    if let Some(replay) = replay {
        let path = out.with_file_name(format!("{}-replay.mp4", out.file_stem().unwrap_or_default().display()));
        println!("replay: {}", replay?.save(path)?.display());
    }
    println!("source: {}", source.label);
    println!("sizes (capture, output): {sizes:?}");
    println!("codec: {}  encoder: {encoder_name} ({active_backend})", active_codec.label());
    println!("gpu: {adapter_name}  route: {route_label}");
    if let Some((api, swaps)) = hook_stats {
        println!("hook: {api}  game_swaps: {swaps}");
    }
    if let Some(msg) = fallback {
        println!("fallback: {msg}");
    }
    println!("captured frames: {captured}");
    println!("encoded: {encoded}  lagged: {lagged}");
    println!("file: {}", out.display());
    for input in &inputs {
        if let Some(e) = input.shared.error() {
            println!("audio error: {e}");
        }
    }
    Ok(())
}

fn selftest_seconds(arg: Option<&str>) -> f64 {
    arg.and_then(|s| s.parse::<f64>().ok()).filter(|s| s.is_finite() && *s > 0.0).unwrap_or(5.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_self_test_lasts_a_positive_time() {
        assert_eq!(selftest_seconds(Some("6")), 6.0);
        assert_eq!(selftest_seconds(Some("2.5")), 2.5);
        for bad in ["-5", "0", "nan", "inf", "x"] {
            assert_eq!(selftest_seconds(Some(bad)), 5.0, "{bad}");
        }
        assert_eq!(selftest_seconds(None), 5.0);
    }
}

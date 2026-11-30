#![cfg_attr(not(test), windows_subsystem = "windows")]

use anyhow::Result;
use voxclix::audio::decoder::decode_audio_file;
use voxclix::audio::device_switcher::{
    get_default_recording_endpoint, list_recording_endpoints, restore_if_active,
};
use voxclix::audio::dsp::{MicDspChain, MicFxParams};
use voxclix::audio::engine::{mix_frame, AudioEngineHandle, DEFAULT_SAMPLE_RATE};
use voxclix::config::{default_sounds_dir, ensure_writable_bundled_sounds};
use voxclix::ui::app::{load_window_icon, VoxClixApp};

fn run_smoke_test() -> Result<()> {
    let sounds_dir = default_sounds_dir();
    let created = ensure_writable_bundled_sounds(&sounds_dir)?;
    println!("Bundled WAV assets verified: {}", created.len());

    for path in &created {
        let decoded = decode_audio_file(path, DEFAULT_SAMPLE_RATE)?;
        println!(
            "  - {}: {} Hz, {} ch, {:.2}s ({} frames)",
            path.display(),
            decoded.sample_rate,
            decoded.channels,
            decoded.duration_secs,
            decoded.frame_count()
        );
    }

    let mut dsp = MicDspChain::new(DEFAULT_SAMPLE_RATE);
    let fx = MicFxParams {
        enabled: true,
        noise_gate_enabled: true,
        pitch_shift_enabled: true,
        pitch_semitones: 2.0,
        reverb_enabled: true,
        ..Default::default()
    };
    let dsp_out = dsp.process_sample(0.25, &fx);
    assert!(dsp_out.is_finite());

    let mixed = mix_frame(0.5, 1.0, false, 0.2, -0.2, 1.0, 0.8, false);
    assert!((mixed.virtual_l - 0.7).abs() < 1e-4);
    assert!((mixed.monitor_l - 0.16).abs() < 1e-4);

    let inventory = AudioEngineHandle::list_devices();
    println!(
        "Audio inventory: {} inputs, {} outputs, virtual_output={:?}",
        inventory.inputs.len(),
        inventory.outputs.len(),
        inventory.detected_virtual_output
    );

    // Strictly read-only endpoint check without altering default mic.
    let endpoints = list_recording_endpoints()?;
    let default_ep = get_default_recording_endpoint().ok();
    println!(
        "OS recording endpoints: {}, current_default={:?}",
        endpoints.len(),
        default_ep.map(|e| e.name)
    );

    println!("VoxClix smoke test passed.");
    Ok(())
}

fn main() -> eframe::Result {
    env_logger::init();

    if std::env::args().any(|arg| arg == "--smoke-test") {
        if let Err(err) = run_smoke_test() {
            eprintln!("Smoke test failed: {err:#}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = restore_if_active();
        prev_hook(info);
    }));

    if let Err(err) = ctrlc::set_handler(|| {
        let _ = restore_if_active();
        std::process::exit(0);
    }) {
        log::warn!("Gagal memasang Ctrl+C handler pemulihan mikrofon: {err}");
    }

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([1180.0, 760.0])
        .with_min_inner_size([720.0, 560.0])
        .with_title("VoxClix");
    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let res = eframe::run_native(
        "VoxClix",
        options,
        Box::new(|cc| Ok(Box::new(VoxClixApp::new(cc)))),
    );
    let _ = restore_if_active();
    res
}

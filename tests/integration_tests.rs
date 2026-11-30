use std::f32::consts::TAU;
use std::path::Path;

use tempfile::tempdir;
use voxclix::audio::decoder::{decode_audio_file, generate_bundled_sounds, write_pcm16_wav};
use voxclix::audio::device_switcher::{
    clear_active_restore, find_virtual_mic_endpoint, list_recording_endpoints,
    register_active_restore, RecordingEndpoint,
};
use voxclix::audio::driver_manager::{
    classify_virtual_cable, find_custom_driver_package, find_custom_driver_source_dir,
    VirtualCableKind,
};
use voxclix::audio::dsp::{soft_clip, MicDspChain, MicFxParams};
use voxclix::audio::engine::{
    detect_virtual_output_name, mix_frame, SoundboardMixer, DEFAULT_SAMPLE_RATE,
};
use voxclix::config::{ConfigStore, RecoveryState};
use voxclix::hotkey::parse_hotkey_str;
use voxclix::profile::{
    default_profile_from_dir, export_profile_to_json, import_profile_from_json,
};
use voxclix::ui::app::load_window_icon;

#[test]
fn end_to_end_bundled_sounds_decode_mix_and_profile_persistence() {
    let dir = tempdir().unwrap();
    let sounds_dir = dir.path().join("sounds");
    let created = generate_bundled_sounds(&sounds_dir).unwrap();
    assert_eq!(created.len(), 4);

    let profile = default_profile_from_dir(&sounds_dir);
    let json = export_profile_to_json(&profile).unwrap();
    let imported = import_profile_from_json(&json).unwrap();
    assert_eq!(imported.pads.len(), 4);

    let mut mixer = SoundboardMixer::new();
    for pad in &imported.pads {
        let decoded = decode_audio_file(Path::new(&pad.file_path), DEFAULT_SAMPLE_RATE).unwrap();
        assert_eq!(decoded.sample_rate, DEFAULT_SAMPLE_RATE);
        assert_eq!(decoded.channels, 2);
        if let Some(hk) = &pad.hotkey {
            assert!(parse_hotkey_str(hk).is_ok());
        }
        mixer.trigger(pad.id.clone(), decoded, pad.volume, pad.overlap);
    }

    assert_eq!(mixer.active_voice_count(), 4);

    let mut dsp = MicDspChain::new(DEFAULT_SAMPLE_RATE);
    let fx = MicFxParams {
        enabled: true,
        noise_gate_enabled: true,
        noise_gate_threshold_db: -40.0,
        pitch_shift_enabled: true,
        pitch_semitones: -3.0,
        reverb_enabled: true,
        reverb_mix: 0.2,
        ..Default::default()
    };

    // Process 1000 frames verifying mic never leaks into monitor output.
    for i in 0..1000 {
        let mic_raw = (TAU * 220.0 * (i as f32 / DEFAULT_SAMPLE_RATE as f32)).sin() * 0.4;
        let mic_fx = dsp.process_sample(mic_raw, &fx);
        let (sfx_l, sfx_r) = mixer.next_stereo_frame();

        let with_mic = mix_frame(mic_fx, 1.0, false, sfx_l, sfx_r, 0.8, 0.9, false);
        let muted_mic = mix_frame(mic_fx, 1.0, true, sfx_l, sfx_r, 0.8, 0.9, false);

        assert!((with_mic.monitor_l - muted_mic.monitor_l).abs() < 1e-6);
        assert!((with_mic.monitor_r - muted_mic.monitor_r).abs() < 1e-6);
        assert!(with_mic.virtual_l.abs() <= 1.0);
        assert!(with_mic.virtual_r.abs() <= 1.0);
    }
}

#[test]
fn config_store_recovery_and_virtual_device_matching_flow() {
    let dir = tempdir().unwrap();
    let store = ConfigStore::with_dir(dir.path()).unwrap();
    let rec = RecoveryState::new(
        "{0.0.1.00000000}.{orig}".into(),
        "Microphone (Realtek Audio)".into(),
        "{0.0.1.00000000}.{vac}".into(),
        "CABLE Output (VB-Audio Virtual Cable)".into(),
    );
    store.save_recovery(&rec).unwrap();
    let loaded = store.load_recovery().unwrap();
    assert_eq!(loaded.original_endpoint_name, "Microphone (Realtek Audio)");
    store.clear_recovery().unwrap();
    assert!(store.load_recovery().is_none());

    let endpoints = vec![
        RecordingEndpoint {
            id: "1".into(),
            name: "Microphone Array (Intel SST)".into(),
            is_default: true,
        },
        RecordingEndpoint {
            id: "2".into(),
            name: "CABLE Output (VB-Audio Virtual Cable)".into(),
            is_default: false,
        },
    ];
    let matched = find_virtual_mic_endpoint(&endpoints, None).unwrap();
    assert_eq!(matched.id, "2");

    register_active_restore("dummy-id".into());
    clear_active_restore();

    let _ = list_recording_endpoints();
}

#[test]
fn custom_wav_resampling_and_soft_clip_safety() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("custom.wav");
    let frames = 2205; // 50ms at 44.1kHz
    let mut samples = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let s = (TAU * 440.0 * (i as f32 / 44_100.0)).sin() * 0.8;
        samples.push(s);
        samples.push(s);
    }
    write_pcm16_wav(&path, &samples, 44_100).unwrap();

    let decoded = decode_audio_file(&path, 48_000).unwrap();
    assert_eq!(decoded.sample_rate, 48_000);
    assert!((decoded.frame_count() as isize - 2400).abs() <= 2);
    assert!(soft_clip(10.0) <= 1.0);
}

#[test]
fn favorites_pinning_category_crud_and_window_icon_load() {
    let icon = load_window_icon().expect("embedded voxclix-icon.png should decode cleanly");
    assert!(icon.width > 0 && icon.height > 0);
    assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);

    let dir = tempdir().unwrap();
    let store = ConfigStore::with_dir(dir.path()).unwrap();
    let sounds_dir = dir.path().join("sounds");
    let mut cfg = store.load_config(&sounds_dir);

    let profile = &mut cfg.profiles[0];
    profile.add_category("Meeting").unwrap();
    profile.rename_category("GAMER", "ARENA").unwrap();
    assert_eq!(
        profile.pads.iter().find(|p| p.id == "pad-ding").unwrap().category,
        "ARENA"
    );

    profile.toggle_favorite("pad-alert").unwrap();
    let (favs, others) = profile.partition_filtered_pads("ALL", "", false);
    assert_eq!(favs.len(), 2);
    assert!(favs.iter().all(|p| p.favorite));
    assert!(others.iter().all(|p| !p.favorite));

    let affected = profile.delete_category("ARENA").unwrap();
    assert_eq!(affected, 1);
    assert!(profile.pads.iter().find(|p| p.id == "pad-ding").unwrap().category.is_empty());

    store.save_config(&cfg).unwrap();
    let reloaded = store.load_config(&sounds_dir);
    assert!(reloaded.profiles[0].categories.iter().any(|c| c == "Meeting"));
    assert!(!reloaded.profiles[0].categories.iter().any(|c| c == "ARENA"));
    assert_eq!(
        reloaded.profiles[0]
            .pads
            .iter()
            .filter(|p| p.favorite)
            .count(),
        2
    );
}

#[test]
fn native_voxclix_driver_priority_and_workspace_driver_discovery() {
    let outputs = vec![
        "Speakers (Realtek Audio)".to_string(),
        "CABLE Input (VB-Audio Virtual Cable)".to_string(),
        "VoxClix Cable Input (VoxClix Virtual Audio Cable)".to_string(),
    ];
    let endpoints = vec![
        RecordingEndpoint {
            id: "1".into(),
            name: "CABLE Output (VB-Audio Virtual Cable)".into(),
            is_default: false,
        },
        RecordingEndpoint {
            id: "2".into(),
            name: "VoxClix Cable Output (VoxClix Virtual Audio Cable)".into(),
            is_default: false,
        },
    ];

    assert_eq!(
        detect_virtual_output_name(&outputs).as_deref(),
        Some("VoxClix Cable Input (VoxClix Virtual Audio Cable)")
    );
    assert_eq!(
        find_virtual_mic_endpoint(&endpoints, None)
            .map(|e| e.id)
            .as_deref(),
        Some("2")
    );
    assert_eq!(
        classify_virtual_cable(&outputs, &endpoints),
        VirtualCableKind::VoxClixNative
    );

    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    assert!(find_custom_driver_source_dir(&[root.clone()]).is_some());
    let pkg = find_custom_driver_package(&[root]).expect("driver/voxclix_vac.inf should exist");
    assert!(pkg.inf_path.ends_with("voxclix_vac.inf"));
}

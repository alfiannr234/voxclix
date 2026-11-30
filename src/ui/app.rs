use std::collections::HashMap;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, FontId, Frame, Margin, Order, Rect,
    RichText, Sense, Shadow, Stroke, StrokeKind, TextureHandle, TextureOptions,
};

use crate::audio::decoder::{
    decode_audio_file, is_supported_audio_path, DecodedAudio, SUPPORTED_EXTENSIONS,
};
use crate::audio::device_switcher::{
    self, clear_active_restore, find_virtual_mic_endpoint, get_default_recording_endpoint,
    list_recording_endpoints, register_active_restore, set_default_recording_endpoint,
    RecordingEndpoint,
};
use crate::audio::driver_manager::{
    inspect_driver_status, inspect_driver_status_full, open_folder_in_file_manager,
    spawn_install_custom_driver, spawn_install_whql_cable_one_click,
    spawn_uninstall_custom_driver, DriverStatusSnapshot, DriverTaskEvent, VirtualCableKind,
};
use crate::audio::dsp::MicFxParams;
use crate::audio::engine::{
    detect_physical_input_name, detect_physical_output_name, is_virtual_audio_device_name,
    AudioDeviceInventory, AudioEngineHandle, EngineMode, EngineTelemetry, DEFAULT_SAMPLE_RATE,
};
use crate::config::{
    default_sounds_dir, ensure_writable_bundled_sounds, resolve_sound_file_path, AppConfig,
    ConfigStore, RecoveryState,
};
use crate::hotkey::{format_egui_key_combo, HotkeyAction, HotkeyRegistry};
use crate::profile::{
    default_accent_for_category, default_categories, SoundPad, SoundboardProfile, PAD_MOTIFS,
};
use crate::ui::theme::{
    apply_draft_visuals, pad_disc_colors, paint_nav_icon, paint_small_icon, paint_sound_disc,
    paint_star, paint_titlebar_waveform, paint_vu_bar, pill_switch, styled_text_input,
    toggle_switch, NavIcon, ACCENT, ACCENT_FILL, ACCENT_NAV_BG, ACCENT_TINT, BG_CANVAS, BG_CHROME,
    BG_INPUT, BG_SIDEBAR, BG_SURFACE, BG_SURFACE_HOVER, BORDER_CHIP, BORDER_SUBTLE, DANGER,
    DANGER_BG, FAVORITE_GOLD, TEXT_CHIP, TEXT_ON_ACCENT, TEXT_PRIMARY, TEXT_SECONDARY,
};

const APP_ICON_PNG: &[u8] = include_bytes!("../../assets/voxclix-icon.png");

const ACCENT_PRESETS: &[(&str, &str)] = &[
    ("Merah Studio", "#f24b3e"),
    ("Emas", "#f5c542"),
    ("Coral", "#ff7676"),
    ("Lavender", "#c3a6ff"),
    ("Oranye", "#e08e45"),
    ("Toska", "#34d6c8"),
    ("Biru", "#58c4ff"),
    ("Pink", "#ff7aa8"),
];

/// Decodes the embedded PNG into `egui::IconData` for the native OS window and taskbar icon.
pub fn load_window_icon() -> Option<egui::IconData> {
    eframe::icon_data::from_png_bytes(APP_ICON_PNG).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveSection {
    Soundboard,
    MixerAndFx,
    Settings,
    Guides,
}

#[derive(Clone, Debug)]
enum PadLoadState {
    Loading { path: String },
    Ready { path: String, audio: DecodedAudio },
    Error { path: String, message: String },
}

struct DecodeRequest {
    pad_id: String,
    path: String,
    target_sample_rate: u32,
}

struct DecodeResponse {
    pad_id: String,
    path: String,
    result: Result<DecodedAudio, String>,
}

#[derive(Clone, Debug)]
struct PadEditorDraft {
    /// `None` when adding a new sound pad; `Some(id)` when editing an existing pad.
    pad_id: Option<String>,
    name: String,
    file_path: String,
    category: String,
    motif: String,
    accent_hex: String,
    hotkey: String,
    volume: f32,
    overlap: bool,
    favorite: bool,
    capturing_hotkey: bool,
    error: Option<String>,
}

#[derive(Clone, Debug)]
struct CategoryManagerModal {
    new_name: String,
    editing_original: Option<String>,
    editing_draft: String,
    error: Option<String>,
    focus_new_input: bool,
}

#[derive(Clone, Debug)]
struct BannerMessage {
    text: String,
    is_error: bool,
}

pub struct VoxClixApp {
    store: ConfigStore,
    config: AppConfig,
    engine: AudioEngineHandle,
    hotkeys: HotkeyRegistry,
    inventory: AudioDeviceInventory,
    recording_endpoints: Vec<RecordingEndpoint>,
    driver_status: DriverStatusSnapshot,
    driver_task_rx: Option<Receiver<DriverTaskEvent>>,
    driver_task_progress: Option<String>,
    driver_needs_reboot: bool,
    pending_recovery: Option<RecoveryState>,
    active_original_mic: Option<RecordingEndpoint>,
    app_icon_tex: Option<TextureHandle>,

    active_section: ActiveSection,
    active_category: String,
    search_query: String,
    focus_search_requested: bool,
    sort_az: bool,
    last_played_name: Option<String>,

    show_device_popover: bool,
    show_overflow_menu: bool,
    show_shortcuts_modal: bool,
    mini_player: bool,
    mini_always_on_top: bool,
    saved_full_window_size: Option<egui::Vec2>,
    pad_editor: Option<PadEditorDraft>,
    category_modal: Option<CategoryManagerModal>,
    capturing_stop_all_hotkey: bool,

    pad_cache: HashMap<String, PadLoadState>,
    decode_tx: Sender<DecodeRequest>,
    decode_rx: Receiver<DecodeResponse>,
    banner: Option<BannerMessage>,
    auto_activate_hybrid_pending: bool,
    config_dirty: bool,
}

impl VoxClixApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_draft_visuals(&cc.egui_ctx);

        let app_icon_tex = load_window_icon().map(|icon| {
            let color_image = egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            );
            cc.egui_ctx
                .load_texture("voxclix_app_icon", color_image, TextureOptions::LINEAR)
        });

        let sounds_dir = default_sounds_dir();
        if let Err(err) = ensure_writable_bundled_sounds(&sounds_dir) {
            log::warn!(
                "Gagal membuat suara bawaan di {}: {err}",
                sounds_dir.display()
            );
        }

        let store = ConfigStore::new().unwrap_or_else(|err| {
            log::warn!("Menggunakan direktori konfigurasi lokal sementara: {err}");
            ConfigStore::with_dir(".voxclix_config").expect("Failed to open fallback config dir")
        });

        let mut config = store.load_config(&sounds_dir);
        let inventory = AudioEngineHandle::list_devices();
        let recording_endpoints = list_recording_endpoints().unwrap_or_default();
        let driver_status = inspect_driver_status(&inventory, &recording_endpoints);

        if config
            .physical_mic_name
            .as_deref()
            .map(|n| n.trim().is_empty() || is_virtual_audio_device_name(n))
            .unwrap_or(true)
        {
            config.physical_mic_name =
                detect_physical_input_name(&inventory.inputs, inventory.default_input.as_deref());
        }
        if config.virtual_output_name.is_none() {
            config.virtual_output_name = inventory.detected_virtual_output.clone();
        }
        if config
            .monitor_output_name
            .as_deref()
            .map(|n| n.trim().is_empty() || is_virtual_audio_device_name(n))
            .unwrap_or(true)
        {
            config.monitor_output_name = detect_physical_output_name(
                &inventory.outputs,
                inventory.default_output.as_deref(),
            );
        }
        if config.virtual_mic_endpoint_id.is_none() {
            config.virtual_mic_endpoint_id =
                find_virtual_mic_endpoint(&recording_endpoints, None).map(|ep| ep.id);
        }

        let auto_activate_hybrid_pending = config.virtual_output_name.is_some();

        let pending_recovery = store.load_recovery();
        let engine = AudioEngineHandle::new();
        engine.set_gains(config.mic_volume, config.sfx_volume, config.monitor_volume);
        engine.set_mutes(config.mic_muted, config.monitor_muted);
        engine.update_mic_fx(config.mic_fx);

        let mut hotkeys = HotkeyRegistry::new();
        let mut banner: Option<BannerMessage> = None;

        if let Some(err) = hotkeys.init_error() {
            banner = Some(BannerMessage {
                text: err.to_string(),
                is_error: true,
            });
        } else if let Some(profile) = config.profiles.get(config.active_profile_index) {
            let warnings = hotkeys.sync_profile(profile);
            if let Some(first) = warnings.first() {
                banner = Some(BannerMessage {
                    text: first.clone(),
                    is_error: true,
                });
            }
        }

        let (decode_tx, worker_rx) = crossbeam_channel::unbounded::<DecodeRequest>();
        let (worker_tx, decode_rx) = crossbeam_channel::unbounded::<DecodeResponse>();
        let worker_sounds_dir = sounds_dir.clone();
        thread::Builder::new()
            .name("voxclix-decoder".into())
            .spawn(move || {
                while let Ok(req) = worker_rx.recv() {
                    let path = resolve_sound_file_path(&req.path, &worker_sounds_dir);
                    let result =
                        decode_audio_file(&path, req.target_sample_rate).map_err(|e| e.to_string());
                    if worker_tx
                        .send(DecodeResponse {
                            pad_id: req.pad_id,
                            path: req.path,
                            result,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .expect("Failed to spawn decoder thread");

        let mut app = Self {
            store,
            config,
            engine,
            hotkeys,
            inventory,
            recording_endpoints,
            driver_status,
            driver_task_rx: None,
            driver_task_progress: None,
            driver_needs_reboot: false,
            pending_recovery,
            active_original_mic: None,
            app_icon_tex,
            active_section: ActiveSection::Soundboard,
            active_category: "ALL".to_string(),
            search_query: String::new(),
            focus_search_requested: false,
            sort_az: false,
            last_played_name: None,
            show_device_popover: false,
            show_overflow_menu: false,
            show_shortcuts_modal: false,
            mini_player: false,
            mini_always_on_top: true,
            saved_full_window_size: None,
            pad_editor: None,
            category_modal: None,
            capturing_stop_all_hotkey: false,
            pad_cache: HashMap::new(),
            decode_tx,
            decode_rx,
            banner,
            auto_activate_hybrid_pending,
            config_dirty: false,
        };

        app.enqueue_missing_pad_decodes(DEFAULT_SAMPLE_RATE);
        app
    }

    fn current_profile(&self) -> Option<&SoundboardProfile> {
        self.config.profiles.get(self.config.active_profile_index)
    }

    fn current_profile_mut(&mut self) -> Option<&mut SoundboardProfile> {
        self.config
            .profiles
            .get_mut(self.config.active_profile_index)
    }

    fn sync_hotkeys_for_active_profile(&mut self) {
        if let Some(profile) = self.config.profiles.get(self.config.active_profile_index) {
            let warnings = self.hotkeys.sync_profile(profile);
            if let Some(first) = warnings.first() {
                self.banner = Some(BannerMessage {
                    text: first.clone(),
                    is_error: true,
                });
            }
        }
    }

    fn enqueue_missing_pad_decodes(&mut self, target_rate: u32) {
        let Some(profile) = self.current_profile() else {
            return;
        };
        let pads = profile.pads.clone();
        for pad in pads {
            let needs_decode = match self.pad_cache.get(&pad.id) {
                Some(PadLoadState::Loading { path })
                | Some(PadLoadState::Ready { path, .. })
                | Some(PadLoadState::Error { path, .. }) => path != &pad.file_path,
                None => true,
            };
            if needs_decode {
                if pad.file_path.trim().is_empty() {
                    self.pad_cache.insert(
                        pad.id.clone(),
                        PadLoadState::Error {
                            path: pad.file_path.clone(),
                            message: "Path file audio kosong".to_string(),
                        },
                    );
                    continue;
                }
                self.pad_cache.insert(
                    pad.id.clone(),
                    PadLoadState::Loading {
                        path: pad.file_path.clone(),
                    },
                );
                let _ = self.decode_tx.send(DecodeRequest {
                    pad_id: pad.id,
                    path: pad.file_path,
                    target_sample_rate: target_rate,
                });
            }
        }
    }

    fn force_reload_all_pads(&mut self, target_rate: u32) {
        self.pad_cache.clear();
        self.enqueue_missing_pad_decodes(target_rate);
    }

    fn poll_decoder_responses(&mut self) {
        while let Ok(resp) = self.decode_rx.try_recv() {
            let still_matches = self
                .current_profile()
                .and_then(|p| p.pads.iter().find(|pad| pad.id == resp.pad_id))
                .map(|pad| pad.file_path == resp.path)
                .unwrap_or(false);
            if !still_matches {
                continue;
            }
            let state = match resp.result {
                Ok(audio) => PadLoadState::Ready {
                    path: resp.path,
                    audio,
                },
                Err(message) => PadLoadState::Error {
                    path: resp.path,
                    message,
                },
            };
            self.pad_cache.insert(resp.pad_id, state);
        }
    }

    fn refresh_devices(&mut self) {
        self.inventory = AudioEngineHandle::list_devices();
        self.recording_endpoints = list_recording_endpoints().unwrap_or_default();
        self.driver_status =
            inspect_driver_status_full(&self.inventory, &self.recording_endpoints);

        if self
            .config
            .physical_mic_name
            .as_deref()
            .map(|n| n.trim().is_empty() || is_virtual_audio_device_name(n))
            .unwrap_or(true)
        {
            self.config.physical_mic_name = detect_physical_input_name(
                &self.inventory.inputs,
                self.inventory.default_input.as_deref(),
            );
        }
        if self.config.virtual_output_name.is_none() {
            self.config.virtual_output_name = self.inventory.detected_virtual_output.clone();
        }
        if self
            .config
            .monitor_output_name
            .as_deref()
            .map(|n| n.trim().is_empty() || is_virtual_audio_device_name(n))
            .unwrap_or(true)
        {
            self.config.monitor_output_name = detect_physical_output_name(
                &self.inventory.outputs,
                self.inventory.default_output.as_deref(),
            );
        }
        if self.config.virtual_mic_endpoint_id.is_none() {
            self.config.virtual_mic_endpoint_id =
                find_virtual_mic_endpoint(&self.recording_endpoints, None).map(|ep| ep.id);
        }
        if self.driver_status.active_kind != VirtualCableKind::None {
            self.driver_needs_reboot = false;
        }
        self.config_dirty = true;
    }

    fn poll_driver_task(&mut self) {
        let mut finished: Option<(bool, String, bool)> = None;
        if let Some(rx) = &self.driver_task_rx {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    DriverTaskEvent::Progress(msg) => {
                        self.driver_task_progress = Some(msg);
                    }
                    DriverTaskEvent::Finished {
                        ok,
                        message,
                        needs_reboot,
                    } => {
                        finished = Some((ok, message, needs_reboot));
                    }
                }
            }
        }
        if let Some((ok, message, needs_reboot)) = finished {
            self.driver_task_rx = None;
            self.driver_task_progress = None;
            self.refresh_devices();
            if ok && needs_reboot && self.driver_status.active_kind == VirtualCableKind::None {
                self.driver_needs_reboot = true;
            }
            self.banner = Some(BannerMessage {
                text: message,
                is_error: !ok,
            });
        }
    }

    fn start_install_whql_cable(&mut self) {
        if self.driver_task_rx.is_some() {
            return;
        }
        self.driver_task_progress = Some("Menyiapkan instalasi driver virtual WHQL...".to_string());
        self.driver_task_rx = Some(spawn_install_whql_cable_one_click());
    }

    fn start_install_custom_voxclix_driver(&mut self) {
        if self.driver_task_rx.is_some() {
            return;
        }
        if let Some(pkg) = self.driver_status.custom_package.clone() {
            self.driver_task_progress =
                Some("Memasang driver VoxClix Virtual Audio Cable...".to_string());
            self.driver_task_rx = Some(spawn_install_custom_driver(pkg));
        } else {
            self.banner = Some(BannerMessage {
                text: "Paket driver VoxClix (driver/dist/x64/voxclix_vac.sys) belum ditemukan. Bangun dengan driver/build_driver.ps1 atau gunakan Pasang Driver WHQL (1-Klik).".to_string(),
                is_error: true,
            });
        }
    }

    fn start_uninstall_custom_voxclix_driver(&mut self) {
        if self.driver_task_rx.is_some() {
            return;
        }
        if let Some(oem) = self.driver_status.voxclix_oem_inf.clone() {
            self.driver_task_progress = Some(format!("Mencopot driver {oem}..."));
            self.driver_task_rx = Some(spawn_uninstall_custom_driver(oem));
        }
    }

    fn activate_voxclix(&mut self) {
        let virtual_out = self
            .config
            .virtual_output_name
            .clone()
            .or_else(|| self.inventory.detected_virtual_output.clone());

        if virtual_out.is_none() {
            self.banner = Some(BannerMessage {
                text: "Virtual Audio Cable belum terdeteksi. Klik 'Pasang Virtual Cable (1-Klik)' di banner atas atau buka menu Settings > Driver Virtual Audio Cable.".to_string(),
                is_error: true,
            });
            return;
        }

        let prev_rate = self.engine.telemetry().sample_rate;
        match self.engine.start_hybrid(
            self.config.physical_mic_name.clone(),
            virtual_out,
            self.config.monitor_output_name.clone(),
        ) {
            Ok(new_rate) => {
                if new_rate != prev_rate {
                    self.force_reload_all_pads(new_rate);
                }
                if self.config.auto_switch_default_mic {
                    self.perform_auto_switch();
                } else {
                    self.banner = Some(BannerMessage {
                        text: "VoxClix Hybrid aktif (Auto-Switch mikrofon OS dinonaktifkan)."
                            .to_string(),
                        is_error: false,
                    });
                }
            }
            Err(err) => {
                self.banner = Some(BannerMessage {
                    text: format!("Gagal mengaktifkan mode Hybrid: {err}"),
                    is_error: true,
                });
            }
        }
    }

    fn perform_auto_switch(&mut self) {
        let endpoints = list_recording_endpoints().unwrap_or_default();
        self.recording_endpoints = endpoints.clone();

        let original = match get_default_recording_endpoint() {
            Ok(ep) => ep,
            Err(err) => {
                self.banner = Some(BannerMessage {
                    text: format!(
                        "Audio Hybrid aktif, tetapi gagal membaca Default Microphone OS: {err}"
                    ),
                    is_error: true,
                });
                return;
            }
        };

        let Some(virtual_ep) =
            find_virtual_mic_endpoint(&endpoints, self.config.virtual_mic_endpoint_id.as_deref())
        else {
            self.banner = Some(BannerMessage {
                text: "Audio Hybrid aktif, tetapi endpoint recording virtual (CABLE Output / BlackHole) belum ditemukan untuk Auto-Switch. Atur manual di Settings.".to_string(),
                is_error: true,
            });
            return;
        };

        if virtual_ep.id == original.id {
            self.banner = Some(BannerMessage {
                text: format!(
                    "VoxClix aktif. Default Microphone OS sudah mengarah ke '{}'.",
                    virtual_ep.name
                ),
                is_error: false,
            });
            return;
        }

        let recovery = RecoveryState::new(
            original.id.clone(),
            original.name.clone(),
            virtual_ep.id.clone(),
            virtual_ep.name.clone(),
        );
        if let Err(err) = self.store.save_recovery(&recovery) {
            self.banner = Some(BannerMessage {
                text: format!(
                    "Gagal menyimpan berkas pemulihan sebelum mengganti mikrofon: {err}"
                ),
                is_error: true,
            });
            return;
        }

        match set_default_recording_endpoint(&virtual_ep.id) {
            Ok(()) => {
                register_active_restore(original.id.clone());
                self.active_original_mic = Some(original.clone());
                self.pending_recovery = Some(recovery);
                self.recording_endpoints = list_recording_endpoints().unwrap_or_default();
                self.banner = Some(BannerMessage {
                    text: format!(
                        "VoxClix aktif. Default Microphone OS dialihkan dari '{}' ke '{}'.",
                        original.name, virtual_ep.name
                    ),
                    is_error: false,
                });
            }
            Err(err) => {
                let _ = self.store.clear_recovery();
                self.pending_recovery = None;
                self.banner = Some(BannerMessage {
                    text: format!("Gagal mengalihkan Default Microphone OS: {err}"),
                    is_error: true,
                });
            }
        }
    }

    fn deactivate_voxclix(&mut self) {
        self.engine.stop_streams();
        match self.restore_active_mic() {
            Ok(Some(name)) => {
                self.banner = Some(BannerMessage {
                    text: format!(
                        "VoxClix dinonaktifkan. Default Microphone OS dikembalikan ke '{name}'."
                    ),
                    is_error: false,
                });
            }
            Ok(None) => {
                self.banner = Some(BannerMessage {
                    text: "VoxClix dinonaktifkan.".to_string(),
                    is_error: false,
                });
            }
            Err(err) => {
                self.banner = Some(BannerMessage {
                    text: format!("VoxClix dinonaktifkan, tetapi pemulihan mikrofon gagal: {err}"),
                    is_error: true,
                });
            }
        }
    }

    fn restore_active_mic(&mut self) -> Result<Option<String>, String> {
        let target = self
            .active_original_mic
            .take()
            .map(|ep| (ep.id, ep.name))
            .or_else(|| {
                self.pending_recovery.as_ref().map(|rec| {
                    (
                        rec.original_endpoint_id.clone(),
                        rec.original_endpoint_name.clone(),
                    )
                })
            });

        if let Some((orig_id, orig_name)) = target {
            set_default_recording_endpoint(&orig_id).map_err(|e| e.to_string())?;
            clear_active_restore();
            let _ = self.store.clear_recovery();
            self.pending_recovery = None;
            self.recording_endpoints = list_recording_endpoints().unwrap_or_default();
            Ok(Some(orig_name))
        } else {
            let _ = device_switcher::restore_if_active();
            clear_active_restore();
            Ok(None)
        }
    }

    fn trigger_pad(&mut self, pad_id: &str) {
        let telemetry = self.engine.telemetry();
        if telemetry.mode == EngineMode::Standby {
            let has_virtual = self
                .config
                .virtual_output_name
                .as_ref()
                .or(self.inventory.detected_virtual_output.as_ref())
                .is_some();
            if has_virtual {
                self.activate_voxclix();
                if self.engine.telemetry().mode == EngineMode::Standby {
                    return;
                }
            } else if let Err(err) = self
                .engine
                .start_preview(self.config.monitor_output_name.clone())
            {
                self.banner = Some(BannerMessage {
                    text: format!("Gagal membuka output audio monitor lokal: {err}"),
                    is_error: true,
                });
                return;
            }
        }

        let Some(pad) = self
            .current_profile()
            .and_then(|p| p.pads.iter().find(|pad| pad.id == pad_id))
            .cloned()
        else {
            return;
        };

        match self.pad_cache.get(&pad.id) {
            Some(PadLoadState::Ready { audio, .. }) => {
                self.last_played_name = Some(pad.name.clone());
                self.engine
                    .play_sound(pad.id.clone(), audio.clone(), pad.volume, pad.overlap);
            }
            Some(PadLoadState::Loading { .. }) => {
                self.banner = Some(BannerMessage {
                    text: format!("Audio '{}' masih dimuat...", pad.name),
                    is_error: false,
                });
            }
            Some(PadLoadState::Error { message, .. }) => {
                self.banner = Some(BannerMessage {
                    text: format!("Audio '{}' gagal diputar: {message}", pad.name),
                    is_error: true,
                });
            }
            None => {
                self.enqueue_missing_pad_decodes(self.engine.telemetry().sample_rate);
            }
        }
    }

    fn add_sound_files(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let mut added_count = 0usize;
        let mut skipped = Vec::new();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);

        let default_cat = if self.active_category != "ALL" && self.active_category != "FAVORIT" {
            self.active_category.clone()
        } else {
            self.current_profile()
                .and_then(|p| p.categories.first().cloned())
                .unwrap_or_default()
        };
        let default_fav = self.active_category.eq_ignore_ascii_case("FAVORIT");

        if let Some(profile) = self.current_profile_mut() {
            for (idx, path) in paths.into_iter().enumerate() {
                if !is_supported_audio_path(&path) {
                    skipped.push(path.display().to_string());
                    continue;
                }
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Efek Suara")
                    .to_string();
                let id = format!("pad-{stamp}-{idx}-{}", profile.pads.len() + 1);
                let motif = PAD_MOTIFS[(profile.pads.len() + idx) % PAD_MOTIFS.len()].to_string();
                let accent_hex = default_accent_for_category(&default_cat).to_string();
                profile.pads.push(SoundPad {
                    id,
                    name,
                    file_path: path.to_string_lossy().into_owned(),
                    volume: 1.0,
                    hotkey: None,
                    overlap: false,
                    category: default_cat.clone(),
                    favorite: default_fav,
                    motif,
                    accent_hex,
                });
                added_count += 1;
            }
        }

        if added_count > 0 {
            self.config_dirty = true;
            self.enqueue_missing_pad_decodes(self.engine.telemetry().sample_rate);
            self.banner = Some(BannerMessage {
                text: format!("{added_count} efek suara berhasil ditambahkan."),
                is_error: false,
            });
        }
        if !skipped.is_empty() {
            self.banner = Some(BannerMessage {
                text: format!(
                    "Format file tidak didukung (hanya WAV, MP3, FLAC, OGG): {}",
                    skipped.join(", ")
                ),
                is_error: true,
            });
        }
    }

    fn open_add_sound_modal(&mut self) {
        let default_cat = if self.active_category != "ALL" && self.active_category != "FAVORIT" {
            self.active_category.clone()
        } else {
            self.current_profile()
                .and_then(|p| p.categories.first().cloned())
                .unwrap_or_default()
        };
        let accent = default_accent_for_category(&default_cat).to_string();
        self.pad_editor = Some(PadEditorDraft {
            pad_id: None,
            name: String::new(),
            file_path: String::new(),
            category: default_cat,
            motif: "wave".to_string(),
            accent_hex: accent,
            hotkey: String::new(),
            volume: 1.0,
            overlap: false,
            favorite: self.active_category.eq_ignore_ascii_case("FAVORIT"),
            capturing_hotkey: false,
            error: None,
        });
    }

    fn open_edit_pad_modal(&mut self, pad: &SoundPad) {
        self.pad_editor = Some(PadEditorDraft {
            pad_id: Some(pad.id.clone()),
            name: pad.name.clone(),
            file_path: pad.file_path.clone(),
            category: pad.category.clone(),
            motif: pad.motif.clone(),
            accent_hex: pad.accent_hex.clone(),
            hotkey: pad.hotkey.clone().unwrap_or_default(),
            volume: pad.volume,
            overlap: pad.overlap,
            favorite: pad.favorite,
            capturing_hotkey: false,
            error: None,
        });
    }

    fn open_category_modal(&mut self, edit_target: Option<String>, focus_new: bool) {
        self.category_modal = Some(CategoryManagerModal {
            new_name: String::new(),
            editing_draft: edit_target.clone().unwrap_or_default(),
            editing_original: edit_target,
            error: None,
            focus_new_input: focus_new,
        });
    }

    fn process_global_hotkeys(&mut self) {
        let actions = self.hotkeys.poll_actions();
        for action in actions {
            match action {
                HotkeyAction::StopAll => self.engine.stop_all(),
                HotkeyAction::TriggerPad(pad_id) => self.trigger_pad(&pad_id),
            }
        }
    }

    fn has_open_modal(&self) -> bool {
        self.pad_editor.is_some()
            || self.category_modal.is_some()
            || self.show_shortcuts_modal
    }

    fn enter_mini_player(&mut self, ctx: &egui::Context) {
        if self.mini_player {
            return;
        }
        let current_size = ctx.screen_rect().size();
        if current_size.x >= 500.0 && current_size.y >= 400.0 {
            self.saved_full_window_size = Some(current_size);
        }
        self.mini_player = true;
        self.show_device_popover = false;
        self.show_overflow_menu = false;
        self.show_shortcuts_modal = false;
        self.pad_editor = None;
        self.category_modal = None;

        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(vec2(280.0, 300.0)));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(380.0, 520.0)));
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if self.mini_always_on_top {
            egui::WindowLevel::AlwaysOnTop
        } else {
            egui::WindowLevel::Normal
        }));
    }

    fn exit_mini_player(&mut self, ctx: &egui::Context) {
        if !self.mini_player {
            return;
        }
        self.mini_player = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
            egui::WindowLevel::Normal,
        ));
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(vec2(720.0, 560.0)));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(
            self.saved_full_window_size
                .unwrap_or_else(|| vec2(1180.0, 760.0)),
        ));
    }

    fn toggle_mini_always_on_top(&mut self, ctx: &egui::Context) {
        self.mini_always_on_top = !self.mini_always_on_top;
        if self.mini_player {
            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if self.mini_always_on_top {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            }));
        }
    }

    fn render_top_chrome(&mut self, ctx: &egui::Context, telemetry: &EngineTelemetry) {
        egui::TopBottomPanel::top("voxclix_chrome_bar")
            .exact_height(44.0)
            .frame(
                Frame::new()
                    .fill(BG_CHROME)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(12, 4)),
            )
            .show(ctx, |ui| {
                ui.columns(3, |cols| {
                    // Left: Official Icon + VOXCLIX Wordmark
                    cols[0].horizontal_centered(|ui| {
                        if let Some(tex) = &self.app_icon_tex {
                            ui.add(egui::Image::new((tex.id(), vec2(22.0, 22.0))));
                            ui.add_space(6.0);
                        }
                        ui.label(
                            RichText::new("VOXCLIX")
                                .size(14.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                    });

                    // Center: Geometric Waveform Emblem
                    cols[1].centered_and_justified(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(34.0, 18.0), Sense::hover());
                        paint_titlebar_waveform(
                            ui.painter(),
                            rect,
                            telemetry.out_peak.max(telemetry.sfx_peak),
                            telemetry.mode == EngineMode::HybridActive
                                || telemetry.active_voices > 0,
                        );
                    });

                    // Right: Device Status Popover, Shortcuts Modal, Refresh Devices
                    cols[2].with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;

                        if self
                            .chrome_icon_button(ui, "refresh", false, "Muat ulang perangkat audio")
                            .clicked()
                        {
                            self.refresh_devices();
                            self.banner = Some(BannerMessage {
                                text: "Daftar perangkat audio diperbarui.".to_string(),
                                is_error: false,
                            });
                        }

                        if self
                            .chrome_icon_button(
                                ui,
                                "help",
                                self.show_shortcuts_modal,
                                "Pintasan keyboard",
                            )
                            .clicked()
                        {
                            self.show_shortcuts_modal = !self.show_shortcuts_modal;
                            self.show_device_popover = false;
                            self.show_overflow_menu = false;
                        }

                        if self
                            .chrome_icon_button(
                                ui,
                                "device",
                                self.show_device_popover,
                                "Status routing audio",
                            )
                            .clicked()
                        {
                            self.show_device_popover = !self.show_device_popover;
                            self.show_overflow_menu = false;
                        }

                        if self
                            .chrome_icon_button(
                                ui,
                                "mini",
                                self.mini_player,
                                "Mode Mini Player (Ctrl+M)",
                            )
                            .clicked()
                        {
                            self.enter_mini_player(ctx);
                        }
                    });
                });
            });

        // Floating Audio Routing Status Popover (exact .chrome-popover match)
        if self.show_device_popover {
            let screen = ctx.screen_rect();
            let popover_pos = pos2((screen.right() - 310.0).max(12.0), 50.0);
            egui::Area::new(egui::Id::new("voxclix_device_popover"))
                .order(Order::Foreground)
                .fixed_pos(popover_pos)
                .show(ctx, |ui| {
                    Frame::new()
                        .fill(BG_SIDEBAR)
                        .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(14))
                        .show(ui, |ui| {
                            ui.set_width(272.0);
                            ui.label(
                                RichText::new("Status Routing Audio")
                                    .size(13.5)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.add_space(6.0);

                            let mic_name = self
                                .config
                                .physical_mic_name
                                .as_deref()
                                .unwrap_or("Default Sistem");
                            let vout_name = self
                                .config
                                .virtual_output_name
                                .as_deref()
                                .unwrap_or("Belum terdeteksi");
                            let mon_name = self
                                .config
                                .monitor_output_name
                                .as_deref()
                                .unwrap_or("Default Sistem");
                            let os_def = self
                                .recording_endpoints
                                .iter()
                                .find(|e| e.is_default)
                                .map(|e| e.name.as_str())
                                .unwrap_or("Tidak diketahui");

                            ui.label(
                                RichText::new(format!("Mikrofon: {mic_name}"))
                                    .size(12.0)
                                    .color(TEXT_SECONDARY),
                            );
                            ui.label(
                                RichText::new(format!("Virtual Cable: {vout_name}"))
                                    .size(12.0)
                                    .color(TEXT_SECONDARY),
                            );
                            ui.label(
                                RichText::new(format!("Monitor: {mon_name}"))
                                    .size(12.0)
                                    .color(TEXT_SECONDARY),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "Default Mic OS: {os_def} ({} Hz)",
                                    telemetry.sample_rate
                                ))
                                .size(12.0)
                                .color(ACCENT),
                            );

                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                let is_hybrid = telemetry.mode == EngineMode::HybridActive;
                                let label = if is_hybrid {
                                    "Nonaktifkan Hybrid"
                                } else {
                                    "Aktifkan Hybrid"
                                };
                                let btn = egui::Button::new(
                                    RichText::new(label)
                                        .strong()
                                        .color(if is_hybrid { TEXT_PRIMARY } else { TEXT_ON_ACCENT }),
                                )
                                .fill(if is_hybrid { DANGER_BG } else { ACCENT_FILL })
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    if is_hybrid { DANGER } else { ACCENT_FILL },
                                ))
                                .min_size(vec2(0.0, 34.0));
                                if ui.add(btn).clicked() {
                                    if is_hybrid {
                                        self.deactivate_voxclix();
                                    } else {
                                        self.activate_voxclix();
                                    }
                                    self.show_device_popover = false;
                                }

                                if ui
                                    .add(
                                        egui::Button::new("Settings")
                                            .fill(BG_SURFACE)
                                            .min_size(vec2(0.0, 34.0)),
                                    )
                                    .clicked()
                                {
                                    self.active_section = ActiveSection::Settings;
                                    self.show_device_popover = false;
                                }
                            });
                        });
                });
        }
    }

    fn chrome_icon_button(
        &self,
        ui: &mut egui::Ui,
        icon: &str,
        expanded: bool,
        tooltip: &str,
    ) -> egui::Response {
        let (rect, resp) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::click());
        let bg = if expanded {
            BG_SURFACE
        } else if resp.is_pointer_button_down_on() {
            BG_SURFACE_HOVER
        } else if resp.hovered() {
            BG_SURFACE
        } else {
            Color32::TRANSPARENT
        };
        let border = if expanded {
            Stroke::new(1.0_f32, BORDER_CHIP)
        } else {
            Stroke::NONE
        };
        ui.painter()
            .rect(rect, CornerRadius::same(6), bg, border, StrokeKind::Inside);

        let icon_color = if expanded {
            ACCENT
        } else if resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        };
        let icon_rect = Rect::from_center_size(rect.center(), vec2(16.0, 16.0));
        paint_small_icon(ui.painter(), icon_rect, icon, icon_color);
        resp.on_hover_text(tooltip)
    }

    fn render_sidebar(&mut self, ctx: &egui::Context) {
        let collapsed = self.config.sidebar_collapsed;
        let width = if collapsed { 64.0 } else { 196.0 };

        egui::SidePanel::left("voxclix_sidebar")
            .resizable(false)
            .exact_width(width)
            .frame(
                Frame::new()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(Margin {
                        left: 0,
                        right: 0,
                        top: 12,
                        bottom: 8,
                    }),
            )
            .show(ctx, |ui| {
                // Upper Navigation Items
                for (section, icon, label) in [
                    (ActiveSection::Soundboard, NavIcon::Soundboard, "SOUNDBOARD"),
                    (ActiveSection::MixerAndFx, NavIcon::Voicelab, "MIXER & MIC FX"),
                ] {
                    if self.render_nav_button(ui, section, icon, label, collapsed) {
                        self.active_section = section;
                        self.show_overflow_menu = false;
                    }
                }

                // Footer Navigation Items + Collapse Rail Button
                ui.with_layout(egui::Layout::bottom_up(Align::Min), |ui| {
                    // Collapse button
                    let (crect, cresp) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
                    if cresp.hovered() {
                        ui.painter().rect_filled(
                            crect,
                            CornerRadius::ZERO,
                            Color32::from_rgba_unmultiplied(255, 255, 255, 13),
                        );
                    }
                    let icon_name = if collapsed {
                        "collapse_right"
                    } else {
                        "collapse_left"
                    };
                    let icon_color = if cresp.hovered() {
                        TEXT_PRIMARY
                    } else {
                        TEXT_SECONDARY
                    };
                    paint_small_icon(
                        ui.painter(),
                        Rect::from_center_size(crect.center(), vec2(16.0, 16.0)),
                        icon_name,
                        icon_color,
                    );
                    if cresp
                        .on_hover_text(if collapsed {
                            "Perluas navigasi samping"
                        } else {
                            "Ciutkan navigasi samping"
                        })
                        .clicked()
                    {
                        self.config.sidebar_collapsed = !self.config.sidebar_collapsed;
                        self.config_dirty = true;
                    }

                    for (section, icon, label) in [
                        (ActiveSection::Guides, NavIcon::Guides, "GUIDES"),
                        (ActiveSection::Settings, NavIcon::Settings, "SETTINGS"),
                    ] {
                        if self.render_nav_button(ui, section, icon, label, collapsed) {
                            self.active_section = section;
                            self.show_overflow_menu = false;
                        }
                    }

                    // Subtle footer divider
                    let (div_rect, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::hover());
                    ui.painter().line_segment(
                        [
                            pos2(div_rect.left(), div_rect.center().y),
                            pos2(div_rect.right(), div_rect.center().y),
                        ],
                        Stroke::new(1.0_f32, BORDER_SUBTLE),
                    );
                });
            });
    }

    fn render_nav_button(
        &self,
        ui: &mut egui::Ui,
        section: ActiveSection,
        icon: NavIcon,
        label: &str,
        collapsed: bool,
    ) -> bool {
        let is_active = self.active_section == section;
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
        let painter = ui.painter();

        if is_active {
            painter.rect_filled(rect, CornerRadius::ZERO, ACCENT_NAV_BG);
            let stripe = Rect::from_min_size(rect.min, vec2(3.0, rect.height()));
            painter.rect_filled(stripe, CornerRadius::ZERO, ACCENT);
        } else if resp.hovered() {
            painter.rect_filled(
                rect,
                CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(255, 255, 255, 13),
            );
        }

        let color = if is_active {
            ACCENT
        } else if resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        };

        if collapsed {
            let icon_rect = Rect::from_center_size(rect.center(), vec2(18.0, 18.0));
            paint_nav_icon(painter, icon_rect, icon, color);
            resp.on_hover_text(label).clicked()
        } else {
            let icon_center = pos2(rect.left() + 26.0, rect.center().y);
            let icon_rect = Rect::from_center_size(icon_center, vec2(18.0, 18.0));
            paint_nav_icon(painter, icon_rect, icon, color);
            painter.text(
                pos2(rect.left() + 46.0, rect.center().y),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(11.0),
                color,
            );
            resp.clicked()
        }
    }

    fn render_bottom_bar(&mut self, ctx: &egui::Context, telemetry: &EngineTelemetry) {
        egui::TopBottomPanel::bottom("voxclix_bottom_bar")
            .min_height(56.0)
            .frame(
                Frame::new()
                    .fill(BG_CHROME)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(16, 8)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 16.0;

                    // Switch 1: Hear Myself (Monitor Headphone SFX Sidetone)
                    let mut hear_myself = !self.config.monitor_muted;
                    if pill_switch(ui, "Hear Myself", &mut hear_myself, true)
                        .on_hover_text("Dengarkan efek soundboard di headphone sendiri (tanpa gema mic)")
                        .changed()
                    {
                        self.config.monitor_muted = !hear_myself;
                        self.engine
                            .set_mutes(self.config.mic_muted, self.config.monitor_muted);
                        self.config_dirty = true;
                    }

                    // Switch 2: VoxClix Hybrid + Auto-Switch Default Mic
                    let mut hybrid_active = telemetry.mode == EngineMode::HybridActive;
                    if pill_switch(ui, "VoxClix Hybrid", &mut hybrid_active, false)
                        .on_hover_text(
                            "Aktifkan mixing mic + soundboard ke Virtual Cable dan Auto-Switch Default Mic OS",
                        )
                        .changed()
                    {
                        if hybrid_active {
                            self.activate_voxclix();
                        } else {
                            self.deactivate_voxclix();
                        }
                    }

                    // Switch 3: Real-time Mic FX
                    let mut mic_fx_on = self.config.mic_fx.enabled;
                    if pill_switch(ui, "Mic FX", &mut mic_fx_on, false)
                        .on_hover_text("Aktifkan rantai efek mikrofon (Noise Gate, Pitch Shift, Reverb)")
                        .changed()
                    {
                        self.config.mic_fx.enabled = mic_fx_on;
                        self.engine.update_mic_fx(self.config.mic_fx);
                        self.config_dirty = true;
                    }

                    // Right side status & master SFX output slider
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;

                        // Output volume readout + slider
                        ui.label(
                            RichText::new(format!("{:.0}%", self.config.sfx_volume * 100.0))
                                .size(11.5)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        let slider = ui.add_sized(
                            vec2(96.0, 20.0),
                            egui::Slider::new(&mut self.config.sfx_volume, 0.0..=2.0)
                                .show_value(false),
                        );
                        if slider.changed() {
                            self.engine.set_gains(
                                self.config.mic_volume,
                                self.config.sfx_volume,
                                self.config.monitor_volume,
                            );
                            self.config_dirty = true;
                        }
                        ui.label(
                            RichText::new("OUTPUT")
                                .size(11.0)
                                .strong()
                                .color(TEXT_SECONDARY),
                        );

                        // Mini VU Bar
                        paint_vu_bar(ui, telemetry.out_peak, 52.0, 8.0, ACCENT);

                        // Active / Playing status readout
                        let active_text = if telemetry.active_voices > 0 {
                            if let Some(first_id) = telemetry.playing_pad_ids.first() {
                                let name = self
                                    .current_profile()
                                    .and_then(|p| p.pads.iter().find(|pad| &pad.id == first_id))
                                    .map(|p| p.name.as_str())
                                    .unwrap_or("Suara");
                                if telemetry.active_voices > 1 {
                                    format!("{name} (+{})", telemetry.active_voices - 1)
                                } else {
                                    name.to_string()
                                }
                            } else {
                                format!("{} suara", telemetry.active_voices)
                            }
                        } else {
                            self.last_played_name
                                .clone()
                                .unwrap_or_else(|| "Tidak ada".to_string())
                        };

                        ui.with_layout(egui::Layout::left_to_right(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.label(RichText::new("Aktif:").size(12.0).color(TEXT_SECONDARY));
                            ui.label(RichText::new(active_text).size(12.0).strong().color(ACCENT));
                        });

                        // Stop All button when voices are active
                        if telemetry.active_voices > 0 {
                            let stop_btn = egui::Button::new(
                                RichText::new(format!("Hentikan ({})", telemetry.active_voices))
                                    .size(11.5)
                                    .strong()
                                    .color(DANGER),
                            )
                            .fill(DANGER_BG)
                            .stroke(Stroke::new(1.0_f32, DANGER))
                            .min_size(vec2(0.0, 32.0));
                            if ui.add(stop_btn).clicked() {
                                self.engine.stop_all();
                            }
                        }
                    });
                });
            });
    }

    fn render_banners(&mut self, ui: &mut egui::Ui, telemetry: &EngineTelemetry) {
        if let Some(rec) = self.pending_recovery.clone() {
            if self.active_original_mic.is_none() {
                Frame::new()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.5_f32, ACCENT))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "Pemulihan Mikrofon: sesi sebelumnya berhenti sebelum mengembalikan '{}' (dialihkan ke '{}').",
                                    rec.original_endpoint_name, rec.switched_to_endpoint_name
                                ))
                                .color(TEXT_PRIMARY)
                                .strong(),
                            );
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Pulihkan Mikrofon Asli")
                                            .color(TEXT_ON_ACCENT)
                                            .strong(),
                                    )
                                    .fill(ACCENT_FILL)
                                    .min_size(vec2(0.0, 34.0)),
                                )
                                .clicked()
                            {
                                match self.restore_active_mic() {
                                    Ok(Some(name)) => {
                                        self.banner = Some(BannerMessage {
                                            text: format!(
                                                "Mikrofon default OS berhasil dipulihkan ke '{name}'."
                                            ),
                                            is_error: false,
                                        });
                                    }
                                    Ok(None) => {}
                                    Err(err) => {
                                        self.banner = Some(BannerMessage {
                                            text: format!("Gagal memulihkan mikrofon: {err}"),
                                            is_error: true,
                                        });
                                    }
                                }
                            }
                            if ui
                                .add(
                                    egui::Button::new("Abaikan")
                                        .fill(BG_SURFACE)
                                        .min_size(vec2(0.0, 34.0)),
                                )
                                .clicked()
                            {
                                let _ = self.store.clear_recovery();
                                self.pending_recovery = None;
                            }
                        });
                    });
                ui.add_space(10.0);
            }
        }

        if self.inventory.detected_virtual_output.is_none()
            && self.config.virtual_output_name.is_none()
        {
            let busy = self.driver_task_rx.is_some();
            let has_compiled_custom = self
                .driver_status
                .custom_package
                .as_ref()
                .map(|p| p.has_compiled_sys)
                .unwrap_or(false);

            Frame::new()
                .fill(BG_SIDEBAR)
                .stroke(Stroke::new(
                    1.0_f32,
                    if busy { ACCENT } else { BORDER_CHIP },
                ))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(12))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let status_text = if let Some(progress) = &self.driver_task_progress {
                            progress.as_str()
                        } else if self.driver_needs_reboot {
                            "Instalasi driver virtual selesai. Restart Windows bila perangkat Virtual Audio Cable belum muncul, lalu klik Muat Ulang."
                        } else {
                            "Virtual Audio Cable belum terpasang. Mode Uji Lokal tetap aktif di headphone; pasang langsung dari dalam VoxClix untuk Zoom, Meet, dan Discord."
                        };
                        ui.label(
                            RichText::new(status_text)
                                .size(12.5)
                                .color(if busy { ACCENT } else { TEXT_SECONDARY }),
                        );

                        if !busy {
                            if has_compiled_custom {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Pasang Driver VoxClix")
                                                .strong()
                                                .color(TEXT_ON_ACCENT),
                                        )
                                        .fill(ACCENT_FILL)
                                        .min_size(vec2(0.0, 32.0)),
                                    )
                                    .clicked()
                                {
                                    self.start_install_custom_voxclix_driver();
                                }
                            } else if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Pasang Virtual Cable (1-Klik)")
                                            .strong()
                                            .color(TEXT_ON_ACCENT),
                                    )
                                    .fill(ACCENT_FILL)
                                    .min_size(vec2(0.0, 32.0)),
                                )
                                .on_hover_text("Unduh resmi, verifikasi tanda tangan WHQL, dan pasang langsung dari VoxClix")
                                .clicked()
                            {
                                self.start_install_whql_cable();
                            }

                            if ui
                                .add(
                                    egui::Button::new("Kelola Driver")
                                        .fill(BG_SURFACE)
                                        .min_size(vec2(0.0, 32.0)),
                                )
                                .clicked()
                            {
                                self.active_section = ActiveSection::Settings;
                            }
                            if ui
                                .add(
                                    egui::Button::new("Muat Ulang")
                                        .fill(BG_SURFACE)
                                        .min_size(vec2(0.0, 32.0)),
                                )
                                .clicked()
                            {
                                self.refresh_devices();
                            }
                        }
                    });
                });
            ui.add_space(10.0);
        }

        let active_banner = self.banner.clone().or_else(|| {
            telemetry.last_error.clone().map(|text| BannerMessage {
                text,
                is_error: true,
            })
        });

        if let Some(msg) = active_banner {
            let (fill, stroke_col, txt_col) = if msg.is_error {
                (DANGER_BG, DANGER, TEXT_PRIMARY)
            } else {
                (BG_SIDEBAR, ACCENT, TEXT_PRIMARY)
            };
            Frame::new()
                .fill(fill)
                .stroke(Stroke::new(1.0_f32, stroke_col))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&msg.text).size(12.5).color(txt_col));
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Tutup").clicked() {
                                self.banner = None;
                            }
                        });
                    });
                });
            ui.add_space(10.0);
        }
    }

    fn render_soundboard_section(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        telemetry: &EngineTelemetry,
    ) {
        // Toolbar Row: Full-width Pill Search Input + Primary Studio-Red CTA + Overflow Menu
        let mut overflow_anchor = pos2(0.0, 0.0);
        let toolbar_w = ui.available_width();
        let add_btn_w = 136.0;
        let dots_btn_w = 42.0;
        let toolbar_gap = 10.0;
        let search_frame_chrome = 30.0; // 14px left + 14px right margin + 2px stroke

        let render_search_field = |app: &mut Self, ui: &mut egui::Ui, inner_w: f32| {
            Frame::new()
                .fill(BG_INPUT)
                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(22))
                .inner_margin(Margin::symmetric(14, 9))
                .show(ui, |ui| {
                    ui.set_width(inner_w);
                    ui.horizontal(|ui| {
                        let (icon_rect, _) =
                            ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                        paint_small_icon(ui.painter(), icon_rect, "search", TEXT_SECONDARY);

                        let input_w = (inner_w - if app.search_query.is_empty() { 34.0 } else { 62.0 })
                            .max(100.0);
                        let edit = ui.add_sized(
                            vec2(input_w, 22.0),
                            egui::TextEdit::singleline(&mut app.search_query)
                                .frame(false)
                                .hint_text("Cari efek suara atau shortcut... (/)"),
                        );
                        if app.focus_search_requested {
                            edit.request_focus();
                            app.focus_search_requested = false;
                        }

                        if !app.search_query.is_empty()
                            && ui
                                .add(
                                    egui::Button::new(RichText::new("x").color(TEXT_SECONDARY))
                                        .frame(false)
                                        .min_size(vec2(22.0, 22.0)),
                                )
                                .on_hover_text("Hapus pencarian")
                                .clicked()
                        {
                            app.search_query.clear();
                            edit.request_focus();
                        }
                    });
                });
        };

        let render_add_sound_btn = |app: &mut Self, ui: &mut egui::Ui| {
            let add_btn = egui::Button::new(
                RichText::new("+ Tambah Suara")
                    .size(13.0)
                    .strong()
                    .color(TEXT_ON_ACCENT),
            )
            .fill(ACCENT_FILL)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(6))
            .min_size(vec2(add_btn_w, 42.0));
            if ui.add(add_btn).clicked() {
                app.open_add_sound_modal();
            }
        };

        let render_dots_btn = |app: &mut Self, ui: &mut egui::Ui, anchor: &mut egui::Pos2| {
            let (dots_rect, dots_resp) =
                ui.allocate_exact_size(vec2(dots_btn_w, 42.0), Sense::click());
            let dots_bg = if app.show_overflow_menu || dots_resp.hovered() {
                BG_SURFACE
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect(
                dots_rect,
                CornerRadius::same(6),
                dots_bg,
                if app.show_overflow_menu {
                    Stroke::new(1.0_f32, BORDER_CHIP)
                } else {
                    Stroke::NONE
                },
                StrokeKind::Inside,
            );
            paint_small_icon(
                ui.painter(),
                Rect::from_center_size(dots_rect.center(), vec2(18.0, 18.0)),
                "dots",
                if app.show_overflow_menu || dots_resp.hovered() {
                    TEXT_PRIMARY
                } else {
                    TEXT_SECONDARY
                },
            );
            *anchor = pos2((dots_rect.right() - 224.0).max(16.0), dots_rect.bottom() + 6.0);
            if dots_resp
                .on_hover_text("Opsi urutan, kategori, dan file")
                .clicked()
            {
                app.show_overflow_menu = !app.show_overflow_menu;
                app.show_device_popover = false;
            }
        };

        if toolbar_w >= 440.0 {
            let search_inner_w =
                (toolbar_w - add_btn_w - dots_btn_w - toolbar_gap * 2.0 - search_frame_chrome)
                    .max(160.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = vec2(toolbar_gap, 8.0);
                render_search_field(self, ui, search_inner_w);
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = toolbar_gap;
                    render_dots_btn(self, ui, &mut overflow_anchor);
                    render_add_sound_btn(self, ui);
                });
            });
        } else {
            let search_inner_w = (toolbar_w - search_frame_chrome).max(160.0);
            render_search_field(self, ui, search_inner_w);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = toolbar_gap;
                render_add_sound_btn(self, ui);
                render_dots_btn(self, ui, &mut overflow_anchor);
            });
        }

        // Floating Overflow Menu Popover
        if self.show_overflow_menu {
            egui::Area::new(egui::Id::new("voxclix_overflow_menu"))
                .order(Order::Foreground)
                .fixed_pos(overflow_anchor)
                .show(ctx, |ui| {
                    Frame::new()
                        .fill(BG_SIDEBAR)
                        .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_width(214.0);

                            ui.label(
                                RichText::new("URUTAN")
                                    .size(10.5)
                                    .strong()
                                    .color(TEXT_SECONDARY),
                            );
                            if self.overflow_menu_item(ui, "Urutan Bawaan", !self.sort_az) {
                                self.sort_az = false;
                                self.show_overflow_menu = false;
                            }
                            if self.overflow_menu_item(ui, "Nama (A ke Z)", self.sort_az) {
                                self.sort_az = true;
                                self.show_overflow_menu = false;
                            }

                            ui.separator();
                            ui.label(
                                RichText::new("KATEGORI & FILE")
                                    .size(10.5)
                                    .strong()
                                    .color(TEXT_SECONDARY),
                            );
                            if self.overflow_menu_item(ui, "Kelola Kategori...", false) {
                                self.open_category_modal(None, false);
                                self.show_overflow_menu = false;
                            }
                            if self.overflow_menu_item(ui, "Tambah Banyak File...", false) {
                                self.show_overflow_menu = false;
                                if let Some(files) = rfd::FileDialog::new()
                                    .add_filter("Audio (WAV, MP3, FLAC, OGG)", SUPPORTED_EXTENSIONS)
                                    .pick_files()
                                {
                                    self.add_sound_files(files);
                                }
                            }
                        });
                });
        }

        ui.add_space(12.0);

        // Category Filter Chips Row (left) + Dedicated '+' and 'Kelola Kategori' actions (right)
        let categories: Vec<String> = self
            .current_profile()
            .map(|p| p.categories.clone())
            .unwrap_or_else(default_categories);
        let fav_total = self
            .current_profile()
            .map(|p| p.pads.iter().filter(|pad| pad.favorite).count())
            .unwrap_or(0);

        let (fav_pads, other_pads): (Vec<SoundPad>, Vec<SoundPad>) = self
            .current_profile()
            .map(|p| {
                let (f, o) = p.partition_filtered_pads(
                    &self.active_category,
                    &self.search_query,
                    self.sort_az,
                );
                (
                    f.into_iter().cloned().collect(),
                    o.into_iter().cloned().collect(),
                )
            })
            .unwrap_or_default();
        let shown_count = fav_pads.len() + other_pads.len();

        let mut delete_category_req: Option<String> = None;
        let mut edit_category_req: Option<String> = None;
        let mut open_add_cat = false;
        let mut open_manage_cat = false;

        let avail_bar_w = ui.available_width();
        let right_actions_w = 158.0; // 118 ('Kelola Kategori') + 8 gap + 32 ('+')
        let side_by_side = avail_bar_w >= 520.0;

        let render_cat_chips = |app: &mut Self,
                                ui: &mut egui::Ui,
                                edit_req: &mut Option<String>,
                                del_req: &mut Option<String>| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);

                if app
                    .render_category_chip(
                        ui,
                        "ALL",
                        app.active_category.eq_ignore_ascii_case("ALL"),
                        false,
                    )
                    .clicked()
                {
                    app.active_category = "ALL".to_string();
                }

                let fav_chip_label = if fav_total > 0 {
                    format!("FAVORIT ({fav_total})")
                } else {
                    "FAVORIT".to_string()
                };
                if app
                    .render_category_chip(
                        ui,
                        &fav_chip_label,
                        app.active_category.eq_ignore_ascii_case("FAVORIT"),
                        true,
                    )
                    .clicked()
                {
                    app.active_category = "FAVORIT".to_string();
                }

                for cat in &categories {
                    let selected = app.active_category.eq_ignore_ascii_case(cat);
                    let resp = app.render_category_chip(
                        ui,
                        &cat.to_ascii_uppercase(),
                        selected,
                        false,
                    );
                    if resp.clicked() {
                        app.active_category = cat.clone();
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Edit Kategori").clicked() {
                            *edit_req = Some(cat.clone());
                            ui.close_menu();
                        }
                        if ui
                            .button(RichText::new("Hapus Kategori").color(DANGER))
                            .clicked()
                        {
                            *del_req = Some(cat.clone());
                            ui.close_menu();
                        }
                    });
                }
            });
        };

        let render_plus_cat_btn = |ui: &mut egui::Ui, add_clicked: &mut bool| {
            // Crisp 32x32 circular '+' button
            let (plus_rect, plus_resp) =
                ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
            let plus_bg = if plus_resp.hovered() {
                ACCENT_TINT
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect(
                plus_rect,
                CornerRadius::same(16),
                plus_bg,
                Stroke::new(1.2_f32, ACCENT),
                StrokeKind::Inside,
            );
            paint_small_icon(
                ui.painter(),
                Rect::from_center_size(plus_rect.center(), vec2(14.0, 14.0)),
                "plus",
                ACCENT,
            );
            if plus_resp.on_hover_text("Tambah kategori baru").clicked() {
                *add_clicked = true;
            }
        };

        let render_manage_cat_btn = |ui: &mut egui::Ui, manage_clicked: &mut bool| {
            // Clean 'Kelola Kategori' pill button
            let manage_btn = egui::Button::new(
                RichText::new("Kelola Kategori")
                    .size(11.5)
                    .strong()
                    .color(TEXT_CHIP),
            )
            .fill(BG_SURFACE)
            .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
            .corner_radius(CornerRadius::same(16))
            .min_size(vec2(118.0, 32.0));
            if ui
                .add(manage_btn)
                .on_hover_text("Tambah, ubah nama, atau hapus kategori")
                .clicked()
            {
                *manage_clicked = true;
            }
        };

        if side_by_side {
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width((avail_bar_w - right_actions_w - 12.0).max(200.0));
                    render_cat_chips(self, ui, &mut edit_category_req, &mut delete_category_req);
                });
                ui.with_layout(egui::Layout::right_to_left(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    render_manage_cat_btn(ui, &mut open_manage_cat);
                    render_plus_cat_btn(ui, &mut open_add_cat);
                });
            });
        } else {
            render_cat_chips(self, ui, &mut edit_category_req, &mut delete_category_req);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                render_plus_cat_btn(ui, &mut open_add_cat);
                render_manage_cat_btn(ui, &mut open_manage_cat);
            });
        }

        if open_add_cat {
            self.open_category_modal(None, true);
        }
        if open_manage_cat {
            self.open_category_modal(None, false);
        }
        if let Some(cat_to_edit) = edit_category_req {
            self.open_category_modal(Some(cat_to_edit), false);
        }
        if let Some(cat_to_del) = delete_category_req {
            self.handle_delete_category(&cat_to_del);
        }

        ui.add_space(22.0);

        // Sound Grid with Pinned Favorites at the Very Top!
        let total_pads_in_profile = self.current_profile().map(|p| p.pads.len()).unwrap_or(0);

        if total_pads_in_profile == 0 {
            self.render_state_panel(
                ui,
                "Belum ada efek suara",
                "Klik '+ Tambah Suara' atau tarik file WAV, MP3, FLAC, atau OGG ke jendela ini.",
                false,
                "+ Tambah Suara",
                true,
            );
        } else if shown_count == 0 {
            let reason = if self.active_category.eq_ignore_ascii_case("FAVORIT") {
                "Belum ada efek suara favorit. Klik ikon bintang di pojok kanan atas tombol suara untuk menyematkannya di paling atas.".to_string()
            } else {
                format!(
                    "Tidak ditemukan efek suara untuk filter '{}'. Reset filter untuk melihat semua tombol.",
                    if self.search_query.trim().is_empty() {
                        self.active_category.as_str()
                    } else {
                        self.search_query.trim()
                    }
                )
            };
            if self.render_state_panel(
                ui,
                "Tidak ada efek suara yang cocok",
                &reason,
                false,
                "Reset Filter",
                false,
            ) {
                self.search_query.clear();
                self.active_category = "ALL".to_string();
            }
        } else if self.active_category.eq_ignore_ascii_case("FAVORIT") {
            self.render_section_divider(ui, &format!("FAVORIT ({})", fav_pads.len()), true);
            ui.add_space(10.0);
            self.render_circular_pad_grid(ui, &fav_pads, telemetry);
        } else {
            // Pinned Favorites ALWAYS rendered at the very top!
            if !fav_pads.is_empty() {
                self.render_section_divider(ui, &format!("FAVORIT ({})", fav_pads.len()), true);
                ui.add_space(10.0);
                self.render_circular_pad_grid(ui, &fav_pads, telemetry);
                if !other_pads.is_empty() {
                    ui.add_space(22.0);
                }
            }

            if !other_pads.is_empty() {
                let header = if self.active_category.eq_ignore_ascii_case("ALL") {
                    if fav_pads.is_empty() {
                        format!("SEMUA SUARA ({})", other_pads.len())
                    } else {
                        format!("LAINNYA ({})", other_pads.len())
                    }
                } else {
                    format!(
                        "KATEGORI: {} ({})",
                        self.active_category.to_ascii_uppercase(),
                        other_pads.len()
                    )
                };
                self.render_section_divider(ui, &header, false);
                ui.add_space(10.0);
                self.render_circular_pad_grid(ui, &other_pads, telemetry);
            }
        }
    }

    fn overflow_menu_item(&self, ui: &mut egui::Ui, label: &str, checked: bool) -> bool {
        let btn = egui::Button::new(
            RichText::new(label)
                .size(13.0)
                .color(if checked { ACCENT } else { TEXT_PRIMARY }),
        )
        .fill(if checked {
            ACCENT_TINT
        } else {
            Color32::TRANSPARENT
        })
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6))
        .min_size(vec2(ui.available_width(), 34.0));
        ui.add(btn).clicked()
    }

    fn render_category_chip(
        &self,
        ui: &mut egui::Ui,
        label: &str,
        selected: bool,
        with_star: bool,
    ) -> egui::Response {
        let text_color = if selected { ACCENT } else { TEXT_CHIP };
        let fill = if selected {
            ACCENT_TINT
        } else {
            Color32::TRANSPARENT
        };
        let border = if selected { ACCENT } else { BORDER_CHIP };

        let galley = ui.painter().layout_no_wrap(
            label.to_string(),
            FontId::proportional(11.0),
            text_color,
        );
        let star_space = if with_star { 16.0 } else { 0.0 };
        let size = vec2(galley.size().x + star_space + 24.0, 32.0);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click());

        let actual_border = if selected {
            ACCENT
        } else if resp.hovered() {
            TEXT_PRIMARY
        } else {
            border
        };
        let actual_text = if selected {
            ACCENT
        } else if resp.hovered() {
            TEXT_PRIMARY
        } else {
            text_color
        };

        ui.painter().rect(
            rect,
            CornerRadius::same(16),
            fill,
            Stroke::new(1.0_f32, actual_border),
            StrokeKind::Inside,
        );

        let mut tx = rect.left() + 12.0;
        if with_star {
            paint_star(
                ui.painter(),
                pos2(tx + 5.0, rect.center().y),
                5.5,
                true,
                if selected { ACCENT } else { FAVORITE_GOLD },
            );
            tx += star_space;
        }
        let galley = ui
            .painter()
            .layout_no_wrap(label.to_string(), FontId::proportional(11.0), actual_text);
        ui.painter().galley(
            pos2(tx, rect.center().y - galley.size().y * 0.5),
            galley,
            actual_text,
        );
        resp
    }

    fn render_section_divider(&self, ui: &mut egui::Ui, title: &str, highlight_star: bool) {
        ui.horizontal(|ui| {
            if highlight_star {
                let (star_rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                paint_star(ui.painter(), star_rect.center(), 6.0, true, FAVORITE_GOLD);
            }
            ui.label(
                RichText::new(title)
                    .size(11.5)
                    .strong()
                    .color(if highlight_star {
                        FAVORITE_GOLD
                    } else {
                        TEXT_SECONDARY
                    }),
            );
            let avail = ui.available_width();
            if avail > 12.0 {
                let (line_rect, _) = ui.allocate_exact_size(vec2(avail, 14.0), Sense::hover());
                ui.painter().line_segment(
                    [
                        pos2(line_rect.left() + 6.0, line_rect.center().y),
                        pos2(line_rect.right(), line_rect.center().y),
                    ],
                    Stroke::new(1.0_f32, BORDER_SUBTLE),
                );
            }
        });
    }

    fn render_state_panel(
        &mut self,
        ui: &mut egui::Ui,
        heading: &str,
        body: &str,
        is_error: bool,
        cta: &str,
        opens_add_modal: bool,
    ) -> bool {
        let mut clicked = false;
        Frame::new()
            .fill(if is_error { DANGER_BG } else { BG_SIDEBAR })
            .stroke(Stroke::new(
                1.0_f32,
                if is_error { DANGER } else { BORDER_SUBTLE },
            ))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(24, 34))
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.label(
                        RichText::new(heading)
                            .size(16.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(6.0);
                    ui.label(RichText::new(body).size(13.0).color(TEXT_SECONDARY));
                    ui.add_space(14.0);
                    let btn = egui::Button::new(
                        RichText::new(cta)
                            .strong()
                            .color(if opens_add_modal {
                                TEXT_ON_ACCENT
                            } else {
                                TEXT_PRIMARY
                            }),
                    )
                    .fill(if opens_add_modal { ACCENT_FILL } else { BG_SURFACE })
                    .stroke(Stroke::new(
                        1.0_f32,
                        if opens_add_modal { ACCENT_FILL } else { BORDER_CHIP },
                    ))
                    .min_size(vec2(132.0, 40.0));
                    if ui.add(btn).clicked() {
                        if opens_add_modal {
                            self.open_add_sound_modal();
                        } else {
                            clicked = true;
                        }
                    }
                });
            });
        clicked
    }

    fn render_circular_pad_grid(
        &mut self,
        ui: &mut egui::Ui,
        pads: &[SoundPad],
        telemetry: &EngineTelemetry,
    ) {
        let avail_w = ui.available_width();
        let spacing = 18.0;
        let min_card_w = 148.0;
        let cols = (((avail_w + spacing) / (min_card_w + spacing)).floor() as usize).clamp(1, 7);
        let card_w = ((avail_w - spacing * (cols.saturating_sub(1) as f32)) / cols as f32)
            .clamp(132.0, 184.0);

        for row in pads.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                for pad in row {
                    self.render_circular_pad_card(ui, pad, telemetry, card_w);
                }
            });
            ui.add_space(18.0);
        }
    }

    fn render_circular_pad_card(
        &mut self,
        ui: &mut egui::Ui,
        pad: &SoundPad,
        telemetry: &EngineTelemetry,
        card_w: f32,
    ) {
        let is_playing = telemetry.playing_pad_ids.iter().any(|id| id == &pad.id);
        let (duration_or_status, is_loading, is_err) = match self.pad_cache.get(&pad.id) {
            Some(PadLoadState::Ready { audio, .. }) => {
                (format!("{:.1}s", audio.duration_secs), false, false)
            }
            Some(PadLoadState::Loading { .. }) => ("Memuat...".to_string(), true, false),
            Some(PadLoadState::Error { message, .. }) => (format!("Error: {message}"), false, true),
            None => ("Menunggu".to_string(), false, false),
        };

        let card_fill = if is_playing {
            ACCENT_NAV_BG
        } else {
            Color32::TRANSPARENT
        };
        let card_border = if is_playing {
            Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(0, 229, 255, 90))
        } else {
            Stroke::new(1.0_f32, Color32::TRANSPARENT)
        };

        let mut trigger_clicked = false;
        let mut stop_clicked = false;
        let mut toggle_fav_clicked = false;
        let mut edit_clicked = false;
        let mut delete_clicked = false;

        Frame::new()
            .fill(card_fill)
            .stroke(card_border)
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(8, 10))
            .show(ui, |ui| {
                ui.set_width(card_w - 18.0);
                ui.vertical_centered(|ui| {
                    // Disc + corner micro-controls container
                    let disc_area_w = (card_w - 22.0).max(114.0);
                    let disc_area_h = 104.0;
                    let (area_rect, _) =
                        ui.allocate_exact_size(vec2(disc_area_w, disc_area_h), Sense::hover());

                    let disc_radius = 46.0;
                    let disc_center = area_rect.center();
                    let disc_rect =
                        Rect::from_center_size(disc_center, vec2(disc_radius * 2.0, disc_radius * 2.0));

                    // Floating top-left Edit button (26x26 circle)
                    let edit_rect = Rect::from_center_size(
                        pos2(area_rect.left() + 14.0, area_rect.top() + 14.0),
                        vec2(26.0, 26.0),
                    );
                    let edit_resp = ui.interact(
                        edit_rect,
                        ui.id().with(("edit", &pad.id)),
                        Sense::click(),
                    );

                    // Floating top-right Favorite Star button (26x26 circle)
                    let fav_rect = Rect::from_center_size(
                        pos2(area_rect.right() - 14.0, area_rect.top() + 14.0),
                        vec2(26.0, 26.0),
                    );
                    let fav_resp = ui.interact(
                        fav_rect,
                        ui.id().with(("fav", &pad.id)),
                        Sense::click(),
                    );

                    // Interactive circular disc click target
                    let disc_resp = ui.interact(
                        disc_rect,
                        ui.id().with(("disc", &pad.id)),
                        Sense::click(),
                    );

                    if disc_resp.clicked() {
                        trigger_clicked = true;
                    }
                    if fav_resp.clicked() {
                        toggle_fav_clicked = true;
                    }
                    if edit_resp.clicked() {
                        edit_clicked = true;
                    }

                    disc_resp.context_menu(|ui| {
                        if ui.button("Putar Suara").clicked() {
                            trigger_clicked = true;
                            ui.close_menu();
                        }
                        if ui.button("Hentikan Suara").clicked() {
                            stop_clicked = true;
                            ui.close_menu();
                        }
                        let fav_menu_label = if pad.favorite {
                            "Hapus dari Favorit"
                        } else {
                            "Tambahkan ke Favorit"
                        };
                        if ui.button(fav_menu_label).clicked() {
                            toggle_fav_clicked = true;
                            ui.close_menu();
                        }
                        if ui.button("Atur Tombol...").clicked() {
                            edit_clicked = true;
                            ui.close_menu();
                        }
                        ui.separator();
                        if ui
                            .button(RichText::new("Hapus Tombol").color(DANGER))
                            .clicked()
                        {
                            delete_clicked = true;
                            ui.close_menu();
                        }
                    });

                    // Paint clean color-only circular sound disc
                    let (_, disc_color) = pad_disc_colors(&pad.accent_hex);
                    paint_sound_disc(
                        ui.painter(),
                        disc_center,
                        disc_radius,
                        disc_color,
                        is_playing,
                        disc_resp.hovered(),
                    );

                    // Bottom pill tag on disc (AKTIF / MEMUAT / ERROR) with dark chrome backing for contrast on any pad color
                    if is_playing || is_loading || is_err {
                        let (tag_text, tag_bg, tag_border, tag_fg) = if is_playing {
                            ("AKTIF", BG_CHROME, ACCENT, ACCENT)
                        } else if is_loading {
                            ("MEMUAT", BG_CHROME, BORDER_CHIP, TEXT_PRIMARY)
                        } else {
                            ("ERROR", BG_CHROME, DANGER, DANGER)
                        };
                        let tag_rect = Rect::from_center_size(
                            pos2(disc_center.x, disc_rect.bottom() - 8.0),
                            vec2(54.0, 17.0),
                        );
                        ui.painter().rect(
                            tag_rect,
                            CornerRadius::same(4),
                            tag_bg,
                            Stroke::new(1.0_f32, tag_border),
                            StrokeKind::Inside,
                        );
                        ui.painter().text(
                            tag_rect.center(),
                            Align2::CENTER_CENTER,
                            tag_text,
                            FontId::proportional(9.0),
                            tag_fg,
                        );
                    }

                    // Paint top-left Edit button
                    let edit_bg = if edit_resp.hovered() {
                        BG_SURFACE_HOVER
                    } else {
                        BG_SIDEBAR
                    };
                    ui.painter().circle_filled(edit_rect.center(), 12.5, edit_bg);
                    ui.painter().circle_stroke(
                        edit_rect.center(),
                        12.5,
                        Stroke::new(
                            1.0_f32,
                            if edit_resp.hovered() {
                                ACCENT
                            } else {
                                BORDER_SUBTLE
                            },
                        ),
                    );
                    paint_small_icon(
                        ui.painter(),
                        Rect::from_center_size(edit_rect.center(), vec2(12.0, 12.0)),
                        "edit",
                        if edit_resp.hovered() {
                            TEXT_PRIMARY
                        } else {
                            TEXT_SECONDARY
                        },
                    );
                    edit_resp.on_hover_text("Atur tombol suara");

                    // Paint top-right Favorite Star button
                    let fav_bg = if pad.favorite {
                        Color32::from_rgb(0x2B, 0x24, 0x12)
                    } else if fav_resp.hovered() {
                        BG_SURFACE_HOVER
                    } else {
                        BG_SIDEBAR
                    };
                    ui.painter().circle_filled(fav_rect.center(), 12.5, fav_bg);
                    ui.painter().circle_stroke(
                        fav_rect.center(),
                        12.5,
                        Stroke::new(
                            1.0_f32,
                            if pad.favorite {
                                FAVORITE_GOLD
                            } else if fav_resp.hovered() {
                                TEXT_SECONDARY
                            } else {
                                BORDER_SUBTLE
                            },
                        ),
                    );
                    paint_star(
                        ui.painter(),
                        fav_rect.center(),
                        6.5,
                        pad.favorite,
                        if pad.favorite {
                            FAVORITE_GOLD
                        } else if fav_resp.hovered() {
                            TEXT_PRIMARY
                        } else {
                            TEXT_SECONDARY
                        },
                    );
                    fav_resp.on_hover_text(if pad.favorite {
                        "Hapus dari Favorit"
                    } else {
                        "Tandai sebagai Favorit (tampil di paling atas)"
                    });

                    // Pad Name
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&pad.name)
                                .size(13.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        )
                        .truncate(),
                    );

                    // Meta line: Hotkey / Category / Duration
                    let meta_str = if is_err {
                        duration_or_status
                    } else if let Some(hk) = pad.hotkey.as_deref() {
                        format!("{hk} | {duration_or_status}")
                    } else if !pad.category.is_empty() {
                        format!("{} | {duration_or_status}", pad.category)
                    } else {
                        duration_or_status
                    };
                    ui.add(
                        egui::Label::new(
                            RichText::new(meta_str)
                                .size(11.0)
                                .color(if is_err { DANGER } else { TEXT_SECONDARY }),
                        )
                        .truncate(),
                    );

                    // Compact per-pad independent volume slider (preserves README Roadmap feature)
                    ui.add_space(4.0);
                    let mut vol = pad.volume;
                    let slider = ui.add_sized(
                        vec2((card_w - 36.0).clamp(92.0, 128.0), 18.0),
                        egui::Slider::new(&mut vol, 0.0..=2.0)
                            .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
                    );
                    if slider.changed() {
                        if let Some(profile) = self.current_profile_mut() {
                            if let Some(target) = profile.pads.iter_mut().find(|p| p.id == pad.id) {
                                target.volume = vol;
                            }
                        }
                        self.engine.set_pad_volume(pad.id.clone(), vol);
                        self.config_dirty = true;
                    }
                });
            });

        if trigger_clicked {
            self.trigger_pad(&pad.id);
        }
        if stop_clicked {
            self.engine.stop_pad(pad.id.clone());
        }
        if toggle_fav_clicked {
            if let Some(profile) = self.current_profile_mut() {
                profile.toggle_favorite(&pad.id);
                self.config_dirty = true;
            }
        }
        if edit_clicked {
            self.open_edit_pad_modal(pad);
        }
        if delete_clicked {
            if let Some(profile) = self.current_profile_mut() {
                profile.pads.retain(|p| p.id != pad.id);
            }
            self.pad_cache.remove(&pad.id);
            self.config_dirty = true;
            self.sync_hotkeys_for_active_profile();
        }
    }

    fn render_mixer_and_fx_section(&mut self, ui: &mut egui::Ui, telemetry: &EngineTelemetry) {
        let avail_w = ui.available_width();
        let two_cols = avail_w >= 660.0;

        let mut gain_changed = false;
        let mut mute_changed = false;

        let render_value_pill = |ui: &mut egui::Ui, text: &str, danger: bool, active: bool| {
            let (bg, border, fg) = if danger {
                (DANGER_BG, Color32::from_rgb(0x66, 0x2A, 0x2E), DANGER)
            } else if active {
                (ACCENT_TINT, BORDER_CHIP, ACCENT)
            } else {
                (BG_CANVAS, BORDER_SUBTLE, TEXT_SECONDARY)
            };
            Frame::new()
                .fill(bg)
                .stroke(Stroke::new(1.0_f32, border))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.label(RichText::new(text).size(11.5).strong().color(fg));
                });
        };

        let render_full_slider = |ui: &mut egui::Ui, val: &mut f32, range: std::ops::RangeInclusive<f32>| -> bool {
            let w = ui.available_width().max(80.0);
            ui.scope(|ui| {
                ui.spacing_mut().slider_width = w;
                ui.add(egui::Slider::new(val, range).show_value(false))
                    .changed()
            })
            .inner
        };

        let render_channel_shell = |ui: &mut egui::Ui,
                                    title: &str,
                                    subtitle: &str,
                                    badge: &str,
                                    badge_danger: bool,
                                    badge_active: bool,
                                    body: &mut dyn FnMut(&mut egui::Ui)| {
            Frame::new()
                .fill(BG_SIDEBAR)
                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(18))
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(title)
                                    .size(14.5)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                render_value_pill(ui, badge, badge_danger, badge_active);
                            });
                        });
                        ui.add_space(3.0);
                        ui.label(RichText::new(subtitle).size(12.0).color(TEXT_SECONDARY));
                        ui.add_space(12.0);
                        body(ui);
                    });
                });
        };

        let render_mic_card = |ui: &mut egui::Ui,
                               mic_vol: &mut f32,
                               mic_muted: &mut bool,
                               gain_dirty: &mut bool,
                               mute_dirty: &mut bool| {
            let badge = if *mic_muted {
                "DIBISUKAN".to_string()
            } else {
                format!("{:.0}%", *mic_vol * 100.0)
            };
            render_channel_shell(
                ui,
                "Mikrofon Fisik",
                "Input suara asli yang dicampur ke Virtual Cable",
                &badge,
                *mic_muted,
                !*mic_muted,
                &mut |ui| {
                    if render_full_slider(ui, mic_vol, 0.0..=2.0) {
                        *gain_dirty = true;
                    }
                    ui.add_space(8.0);
                    paint_vu_bar(ui, telemetry.mic_peak, ui.available_width(), 8.0, ACCENT);
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        let mut mic_active = !*mic_muted;
                        ui.label(
                            RichText::new(if mic_active {
                                "Mikrofon aktif"
                            } else {
                                "Mikrofon dibisukan"
                            })
                            .size(12.0)
                            .color(if mic_active { TEXT_SECONDARY } else { DANGER }),
                        );
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if toggle_switch(ui, &mut mic_active).changed() {
                                *mic_muted = !mic_active;
                                *mute_dirty = true;
                            }
                        });
                    });
                },
            );
        };

        let render_sfx_card =
            |ui: &mut egui::Ui, sfx_vol: &mut f32, gain_dirty: &mut bool| {
                let badge = format!("{:.0}%", *sfx_vol * 100.0);
                render_channel_shell(
                    ui,
                    "Master Efek Soundboard",
                    "Level gabungan seluruh pad ke Virtual Cable & Monitor",
                    &badge,
                    false,
                    true,
                    &mut |ui| {
                        if render_full_slider(ui, sfx_vol, 0.0..=2.0) {
                            *gain_dirty = true;
                        }
                        ui.add_space(8.0);
                        paint_vu_bar(ui, telemetry.sfx_peak, ui.available_width(), 8.0, ACCENT);
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Suara sedang diputar")
                                    .size(12.0)
                                    .color(TEXT_SECONDARY),
                            );
                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{} aktif", telemetry.active_voices))
                                        .size(12.0)
                                        .strong()
                                        .color(if telemetry.active_voices > 0 {
                                            ACCENT
                                        } else {
                                            TEXT_SECONDARY
                                        }),
                                );
                            });
                        });
                    },
                );
            };

        let render_monitor_card = |ui: &mut egui::Ui,
                                   mon_vol: &mut f32,
                                   mon_muted: &mut bool,
                                   gain_dirty: &mut bool,
                                   mute_dirty: &mut bool| {
            let badge = if *mon_muted {
                "DIBISUKAN".to_string()
            } else {
                format!("{:.0}%", *mon_vol * 100.0)
            };
            render_channel_shell(
                ui,
                "Monitor Headphone (Sidetone)",
                "Hanya mengalirkan efek suara tanpa gema mikrofon",
                &badge,
                *mon_muted,
                !*mon_muted,
                &mut |ui| {
                    if render_full_slider(ui, mon_vol, 0.0..=2.0) {
                        *gain_dirty = true;
                    }
                    ui.add_space(8.0);
                    paint_vu_bar(
                        ui,
                        if *mon_muted { 0.0 } else { telemetry.sfx_peak * (*mon_vol).min(1.0) },
                        ui.available_width(),
                        8.0,
                        ACCENT,
                    );
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        let mut mon_active = !*mon_muted;
                        ui.label(
                            RichText::new(if mon_active {
                                "Monitor headphone aktif"
                            } else {
                                "Monitor headphone dibisukan"
                            })
                            .size(12.0)
                            .color(if mon_active { TEXT_SECONDARY } else { DANGER }),
                        );
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            if toggle_switch(ui, &mut mon_active).changed() {
                                *mon_muted = !mon_active;
                                *mute_dirty = true;
                            }
                        });
                    });
                },
            );
        };

        let os_def = self
            .recording_endpoints
            .iter()
            .find(|e| e.is_default)
            .map(|e| e.name.clone())
            .unwrap_or_else(|| "Default Sistem".to_string());

        let render_output_card = |ui: &mut egui::Ui| {
            let mode_badge = match telemetry.mode {
                EngineMode::HybridActive => "HYBRID AKTIF",
                EngineMode::PreviewOnly => "MONITOR LOKAL",
                EngineMode::Standby => "SIAGA",
            };
            render_channel_shell(
                ui,
                "Output Campuran",
                "Sinyal akhir menuju Zoom, Google Meet, dan Discord",
                mode_badge,
                false,
                telemetry.mode == EngineMode::HybridActive,
                &mut |ui| {
                    paint_vu_bar(ui, telemetry.out_peak, ui.available_width(), 10.0, ACCENT);
                    ui.add_space(12.0);
                    Frame::new()
                        .fill(BG_CANVAS)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Default Mic OS")
                                            .size(11.5)
                                            .color(TEXT_SECONDARY),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&os_def)
                                                        .size(11.5)
                                                        .strong()
                                                        .color(TEXT_PRIMARY),
                                                )
                                                .truncate(),
                                            );
                                        },
                                    );
                                });
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Sample Rate")
                                            .size(11.5)
                                            .color(TEXT_SECONDARY),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "{} Hz",
                                                    telemetry.sample_rate
                                                ))
                                                .size(11.5)
                                                .strong()
                                                .color(ACCENT),
                                            );
                                        },
                                    );
                                });
                            });
                        });
                },
            );
        };

        if two_cols {
            ui.columns(2, |cols| {
                cols[0].spacing_mut().item_spacing.y = 0.0;
                cols[1].spacing_mut().item_spacing.y = 0.0;
                render_mic_card(
                    &mut cols[0],
                    &mut self.config.mic_volume,
                    &mut self.config.mic_muted,
                    &mut gain_changed,
                    &mut mute_changed,
                );
                render_sfx_card(
                    &mut cols[1],
                    &mut self.config.sfx_volume,
                    &mut gain_changed,
                );
            });
            ui.add_space(12.0);
            ui.columns(2, |cols| {
                cols[0].spacing_mut().item_spacing.y = 0.0;
                cols[1].spacing_mut().item_spacing.y = 0.0;
                render_monitor_card(
                    &mut cols[0],
                    &mut self.config.monitor_volume,
                    &mut self.config.monitor_muted,
                    &mut gain_changed,
                    &mut mute_changed,
                );
                render_output_card(&mut cols[1]);
            });
        } else {
            render_mic_card(
                ui,
                &mut self.config.mic_volume,
                &mut self.config.mic_muted,
                &mut gain_changed,
                &mut mute_changed,
            );
            ui.add_space(12.0);
            render_sfx_card(ui, &mut self.config.sfx_volume, &mut gain_changed);
            ui.add_space(12.0);
            render_monitor_card(
                ui,
                &mut self.config.monitor_volume,
                &mut self.config.monitor_muted,
                &mut gain_changed,
                &mut mute_changed,
            );
            ui.add_space(12.0);
            render_output_card(ui);
        }

        if gain_changed {
            self.engine.set_gains(
                self.config.mic_volume,
                self.config.sfx_volume,
                self.config.monitor_volume,
            );
            self.config_dirty = true;
        }
        if mute_changed {
            self.engine
                .set_mutes(self.config.mic_muted, self.config.monitor_muted);
            self.config_dirty = true;
        }

        ui.add_space(16.0);

        // Real-Time Microphone DSP Effects Chain
        let master_fx_on = self.config.mic_fx.enabled;
        Frame::new()
            .fill(BG_SIDEBAR)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                let mut fx_changed = false;

                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Efek Suara Mikrofon Real-Time (DSP)")
                                .size(15.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(
                                "Diproses langsung pada sinyal mikrofon sebelum dikirim ke Virtual Cable",
                            )
                            .size(12.0)
                            .color(TEXT_SECONDARY),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        if toggle_switch(ui, &mut self.config.mic_fx.enabled).changed() {
                            fx_changed = true;
                        }
                        render_value_pill(
                            ui,
                            if self.config.mic_fx.enabled {
                                "AKTIF"
                            } else {
                                "BYPASS"
                            },
                            false,
                            self.config.mic_fx.enabled,
                        );
                    });
                });

                ui.add_space(14.0);

                let render_param_slider = |ui: &mut egui::Ui,
                                           label: &str,
                                           value_text: String,
                                           val: &mut f32,
                                           range: std::ops::RangeInclusive<f32>|
                 -> bool {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(label).size(12.0).color(TEXT_SECONDARY));
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(value_text)
                                    .size(11.5)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                        });
                    });
                    ui.add_space(4.0);
                    render_full_slider(ui, val, range)
                };

                let render_gate = |ui: &mut egui::Ui, fx: &mut MicFxParams| -> bool {
                    let mut changed = false;
                    let lit = master_fx_on && fx.noise_gate_enabled;
                    Frame::new()
                        .fill(BG_CANVAS)
                        .stroke(Stroke::new(
                            1.0_f32,
                            if lit {
                                Color32::from_rgba_unmultiplied(0, 229, 255, 110)
                            } else {
                                BORDER_SUBTLE
                            },
                        ))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(14))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Noise Gate")
                                            .size(13.5)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(Align::Center),
                                        |ui| {
                                            changed |= toggle_switch(
                                                ui,
                                                &mut fx.noise_gate_enabled,
                                            )
                                            .changed();
                                        },
                                    );
                                });
                                ui.add_space(12.0);
                                changed |= render_param_slider(
                                    ui,
                                    "Ambang",
                                    format!("{:.0} dB", fx.noise_gate_threshold_db),
                                    &mut fx.noise_gate_threshold_db,
                                    -80.0..=-5.0,
                                );
                                ui.add_space(10.0);
                                changed |= render_param_slider(
                                    ui,
                                    "Attack",
                                    format!("{:.0} ms", fx.noise_gate_attack_ms),
                                    &mut fx.noise_gate_attack_ms,
                                    0.5..=100.0,
                                );
                                ui.add_space(10.0);
                                changed |= render_param_slider(
                                    ui,
                                    "Release",
                                    format!("{:.0} ms", fx.noise_gate_release_ms),
                                    &mut fx.noise_gate_release_ms,
                                    10.0..=1000.0,
                                );
                            });
                        });
                    changed
                };

                let render_pitch = |ui: &mut egui::Ui, fx: &mut MicFxParams| -> bool {
                    let mut changed = false;
                    let lit = master_fx_on && fx.pitch_shift_enabled;
                    Frame::new()
                        .fill(BG_CANVAS)
                        .stroke(Stroke::new(
                            1.0_f32,
                            if lit {
                                Color32::from_rgba_unmultiplied(0, 229, 255, 110)
                            } else {
                                BORDER_SUBTLE
                            },
                        ))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(14))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Pitch Shift")
                                            .size(13.5)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(Align::Center),
                                        |ui| {
                                            changed |= toggle_switch(
                                                ui,
                                                &mut fx.pitch_shift_enabled,
                                            )
                                            .changed();
                                        },
                                    );
                                });
                                ui.add_space(12.0);
                                changed |= render_param_slider(
                                    ui,
                                    "Nada (Semitone)",
                                    format!("{:+.1} st", fx.pitch_semitones),
                                    &mut fx.pitch_semitones,
                                    -12.0..=12.0,
                                );
                                ui.add_space(12.0);
                                ui.label(
                                    RichText::new("Preset cepat")
                                        .size(11.5)
                                        .color(TEXT_SECONDARY),
                                );
                                ui.add_space(6.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                                    for (lbl, val) in
                                        [("-4 st", -4.0_f32), ("Normal (0)", 0.0_f32), ("+4 st", 4.0_f32)]
                                    {
                                        let active = (fx.pitch_semitones - val).abs() < 0.05;
                                        let btn = egui::Button::new(
                                            RichText::new(lbl).size(11.5).color(if active {
                                                ACCENT
                                            } else {
                                                TEXT_CHIP
                                            }),
                                        )
                                        .fill(if active { ACCENT_TINT } else { BG_SURFACE })
                                        .stroke(Stroke::new(
                                            1.0_f32,
                                            if active { ACCENT } else { BORDER_CHIP },
                                        ))
                                        .corner_radius(CornerRadius::same(6))
                                        .min_size(vec2(0.0, 28.0));
                                        if ui.add(btn).clicked() {
                                            fx.pitch_semitones = val;
                                            changed = true;
                                        }
                                    }
                                });
                            });
                        });
                    changed
                };

                let render_reverb = |ui: &mut egui::Ui, fx: &mut MicFxParams| -> bool {
                    let mut changed = false;
                    let lit = master_fx_on && fx.reverb_enabled;
                    Frame::new()
                        .fill(BG_CANVAS)
                        .stroke(Stroke::new(
                            1.0_f32,
                            if lit {
                                Color32::from_rgba_unmultiplied(0, 229, 255, 110)
                            } else {
                                BORDER_SUBTLE
                            },
                        ))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(14))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Reverb")
                                            .size(13.5)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(Align::Center),
                                        |ui| {
                                            changed |=
                                                toggle_switch(ui, &mut fx.reverb_enabled).changed();
                                        },
                                    );
                                });
                                ui.add_space(12.0);
                                changed |= render_param_slider(
                                    ui,
                                    "Mix",
                                    format!("{:.0}%", fx.reverb_mix * 100.0),
                                    &mut fx.reverb_mix,
                                    0.0..=0.85,
                                );
                                ui.add_space(10.0);
                                changed |= render_param_slider(
                                    ui,
                                    "Ukuran Ruang",
                                    format!("{:.0}%", fx.reverb_room_size * 100.0),
                                    &mut fx.reverb_room_size,
                                    0.1..=0.95,
                                );
                            });
                        });
                    changed
                };

                if avail_w >= 820.0 {
                    ui.columns(3, |cols| {
                        fx_changed |= render_gate(&mut cols[0], &mut self.config.mic_fx);
                        fx_changed |= render_pitch(&mut cols[1], &mut self.config.mic_fx);
                        fx_changed |= render_reverb(&mut cols[2], &mut self.config.mic_fx);
                    });
                } else {
                    fx_changed |= render_gate(ui, &mut self.config.mic_fx);
                    ui.add_space(10.0);
                    fx_changed |= render_pitch(ui, &mut self.config.mic_fx);
                    ui.add_space(10.0);
                    fx_changed |= render_reverb(ui, &mut self.config.mic_fx);
                }

                if fx_changed {
                    self.config.mic_fx = self.config.mic_fx.clamped();
                    self.engine.update_mic_fx(self.config.mic_fx);
                    self.config_dirty = true;
                }
            });
    }

    fn render_driver_manager_card(&mut self, ui: &mut egui::Ui) {
        let busy = self.driver_task_rx.is_some();
        let active_kind = self.driver_status.active_kind;
        let is_installed = active_kind != VirtualCableKind::None;
        let active_playback = self
            .driver_status
            .active_playback_name
            .clone()
            .unwrap_or_else(|| "Belum terdeteksi".to_string());
        let active_capture = self
            .driver_status
            .active_capture_name
            .clone()
            .unwrap_or_else(|| "Belum terdeteksi".to_string());
        let custom_pkg = self.driver_status.custom_package.clone();
        let custom_src_dir = self.driver_status.custom_source_dir.clone();
        let voxclix_oem = self.driver_status.voxclix_oem_inf.clone();
        let wdk_available = self.driver_status.wdk_available;

        let card_inner_w = (ui.available_width() - 36.0).max(240.0);

        Frame::new()
            .fill(BG_SIDEBAR)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(card_inner_w);

                // Header Row
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Driver Virtual Audio Cable")
                                    .size(15.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.add_space(6.0);
                            let (badge_bg, badge_border, badge_fg) = if is_installed {
                                (ACCENT_TINT, ACCENT, ACCENT)
                            } else {
                                (BG_CANVAS, BORDER_CHIP, TEXT_SECONDARY)
                            };
                            Frame::new()
                                .fill(badge_bg)
                                .stroke(Stroke::new(1.0_f32, badge_border))
                                .corner_radius(CornerRadius::same(5))
                                .inner_margin(Margin::symmetric(8, 2))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(active_kind.display_name())
                                            .size(11.0)
                                            .strong()
                                            .color(badge_fg),
                                    );
                                });
                        });
                        ui.add_space(3.0);
                        ui.label(
                            RichText::new(format!(
                                "Playback: {active_playback}   |   Mikrofon Virtual: {active_capture}"
                            ))
                            .size(12.0)
                            .color(TEXT_SECONDARY),
                        );
                    });
                });

                if let Some(progress) = &self.driver_task_progress {
                    ui.add_space(12.0);
                    Frame::new()
                        .fill(ACCENT_NAV_BG)
                        .stroke(Stroke::new(1.0_f32, ACCENT))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width((card_inner_w - 26.0).max(180.0));
                            ui.label(RichText::new(progress).size(12.5).strong().color(ACCENT));
                        });
                } else if self.driver_needs_reboot && !is_installed {
                    ui.add_space(12.0);
                    Frame::new()
                        .fill(BG_CANVAS)
                        .stroke(Stroke::new(1.0_f32, FAVORITE_GOLD))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_width((card_inner_w - 26.0).max(180.0));
                            ui.label(
                                RichText::new(
                                    "Restart Windows mungkin diperlukan agar endpoint virtual baru muncul, lalu klik Muat Ulang.",
                                )
                                .size(12.0)
                                .color(FAVORITE_GOLD),
                            );
                        });
                }

                ui.add_space(14.0);
                let (div_r, _) =
                    ui.allocate_exact_size(vec2(card_inner_w, 1.0), Sense::hover());
                ui.painter()
                    .rect_filled(div_r, CornerRadius::ZERO, BORDER_SUBTLE);
                ui.add_space(14.0);

                let two_cols = card_inner_w >= 640.0;
                let min_card_h = if two_cols { 126.0 } else { 0.0 };

                let mut trigger_whql = false;
                let mut trigger_custom_install = false;
                let mut trigger_custom_uninstall = false;
                let mut open_src_folder = false;

                let render_whql_card = |ui: &mut egui::Ui, trigger: &mut bool| {
                    Frame::new()
                        .fill(BG_CANVAS)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(16))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                ui.set_min_height(min_card_h);
                                ui.label(
                                    RichText::new("Setup Cepat WHQL")
                                        .size(13.5)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                ui.add_space(5.0);
                                ui.label(
                                    RichText::new(
                                        "Driver resmi bertanda tangan Microsoft WHQL (verifikasi Authenticode otomatis). Langsung aktif di Windows 11 dengan Secure Boot menyala.",
                                    )
                                    .size(12.0)
                                    .color(TEXT_SECONDARY),
                                );
                                ui.add_space(14.0);

                                // Emphasize primary studio-red CTA only when no virtual cable is installed yet.
                                let emphasize_cta = !is_installed && !busy;
                                let btn_label = if active_kind == VirtualCableKind::VbAudioCable {
                                    "Pasang Ulang Driver WHQL"
                                } else {
                                    "Pasang Driver WHQL (1-Klik)"
                                };
                                let btn = egui::Button::new(
                                    RichText::new(btn_label)
                                        .size(12.5)
                                        .strong()
                                        .color(if emphasize_cta {
                                            TEXT_ON_ACCENT
                                        } else if busy {
                                            TEXT_SECONDARY
                                        } else {
                                            TEXT_PRIMARY
                                        }),
                                )
                                .fill(if emphasize_cta { ACCENT_FILL } else { BG_SURFACE })
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    if emphasize_cta { ACCENT_FILL } else { BORDER_CHIP },
                                ))
                                .corner_radius(CornerRadius::same(8))
                                .min_size(vec2(0.0, 36.0));
                                if ui.add_enabled(!busy, btn).clicked() {
                                    *trigger = true;
                                }
                            });
                        });
                };

                let render_custom_card = |ui: &mut egui::Ui,
                                          do_install: &mut bool,
                                          do_uninstall: &mut bool,
                                          do_open_dir: &mut bool| {
                    let has_compiled = custom_pkg
                        .as_ref()
                        .map(|p| p.has_compiled_sys)
                        .unwrap_or(false);
                    Frame::new()
                        .fill(BG_CANVAS)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(16))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                ui.set_min_height(min_card_h);
                                ui.label(
                                    RichText::new("Driver Native VoxClix (WDK WaveRT)")
                                        .size(13.5)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                ui.add_space(5.0);
                                let status_line = if has_compiled {
                                    "Paket voxclix_vac.sys tersedia di driver/dist/x64/ dan siap dipasang via pnputil."
                                } else if wdk_available {
                                    "Source driver/ siap dikompilasi. Jalankan driver\\build_driver.ps1 untuk membuat voxclix_vac.sys."
                                } else {
                                    "Source C++ WDK tersedia di folder driver/. Kompilasi voxclix_vac.sys membutuhkan Visual Studio 2022 + WDK."
                                };
                                ui.label(
                                    RichText::new(status_line).size(12.0).color(TEXT_SECONDARY),
                                );

                                if let Some(oem) = &voxclix_oem {
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(format!("Driver Store: {oem}"))
                                            .size(11.5)
                                            .color(ACCENT),
                                    );
                                }

                                ui.add_space(14.0);
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                                    let install_ready = has_compiled && !busy;
                                    let install_btn = egui::Button::new(
                                        RichText::new("Pasang Driver VoxClix")
                                            .size(12.5)
                                            .strong()
                                            .color(if install_ready {
                                                TEXT_ON_ACCENT
                                            } else {
                                                TEXT_SECONDARY
                                            }),
                                    )
                                    .fill(if install_ready { ACCENT_FILL } else { BG_SURFACE })
                                    .stroke(Stroke::new(
                                        1.0_f32,
                                        if install_ready { ACCENT_FILL } else { BORDER_SUBTLE },
                                    ))
                                    .corner_radius(CornerRadius::same(8))
                                    .min_size(vec2(0.0, 36.0));
                                    if ui
                                        .add_enabled(install_ready, install_btn)
                                        .on_disabled_hover_text(
                                            "Bangun driver\\dist\\x64\\voxclix_vac.sys terlebih dahulu dengan driver\\build_driver.ps1 (Visual Studio + WDK)",
                                        )
                                        .clicked()
                                    {
                                        *do_install = true;
                                    }

                                    if voxclix_oem.is_some()
                                        && ui
                                            .add_enabled(
                                                !busy,
                                                egui::Button::new(
                                                    RichText::new("Copot Driver")
                                                        .size(12.5)
                                                        .color(DANGER),
                                                )
                                                .fill(DANGER_BG)
                                                .stroke(Stroke::new(
                                                    1.0_f32,
                                                    Color32::from_rgb(0x66, 0x2A, 0x2E),
                                                ))
                                                .corner_radius(CornerRadius::same(8))
                                                .min_size(vec2(0.0, 36.0)),
                                            )
                                            .clicked()
                                    {
                                        *do_uninstall = true;
                                    }

                                    if custom_src_dir.is_some()
                                        && ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new("Buka Folder driver/")
                                                        .size(12.5)
                                                        .color(TEXT_PRIMARY),
                                                )
                                                .fill(BG_SURFACE)
                                                .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
                                                .corner_radius(CornerRadius::same(8))
                                                .min_size(vec2(0.0, 36.0)),
                                            )
                                            .clicked()
                                    {
                                        *do_open_dir = true;
                                    }
                                });
                            });
                        });
                };

                if two_cols {
                    ui.columns(2, |cols| {
                        render_whql_card(&mut cols[0], &mut trigger_whql);
                        render_custom_card(
                            &mut cols[1],
                            &mut trigger_custom_install,
                            &mut trigger_custom_uninstall,
                            &mut open_src_folder,
                        );
                    });
                } else {
                    render_whql_card(ui, &mut trigger_whql);
                    ui.add_space(10.0);
                    render_custom_card(
                        ui,
                        &mut trigger_custom_install,
                        &mut trigger_custom_uninstall,
                        &mut open_src_folder,
                    );
                }

                if trigger_whql {
                    self.start_install_whql_cable();
                }
                if trigger_custom_install {
                    self.start_install_custom_voxclix_driver();
                }
                if trigger_custom_uninstall {
                    self.start_uninstall_custom_voxclix_driver();
                }
                if open_src_folder {
                    if let Some(dir) = &custom_src_dir {
                        if let Err(err) = open_folder_in_file_manager(dir) {
                            self.banner = Some(BannerMessage {
                                text: err.to_string(),
                                is_error: true,
                            });
                        }
                    }
                }
            });
    }

    fn render_settings_section(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // Capture Stop-All Global Hotkey when recording
        if self.capturing_stop_all_hotkey {
            let captured = ctx.input(|input| {
                for ev in &input.events {
                    if let egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } = ev
                    {
                        if let Some(combo) = format_egui_key_combo(*modifiers, *key) {
                            return Some(combo);
                        }
                    }
                }
                None
            });
            if let Some(combo) = captured {
                if let Some(profile) = self.current_profile_mut() {
                    profile.stop_all_hotkey = Some(combo);
                }
                self.capturing_stop_all_hotkey = false;
                self.config_dirty = true;
                self.sync_hotkeys_for_active_profile();
            }
        }

        let card_inner_w = (ui.available_width() - 36.0).max(240.0);
        let mut device_routing_changed = false;

        // Section 1: Perangkat Audio & Routing (full-width aligned 2x2 form grid)
        Frame::new()
            .fill(BG_SIDEBAR)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(card_inner_w);

                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Perangkat Audio & Routing")
                                .size(15.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(
                                "Tentukan mikrofon fisik, jalur Virtual Audio Cable, dan monitor headphone.",
                            )
                            .size(12.0)
                            .color(TEXT_SECONDARY),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Muat Ulang")
                                        .size(12.0)
                                        .color(TEXT_PRIMARY),
                                )
                                .fill(BG_SURFACE)
                                .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
                                .corner_radius(CornerRadius::same(8))
                                .min_size(vec2(96.0, 34.0)),
                            )
                            .clicked()
                        {
                            self.refresh_devices();
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("Pulihkan Mic Asli")
                                        .size(12.0)
                                        .color(TEXT_PRIMARY),
                                )
                                .fill(BG_SURFACE)
                                .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
                                .corner_radius(CornerRadius::same(8))
                                .min_size(vec2(124.0, 34.0)),
                            )
                            .clicked()
                        {
                            match self.restore_active_mic() {
                                Ok(Some(name)) => {
                                    self.banner = Some(BannerMessage {
                                        text: format!(
                                            "Mikrofon default OS dipulihkan ke '{name}'."
                                        ),
                                        is_error: false,
                                    });
                                }
                                Ok(None) => {
                                    self.banner = Some(BannerMessage {
                                        text: "Tidak ada pengalihan mikrofon aktif untuk dipulihkan."
                                            .to_string(),
                                        is_error: false,
                                    });
                                }
                                Err(err) => {
                                    self.banner = Some(BannerMessage {
                                        text: format!("Gagal memulihkan mikrofon: {err}"),
                                        is_error: true,
                                    });
                                }
                            }
                        }
                    });
                });

                ui.add_space(14.0);
                let (div_r, _) =
                    ui.allocate_exact_size(vec2(card_inner_w, 1.0), Sense::hover());
                ui.painter()
                    .rect_filled(div_r, CornerRadius::ZERO, BORDER_SUBTLE);
                ui.add_space(14.0);

                let inputs = self.inventory.inputs.clone();
                let outputs = self.inventory.outputs.clone();
                let endpoints = self.recording_endpoints.clone();

                let render_dropdown_field =
                    |ui: &mut egui::Ui,
                     label: &str,
                     id_salt: &str,
                     selected_text: String,
                     items_ui: &mut dyn FnMut(&mut egui::Ui)| {
                        ui.vertical(|ui| {
                            let w = ui.available_width().max(160.0);
                            ui.set_width(w);
                            ui.label(
                                RichText::new(label)
                                    .size(12.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.add_space(6.0);
                            Frame::new()
                                .fill(BG_INPUT)
                                .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(8, 5))
                                .show(ui, |ui| {
                                    let inner_w = (w - 18.0).max(120.0);
                                    ui.set_width(inner_w);
                                    ui.set_min_height(26.0);
                                    ui.visuals_mut().widgets.inactive.weak_bg_fill =
                                        Color32::TRANSPARENT;
                                    ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
                                    ui.visuals_mut().widgets.hovered.weak_bg_fill =
                                        Color32::TRANSPARENT;
                                    ui.visuals_mut().widgets.hovered.bg_stroke = Stroke::NONE;
                                    egui::ComboBox::from_id_salt(id_salt)
                                        .width(inner_w)
                                        .truncate()
                                        .selected_text(selected_text)
                                        .show_ui(ui, items_ui);
                                });
                        });
                    };

                let two_cols = card_inner_w >= 640.0;

                let render_mic_field = |ui: &mut egui::Ui,
                                        selected: &mut Option<String>,
                                        dirty: &mut bool,
                                        routing_dirty: &mut bool| {
                    let sel_txt = selected
                        .clone()
                        .unwrap_or_else(|| "Default Sistem".to_string());
                    render_dropdown_field(
                        ui,
                        "Mikrofon Fisik (Input)",
                        "settings_physical_mic",
                        sel_txt,
                        &mut |ui| {
                            for name in &inputs {
                                if ui
                                    .selectable_value(selected, Some(name.clone()), name)
                                    .changed()
                                {
                                    *dirty = true;
                                    *routing_dirty = true;
                                }
                            }
                        },
                    );
                };

                let render_vout_field = |ui: &mut egui::Ui,
                                         selected: &mut Option<String>,
                                         dirty: &mut bool,
                                         routing_dirty: &mut bool| {
                    let sel_txt = selected
                        .clone()
                        .unwrap_or_else(|| "Belum terdeteksi".to_string());
                    render_dropdown_field(
                        ui,
                        "Virtual Audio Cable (Playback)",
                        "settings_virtual_out",
                        sel_txt,
                        &mut |ui| {
                            for name in &outputs {
                                if ui
                                    .selectable_value(selected, Some(name.clone()), name)
                                    .changed()
                                {
                                    *dirty = true;
                                    *routing_dirty = true;
                                }
                            }
                        },
                    );
                };

                let render_mon_field = |ui: &mut egui::Ui,
                                        selected: &mut Option<String>,
                                        dirty: &mut bool,
                                        routing_dirty: &mut bool| {
                    let sel_txt = selected
                        .clone()
                        .unwrap_or_else(|| "Default Sistem".to_string());
                    render_dropdown_field(
                        ui,
                        "Monitor Output (Headphone / Speaker)",
                        "settings_monitor_out",
                        sel_txt,
                        &mut |ui| {
                            for name in &outputs {
                                if ui
                                    .selectable_value(selected, Some(name.clone()), name)
                                    .changed()
                                {
                                    *dirty = true;
                                    *routing_dirty = true;
                                }
                            }
                        },
                    );
                };

                let render_ep_field =
                    |ui: &mut egui::Ui, selected: &mut Option<String>, dirty: &mut bool| {
                        let sel_txt = selected
                            .as_deref()
                            .and_then(|id| endpoints.iter().find(|e| e.id == id))
                            .map(|e| e.name.clone())
                            .unwrap_or_else(|| {
                                "Deteksi otomatis (VoxClix / CABLE Output / BlackHole)".to_string()
                            });
                        render_dropdown_field(
                            ui,
                            "Endpoint Virtual Mic OS (Auto-Switch)",
                            "settings_virtual_ep",
                            sel_txt,
                            &mut |ui| {
                                if ui
                                    .selectable_value(selected, None, "Deteksi otomatis")
                                    .changed()
                                {
                                    *dirty = true;
                                }
                                for ep in &endpoints {
                                    let label = if ep.is_default {
                                        format!("{} [Default OS saat ini]", ep.name)
                                    } else {
                                        ep.name.clone()
                                    };
                                    if ui
                                        .selectable_value(selected, Some(ep.id.clone()), label)
                                        .changed()
                                    {
                                        *dirty = true;
                                    }
                                }
                            },
                        );
                    };

                if two_cols {
                    ui.columns(2, |cols| {
                        render_mic_field(
                            &mut cols[0],
                            &mut self.config.physical_mic_name,
                            &mut self.config_dirty,
                            &mut device_routing_changed,
                        );
                        render_vout_field(
                            &mut cols[1],
                            &mut self.config.virtual_output_name,
                            &mut self.config_dirty,
                            &mut device_routing_changed,
                        );
                    });
                    ui.add_space(12.0);
                    ui.columns(2, |cols| {
                        render_mon_field(
                            &mut cols[0],
                            &mut self.config.monitor_output_name,
                            &mut self.config_dirty,
                            &mut device_routing_changed,
                        );
                        render_ep_field(
                            &mut cols[1],
                            &mut self.config.virtual_mic_endpoint_id,
                            &mut self.config_dirty,
                        );
                    });
                } else {
                    render_mic_field(
                        ui,
                        &mut self.config.physical_mic_name,
                        &mut self.config_dirty,
                        &mut device_routing_changed,
                    );
                    ui.add_space(10.0);
                    render_vout_field(
                        ui,
                        &mut self.config.virtual_output_name,
                        &mut self.config_dirty,
                        &mut device_routing_changed,
                    );
                    ui.add_space(10.0);
                    render_mon_field(
                        ui,
                        &mut self.config.monitor_output_name,
                        &mut self.config_dirty,
                        &mut device_routing_changed,
                    );
                    ui.add_space(10.0);
                    render_ep_field(
                        ui,
                        &mut self.config.virtual_mic_endpoint_id,
                        &mut self.config_dirty,
                    );
                }

                ui.add_space(16.0);

                // Grouped Preferences Strip (Auto-Switch + Stop-All Global Hotkey)
                let current_stop_hk = self
                    .current_profile()
                    .and_then(|p| p.stop_all_hotkey.clone())
                    .unwrap_or_else(|| "Tidak diatur".to_string());
                let has_stop_hk = self
                    .current_profile()
                    .and_then(|p| p.stop_all_hotkey.as_ref())
                    .is_some();

                Frame::new()
                    .fill(BG_CANVAS)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(16, 12))
                    .show(ui, |ui| {
                        ui.set_width((card_inner_w - 34.0).max(200.0));

                        // Row A: Auto-Switch OS Default Mic
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("Auto-Switch Default Microphone OS")
                                        .size(13.0)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(
                                        "Memindahkan mic bawaan OS ke Virtual Cable saat VoxClix Hybrid aktif dan memulihkannya saat tutup.",
                                    )
                                    .size(11.5)
                                    .color(TEXT_SECONDARY),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                if toggle_switch(ui, &mut self.config.auto_switch_default_mic)
                                    .changed()
                                {
                                    self.config_dirty = true;
                                }
                            });
                        });

                        ui.add_space(12.0);
                        let (sep_r, _) = ui
                            .allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                        ui.painter()
                            .rect_filled(sep_r, CornerRadius::ZERO, BORDER_SUBTLE);
                        ui.add_space(12.0);

                        // Row B: Global Hotkey Stop All Sounds
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("Pintasan Global: Hentikan Semua Suara")
                                        .size(13.0)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(
                                        "Menghentikan seluruh efek soundboard yang sedang diputar dari aplikasi mana pun.",
                                    )
                                    .size(11.5)
                                    .color(TEXT_SECONDARY),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if ui
                                    .add_enabled(
                                        has_stop_hk,
                                        egui::Button::new(
                                            RichText::new("Reset").size(12.0).color(if has_stop_hk {
                                                TEXT_SECONDARY
                                            } else {
                                                BORDER_CHIP
                                            }),
                                        )
                                        .fill(BG_SURFACE)
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .corner_radius(CornerRadius::same(8))
                                        .min_size(vec2(62.0, 32.0)),
                                    )
                                    .clicked()
                                {
                                    if let Some(profile) = self.current_profile_mut() {
                                        profile.stop_all_hotkey = None;
                                    }
                                    self.capturing_stop_all_hotkey = false;
                                    self.config_dirty = true;
                                    self.sync_hotkeys_for_active_profile();
                                }
                                let cap_txt = if self.capturing_stop_all_hotkey {
                                    "Tekan tombol..."
                                } else {
                                    "Rekam"
                                };
                                let cap_btn = egui::Button::new(
                                    RichText::new(cap_txt).size(12.0).strong().color(
                                        if self.capturing_stop_all_hotkey {
                                            TEXT_ON_ACCENT
                                        } else {
                                            TEXT_PRIMARY
                                        },
                                    ),
                                )
                                .fill(if self.capturing_stop_all_hotkey {
                                    ACCENT_FILL
                                } else {
                                    BG_SURFACE
                                })
                                .stroke(Stroke::new(
                                    1.0_f32,
                                    if self.capturing_stop_all_hotkey {
                                        ACCENT_FILL
                                    } else {
                                        BORDER_CHIP
                                    },
                                ))
                                .corner_radius(CornerRadius::same(8))
                                .min_size(vec2(88.0, 32.0));
                                if ui.add(cap_btn).clicked() {
                                    self.capturing_stop_all_hotkey =
                                        !self.capturing_stop_all_hotkey;
                                }

                                Frame::new()
                                    .fill(BG_SURFACE)
                                    .stroke(Stroke::new(
                                        1.0_f32,
                                        if self.capturing_stop_all_hotkey {
                                            ACCENT
                                        } else {
                                            BORDER_CHIP
                                        },
                                    ))
                                    .corner_radius(CornerRadius::same(6))
                                    .inner_margin(Margin::symmetric(10, 6))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(&current_stop_hk)
                                                .size(11.5)
                                                .strong()
                                                .color(if has_stop_hk {
                                                    ACCENT
                                                } else {
                                                    TEXT_SECONDARY
                                                }),
                                        );
                                    });
                            });
                        });
                    });
            });

        if device_routing_changed && self.engine.telemetry().mode == EngineMode::HybridActive {
            self.activate_voxclix();
        }

        ui.add_space(16.0);

        // Section 2: Driver Virtual Audio Cable
        self.render_driver_manager_card(ui);
    }

    fn render_guides_section(&mut self, ui: &mut egui::Ui) {
        let full_w = ui.available_width();
        let card_inner_w = (full_w - 36.0).max(240.0);
        let two_cols = card_inner_w >= 640.0;
        let three_cols = card_inner_w >= 760.0;

        // Section 1: 4-Step Quick Setup Flow (2x2 Balanced Grid)
        Frame::new()
            .fill(BG_SIDEBAR)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(card_inner_w);

                ui.label(
                    RichText::new("Panduan Cepat Setup VoxClix")
                        .size(15.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(3.0);
                ui.label(
                    RichText::new(
                        "Empat langkah singkat agar suara browser tetap terdengar dan efek soundboard masuk penuh ke Discord atau meeting.",
                    )
                    .size(12.0)
                    .color(TEXT_SECONDARY),
                );
                ui.add_space(14.0);

                let steps = [
                    (
                        "01",
                        "Pasang Driver Virtual (Sekali Saja)",
                        "Buka menu Settings lalu klik Pasang Driver WHQL (1-Klik), pilih Yes pada jendela UAC, lalu klik Install Driver. Proses ini cukup dilakukan sekali di Windows.",
                    ),
                    (
                        "02",
                        "Output Windows Tetap di Speaker / Headphone",
                        "Pastikan Speaker atau Headphone asli Anda terpilih sebagai Default Device sekaligus Default Communication Device di Windows. Jangan pilih CABLE Input sebagai speaker agar suara browser tetap terdengar.",
                    ),
                    (
                        "03",
                        "Biarkan VoxClix Hybrid Menyala",
                        "Saat Virtual Audio Cable sudah terpasang, VoxClix Hybrid otomatis menyala setiap kali aplikasi dibuka. Biarkan VoxClix tetap terbuka (atau masuk ke Mini Player lewat Ctrl+M) selama dipakai.",
                    ),
                    (
                        "04",
                        "Matikan Filter Pemotong Suara",
                        "Echo Cancellation dan Noise Suppression (seperti Krisp) dapat memotong efek soundboard setelah 0,2 detik. Sesuaikan pengaturan aplikasi di bawah agar suara terdengar penuh.",
                    ),
                ];

                let render_step = |ui: &mut egui::Ui, num: &str, heading: &str, body: &str| {
                    Frame::new()
                        .fill(BG_CANVAS)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(14))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                if two_cols {
                                    ui.set_min_height(92.0);
                                }
                                ui.horizontal(|ui| {
                                    Frame::new()
                                        .fill(ACCENT_TINT)
                                        .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
                                        .corner_radius(CornerRadius::same(5))
                                        .inner_margin(Margin::symmetric(7, 2))
                                        .show(ui, |ui| {
                                            ui.label(
                                                RichText::new(num)
                                                    .size(11.0)
                                                    .strong()
                                                    .color(ACCENT),
                                            );
                                        });
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(heading)
                                            .size(13.0)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                });
                                ui.add_space(8.0);
                                ui.label(RichText::new(body).size(12.0).color(TEXT_SECONDARY));
                            });
                        });
                };

                if two_cols {
                    ui.columns(2, |cols| {
                        render_step(&mut cols[0], steps[0].0, steps[0].1, steps[0].2);
                        render_step(&mut cols[1], steps[1].0, steps[1].1, steps[1].2);
                    });
                    ui.add_space(10.0);
                    ui.columns(2, |cols| {
                        render_step(&mut cols[0], steps[2].0, steps[2].1, steps[2].2);
                        render_step(&mut cols[1], steps[3].0, steps[3].1, steps[3].2);
                    });
                } else {
                    for (i, (num, heading, body)) in steps.iter().enumerate() {
                        if i > 0 {
                            ui.add_space(8.0);
                        }
                        render_step(ui, num, heading, body);
                    }
                }
            });

        ui.add_space(16.0);

        // Section 2: Per-Application Meeting & Voice Chat Setup (Equal 3-Column Grid)
        Frame::new()
            .fill(BG_SIDEBAR)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(card_inner_w);

                ui.label(
                    RichText::new("Pengaturan Aplikasi Meeting & Voice Chat")
                        .size(15.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(3.0);
                ui.label(
                    RichText::new(
                        "Atur perangkat input mikrofon dan nonaktifkan pemrosesan suara otomatis pada aplikasi berikut:",
                    )
                    .size(12.0)
                    .color(TEXT_SECONDARY),
                );
                ui.add_space(14.0);

                let apps = [
                    (
                        "Discord",
                        "Voice & Video > Input Device: pilih VB-Audio Virtual Cable (CABLE Output) atau Windows Default.",
                        "Pilih Input Profile: Studio (otomatis mematikan Echo Cancellation, Krisp Noise Suppression, & AGC agar soundboard terdengar utuh). Jika memakai Custom, matikan ketiganya dan geser Input Sensitivity ke kiri (-60 s.d. -75 dB).",
                    ),
                    (
                        "Zoom",
                        "Settings > Audio > Microphone: pilih Same as System (otomatis) atau CABLE Output / VoxClix Cable Output.",
                        "Aktifkan opsi Original Sound for Musicians pada pengaturan audio Zoom agar efek soundboard tidak dianggap kebisingan.",
                    ),
                    (
                        "Google Meet",
                        "Settings > Audio > Microphone: pilih Default (otomatis) atau CABLE Output / VoxClix Cable Output.",
                        "Matikan fitur Noise Cancellation pada menu Audio, lalu pastikan Speakers tetap mengarah ke speaker atau headphone asli Anda.",
                    ),
                ];

                let render_app_card = |ui: &mut egui::Ui, name: &str, mic_path: &str, tip: &str| {
                    Frame::new()
                        .fill(BG_CANVAS)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::same(16))
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.set_width(ui.available_width());
                                if three_cols {
                                    ui.set_min_height(232.0);
                                }
                                ui.label(
                                    RichText::new(name).size(14.5).strong().color(TEXT_PRIMARY),
                                );
                                ui.add_space(8.0);
                                let (sep_r, _) = ui.allocate_exact_size(
                                    vec2(ui.available_width(), 1.0),
                                    Sense::hover(),
                                );
                                ui.painter().rect_filled(
                                    sep_r,
                                    CornerRadius::ZERO,
                                    BORDER_SUBTLE,
                                );
                                ui.add_space(10.0);

                                ui.label(
                                    RichText::new("MIKROFON")
                                        .size(10.5)
                                        .strong()
                                        .color(TEXT_SECONDARY),
                                );
                                ui.add_space(3.0);
                                ui.label(RichText::new(mic_path).size(12.0).color(TEXT_CHIP));

                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("WAJIB DIATUR")
                                        .size(10.5)
                                        .strong()
                                        .color(ACCENT),
                                );
                                ui.add_space(3.0);
                                ui.label(RichText::new(tip).size(12.0).color(TEXT_SECONDARY));
                            });
                        });
                };

                if three_cols {
                    ui.columns(3, |cols| {
                        for (i, (name, mic_path, tip)) in apps.iter().enumerate() {
                            render_app_card(&mut cols[i], name, mic_path, tip);
                        }
                    });
                } else {
                    for (i, (name, mic_path, tip)) in apps.iter().enumerate() {
                        if i > 0 {
                            ui.add_space(10.0);
                        }
                        render_app_card(ui, name, mic_path, tip);
                    }
                }
            });

        ui.add_space(16.0);

        // Section 3: Mini Player, Quick Controls & Troubleshooting (2-Column Grid)
        Frame::new()
            .fill(BG_SIDEBAR)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(18))
            .show(ui, |ui| {
                ui.set_width(card_inner_w);

                ui.label(
                    RichText::new("Fitur Cepat & Pemecahan Masalah")
                        .size(15.0)
                        .strong()
                        .color(TEXT_PRIMARY),
                );
                ui.add_space(14.0);

                let render_list_card =
                    |ui: &mut egui::Ui, title: &str, items: &[(&str, &str)]| {
                        Frame::new()
                            .fill(BG_CANVAS)
                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::same(16))
                            .show(ui, |ui| {
                                ui.vertical(|ui| {
                                    ui.set_width(ui.available_width());
                                    if two_cols {
                                        ui.set_min_height(250.0);
                                    }
                                    ui.label(
                                        RichText::new(title)
                                            .size(13.5)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.add_space(8.0);
                                    let (sep_r, _) = ui.allocate_exact_size(
                                        vec2(ui.available_width(), 1.0),
                                        Sense::hover(),
                                    );
                                    ui.painter().rect_filled(
                                        sep_r,
                                        CornerRadius::ZERO,
                                        BORDER_SUBTLE,
                                    );
                                    ui.add_space(10.0);

                                    for (idx, (label, desc)) in items.iter().enumerate() {
                                        if idx > 0 {
                                            ui.add_space(10.0);
                                        }
                                        ui.label(
                                            RichText::new(*label)
                                                .size(12.0)
                                                .strong()
                                                .color(ACCENT),
                                        );
                                        ui.add_space(2.0);
                                        ui.label(
                                            RichText::new(*desc)
                                                .size(12.0)
                                                .color(TEXT_SECONDARY),
                                        );
                                    }
                                });
                            });
                    };

                let controls_items = [
                    (
                        "Mini Player (Ctrl+M atau ikon kanan atas)",
                        "Ciutkan VoxClix menjadi jendela ringkas Always-on-Top yang hanya menampilkan filter kategori dan grid soundboard scrollable tanpa scrollbar. Klik ikon Pin untuk mengatur posisi selalu di atas.",
                    ),
                    (
                        "Favorit, Kategori & Drag-and-Drop",
                        "Klik bintang di pojok tombol suara untuk menyematkannya di paling atas. Tarik langsung file WAV/MP3/FLAC/OGG ke jendela VoxClix, dan kelola kategori lewat tombol + atau Kelola Kategori.",
                    ),
                    (
                        "Noise Gate Khusus Mikrofon Fisik",
                        "Saat memakai profil Studio (open mic) di Discord, nyalakan MIC FX di bar bawah lalu aktifkan Noise Gate di tab MIXER & MIC FX untuk meredam suara kipas tanpa pernah memotong suara soundboard.",
                    ),
                ];

                let troubleshoot_items = [
                    (
                        "Soundboard di Discord hanya masuk sekilas lalu hilang",
                        "Ubah Input Profile Discord ke Studio (atau matikan Echo Cancellation dan Krisp). Jika tetap memakai Echo Cancellation dengan speaker laptop, matikan sementara HEAR MYSELF di bar bawah.",
                    ),
                    (
                        "Discord Error 3002 (tidak mendeteksi input mic)",
                        "Pastikan VoxClix terbuka dengan switch VOXCLIX HYBRID menyala merah, lalu uji lewat Mic Test Discord. Jika perlu, ubah Audio Subsystem Discord ke Legacy lalu restart Discord.",
                    ),
                    (
                        "Suara browser atau panggilan tidak terdengar",
                        "Di Sound Settings Windows (mmsys.cpl), pastikan Speakers / Headphone Anda ditetapkan sebagai Default Device dan Default Communication Device (bukan CABLE Input).",
                    ),
                ];

                if two_cols {
                    ui.columns(2, |cols| {
                        render_list_card(&mut cols[0], "Kontrol Cepat & Mini Player", &controls_items);
                        render_list_card(&mut cols[1], "Solusi Masalah Umum", &troubleshoot_items);
                    });
                } else {
                    render_list_card(ui, "Kontrol Cepat & Mini Player", &controls_items);
                    ui.add_space(10.0);
                    render_list_card(ui, "Solusi Masalah Umum", &troubleshoot_items);
                }
            });

        ui.add_space(16.0);

        // Section 4: Full-width Sample Rate Tip & Settings Shortcut Bar
        let driver_missing = self.driver_status.active_kind == VirtualCableKind::None;
        Frame::new()
            .fill(BG_SIDEBAR)
            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(18, 14))
            .show(ui, |ui| {
                ui.set_width(card_inner_w);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.set_max_width((card_inner_w - 188.0).max(200.0));
                        ui.label(
                            RichText::new("Tips Kualitas Audio (48000 Hz)")
                                .size(13.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(
                                "Samakan sample rate ke 48000 Hz pada Mikrofon Fisik, Speaker/Headphone, dan Virtual Audio Cable agar bebas stutter.",
                            )
                            .size(12.0)
                            .color(TEXT_SECONDARY),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        let btn_text = if driver_missing {
                            "Pasang Virtual Cable"
                        } else {
                            "Buka Pengaturan Audio"
                        };
                        let btn = egui::Button::new(
                            RichText::new(btn_text)
                                .size(12.5)
                                .strong()
                                .color(if driver_missing {
                                    TEXT_ON_ACCENT
                                } else {
                                    TEXT_PRIMARY
                                }),
                        )
                        .fill(if driver_missing { ACCENT_FILL } else { BG_SURFACE })
                        .stroke(Stroke::new(
                            1.0_f32,
                            if driver_missing { ACCENT_FILL } else { BORDER_CHIP },
                        ))
                        .corner_radius(CornerRadius::same(8))
                        .min_size(vec2(168.0, 36.0));
                        if ui.add(btn).clicked() {
                            self.active_section = ActiveSection::Settings;
                        }
                    });
                });
            });
    }

    fn handle_delete_category(&mut self, cat_name: &str) {
        if let Some(profile) = self.current_profile_mut() {
            match profile.delete_category(cat_name) {
                Ok(affected) => {
                    if self.active_category.eq_ignore_ascii_case(cat_name) {
                        self.active_category = "ALL".to_string();
                    }
                    self.config_dirty = true;
                    let note = if affected > 0 {
                        format!(
                            "Kategori '{cat_name}' dihapus ({affected} suara dilepas dari kategori ini)."
                        )
                    } else {
                        format!("Kategori '{cat_name}' dihapus.")
                    };
                    self.banner = Some(BannerMessage {
                        text: note,
                        is_error: false,
                    });
                }
                Err(err) => {
                    self.banner = Some(BannerMessage {
                        text: err.to_string(),
                        is_error: true,
                    });
                }
            }
        }
    }

    fn render_modals(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if let Some(editor) = self.pad_editor.as_mut() {
                if editor.capturing_hotkey {
                    editor.capturing_hotkey = false;
                } else {
                    self.pad_editor = None;
                }
            } else if self.capturing_stop_all_hotkey {
                self.capturing_stop_all_hotkey = false;
            } else if self.category_modal.is_some() {
                self.category_modal = None;
            } else if self.show_shortcuts_modal {
                self.show_shortcuts_modal = false;
            } else if self.show_overflow_menu {
                self.show_overflow_menu = false;
            } else if self.show_device_popover {
                self.show_device_popover = false;
            }
        }

        // `/` focuses search bar when on Soundboard with no modal open and not typing in an input.
        if self.active_section == ActiveSection::Soundboard
            && !self.has_open_modal()
            && !ctx.wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(egui::Key::Slash))
        {
            self.focus_search_requested = true;
        }

        self.render_pad_editor_modal(ctx);
        self.render_category_manager_modal(ctx);
        self.render_shortcuts_modal(ctx);
    }

    /// Paints a dark semi-transparent modal backdrop that blocks background clicks and returns true if clicked.
    fn render_modal_backdrop(ctx: &egui::Context, id_salt: &str) -> bool {
        let screen = ctx.screen_rect();
        let mut clicked = false;
        egui::Area::new(egui::Id::new(id_salt))
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::ZERO,
                    Color32::from_rgba_unmultiplied(4, 5, 8, 178),
                );
                if resp.clicked() {
                    clicked = true;
                }
            });
        clicked
    }

    fn render_modal_header(ui: &mut egui::Ui, title: &str, subtitle: &str) -> bool {
        let mut close_clicked = false;
        Frame::new()
            .inner_margin(Margin {
                left: 22,
                right: 16,
                top: 18,
                bottom: 14,
            })
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(title)
                                .size(16.5)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(2.0);
                        ui.label(RichText::new(subtitle).size(12.0).color(TEXT_SECONDARY));
                    });
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        let (close_rect, close_resp) =
                            ui.allocate_exact_size(vec2(32.0, 32.0), Sense::click());
                        let bg = if close_resp.hovered() {
                            BG_SURFACE_HOVER
                        } else {
                            Color32::TRANSPARENT
                        };
                        ui.painter().rect_filled(close_rect, CornerRadius::same(8), bg);
                        paint_small_icon(
                            ui.painter(),
                            Rect::from_center_size(close_rect.center(), vec2(13.0, 13.0)),
                            "close",
                            if close_resp.hovered() {
                                TEXT_PRIMARY
                            } else {
                                TEXT_SECONDARY
                            },
                        );
                        if close_resp.on_hover_text("Tutup (Esc)").clicked() {
                            close_clicked = true;
                        }
                    });
                });
            });

        let (div_rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter()
            .rect_filled(div_rect, CornerRadius::ZERO, BORDER_SUBTLE);

        close_clicked
    }

    fn modal_card_frame() -> Frame {
        Frame::new()
            .fill(BG_SIDEBAR)
            .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
            .corner_radius(CornerRadius::same(14))
            .shadow(Shadow {
                offset: [0, 12],
                blur: 32,
                spread: 0,
                color: Color32::from_rgba_unmultiplied(0, 0, 0, 150),
            })
            .inner_margin(Margin::ZERO)
    }

    fn render_pad_editor_modal(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.pad_editor.take() else {
            return;
        };

        let is_new = draft.pad_id.is_none();
        let categories = self
            .current_profile()
            .map(|p| p.categories.clone())
            .unwrap_or_else(default_categories);
        let can_preview = draft
            .pad_id
            .as_deref()
            .map(|id| matches!(self.pad_cache.get(id), Some(PadLoadState::Ready { .. })))
            .unwrap_or(false);

        if draft.capturing_hotkey {
            let captured = ctx.input(|input| {
                for ev in &input.events {
                    if let egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } = ev
                    {
                        if let Some(combo) = format_egui_key_combo(*modifiers, *key) {
                            return Some(combo);
                        }
                    }
                }
                None
            });
            if let Some(combo) = captured {
                draft.hotkey = combo;
                draft.capturing_hotkey = false;
            }
        }

        let backdrop_clicked = Self::render_modal_backdrop(ctx, "pad_editor_backdrop");
        let mut keep_open = !backdrop_clicked || draft.capturing_hotkey;
        let mut cancel_clicked = false;
        let mut save_clicked = false;
        let mut delete_clicked = false;
        let mut preview_clicked = false;

        let title = if is_new {
            "Tambah Efek Suara"
        } else {
            "Atur Tombol Efek Suara"
        };
        let subtitle = if is_new {
            "Tambahkan file audio baru ke grid soundboard."
        } else {
            "Sesuaikan nama, audio, warna tombol, dan pintasan global."
        };

        let modal_w = (ctx.screen_rect().width() - 36.0).clamp(360.0, 510.0);
        let body_w = modal_w - 44.0;

        egui::Area::new(egui::Id::new("voxclix_pad_editor_modal"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                Self::modal_card_frame().show(ui, |ui| {
                    ui.set_width(modal_w);
                    ui.spacing_mut().item_spacing.y = 0.0;

                    if Self::render_modal_header(ui, title, subtitle) {
                        cancel_clicked = true;
                    }

                    // Scrollable body only when viewport height is very small
                    let max_body_h = (ctx.screen_rect().height() - 160.0).max(260.0);
                    egui::ScrollArea::vertical()
                        .max_height(max_body_h)
                        .show(ui, |ui| {
                            Frame::new()
                                .inner_margin(Margin {
                                    left: 22,
                                    right: 22,
                                    top: 18,
                                    bottom: 18,
                                })
                                .show(ui, |ui| {
                                    ui.set_width(body_w);

                                    // 1. Live Pad Preview + Color Swatches Card
                                    Frame::new()
                                        .fill(BG_CANVAS)
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .corner_radius(CornerRadius::same(10))
                                        .inner_margin(Margin::same(14))
                                        .show(ui, |ui| {
                                            ui.set_width(body_w - 28.0);
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 14.0;

                                                // Live circular pad preview
                                                let (disc_box, _) = ui.allocate_exact_size(
                                                    vec2(56.0, 56.0),
                                                    Sense::hover(),
                                                );
                                                let (_, disc_col) =
                                                    pad_disc_colors(&draft.accent_hex);
                                                paint_sound_disc(
                                                    ui.painter(),
                                                    disc_box.center(),
                                                    25.0,
                                                    disc_col,
                                                    false,
                                                    false,
                                                );
                                                if draft.favorite {
                                                    let star_c = pos2(
                                                        disc_box.right() - 7.0,
                                                        disc_box.top() + 7.0,
                                                    );
                                                    ui.painter().circle_filled(
                                                        star_c,
                                                        9.0,
                                                        Color32::from_rgb(0x2B, 0x24, 0x12),
                                                    );
                                                    ui.painter().circle_stroke(
                                                        star_c,
                                                        9.0,
                                                        Stroke::new(1.0_f32, FAVORITE_GOLD),
                                                    );
                                                    paint_star(
                                                        ui.painter(),
                                                        star_c,
                                                        4.8,
                                                        true,
                                                        FAVORITE_GOLD,
                                                    );
                                                }

                                                // Live metadata summary
                                                ui.vertical(|ui| {
                                                    ui.add_space(3.0);
                                                    let display_name = if draft.name.trim().is_empty()
                                                    {
                                                        "Nama Efek Suara"
                                                    } else {
                                                        draft.name.trim()
                                                    };
                                                    ui.label(
                                                        RichText::new(display_name)
                                                            .size(14.5)
                                                            .strong()
                                                            .color(if draft.name.trim().is_empty() {
                                                                TEXT_SECONDARY
                                                            } else {
                                                                TEXT_PRIMARY
                                                            }),
                                                    );
                                                    ui.add_space(2.0);
                                                    let cat_txt = if draft.category.is_empty() {
                                                        "Tanpa Kategori"
                                                    } else {
                                                        draft.category.as_str()
                                                    };
                                                    let hk_txt = if draft.hotkey.trim().is_empty() {
                                                        "Tanpa Shortcut"
                                                    } else {
                                                        draft.hotkey.trim()
                                                    };
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{cat_txt}  |  {hk_txt}"
                                                        ))
                                                        .size(11.5)
                                                        .color(TEXT_SECONDARY),
                                                    );
                                                    ui.add_space(2.0);
                                                    let file_short = std::path::Path::new(
                                                        draft.file_path.trim(),
                                                    )
                                                    .file_name()
                                                    .and_then(|f| f.to_str())
                                                    .unwrap_or("Belum ada file dipilih");
                                                    ui.label(
                                                        RichText::new(file_short)
                                                            .size(11.0)
                                                            .color(if draft.file_path.trim().is_empty() {
                                                                TEXT_SECONDARY
                                                            } else {
                                                                ACCENT
                                                            }),
                                                    );
                                                });

                                                // Audition / Preview button (for existing ready pads)
                                                if can_preview {
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            let (p_rect, p_resp) = ui
                                                                .allocate_exact_size(
                                                                    vec2(68.0, 32.0),
                                                                    Sense::click(),
                                                                );
                                                            let bg = if p_resp.hovered() {
                                                                BG_SURFACE_HOVER
                                                            } else {
                                                                BG_SURFACE
                                                            };
                                                            ui.painter().rect(
                                                                p_rect,
                                                                CornerRadius::same(8),
                                                                bg,
                                                                Stroke::new(
                                                                    1.0_f32,
                                                                    if p_resp.hovered() {
                                                                        ACCENT
                                                                    } else {
                                                                        BORDER_CHIP
                                                                    },
                                                                ),
                                                                StrokeKind::Inside,
                                                            );
                                                            let icon_r = Rect::from_center_size(
                                                                pos2(
                                                                    p_rect.left() + 18.0,
                                                                    p_rect.center().y,
                                                                ),
                                                                vec2(11.0, 11.0),
                                                            );
                                                            paint_small_icon(
                                                                ui.painter(),
                                                                icon_r,
                                                                "play",
                                                                ACCENT,
                                                            );
                                                            ui.painter().text(
                                                                pos2(
                                                                    p_rect.left() + 30.0,
                                                                    p_rect.center().y,
                                                                ),
                                                                Align2::LEFT_CENTER,
                                                                "Uji",
                                                                FontId::proportional(12.0),
                                                                TEXT_PRIMARY,
                                                            );
                                                            if p_resp
                                                                .on_hover_text("Putar pratinjau suara")
                                                                .clicked()
                                                            {
                                                                preview_clicked = true;
                                                            }
                                                        },
                                                    );
                                                }
                                            });

                                            ui.add_space(12.0);
                                            let (sep_r, _) = ui.allocate_exact_size(
                                                vec2(ui.available_width(), 1.0),
                                                Sense::hover(),
                                            );
                                            ui.painter().rect_filled(
                                                sep_r,
                                                CornerRadius::ZERO,
                                                BORDER_SUBTLE,
                                            );
                                            ui.add_space(10.0);

                                            // Color swatches integrated right inside preview card
                                            ui.horizontal_wrapped(|ui| {
                                                ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
                                                ui.label(
                                                    RichText::new("Warna:")
                                                        .size(11.5)
                                                        .color(TEXT_SECONDARY),
                                                );
                                                for (name, hex) in ACCENT_PRESETS {
                                                    let (_, col) = pad_disc_colors(hex);
                                                    let selected =
                                                        draft.accent_hex.eq_ignore_ascii_case(hex);
                                                    let (r, resp) = ui.allocate_exact_size(
                                                        vec2(26.0, 26.0),
                                                        Sense::click(),
                                                    );
                                                    ui.painter().circle_filled(
                                                        r.center(),
                                                        if selected { 9.5 } else { 9.0 },
                                                        col,
                                                    );
                                                    if selected {
                                                        ui.painter().circle_stroke(
                                                            r.center(),
                                                            12.0,
                                                            Stroke::new(2.0_f32, TEXT_PRIMARY),
                                                        );
                                                    } else if resp.hovered() {
                                                        ui.painter().circle_stroke(
                                                            r.center(),
                                                            11.5,
                                                            Stroke::new(1.2_f32, BORDER_CHIP),
                                                        );
                                                    }
                                                    if resp.on_hover_text(*name).clicked() {
                                                        draft.accent_hex = (*hex).to_string();
                                                    }
                                                }
                                            });
                                        });

                                    ui.add_space(16.0);

                                    // 2. Two-Column Row: Nama Suara (left) + Kategori (right)
                                    let col_gap = 12.0;
                                    let name_col_w = (body_w - col_gap) * 0.56;
                                    let cat_col_w = body_w - col_gap - name_col_w;

                                    ui.horizontal_top(|ui| {
                                        ui.spacing_mut().item_spacing.x = col_gap;

                                        ui.vertical(|ui| {
                                            ui.set_width(name_col_w);
                                            ui.label(
                                                RichText::new("Nama Suara")
                                                    .size(12.0)
                                                    .strong()
                                                    .color(TEXT_PRIMARY),
                                            );
                                            ui.add_space(6.0);
                                            styled_text_input(
                                                ui,
                                                &mut draft.name,
                                                "Contoh: Tepuk Tangan",
                                                name_col_w,
                                                false,
                                            );
                                        });

                                        ui.vertical(|ui| {
                                            ui.set_width(cat_col_w);
                                            ui.label(
                                                RichText::new("Kategori")
                                                    .size(12.0)
                                                    .strong()
                                                    .color(TEXT_PRIMARY),
                                            );
                                            ui.add_space(6.0);
                                            let cat_label = if draft.category.is_empty() {
                                                "Tanpa Kategori".to_string()
                                            } else {
                                                draft.category.clone()
                                            };
                                            // Styled 38px dark dropdown wrapper matching input height
                                            Frame::new()
                                                .fill(BG_INPUT)
                                                .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
                                                .corner_radius(CornerRadius::same(8))
                                                .inner_margin(Margin::symmetric(6, 5))
                                                .show(ui, |ui| {
                                                    ui.set_width((cat_col_w - 14.0).max(100.0));
                                                    ui.set_min_height(26.0);
                                                    ui.visuals_mut().widgets.inactive.weak_bg_fill =
                                                        Color32::TRANSPARENT;
                                                    ui.visuals_mut().widgets.inactive.bg_stroke =
                                                        Stroke::NONE;
                                                    ui.visuals_mut().widgets.hovered.weak_bg_fill =
                                                        Color32::TRANSPARENT;
                                                    ui.visuals_mut().widgets.hovered.bg_stroke =
                                                        Stroke::NONE;
                                                    egui::ComboBox::from_id_salt("modal_pad_category")
                                                        .width((cat_col_w - 14.0).max(100.0))
                                                        .selected_text(cat_label)
                                                        .show_ui(ui, |ui| {
                                                            ui.selectable_value(
                                                                &mut draft.category,
                                                                String::new(),
                                                                "Tanpa Kategori",
                                                            );
                                                            for cat in &categories {
                                                                if ui
                                                                    .selectable_value(
                                                                        &mut draft.category,
                                                                        cat.clone(),
                                                                        cat,
                                                                    )
                                                                    .changed()
                                                                {
                                                                    draft.accent_hex =
                                                                        default_accent_for_category(
                                                                            cat,
                                                                        )
                                                                        .to_string();
                                                                }
                                                            }
                                                        });
                                                });
                                        });
                                    });

                                    ui.add_space(14.0);

                                    // 3. File Audio Row (aligned 38px input + 38px button)
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("File Audio")
                                                .size(12.0)
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new("WAV, MP3, FLAC, OGG")
                                                        .size(11.0)
                                                        .color(TEXT_SECONDARY),
                                                );
                                            },
                                        );
                                    });
                                    ui.add_space(6.0);
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        let pick_w = 98.0;
                                        let path_w = (body_w - pick_w - 8.0).max(140.0);
                                        styled_text_input(
                                            ui,
                                            &mut draft.file_path,
                                            "Pilih file audio dari komputer...",
                                            path_w,
                                            false,
                                        );
                                        if ui
                                            .add(
                                                egui::Button::new(
                                                    RichText::new("Pilih File")
                                                        .size(12.5)
                                                        .color(TEXT_PRIMARY),
                                                )
                                                .fill(BG_SURFACE)
                                                .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
                                                .corner_radius(CornerRadius::same(8))
                                                .min_size(vec2(pick_w, 38.0)),
                                            )
                                            .clicked()
                                        {
                                            if let Some(path) = rfd::FileDialog::new()
                                                .add_filter("Audio", SUPPORTED_EXTENSIONS)
                                                .pick_file()
                                            {
                                                if draft.name.trim().is_empty() {
                                                    if let Some(stem) =
                                                        path.file_stem().and_then(|s| s.to_str())
                                                    {
                                                        draft.name = stem.to_string();
                                                    }
                                                }
                                                draft.file_path =
                                                    path.to_string_lossy().into_owned();
                                                draft.error = None;
                                            }
                                        }
                                    });

                                    ui.add_space(14.0);

                                    // 4. Global Hotkey Row (aligned 38px input + Rekam + Reset)
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Global Hotkey")
                                                .size(12.0)
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new("Opsional (mis. Ctrl+Alt+1, F9)")
                                                        .size(11.0)
                                                        .color(TEXT_SECONDARY),
                                                );
                                            },
                                        );
                                    });
                                    ui.add_space(6.0);
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        let rec_w = 104.0;
                                        let rst_w = 64.0;
                                        let hk_w = (body_w - rec_w - rst_w - 16.0).max(120.0);
                                        let hk_hint = if draft.capturing_hotkey {
                                            "Tekan kombinasi tombol..."
                                        } else {
                                            "Belum diatur"
                                        };
                                        styled_text_input(
                                            ui,
                                            &mut draft.hotkey,
                                            hk_hint,
                                            hk_w,
                                            draft.capturing_hotkey,
                                        );

                                        let rec_btn = egui::Button::new(
                                            RichText::new(if draft.capturing_hotkey {
                                                "Merekam..."
                                            } else {
                                                "Rekam"
                                            })
                                            .size(12.5)
                                            .strong()
                                            .color(if draft.capturing_hotkey {
                                                TEXT_ON_ACCENT
                                            } else {
                                                TEXT_PRIMARY
                                            }),
                                        )
                                        .fill(if draft.capturing_hotkey {
                                            ACCENT_FILL
                                        } else {
                                            BG_SURFACE
                                        })
                                        .stroke(Stroke::new(
                                            1.0_f32,
                                            if draft.capturing_hotkey {
                                                ACCENT_FILL
                                            } else {
                                                BORDER_CHIP
                                            },
                                        ))
                                        .corner_radius(CornerRadius::same(8))
                                        .min_size(vec2(rec_w, 38.0));
                                        if ui.add(rec_btn).clicked() {
                                            draft.capturing_hotkey = !draft.capturing_hotkey;
                                        }

                                        let has_hk = !draft.hotkey.trim().is_empty();
                                        if ui
                                            .add_enabled(
                                                has_hk,
                                                egui::Button::new(
                                                    RichText::new("Reset").size(12.5).color(
                                                        if has_hk {
                                                            TEXT_SECONDARY
                                                        } else {
                                                            BORDER_CHIP
                                                        },
                                                    ),
                                                )
                                                .fill(BG_SURFACE)
                                                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                                .corner_radius(CornerRadius::same(8))
                                                .min_size(vec2(rst_w, 38.0)),
                                            )
                                            .clicked()
                                        {
                                            draft.hotkey.clear();
                                            draft.capturing_hotkey = false;
                                        }
                                    });

                                    ui.add_space(16.0);

                                    // 5. Overlap Playback Toggle (Favorite & Volume stay right on the soundboard)
                                    Frame::new()
                                        .fill(BG_CANVAS)
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .corner_radius(CornerRadius::same(10))
                                        .inner_margin(Margin::symmetric(14, 12))
                                        .show(ui, |ui| {
                                            ui.set_width(body_w - 28.0);
                                            ui.horizontal(|ui| {
                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        RichText::new("Izinkan Putar Bertumpuk")
                                                            .size(13.0)
                                                            .color(TEXT_PRIMARY),
                                                    );
                                                    ui.label(
                                                        RichText::new(
                                                            "Suara dapat diputar berlapis saat ditekan berulang",
                                                        )
                                                        .size(11.5)
                                                        .color(TEXT_SECONDARY),
                                                    );
                                                });
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        toggle_switch(ui, &mut draft.overlap);
                                                    },
                                                );
                                            });
                                        });

                                    if let Some(err) = &draft.error {
                                        ui.add_space(12.0);
                                        Frame::new()
                                            .fill(DANGER_BG)
                                            .stroke(Stroke::new(1.0_f32, DANGER))
                                            .corner_radius(CornerRadius::same(8))
                                            .inner_margin(Margin::symmetric(12, 8))
                                            .show(ui, |ui| {
                                                ui.set_width(body_w - 26.0);
                                                ui.label(
                                                    RichText::new(err).size(12.0).color(DANGER),
                                                );
                                            });
                                    }
                                });
                        });

                    // Footer Divider + Action Bar
                    let (fdiv_r, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                    ui.painter()
                        .rect_filled(fdiv_r, CornerRadius::ZERO, BORDER_SUBTLE);

                    Frame::new()
                        .inner_margin(Margin {
                            left: 22,
                            right: 22,
                            top: 14,
                            bottom: 18,
                        })
                        .show(ui, |ui| {
                            ui.set_width(body_w);
                            ui.horizontal(|ui| {
                                if !is_new
                                    && ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Hapus Tombol")
                                                    .size(12.5)
                                                    .color(DANGER),
                                            )
                                            .fill(DANGER_BG)
                                            .stroke(Stroke::new(
                                                1.0_f32,
                                                Color32::from_rgb(0x66, 0x2A, 0x2E),
                                            ))
                                            .corner_radius(CornerRadius::same(8))
                                            .min_size(vec2(108.0, 38.0)),
                                        )
                                        .clicked()
                                {
                                    delete_clicked = true;
                                }

                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(if is_new {
                                                    "Tambah Suara"
                                                } else {
                                                    "Simpan Perubahan"
                                                })
                                                .size(13.0)
                                                .strong()
                                                .color(TEXT_ON_ACCENT),
                                            )
                                            .fill(ACCENT_FILL)
                                            .stroke(Stroke::NONE)
                                            .corner_radius(CornerRadius::same(8))
                                            .min_size(vec2(132.0, 38.0)),
                                        )
                                        .clicked()
                                    {
                                        save_clicked = true;
                                    }
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("Batal")
                                                    .size(12.5)
                                                    .color(TEXT_PRIMARY),
                                            )
                                            .fill(BG_SURFACE)
                                            .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
                                            .corner_radius(CornerRadius::same(8))
                                            .min_size(vec2(82.0, 38.0)),
                                        )
                                        .clicked()
                                    {
                                        cancel_clicked = true;
                                    }
                                });
                            });
                        });
                });
            });

        if preview_clicked {
            if let Some(id) = draft.pad_id.as_deref() {
                self.engine.set_pad_volume(id.to_string(), draft.volume);
                self.trigger_pad(id);
            }
        }

        if cancel_clicked {
            keep_open = false;
        }

        if delete_clicked {
            if let Some(id) = draft.pad_id {
                if let Some(profile) = self.current_profile_mut() {
                    profile.pads.retain(|p| p.id != id);
                }
                self.pad_cache.remove(&id);
                self.config_dirty = true;
                self.sync_hotkeys_for_active_profile();
            }
        } else if save_clicked {
            let trimmed_name = draft.name.trim().to_string();
            let trimmed_path = draft.file_path.trim().to_string();
            if trimmed_name.is_empty() {
                draft.error = Some("Nama efek suara wajib diisi.".to_string());
                self.pad_editor = Some(draft);
                return;
            }
            if trimmed_path.is_empty() {
                draft.error = Some("File audio wajib dipilih.".to_string());
                self.pad_editor = Some(draft);
                return;
            }

            let target_rate = self.engine.telemetry().sample_rate;
            if let Some(id) = draft.pad_id {
                if let Some(profile) = self.current_profile_mut() {
                    if let Some(pad) = profile.pads.iter_mut().find(|p| p.id == id) {
                        pad.name = trimmed_name;
                        pad.file_path = trimmed_path;
                        pad.category = draft.category.trim().to_string();
                        pad.motif = draft.motif.clone();
                        pad.accent_hex = draft.accent_hex.clone();
                        pad.hotkey = Some(draft.hotkey.trim().to_string())
                            .filter(|s| !s.is_empty());
                        pad.volume = draft.volume.clamp(0.0, 2.0);
                        pad.overlap = draft.overlap;
                        pad.favorite = draft.favorite;
                    }
                }
                self.pad_cache.remove(&id);
                self.engine.set_pad_volume(id, draft.volume);
            } else {
                let stamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                if let Some(profile) = self.current_profile_mut() {
                    let id = format!("pad-{stamp}-{}", profile.pads.len() + 1);
                    profile.pads.push(SoundPad {
                        id,
                        name: trimmed_name,
                        file_path: trimmed_path,
                        volume: draft.volume.clamp(0.0, 2.0),
                        hotkey: Some(draft.hotkey.trim().to_string())
                            .filter(|s| !s.is_empty()),
                        overlap: draft.overlap,
                        category: draft.category.trim().to_string(),
                        favorite: draft.favorite,
                        motif: draft.motif,
                        accent_hex: draft.accent_hex,
                    });
                }
            }
            self.config_dirty = true;
            self.enqueue_missing_pad_decodes(target_rate);
            self.sync_hotkeys_for_active_profile();
        } else if keep_open {
            self.pad_editor = Some(draft);
        }
    }

    fn render_category_manager_modal(&mut self, ctx: &egui::Context) {
        let Some(mut modal) = self.category_modal.take() else {
            return;
        };

        let backdrop_clicked = Self::render_modal_backdrop(ctx, "category_modal_backdrop");
        let mut keep_open = !backdrop_clicked;
        let mut close_clicked = false;
        let mut add_submitted = false;
        let mut save_rename: Option<(String, String)> = None;
        let mut delete_target: Option<String> = None;

        let categories_with_counts: Vec<(String, usize)> = self
            .current_profile()
            .map(|p| {
                p.categories
                    .iter()
                    .map(|c| (c.clone(), p.pad_count_in_category(c)))
                    .collect()
            })
            .unwrap_or_default();

        let modal_w = (ctx.screen_rect().width() - 36.0).clamp(360.0, 480.0);
        let body_w = modal_w - 44.0;

        egui::Area::new(egui::Id::new("voxclix_category_modal"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                Self::modal_card_frame().show(ui, |ui| {
                    ui.set_width(modal_w);
                    ui.spacing_mut().item_spacing.y = 0.0;

                    if Self::render_modal_header(
                        ui,
                        "Kelola Kategori",
                        "Tambah, ubah nama, atau hapus kategori soundboard.",
                    ) {
                        close_clicked = true;
                    }

                    Frame::new()
                        .inner_margin(Margin {
                            left: 22,
                            right: 22,
                            top: 18,
                            bottom: 18,
                        })
                        .show(ui, |ui| {
                            ui.set_width(body_w);

                            ui.label(
                                RichText::new("Tambah Kategori Baru")
                                    .size(12.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                let btn_w = 96.0;
                                let input_w = (body_w - btn_w - 8.0).max(160.0);
                                let edit = styled_text_input(
                                    ui,
                                    &mut modal.new_name,
                                    "Contoh: REAKSI, MEME, MEETING",
                                    input_w,
                                    false,
                                );
                                if modal.focus_new_input {
                                    edit.request_focus();
                                    modal.focus_new_input = false;
                                }
                                if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                {
                                    add_submitted = true;
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Tambah")
                                                .size(12.5)
                                                .strong()
                                                .color(TEXT_ON_ACCENT),
                                        )
                                        .fill(ACCENT_FILL)
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(8))
                                        .min_size(vec2(btn_w, 38.0)),
                                    )
                                    .clicked()
                                {
                                    add_submitted = true;
                                }
                            });

                            if let Some(err) = &modal.error {
                                ui.add_space(10.0);
                                Frame::new()
                                    .fill(DANGER_BG)
                                    .stroke(Stroke::new(1.0_f32, DANGER))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(12, 8))
                                    .show(ui, |ui| {
                                        ui.set_width(body_w - 26.0);
                                        ui.label(RichText::new(err).size(12.0).color(DANGER));
                                    });
                            }

                            ui.add_space(16.0);
                            ui.label(
                                RichText::new(format!(
                                    "DAFTAR KATEGORI ({})",
                                    categories_with_counts.len()
                                ))
                                .size(11.0)
                                .strong()
                                .color(TEXT_SECONDARY),
                            );
                            ui.add_space(8.0);

                            egui::ScrollArea::vertical()
                                .max_height(260.0)
                                .show(ui, |ui| {
                                    if categories_with_counts.is_empty() {
                                        Frame::new()
                                            .fill(BG_CANVAS)
                                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                            .corner_radius(CornerRadius::same(8))
                                            .inner_margin(Margin::same(16))
                                            .show(ui, |ui| {
                                                ui.set_width(body_w - 34.0);
                                                ui.label(
                                                    RichText::new(
                                                        "Belum ada kategori. Tambahkan kategori baru di atas.",
                                                    )
                                                    .size(12.5)
                                                    .color(TEXT_SECONDARY),
                                                );
                                            });
                                    }

                                    for (cat, count) in &categories_with_counts {
                                        let is_editing = modal
                                            .editing_original
                                            .as_deref()
                                            .map(|orig| orig.eq_ignore_ascii_case(cat))
                                            .unwrap_or(false);

                                        Frame::new()
                                            .fill(BG_CANVAS)
                                            .stroke(Stroke::new(
                                                1.0_f32,
                                                if is_editing { ACCENT } else { BORDER_SUBTLE },
                                            ))
                                            .corner_radius(CornerRadius::same(8))
                                            .inner_margin(Margin::symmetric(12, 9))
                                            .show(ui, |ui| {
                                                ui.set_width((body_w - 26.0).max(200.0));
                                                if is_editing {
                                                    ui.horizontal(|ui| {
                                                        ui.spacing_mut().item_spacing.x = 6.0;
                                                        let edit_w =
                                                            (body_w - 178.0).max(120.0);
                                                        let edit_resp = styled_text_input(
                                                            ui,
                                                            &mut modal.editing_draft,
                                                            "Nama kategori...",
                                                            edit_w,
                                                            true,
                                                        );
                                                        if edit_resp.lost_focus()
                                                            && ui.input(|i| {
                                                                i.key_pressed(egui::Key::Enter)
                                                            })
                                                        {
                                                            save_rename = Some((
                                                                cat.clone(),
                                                                modal.editing_draft.clone(),
                                                            ));
                                                        }
                                                        if ui
                                                            .add(
                                                                egui::Button::new(
                                                                    RichText::new("Simpan")
                                                                        .size(12.0)
                                                                        .strong()
                                                                        .color(TEXT_ON_ACCENT),
                                                                )
                                                                .fill(ACCENT_FILL)
                                                                .stroke(Stroke::NONE)
                                                                .corner_radius(CornerRadius::same(
                                                                    8,
                                                                ))
                                                                .min_size(vec2(68.0, 38.0)),
                                                            )
                                                            .clicked()
                                                        {
                                                            save_rename = Some((
                                                                cat.clone(),
                                                                modal.editing_draft.clone(),
                                                            ));
                                                        }
                                                        if ui
                                                            .add(
                                                                egui::Button::new(
                                                                    RichText::new("Batal")
                                                                        .size(12.0),
                                                                )
                                                                .fill(BG_SURFACE)
                                                                .corner_radius(CornerRadius::same(
                                                                    8,
                                                                ))
                                                                .min_size(vec2(58.0, 38.0)),
                                                            )
                                                            .clicked()
                                                        {
                                                            modal.editing_original = None;
                                                            modal.editing_draft.clear();
                                                            modal.error = None;
                                                        }
                                                    });
                                                } else {
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new(cat.to_ascii_uppercase())
                                                                .size(12.5)
                                                                .strong()
                                                                .color(TEXT_PRIMARY),
                                                        );
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "{count} suara"
                                                            ))
                                                            .size(11.5)
                                                            .color(TEXT_SECONDARY),
                                                        );
                                                        ui.with_layout(
                                                            egui::Layout::right_to_left(
                                                                Align::Center,
                                                            ),
                                                            |ui| {
                                                                ui.spacing_mut().item_spacing.x =
                                                                    6.0;
                                                                if ui
                                                                    .add(
                                                                        egui::Button::new(
                                                                            RichText::new("Hapus")
                                                                                .size(11.5)
                                                                                .color(DANGER),
                                                                        )
                                                                        .fill(DANGER_BG)
                                                                        .stroke(Stroke::new(
                                                                            1.0_f32,
                                                                            Color32::from_rgb(
                                                                                0x66, 0x2A, 0x2E,
                                                                            ),
                                                                        ))
                                                                        .corner_radius(
                                                                            CornerRadius::same(6),
                                                                        )
                                                                        .min_size(vec2(60.0, 30.0)),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    delete_target =
                                                                        Some(cat.clone());
                                                                }
                                                                if ui
                                                                    .add(
                                                                        egui::Button::new(
                                                                            RichText::new("Ubah")
                                                                                .size(11.5)
                                                                                .color(
                                                                                    TEXT_PRIMARY,
                                                                                ),
                                                                        )
                                                                        .fill(BG_SURFACE)
                                                                        .stroke(Stroke::new(
                                                                            1.0_f32,
                                                                            BORDER_CHIP,
                                                                        ))
                                                                        .corner_radius(
                                                                            CornerRadius::same(6),
                                                                        )
                                                                        .min_size(vec2(56.0, 30.0)),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    modal.editing_original =
                                                                        Some(cat.clone());
                                                                    modal.editing_draft =
                                                                        cat.clone();
                                                                    modal.error = None;
                                                                }
                                                            },
                                                        );
                                                    });
                                                }
                                            });
                                        ui.add_space(6.0);
                                    }
                                });
                        });

                    let (fdiv_r, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                    ui.painter()
                        .rect_filled(fdiv_r, CornerRadius::ZERO, BORDER_SUBTLE);

                    Frame::new()
                        .inner_margin(Margin {
                            left: 22,
                            right: 22,
                            top: 14,
                            bottom: 18,
                        })
                        .show(ui, |ui| {
                            ui.set_width(body_w);
                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Selesai")
                                                .size(12.5)
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                        )
                                        .fill(BG_SURFACE)
                                        .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
                                        .corner_radius(CornerRadius::same(8))
                                        .min_size(vec2(92.0, 38.0)),
                                    )
                                    .clicked()
                                {
                                    close_clicked = true;
                                }
                            });
                        });
                });
            });

        if close_clicked {
            keep_open = false;
        }

        if add_submitted {
            let candidate = modal.new_name.clone();
            if let Some(profile) = self.current_profile_mut() {
                match profile.add_category(&candidate) {
                    Ok(created) => {
                        modal.new_name.clear();
                        modal.error = None;
                        self.config_dirty = true;
                        self.banner = Some(BannerMessage {
                            text: format!("Kategori '{created}' berhasil ditambahkan."),
                            is_error: false,
                        });
                    }
                    Err(err) => {
                        modal.error = Some(err.to_string());
                    }
                }
            }
        }

        if let Some((old_name, new_name)) = save_rename {
            if let Some(profile) = self.current_profile_mut() {
                match profile.rename_category(&old_name, &new_name) {
                    Ok(renamed) => {
                        if self.active_category.eq_ignore_ascii_case(&old_name) {
                            self.active_category = renamed.clone();
                        }
                        modal.editing_original = None;
                        modal.editing_draft.clear();
                        modal.error = None;
                        self.config_dirty = true;
                        self.banner = Some(BannerMessage {
                            text: format!("Kategori '{old_name}' diubah menjadi '{renamed}'."),
                            is_error: false,
                        });
                    }
                    Err(err) => {
                        modal.error = Some(err.to_string());
                    }
                }
            }
        }

        if let Some(cat_name) = delete_target {
            if modal
                .editing_original
                .as_deref()
                .map(|o| o.eq_ignore_ascii_case(&cat_name))
                .unwrap_or(false)
            {
                modal.editing_original = None;
                modal.editing_draft.clear();
            }
            self.handle_delete_category(&cat_name);
            modal.error = None;
        }

        if keep_open {
            self.category_modal = Some(modal);
        }
    }

    fn render_shortcuts_modal(&mut self, ctx: &egui::Context) {
        if !self.show_shortcuts_modal {
            return;
        }
        let backdrop_clicked = Self::render_modal_backdrop(ctx, "shortcuts_modal_backdrop");
        let mut close_clicked = backdrop_clicked;

        let stop_all = self
            .current_profile()
            .and_then(|p| p.stop_all_hotkey.clone())
            .unwrap_or_else(|| "Tidak diatur".to_string());
        let pad_hotkeys: Vec<(String, String)> = self
            .current_profile()
            .map(|p| {
                p.pads
                    .iter()
                    .filter_map(|pad| pad.hotkey.clone().map(|hk| (pad.name.clone(), hk)))
                    .collect()
            })
            .unwrap_or_default();

        let modal_w = (ctx.screen_rect().width() - 36.0).clamp(340.0, 420.0);
        let body_w = modal_w - 44.0;

        egui::Area::new(egui::Id::new("voxclix_shortcuts_modal"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                Self::modal_card_frame().show(ui, |ui| {
                    ui.set_width(modal_w);
                    ui.spacing_mut().item_spacing.y = 0.0;

                    if Self::render_modal_header(
                        ui,
                        "Pintasan Keyboard",
                        "Daftar pintasan aplikasi dan global hotkey yang aktif.",
                    ) {
                        close_clicked = true;
                    }

                    Frame::new()
                        .inner_margin(Margin {
                            left: 22,
                            right: 22,
                            top: 18,
                            bottom: 18,
                        })
                        .show(ui, |ui| {
                            ui.set_width(body_w);

                            let shortcut_row = |ui: &mut egui::Ui, label: &str, key: &str| {
                                Frame::new()
                                    .fill(BG_CANVAS)
                                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(12, 9))
                                    .show(ui, |ui| {
                                        ui.set_width(body_w - 26.0);
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(label)
                                                    .size(12.5)
                                                    .color(TEXT_PRIMARY),
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    Frame::new()
                                                        .fill(BG_SURFACE)
                                                        .stroke(Stroke::new(1.0_f32, BORDER_CHIP))
                                                        .corner_radius(CornerRadius::same(5))
                                                        .inner_margin(Margin::symmetric(8, 3))
                                                        .show(ui, |ui| {
                                                            ui.label(
                                                                RichText::new(key)
                                                                    .size(11.5)
                                                                    .strong()
                                                                    .color(ACCENT),
                                                            );
                                                        });
                                                },
                                            );
                                        });
                                    });
                                ui.add_space(6.0);
                            };

                            shortcut_row(ui, "Fokus ke kolom pencarian", "/");
                            shortcut_row(ui, "Mode Mini Player / Penuh", "Ctrl+M");
                            shortcut_row(ui, "Tutup dialog atau menu", "Esc");
                            shortcut_row(ui, "Hentikan semua efek suara (Global)", &stop_all);

                            if !pad_hotkeys.is_empty() {
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("GLOBAL HOTKEY EFEK SUARA")
                                        .size(11.0)
                                        .strong()
                                        .color(TEXT_SECONDARY),
                                );
                                ui.add_space(6.0);
                                egui::ScrollArea::vertical()
                                    .max_height(190.0)
                                    .show(ui, |ui| {
                                        for (name, hk) in &pad_hotkeys {
                                            shortcut_row(ui, name, hk);
                                        }
                                    });
                            }
                        });

                    let (fdiv_r, _) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                    ui.painter()
                        .rect_filled(fdiv_r, CornerRadius::ZERO, BORDER_SUBTLE);

                    Frame::new()
                        .inner_margin(Margin {
                            left: 22,
                            right: 22,
                            top: 14,
                            bottom: 18,
                        })
                        .show(ui, |ui| {
                            ui.set_width(body_w);
                            ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Tutup")
                                                .size(12.5)
                                                .strong()
                                                .color(TEXT_ON_ACCENT),
                                        )
                                        .fill(ACCENT_FILL)
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(8))
                                        .min_size(vec2(92.0, 38.0)),
                                    )
                                    .clicked()
                                {
                                    close_clicked = true;
                                }
                            });
                        });
                });
            });

        self.show_shortcuts_modal = !close_clicked;
    }

    fn render_mini_player(&mut self, ctx: &egui::Context, telemetry: &EngineTelemetry) {
        // Minimal top strip: brand + active stop button + pin & restore full-mode buttons
        egui::TopBottomPanel::top("voxclix_mini_header")
            .exact_height(38.0)
            .frame(
                Frame::new()
                    .fill(BG_CHROME)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(10, 4)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    if let Some(tex) = &self.app_icon_tex {
                        ui.add(egui::Image::new((tex.id(), vec2(18.0, 18.0))));
                        ui.add_space(4.0);
                    }
                    ui.label(
                        RichText::new("VOXCLIX")
                            .size(12.5)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );

                    if telemetry.active_voices > 0 {
                        ui.add_space(6.0);
                        let stop_btn = egui::Button::new(
                            RichText::new(format!("Stop ({})", telemetry.active_voices))
                                .size(10.5)
                                .strong()
                                .color(DANGER),
                        )
                        .fill(DANGER_BG)
                        .stroke(Stroke::new(1.0_f32, DANGER))
                        .corner_radius(CornerRadius::same(6))
                        .min_size(vec2(0.0, 24.0));
                        if ui.add(stop_btn).clicked() {
                            self.engine.stop_all();
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;

                        let (exp_rect, exp_resp) =
                            ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
                        ui.painter().rect_filled(
                            exp_rect,
                            CornerRadius::same(6),
                            if exp_resp.hovered() {
                                BG_SURFACE
                            } else {
                                Color32::TRANSPARENT
                            },
                        );
                        paint_small_icon(
                            ui.painter(),
                            Rect::from_center_size(exp_rect.center(), vec2(14.0, 14.0)),
                            "expand",
                            if exp_resp.hovered() {
                                TEXT_PRIMARY
                            } else {
                                TEXT_SECONDARY
                            },
                        );
                        if exp_resp
                            .on_hover_text("Kembali ke tampilan penuh (Ctrl+M)")
                            .clicked()
                        {
                            self.exit_mini_player(ctx);
                        }

                        let (pin_rect, pin_resp) =
                            ui.allocate_exact_size(vec2(28.0, 28.0), Sense::click());
                        ui.painter().rect(
                            pin_rect,
                            CornerRadius::same(6),
                            if self.mini_always_on_top {
                                ACCENT_TINT
                            } else if pin_resp.hovered() {
                                BG_SURFACE
                            } else {
                                Color32::TRANSPARENT
                            },
                            if self.mini_always_on_top {
                                Stroke::new(1.0_f32, BORDER_CHIP)
                            } else {
                                Stroke::NONE
                            },
                            StrokeKind::Inside,
                        );
                        paint_small_icon(
                            ui.painter(),
                            Rect::from_center_size(pin_rect.center(), vec2(14.0, 14.0)),
                            "pin",
                            if self.mini_always_on_top {
                                ACCENT
                            } else if pin_resp.hovered() {
                                TEXT_PRIMARY
                            } else {
                                TEXT_SECONDARY
                            },
                        );
                        if pin_resp
                            .on_hover_text(if self.mini_always_on_top {
                                "Selalu di atas: Aktif (klik untuk matikan)"
                            } else {
                                "Selalu di atas: Nonaktif (klik untuk aktifkan)"
                            })
                            .clicked()
                        {
                            self.toggle_mini_always_on_top(ctx);
                        }
                    });
                });
            });

        // Category Filter Strip (horizontally scrollable with invisible scrollbar)
        let categories: Vec<String> = self
            .current_profile()
            .map(|p| p.categories.clone())
            .unwrap_or_else(default_categories);
        let fav_total = self
            .current_profile()
            .map(|p| p.pads.iter().filter(|pad| pad.favorite).count())
            .unwrap_or(0);

        egui::TopBottomPanel::top("voxclix_mini_categories")
            .exact_height(46.0)
            .frame(
                Frame::new()
                    .fill(BG_SIDEBAR)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(10, 7)),
            )
            .show(ctx, |ui| {
                let bar_rect = ui.available_rect_before_wrap();
                let wheel_y = if ui.rect_contains_pointer(bar_rect) {
                    ctx.input(|i| i.smooth_scroll_delta.y)
                } else {
                    0.0
                };

                egui::ScrollArea::horizontal()
                    .id_salt("voxclix_mini_cat_scroll")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .drag_to_scroll(true)
                    .show(ui, |ui| {
                        if wheel_y.abs() > 0.01 {
                            ui.scroll_with_delta(vec2(wheel_y, 0.0));
                        }
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;

                            if self
                                .render_category_chip(
                                    ui,
                                    "ALL",
                                    self.active_category.eq_ignore_ascii_case("ALL"),
                                    false,
                                )
                                .clicked()
                            {
                                self.active_category = "ALL".to_string();
                            }

                            let fav_label = if fav_total > 0 {
                                format!("FAVORIT ({fav_total})")
                            } else {
                                "FAVORIT".to_string()
                            };
                            if self
                                .render_category_chip(
                                    ui,
                                    &fav_label,
                                    self.active_category.eq_ignore_ascii_case("FAVORIT"),
                                    true,
                                )
                                .clicked()
                            {
                                self.active_category = "FAVORIT".to_string();
                            }

                            for cat in &categories {
                                let selected = self.active_category.eq_ignore_ascii_case(cat);
                                if self
                                    .render_category_chip(
                                        ui,
                                        &cat.to_ascii_uppercase(),
                                        selected,
                                        false,
                                    )
                                    .clicked()
                                {
                                    self.active_category = cat.clone();
                                }
                            }
                        });
                    });
            });

        // Main Mini Soundboard Area (vertically scrollable, completely hidden scrollbar)
        let (fav_pads, other_pads): (Vec<SoundPad>, Vec<SoundPad>) = self
            .current_profile()
            .map(|p| {
                let (f, o) = p.partition_filtered_pads(&self.active_category, "", self.sort_az);
                (
                    f.into_iter().cloned().collect(),
                    o.into_iter().cloned().collect(),
                )
            })
            .unwrap_or_default();
        let shown_count = fav_pads.len() + other_pads.len();

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BG_CANVAS)
                    .inner_margin(Margin::symmetric(12, 12)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("voxclix_mini_pads_scroll")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if shown_count == 0 {
                            ui.add_space(36.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("Tidak ada suara di kategori ini")
                                        .size(13.0)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                                ui.add_space(6.0);
                                if !self.active_category.eq_ignore_ascii_case("ALL")
                                    && ui
                                        .add(
                                            egui::Button::new("Tampilkan Semua")
                                                .fill(BG_SURFACE)
                                                .corner_radius(CornerRadius::same(8))
                                                .min_size(vec2(128.0, 32.0)),
                                        )
                                        .clicked()
                                {
                                    self.active_category = "ALL".to_string();
                                }
                            });
                        } else if self.active_category.eq_ignore_ascii_case("FAVORIT") {
                            self.render_mini_pad_grid(ui, &fav_pads, telemetry);
                        } else {
                            if !fav_pads.is_empty() {
                                self.render_section_divider(
                                    ui,
                                    &format!("FAVORIT ({})", fav_pads.len()),
                                    true,
                                );
                                ui.add_space(8.0);
                                self.render_mini_pad_grid(ui, &fav_pads, telemetry);
                                if !other_pads.is_empty() {
                                    ui.add_space(12.0);
                                }
                            }
                            if !other_pads.is_empty() {
                                if !fav_pads.is_empty() {
                                    self.render_section_divider(
                                        ui,
                                        &format!("LAINNYA ({})", other_pads.len()),
                                        false,
                                    );
                                    ui.add_space(8.0);
                                }
                                self.render_mini_pad_grid(ui, &other_pads, telemetry);
                            }
                        }
                    });
            });
    }

    fn render_mini_pad_grid(
        &mut self,
        ui: &mut egui::Ui,
        pads: &[SoundPad],
        telemetry: &EngineTelemetry,
    ) {
        let avail_w = ui.available_width();
        let spacing = 10.0;
        let min_card_w = 98.0;
        let cols = (((avail_w + spacing) / (min_card_w + spacing)).floor() as usize).clamp(2, 6);
        let card_w = ((avail_w - spacing * (cols.saturating_sub(1) as f32)) / cols as f32)
            .clamp(86.0, 140.0);

        for row in pads.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                for pad in row {
                    self.render_mini_pad_card(ui, pad, telemetry, card_w);
                }
            });
            ui.add_space(10.0);
        }
    }

    fn render_mini_pad_card(
        &mut self,
        ui: &mut egui::Ui,
        pad: &SoundPad,
        telemetry: &EngineTelemetry,
        card_w: f32,
    ) {
        let is_playing = telemetry.playing_pad_ids.iter().any(|id| id == &pad.id);
        let is_loading = matches!(self.pad_cache.get(&pad.id), Some(PadLoadState::Loading { .. }));
        let is_err = matches!(self.pad_cache.get(&pad.id), Some(PadLoadState::Error { .. }));

        let mut trigger_clicked = false;
        let mut stop_clicked = false;
        let mut toggle_fav_clicked = false;

        Frame::new()
            .fill(if is_playing {
                ACCENT_NAV_BG
            } else {
                Color32::TRANSPARENT
            })
            .stroke(if is_playing {
                Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(0, 229, 255, 90))
            } else {
                Stroke::NONE
            })
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(4, 6))
            .show(ui, |ui| {
                ui.set_width((card_w - 10.0).max(74.0));
                ui.vertical_centered(|ui| {
                    let disc_radius = 33.0;
                    let (disc_box, disc_resp) = ui.allocate_exact_size(
                        vec2(disc_radius * 2.0 + 6.0, disc_radius * 2.0 + 6.0),
                        Sense::click(),
                    );
                    let disc_center = disc_box.center();

                    if disc_resp.clicked() {
                        trigger_clicked = true;
                    }
                    disc_resp.context_menu(|ui| {
                        if ui.button("Putar Suara").clicked() {
                            trigger_clicked = true;
                            ui.close_menu();
                        }
                        if ui.button("Hentikan Suara").clicked() {
                            stop_clicked = true;
                            ui.close_menu();
                        }
                        let fav_label = if pad.favorite {
                            "Hapus dari Favorit"
                        } else {
                            "Tambahkan ke Favorit"
                        };
                        if ui.button(fav_label).clicked() {
                            toggle_fav_clicked = true;
                            ui.close_menu();
                        }
                    });

                    let (_, disc_color) = pad_disc_colors(&pad.accent_hex);
                    paint_sound_disc(
                        ui.painter(),
                        disc_center,
                        disc_radius,
                        disc_color,
                        is_playing,
                        disc_resp.hovered(),
                    );

                    if is_playing || is_loading || is_err {
                        let (tag_text, tag_border, tag_fg) = if is_playing {
                            ("AKTIF", ACCENT, ACCENT)
                        } else if is_loading {
                            ("...", BORDER_CHIP, TEXT_PRIMARY)
                        } else {
                            ("ERR", DANGER, DANGER)
                        };
                        let tag_rect = Rect::from_center_size(
                            pos2(disc_center.x, disc_center.y + disc_radius - 6.0),
                            vec2(42.0, 15.0),
                        );
                        ui.painter().rect(
                            tag_rect,
                            CornerRadius::same(4),
                            BG_CHROME,
                            Stroke::new(1.0_f32, tag_border),
                            StrokeKind::Inside,
                        );
                        ui.painter().text(
                            tag_rect.center(),
                            Align2::CENTER_CENTER,
                            tag_text,
                            FontId::proportional(8.5),
                            tag_fg,
                        );
                    }

                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(&pad.name)
                                .size(12.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        )
                        .truncate(),
                    );
                    if let Some(hk) = pad.hotkey.as_deref() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(hk).size(10.0).color(TEXT_SECONDARY),
                            )
                            .truncate(),
                        );
                    }
                });
            });

        if trigger_clicked {
            self.trigger_pad(&pad.id);
        }
        if stop_clicked {
            self.engine.stop_pad(pad.id.clone());
        }
        if toggle_fav_clicked {
            if let Some(profile) = self.current_profile_mut() {
                profile.toggle_favorite(&pad.id);
                self.config_dirty = true;
            }
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            self.add_sound_files(dropped);
        }
    }

    fn persist_if_dirty(&mut self) {
        if self.config_dirty {
            if let Err(err) = self.store.save_config(&self.config) {
                log::warn!("Gagal menyimpan konfigurasi VoxClix: {err}");
            } else {
                self.config_dirty = false;
            }
        }
    }

    fn shutdown_cleanup(&mut self) {
        self.engine.stop_streams();
        let _ = self.store.save_config(&self.config);
        let _ = self.restore_active_mic();
    }
}

impl eframe::App for VoxClixApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.auto_activate_hybrid_pending {
            self.auto_activate_hybrid_pending = false;
            self.activate_voxclix();
        }
        self.poll_decoder_responses();
        self.poll_driver_task();
        self.process_global_hotkeys();
        self.handle_dropped_files(ctx);

        let telemetry = self.engine.telemetry();

        // Keyboard shortcut Ctrl+M toggles Mini Player when not typing or capturing a hotkey.
        let capturing_pad_hk = self
            .pad_editor
            .as_ref()
            .map(|e| e.capturing_hotkey)
            .unwrap_or(false);
        if !ctx.wants_keyboard_input()
            && !self.capturing_stop_all_hotkey
            && !capturing_pad_hk
            && ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::M))
        {
            if self.mini_player {
                self.exit_mini_player(ctx);
            } else {
                self.enter_mini_player(ctx);
            }
        }

        if self.mini_player {
            self.render_mini_player(ctx, &telemetry);
        } else {
            self.render_top_chrome(ctx, &telemetry);
            self.render_bottom_bar(ctx, &telemetry);
            self.render_sidebar(ctx);

            egui::CentralPanel::default()
                .frame(
                    Frame::new()
                        .fill(BG_CANVAS)
                        .inner_margin(Margin {
                            left: 26,
                            right: 26,
                            top: 20,
                            bottom: 24,
                        }),
                )
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let avail_w = ui.available_width();
                            let max_w = avail_w.min(1280.0);
                            let side_pad = ((avail_w - max_w) * 0.5).max(0.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                if side_pad > 0.0 {
                                    ui.add_space(side_pad);
                                }
                                ui.vertical(|ui| {
                                    ui.set_width(max_w);
                                self.render_banners(ui, &telemetry);
                                match self.active_section {
                                    ActiveSection::Soundboard => {
                                        self.render_soundboard_section(ui, ctx, &telemetry);
                                    }
                                    ActiveSection::MixerAndFx => {
                                        self.render_mixer_and_fx_section(ui, &telemetry);
                                    }
                                    ActiveSection::Settings => {
                                        self.render_settings_section(ui, ctx);
                                    }
                                    ActiveSection::Guides => {
                                        self.render_guides_section(ui);
                                    }
                                }
                            });
                        });
                    });
                });

            self.render_modals(ctx);
        }

        self.persist_if_dirty();

        let has_loading = self
            .pad_cache
            .values()
            .any(|s| matches!(s, PadLoadState::Loading { .. }));
        if telemetry.active_voices > 0
            || telemetry.mode != EngineMode::Standby
            || has_loading
            || self.driver_task_rx.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown_cleanup();
    }
}

impl Drop for VoxClixApp {
    fn drop(&mut self) {
        self.shutdown_cleanup();
    }
}

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream, StreamConfig, SupportedStreamConfig};
use crossbeam_channel::{Receiver, Sender};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::HeapRb;

use super::decoder::DecodedAudio;
use super::dsp::{soft_clip, MicDspChain, MicFxParams};

pub const DEFAULT_SAMPLE_RATE: u32 = 48_000;
pub const MAX_VOICES: usize = 16;

/// Enumerated audio input/output devices discovered via `cpal`.
#[derive(Clone, Debug, Default)]
pub struct AudioDeviceInventory {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub default_input: Option<String>,
    pub default_output: Option<String>,
    pub detected_virtual_output: Option<String>,
}

/// Active routing state of the audio engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EngineMode {
    Standby,
    PreviewOnly,
    HybridActive,
}

/// Real-time telemetry snapshot read by the UI thread without locking audio callbacks.
#[derive(Clone, Debug)]
pub struct EngineTelemetry {
    pub mode: EngineMode,
    pub sample_rate: u32,
    pub mic_peak: f32,
    pub sfx_peak: f32,
    pub out_peak: f32,
    pub active_voices: usize,
    pub playing_pad_ids: Vec<String>,
    pub last_error: Option<String>,
}

/// Pure output frame produced by mixing mic input and soundboard effects.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MixFrameOutput {
    pub virtual_l: f32,
    pub virtual_r: f32,
    pub monitor_l: f32,
    pub monitor_r: f32,
}

#[derive(Clone, Debug)]
struct ActiveVoice {
    pad_id: String,
    audio: DecodedAudio,
    frame_pos: usize,
    volume: f32,
}

/// Pure stereo soundboard voice mixer shared across Preview and Hybrid callbacks.
#[derive(Default, Debug)]
pub struct SoundboardMixer {
    voices: Vec<ActiveVoice>,
    dirty: bool,
}

impl SoundboardMixer {
    pub fn new() -> Self {
        Self {
            voices: Vec::with_capacity(MAX_VOICES),
            dirty: false,
        }
    }

    pub fn trigger(&mut self, pad_id: String, audio: DecodedAudio, volume: f32, overlap: bool) {
        if audio.frame_count() == 0 {
            return;
        }
        if !overlap {
            self.voices.retain(|v| v.pad_id != pad_id);
        }
        while self.voices.len() >= MAX_VOICES {
            self.voices.remove(0);
        }
        self.voices.push(ActiveVoice {
            pad_id,
            audio,
            frame_pos: 0,
            volume: volume.clamp(0.0, 2.0),
        });
        self.dirty = true;
    }

    pub fn stop_pad(&mut self, pad_id: &str) {
        let before = self.voices.len();
        self.voices.retain(|v| v.pad_id != pad_id);
        if self.voices.len() != before {
            self.dirty = true;
        }
    }

    pub fn stop_all(&mut self) {
        if !self.voices.is_empty() {
            self.voices.clear();
            self.dirty = true;
        }
    }

    pub fn set_pad_volume(&mut self, pad_id: &str, volume: f32) {
        let clamped = volume.clamp(0.0, 2.0);
        for voice in &mut self.voices {
            if voice.pad_id == pad_id {
                voice.volume = clamped;
            }
        }
    }

    pub fn active_voice_count(&self) -> usize {
        self.voices.len()
    }

    /// Returns unique IDs of pads currently playing and clears the internal dirty flag.
    pub fn take_dirty_playing_ids(&mut self) -> Option<Vec<String>> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        let mut ids = Vec::with_capacity(self.voices.len());
        for v in &self.voices {
            if !ids.contains(&v.pad_id) {
                ids.push(v.pad_id.clone());
            }
        }
        Some(ids)
    }

    /// Advances all playing voices by one stereo frame and removes finished voices.
    pub fn next_stereo_frame(&mut self) -> (f32, f32) {
        if self.voices.is_empty() {
            return (0.0, 0.0);
        }

        let mut left = 0.0f32;
        let mut right = 0.0f32;

        let mut i = 0;
        while i < self.voices.len() {
            let voice = &mut self.voices[i];
            let total_frames = voice.audio.frame_count();
            if voice.frame_pos < total_frames {
                let idx = voice.frame_pos * 2;
                left += voice.audio.samples[idx] * voice.volume;
                right += voice.audio.samples[idx + 1] * voice.volume;
                voice.frame_pos += 1;
                i += 1;
            } else {
                self.voices.swap_remove(i);
                self.dirty = true;
            }
        }

        (left, right)
    }
}

/// Mixes physical microphone signal and soundboard effects.
/// Monitor output strictly excludes `mic_sample` so the user never hears microphone echo.
pub fn mix_frame(
    mic_sample: f32,
    mic_gain: f32,
    mic_muted: bool,
    sfx_l: f32,
    sfx_r: f32,
    sfx_gain: f32,
    monitor_gain: f32,
    monitor_muted: bool,
) -> MixFrameOutput {
    let mic = if mic_muted { 0.0 } else { mic_sample * mic_gain };
    let fx_l = sfx_l * sfx_gain;
    let fx_r = sfx_r * sfx_gain;

    let virtual_l = soft_clip(mic + fx_l);
    let virtual_r = soft_clip(mic + fx_r);

    let (monitor_l, monitor_r) = if monitor_muted {
        (0.0, 0.0)
    } else {
        (
            soft_clip(fx_l * monitor_gain),
            soft_clip(fx_r * monitor_gain),
        )
    };

    MixFrameOutput {
        virtual_l,
        virtual_r,
        monitor_l,
        monitor_r,
    }
}

enum AudioCommand {
    PlaySound {
        pad_id: String,
        audio: DecodedAudio,
        volume: f32,
        overlap: bool,
    },
    StopPad {
        pad_id: String,
    },
    StopAll,
    SetPadVolume {
        pad_id: String,
        volume: f32,
    },
}

enum SupervisorRequest {
    StartPreview {
        monitor_device: Option<String>,
        reply: Sender<Result<u32>>,
    },
    StartHybrid {
        mic_device: Option<String>,
        virtual_output_device: Option<String>,
        monitor_device: Option<String>,
        reply: Sender<Result<u32>>,
    },
    StopStreams {
        reply: Sender<()>,
    },
    Shutdown,
}

struct SharedAtomics {
    mic_gain: AtomicU32,
    sfx_gain: AtomicU32,
    monitor_gain: AtomicU32,
    mic_muted: AtomicBool,
    monitor_muted: AtomicBool,
    mic_peak: AtomicU32,
    sfx_peak: AtomicU32,
    out_peak: AtomicU32,
    active_voices: AtomicUsize,
    sample_rate: AtomicU32,
    mode: AtomicUsize,
    mic_fx: Mutex<MicFxParams>,
    playing_pad_ids: Mutex<Vec<String>>,
    last_error: Mutex<Option<String>>,
}

impl SharedAtomics {
    fn new() -> Self {
        Self {
            mic_gain: AtomicU32::new(1.0f32.to_bits()),
            sfx_gain: AtomicU32::new(0.85f32.to_bits()),
            monitor_gain: AtomicU32::new(0.75f32.to_bits()),
            mic_muted: AtomicBool::new(false),
            monitor_muted: AtomicBool::new(false),
            mic_peak: AtomicU32::new(0.0f32.to_bits()),
            sfx_peak: AtomicU32::new(0.0f32.to_bits()),
            out_peak: AtomicU32::new(0.0f32.to_bits()),
            active_voices: AtomicUsize::new(0),
            sample_rate: AtomicU32::new(DEFAULT_SAMPLE_RATE),
            mode: AtomicUsize::new(0),
            mic_fx: Mutex::new(MicFxParams::default()),
            playing_pad_ids: Mutex::new(Vec::new()),
            last_error: Mutex::new(None),
        }
    }

    fn try_update_playing_ids(&self, ids: Vec<String>) {
        if let Ok(mut guard) = self.playing_pad_ids.try_lock() {
            *guard = ids;
        }
    }

    fn clear_playing_ids(&self) {
        if let Ok(mut guard) = self.playing_pad_ids.lock() {
            guard.clear();
        }
    }

    fn set_f32(target: &AtomicU32, val: f32) {
        target.store(val.to_bits(), Ordering::Relaxed);
    }

    fn get_f32(target: &AtomicU32) -> f32 {
        f32::from_bits(target.load(Ordering::Relaxed))
    }

    fn set_error(&self, msg: Option<String>) {
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = msg;
        }
    }

    fn set_mode(&self, mode: EngineMode) {
        let code = match mode {
            EngineMode::Standby => 0,
            EngineMode::PreviewOnly => 1,
            EngineMode::HybridActive => 2,
        };
        self.mode.store(code, Ordering::Relaxed);
    }

    fn get_mode(&self) -> EngineMode {
        match self.mode.load(Ordering::Relaxed) {
            1 => EngineMode::PreviewOnly,
            2 => EngineMode::HybridActive,
            _ => EngineMode::Standby,
        }
    }
}

/// Handle used by the UI thread to control the real-time audio engine safely.
pub struct AudioEngineHandle {
    shared: Arc<SharedAtomics>,
    cmd_tx: Sender<AudioCommand>,
    sup_tx: Sender<SupervisorRequest>,
    supervisor: Option<JoinHandle<()>>,
}

impl AudioEngineHandle {
    pub fn new() -> Self {
        let shared = Arc::new(SharedAtomics::new());
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded::<AudioCommand>();
        let (sup_tx, sup_rx) = crossbeam_channel::unbounded::<SupervisorRequest>();

        let shared_clone = Arc::clone(&shared);
        let supervisor = thread::Builder::new()
            .name("voxclix-audio-supervisor".into())
            .spawn(move || supervisor_loop(shared_clone, cmd_rx, sup_rx))
            .expect("Failed to spawn audio supervisor thread");

        Self {
            shared,
            cmd_tx,
            sup_tx,
            supervisor: Some(supervisor),
        }
    }

    pub fn list_devices() -> AudioDeviceInventory {
        let host = cpal::default_host();
        let default_input = host.default_input_device().and_then(|d| d.name().ok());
        let default_output = host.default_output_device().and_then(|d| d.name().ok());

        let mut inputs = Vec::new();
        if let Ok(devs) = host.input_devices() {
            for dev in devs {
                if let Ok(name) = dev.name() {
                    if !inputs.contains(&name) {
                        inputs.push(name);
                    }
                }
            }
        }

        let mut outputs = Vec::new();
        if let Ok(devs) = host.output_devices() {
            for dev in devs {
                if let Ok(name) = dev.name() {
                    if !outputs.contains(&name) {
                        outputs.push(name);
                    }
                }
            }
        }

        let detected_virtual_output = detect_virtual_output_name(&outputs);

        AudioDeviceInventory {
            inputs,
            outputs,
            default_input,
            default_output,
            detected_virtual_output,
        }
    }

    pub fn start_preview(&self, monitor_device: Option<String>) -> Result<u32> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.sup_tx
            .send(SupervisorRequest::StartPreview {
                monitor_device,
                reply: tx,
            })
            .map_err(|_| anyhow!("Audio supervisor thread is not running"))?;
        rx.recv()
            .map_err(|_| anyhow!("Audio supervisor disconnected while starting preview"))?
    }

    pub fn start_hybrid(
        &self,
        mic_device: Option<String>,
        virtual_output_device: Option<String>,
        monitor_device: Option<String>,
    ) -> Result<u32> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.sup_tx
            .send(SupervisorRequest::StartHybrid {
                mic_device,
                virtual_output_device,
                monitor_device,
                reply: tx,
            })
            .map_err(|_| anyhow!("Audio supervisor thread is not running"))?;
        rx.recv()
            .map_err(|_| anyhow!("Audio supervisor disconnected while starting hybrid engine"))?
    }

    pub fn stop_streams(&self) {
        let (tx, rx) = crossbeam_channel::bounded(1);
        if self
            .sup_tx
            .send(SupervisorRequest::StopStreams { reply: tx })
            .is_ok()
        {
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
    }

    pub fn play_sound(&self, pad_id: String, audio: DecodedAudio, volume: f32, overlap: bool) {
        let _ = self.cmd_tx.send(AudioCommand::PlaySound {
            pad_id,
            audio,
            volume,
            overlap,
        });
    }

    pub fn stop_pad(&self, pad_id: String) {
        let _ = self.cmd_tx.send(AudioCommand::StopPad { pad_id });
    }

    pub fn stop_all(&self) {
        let _ = self.cmd_tx.send(AudioCommand::StopAll);
    }

    pub fn set_pad_volume(&self, pad_id: String, volume: f32) {
        let _ = self
            .cmd_tx
            .send(AudioCommand::SetPadVolume { pad_id, volume });
    }

    pub fn set_gains(&self, mic_gain: f32, sfx_gain: f32, monitor_gain: f32) {
        SharedAtomics::set_f32(&self.shared.mic_gain, mic_gain.clamp(0.0, 2.0));
        SharedAtomics::set_f32(&self.shared.sfx_gain, sfx_gain.clamp(0.0, 2.0));
        SharedAtomics::set_f32(&self.shared.monitor_gain, monitor_gain.clamp(0.0, 2.0));
    }

    pub fn set_mutes(&self, mic_muted: bool, monitor_muted: bool) {
        self.shared.mic_muted.store(mic_muted, Ordering::Relaxed);
        self.shared
            .monitor_muted
            .store(monitor_muted, Ordering::Relaxed);
    }

    pub fn update_mic_fx(&self, params: MicFxParams) {
        if let Ok(mut guard) = self.shared.mic_fx.lock() {
            *guard = params.clamped();
        }
    }

    pub fn telemetry(&self) -> EngineTelemetry {
        let last_error = self
            .shared
            .last_error
            .lock()
            .ok()
            .and_then(|guard| guard.clone());
        let playing_pad_ids = self
            .shared
            .playing_pad_ids
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        EngineTelemetry {
            mode: self.shared.get_mode(),
            sample_rate: self.shared.sample_rate.load(Ordering::Relaxed),
            mic_peak: SharedAtomics::get_f32(&self.shared.mic_peak),
            sfx_peak: SharedAtomics::get_f32(&self.shared.sfx_peak),
            out_peak: SharedAtomics::get_f32(&self.shared.out_peak),
            active_voices: self.shared.active_voices.load(Ordering::Relaxed),
            playing_pad_ids,
            last_error,
        }
    }

    pub fn shutdown(&mut self) {
        if let Some(handle) = self.supervisor.take() {
            let _ = self.sup_tx.send(SupervisorRequest::Shutdown);
            let _ = handle.join();
        }
    }
}

impl Default for AudioEngineHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AudioEngineHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn is_virtual_audio_device_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    [
        "voxclix cable",
        "voxclix virtual",
        "cable input",
        "cable output",
        "cable in 16ch",
        "vb-audio",
        "blackhole",
        "virtual audio",
    ]
    .iter()
    .any(|kw| low.contains(kw))
}

pub fn detect_physical_input_name(inputs: &[String], default_input: Option<&str>) -> Option<String> {
    if let Some(def) = default_input {
        if !def.trim().is_empty() && !is_virtual_audio_device_name(def) {
            return Some(def.to_string());
        }
    }
    inputs
        .iter()
        .find(|name| !is_virtual_audio_device_name(name))
        .cloned()
        .or_else(|| default_input.map(ToString::to_string))
        .or_else(|| inputs.first().cloned())
}

pub fn detect_physical_output_name(
    outputs: &[String],
    default_output: Option<&str>,
) -> Option<String> {
    if let Some(def) = default_output {
        if !def.trim().is_empty() && !is_virtual_audio_device_name(def) {
            return Some(def.to_string());
        }
    }
    outputs
        .iter()
        .find(|name| !is_virtual_audio_device_name(name))
        .cloned()
        .or_else(|| default_output.map(ToString::to_string))
        .or_else(|| outputs.first().cloned())
}

pub fn detect_virtual_output_name(outputs: &[String]) -> Option<String> {
    let keywords = [
        "voxclix cable input",
        "voxclix virtual",
        "voxclix",
        "cable input",
        "vb-audio",
        "blackhole",
        "virtual",
    ];
    for kw in keywords {
        if let Some(found) = outputs
            .iter()
            .find(|name| name.to_ascii_lowercase().contains(kw))
        {
            return Some(found.clone());
        }
    }
    None
}

struct ActiveStreams {
    _streams: Vec<Stream>,
}

fn supervisor_loop(
    shared: Arc<SharedAtomics>,
    cmd_rx: Receiver<AudioCommand>,
    sup_rx: Receiver<SupervisorRequest>,
) {
    let mut _active_streams: Option<ActiveStreams> = None;

    while let Ok(req) = sup_rx.recv() {
        match req {
            SupervisorRequest::StartPreview {
                monitor_device,
                reply,
            } => {
                // Drop previous streams before opening replacements so OS exclusive/shared locks release cleanly.
                _active_streams = None;
                drain_commands(&cmd_rx);

                match build_preview_streams(
                    monitor_device.as_deref(),
                    Arc::clone(&shared),
                    cmd_rx.clone(),
                ) {
                    Ok((streams, rate)) => {
                        shared.sample_rate.store(rate, Ordering::Relaxed);
                        shared.set_mode(EngineMode::PreviewOnly);
                        shared.set_error(None);
                        _active_streams = Some(streams);
                        let _ = reply.send(Ok(rate));
                    }
                    Err(err) => {
                        shared.set_mode(EngineMode::Standby);
                        shared.set_error(Some(err.to_string()));
                        let _ = reply.send(Err(err));
                    }
                }
            }
            SupervisorRequest::StartHybrid {
                mic_device,
                virtual_output_device,
                monitor_device,
                reply,
            } => {
                _active_streams = None;
                drain_commands(&cmd_rx);

                match build_hybrid_streams(
                    mic_device.as_deref(),
                    virtual_output_device.as_deref(),
                    monitor_device.as_deref(),
                    Arc::clone(&shared),
                    cmd_rx.clone(),
                ) {
                    Ok((streams, rate)) => {
                        shared.sample_rate.store(rate, Ordering::Relaxed);
                        shared.set_mode(EngineMode::HybridActive);
                        _active_streams = Some(streams);
                        let _ = reply.send(Ok(rate));
                    }
                    Err(err) => {
                        shared.set_mode(EngineMode::Standby);
                        shared.set_error(Some(err.to_string()));
                        let _ = reply.send(Err(err));
                    }
                }
            }
            SupervisorRequest::StopStreams { reply } => {
                _active_streams = None;
                drain_commands(&cmd_rx);
                shared.set_mode(EngineMode::Standby);
                shared.active_voices.store(0, Ordering::Relaxed);
                shared.clear_playing_ids();
                SharedAtomics::set_f32(&shared.mic_peak, 0.0);
                SharedAtomics::set_f32(&shared.sfx_peak, 0.0);
                SharedAtomics::set_f32(&shared.out_peak, 0.0);
                let _ = reply.send(());
            }
            SupervisorRequest::Shutdown => {
                _active_streams = None;
                shared.set_mode(EngineMode::Standby);
                break;
            }
        }
    }
}

fn drain_commands(cmd_rx: &Receiver<AudioCommand>) {
    while cmd_rx.try_recv().is_ok() {}
}

fn apply_commands(mixer: &mut SoundboardMixer, cmd_rx: &Receiver<AudioCommand>) {
    while let Ok(cmd) = cmd_rx.try_recv() {
        match cmd {
            AudioCommand::PlaySound {
                pad_id,
                audio,
                volume,
                overlap,
            } => mixer.trigger(pad_id, audio, volume, overlap),
            AudioCommand::StopPad { pad_id } => mixer.stop_pad(&pad_id),
            AudioCommand::StopAll => mixer.stop_all(),
            AudioCommand::SetPadVolume { pad_id, volume } => mixer.set_pad_volume(&pad_id, volume),
        }
    }
}

fn find_input_device(name: Option<&str>) -> Result<Device> {
    let host = cpal::default_host();
    if let Some(target) = name.filter(|s| !s.trim().is_empty()) {
        if let Ok(mut devs) = host.input_devices() {
            if let Some(found) = devs.find(|d| d.name().ok().as_deref() == Some(target)) {
                return Ok(found);
            }
        }
    }
    // Prefer a non-virtual physical microphone if OS default input already points to CABLE Output.
    if let Some(def) = host.default_input_device() {
        let def_name = def.name().unwrap_or_default();
        if !is_virtual_audio_device_name(&def_name) {
            return Ok(def);
        }
    }
    if let Ok(mut devs) = host.input_devices() {
        if let Some(phys) = devs.find(|d| {
            d.name()
                .ok()
                .map(|n| !is_virtual_audio_device_name(&n))
                .unwrap_or(false)
        }) {
            return Ok(phys);
        }
    }
    host.default_input_device()
        .ok_or_else(|| anyhow!("Tidak ada perangkat mikrofon input yang ditemukan"))
}

fn find_output_device(name: Option<&str>) -> Result<Device> {
    let host = cpal::default_host();
    if let Some(target) = name.filter(|s| !s.trim().is_empty()) {
        if let Ok(mut devs) = host.output_devices() {
            if let Some(found) = devs.find(|d| d.name().ok().as_deref() == Some(target)) {
                return Ok(found);
            }
        }
    }
    host.default_output_device()
        .ok_or_else(|| anyhow!("Tidak ada perangkat output audio yang ditemukan"))
}

fn is_supported_sample_format(fmt: SampleFormat) -> bool {
    matches!(fmt, SampleFormat::F32 | SampleFormat::I16 | SampleFormat::U16)
}

/// Selects the device's native shared-mode output configuration immediately (`default_output_config`),
/// avoiding slow WASAPI `supported_output_configs` enumeration stalls and format-mismatch errors.
fn select_output_config(device: &Device, preferred_rate: u32) -> Result<SupportedStreamConfig> {
    if let Ok(default_cfg) = device.default_output_config() {
        if is_supported_sample_format(default_cfg.sample_format()) {
            return Ok(default_cfg);
        }
    }
    if let Ok(configs) = device.supported_output_configs() {
        for range in configs {
            if is_supported_sample_format(range.sample_format())
                && range.channels() >= 2
                && range.min_sample_rate().0 <= preferred_rate
                && range.max_sample_rate().0 >= preferred_rate
            {
                return Ok(range.with_sample_rate(cpal::SampleRate(preferred_rate)));
            }
        }
    }
    device
        .default_output_config()
        .context("Gagal membaca konfigurasi output perangkat")
}

/// Selects the device's native shared-mode input configuration immediately (`default_input_config`),
/// avoiding slow WASAPI `supported_input_configs` enumeration stalls and format-mismatch errors.
fn select_input_config(device: &Device, preferred_rate: u32) -> Result<SupportedStreamConfig> {
    if let Ok(default_cfg) = device.default_input_config() {
        if is_supported_sample_format(default_cfg.sample_format()) {
            return Ok(default_cfg);
        }
    }
    if let Ok(configs) = device.supported_input_configs() {
        for range in configs {
            if is_supported_sample_format(range.sample_format())
                && range.min_sample_rate().0 <= preferred_rate
                && range.max_sample_rate().0 >= preferred_rate
            {
                return Ok(range.with_sample_rate(cpal::SampleRate(preferred_rate)));
            }
        }
    }
    device
        .default_input_config()
        .context("Gagal membaca konfigurasi input mikrofon")
}

fn build_preview_streams(
    monitor_device_name: Option<&str>,
    shared: Arc<SharedAtomics>,
    cmd_rx: Receiver<AudioCommand>,
) -> Result<(ActiveStreams, u32)> {
    let device = find_output_device(monitor_device_name)?;
    let supported = select_output_config(&device, DEFAULT_SAMPLE_RATE)?;
    let sample_rate = supported.sample_rate().0;
    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let channels = config.channels as usize;

    let mut mixer = SoundboardMixer::new();
    let shared_cb = Arc::clone(&shared);
    let shared_err = Arc::clone(&shared);

    let err_fn = move |err| {
        log::error!("Preview output stream error: {err}");
        shared_err.set_error(Some(format!("Kesalahan stream monitor: {err}")));
    };

    let render_block = move |out_buf: &mut [f32]| {
        apply_commands(&mut mixer, &cmd_rx);
        let sfx_gain = SharedAtomics::get_f32(&shared_cb.sfx_gain);
        let mon_gain = SharedAtomics::get_f32(&shared_cb.monitor_gain);
        let mon_muted = shared_cb.monitor_muted.load(Ordering::Relaxed);

        let mut sfx_peak = 0.0f32;
        let mut out_peak = 0.0f32;

        for frame in out_buf.chunks_exact_mut(channels) {
            let (sfx_l, sfx_r) = mixer.next_stereo_frame();
            let mixed = mix_frame(0.0, 0.0, true, sfx_l, sfx_r, sfx_gain, mon_gain, mon_muted);
            sfx_peak = sfx_peak.max((sfx_l * sfx_gain).abs()).max((sfx_r * sfx_gain).abs());
            out_peak = out_peak.max(mixed.monitor_l.abs()).max(mixed.monitor_r.abs());

            write_stereo_to_frame(frame, mixed.monitor_l, mixed.monitor_r);
        }

        SharedAtomics::set_f32(&shared_cb.mic_peak, 0.0);
        SharedAtomics::set_f32(&shared_cb.sfx_peak, sfx_peak.min(1.0));
        SharedAtomics::set_f32(&shared_cb.out_peak, out_peak.min(1.0));
        shared_cb
            .active_voices
            .store(mixer.active_voice_count(), Ordering::Relaxed);
        if let Some(ids) = mixer.take_dirty_playing_ids() {
            shared_cb.try_update_playing_ids(ids);
        }
    };

    let stream = build_typed_output_stream(&device, &config, sample_format, render_block, err_fn)?;
    stream
        .play()
        .context("Gagal menjalankan stream monitor lokal")?;

    Ok((
        ActiveStreams {
            _streams: vec![stream],
        },
        sample_rate,
    ))
}

fn build_hybrid_streams(
    mic_device_name: Option<&str>,
    virtual_output_name: Option<&str>,
    monitor_device_name: Option<&str>,
    shared: Arc<SharedAtomics>,
    cmd_rx: Receiver<AudioCommand>,
) -> Result<(ActiveStreams, u32)> {
    let mic_dev = find_input_device(mic_device_name)?;
    let virtual_dev = find_output_device(virtual_output_name)?;

    let virtual_name_resolved = virtual_dev.name().unwrap_or_default();
    let virtual_supported = select_output_config(&virtual_dev, DEFAULT_SAMPLE_RATE)?;
    let out_sample_rate = virtual_supported.sample_rate().0;
    let out_format = virtual_supported.sample_format();
    let out_config: StreamConfig = virtual_supported.into();
    let out_channels = out_config.channels as usize;

    let mic_supported = select_input_config(&mic_dev, out_sample_rate)?;
    let mic_sample_rate = mic_supported.sample_rate().0;
    let mic_format = mic_supported.sample_format();
    let mic_config: StreamConfig = mic_supported.into();
    let mic_channels = mic_config.channels as usize;

    // Lock-free FIFO carrying mono mic floats resampled to out_sample_rate (~250ms capacity).
    let mic_rb_len = (out_sample_rate as usize / 4).max(4_096);
    let (mut mic_prod, mut mic_cons) = HeapRb::<f32>::new(mic_rb_len).split();

    // Lock-free FIFO carrying SFX-only stereo floats from virtual mixer to headphone monitor.
    let mon_rb_len = (out_sample_rate as usize / 2).max(8_192);
    let (mut mon_prod, mut mon_cons) = HeapRb::<f32>::new(mon_rb_len).split();

    let mut streams = Vec::new();
    let mut same_monitor_warning: Option<String> = None;

    // Optional headphone monitor stream (only open when distinct from virtual output to avoid feedback/double open).
    if let Ok(mon_dev) = find_output_device(monitor_device_name) {
        let mon_name_resolved = mon_dev.name().unwrap_or_default();
        if !mon_name_resolved.is_empty() && mon_name_resolved == virtual_name_resolved {
            same_monitor_warning = Some(
                "Perangkat Monitor Output sama dengan Virtual Output; monitor headphone dinonaktifkan untuk mencegah loop suara."
                    .to_string(),
            );
        } else if let Ok(mon_supported) = select_output_config(&mon_dev, out_sample_rate) {
            let mon_rate = mon_supported.sample_rate().0;
            let mon_format = mon_supported.sample_format();
            let mon_config: StreamConfig = mon_supported.into();
            let mon_channels = mon_config.channels as usize;
            let shared_mon = Arc::clone(&shared);
            let shared_mon_err = Arc::clone(&shared);

            let mon_step = out_sample_rate as f64 / mon_rate as f64;
            let mut mon_phase = 1.0f64;
            let mut cur_l = 0.0f32;
            let mut cur_r = 0.0f32;

            match build_typed_output_stream(
                &mon_dev,
                &mon_config,
                mon_format,
                move |out_buf: &mut [f32]| {
                    let mon_gain = SharedAtomics::get_f32(&shared_mon.monitor_gain);
                    let mon_muted = shared_mon.monitor_muted.load(Ordering::Relaxed);

                    for frame in out_buf.chunks_exact_mut(mon_channels) {
                        if mon_rate == out_sample_rate {
                            if let (Some(l), Some(r)) = (mon_cons.try_pop(), mon_cons.try_pop()) {
                                cur_l = l;
                                cur_r = r;
                            } else {
                                cur_l = 0.0;
                                cur_r = 0.0;
                            }
                        } else {
                            while mon_phase >= 1.0 {
                                if mon_cons.occupied_len() >= 2 {
                                    cur_l = mon_cons.try_pop().unwrap_or(0.0);
                                    cur_r = mon_cons.try_pop().unwrap_or(0.0);
                                } else {
                                    cur_l = 0.0;
                                    cur_r = 0.0;
                                }
                                mon_phase -= 1.0;
                            }
                            mon_phase += mon_step;
                        }

                        if mon_muted {
                            write_stereo_to_frame(frame, 0.0, 0.0);
                        } else {
                            write_stereo_to_frame(
                                frame,
                                soft_clip(cur_l * mon_gain),
                                soft_clip(cur_r * mon_gain),
                            );
                        }
                    }
                },
                move |err| {
                    log::error!("Monitor output stream error: {err}");
                    shared_mon_err.set_error(Some(format!("Kesalahan stream monitor: {err}")));
                },
            ) {
                Ok(mon_stream) => {
                    if let Err(err) = mon_stream.play() {
                        log::warn!("Gagal memulai stream monitor headphone: {err}");
                    } else {
                        streams.push(mon_stream);
                    }
                }
                Err(err) => {
                    log::warn!("Gagal membuka stream monitor headphone (lanjut tanpa sidetone): {err}");
                }
            }
        }
    }

    // Physical microphone capture callback -> resamples to out_sample_rate -> lock-free ring buffer.
    let shared_in_err = Arc::clone(&shared);
    let mic_step = mic_sample_rate as f64 / out_sample_rate as f64;
    let mut mic_phase = 0.0f64;
    let mut prev_mic = 0.0f32;
    let max_mic_queue = (out_sample_rate as usize / 8).max(2_048);

    let mic_stream = build_typed_input_stream(
        &mic_dev,
        &mic_config,
        mic_format,
        move |mono_in: &[f32]| {
            // Bound buffered mic latency under ~125ms by discarding stale backlog if consumer lagged.
            if mic_prod.occupied_len() > max_mic_queue {
                return;
            }
            if mic_sample_rate == out_sample_rate {
                let _ = mic_prod.push_slice(mono_in);
                return;
            }
            for &sample in mono_in {
                while mic_phase < 1.0 {
                    let interp = prev_mic + (sample - prev_mic) * mic_phase as f32;
                    if mic_prod.try_push(interp).is_err() {
                        break;
                    }
                    mic_phase += mic_step;
                }
                mic_phase -= 1.0;
                prev_mic = sample;
            }
        },
        mic_channels,
        move |err| {
            log::error!("Microphone input stream error: {err}");
            shared_in_err.set_error(Some(format!("Kesalahan stream mikrofon: {err}")));
        },
    )?;

    // Virtual cable output callback -> drains mic ring buffer + DSP + soundboard mixer -> outputs mic+SFX,
    // and pushes SFX-only samples into monitor ring buffer.
    let mut mixer = SoundboardMixer::new();
    let mut dsp = MicDspChain::new(out_sample_rate);
    let mut last_mic_sample = 0.0f32;
    let mut fx_params = shared.mic_fx.lock().map(|g| *g).unwrap_or_default();
    let shared_out = Arc::clone(&shared);
    let shared_out_err = Arc::clone(&shared);

    let virtual_stream = build_typed_output_stream(
        &virtual_dev,
        &out_config,
        out_format,
        move |out_buf: &mut [f32]| {
            apply_commands(&mut mixer, &cmd_rx);

            let mic_gain = SharedAtomics::get_f32(&shared_out.mic_gain);
            let sfx_gain = SharedAtomics::get_f32(&shared_out.sfx_gain);
            let mic_muted = shared_out.mic_muted.load(Ordering::Relaxed);
            if let Ok(guard) = shared_out.mic_fx.try_lock() {
                fx_params = *guard;
            }

            let mut mic_peak = 0.0f32;
            let mut sfx_peak = 0.0f32;
            let mut out_peak = 0.0f32;

            for frame in out_buf.chunks_exact_mut(out_channels) {
                let raw_mic = match mic_cons.try_pop() {
                    Some(s) => {
                        last_mic_sample = s;
                        s
                    }
                    None => {
                        // Gentle decay avoids zipper click on momentary ring underflow.
                        last_mic_sample *= 0.92;
                        last_mic_sample
                    }
                };

                let processed_mic = dsp.process_sample(raw_mic, &fx_params);
                let (sfx_l, sfx_r) = mixer.next_stereo_frame();
                let mixed = mix_frame(
                    processed_mic,
                    mic_gain,
                    mic_muted,
                    sfx_l,
                    sfx_r,
                    sfx_gain,
                    1.0,
                    false,
                );

                // Push ONLY soundboard SFX to the headphone monitor ring buffer (never mic!).
                let _ = mon_prod.try_push(sfx_l * sfx_gain);
                let _ = mon_prod.try_push(sfx_r * sfx_gain);

                if !mic_muted {
                    mic_peak = mic_peak.max((processed_mic * mic_gain).abs());
                }
                sfx_peak = sfx_peak
                    .max((sfx_l * sfx_gain).abs())
                    .max((sfx_r * sfx_gain).abs());
                out_peak = out_peak
                    .max(mixed.virtual_l.abs())
                    .max(mixed.virtual_r.abs());

                write_stereo_to_frame(frame, mixed.virtual_l, mixed.virtual_r);
            }

            SharedAtomics::set_f32(&shared_out.mic_peak, mic_peak.min(1.0));
            SharedAtomics::set_f32(&shared_out.sfx_peak, sfx_peak.min(1.0));
            SharedAtomics::set_f32(&shared_out.out_peak, out_peak.min(1.0));
            shared_out
                .active_voices
                .store(mixer.active_voice_count(), Ordering::Relaxed);
            if let Some(ids) = mixer.take_dirty_playing_ids() {
                shared_out.try_update_playing_ids(ids);
            }
        },
        move |err| {
            log::error!("Virtual output stream error: {err}");
            shared_out_err.set_error(Some(format!("Kesalahan stream virtual output: {err}")));
        },
    )?;

    mic_stream
        .play()
        .context("Gagal memulai stream input mikrofon")?;
    virtual_stream
        .play()
        .context("Gagal memulai stream virtual output")?;

    streams.push(mic_stream);
    streams.push(virtual_stream);
    shared.set_error(same_monitor_warning);

    Ok((ActiveStreams { _streams: streams }, out_sample_rate))
}

fn write_stereo_to_frame(frame: &mut [f32], left: f32, right: f32) {
    match frame.len() {
        0 => {}
        1 => frame[0] = (left + right) * 0.5,
        _ => {
            frame[0] = left;
            frame[1] = right;
            for ch in frame.iter_mut().skip(2) {
                *ch = 0.0;
            }
        }
    }
}

fn f32_to_i16(s: f32) -> i16 {
    (s.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16
}

fn f32_to_u16(s: f32) -> u16 {
    let norm = (s.clamp(-1.0, 1.0) + 1.0) * 0.5;
    (norm * u16::MAX as f32).round() as u16
}

fn i16_to_f32(s: i16) -> f32 {
    s as f32 / 32_768.0
}

fn u16_to_f32(s: u16) -> f32 {
    (s as f32 / 32_768.0) - 1.0
}

fn build_typed_output_stream<F, E>(
    device: &Device,
    config: &StreamConfig,
    format: SampleFormat,
    mut render_f32: F,
    err_fn: E,
) -> Result<Stream>
where
    F: FnMut(&mut [f32]) + Send + 'static,
    E: FnMut(cpal::StreamError) + Send + 'static,
{
    let mut scratch = Vec::<f32>::new();
    let stream = match format {
        SampleFormat::F32 => device.build_output_stream(
            config,
            move |data: &mut [f32], _| render_f32(data),
            err_fn,
            None,
        )?,
        SampleFormat::I16 => device.build_output_stream(
            config,
            move |data: &mut [i16], _| {
                if scratch.len() != data.len() {
                    scratch.resize(data.len(), 0.0);
                }
                render_f32(&mut scratch);
                for (dst, &src) in data.iter_mut().zip(scratch.iter()) {
                    *dst = f32_to_i16(src);
                }
            },
            err_fn,
            None,
        )?,
        SampleFormat::U16 => device.build_output_stream(
            config,
            move |data: &mut [u16], _| {
                if scratch.len() != data.len() {
                    scratch.resize(data.len(), 0.0);
                }
                render_f32(&mut scratch);
                for (dst, &src) in data.iter_mut().zip(scratch.iter()) {
                    *dst = f32_to_u16(src);
                }
            },
            err_fn,
            None,
        )?,
        other => {
            return Err(anyhow!(
                "Format sampel output audio tidak didukung: {:?}",
                other
            ))
        }
    };
    Ok(stream)
}

fn build_typed_input_stream<F, E>(
    device: &Device,
    config: &StreamConfig,
    format: SampleFormat,
    mut push_mono: F,
    channels: usize,
    err_fn: E,
) -> Result<Stream>
where
    F: FnMut(&[f32]) + Send + 'static,
    E: FnMut(cpal::StreamError) + Send + 'static,
{
    let ch = channels.max(1);
    let mut mono_buf = Vec::<f32>::new();

    let stream = match format {
        SampleFormat::F32 => device.build_input_stream(
            config,
            move |data: &[f32], _| {
                let frames = data.len() / ch;
                mono_buf.clear();
                mono_buf.reserve(frames);
                for frame in data.chunks_exact(ch) {
                    let sum: f32 = frame.iter().copied().sum();
                    mono_buf.push(sum / ch as f32);
                }
                push_mono(&mono_buf);
            },
            err_fn,
            None,
        )?,
        SampleFormat::I16 => device.build_input_stream(
            config,
            move |data: &[i16], _| {
                let frames = data.len() / ch;
                mono_buf.clear();
                mono_buf.reserve(frames);
                for frame in data.chunks_exact(ch) {
                    let sum: f32 = frame.iter().map(|&s| i16_to_f32(s)).sum();
                    mono_buf.push(sum / ch as f32);
                }
                push_mono(&mono_buf);
            },
            err_fn,
            None,
        )?,
        SampleFormat::U16 => device.build_input_stream(
            config,
            move |data: &[u16], _| {
                let frames = data.len() / ch;
                mono_buf.clear();
                mono_buf.reserve(frames);
                for frame in data.chunks_exact(ch) {
                    let sum: f32 = frame.iter().map(|&s| u16_to_f32(s)).sum();
                    mono_buf.push(sum / ch as f32);
                }
                push_mono(&mono_buf);
            },
            err_fn,
            None,
        )?,
        other => {
            return Err(anyhow!(
                "Format sampel input audio tidak didukung: {:?}",
                other
            ))
        }
    };
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_audio(frames: usize, l: f32, r: f32) -> DecodedAudio {
        let mut samples = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            samples.push(l);
            samples.push(r);
        }
        DecodedAudio {
            samples: Arc::from(samples),
            sample_rate: 48_000,
            channels: 2,
            duration_secs: frames as f32 / 48_000.0,
        }
    }

    #[test]
    fn mixer_overlap_vs_retrigger_and_volume_controls() {
        let mut mixer = SoundboardMixer::new();
        let audio = dummy_audio(4, 0.25, -0.25);

        // Retrigger (overlap=false) replaces previous instance of the same pad.
        mixer.trigger("pad-a".into(), audio.clone(), 1.0, false);
        mixer.trigger("pad-a".into(), audio.clone(), 1.0, false);
        assert_eq!(mixer.active_voice_count(), 1);

        // Overlap (overlap=true) layers voices up to MAX_VOICES.
        mixer.trigger("pad-b".into(), audio.clone(), 0.5, true);
        mixer.trigger("pad-b".into(), audio.clone(), 0.5, true);
        assert_eq!(mixer.active_voice_count(), 3);

        mixer.set_pad_volume("pad-b", 1.0);
        let (l, r) = mixer.next_stereo_frame();
        // pad-a (0.25) + 2 * pad-b (0.25 * 1.0) = 0.75
        assert!((l - 0.75).abs() < 1e-6);
        assert!((r + 0.75).abs() < 1e-6);

        mixer.stop_pad("pad-b");
        assert_eq!(mixer.active_voice_count(), 1);

        mixer.stop_all();
        assert_eq!(mixer.active_voice_count(), 0);
        assert_eq!(mixer.next_stereo_frame(), (0.0, 0.0));
    }

    #[test]
    fn mix_frame_routes_mic_to_virtual_only_and_never_to_monitor() {
        // High mic input, silent soundboard -> virtual carries mic, monitor stays strictly silent (zero echo).
        let out_mic_only = mix_frame(0.6, 1.0, false, 0.0, 0.0, 1.0, 1.0, false);
        assert!((out_mic_only.virtual_l - 0.6).abs() < 1e-6);
        assert!((out_mic_only.virtual_r - 0.6).abs() < 1e-6);
        assert_eq!(out_mic_only.monitor_l, 0.0);
        assert_eq!(out_mic_only.monitor_r, 0.0);

        // Mic muted + SFX active -> virtual gets SFX only, monitor gets SFX only.
        let out_sfx_only = mix_frame(0.7, 1.0, true, 0.3, -0.2, 1.0, 0.5, false);
        assert!((out_sfx_only.virtual_l - 0.3).abs() < 1e-6);
        assert!((out_sfx_only.virtual_r + 0.2).abs() < 1e-6);
        assert!((out_sfx_only.monitor_l - 0.15).abs() < 1e-6);
        assert!((out_sfx_only.monitor_r + 0.10).abs() < 1e-6);

        // Both active -> virtual mixes mic + SFX, monitor remains independent of mic_sample.
        let a = mix_frame(0.8, 1.0, false, 0.2, 0.4, 0.5, 0.8, false);
        let b = mix_frame(-0.5, 1.5, false, 0.2, 0.4, 0.5, 0.8, false);
        assert!((a.monitor_l - b.monitor_l).abs() < 1e-6);
        assert!((a.monitor_r - b.monitor_r).abs() < 1e-6);
    }

    #[test]
    fn detect_virtual_output_matches_common_virtual_cables() {
        let outputs = vec![
            "Speakers (Realtek High Definition Audio)".to_string(),
            "CABLE Input (VB-Audio Virtual Cable)".to_string(),
        ];
        assert_eq!(
            detect_virtual_output_name(&outputs).as_deref(),
            Some("CABLE Input (VB-Audio Virtual Cable)")
        );

        let no_virtual = vec!["Speakers (Realtek Audio)".to_string()];
        assert!(detect_virtual_output_name(&no_virtual).is_none());
    }

    #[test]
    fn physical_device_detection_skips_virtual_cables() {
        let inputs = vec![
            "Microphone Array (Intel® Smart Sound Technology (Intel® SST))".to_string(),
            "CABLE Output (VB-Audio Virtual Cable)".to_string(),
        ];
        assert_eq!(
            detect_physical_input_name(&inputs, Some("CABLE Output (VB-Audio Virtual Cable)"))
                .as_deref(),
            Some("Microphone Array (Intel® Smart Sound Technology (Intel® SST))")
        );

        let outputs = vec![
            "CABLE Input (VB-Audio Virtual Cable)".to_string(),
            "Speakers (Realtek High Definition Audio(SST))".to_string(),
        ];
        assert_eq!(
            detect_physical_output_name(&outputs, Some("CABLE Input (VB-Audio Virtual Cable)"))
                .as_deref(),
            Some("Speakers (Realtek High Definition Audio(SST))")
        );
    }

    #[test]
    #[ignore]
    fn diagnose_live_host_audio_and_vbcable_loopback() {
        let host = cpal::default_host();
        let inv = AudioEngineHandle::list_devices();
        eprintln!("INVENTORY: {inv:?}");

        let phys_mic = inv
            .inputs
            .iter()
            .find(|n| !n.to_ascii_lowercase().contains("cable"))
            .cloned();
        let vout = inv.detected_virtual_output.clone();
        let mon = inv.default_output.clone();
        eprintln!("TEST DEVICES: mic={phys_mic:?} vout={vout:?} mon={mon:?}");

        eprintln!("[1] find devices...");
        let mic_dev = find_input_device(phys_mic.as_deref()).unwrap();
        let vout_dev = find_output_device(vout.as_deref()).unwrap();
        let mon_dev = find_output_device(mon.as_deref()).unwrap();

        eprintln!("[2] default_output_config(vout)...");
        eprintln!("    vout default = {:?}", vout_dev.default_output_config());
        eprintln!("[3] select_output_config(vout)...");
        eprintln!("    vout select = {:?}", select_output_config(&vout_dev, DEFAULT_SAMPLE_RATE));
        eprintln!("[4] select_input_config(mic)...");
        eprintln!("    mic select = {:?}", select_input_config(&mic_dev, DEFAULT_SAMPLE_RATE));
        eprintln!("[5] select_output_config(mon)...");
        eprintln!("    mon select = {:?}", select_output_config(&mon_dev, DEFAULT_SAMPLE_RATE));

        eprintln!("[6] AudioEngineHandle::start_hybrid...");
        let engine = AudioEngineHandle::new();
        engine.set_gains(1.0, 1.0, 0.0);
        engine.set_mutes(false, true);

        let res = engine.start_hybrid(phys_mic, vout, mon);
        eprintln!("[7] START_HYBRID RESULT: {res:?}");

        if let Ok(rate) = res {
            let cable_in = host.input_devices().ok().and_then(|mut ds| {
                ds.find(|d| {
                    d.name()
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                        .contains("cable output")
                })
            });
            let peak_rx = Arc::new(AtomicU32::new(0));
            let peak_cb = Arc::clone(&peak_rx);
            eprintln!("[8] Opening CABLE Output monitor capture...");
            let _cap = cable_in.and_then(|dev| {
                let cfg = dev.default_input_config().ok()?;
                let sc: StreamConfig = cfg.clone().into();
                let stream = match cfg.sample_format() {
                    SampleFormat::F32 => dev
                        .build_input_stream(
                            &sc,
                            move |data: &[f32], _| {
                                let mut p = f32::from_bits(peak_cb.load(Ordering::Relaxed));
                                for &s in data {
                                    p = p.max(s.abs());
                                }
                                peak_cb.store(p.to_bits(), Ordering::Relaxed);
                            },
                            |e| eprintln!("CAP ERR: {e}"),
                            None,
                        )
                        .ok()?,
                    _ => return None,
                };
                stream.play().ok()?;
                Some(stream)
            });

            eprintln!("[9] Playing 440Hz tone for 400ms...");
            let frames = (rate as usize) * 2 / 5;
            let mut samples = Vec::with_capacity(frames * 2);
            for i in 0..frames {
                let s = (std::f32::consts::TAU * 440.0 * (i as f32 / rate as f32)).sin() * 0.5;
                samples.push(s);
                samples.push(s);
            }
            engine.play_sound(
                "diag-tone".into(),
                DecodedAudio {
                    samples: Arc::from(samples),
                    sample_rate: rate,
                    channels: 2,
                    duration_secs: 0.4,
                },
                1.0,
                false,
            );
            std::thread::sleep(Duration::from_millis(500));
            let tel = engine.telemetry();
            let cap_peak = f32::from_bits(peak_rx.load(Ordering::Relaxed));
            eprintln!("[10] TELEMETRY: {tel:?}");
            eprintln!("[11] CABLE OUTPUT RECEIVED PEAK: {cap_peak:.4}");
        }
        eprintln!("[12] Stopping streams...");
        engine.stop_streams();
        eprintln!("[13] Done!");
    }
}

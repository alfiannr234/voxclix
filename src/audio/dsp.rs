use serde::{Deserialize, Serialize};

/// Real-time microphone effect parameters controlled from the UI and synced lock-free to audio.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MicFxParams {
    pub enabled: bool,
    pub noise_gate_enabled: bool,
    pub noise_gate_threshold_db: f32,
    pub noise_gate_attack_ms: f32,
    pub noise_gate_release_ms: f32,
    pub pitch_shift_enabled: bool,
    pub pitch_semitones: f32,
    pub reverb_enabled: bool,
    pub reverb_mix: f32,
    pub reverb_room_size: f32,
}

impl Default for MicFxParams {
    fn default() -> Self {
        Self {
            enabled: false,
            noise_gate_enabled: true,
            noise_gate_threshold_db: -42.0,
            noise_gate_attack_ms: 5.0,
            noise_gate_release_ms: 120.0,
            pitch_shift_enabled: false,
            pitch_semitones: 0.0,
            reverb_enabled: false,
            reverb_mix: 0.25,
            reverb_room_size: 0.55,
        }
    }
}

impl MicFxParams {
    /// Returns a sanitized copy clamped to safe real-time DSP ranges.
    pub fn clamped(mut self) -> Self {
        self.noise_gate_threshold_db = self.noise_gate_threshold_db.clamp(-80.0, -5.0);
        self.noise_gate_attack_ms = self.noise_gate_attack_ms.clamp(0.5, 100.0);
        self.noise_gate_release_ms = self.noise_gate_release_ms.clamp(10.0, 1000.0);
        self.pitch_semitones = self.pitch_semitones.clamp(-12.0, 12.0);
        self.reverb_mix = self.reverb_mix.clamp(0.0, 0.85);
        self.reverb_room_size = self.reverb_room_size.clamp(0.1, 0.95);
        self
    }
}

struct NoiseGate {
    sample_rate: f32,
    envelope: f32,
    gain: f32,
}

impl NoiseGate {
    fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(8_000) as f32,
            envelope: 0.0,
            gain: 0.0,
        }
    }

    fn process(&mut self, input: f32, threshold_db: f32, attack_ms: f32, release_ms: f32) -> f32 {
        let abs_in = input.abs();
        let env_attack = (-1.0 / (self.sample_rate * 0.002)).exp();
        let env_release = (-1.0 / (self.sample_rate * 0.050)).exp();
        let env_coeff = if abs_in > self.envelope {
            env_attack
        } else {
            env_release
        };
        self.envelope = env_coeff * self.envelope + (1.0 - env_coeff) * abs_in;

        let threshold_lin = 10.0f32.powf(threshold_db.clamp(-80.0, -5.0) / 20.0);
        let target_gain = if self.envelope >= threshold_lin {
            1.0
        } else {
            0.0
        };

        let attack_sec = (attack_ms.max(0.5)) * 0.001;
        let release_sec = (release_ms.max(10.0)) * 0.001;
        let gain_coeff = if target_gain > self.gain {
            (-1.0 / (self.sample_rate * attack_sec)).exp()
        } else {
            (-1.0 / (self.sample_rate * release_sec)).exp()
        };
        self.gain = gain_coeff * self.gain + (1.0 - gain_coeff) * target_gain;

        input * self.gain
    }
}

struct PitchShifter {
    buffer: Vec<f32>,
    write_pos: usize,
    phase: f32,
    window: f32,
}

impl PitchShifter {
    const BUFFER_LEN: usize = 4096;
    const WINDOW_LEN: f32 = 1024.0;

    fn new() -> Self {
        Self {
            buffer: vec![0.0; Self::BUFFER_LEN],
            write_pos: 0,
            phase: 0.0,
            window: Self::WINDOW_LEN,
        }
    }

    fn read_linear(&self, delay_samples: f32) -> f32 {
        let len = Self::BUFFER_LEN as f32;
        let read_idx = (self.write_pos as f32 - delay_samples).rem_euclid(len);
        let i0 = read_idx.floor() as usize % Self::BUFFER_LEN;
        let i1 = (i0 + 1) % Self::BUFFER_LEN;
        let frac = read_idx - read_idx.floor();
        self.buffer[i0] * (1.0 - frac) + self.buffer[i1] * frac
    }

    fn process(&mut self, input: f32, semitones: f32) -> f32 {
        self.buffer[self.write_pos] = input;

        if semitones.abs() < 0.05 {
            self.write_pos = (self.write_pos + 1) % Self::BUFFER_LEN;
            return input;
        }

        let ratio = 2.0f32.powf(semitones.clamp(-12.0, 12.0) / 12.0);
        // Two 180-degree offset delay taps with triangular crossfade keep grain seams click-free.
        let phase_step = (1.0 - ratio) / self.window;
        self.phase = (self.phase + phase_step).rem_euclid(1.0);
        let phase_b = (self.phase + 0.5).rem_euclid(1.0);

        let delay_a = 8.0 + self.phase * self.window;
        let delay_b = 8.0 + phase_b * self.window;

        let weight_a = 1.0 - (2.0 * self.phase - 1.0).abs();
        let weight_b = 1.0 - (2.0 * phase_b - 1.0).abs();

        let sample_a = self.read_linear(delay_a);
        let sample_b = self.read_linear(delay_b);

        self.write_pos = (self.write_pos + 1) % Self::BUFFER_LEN;
        sample_a * weight_a + sample_b * weight_b
    }
}

struct CombFilter {
    buffer: Vec<f32>,
    idx: usize,
    filter_store: f32,
}

impl CombFilter {
    fn new(len: usize) -> Self {
        Self {
            buffer: vec![0.0; len.max(16)],
            idx: 0,
            filter_store: 0.0,
        }
    }

    fn process(&mut self, input: f32, feedback: f32, damp: f32) -> f32 {
        let output = self.buffer[self.idx];
        self.filter_store = output * (1.0 - damp) + self.filter_store * damp;
        self.buffer[self.idx] = input + self.filter_store * feedback;
        self.idx = (self.idx + 1) % self.buffer.len();
        output
    }
}

struct AllpassFilter {
    buffer: Vec<f32>,
    idx: usize,
}

impl AllpassFilter {
    fn new(len: usize) -> Self {
        Self {
            buffer: vec![0.0; len.max(16)],
            idx: 0,
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let buffered = self.buffer[self.idx];
        let output = -input + buffered;
        self.buffer[self.idx] = input + buffered * 0.5;
        self.idx = (self.idx + 1) % self.buffer.len();
        output
    }
}

struct SchroederReverb {
    combs: [CombFilter; 4],
    allpasses: [AllpassFilter; 2],
}

impl SchroederReverb {
    fn new(sample_rate: u32) -> Self {
        let scale = (sample_rate.max(8_000) as f32) / 44_100.0;
        let scaled = |len: usize| ((len as f32) * scale).round() as usize;

        Self {
            combs: [
                CombFilter::new(scaled(1116)),
                CombFilter::new(scaled(1188)),
                CombFilter::new(scaled(1277)),
                CombFilter::new(scaled(1356)),
            ],
            allpasses: [
                AllpassFilter::new(scaled(556)),
                AllpassFilter::new(scaled(441)),
            ],
        }
    }

    fn process(&mut self, input: f32, mix: f32, room_size: f32) -> f32 {
        let feedback = 0.28 + room_size.clamp(0.1, 0.95) * 0.60;
        let damp = 0.25;
        let scaled_in = input * 0.18;

        let mut wet = 0.0f32;
        for comb in &mut self.combs {
            wet += comb.process(scaled_in, feedback, damp);
        }
        for allpass in &mut self.allpasses {
            wet = allpass.process(wet);
        }

        let wet_mix = mix.clamp(0.0, 0.85);
        input * (1.0 - wet_mix) + wet * wet_mix
    }
}

/// Zero-allocation-in-callback microphone DSP processing chain.
pub struct MicDspChain {
    gate: NoiseGate,
    pitch: PitchShifter,
    reverb: SchroederReverb,
}

impl MicDspChain {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            gate: NoiseGate::new(sample_rate),
            pitch: PitchShifter::new(),
            reverb: SchroederReverb::new(sample_rate),
        }
    }

    /// Processes a single microphone sample using pre-allocated delay lines.
    pub fn process_sample(&mut self, input: f32, params: &MicFxParams) -> f32 {
        if !input.is_finite() {
            return 0.0;
        }
        if !params.enabled {
            return input;
        }

        let mut sig = input;
        if params.noise_gate_enabled {
            sig = self.gate.process(
                sig,
                params.noise_gate_threshold_db,
                params.noise_gate_attack_ms,
                params.noise_gate_release_ms,
            );
        }
        if params.pitch_shift_enabled {
            sig = self.pitch.process(sig, params.pitch_semitones);
        }
        if params.reverb_enabled && params.reverb_mix > 0.001 {
            sig = self
                .reverb
                .process(sig, params.reverb_mix, params.reverb_room_size);
        }

        if sig.is_finite() {
            sig
        } else {
            0.0
        }
    }
}

/// Smoothly limits summed audio peaks above 0.9 to prevent harsh digital clipping.
pub fn soft_clip(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    let abs = x.abs();
    if abs <= 0.9 {
        x
    } else {
        x.signum() * (0.9 + 0.1 * ((abs - 0.9) * 10.0).tanh())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn noise_gate_attenuates_quiet_signal_and_passes_loud_signal() {
        let sr = 48_000;
        let mut chain = MicDspChain::new(sr);
        let params = MicFxParams {
            enabled: true,
            noise_gate_enabled: true,
            noise_gate_threshold_db: -30.0, // ~0.0316 linear
            noise_gate_attack_ms: 1.0,
            noise_gate_release_ms: 20.0,
            pitch_shift_enabled: false,
            reverb_enabled: false,
            ..Default::default()
        };

        // Feed quiet signal (-60 dB, 0.001 amplitude) so gate closes.
        let mut quiet_tail_peak = 0.0f32;
        for i in 0..9_600 {
            let s = (TAU * 220.0 * (i as f32 / sr as f32)).sin() * 0.001;
            let out = chain.process_sample(s, &params);
            if i > 7_200 {
                quiet_tail_peak = quiet_tail_peak.max(out.abs());
            }
        }
        assert!(
            quiet_tail_peak < 0.0001,
            "expected gated quiet peak < 0.0001, got {quiet_tail_peak}"
        );

        // Feed loud signal (-6 dB, 0.5 amplitude) so gate opens smoothly.
        let mut loud_tail_peak = 0.0f32;
        for i in 0..4_800 {
            let s = (TAU * 440.0 * (i as f32 / sr as f32)).sin() * 0.5;
            let out = chain.process_sample(s, &params);
            if i > 2_400 {
                loud_tail_peak = loud_tail_peak.max(out.abs());
            }
        }
        assert!(
            loud_tail_peak > 0.45,
            "expected open gate peak > 0.45, got {loud_tail_peak}"
        );
    }

    #[test]
    fn pitch_shifter_produces_finite_bounded_output() {
        let sr = 48_000;
        for semitones in [-5.0, 5.0] {
            let mut chain = MicDspChain::new(sr);
            let params = MicFxParams {
                enabled: true,
                noise_gate_enabled: false,
                pitch_shift_enabled: true,
                pitch_semitones: semitones,
                reverb_enabled: false,
                ..Default::default()
            };

            let mut max_abs = 0.0f32;
            for i in 0..9_600 {
                let s = (TAU * 330.0 * (i as f32 / sr as f32)).sin() * 0.4;
                let out = chain.process_sample(s, &params);
                assert!(out.is_finite());
                max_abs = max_abs.max(out.abs());
            }
            assert!(max_abs > 0.1 && max_abs <= 0.6);
        }
    }

    #[test]
    fn reverb_produces_decaying_tail_after_impulse() {
        let sr = 48_000;
        let mut chain = MicDspChain::new(sr);
        let params = MicFxParams {
            enabled: true,
            noise_gate_enabled: false,
            pitch_shift_enabled: false,
            reverb_enabled: true,
            reverb_mix: 0.6,
            reverb_room_size: 0.75,
            ..Default::default()
        };

        let _ = chain.process_sample(0.9, &params);
        let mut tail_energy = 0.0f32;
        for _ in 0..8_000 {
            let out = chain.process_sample(0.0, &params);
            assert!(out.is_finite());
            tail_energy += out.abs();
        }
        assert!(
            tail_energy > 0.2,
            "expected audible reverb tail energy, got {tail_energy}"
        );
    }

    #[test]
    fn soft_clip_is_transparent_below_09_and_bounded_above() {
        assert!((soft_clip(0.5) - 0.5).abs() < 1e-6);
        assert!((soft_clip(-0.9) - (-0.9)).abs() < 1e-6);
        assert!(soft_clip(2.5) <= 1.0 && soft_clip(2.5) > 0.9);
        assert!(soft_clip(-4.0) >= -1.0 && soft_clip(-4.0) < -0.9);
        assert_eq!(soft_clip(f32::NAN), 0.0);
    }
}

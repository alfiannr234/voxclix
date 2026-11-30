use std::f32::consts::TAU;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

/// Supported audio container/codec file extensions for the soundboard.
pub const SUPPORTED_EXTENSIONS: &[&str] = &["wav", "mp3", "flac", "ogg"];

/// Decoded audio asset normalized to interleaved stereo `f32` at the engine sample rate.
#[derive(Clone, Debug)]
pub struct DecodedAudio {
    pub samples: Arc<[f32]>,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_secs: f32,
}

impl DecodedAudio {
    /// Returns the total number of stereo frames.
    pub fn frame_count(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.samples.len() / self.channels as usize
        }
    }
}

/// Checks whether a file path has one of the supported audio extensions.
pub fn is_supported_audio_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            let lower = ext.to_ascii_lowercase();
            SUPPORTED_EXTENSIONS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

/// Decodes a WAV, MP3, FLAC, or OGG file into interleaved stereo `f32` at `target_sample_rate`.
pub fn decode_audio_file(path: &Path, target_sample_rate: u32) -> Result<DecodedAudio> {
    if target_sample_rate == 0 {
        bail!("Target sample rate must be greater than zero");
    }

    let file = File::open(path)
        .with_context(|| format!("Failed to open audio file: {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(&ext.to_ascii_lowercase());
    }

    let format_opts = FormatOptions {
        enable_gapless: true,
        ..Default::default()
    };
    let metadata_opts = MetadataOptions::default();

    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &format_opts, &metadata_opts)
        .with_context(|| format!("Unsupported or invalid audio format: {}", path.display()))?;

    let mut format = probed.format;

    let (track_id, codec_params) = {
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .or_else(|| format.default_track())
            .ok_or_else(|| anyhow!("No decodable audio track in {}", path.display()))?;
        (track.id, track.codec_params.clone())
    };

    let mut decoder = symphonia::default::get_codecs()
        .make(&codec_params, &DecoderOptions::default())
        .with_context(|| format!("Failed to initialize audio decoder for {}", path.display()))?;

    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let mut stereo_samples: Vec<f32> = Vec::new();
    let mut detected_sample_rate = codec_params.sample_rate;

    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("Error reading audio packets from {}", path.display())
                });
            }
        };

        if packet.track_id() != track_id {
            continue;
        }

        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = *decoded.spec();
                detected_sample_rate = Some(spec.rate);
                let src_channels = spec.channels.count();
                if src_channels == 0 {
                    continue;
                }

                let needed = decoded.frames() * src_channels;
                let needs_realloc = sample_buf
                    .as_ref()
                    .map_or(true, |buf| buf.capacity() < needed);
                if needs_realloc {
                    sample_buf = Some(SampleBuffer::<f32>::new(decoded.capacity() as u64, spec));
                }

                if let Some(buf) = sample_buf.as_mut() {
                    buf.copy_interleaved_ref(decoded);
                    append_normalized_stereo(buf.samples(), src_channels, &mut stereo_samples);
                }
            }
            Err(SymphoniaError::DecodeError(_)) => {
                // Skip corrupted packet frames gracefully instead of aborting the whole track.
                continue;
            }
            Err(SymphoniaError::ResetRequired) => {
                decoder.reset();
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("Failed while decoding audio frames from {}", path.display())
                });
            }
        }
    }

    if stereo_samples.is_empty() {
        bail!("Decoded audio contains zero samples: {}", path.display());
    }

    let source_rate = detected_sample_rate.unwrap_or(target_sample_rate);
    let final_samples = if source_rate != target_sample_rate {
        resample_stereo(&stereo_samples, source_rate, target_sample_rate)
    } else {
        stereo_samples
    };

    if final_samples.is_empty() {
        bail!("Resampled audio contains zero samples: {}", path.display());
    }

    let total_frames = final_samples.len() / 2;
    let duration_secs = total_frames as f32 / target_sample_rate as f32;

    Ok(DecodedAudio {
        samples: Arc::from(final_samples),
        sample_rate: target_sample_rate,
        channels: 2,
        duration_secs,
    })
}

fn append_normalized_stereo(interleaved: &[f32], src_channels: usize, out: &mut Vec<f32>) {
    match src_channels {
        0 => {}
        1 => {
            out.reserve(interleaved.len() * 2);
            for &s in interleaved {
                out.push(s);
                out.push(s);
            }
        }
        2 => {
            out.extend_from_slice(interleaved);
        }
        n => {
            let frames = interleaved.len() / n;
            out.reserve(frames * 2);
            for frame in interleaved.chunks_exact(n) {
                // Fold multichannel beds into stereo using first L/R plus scaled center/surround energy.
                let mut left = frame[0];
                let mut right = frame[1];
                if n >= 3 {
                    let center = frame[2] * 0.707;
                    left += center;
                    right += center;
                }
                for (idx, &sample) in frame.iter().enumerate().skip(3) {
                    if idx % 2 == 0 {
                        left += sample * 0.5;
                    } else {
                        right += sample * 0.5;
                    }
                }
                out.push(left.clamp(-1.0, 1.0));
                out.push(right.clamp(-1.0, 1.0));
            }
        }
    }
}

/// Linearly resamples interleaved stereo `f32` audio from `src_rate` to `dst_rate`.
pub fn resample_stereo(input: &[f32], src_rate: u32, dst_rate: u32) -> Vec<f32> {
    if input.len() < 2 || src_rate == 0 || dst_rate == 0 {
        return Vec::new();
    }
    if src_rate == dst_rate {
        return input.to_vec();
    }

    let src_frames = input.len() / 2;
    if src_frames == 0 {
        return Vec::new();
    }
    if src_frames == 1 {
        let dst_frames = ((dst_rate as f64 / src_rate as f64).ceil() as usize).max(1);
        let mut out = Vec::with_capacity(dst_frames * 2);
        for _ in 0..dst_frames {
            out.push(input[0]);
            out.push(input[1]);
        }
        return out;
    }

    let ratio = src_rate as f64 / dst_rate as f64;
    let dst_frames = (((src_frames as f64) * (dst_rate as f64)) / (src_rate as f64)).round() as usize;
    let dst_frames = dst_frames.max(1);
    let mut out = Vec::with_capacity(dst_frames * 2);

    for out_idx in 0..dst_frames {
        let src_pos = (out_idx as f64) * ratio;
        let idx0 = (src_pos.floor() as usize).min(src_frames - 1);
        let idx1 = (idx0 + 1).min(src_frames - 1);
        let frac = (src_pos - idx0 as f64) as f32;

        let l0 = input[idx0 * 2];
        let r0 = input[idx0 * 2 + 1];
        let l1 = input[idx1 * 2];
        let r1 = input[idx1 * 2 + 1];

        out.push(l0 + (l1 - l0) * frac);
        out.push(r0 + (r1 - r0) * frac);
    }

    out
}

/// Writes interleaved stereo `f32` samples as a standard 16-bit PCM RIFF/WAVE file.
pub fn write_pcm16_wav(path: &Path, stereo_samples: &[f32], sample_rate: u32) -> Result<()> {
    if sample_rate == 0 {
        bail!("Sample rate must be non-zero");
    }
    if stereo_samples.len() % 2 != 0 {
        bail!("Stereo sample slice length must be even");
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create output directory: {}", parent.display())
            })?;
        }
    }

    let file = File::create(path)
        .with_context(|| format!("Failed to create WAV file: {}", path.display()))?;
    let mut writer = BufWriter::new(file);

    let channels: u16 = 2;
    let bits_per_sample: u16 = 16;
    let byte_rate: u32 = sample_rate * channels as u32 * (bits_per_sample as u32 / 8);
    let block_align: u16 = channels * (bits_per_sample / 8);
    let data_bytes: u32 = (stereo_samples.len() * 2)
        .try_into()
        .context("WAV data exceeds 4 GiB RIFF limit")?;
    let riff_size: u32 = 36u32
        .checked_add(data_bytes)
        .context("WAV RIFF chunk exceeds 4 GiB limit")?;

    writer.write_all(b"RIFF")?;
    writer.write_all(&riff_size.to_le_bytes())?;
    writer.write_all(b"WAVE")?;

    writer.write_all(b"fmt ")?;
    writer.write_all(&16u32.to_le_bytes())?;
    writer.write_all(&1u16.to_le_bytes())?; // PCM
    writer.write_all(&channels.to_le_bytes())?;
    writer.write_all(&sample_rate.to_le_bytes())?;
    writer.write_all(&byte_rate.to_le_bytes())?;
    writer.write_all(&block_align.to_le_bytes())?;
    writer.write_all(&bits_per_sample.to_le_bytes())?;

    writer.write_all(b"data")?;
    writer.write_all(&data_bytes.to_le_bytes())?;

    for &sample in stereo_samples {
        let clamped = sample.clamp(-1.0, 1.0);
        let pcm = (clamped * i16::MAX as f32).round() as i16;
        writer.write_all(&pcm.to_le_bytes())?;
    }

    writer.flush()?;
    Ok(())
}

/// Ensures the default synthesized `.wav` sound effects exist in `dir` and returns their paths.
pub fn generate_bundled_sounds(dir: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(dir)
        .with_context(|| format!("Failed to create sounds directory: {}", dir.display()))?;

    let sample_rate = 48_000u32;
    let specs: [(&str, fn(u32) -> Vec<f32>); 4] = [
        ("ding.wav", synth_ding),
        ("chime.wav", synth_chime),
        ("rimshot.wav", synth_rimshot),
        ("alert.wav", synth_alert),
    ];

    let mut paths = Vec::with_capacity(specs.len());
    for (filename, synth_fn) in specs {
        let path = dir.join(filename);
        if !path.exists() {
            let samples = synth_fn(sample_rate);
            write_pcm16_wav(&path, &samples, sample_rate)?;
        }
        paths.push(path);
    }
    Ok(paths)
}

fn fade_envelope(t: f32, duration: f32, attack: f32, release: f32) -> f32 {
    let attack_gain = if attack > 0.0 && t < attack {
        t / attack
    } else {
        1.0
    };
    let remaining = duration - t;
    let release_gain = if release > 0.0 && remaining < release {
        (remaining / release).max(0.0)
    } else {
        1.0
    };
    attack_gain * release_gain
}

fn synth_ding(sample_rate: u32) -> Vec<f32> {
    let duration = 0.70f32;
    let frames = (sample_rate as f32 * duration) as usize;
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f32 / sample_rate as f32;
        let env = (-t * 6.2).exp() * fade_envelope(t, duration, 0.004, 0.06);
        let fundamental = (TAU * 880.0 * t).sin();
        let overtone1 = (TAU * 1760.0 * t).sin() * 0.35 * (-t * 3.0).exp();
        let overtone2 = (TAU * 2640.0 * t).sin() * 0.16 * (-t * 5.0).exp();
        let mono = (fundamental + overtone1 + overtone2) * env * 0.42;
        let pan_offset = (TAU * 3.5 * t).sin() * 0.06;
        out.push(mono * (1.0 - pan_offset));
        out.push(mono * (1.0 + pan_offset));
    }
    out
}

fn synth_chime(sample_rate: u32) -> Vec<f32> {
    let duration = 0.80f32;
    let frames = (sample_rate as f32 * duration) as usize;
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f32 / sample_rate as f32;
        let note1_env = (-t * 7.5).exp() * fade_envelope(t, 0.45, 0.006, 0.05);
        let note1 = ((TAU * 523.25 * t).sin() + 0.25 * (TAU * 1046.5 * t).sin()) * note1_env;

        let note2 = if t >= 0.18 {
            let t2 = t - 0.18;
            let note2_env = (-t2 * 5.2).exp() * fade_envelope(t2, duration - 0.18, 0.006, 0.08);
            ((TAU * 783.99 * t2).sin() + 0.22 * (TAU * 1567.98 * t2).sin()) * note2_env
        } else {
            0.0
        };

        let left = (note1 * 0.44 + note2 * 0.36).clamp(-0.95, 0.95);
        let right = (note1 * 0.36 + note2 * 0.44).clamp(-0.95, 0.95);
        out.push(left);
        out.push(right);
    }
    out
}

fn synth_rimshot(sample_rate: u32) -> Vec<f32> {
    let duration = 0.65f32;
    let frames = (sample_rate as f32 * duration) as usize;
    let mut out = Vec::with_capacity(frames * 2);
    let mut lfsr = 0x9E37_79B9u32;

    for i in 0..frames {
        let t = i as f32 / sample_rate as f32;

        // Xorshift PRNG for crisp snare/cymbal burst without heap allocation.
        lfsr ^= lfsr << 13;
        lfsr ^= lfsr >> 17;
        lfsr ^= lfsr << 5;
        let white = ((lfsr as f32 / u32::MAX as f32) * 2.0) - 1.0;

        // Beat 1: tight tom hit at t=0.0
        let hit1 = if t < 0.12 {
            let freq = 185.0 * (-t * 14.0).exp() + 75.0;
            (TAU * freq * t).sin() * (-t * 28.0).exp() * 0.7
        } else {
            0.0
        };

        // Beat 2: rim click at t=0.14
        let hit2 = if (0.14..0.28).contains(&t) {
            let dt = t - 0.14;
            let freq = 240.0 * (-dt * 12.0).exp() + 95.0;
            let body = (TAU * freq * dt).sin() * (-dt * 26.0).exp() * 0.65;
            let snap = (TAU * 1320.0 * dt).sin() * (-dt * 70.0).exp() * 0.35;
            body + snap
        } else {
            0.0
        };

        // Beat 3: bright crash noise burst at t=0.30
        let splash = if t >= 0.30 {
            let dt = t - 0.30;
            let env = (-dt * 10.5).exp() * fade_envelope(dt, duration - 0.30, 0.002, 0.06);
            let ring = (TAU * 3100.0 * dt).sin() * 0.25 + (TAU * 4650.0 * dt).sin() * 0.2;
            (white * 0.65 + ring) * env * 0.45
        } else {
            0.0
        };

        let mix = (hit1 + hit2 + splash).clamp(-0.95, 0.95);
        out.push(mix);
        out.push(mix);
    }
    out
}

fn synth_alert(sample_rate: u32) -> Vec<f32> {
    let duration = 0.55f32;
    let frames = (sample_rate as f32 * duration) as usize;
    let mut out = Vec::with_capacity(frames * 2);

    for i in 0..frames {
        let t = i as f32 / sample_rate as f32;
        let pulse1 = if t < 0.18 {
            fade_envelope(t, 0.18, 0.005, 0.025)
        } else {
            0.0
        };
        let pulse2 = if (0.24..0.48).contains(&t) {
            fade_envelope(t - 0.24, 0.24, 0.005, 0.04)
        } else {
            0.0
        };

        let env = (pulse1 + pulse2).min(1.0);
        let tone = (TAU * 660.0 * t).sin() * 0.75 + (TAU * 990.0 * t).sin() * 0.25;
        let s = tone * env * 0.40;
        out.push(s);
        out.push(s);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn write_and_decode_stereo_wav_roundtrip() {
        let dir = tempdir().unwrap();
        let wav_path = dir.path().join("tone.wav");
        let sample_rate = 48_000;
        let frames = 4_800; // 0.1s
        let mut samples = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / sample_rate as f32;
            let val = (TAU * 440.0 * t).sin() * 0.5;
            samples.push(val);
            samples.push(-val);
        }

        write_pcm16_wav(&wav_path, &samples, sample_rate).unwrap();
        let decoded = decode_audio_file(&wav_path, sample_rate).unwrap();

        assert_eq!(decoded.sample_rate, sample_rate);
        assert_eq!(decoded.channels, 2);
        assert_eq!(decoded.frame_count(), frames);
        assert!((decoded.duration_secs - 0.1).abs() < 0.001);

        // Verify left and right inversion persisted within PCM16 quantization tolerance.
        let peak = decoded.samples.iter().copied().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!((peak - 0.5).abs() < 0.01);
        assert!((decoded.samples[200] + decoded.samples[201]).abs() < 0.002);
    }

    #[test]
    fn resample_44100_to_48000_preserves_duration() {
        let dir = tempdir().unwrap();
        let wav_path = dir.path().join("src_44k.wav");
        let src_rate = 44_100u32;
        let frames = 4_410usize; // 0.1s
        let mut samples = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 / src_rate as f32;
            let s = (TAU * 500.0 * t).sin() * 0.4;
            samples.push(s);
            samples.push(s);
        }

        write_pcm16_wav(&wav_path, &samples, src_rate).unwrap();
        let decoded = decode_audio_file(&wav_path, 48_000).unwrap();

        assert_eq!(decoded.sample_rate, 48_000);
        assert_eq!(decoded.channels, 2);
        assert!((decoded.frame_count() as isize - 4_800).abs() <= 2);
        assert!((decoded.duration_secs - 0.1).abs() < 0.002);
    }

    #[test]
    fn generate_bundled_sounds_creates_valid_playable_wavs() {
        let dir = tempdir().unwrap();
        let created = generate_bundled_sounds(dir.path()).unwrap();
        assert_eq!(created.len(), 4);

        for path in created {
            assert!(path.exists());
            let decoded = decode_audio_file(&path, 48_000).unwrap();
            assert_eq!(decoded.sample_rate, 48_000);
            assert!(decoded.duration_secs > 0.4);
            let peak = decoded.samples.iter().copied().fold(0.0f32, |a, b| a.max(b.abs()));
            assert!(peak > 0.05 && peak <= 1.0);
        }
    }

    #[test]
    fn decode_missing_or_invalid_file_returns_error() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("missing.wav");
        assert!(decode_audio_file(&missing, 48_000).is_err());

        let invalid = dir.path().join("bad.mp3");
        fs::write(&invalid, b"not an mp3 payload").unwrap();
        assert!(decode_audio_file(&invalid, 48_000).is_err());
    }
}

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::audio::dsp::MicFxParams;
use crate::profile::{default_profile_from_dir, SoundboardProfile};

/// Persisted user application settings, audio routing choices, and soundboard profiles.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub physical_mic_name: Option<String>,
    pub virtual_output_name: Option<String>,
    pub monitor_output_name: Option<String>,
    pub virtual_mic_endpoint_id: Option<String>,
    pub auto_switch_default_mic: bool,
    pub mic_volume: f32,
    pub sfx_volume: f32,
    pub monitor_volume: f32,
    pub mic_muted: bool,
    pub monitor_muted: bool,
    pub mic_fx: MicFxParams,
    pub dark_mode: bool,
    pub sidebar_collapsed: bool,
    pub active_profile_index: usize,
    pub profiles: Vec<SoundboardProfile>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            physical_mic_name: None,
            virtual_output_name: None,
            monitor_output_name: None,
            virtual_mic_endpoint_id: None,
            auto_switch_default_mic: true,
            mic_volume: 1.0,
            sfx_volume: 0.85,
            monitor_volume: 0.75,
            mic_muted: false,
            monitor_muted: false,
            mic_fx: MicFxParams::default(),
            dark_mode: true,
            sidebar_collapsed: false,
            active_profile_index: 0,
            profiles: vec![default_profile_from_dir(Path::new("assets/sounds"))],
        }
    }
}

/// Crash-recovery record written whenever VoxClix changes the OS default recording endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryState {
    pub original_endpoint_id: String,
    pub original_endpoint_name: String,
    pub switched_to_endpoint_id: String,
    pub switched_to_endpoint_name: String,
    pub saved_at_unix: u64,
}

impl RecoveryState {
    pub fn new(
        original_endpoint_id: String,
        original_endpoint_name: String,
        switched_to_endpoint_id: String,
        switched_to_endpoint_name: String,
    ) -> Self {
        let saved_at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self {
            original_endpoint_id,
            original_endpoint_name,
            switched_to_endpoint_id,
            switched_to_endpoint_name,
            saved_at_unix,
        }
    }
}

/// Disk persistence manager for `config.json` and `recovery.json`.
#[derive(Clone, Debug)]
pub struct ConfigStore {
    base_dir: PathBuf,
}

impl ConfigStore {
    /// Creates a store rooted in the OS standard user configuration directory.
    pub fn new() -> Result<Self> {
        let proj = ProjectDirs::from("io", "voxclix", "VoxClix")
            .context("Gagal menentukan direktori konfigurasi sistem")?;
        let base_dir = proj.config_dir().to_path_buf();
        fs::create_dir_all(&base_dir).with_context(|| {
            format!(
                "Gagal membuat direktori konfigurasi: {}",
                base_dir.display()
            )
        })?;
        Ok(Self { base_dir })
    }

    /// Creates a store pointing at an explicit directory (primarily for isolated tests).
    pub fn with_dir(dir: impl AsRef<Path>) -> Result<Self> {
        let base_dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&base_dir)?;
        Ok(Self { base_dir })
    }

    pub fn config_path(&self) -> PathBuf {
        self.base_dir.join("config.json")
    }

    pub fn recovery_path(&self) -> PathBuf {
        self.base_dir.join("recovery.json")
    }

    pub fn load_config(&self, sounds_dir: &Path) -> AppConfig {
        let path = self.config_path();
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<AppConfig>(&raw) {
                cfg.profiles = cfg
                    .profiles
                    .into_iter()
                    .filter_map(|p| p.sanitized().ok())
                    .collect();
                if cfg.profiles.is_empty() {
                    cfg.profiles.push(default_profile_from_dir(sounds_dir));
                }
                if cfg.active_profile_index >= cfg.profiles.len() {
                    cfg.active_profile_index = 0;
                }
                cfg.mic_volume = cfg.mic_volume.clamp(0.0, 2.0);
                cfg.sfx_volume = cfg.sfx_volume.clamp(0.0, 2.0);
                cfg.monitor_volume = cfg.monitor_volume.clamp(0.0, 2.0);
                cfg.mic_fx = cfg.mic_fx.clamped();
                return cfg;
            }
        }
        AppConfig {
            profiles: vec![default_profile_from_dir(sounds_dir)],
            ..Default::default()
        }
    }

    pub fn save_config(&self, config: &AppConfig) -> Result<()> {
        let json = serde_json::to_string_pretty(config)
            .context("Gagal menyerialisasi konfigurasi VoxClix")?;
        write_atomic(&self.config_path(), json.as_bytes())
    }

    pub fn save_recovery(&self, state: &RecoveryState) -> Result<()> {
        let json = serde_json::to_string_pretty(state)
            .context("Gagal menyerialisasi status pemulihan mikrofon")?;
        write_atomic(&self.recovery_path(), json.as_bytes())
    }

    pub fn load_recovery(&self) -> Option<RecoveryState> {
        let raw = fs::read_to_string(self.recovery_path()).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn clear_recovery(&self) -> Result<()> {
        let path = self.recovery_path();
        if path.exists() {
            fs::remove_file(&path).with_context(|| {
                format!("Gagal menghapus file pemulihan: {}", path.display())
            })?;
        }
        Ok(())
    }
}

/// Returns the writable OS user data directory for bundled & starter soundboard WAV files.
pub fn default_sounds_dir() -> PathBuf {
    if let Some(proj) = ProjectDirs::from("io", "voxclix", "VoxClix") {
        return proj.data_local_dir().join("sounds");
    }
    PathBuf::from("assets").join("sounds")
}

/// Ensures bundled starter WAV assets exist inside `sounds_dir` (a writable user data folder).
/// Seeds from `<exe_dir>/assets/sounds` when installed, then generates any missing starter WAVs.
pub fn ensure_writable_bundled_sounds(sounds_dir: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(sounds_dir).with_context(|| {
        format!(
            "Gagal membuat direktori suara bawaan: {}",
            sounds_dir.display()
        )
    })?;

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            let bundled = exe_dir.join("assets").join("sounds");
            if bundled.is_dir() && bundled != sounds_dir {
                if let Ok(entries) = fs::read_dir(&bundled) {
                    for entry in entries.flatten() {
                        let src = entry.path();
                        if src.is_file() {
                            if let Some(name) = src.file_name() {
                                let dst = sounds_dir.join(name);
                                if !dst.exists() {
                                    let _ = fs::copy(&src, &dst);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    crate::audio::decoder::generate_bundled_sounds(sounds_dir)
}

/// Resolves a pad's saved audio path whether VoxClix is launched from a workspace,
/// portable folder, or installed Windows Start Menu / Desktop shortcut.
pub fn resolve_sound_file_path(raw: &str, sounds_dir: &Path) -> PathBuf {
    let candidate = PathBuf::from(raw);
    if candidate.is_file() {
        return candidate;
    }

    let normalized = raw.replace('\\', "/");
    let rel = Path::new(&normalized);
    if rel.is_relative() {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                let next_to_exe = exe_dir.join(rel);
                if next_to_exe.is_file() {
                    return next_to_exe;
                }
            }
        }
        if let Some(file_name) = rel.file_name() {
            let in_user_sounds = sounds_dir.join(file_name);
            if in_user_sounds.is_file() {
                return in_user_sounds;
            }
            if let Ok(exe) = std::env::current_exe() {
                if let Some(exe_dir) = exe.parent() {
                    let in_exe_sounds = exe_dir.join("assets").join("sounds").join(file_name);
                    if in_exe_sounds.is_file() {
                        return in_exe_sounds;
                    }
                }
            }
        }
    }

    candidate
}

fn write_atomic(target: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension("json.tmp");
    fs::write(&tmp, bytes)
        .with_context(|| format!("Gagal menulis file sementara: {}", tmp.display()))?;

    match fs::rename(&tmp, target) {
        Ok(()) => Ok(()),
        Err(_) => {
            // On Windows, fs::rename may fail if target already exists; remove then rename.
            if target.exists() {
                fs::remove_file(target)?;
            }
            fs::rename(&tmp, target)
                .with_context(|| format!("Gagal mengganti file konfigurasi: {}", target.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn config_and_recovery_atomic_roundtrip() {
        let dir = tempdir().unwrap();
        let store = ConfigStore::with_dir(dir.path()).unwrap();
        let sounds_dir = dir.path().join("sounds");

        let mut cfg = store.load_config(&sounds_dir);
        cfg.dark_mode = false;
        cfg.mic_volume = 1.25;
        cfg.mic_fx.enabled = true;
        store.save_config(&cfg).unwrap();

        let reloaded = store.load_config(&sounds_dir);
        assert!(!reloaded.dark_mode);
        assert!((reloaded.mic_volume - 1.25).abs() < 1e-6);
        assert!(reloaded.mic_fx.enabled);

        assert!(store.load_recovery().is_none());
        let rec = RecoveryState::new(
            "orig-id".into(),
            "Realtek Mic".into(),
            "vac-id".into(),
            "CABLE Output".into(),
        );
        store.save_recovery(&rec).unwrap();
        let loaded_rec = store.load_recovery().unwrap();
        assert_eq!(loaded_rec.original_endpoint_id, "orig-id");
        assert_eq!(loaded_rec.switched_to_endpoint_id, "vac-id");

        store.clear_recovery().unwrap();
        assert!(store.load_recovery().is_none());
    }

    #[test]
    fn resolves_legacy_relative_bundled_sound_paths_for_installed_app() {
        let dir = tempdir().unwrap();
        let sounds_dir = dir.path().join("sounds");
        let created = ensure_writable_bundled_sounds(&sounds_dir).unwrap();
        assert_eq!(created.len(), 4);

        let resolved = resolve_sound_file_path("assets/sounds\\alert.wav", &sounds_dir);
        assert!(resolved.is_file());
        assert_eq!(resolved.file_name().and_then(|s| s.to_str()), Some("alert.wav"));
    }
}

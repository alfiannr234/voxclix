use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// Default categories derived from the VoxClix UI design draft.
pub const DEFAULT_CATEGORIES: &[&str] = &[
    "CHARACTER",
    "DEVICES",
    "GAMER",
    "HORROR",
    "EPIC",
    "ANIME",
    "ROBOTIC",
    "HUMAN",
];

/// Supported geometric vector motifs rendered on circular sound discs.
pub const PAD_MOTIFS: &[&str] = &["wave", "rings", "hex", "bars", "mic", "grid", "visor"];

pub fn default_categories() -> Vec<String> {
    DEFAULT_CATEGORIES.iter().map(|s| (*s).to_string()).collect()
}

/// Single configurable sound pad belonging to a soundboard profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundPad {
    pub id: String,
    pub name: String,
    pub file_path: String,
    pub volume: f32,
    pub hotkey: Option<String>,
    pub overlap: bool,
    pub category: String,
    pub favorite: bool,
    pub motif: String,
    pub accent_hex: String,
}

impl Default for SoundPad {
    fn default() -> Self {
        Self {
            id: "pad-1".to_string(),
            name: "Efek Baru".to_string(),
            file_path: String::new(),
            volume: 1.0,
            hotkey: None,
            overlap: false,
            category: String::new(),
            favorite: false,
            motif: "wave".to_string(),
            accent_hex: "#f24b3e".to_string(),
        }
    }
}

impl SoundPad {
    pub fn sanitized(mut self, fallback_id: &str) -> Self {
        if self.id.trim().is_empty() {
            self.id = fallback_id.to_string();
        }
        if self.name.trim().is_empty() {
            self.name = "Efek Tanpa Nama".to_string();
        }
        self.volume = if self.volume.is_finite() {
            self.volume.clamp(0.0, 2.0)
        } else {
            1.0
        };
        self.hotkey = self
            .hotkey
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self.category = self.category.trim().to_string();

        // Migrate starter pads saved prior to category/motif support.
        if self.category.is_empty() {
            match self.id.as_str() {
                "pad-ding" => {
                    self.category = "GAMER".to_string();
                    self.motif = "hex".to_string();
                    self.accent_hex = "#f5c542".to_string();
                }
                "pad-chime" => {
                    self.category = "HUMAN".to_string();
                    self.motif = "wave".to_string();
                    self.accent_hex = "#3ad2b0".to_string();
                }
                "pad-rimshot" => {
                    self.category = "CHARACTER".to_string();
                    self.motif = "bars".to_string();
                    self.accent_hex = "#c3a6ff".to_string();
                }
                "pad-alert" => {
                    self.category = "DEVICES".to_string();
                    self.motif = "rings".to_string();
                    self.accent_hex = "#ff7676".to_string();
                }
                _ => {}
            }
        }

        let motif_lower = self.motif.trim().to_ascii_lowercase();
        self.motif = if PAD_MOTIFS.contains(&motif_lower.as_str()) {
            motif_lower
        } else {
            "wave".to_string()
        };

        if parse_hex_rgb(&self.accent_hex).is_none() {
            self.accent_hex = default_accent_for_category(&self.category).to_string();
        }
        self
    }
}

/// Parses `#RRGGBB` into `(r, g, b)` bytes.
pub fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let trimmed = hex.trim().strip_prefix('#')?;
    if trimmed.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&trimmed[0..2], 16).ok()?;
    let g = u8::from_str_radix(&trimmed[2..4], 16).ok()?;
    let b = u8::from_str_radix(&trimmed[4..6], 16).ok()?;
    Some((r, g, b))
}

/// Returns a deterministic foreground accent hex color for a given category.
pub fn default_accent_for_category(category: &str) -> &'static str {
    match category.trim().to_ascii_uppercase().as_str() {
        "DEVICES" => "#f24b3e",
        "GAMER" => "#f5c542",
        "CHARACTER" => "#c3a6ff",
        "HUMAN" => "#3ad2b0",
        "HORROR" => "#ff5c6c",
        "EPIC" => "#e08e45",
        "ANIME" => "#ffd24c",
        "ROBOTIC" => "#c792ea",
        _ => "#f24b3e",
    }
}

/// Portable soundboard profile supporting JSON import/export, categories, and favorites.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundboardProfile {
    pub schema_version: u32,
    pub name: String,
    pub categories: Vec<String>,
    pub pads: Vec<SoundPad>,
    pub stop_all_hotkey: Option<String>,
}

impl Default for SoundboardProfile {
    fn default() -> Self {
        Self {
            schema_version: 1,
            name: "Default".to_string(),
            categories: default_categories(),
            pads: Vec::new(),
            stop_all_hotkey: Some("Ctrl+Shift+X".to_string()),
        }
    }
}

impl SoundboardProfile {
    pub fn sanitized(mut self) -> Result<Self> {
        if self.schema_version == 0 || self.schema_version > 1 {
            bail!(
                "Versi skema profil tidak didukung: {}",
                self.schema_version
            );
        }
        if self.name.trim().is_empty() {
            bail!("Nama profil tidak boleh kosong");
        }
        self.name = self.name.trim().to_string();
        self.pads = self
            .pads
            .into_iter()
            .enumerate()
            .map(|(i, pad)| pad.sanitized(&format!("pad-{}", i + 1)))
            .collect();

        // Preserve custom categories; fall back to starter categories if none were stored.
        let mut deduped: Vec<String> = Vec::new();
        let source_cats = if self.categories.is_empty() {
            default_categories()
        } else {
            self.categories
        };
        for raw in source_cats {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !deduped.iter().any(|c| c.eq_ignore_ascii_case(trimmed)) {
                deduped.push(trimmed.to_string());
            }
        }
        // Ensure any category referenced by a pad exists in the category list.
        for pad in &self.pads {
            if !pad.category.is_empty()
                && !deduped
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(&pad.category))
            {
                deduped.push(pad.category.clone());
            }
        }
        self.categories = deduped;

        self.stop_all_hotkey = self
            .stop_all_hotkey
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Ok(self)
    }

    /// Adds a new category, rejecting empty names, reserved filter labels, or case-insensitive duplicates.
    pub fn add_category(&mut self, name: &str) -> Result<String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            bail!("Nama kategori tidak boleh kosong.");
        }
        if trimmed.len() > 32 {
            bail!("Nama kategori maksimal 32 karakter.");
        }
        let upper = trimmed.to_ascii_uppercase();
        if upper == "ALL" || upper == "FAVORIT" {
            bail!("Nama kategori '{}' dicadangkan oleh sistem.", trimmed);
        }
        if self
            .categories
            .iter()
            .any(|c| c.eq_ignore_ascii_case(trimmed))
        {
            bail!("Kategori '{}' sudah ada.", trimmed);
        }
        self.categories.push(trimmed.to_string());
        Ok(trimmed.to_string())
    }

    /// Renames an existing category and updates every pad referencing it.
    pub fn rename_category(&mut self, old_name: &str, new_name: &str) -> Result<String> {
        let old_trimmed = old_name.trim();
        let new_trimmed = new_name.trim();
        if new_trimmed.is_empty() {
            bail!("Nama kategori baru tidak boleh kosong.");
        }
        if new_trimmed.len() > 32 {
            bail!("Nama kategori maksimal 32 karakter.");
        }
        let new_upper = new_trimmed.to_ascii_uppercase();
        if new_upper == "ALL" || new_upper == "FAVORIT" {
            bail!("Nama kategori '{}' dicadangkan oleh sistem.", new_trimmed);
        }

        let Some(pos) = self
            .categories
            .iter()
            .position(|c| c.eq_ignore_ascii_case(old_trimmed))
        else {
            bail!("Kategori '{}' tidak ditemukan.", old_trimmed);
        };

        let collides = self
            .categories
            .iter()
            .enumerate()
            .any(|(idx, c)| idx != pos && c.eq_ignore_ascii_case(new_trimmed));
        if collides {
            bail!("Kategori '{}' sudah ada.", new_trimmed);
        }

        self.categories[pos] = new_trimmed.to_string();
        for pad in &mut self.pads {
            if pad.category.eq_ignore_ascii_case(old_trimmed) {
                pad.category = new_trimmed.to_string();
            }
        }
        Ok(new_trimmed.to_string())
    }

    /// Deletes a category and unassigns it from any pads referencing it. Returns number of updated pads.
    pub fn delete_category(&mut self, name: &str) -> Result<usize> {
        let trimmed = name.trim();
        let Some(pos) = self
            .categories
            .iter()
            .position(|c| c.eq_ignore_ascii_case(trimmed))
        else {
            bail!("Kategori '{}' tidak ditemukan.", trimmed);
        };
        self.categories.remove(pos);

        let mut affected = 0usize;
        for pad in &mut self.pads {
            if pad.category.eq_ignore_ascii_case(trimmed) {
                pad.category.clear();
                affected += 1;
            }
        }
        Ok(affected)
    }

    /// Counts how many pads belong to `category` (case-insensitive).
    pub fn pad_count_in_category(&self, category: &str) -> usize {
        self.pads
            .iter()
            .filter(|p| p.category.eq_ignore_ascii_case(category))
            .count()
    }

    /// Toggles the favorite flag of a pad by ID, returning the updated flag if found.
    pub fn toggle_favorite(&mut self, pad_id: &str) -> Option<bool> {
        let pad = self.pads.iter_mut().find(|p| p.id == pad_id)?;
        pad.favorite = !pad.favorite;
        Some(pad.favorite)
    }

    /// Filters and optionally sorts pads, returning `(favorites, non_favorites)` so favorites always render first.
    pub fn partition_filtered_pads(
        &self,
        category_filter: &str,
        search_query: &str,
        sort_az: bool,
    ) -> (Vec<&SoundPad>, Vec<&SoundPad>) {
        let q = search_query.trim().to_ascii_lowercase();
        let filter_upper = category_filter.trim().to_ascii_uppercase();

        let mut matched: Vec<&SoundPad> = self
            .pads
            .iter()
            .filter(|pad| {
                let cat_ok = if filter_upper.is_empty() || filter_upper == "ALL" {
                    true
                } else if filter_upper == "FAVORIT" {
                    pad.favorite
                } else {
                    pad.category.eq_ignore_ascii_case(category_filter)
                };

                if !cat_ok {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }

                pad.name.to_ascii_lowercase().contains(&q)
                    || pad.category.to_ascii_lowercase().contains(&q)
                    || pad.file_path.to_ascii_lowercase().contains(&q)
                    || pad
                        .hotkey
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&q)
            })
            .collect();

        if sort_az {
            matched.sort_by(|a, b| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            });
        }

        let mut favorites = Vec::new();
        let mut others = Vec::new();
        for pad in matched {
            if pad.favorite {
                favorites.push(pad);
            } else {
                others.push(pad);
            }
        }
        (favorites, others)
    }
}

/// Serializes a soundboard profile to human-readable JSON.
pub fn export_profile_to_json(profile: &SoundboardProfile) -> Result<String> {
    serde_json::to_string_pretty(profile).context("Gagal mengekspor profil ke JSON")
}

/// Parses and validates an imported JSON profile, clamping pad volumes and normalizing fields.
pub fn import_profile_from_json(json: &str) -> Result<SoundboardProfile> {
    let parsed: SoundboardProfile =
        serde_json::from_str(json).context("Format JSON profil soundboard tidak valid")?;
    parsed.sanitized()
}

/// Builds the starter soundboard profile bound to the bundled WAV assets in `sounds_dir`.
pub fn default_profile_from_dir(sounds_dir: &Path) -> SoundboardProfile {
    let entries = [
        ("pad-alert", "Alert", "alert.wav", Some("Ctrl+Alt+4"), "DEVICES", "rings", "#f24b3e", false),
        ("pad-chime", "Chime", "chime.wav", Some("Ctrl+Alt+2"), "HUMAN", "wave", "#3ad2b0", true),
        ("pad-ding", "Ding", "ding.wav", Some("Ctrl+Alt+1"), "GAMER", "hex", "#f5c542", false),
        ("pad-rimshot", "Rimshot", "rimshot.wav", Some("Ctrl+Alt+3"), "CHARACTER", "bars", "#c3a6ff", false),
    ];

    let pads = entries
        .into_iter()
        .map(|(id, name, file, hotkey, category, motif, accent_hex, favorite)| SoundPad {
            id: id.to_string(),
            name: name.to_string(),
            file_path: sounds_dir.join(file).to_string_lossy().into_owned(),
            volume: 1.0,
            hotkey: hotkey.map(|s| s.to_string()),
            overlap: false,
            category: category.to_string(),
            favorite,
            motif: motif.to_string(),
            accent_hex: accent_hex.to_string(),
        })
        .collect();

    SoundboardProfile {
        schema_version: 1,
        name: "Default".to_string(),
        categories: default_categories(),
        pads,
        stop_all_hotkey: Some("Ctrl+Shift+X".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_and_import_profile_roundtrip_and_clamping() {
        let profile = SoundboardProfile {
            schema_version: 1,
            name: "Meeting Utama".into(),
            categories: vec!["GAMER".into(), "MEME".into()],
            pads: vec![SoundPad {
                id: "pad-1".into(),
                name: "Ding".into(),
                file_path: "assets/sounds/ding.wav".into(),
                volume: 3.5, // Should clamp to 2.0
                hotkey: Some("  Ctrl+Alt+1  ".into()),
                overlap: true,
                category: "MEME".into(),
                favorite: true,
                motif: "hex".into(),
                accent_hex: "#f5c542".into(),
            }],
            stop_all_hotkey: Some("F12".into()),
        };

        let json = export_profile_to_json(&profile).unwrap();
        let imported = import_profile_from_json(&json).unwrap();
        assert_eq!(imported.name, "Meeting Utama");
        assert_eq!(imported.pads.len(), 1);
        assert_eq!(imported.pads[0].volume, 2.0);
        assert_eq!(imported.pads[0].hotkey.as_deref(), Some("Ctrl+Alt+1"));
        assert!(imported.pads[0].overlap);
        assert!(imported.pads[0].favorite);
        assert_eq!(imported.pads[0].category, "MEME");
        assert!(imported.categories.iter().any(|c| c == "MEME"));
    }

    #[test]
    fn import_rejects_invalid_json_or_empty_name() {
        assert!(import_profile_from_json("{invalid").is_err());

        let empty_name = r#"{"schema_version":1,"name":"   ","pads":[]}"#;
        assert!(import_profile_from_json(empty_name).is_err());

        let bad_schema = r#"{"schema_version":99,"name":"X","pads":[]}"#;
        assert!(import_profile_from_json(bad_schema).is_err());
    }

    #[test]
    fn category_crud_updates_pads_and_validates_duplicates() {
        let mut profile = default_profile_from_dir(Path::new("assets/sounds"));

        // Add custom category
        profile.add_category("Meeting").unwrap();
        assert!(profile.categories.iter().any(|c| c == "Meeting"));
        // Duplicate (case-insensitive) and reserved names rejected
        assert!(profile.add_category("meeting").is_err());
        assert!(profile.add_category("ALL").is_err());
        assert!(profile.add_category("Favorit").is_err());
        assert!(profile.add_category("   ").is_err());

        // Rename category propagates to existing pads
        profile.rename_category("GAMER", "GAMEPLAY").unwrap();
        assert!(profile.categories.iter().any(|c| c == "GAMEPLAY"));
        assert!(!profile.categories.iter().any(|c| c == "GAMER"));
        let ding = profile.pads.iter().find(|p| p.id == "pad-ding").unwrap();
        assert_eq!(ding.category, "GAMEPLAY");

        // Delete category clears pad assignment cleanly
        let affected = profile.delete_category("GAMEPLAY").unwrap();
        assert_eq!(affected, 1);
        let ding_after = profile.pads.iter().find(|p| p.id == "pad-ding").unwrap();
        assert!(ding_after.category.is_empty());
    }

    #[test]
    fn favorites_partition_always_places_favorites_first() {
        let mut profile = default_profile_from_dir(Path::new("assets/sounds"));
        assert_eq!(profile.toggle_favorite("pad-rimshot"), Some(true));

        let (favs, others) = profile.partition_filtered_pads("ALL", "", true);
        assert_eq!(favs.len(), 2);
        assert_eq!(favs[0].id, "pad-chime");
        assert_eq!(favs[1].id, "pad-rimshot");
        assert_eq!(others.len(), 2);

        let (only_favs, empty_others) = profile.partition_filtered_pads("FAVORIT", "", false);
        assert_eq!(only_favs.len(), 2);
        assert!(empty_others.is_empty());
    }
}

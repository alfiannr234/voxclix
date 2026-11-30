use std::collections::{HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::profile::SoundboardProfile;

/// Action emitted when a registered global hotkey is pressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotkeyAction {
    TriggerPad(String),
    StopAll,
}

/// Parses a human-readable shortcut like `"Ctrl+Alt+1"` or `"F9"` into a `HotKey`.
pub fn parse_hotkey_str(input: &str) -> Result<HotKey> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        bail!("Shortcut tidak boleh kosong");
    }

    let mut mods = Modifiers::empty();
    let mut key_code: Option<Code> = None;

    for raw_part in trimmed.split('+') {
        let token = raw_part.trim();
        if token.is_empty() {
            bail!("Format shortcut tidak valid: '{trimmed}'");
        }
        let upper = token.to_ascii_uppercase();
        match upper.as_str() {
            "CTRL" | "CONTROL" => mods |= Modifiers::CONTROL,
            "ALT" => mods |= Modifiers::ALT,
            "SHIFT" => mods |= Modifiers::SHIFT,
            "SUPER" | "WIN" | "META" | "CMD" => mods |= Modifiers::SUPER,
            _ => {
                if key_code.is_some() {
                    bail!("Shortcut hanya boleh memiliki satu tombol utama: '{trimmed}'");
                }
                key_code = Some(parse_key_code(&upper)?);
            }
        }
    }

    let code = key_code.ok_or_else(|| anyhow!("Tombol utama shortcut belum dipilih: '{trimmed}'"))?;
    let opt_mods = if mods.is_empty() { None } else { Some(mods) };
    Ok(HotKey::new(opt_mods, code))
}

fn parse_key_code(upper: &str) -> Result<Code> {
    let code = match upper {
        "A" | "KEYA" => Code::KeyA,
        "B" | "KEYB" => Code::KeyB,
        "C" | "KEYC" => Code::KeyC,
        "D" | "KEYD" => Code::KeyD,
        "E" | "KEYE" => Code::KeyE,
        "F" | "KEYF" => Code::KeyF,
        "G" | "KEYG" => Code::KeyG,
        "H" | "KEYH" => Code::KeyH,
        "I" | "KEYI" => Code::KeyI,
        "J" | "KEYJ" => Code::KeyJ,
        "K" | "KEYK" => Code::KeyK,
        "L" | "KEYL" => Code::KeyL,
        "M" | "KEYM" => Code::KeyM,
        "N" | "KEYN" => Code::KeyN,
        "O" | "KEYO" => Code::KeyO,
        "P" | "KEYP" => Code::KeyP,
        "Q" | "KEYQ" => Code::KeyQ,
        "R" | "KEYR" => Code::KeyR,
        "S" | "KEYS" => Code::KeyS,
        "T" | "KEYT" => Code::KeyT,
        "U" | "KEYU" => Code::KeyU,
        "V" | "KEYV" => Code::KeyV,
        "W" | "KEYW" => Code::KeyW,
        "X" | "KEYX" => Code::KeyX,
        "Y" | "KEYY" => Code::KeyY,
        "Z" | "KEYZ" => Code::KeyZ,

        "0" | "DIGIT0" => Code::Digit0,
        "1" | "DIGIT1" => Code::Digit1,
        "2" | "DIGIT2" => Code::Digit2,
        "3" | "DIGIT3" => Code::Digit3,
        "4" | "DIGIT4" => Code::Digit4,
        "5" | "DIGIT5" => Code::Digit5,
        "6" | "DIGIT6" => Code::Digit6,
        "7" | "DIGIT7" => Code::Digit7,
        "8" | "DIGIT8" => Code::Digit8,
        "9" | "DIGIT9" => Code::Digit9,

        "F1" => Code::F1,
        "F2" => Code::F2,
        "F3" => Code::F3,
        "F4" => Code::F4,
        "F5" => Code::F5,
        "F6" => Code::F6,
        "F7" => Code::F7,
        "F8" => Code::F8,
        "F9" => Code::F9,
        "F10" => Code::F10,
        "F11" => Code::F11,
        "F12" => Code::F12,

        "NUMPAD0" => Code::Numpad0,
        "NUMPAD1" => Code::Numpad1,
        "NUMPAD2" => Code::Numpad2,
        "NUMPAD3" => Code::Numpad3,
        "NUMPAD4" => Code::Numpad4,
        "NUMPAD5" => Code::Numpad5,
        "NUMPAD6" => Code::Numpad6,
        "NUMPAD7" => Code::Numpad7,
        "NUMPAD8" => Code::Numpad8,
        "NUMPAD9" => Code::Numpad9,

        "SPACE" => Code::Space,
        "TAB" => Code::Tab,
        "INSERT" => Code::Insert,
        "DELETE" | "DEL" => Code::Delete,
        "HOME" => Code::Home,
        "END" => Code::End,
        "PAGEUP" => Code::PageUp,
        "PAGEDOWN" => Code::PageDown,
        "ARROWUP" | "UP" => Code::ArrowUp,
        "ARROWDOWN" | "DOWN" => Code::ArrowDown,
        "ARROWLEFT" | "LEFT" => Code::ArrowLeft,
        "ARROWRIGHT" | "RIGHT" => Code::ArrowRight,
        _ => bail!("Tombol tidak dikenal pada shortcut: '{upper}'"),
    };
    Ok(code)
}

/// Formats an `egui` key press + modifiers into a canonical shortcut string for `parse_hotkey_str`.
pub fn format_egui_key_combo(modifiers: egui::Modifiers, key: egui::Key) -> Option<String> {
    use egui::Key;

    let key_name = match key {
        Key::A => "A",
        Key::B => "B",
        Key::C => "C",
        Key::D => "D",
        Key::E => "E",
        Key::F => "F",
        Key::G => "G",
        Key::H => "H",
        Key::I => "I",
        Key::J => "J",
        Key::K => "K",
        Key::L => "L",
        Key::M => "M",
        Key::N => "N",
        Key::O => "O",
        Key::P => "P",
        Key::Q => "Q",
        Key::R => "R",
        Key::S => "S",
        Key::T => "T",
        Key::U => "U",
        Key::V => "V",
        Key::W => "W",
        Key::X => "X",
        Key::Y => "Y",
        Key::Z => "Z",
        Key::Num0 => "0",
        Key::Num1 => "1",
        Key::Num2 => "2",
        Key::Num3 => "3",
        Key::Num4 => "4",
        Key::Num5 => "5",
        Key::Num6 => "6",
        Key::Num7 => "7",
        Key::Num8 => "8",
        Key::Num9 => "9",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        Key::Space => "Space",
        Key::Tab => "Tab",
        Key::Insert => "Insert",
        Key::Delete => "Delete",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PageUp",
        Key::PageDown => "PageDown",
        Key::ArrowUp => "ArrowUp",
        Key::ArrowDown => "ArrowDown",
        Key::ArrowLeft => "ArrowLeft",
        Key::ArrowRight => "ArrowRight",
        _ => return None,
    };

    let mut parts = Vec::new();
    if modifiers.ctrl || modifiers.command {
        parts.push("Ctrl");
    }
    if modifiers.alt {
        parts.push("Alt");
    }
    if modifiers.shift {
        parts.push("Shift");
    }
    parts.push(key_name);
    Some(parts.join("+"))
}

/// Manages OS-level global hotkey registration for the active soundboard profile.
pub struct HotkeyRegistry {
    manager: Option<GlobalHotKeyManager>,
    init_error: Option<String>,
    registered_hotkeys: Vec<HotKey>,
    bindings: HashMap<u32, HotkeyAction>,
}

impl HotkeyRegistry {
    /// Initializes the OS global hotkey manager; degrades gracefully if unavailable.
    pub fn new() -> Self {
        match GlobalHotKeyManager::new() {
            Ok(manager) => Self {
                manager: Some(manager),
                init_error: None,
                registered_hotkeys: Vec::new(),
                bindings: HashMap::new(),
            },
            Err(err) => Self {
                manager: None,
                init_error: Some(format!("Global hotkey tidak tersedia: {err}")),
                registered_hotkeys: Vec::new(),
                bindings: HashMap::new(),
            },
        }
    }

    pub fn init_error(&self) -> Option<&str> {
        self.init_error.as_deref()
    }

    /// Re-registers all shortcuts from `profile`, returning human-readable warnings on conflicts.
    pub fn sync_profile(&mut self, profile: &SoundboardProfile) -> Vec<String> {
        let mut warnings = Vec::new();
        let Some(manager) = self.manager.as_ref() else {
            if let Some(err) = &self.init_error {
                warnings.push(err.clone());
            }
            return warnings;
        };

        if !self.registered_hotkeys.is_empty() {
            let _ = manager.unregister_all(&self.registered_hotkeys);
            self.registered_hotkeys.clear();
        }
        self.bindings.clear();

        let mut seen_ids = HashSet::new();

        if let Some(stop_combo) = profile.stop_all_hotkey.as_deref() {
            match parse_hotkey_str(stop_combo) {
                Ok(hk) => {
                    seen_ids.insert(hk.id());
                    match manager.register(hk) {
                        Ok(()) => {
                            self.bindings.insert(hk.id(), HotkeyAction::StopAll);
                            self.registered_hotkeys.push(hk);
                        }
                        Err(err) => warnings.push(format!(
                            "Shortcut Hentikan Semua '{stop_combo}' gagal didaftarkan: {err}"
                        )),
                    }
                }
                Err(err) => warnings.push(err.to_string()),
            }
        }

        for pad in &profile.pads {
            let Some(combo) = pad.hotkey.as_deref() else {
                continue;
            };
            match parse_hotkey_str(combo) {
                Ok(hk) => {
                    if !seen_ids.insert(hk.id()) {
                        warnings.push(format!(
                            "Konflik shortcut '{combo}' pada tombol '{}'",
                            pad.name
                        ));
                        continue;
                    }
                    match manager.register(hk) {
                        Ok(()) => {
                            self.bindings
                                .insert(hk.id(), HotkeyAction::TriggerPad(pad.id.clone()));
                            self.registered_hotkeys.push(hk);
                        }
                        Err(err) => warnings.push(format!(
                            "Shortcut '{combo}' untuk '{}' gagal didaftarkan: {err}",
                            pad.name
                        )),
                    }
                }
                Err(err) => {
                    warnings.push(format!("Shortcut tombol '{}' tidak valid: {err}", pad.name));
                }
            }
        }

        warnings
    }

    /// Drains pressed global hotkey events emitted since the previous frame.
    pub fn poll_actions(&self) -> Vec<HotkeyAction> {
        let mut actions = Vec::new();
        let receiver = GlobalHotKeyEvent::receiver();
        while let Ok(event) = receiver.try_recv() {
            if event.state == HotKeyState::Pressed {
                if let Some(action) = self.bindings.get(&event.id) {
                    actions.push(action.clone());
                }
            }
        }
        actions
    }
}

impl Default for HotkeyRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_valid_hotkey_combinations() {
        let hk1 = parse_hotkey_str("Ctrl+Alt+1").unwrap();
        let hk2 = parse_hotkey_str("ctrl + alt + Digit1").unwrap();
        assert_eq!(hk1.id(), hk2.id());

        assert!(parse_hotkey_str("F9").is_ok());
        assert!(parse_hotkey_str("Shift+KeyA").is_ok());
        assert!(parse_hotkey_str("Numpad0").is_ok());
        assert!(parse_hotkey_str("Ctrl+Shift+Space").is_ok());
    }

    #[test]
    fn parse_invalid_hotkey_returns_error() {
        assert!(parse_hotkey_str("").is_err());
        assert!(parse_hotkey_str("Ctrl+Alt").is_err());
        assert!(parse_hotkey_str("Ctrl+InvalidKey").is_err());
        assert!(parse_hotkey_str("Ctrl+A+B").is_err());
    }

    #[test]
    fn format_egui_combo_roundtrips_with_parser() {
        let combo = format_egui_key_combo(
            egui::Modifiers {
                ctrl: true,
                alt: true,
                shift: false,
                ..Default::default()
            },
            egui::Key::Num4,
        )
        .unwrap();
        assert_eq!(combo, "Ctrl+Alt+4");
        assert!(parse_hotkey_str(&combo).is_ok());

        // Escape should not produce a hotkey string.
        assert!(format_egui_key_combo(egui::Modifiers::NONE, egui::Key::Escape).is_none());
    }
}

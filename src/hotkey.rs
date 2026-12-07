use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::GlobalHotKeyManager;

/// Parses a human-readable hotkey specification such as `"Alt+Space"`,
/// `"Ctrl+Shift+Space"`, `"Ctrl+Alt+T"`, `"Alt+A"`, `"Ctrl+1"`, or `"F8"`.
pub fn parse_hotkey_spec(spec: &str) -> Result<HotKey, String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err("Hotkey cannot be empty".to_string());
    }

    let mut mods = Modifiers::empty();
    let mut main_key: Option<(Code, bool /* is_function_key */)> = None;

    for raw in trimmed.split('+') {
        let token = raw.trim();
        if token.is_empty() {
            return Err(format!("Invalid hotkey '{spec}': empty token"));
        }

        if main_key.is_some() {
            return Err(format!(
                "Invalid hotkey '{spec}': modifiers must precede a single key"
            ));
        }

        let upper = token.to_ascii_uppercase();
        match upper.as_str() {
            "ALT" | "OPTION" => mods |= Modifiers::ALT,
            "CTRL" | "CONTROL" | "CMDORCTRL" | "COMMANDORCONTROL" => mods |= Modifiers::CONTROL,
            "SHIFT" => mods |= Modifiers::SHIFT,
            "WIN" | "SUPER" | "META" | "CMD" | "COMMAND" => mods |= Modifiers::META,
            _ => {
                let parsed = parse_key_code(&upper)
                    .ok_or_else(|| format!("Unsupported key '{token}' in hotkey '{spec}'"))?;
                main_key = Some(parsed);
            }
        }
    }

    let Some((code, is_fn_key)) = main_key else {
        return Err(format!("Invalid hotkey '{spec}': missing main key"));
    };

    if mods.is_empty() && !is_fn_key {
        return Err(format!(
            "Invalid hotkey '{spec}': non-function keys require at least one modifier (e.g. Alt+Space)"
        ));
    }

    Ok(HotKey::new(
        if mods.is_empty() { None } else { Some(mods) },
        code,
    ))
}

fn parse_key_code(upper: &str) -> Option<(Code, bool)> {
    let code = match upper {
        "SPACE" => return Some((Code::Space, false)),
        "TAB" => return Some((Code::Tab, false)),
        "ENTER" | "RETURN" => return Some((Code::Enter, false)),
        "BACKSPACE" => return Some((Code::Backspace, false)),
        "INSERT" => return Some((Code::Insert, false)),
        "DELETE" | "DEL" => return Some((Code::Delete, false)),
        "HOME" => return Some((Code::Home, false)),
        "END" => return Some((Code::End, false)),
        "PAGEUP" => return Some((Code::PageUp, false)),
        "PAGEDOWN" => return Some((Code::PageDown, false)),
        "UP" | "ARROWUP" => return Some((Code::ArrowUp, false)),
        "DOWN" | "ARROWDOWN" => return Some((Code::ArrowDown, false)),
        "LEFT" | "ARROWLEFT" => return Some((Code::ArrowLeft, false)),
        "RIGHT" | "ARROWRIGHT" => return Some((Code::ArrowRight, false)),
        "BACKQUOTE" | "`" => return Some((Code::Backquote, false)),
        "MINUS" | "-" => return Some((Code::Minus, false)),
        "EQUAL" | "=" => return Some((Code::Equal, false)),
        "BRACKETLEFT" | "[" => return Some((Code::BracketLeft, false)),
        "BRACKETRIGHT" | "]" => return Some((Code::BracketRight, false)),
        "BACKSLASH" | "\\" => return Some((Code::Backslash, false)),
        "SEMICOLON" | ";" => return Some((Code::Semicolon, false)),
        "QUOTE" | "'" => return Some((Code::Quote, false)),
        "COMMA" | "," => return Some((Code::Comma, false)),
        "PERIOD" | "." => return Some((Code::Period, false)),
        "SLASH" | "/" => return Some((Code::Slash, false)),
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
        "F1" => return Some((Code::F1, true)),
        "F2" => return Some((Code::F2, true)),
        "F3" => return Some((Code::F3, true)),
        "F4" => return Some((Code::F4, true)),
        "F5" => return Some((Code::F5, true)),
        "F6" => return Some((Code::F6, true)),
        "F7" => return Some((Code::F7, true)),
        "F8" => return Some((Code::F8, true)),
        "F9" => return Some((Code::F9, true)),
        "F10" => return Some((Code::F10, true)),
        "F11" => return Some((Code::F11, true)),
        "F12" => return Some((Code::F12, true)),
        _ => return None,
    };
    Some((code, false))
}

/// Manages registration and live re-binding of the application's global hotkey.
pub struct HotkeyController {
    manager: GlobalHotKeyManager,
    hotkey: HotKey,
    spec: String,
}

impl HotkeyController {
    /// Creates a `GlobalHotKeyManager` and registers the initial hotkey specification.
    pub fn new(spec: &str) -> Result<Self, String> {
        let hotkey = parse_hotkey_spec(spec)?;
        let manager = GlobalHotKeyManager::new()
            .map_err(|e| format!("Failed to initialize global hotkey manager: {e}"))?;
        manager
            .register(hotkey)
            .map_err(|e| format!("Failed to register hotkey '{}': {e}", spec.trim()))?;

        Ok(Self {
            manager,
            hotkey,
            spec: spec.trim().to_string(),
        })
    }

    /// Unregisters the current hotkey, registers `spec`, and rolls back on failure.
    pub fn update_hotkey(&mut self, spec: &str) -> Result<(), String> {
        let new_hotkey = parse_hotkey_spec(spec)?;
        let trimmed = spec.trim();

        if new_hotkey.id() == self.hotkey.id() {
            self.spec = trimmed.to_string();
            return Ok(());
        }

        self.manager
            .unregister(self.hotkey)
            .map_err(|e| format!("Failed to unregister current hotkey: {e}"))?;

        if let Err(err) = self.manager.register(new_hotkey) {
            let _ = self.manager.register(self.hotkey);
            return Err(format!("Failed to register hotkey '{trimmed}': {err}"));
        }

        self.hotkey = new_hotkey;
        self.spec = trimmed.to_string();
        Ok(())
    }

    /// Returns the numeric ID associated with the currently registered hotkey.
    pub fn hotkey_id(&self) -> u32 {
        self.hotkey.id()
    }

    /// Returns the currently registered hotkey specification string.
    pub fn current_spec(&self) -> &str {
        &self.spec
    }
}

impl Drop for HotkeyController {
    fn drop(&mut self) {
        let _ = self.manager.unregister(self.hotkey);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_supported_hotkey_combinations() {
        let alt_space = parse_hotkey_spec("Alt+Space").unwrap();
        assert_eq!(alt_space.mods, Modifiers::ALT);
        assert_eq!(alt_space.key, Code::Space);

        let ctrl_shift_space = parse_hotkey_spec("Ctrl+Shift+Space").unwrap();
        assert_eq!(ctrl_shift_space.mods, Modifiers::CONTROL | Modifiers::SHIFT);
        assert_eq!(ctrl_shift_space.key, Code::Space);

        let ctrl_alt_t = parse_hotkey_spec(" ctrl + alt + t ").unwrap();
        assert_eq!(ctrl_alt_t.mods, Modifiers::CONTROL | Modifiers::ALT);
        assert_eq!(ctrl_alt_t.key, Code::KeyT);

        let alt_z = parse_hotkey_spec("Alt+Z").unwrap();
        assert_eq!(alt_z.mods, Modifiers::ALT);
        assert_eq!(alt_z.key, Code::KeyZ);

        let ctrl_9 = parse_hotkey_spec("Ctrl+9").unwrap();
        assert_eq!(ctrl_9.mods, Modifiers::CONTROL);
        assert_eq!(ctrl_9.key, Code::Digit9);

        let f8 = parse_hotkey_spec("F8").unwrap();
        assert_eq!(f8.mods, Modifiers::empty());
        assert_eq!(f8.key, Code::F8);

        let alt_f12 = parse_hotkey_spec("Alt+F12").unwrap();
        assert_eq!(alt_f12.mods, Modifiers::ALT);
        assert_eq!(alt_f12.key, Code::F12);
    }

    #[test]
    fn rejects_invalid_hotkey_specs() {
        for invalid in [
            "",
            "   ",
            "Alt",
            "Ctrl+Shift",
            "Alt+",
            "+Space",
            "Alt++Space",
            "Space+Alt",
            "Ctrl+A+B",
            "Alt+UnknownKey",
            "A",
            "Space",
        ] {
            assert!(
                parse_hotkey_spec(invalid).is_err(),
                "expected '{invalid}' to be rejected"
            );
        }
    }
}

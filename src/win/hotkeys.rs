//! Global hotkeys through Windows RegisterHotKey (via the `global-hotkey` crate).

use std::sync::{Arc, Mutex};

use global_hotkey::hotkey::{self, Code, HotKey};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

use crate::hotkeys::Binding;

/// Returns whether `text` parses to a valid global hotkey combination.
pub fn is_valid(text: &str) -> bool {
    parse(text).is_some()
}

/// Parses a hotkey string such as "Ctrl+H", "Ctrl + Alt + R", or "F9".
fn parse(text: &str) -> Option<HotKey> {
    let mut parts: Vec<&str> = text.split('+').map(str::trim).filter(|s| !s.is_empty()).collect();
    let key_name = parts.pop()?;
    let code = parse_code(key_name)?;
    let mut mods = hotkey::Modifiers::empty();
    for part in parts {
        mods |= match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => hotkey::Modifiers::CONTROL,
            "alt" => hotkey::Modifiers::ALT,
            "shift" => hotkey::Modifiers::SHIFT,
            "win" | "super" | "meta" => hotkey::Modifiers::META,
            _ => return None,
        };
    }
    Some(HotKey::new((!mods.is_empty()).then_some(mods), code))
}

fn parse_code(name: &str) -> Option<Code> {
    let lower = name.trim().to_ascii_lowercase();
    let mapped = match lower.as_str() {
        "up" | "arrowup" => Some(Code::ArrowUp),
        "down" | "arrowdown" => Some(Code::ArrowDown),
        "left" | "arrowleft" => Some(Code::ArrowLeft),
        "right" | "arrowright" => Some(Code::ArrowRight),
        "equals" | "equal" | "=" => Some(Code::Equal),
        "minus" | "-" => Some(Code::Minus),
        "openbracket" | "bracketleft" | "[" => Some(Code::BracketLeft),
        "closebracket" | "bracketright" | "]" => Some(Code::BracketRight),
        "backtick" | "backquote" | "`" => Some(Code::Backquote),
        "esc" | "escape" => Some(Code::Escape),
        "del" | "delete" => Some(Code::Delete),
        "ins" | "insert" => Some(Code::Insert),
        "pgup" | "pageup" => Some(Code::PageUp),
        "pgdn" | "pagedown" => Some(Code::PageDown),
        "printscreen" | "prtsc" => Some(Code::PrintScreen),
        _ => None,
    };
    if mapped.is_some() {
        return mapped;
    }
    let bytes = lower.as_bytes();
    let formatted = match bytes {
        [c] if c.is_ascii_lowercase() => format!("Key{}", (*c as char).to_ascii_uppercase()),
        [c] if c.is_ascii_digit() => format!("Digit{}", *c as char),
        [b'f', rest @ ..] if !rest.is_empty() && rest.iter().all(u8::is_ascii_digit) => {
            format!("F{}", std::str::from_utf8(rest).ok()?)
        }
        _ => {
            // Capitalize first char for standard keyboard-types names ("Space", "Enter", "Home", "End", etc.)
            let mut chars = name.trim().chars();
            let first = chars.next()?.to_ascii_uppercase();
            format!("{first}{}", chars.as_str())
        }
    };
    formatted.parse().ok().or_else(|| name.trim().parse().ok())
}

pub struct GlobalHotkeys {
    manager: GlobalHotKeyManager,
    bound: Arc<Mutex<Vec<(HotKey, usize)>>>,
}

impl GlobalHotkeys {
    /// Starts listening on the calling thread's message loop and invokes `on_key` with the bound index.
    pub fn new(on_key: impl Fn(usize) + Send + Sync + 'static) -> Result<Self, String> {
        let manager = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
        let bound: Arc<Mutex<Vec<(HotKey, usize)>>> = Arc::default();
        let handler_bound = bound.clone();
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state != HotKeyState::Pressed {
                return;
            }
            let index = handler_bound.lock().unwrap().iter().find(|(hotkey, _)| hotkey.id() == event.id).map(|(_, i)| *i);
            if let Some(index) = index {
                on_key(index);
            }
        }));
        Ok(Self { manager, bound })
    }

    /// Replaces the registered hotkeys and returns any that failed to register.
    pub fn bind(&mut self, bindings: &[Binding]) -> Vec<String> {
        self.unbind();
        let mut bound = Vec::new();
        let mut failed = Vec::new();
        for (index, binding) in bindings.iter().enumerate() {
            match parse(&binding.text) {
                Some(hotkey) if self.manager.register(hotkey).is_ok() => bound.push((hotkey, index)),
                _ => failed.push(binding.text.clone()),
            }
        }
        *self.bound.lock().unwrap() = bound;
        failed
    }

    pub fn unbind(&mut self) {
        let bound = std::mem::take(&mut *self.bound.lock().unwrap());
        let hotkeys: Vec<HotKey> = bound.iter().map(|(hotkey, _)| *hotkey).collect();
        let _ = self.manager.unregister_all(&hotkeys);
    }
}

impl Drop for GlobalHotkeys {
    fn drop(&mut self) {
        self.unbind();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_parses_to_registrable_hotkeys() {
        assert_eq!(parse("Ctrl+H"), Some(HotKey::new(Some(hotkey::Modifiers::CONTROL), Code::KeyH)));
        assert_eq!(parse("Alt+H"), Some(HotKey::new(Some(hotkey::Modifiers::ALT), Code::KeyH)));
        assert_eq!(parse("Ctrl + H"), Some(HotKey::new(Some(hotkey::Modifiers::CONTROL), Code::KeyH)));
        assert_eq!(parse("ctrl+alt+r"), Some(HotKey::new(Some(hotkey::Modifiers::CONTROL | hotkey::Modifiers::ALT), Code::KeyR)));
        assert_eq!(parse("Ctrl+Shift+5"), Some(HotKey::new(Some(hotkey::Modifiers::CONTROL | hotkey::Modifiers::SHIFT), Code::Digit5)));
        assert_eq!(parse("F9"), Some(HotKey::new(None, Code::F9)));
        assert_eq!(parse("Alt+F10"), Some(HotKey::new(Some(hotkey::Modifiers::ALT), Code::F10)));
        assert_eq!(parse("Ctrl+Alt+Up"), Some(HotKey::new(Some(hotkey::Modifiers::CONTROL | hotkey::Modifiers::ALT), Code::ArrowUp)));
    }

    #[test]
    fn invalid_text_is_rejected() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("Ctrl+Alt+"), None);
        assert_eq!(parse("Hyper+R"), None);
        assert!(is_valid("Ctrl+Alt+R"));
        assert!(!is_valid("Hyper+R"));
    }
}

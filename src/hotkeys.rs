pub mod hook;

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

pub const MASTER: &str = "@master";

pub const ALT: u8 = 1;
pub const CTRL: u8 = 2;
pub const SHIFT: u8 = 4;
pub const WIN: u8 = 8;

pub const MOUSE: u16 = 0x100;
pub const WHEEL: u16 = 0x200;
pub const SCAN: u16 = 0x400;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Serialize)]
pub struct Key {
    pub vk: u16,
    pub mods: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Serialize)]
pub enum Action {
    Down,
    Up,
    Mute,
}

impl Action {
    pub const ALL: [Self; 3] = [Self::Down, Self::Up, Self::Mute];
}

#[derive(Clone, PartialEq, Eq, Debug, Deserialize, Serialize)]
pub struct Binding {
    pub target: String,
    pub stream: bool,
    pub action: Action,
    pub key: Key,
}

#[derive(Clone, PartialEq, Eq, Default, Debug, Deserialize, Serialize)]
pub struct Config {
    #[serde(default)]
    pub bindings: Vec<Binding>,
    #[serde(default)]
    pub linked: BTreeSet<String>,
}

impl Config {
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty() && self.linked.is_empty()
    }

    pub fn key(&self, target: &str, stream: bool, action: Action) -> Option<Key> {
        self.bindings
            .iter()
            .find(|b| b.target == target && b.stream == stream && b.action == action)
            .map(|b| b.key)
    }

    pub fn set(&mut self, target: &str, stream: bool, action: Action, key: Option<Key>) {
        self.bindings.retain(|b| b.target != target || b.stream != stream || b.action != action);
        if let Some(key) = key {
            self.bindings.push(Binding { target: target.to_owned(), stream, action, key });
        }
    }

    pub fn toggle_link(&mut self, target: &str) {
        if !self.linked.remove(target) {
            self.linked.insert(target.to_owned());
        }
    }
}

pub fn stepped(gain: f32, action: Action) -> f32 {
    let step = match action {
        Action::Down => -5.0,
        Action::Up => 5.0,
        Action::Mute => 0.0,
    };
    ((gain * 100.0).round() + step).clamp(0.0, 100.0) / 100.0
}

pub fn key_name(key: Key) -> String {
    let mut name = String::new();
    for (bit, label) in [(CTRL, "Ctrl+"), (ALT, "Alt+"), (SHIFT, "Shift+"), (WIN, "Win+")] {
        if key.mods & bit != 0 {
            name.push_str(label);
        }
    }
    let fixed = match key.vk {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x13 => "Pause",
        0x14 => "Caps Lock",
        0x1B => "Esc",
        0x20 => "Space",
        0x21 => "Page Up",
        0x22 => "Page Down",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2C => "Print Screen",
        0x2D => "Insert",
        0x2E => "Delete",
        0x5D => "Menu",
        0x6A => "Num *",
        0x6B => "Num +",
        0x6D => "Num -",
        0x6E => "Num .",
        0x6F => "Num /",
        0x90 => "Num Lock",
        0x91 => "Scroll Lock",
        0xAD => "Volume Mute",
        0xAE => "Volume Down",
        0xAF => "Volume Up",
        0xB0 => "Next Track",
        0xB1 => "Prev Track",
        0xB2 => "Stop",
        0xB3 => "Play/Pause",
        0x101 => "Left Click",
        0x102 => "Right Click",
        0x103 => "Middle Click",
        0x200 => "Wheel Up",
        0x201 => "Wheel Down",
        0x202 => "Wheel Left",
        0x203 => "Wheel Right",
        _ => "",
    };
    match key.vk {
        _ if !fixed.is_empty() => name.push_str(fixed),
        0x30..=0x39 | 0x41..=0x5A => name.push(char::from(key.vk as u8)),
        0x60..=0x69 => name.push_str(&format!("Num {}", key.vk - 0x60)),
        0x70..=0x87 => name.push_str(&format!("F{}", key.vk - 0x6F)),
        MOUSE..WHEEL => name.push_str(&format!("Mouse {}", key.vk - MOUSE)),
        SCAN.. => name.push_str(&format!("Scan {:02X}", key.vk - SCAN)),
        vk => match hook::typed_char(vk) {
            Some(typed) => name.push(typed),
            None => name.push_str(&format!("Key {vk:02X}")),
        },
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_by_five_percent_and_stays_in_range() {
        assert_eq!(stepped(0.5, Action::Up), 0.55);
        assert_eq!(stepped(0.03, Action::Down), 0.0);
        assert_eq!(stepped(0.98, Action::Up), 1.0);
    }

    #[test]
    fn setting_a_slot_replaces_it_and_allows_one_key_on_many_targets() {
        let key = Key { vk: 0x7C, mods: 0 };
        let mut config = Config::default();
        config.set("Game", false, Action::Mute, Some(Key { vk: 0x7D, mods: 0 }));
        config.set("Game", false, Action::Mute, Some(key));
        config.set("Music", false, Action::Mute, Some(key));
        assert_eq!(config.bindings.len(), 2);
        assert_eq!(config.key("Game", false, Action::Mute), Some(key));
        config.set("Game", false, Action::Mute, None);
        assert_eq!(config.key("Game", false, Action::Mute), None);
    }

    #[test]
    fn names_modified_function_keys() {
        assert_eq!(key_name(Key { vk: 0x7C, mods: CTRL | SHIFT }), "Ctrl+Shift+F13");
        assert_eq!(key_name(Key { vk: 0x87, mods: 0 }), "F24");
        assert_eq!(key_name(Key { vk: MOUSE + 4, mods: ALT }), "Alt+Mouse 4");
        assert_eq!(key_name(Key { vk: WHEEL, mods: CTRL }), "Ctrl+Wheel Up");
    }
}

//! Keyboard shortcuts: the commands keys can run, their default keys, and
//! the user's changes (saved in the settings as text like "Ctrl+Shift+O").
//!
//! Esc is not rebindable: it always closes windows, leaves selection and
//! goes back, so there is always a way out.

use std::collections::BTreeMap;

use eframe::egui::{Key, Modifiers};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
pub enum Command {
    StepDown,
    StepUp,
    ScreenDown,
    ScreenUp,
    ChapterStart,
    ChapterEnd,
    NextChapter,
    PrevChapter,
    Step1,
    Step2,
    Step3,
    Step4,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Fullscreen,
    AutoScroll,
    AutoScrollFaster,
    AutoScrollSlower,
    RetryPages,
    OpenFile,
    OpenFolder,
    Back,
    Continue,
    Keys,
    Settings,
    Stats,
    Palette,
}

impl Command {
    pub const ALL: [Command; 28] = [
        Command::StepDown,
        Command::StepUp,
        Command::ScreenDown,
        Command::ScreenUp,
        Command::ChapterStart,
        Command::ChapterEnd,
        Command::NextChapter,
        Command::PrevChapter,
        Command::Step1,
        Command::Step2,
        Command::Step3,
        Command::Step4,
        Command::ZoomIn,
        Command::ZoomOut,
        Command::ZoomReset,
        Command::Fullscreen,
        Command::AutoScroll,
        Command::AutoScrollFaster,
        Command::AutoScrollSlower,
        Command::RetryPages,
        Command::OpenFile,
        Command::OpenFolder,
        Command::Back,
        Command::Continue,
        Command::Keys,
        Command::Settings,
        Command::Stats,
        Command::Palette,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Command::StepDown => "Step down (hold to scroll)",
            Command::StepUp => "Step up (hold to scroll)",
            Command::ScreenDown => "One screen down",
            Command::ScreenUp => "One screen up",
            Command::ChapterStart => "Start of chapter",
            Command::ChapterEnd => "End of chapter",
            Command::NextChapter => "Next chapter",
            Command::PrevChapter => "Previous chapter",
            Command::Step1 => "Arrow step 10%",
            Command::Step2 => "Arrow step 25%",
            Command::Step3 => "Arrow step 75%",
            Command::Step4 => "Arrow step 95%",
            Command::ZoomIn => "Zoom in (wider)",
            Command::ZoomOut => "Zoom out (narrower)",
            Command::ZoomReset => "Reset zoom",
            Command::Fullscreen => "Fullscreen",
            Command::AutoScroll => "Auto-scroll on / off",
            Command::AutoScrollFaster => "Auto-scroll faster",
            Command::AutoScrollSlower => "Auto-scroll slower",
            Command::RetryPages => "Retry pages that failed",
            Command::OpenFile => "Open archive or image",
            Command::OpenFolder => "Open chapter folder",
            Command::Back => "Back to series / library",
            Command::Continue => "Continue reading (library)",
            Command::Keys => "Keys (this window)",
            Command::Settings => "Settings",
            Command::Stats => "Performance overlay",
            Command::Palette => "Command palette (find anything)",
        }
    }

    fn defaults(self) -> &'static [&'static str] {
        match self {
            Command::StepDown => &["Down", "J", "Space"],
            Command::StepUp => &["Up", "K", "Shift+Space"],
            Command::ScreenDown => &["PageDown"],
            Command::ScreenUp => &["PageUp"],
            Command::ChapterStart => &["Home"],
            Command::ChapterEnd => &["End"],
            Command::NextChapter => &["N", "Ctrl+Right"],
            Command::PrevChapter => &["P", "Ctrl+Left"],
            Command::Step1 => &["1"],
            Command::Step2 => &["2"],
            Command::Step3 => &["3"],
            Command::Step4 => &["4"],
            Command::ZoomIn => &["Ctrl+Plus", "Ctrl+Equals"],
            Command::ZoomOut => &["Ctrl+Minus"],
            Command::ZoomReset => &["Ctrl+0"],
            Command::Fullscreen => &["F11", "F"],
            Command::AutoScroll => &["A"],
            Command::AutoScrollFaster => &["CloseBracket"],
            Command::AutoScrollSlower => &["OpenBracket"],
            Command::RetryPages => &["R"],
            Command::OpenFile => &["O"],
            Command::OpenFolder => &["Shift+O"],
            Command::Back => &["Backspace"],
            Command::Continue => &["Enter"],
            Command::Keys => &["F1", "H"],
            Command::Settings => &["F2", "S"],
            Command::Stats => &["F3"],
            Command::Palette => &["Ctrl+K"],
        }
    }
}

/// A key with the modifiers that must be held with it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Binding {
    pub key: Key,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Binding {
    pub fn new(key: Key, m: Modifiers) -> Self {
        Self { key, ctrl: m.command || m.ctrl, shift: m.shift, alt: m.alt }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut b = Binding { key: Key::Escape, ctrl: false, shift: false, alt: false };
        let mut parts: Vec<&str> = text.split('+').collect();
        // "Ctrl+Plus" names the key Plus; a bare trailing "+" can't happen.
        let key = parts.pop()?;
        for m in parts {
            match m {
                "Ctrl" => b.ctrl = true,
                "Shift" => b.shift = true,
                "Alt" => b.alt = true,
                _ => return None,
            }
        }
        b.key = Key::from_name(key)?;
        (b.key != Key::Escape).then_some(b)
    }

    pub fn matches(&self, key: Key, m: Modifiers) -> bool {
        let pressed = Binding::new(key, m);
        // + and = need Shift on some layouts and not others.
        let shift_free = matches!(key, Key::Plus | Key::Equals);
        self.key == key
            && self.ctrl == pressed.ctrl
            && self.alt == pressed.alt
            && (self.shift == pressed.shift || shift_free)
    }
}

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.ctrl {
            f.write_str("Ctrl+")?;
        }
        if self.shift {
            f.write_str("Shift+")?;
        }
        if self.alt {
            f.write_str("Alt+")?;
        }
        f.write_str(self.key.name())
    }
}

/// The user's changes to the default keys, by command: the full list of
/// keys for each changed command. Unknown or unparsable entries are ignored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Keymap(BTreeMap<Command, Vec<String>>);

impl Keymap {
    pub fn bindings(&self, c: Command) -> Vec<Binding> {
        match self.0.get(&c) {
            Some(keys) => keys.iter().filter_map(|k| Binding::parse(k)).collect(),
            None => c.defaults().iter().filter_map(|k| Binding::parse(k)).collect(),
        }
    }

    pub fn is_default(&self, c: Command) -> bool {
        !self.0.contains_key(&c)
    }

    pub fn set(&mut self, c: Command, bindings: &[Binding]) {
        let defaults: Vec<Binding> = c.defaults().iter().filter_map(|k| Binding::parse(k)).collect();
        if bindings == defaults.as_slice() {
            self.0.remove(&c);
        } else {
            self.0.insert(c, bindings.iter().map(Binding::to_string).collect());
        }
    }

    /// Adds a key to a command, taking it away from any other command.
    pub fn add(&mut self, c: Command, b: Binding) {
        for other in Command::ALL {
            let mut keys = self.bindings(other);
            if keys.contains(&b) {
                keys.retain(|k| *k != b);
                self.set(other, &keys);
            }
        }
        let mut keys = self.bindings(c);
        keys.push(b);
        self.set(c, &keys);
    }

    pub fn remove(&mut self, c: Command, b: Binding) {
        let mut keys = self.bindings(c);
        keys.retain(|k| *k != b);
        self.set(c, &keys);
    }

    pub fn reset(&mut self, c: Command) {
        let defaults: Vec<Binding> = c.defaults().iter().filter_map(|k| Binding::parse(k)).collect();
        for other in Command::ALL {
            if other == c {
                continue;
            }
            let mut keys = self.bindings(other);
            let before = keys.len();
            keys.retain(|k| !defaults.contains(k));
            if keys.len() != before {
                self.set(other, &keys);
            }
        }
        self.0.remove(&c);
    }

    pub fn reset_all(&mut self) {
        self.0.clear();
    }

    /// The command a key press runs, among `among`.
    pub fn command(&self, key: Key, m: Modifiers, among: &[Command]) -> Option<Command> {
        among.iter().copied().find(|c| self.bindings(*c).iter().any(|b| b.matches(key, m)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_parse() {
        let k = Keymap::default();
        for c in Command::ALL {
            assert_eq!(k.bindings(c).len(), c.defaults().len(), "{c:?}");
        }
        let shift = Modifiers { shift: true, ..Default::default() };
        assert_eq!(k.command(Key::Space, shift, &Command::ALL), Some(Command::StepUp));
        assert_eq!(k.command(Key::Space, Modifiers::NONE, &Command::ALL), Some(Command::StepDown));
        assert_eq!(k.command(Key::Escape, Modifiers::NONE, &Command::ALL), None);
    }

    #[test]
    fn rebinding_moves_keys_and_round_trips() {
        let mut k = Keymap::default();
        let s = Binding::parse("S").unwrap();
        k.add(Command::StepDown, s);
        assert!(!k.bindings(Command::Settings).contains(&s));
        assert!(k.bindings(Command::StepDown).contains(&s));
        let json = serde_json::to_string(&k).unwrap();
        let back: Keymap = serde_json::from_str(&json).unwrap();
        assert_eq!(back, k);
        k.remove(Command::StepDown, s);
        assert!(k.is_default(Command::StepDown));
        assert_eq!(Binding::parse("Ctrl+Shift+O").unwrap().to_string(), "Ctrl+Shift+O");
        assert!(Binding::parse("Escape").is_none());
    }
}

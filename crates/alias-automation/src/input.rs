//! Input as the UI sees it, after the app has mapped its platform's
//! events. Every event carries its origin, so controls that grant access
//! can refuse anything but hardware input.

/// Where an input event came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A person, through the compositor.
    Hardware,
    /// The control socket.
    Automation,
}

/// The keys the UI acts on. Shells map their keysyms to these; anything
/// else arrives as `Char` or isn't sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Tab,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    Enter,
    Space,
    Escape,
    /// Deletes the character before a text field's caret, or its
    /// selection (with Ctrl, back to the word's start).
    Backspace,
    /// Deletes the character after the caret, or the selection (with
    /// Ctrl, to the word's end).
    Delete,
    /// A character key, lower case for letters.
    Char(char),
}

/// Modifiers held with a key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub logo: bool,
}

impl Mods {
    pub const NONE: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: false,
        logo: false,
    };
    pub const CTRL: Mods = Mods {
        ctrl: true,
        shift: false,
        alt: false,
        logo: false,
    };
    pub const SHIFT: Mods = Mods {
        ctrl: false,
        shift: true,
        alt: false,
        logo: false,
    };
}

/// A pointer button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Other,
}

/// What happened. Positions are logical pixels from the window's top left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EventKind {
    KeyPress {
        key: Key,
        mods: Mods,
    },
    /// A character the keyboard typed, as its layout makes it (capitals,
    /// accents, dead keys composed). An app can use it instead of the key
    /// press while a text field has focus. Automation never sends it.
    Text(char),
    PointerMotion {
        x: f32,
        y: f32,
    },
    PointerPress {
        x: f32,
        y: f32,
        button: Button,
        /// 1 for a click, 2 for the second press of a double click, 3
        /// (and on) for a triple. The app counts a person's: presses
        /// of the same button close together in time and place.
        clicks: u8,
    },
    PointerRelease {
        x: f32,
        y: f32,
        button: Button,
    },
    PointerLeave,
    /// Scrolling, in logical pixels: positive moves the content up.
    Scroll {
        x: f32,
        y: f32,
        dy: f32,
    },
}

/// One input event and where it came from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Event {
    pub origin: Origin,
    pub kind: EventKind,
}

impl Event {
    pub fn hardware(kind: EventKind) -> Self {
        Self {
            origin: Origin::Hardware,
            kind,
        }
    }
}

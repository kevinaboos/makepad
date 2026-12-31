use {
    crate::{area::Area, event::finger::KeyModifiers, window::WindowId},
    std::cell::RefCell,
    std::rc::Rc,
};

pub use makepad_studio_protocol::{
    CharOffset, FullTextState, ImeAction, ImeActionEvent, KeyCode, KeyEvent, TextInputEvent,
};

#[derive(Default)]
pub struct CxKeyboard {
    pub(crate) prev_key_focus: Area,
    pub(crate) next_key_focus: Area,
    pub(crate) key_focus: Area,
    /// Whether the user gave `key_focus` its focus, e.g., with a press or Tab, rather than code.
    pub(crate) is_key_focus_from_user: bool,
    pub(crate) is_prev_key_focus_from_user: bool,
    pub(crate) is_next_key_focus_from_user: bool,
    /// The key focus that each window had when it lost focus, and whether the user gave it, to restore later.
    /// It's kept here so that it follows redraws like `key_focus` does, see [`Self::update_area`].
    pub(crate) parked_key_focus: Vec<(WindowId, Area, bool)>,
    #[allow(dead_code)]
    pub(crate) keys_down: Vec<KeyEvent>,
    pub(crate) text_ime_dismissed: bool,
    /// Whether a hide of the soft keyboard is waiting for the last finger to lift.
    pub(crate) is_text_ime_hide_deferred: bool,
    /// Whether that hide was cancelled while the key focus was changing, see `Cx::cancel_text_ime_hide`.
    pub(crate) is_text_ime_hide_cancelled: bool,
    pub(crate) has_physical_keyboard: bool,
    /// The soft keyboard's height from the latest `VirtualKeyboard` event, or 0 once it's hiding.
    pub(crate) virtual_keyboard_height: f64,
}

impl CxKeyboard {
    pub fn has_physical_keyboard(&self) -> bool {
        self.has_physical_keyboard
    }

    pub fn virtual_keyboard_height(&self) -> f64 {
        self.virtual_keyboard_height
    }

    pub fn modifiers(&self) -> KeyModifiers {
        if let Some(key) = self.keys_down.first() {
            key.modifiers
        } else {
            Default::default()
        }
    }

    pub fn set_key_focus(&mut self, focus_area: Area) {
        self.text_ime_dismissed = false;
        self.next_key_focus = focus_area;
        self.is_next_key_focus_from_user = false;
    }

    /// Like [`Self::set_key_focus`], for focus the user gave, e.g., by pressing on `focus_area` or tabbing to it.
    pub fn set_key_focus_from_user(&mut self, focus_area: Area) {
        self.set_key_focus(focus_area);
        self.is_next_key_focus_from_user = true;
    }

    pub fn key_focus(&self) -> Area {
        self.key_focus
    }

    pub fn revert_key_focus(&mut self) {
        self.next_key_focus = self.prev_key_focus;
        self.is_next_key_focus_from_user = self.is_prev_key_focus_from_user;
    }

    pub fn has_key_focus(&self, focus_area: Area) -> bool {
        self.key_focus == focus_area
    }

    /// Whether `focus_area` has key focus that the user gave it, rather than code.
    pub fn has_key_focus_from_user(&self, focus_area: Area) -> bool {
        self.key_focus == focus_area && self.is_key_focus_from_user
    }

    pub fn set_text_ime_dismissed(&mut self) {
        self.text_ime_dismissed = true;
    }

    pub fn reset_text_ime_dismissed(&mut self) {
        self.text_ime_dismissed = false;
    }

    /// Takes the key focus away as `window` loses focus, and keeps it for [`Self::unpark_key_focus`].
    pub fn park_key_focus(&mut self, window: WindowId) {
        // If we're told twice, there's nothing new to keep, unless something took the key focus since.
        if self.next_key_focus.is_empty() && self.parked_key_focus.iter().any(|(id, ..)| *id == window) {
            return;
        }
        self.parked_key_focus.retain(|(id, ..)| *id != window);
        self.parked_key_focus.push((window, self.key_focus, self.is_key_focus_from_user));
        self.set_key_focus(Area::Empty);
    }

    /// Gives the key focus back that `window` had when it lost focus.
    pub fn unpark_key_focus(&mut self, window: WindowId) {
        if let Some(index) = self.parked_key_focus.iter().position(|(id, ..)| *id == window) {
            let (_, area, is_from_user) = self.parked_key_focus.remove(index);
            self.set_key_focus(area);
            self.is_next_key_focus_from_user = is_from_user;
        }
    }

    pub(crate) fn update_area(&mut self, old_area: Area, new_area: Area) {
        for (_, parked, _) in &mut self.parked_key_focus {
            if *parked == old_area {
                *parked = new_area
            }
        }
        if self.key_focus == old_area {
            self.key_focus = new_area
        }
        if self.prev_key_focus == old_area {
            self.prev_key_focus = new_area
        }
        if self.next_key_focus == old_area {
            self.next_key_focus = new_area
        }
    }

    pub(crate) fn cycle_key_focus_changed(&mut self) -> Option<(Area, Area)> {
        if self.next_key_focus != self.key_focus {
            self.prev_key_focus = self.key_focus;
            self.is_prev_key_focus_from_user = self.is_key_focus_from_user;
            self.key_focus = self.next_key_focus;
            self.is_key_focus_from_user = self.is_next_key_focus_from_user;
            return Some((self.prev_key_focus, self.key_focus));
        }
        None
    }

    #[allow(dead_code)]
    pub fn is_key_down(&mut self, key_code: KeyCode) -> bool {
        self.keys_down.iter().any(|k| k.key_code == key_code)
    }

    #[allow(dead_code)]
    pub(crate) fn process_key_down(&mut self, key_event: KeyEvent) {
        if self
            .keys_down
            .iter()
            .any(|k| k.key_code == key_event.key_code)
        {
            return;
        }
        self.keys_down.push(key_event);
    }

    #[allow(dead_code)]
    pub(crate) fn process_key_up(&mut self, key_event: KeyEvent) {
        if let Some(pos) = self
            .keys_down
            .iter()
            .position(|k| k.key_code == key_event.key_code)
        {
            self.keys_down.remove(pos);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn set_physical_keyboard_state(&mut self, connected: bool) {
        self.has_physical_keyboard = connected;
    }

    #[allow(dead_code)]
    pub(crate) fn update_physical_keyboard_state(
        &mut self,
        connected: bool,
    ) -> Option<PhysicalKeyboardEvent> {
        if self.has_physical_keyboard == connected {
            return None;
        }
        self.has_physical_keyboard = connected;
        Some(PhysicalKeyboardEvent { connected })
    }
}

#[derive(Clone, Debug)]
pub struct KeyFocusEvent {
    pub prev: Area,
    pub focus: Area,
}

#[derive(Clone, Debug)]
pub struct TextClipboardEvent {
    pub response: Rc<RefCell<Option<String>>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysicalKeyboardEvent {
    pub connected: bool,
}

/// Event for replacing a specific range of text
#[derive(Clone, Debug)]
pub struct TextRangeReplaceEvent {
    /// Start index (in characters, not bytes) of range to replace
    pub start: usize,
    /// End index (in characters, not bytes) of range to replace
    pub end: usize,
    /// Text to insert at the range
    pub text: String,
    /// Text that the platform saw in the replaced range before editing.
    ///
    /// Used to reject or re-anchor stale autocorrection ranges.
    pub replaced_text: Option<String>,
    /// If the range no longer matches, treat this as ordinary text input.
    pub fallback_to_insert: bool,
}

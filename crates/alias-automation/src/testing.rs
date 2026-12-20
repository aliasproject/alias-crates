//! For tests only (feature `test-support`): a stand-in app to test the
//! server with, and (on Linux) `session`, a throwaway headless session to
//! test a real app in.

use crate::geometry::Rect;
use crate::host::{Answer, Frame, Handled, Host, Prompt, PromptId};
use crate::input::{EventKind, Key, Mods};
use crate::json::Value;
use crate::protocol::ActionInfo;
use crate::tree::{Node, Role, ScreenTree};

#[cfg(target_os = "linux")]
pub mod session;

/// The label a stand-in app's badge has while a program is connected, and
/// once requests are paused.
pub const BADGE: &str = "Automation connected";
pub const BADGE_PAUSED: &str = "Automation requests paused";

/// A small app with no window: a page with one text field, a few actions,
/// an approval prompt and a badge.
#[derive(Default)]
pub struct StandIn {
    /// The field has keyboard focus (Tab gives it).
    pub focused: bool,
    /// The field is a password field.
    pub secret: bool,
    /// What's in it.
    pub text: String,
    /// How often `page.next` ran.
    pub pages: usize,
    /// Its drawing comes up a row short, as a broken app's might.
    pub short: bool,
    /// It has work pending or a change not drawn yet: not settled.
    pub busy: bool,
    prompt: Option<Up>,
    prompts: u64,
    answer: Option<(PromptId, Answer)>,
    badge: (bool, bool),
}

/// The prompt that's up.
struct Up {
    id: PromptId,
    prompt: Prompt,
    armed: bool,
    /// Focus is on Allow. It starts on Deny.
    allow: bool,
}

impl StandIn {
    pub const WIDTH: usize = 1280;
    pub const HEIGHT: usize = 800;
    const FIELD: Rect = Rect::new(100.0, 100.0, 400.0, 40.0);

    /// A key from a person, the only input the prompt takes, and that only
    /// once it's armed.
    pub fn person(&mut self, key: Key) {
        let Some(up) = &mut self.prompt else {
            self.key(key, Mods::NONE);
            return;
        };
        if !up.armed {
            return;
        }
        let answer = match key {
            Key::Tab => {
                up.allow = !up.allow;
                return;
            }
            Key::End => {
                up.allow = true;
                return;
            }
            Key::Enter | Key::Space if up.allow => Answer::Allow,
            Key::Enter | Key::Space | Key::Escape => Answer::Deny,
            _ => return,
        };
        self.answer = Some((up.id, answer));
        self.prompt = None;
    }

    fn key(&mut self, key: Key, mods: Mods) -> Option<&'static str> {
        match key {
            Key::Char('n') if mods.ctrl => {
                self.pages += 1;
                return Some("page.next");
            }
            Key::Tab => self.focused = true,
            Key::Char(c) if self.focused && mods.shift => self.text.extend(c.to_uppercase()),
            Key::Char(c) if self.focused => self.text.push(c),
            Key::Space if self.focused => self.text.push(' '),
            _ => {}
        }
        None
    }
}

impl Host for StandIn {
    fn actions(&self) -> Vec<ActionInfo> {
        let action = |name, takes_arg, available| ActionInfo {
            name,
            takes_arg,
            available,
        };
        vec![
            action("page.next", false, true),
            action("page.open", true, true),
            action("page.print", false, false),
        ]
    }

    fn run(&mut self, name: &'static str, arg: Option<usize>) -> bool {
        match name {
            "page.next" => self.pages += 1,
            "page.open" => self.pages = arg.unwrap_or(0),
            _ => return false,
        }
        true
    }

    fn input(&mut self, event: EventKind) -> Handled {
        Handled::App(match event {
            EventKind::KeyPress { key, mods } => self.key(key, mods),
            EventKind::PointerPress { x, y, .. } => {
                self.focused = Self::FIELD.contains(x, y);
                None
            }
            _ => None,
        })
    }

    fn focus_is_secret(&mut self) -> bool {
        self.secret && self.focused
    }

    fn tree(&mut self) -> ScreenTree {
        let whole = Rect::new(0.0, 0.0, Self::WIDTH as f32, Self::HEIGHT as f32);
        let mut nodes = vec![Node::new(Role::Window, "Stand-in".into(), whole, None)];
        let role = if self.secret {
            Role::PasswordField
        } else {
            Role::TextField
        };
        let mut field = Node::new(role, "Field".into(), Self::FIELD, Some(0));
        field.focusable = true;
        field.focused = self.focused;
        field.secret = self.secret;
        field.value = Some(self.text.clone());
        nodes.push(field);
        if let Some(up) = &self.prompt {
            let label = format!("Allow {} to control Stand-in?", up.prompt.name);
            let dialog = nodes.len();
            nodes.push(Node::new(Role::Dialog, label, whole, Some(0)));
            for (label, x, focused) in [("Deny", 700.0, !up.allow), ("Allow", 800.0, up.allow)] {
                let at = Rect::new(x, 500.0, 80.0, 40.0);
                let mut n = Node::new(Role::Button, label.into(), at, Some(dialog));
                n.focusable = true;
                n.focused = focused;
                n.hardware_only = true;
                nodes.push(n);
            }
        }
        for (on, label) in [(self.badge.0, BADGE), (self.badge.1, BADGE_PAUSED)] {
            if on {
                nodes.push(Node::new(
                    Role::Status,
                    label.into(),
                    Rect::default(),
                    Some(0),
                ));
            }
        }
        ScreenTree { nodes }
    }

    fn screenshot(&mut self) -> Frame {
        Frame {
            width: Self::WIDTH,
            height: Self::HEIGHT,
            scale: 1.0,
            bgra: [0x10, 0x20, 0x30, 0xff]
                .repeat(Self::WIDTH * (Self::HEIGHT - usize::from(self.short))),
            secrets: if self.secret {
                vec![Self::FIELD]
            } else {
                Vec::new()
            },
            fill: 0x00ff_0000,
        }
    }

    fn state_schema(&self) -> Option<&'static str> {
        Some("stand-in.state/1")
    }

    fn state(&mut self) -> Value {
        let now = crate::log::timestamp(crate::clock::now());
        Value::Obj(vec![
            ("pages".into(), Value::Num(self.pages as f64)),
            ("now".into(), Value::Str(now)),
        ])
    }

    fn settled(&mut self) -> bool {
        !self.busy
    }

    fn ask(&mut self, prompt: Prompt) -> PromptId {
        self.answer = None;
        self.prompts += 1;
        let id = PromptId(self.prompts);
        self.prompt = Some(Up {
            id,
            prompt,
            armed: false,
            allow: false,
        });
        id
    }

    fn arm_prompt(&mut self) {
        if let Some(up) = &mut self.prompt {
            up.armed = true;
        }
    }

    fn cancel_prompt(&mut self) {
        self.prompt = None;
        self.answer = None;
    }

    fn prompting(&self) -> bool {
        self.prompt.is_some()
    }

    fn take_answer(&mut self, id: PromptId) -> Option<Answer> {
        match self.answer.take() {
            Some((of, answer)) if of == id => Some(answer),
            _ => None,
        }
    }

    fn set_badge(&mut self, connected: bool, paused: bool) {
        self.badge = (connected, paused);
    }
}

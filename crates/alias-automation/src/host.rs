//! What an app gives the server: its actions, its screen, and somewhere to
//! ask a person. The server decides who may connect, what's asked, what's
//! logged and what's refused; the app only does what it's told here, on
//! its own UI thread.
//!
//! **The app's side of the safety rules:**
//! - Everything `input` gets is automation's. A control that grants access
//!   (the approval prompt, a "let agents control this app" setting, a
//!   security warning) refuses it, and says so in the tree
//!   (`Node::hardware_only`).
//! - `actions` lists nothing that grants access, such as allowing a
//!   program or turning this on: `run` would do it for anyone connected.
//! - The prompt takes only a person's input, and none before `arm_prompt`,
//!   so a key that was on its way when it appeared can't answer it.
//! - Passwords are `secret` nodes in the tree, rectangles in
//!   `Frame::secrets`, counted by `focus_is_secret`, and never in `state`.

use crate::geometry::Rect;
use crate::image::Rgb;
use crate::input::EventKind;
use crate::json::Value;
use crate::protocol::ActionInfo;
use crate::tree::ScreenTree;

/// The app, as the server sees it.
pub trait Host {
    /// Every named action: the one list the app's shortcuts and controls
    /// use too, so `run` can't drift from what a person can do.
    fn actions(&self) -> Vec<ActionInfo>;

    /// Runs the action `name` (always one from `actions`, with an `arg`
    /// exactly when it takes one). False: it isn't available now.
    fn run(&mut self, name: &'static str, arg: Option<usize>) -> bool;

    /// One input event, handled as a person's would be but marked as
    /// automation's.
    fn input(&mut self, event: EventKind) -> Handled;

    /// Whether the next key would go into a password field. Asked before
    /// every key: the log gets a count of those, never the keys.
    fn focus_is_secret(&mut self) -> bool;

    /// What's on screen now. The server blanks secret nodes.
    fn tree(&mut self) -> ScreenTree;

    /// The app's own drawing, as it is now. The server paints
    /// `Frame::secrets` over.
    fn screenshot(&mut self) -> Frame;

    /// The name of the schema `state` follows, like `my-app.state/1`.
    /// None (the default): this app has no `state`, and `ping` doesn't
    /// list it.
    fn state_schema(&self) -> Option<&'static str> {
        None
    }

    /// What the app is doing, in short. Nothing secret, and nothing typed.
    /// Called only when there's a `state_schema`.
    fn state(&mut self) -> Value {
        Value::Null
    }

    /// Whether the app has settled: its last change is drawn, and no work
    /// it started is still pending. A `settle` request asks this, then
    /// asks again at every `Server::tick` until it's true or the request
    /// runs out of time. True (the default): an app that draws each change
    /// at once and runs nothing in the background is always settled.
    ///
    /// While this is false and `Server::settling` is true, the app draws
    /// its next frame, and calls `Server::tick` after each frame and when
    /// pending work ends.
    fn settled(&mut self) -> bool {
        true
    }

    /// Shows the approval prompt, not yet taking input. Its text is
    /// already safe to show (`text::printable`). The id comes back in
    /// `take_answer`, so each call gives a new one.
    fn ask(&mut self, prompt: Prompt) -> PromptId;

    /// From now on the prompt takes a person's input.
    fn arm_prompt(&mut self);

    /// Takes the prompt down unanswered: its client left.
    fn cancel_prompt(&mut self);

    /// Whether the approval prompt, or any other that only a person may
    /// answer, is up: `run` and input are refused meanwhile.
    fn prompting(&self) -> bool;

    /// The person's answer to the prompt `id`, once. An answer to an
    /// earlier prompt is dropped, never given for this one.
    fn take_answer(&mut self, id: PromptId) -> Option<Answer>;

    /// Shows whether an approved program is connected, and whether new
    /// requests are paused after too many denials. The person always sees
    /// it, and it's in the tree.
    fn set_badge(&mut self, connected: bool, paused: bool);
}

/// Where an input event went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handled {
    /// The app took it. The action it set off, if any.
    App(Option<&'static str>),
    /// It went on to another machine the app shows (a remote desktop, a
    /// terminal). Only counted in the log: what's typed there may be a
    /// password, and the app can't tell.
    Session,
}

/// A drawing of the window.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub width: usize,
    pub height: usize,
    /// Pixels per logical pixel.
    pub scale: f32,
    /// `width * height` pixels as B, G, R, A, top row first.
    pub bgra: Vec<u8>,
    /// Password fields and anything else not to be shown, in pixels.
    pub secrets: Vec<Rect>,
    /// What they're painted over with.
    pub fill: Rgb,
}

/// What the approval prompt asks about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    /// The program or script's file name, for the question.
    pub name: String,
    /// Its full paths, or the command line for inline code.
    pub detail: String,
    /// Whether a yes is remembered; if not, the prompt says it'll ask
    /// again.
    pub remember: bool,
    /// Not remembered because its script is named by a relative path: the
    /// prompt says to run it by its absolute path.
    pub relative_script: bool,
    /// Why it's asked every time, when there's a reason to give
    /// ("NODE_OPTIONS is set").
    pub reason: Option<String>,
}

/// Which prompt an answer is for: each `Host::ask` gives a new one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PromptId(pub u64);

/// How a person answered the prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Allow,
    Deny,
}

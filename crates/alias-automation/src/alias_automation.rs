//! Lets an agent or a test use an app as a person does, through a local
//! socket: read the screen tree, run actions by name, send input, take
//! screenshots and read the app's state. `automation.md` beside this crate
//! is the protocol and its safety rules.
//!
//! - The core (everything but `server` and `testing`) is std only and the
//!   same on every platform: the messages, the JSON they're in, who a
//!   client is from its command line, the approvals file, the log's lines,
//!   screenshots, the screen tree and the clock a test can fix.
//! - `server` (feature `server`, Linux) is the socket itself. The app
//!   implements `host::Host`, adds `Server::fd` to its event loop, and
//!   draws the approval prompt and the badge.
//! - `testing` (feature `test-support`) is for tests only: a stand-in app,
//!   and on Linux a throwaway session with a headless compositor.

pub mod clock;
pub mod config;
pub mod geometry;
pub mod host;
pub mod identity;
pub mod image;
pub mod input;
pub mod json;
pub mod log;
pub mod protocol;
#[cfg(all(feature = "server", target_os = "linux"))]
pub mod server;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
pub mod text;
pub mod tree;

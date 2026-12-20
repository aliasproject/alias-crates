//! Serving the control socket on the app's UI thread (Linux): its listener
//! and clients sit in one epoll set, whose single fd (`Server::fd`) the app
//! adds to its own event loop. Every socket is non-blocking, and every
//! buffer is bounded, so a slow or hostile client can never stall the UI or
//! grow its memory without limit.
//!
//! The app calls `ready` when the fd is readable, and `tick` after a
//! person's input, which may have answered the approval prompt. When
//! `stopped` turns true it drops the server, which removes the socket.
//!
//! - At most `MAX_CLIENTS` connections, approved or waiting; more are
//!   refused at once.
//! - A request line is at most `protocol::MAX_LINE`; a longer one is
//!   answered with an error and the client disconnected.
//! - A client's queued answers past `OUT_SOFT` pause it: nothing more is
//!   read from it until it reads what's queued. One screenshot can sit on
//!   top, so a client holds at most `OUT_SOFT` plus one screenshot. A client
//!   that reads none of its answers for `WRITE_STALL` while the socket is
//!   full is closed.
//! - Answering a screenshot briefly holds two images: the drawn buffer and
//!   its RGBA copy, then the RGBA copy and its PNG (each about 33 MB at
//!   3840×2160; `image::png` writes straight into the PNG, with no other
//!   buffer). With every client's screenshot queued, that's about
//!   `MAX_CLIENTS` + 1 images at most.
//! - A client waiting for approval is never read from: it gets its state
//!   and nothing else until a person answers. At most `MAX_WAITING` wait
//!   at once, so the other places stay free for approved programs; one
//!   that waits past `WAIT_DEADLINE` without its prompt showing is
//!   refused. The one being asked about waits as long as the person takes.
//! - A client that half-closes (shuts down writing) is still answered:
//!   only a full hang-up means it's gone. Before it's identified, while it
//!   waits, and once it's approved, it gets its state line and any answers
//!   before the connection closes.
//!
//! **Identity off the UI thread.** Reading who a client is goes through
//! `/proc`, which can block, so each new connection gets a short-lived
//! worker thread (at most `MAX_CLIENTS`, counted with the clients) that
//! runs `peer::read` and hands the result back through a channel and an
//! eventfd (`IDENT`) in the epoll set. Until then the client waits,
//! unanswered; past `IDENT_DEADLINE` it's refused. A worker that's late
//! keeps its place until it finishes, so workers stay bounded.
//!
//! One timerfd (`TIMER`) carries the server's deadlines, such as arming
//! the approval prompt `Options::prompt_arming` after it appears. It's armed
//! only while a deadline is pending, so an idle server never wakes.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::config::{self, Config};
use crate::host::{Answer, Handled, Host, Prompt, PromptId};
use crate::image;
use crate::input::EventKind;
use crate::log::Entry;
use crate::protocol::{self, Gesture, ImageFormat, Request, State};
use crate::text::printable;
use rustix::event::Timespec;
use rustix::event::epoll::{self, EventData, EventFlags};
use rustix::time::{
    Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, timerfd_create, timerfd_settime,
};

pub mod files;
pub mod logfile;
pub mod peer;
pub mod socket;

use logfile::Log;
use peer::Who;
use socket::Socket;

/// The epoll tokens of the listener and the deadline timer; clients are
/// `CLIENT_BASE + slot`, with the client's serial above `SERIAL`: an event
/// that was already collected for one that left never reaches the client
/// that took its place.
const LISTEN: u64 = 3;
const TIMER: u64 = 4;
const IDENT: u64 = 5;
const CLIENT_BASE: u64 = 16;
const SERIAL: u32 = 8;

/// How long a new client's identity may take to read before it's
/// refused.
const IDENT_DEADLINE: Duration = Duration::from_secs(3);

/// Reads who a peer is: `peer::read`, or the tests' stand-in.
type Identify = fn(std::os::fd::BorrowedFd, i32) -> Result<peer::Process, String>;

/// A connection whose identity a worker is reading.
struct Pending {
    /// None once it's been refused for taking too long; the place is kept
    /// until the worker finishes.
    stream: Option<UnixStream>,
    pid: i32,
    deadline: Instant,
}

/// A worker's answer: its slot, and what it read.
type Identified = (usize, Result<peer::Process, String>);

/// Connections at once, approved or waiting.
pub const MAX_CLIENTS: usize = 4;

/// Clients waiting for approval at once: the rest of `MAX_CLIENTS` stays
/// free for approved programs.
pub const MAX_WAITING: usize = 2;

/// How long a client may wait for its prompt to show before it's
/// refused. Once it shows, it waits for the person.
const WAIT_DEADLINE: Duration = Duration::from_secs(30);
const WAITED_TOO_LONG: &str = "it waited too long for its approval prompt";

/// How long a client with answers queued may go without reading any
/// before it's closed.
const WRITE_STALL: Duration = Duration::from_secs(30);

/// Queued answers past this pause a client's requests.
pub const OUT_SOFT: usize = 1 << 20;

/// Bytes read from a client per wake: other sources get a turn.
const READ_CHUNK: usize = 64 * 1024;

/// Connections accepted per wake.
const ACCEPT_BURST: usize = 16;

/// After an accept error (out of fds, say), the listener sits out of the
/// epoll set this long, or until a client closes: it stays readable, and
/// would spin the loop.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(250);

/// Denials in a run after which unapproved clients are refused without a
/// prompt, until the app restarts: a program can't wear a person down
/// with prompts.
pub const MAX_DENIALS: usize = 3;

/// What the app says about itself, and how it was started.
#[derive(Clone, Debug)]
pub struct Options {
    /// The app's short name, which its executable has too: the socket is
    /// `<app>-<pid>.sock`, and its config and log are in folders of this
    /// name.
    pub app: &'static str,
    /// Its name as a person knows it.
    pub title: &'static str,
    pub version: &'static str,
    /// A test session (`--headless`): pre-approvals from the scratch
    /// config are honoured, the clock can be set, and nothing is ever
    /// asked or stored.
    pub headless: bool,
    /// The scratch config (`--config`) of a headless run, refused if it's
    /// the real one by any route. Otherwise leave it None: the config is
    /// the app's own (`files::config_path`).
    pub config: Option<PathBuf>,
    /// How long after the approval prompt shows before it takes input, so
    /// a key already on its way can't answer it. Use at least 500 ms.
    pub prompt_arming: Duration,
}

struct Client {
    stream: UnixStream,
    who: Who,
    approved: bool,
    /// Order of arrival, for the prompt queue.
    serial: u64,
    inbuf: Vec<u8>,
    out: VecDeque<Vec<u8>>,
    /// Bytes of `out[0]` already sent.
    out_off: usize,
    out_len: usize,
    /// No more requests: the peer stopped writing and everything it sent
    /// was read, or it's being sent away. Dropped once its answers are
    /// out.
    closing: bool,
    /// The peer half-closed while waiting or paused, with requests
    /// possibly still unread in the socket: they're read once it's
    /// approved and drained.
    eof: bool,
    /// Waiting for approval, its prompt not yet up: refused at this time.
    wait_until: Option<Instant>,
    /// Bytes written to it so far.
    sent: u64,
    /// Answers are queued and the socket is full: when it's closed unless
    /// it reads some, and `sent` when that was set. None while nothing is
    /// held up, so an idle client sets no timer.
    stall: Option<(Instant, u64)>,
    /// A `settle` waiting for the app: nothing more is read from this
    /// client until it's answered, so answers stay in order.
    settle: Option<Settling>,
}

/// A `settle` request that hasn't been answered yet.
struct Settling {
    id: Option<u64>,
    since: Instant,
    /// When it's answered unsettled.
    until: Instant,
}

impl Client {
    fn queue(&mut self, bytes: Vec<u8>) {
        self.out_len += bytes.len();
        self.out.push_back(bytes);
    }

    fn token(&self, slot: usize) -> EventData {
        EventData::new_u64(self.serial << SERIAL | (CLIENT_BASE + slot as u64))
    }

    fn interest(&self) -> EventFlags {
        let mut f = EventFlags::empty();
        if self.out_len > 0 {
            f |= EventFlags::OUT;
        }
        if !self.closing {
            if !self.eof {
                f |= EventFlags::RDHUP;
            }
            if self.approved && self.out_len <= OUT_SOFT && self.settle.is_none() {
                f |= EventFlags::IN;
            }
        }
        f
    }

    /// Sends what the socket takes now. Err: the peer is gone.
    fn flush(&mut self) -> io::Result<()> {
        while let Some(front) = self.out.front() {
            match self.stream.write(&front[self.out_off..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    self.sent += n as u64;
                    self.out_off += n;
                    self.out_len -= n;
                    if self.out_off == front.len() {
                        self.out.pop_front();
                        self.out_off = 0;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn has_line(&self) -> bool {
        self.inbuf.contains(&b'\n')
    }
}

/// A timerfd armed for the earliest pending deadline, and disarmed when
/// there's none.
struct Timer {
    app: &'static str,
    fd: OwnedFd,
    set: Option<Instant>,
}

impl Timer {
    fn new(app: &'static str) -> io::Result<Timer> {
        let fd = timerfd_create(
            TimerfdClockId::Monotonic,
            TimerfdFlags::CLOEXEC | TimerfdFlags::NONBLOCK,
        )?;
        Ok(Timer { app, fd, set: None })
    }

    /// Fires at `at`, or never.
    fn set(&mut self, at: Option<Instant>) {
        if at == self.set {
            return;
        }
        self.set = at;
        // A zero value disarms it, so a deadline that's due fires in 1 ns.
        let value = at.map_or(Duration::ZERO, |at| {
            at.saturating_duration_since(Instant::now())
                .max(Duration::from_nanos(1))
        });
        let spec = |d: Duration| Timespec {
            tv_sec: d.as_secs() as _,
            tv_nsec: d.subsec_nanos() as _,
        };
        let spec = Itimerspec {
            it_interval: spec(Duration::ZERO),
            it_value: spec(value),
        };
        if let Err(e) = timerfd_settime(&self.fd, TimerfdTimerFlags::empty(), &spec) {
            eprintln!("{}: automation timer: {e}", self.app);
        }
    }

    /// Takes the expiry, so the fd isn't readable again until the next.
    fn fired(&mut self) {
        let mut count = [0u8; 8];
        let _ = rustix::io::read(&self.fd, &mut count);
        self.set = None;
    }
}

/// The control socket and its clients.
pub struct Server {
    app: &'static str,
    title: &'static str,
    version: &'static str,
    prompt_arming: Duration,
    /// Everything below that's waited on; `fd` is this.
    ep: OwnedFd,
    /// None once automation stopped: the file is gone, and a connect fails.
    socket: Option<Socket>,
    path: PathBuf,
    clients: Vec<Option<Client>>,
    config: Config,
    /// Where approvals are appended; None in a headless run.
    store: Option<PathBuf>,
    headless: bool,
    /// Programs a person said no to in this run: not asked again.
    denied: Vec<String>,
    /// Denials in this run; at `MAX_DENIALS` requests are paused.
    denials: usize,
    paused: bool,
    /// The log can't be written: nothing is served for the rest of the run.
    stopped: bool,
    /// Connections being identified, by worker slot.
    pending: Vec<Option<Pending>>,
    /// Workers send here, then bump `ident_fd`.
    ident_tx: mpsc::Sender<Identified>,
    ident_rx: mpsc::Receiver<Identified>,
    ident_fd: Arc<OwnedFd>,
    identify: Identify,
    ident_deadline: Duration,
    /// The client the prompt is up for.
    prompt: Option<usize>,
    /// The id `Host::ask` gave that prompt: only its answer is applied.
    prompt_id: PromptId,
    /// When the prompt that's up starts taking input.
    arm_at: Option<Instant>,
    /// The listener is out of the epoll set after an accept error, until
    /// then (or until a client closes).
    relisten_at: Option<Instant>,
    timer: Timer,
    serial: u64,
    log: Log,
}

impl Server {
    /// Binds the socket. Ok(None): automation is off. An error means
    /// there's nowhere safe for the socket, the config or the log, and
    /// automation is off too: print it, and run on.
    ///
    /// Call it after the first frame, so start-up doesn't pay for it.
    pub fn start(opts: &Options) -> Result<Option<Server>, String> {
        let path = match (&opts.config, opts.headless) {
            (Some(scratch), true) => Some(files::check_scratch_config(
                scratch,
                &files::real_config_paths(opts.app),
            )?),
            (None, true) => None,
            (Some(_), false) => return Err("a config of its own needs a headless run".into()),
            (None, false) => files::config_path(opts.app),
        };
        let config = match &path {
            Some(p) => match files::read_config(p)? {
                Some(text) => {
                    let c = config::parse(&text);
                    for (line, problem) in &c.problems {
                        eprintln!("{}: {}:{line}: {problem}", opts.app, p.display());
                    }
                    c
                }
                None => Config::default(),
            },
            None => Config::default(),
        };
        // Off unless turned on, except in a test session: no socket at all.
        if !config.on(opts.headless) {
            return Ok(None);
        }
        let dir = socket::runtime_dir()?;
        socket::remove_stale(&dir, opts.app);
        let sock = socket::bind(&socket::path_for(&dir, opts.app, std::process::id()))
            .map_err(|e| format!("can't bind the control socket: {e}"))?;
        let log = Log::new(
            opts.app,
            Some(files::log_path(opts.app).ok_or(
                "there's nowhere for the automation log ($XDG_STATE_HOME or $HOME); automation is off",
            )?),
        );
        let store = (!opts.headless).then_some(path).flatten();
        Server::new(opts, sock, config, store, log)
            .map(Some)
            .map_err(|e| format!("can't watch the control socket: {e}"))
    }

    fn new(
        opts: &Options,
        socket: Socket,
        config: Config,
        store: Option<PathBuf>,
        log: Log,
    ) -> io::Result<Server> {
        let (ident_tx, ident_rx) = mpsc::channel();
        let server = Server {
            app: opts.app,
            title: opts.title,
            version: opts.version,
            prompt_arming: opts.prompt_arming,
            ep: epoll::create(epoll::CreateFlags::CLOEXEC)?,
            path: socket.path.clone(),
            socket: Some(socket),
            clients: (0..MAX_CLIENTS).map(|_| None).collect(),
            config,
            store,
            headless: opts.headless,
            denied: Vec::new(),
            denials: 0,
            paused: false,
            stopped: false,
            pending: (0..MAX_CLIENTS).map(|_| None).collect(),
            ident_tx,
            ident_rx,
            ident_fd: Arc::new(rustix::event::eventfd(
                0,
                rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
            )?),
            identify: peer::read,
            ident_deadline: IDENT_DEADLINE,
            prompt: None,
            prompt_id: PromptId::default(),
            arm_at: None,
            relisten_at: None,
            timer: Timer::new(opts.app)?,
            serial: 0,
            log,
        };
        server.watch()?;
        Ok(server)
    }

    /// The fd to wait on in the app's event loop, level-triggered: when
    /// it's readable, call `ready`. It never is while nothing happens.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.ep.as_fd()
    }

    /// What `ping` says this app can be asked. A name here is a promise:
    /// clients send only what's listed.
    fn caps(&self, host: &dyn Host) -> Vec<&'static str> {
        let mut caps = vec!["actions", "run", "tree", "screenshot", "input", "settle"];
        if host.state_schema().is_some() {
            caps.push("state");
        }
        if self.headless {
            caps.push("clock");
        }
        caps
    }

    fn pause_reason(&self) -> String {
        format!(
            "automation requests are paused after {MAX_DENIALS} denials; restart {} to be asked again",
            self.title
        )
    }

    /// Joins the epoll set: the listener, the timer and the workers' fd.
    fn watch(&self) -> io::Result<()> {
        self.listen()?;
        epoll::add(
            &self.ep,
            &self.timer.fd,
            EventData::new_u64(TIMER),
            EventFlags::IN,
        )?;
        epoll::add(
            &self.ep,
            &*self.ident_fd,
            EventData::new_u64(IDENT),
            EventFlags::IN,
        )?;
        Ok(())
    }

    fn listen(&self) -> io::Result<()> {
        if let Some(s) = &self.socket {
            let token = EventData::new_u64(LISTEN);
            epoll::add(&self.ep, &s.listener, token, EventFlags::IN)?;
        }
        Ok(())
    }

    /// Takes the listener out of the epoll set.
    fn unlisten(&self) {
        if let Some(s) = &self.socket {
            let _ = epoll::delete(&self.ep, &s.listener);
        }
    }

    /// Sets the timer for the earliest pending deadline.
    fn reschedule(&mut self) {
        let identifying = self
            .pending
            .iter()
            .flatten()
            .filter(|p| p.stream.is_some())
            .map(|p| p.deadline);
        let waiting = self
            .clients
            .iter()
            .flatten()
            .flat_map(|c| {
                [
                    c.wait_until,
                    c.stall.map(|(at, _)| at),
                    c.settle.as_ref().map(|s| s.until),
                ]
            })
            .flatten();
        let next = [self.arm_at, self.relisten_at]
            .into_iter()
            .flatten()
            .chain(identifying)
            .chain(waiting)
            .min();
        self.timer.set(next);
    }

    /// The timer fired: whatever is due now happens.
    fn deadlines(&mut self, host: &mut dyn Host) {
        self.timer.fired();
        let now = Instant::now();
        if self.arm_at.is_some_and(|at| at <= now) {
            self.arm_at = None;
            host.arm_prompt();
        }
        if self.relisten_at.is_some_and(|at| at <= now) {
            self.relisten();
        }
        for p in self.pending.iter_mut().flatten() {
            if p.deadline <= now
                && let Some(stream) = p.stream.take()
            {
                let why = "it couldn't be identified in time";
                self.log.refused(&format!("pid {}", p.pid), why);
                refuse(&stream, why);
                // Its worker holds the connection open too, until it ends.
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        }
        for slot in 0..MAX_CLIENTS {
            let Some(c) = self.clients[slot].as_mut() else {
                continue;
            };
            if c.stall.is_some_and(|(at, _)| at <= now) {
                self.log
                    .refused(&c.who.detail, "closed: it stopped reading its answers");
                self.drop_client(slot, host);
                continue;
            }
            if c.settle.as_ref().is_some_and(|s| s.until <= now) {
                self.end_settle(slot, false, host);
                continue;
            }
            if c.wait_until.is_some_and(|at| at <= now) {
                c.wait_until = None;
                if c.approved || c.closing || self.prompt == Some(slot) {
                    continue;
                }
                self.log.refused(&c.who.detail, WAITED_TOO_LONG);
                c.closing = true;
                c.queue(protocol::state(State::Refused, Some(WAITED_TOO_LONG)).into_bytes());
                self.service(slot, host);
            }
        }
        self.reschedule();
    }

    /// Takes the listener out of the epoll set for `ACCEPT_BACKOFF`.
    fn stop_listening(&mut self) {
        if self.relisten_at.is_none() {
            self.unlisten();
            self.relisten_at = Some(Instant::now() + ACCEPT_BACKOFF);
            self.reschedule();
        }
    }

    /// Puts the listener back after an accept error.
    fn relisten(&mut self) {
        if self.relisten_at.take().is_some() {
            let _ = self.listen();
            self.reschedule();
        }
    }

    /// The socket's path.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// `fd` is readable: whatever is ready now is handled. Never blocks.
    pub fn ready(&mut self, host: &mut dyn Host) {
        if self.stopped {
            return;
        }
        // Room for every source there can be. One left over, or ready
        // again, keeps `fd` readable.
        let mut events: Vec<epoll::Event> = Vec::with_capacity(MAX_CLIENTS + 3);
        let now = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let spare = rustix::buffer::spare_capacity(&mut events);
        if epoll::wait(&self.ep, spare, Some(&now)).is_err() {
            return;
        }
        for e in events {
            self.event(e.data.u64(), e.flags, host);
        }
    }

    fn event(&mut self, token: u64, flags: EventFlags, host: &mut dyn Host) {
        if !self.stopped {
            self.event_inner(token, flags, host);
            self.stop_if_unlogged(host);
        }
    }

    /// Whether automation stopped for the run (its log can't be written):
    /// the app drops the server, which removes the socket.
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// Fail closed: nothing runs unrecorded. When the log can't be
    /// written, every client is closed, the prompt taken down, and the
    /// listener and timer leave the epoll set.
    fn stop_if_unlogged(&mut self, host: &mut dyn Host) {
        if self.stopped || !self.log.failed() {
            return;
        }
        self.stopped = true;
        for p in self.pending.iter_mut().flatten() {
            if let Some(stream) = p.stream.take() {
                refuse(&stream, "automation stopped: its log can't be written");
            }
        }
        for c in self.clients.iter_mut().filter_map(Option::take) {
            let _ = epoll::delete(&self.ep, &c.stream);
            refuse(&c.stream, "automation stopped: its log can't be written");
        }
        if self.prompt.take().is_some() {
            host.cancel_prompt();
        }
        self.arm_at = None;
        self.relisten_at = None;
        self.reschedule();
        // Nothing is left to wake the app for, a worker that ends later
        // included; and with the socket gone, a connect fails at once.
        self.unlisten();
        self.socket = None;
        let _ = epoll::delete(&self.ep, &self.timer.fd);
        let _ = epoll::delete(&self.ep, &*self.ident_fd);
        host.set_badge(false, false);
        eprintln!(
            "{}: automation stopped for this run: its log can't be written",
            self.app
        );
    }

    fn event_inner(&mut self, token: u64, flags: EventFlags, host: &mut dyn Host) {
        if token == LISTEN {
            self.accept();
            return;
        }
        if token == TIMER {
            self.deadlines(host);
            return;
        }
        if token == IDENT {
            self.identified(host);
            return;
        }
        let slot = ((token & ((1 << SERIAL) - 1)) - CLIENT_BASE) as usize;
        let Some(Some(c)) = self.clients.get_mut(slot) else {
            return;
        };
        if c.serial != token >> SERIAL {
            return;
        }
        if flags.contains(EventFlags::ERR) {
            self.drop_client(slot, host);
            return;
        }
        if flags.contains(EventFlags::IN) && c.approved && !c.closing {
            let mut buf = vec![0u8; READ_CHUNK];
            match c.stream.read(&mut buf) {
                Ok(0) => c.closing = true,
                Ok(n) => c.inbuf.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    self.drop_client(slot, host);
                    return;
                }
            }
        } else if flags.intersects(EventFlags::HUP | EventFlags::RDHUP) {
            if !c.approved {
                if flags.contains(EventFlags::HUP) {
                    // A waiting client that left.
                    self.drop_client(slot, host);
                    return;
                }
                // Half-closed: it may still read its answer, and what it
                // sent is read once it's approved.
                c.eof = true;
            } else if c.settle.is_some() && flags.contains(EventFlags::HUP) {
                // Gone while held by a `settle`: nothing is left to answer,
                // and a hang-up stays ready until the client is dropped.
                self.drop_client(slot, host);
                return;
            } else if c.out_len > OUT_SOFT || c.settle.is_some() {
                // Paused, or held by a `settle`, so not reading: what it
                // sent before it closed may still be in the socket. Read
                // it once the answers drain or the app settles; a peer
                // that's gone fails the next write.
                c.eof = true;
            } else {
                // Reading, and nothing was left to read.
                c.closing = true;
            }
        }
        self.service(slot, host);
    }

    /// Answers what's buffered, sends what's queued, and updates the
    /// client's place in the epoll set, or drops it when it's done.
    fn service(&mut self, slot: usize, host: &mut dyn Host) {
        self.process(slot, host);
        let Some(c) = self.clients[slot].as_mut() else {
            return;
        };
        if c.flush().is_err() {
            self.drop_client(slot, host);
            return;
        }
        // Drained below the mark: answer what was held back.
        if c.approved && c.out_len <= OUT_SOFT && c.has_line() {
            self.process(slot, host);
            let c = self.clients[slot].as_mut().expect("still here");
            if c.flush().is_err() {
                self.drop_client(slot, host);
                return;
            }
        }
        let c = self.clients[slot].as_mut().expect("still here");
        if c.closing && c.out_len == 0 && c.settle.is_none() && !(c.approved && c.has_line()) {
            self.drop_client(slot, host);
            return;
        }
        // Held up: the deadline starts when the socket fills, and moves on
        // whenever the client reads some.
        let stall = match c.stall {
            _ if c.out_len == 0 => None,
            Some((at, sent)) if sent == c.sent => Some((at, sent)),
            _ => Some((Instant::now() + WRITE_STALL, c.sent)),
        };
        if stall != c.stall {
            c.stall = stall;
            self.reschedule();
        }
        let c = self.clients[slot].as_ref().expect("still here");
        let _ = epoll::modify(&self.ep, &c.stream, c.token(slot), c.interest());
    }

    fn accept(&mut self) {
        for _ in 0..ACCEPT_BURST {
            let Some(socket) = &self.socket else {
                return;
            };
            let stream = match socket.listener.accept() {
                Ok((s, _)) => s,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                // Out of fds and the like: the listener stays readable, so
                // it sits out a moment rather than spin the loop.
                Err(_) => {
                    self.stop_listening();
                    return;
                }
            };
            if stream.set_nonblocking(true).is_err() {
                continue;
            }
            let pid = match socket::peer(&stream) {
                Ok(pid) => pid,
                // Another user: closed without a word.
                Err(why) => {
                    self.log.refused("(unknown)", &why);
                    continue;
                }
            };
            self.identify_off_thread(stream, pid);
        }
    }

    /// Hands a new connection to a worker that reads who it is. Workers
    /// and clients together are at most `MAX_CLIENTS`.
    fn identify_off_thread(&mut self, stream: UnixStream, pid: i32) {
        let busy = self.clients.iter().flatten().count() + self.pending.iter().flatten().count();
        let slot = self.pending.iter().position(Option::is_none);
        let (Some(slot), true) = (slot, busy < MAX_CLIENTS) else {
            self.log.refused(&format!("pid {pid}"), "too many clients");
            refuse(&stream, "too many clients");
            return;
        };
        let Ok(theirs) = stream.try_clone() else {
            refuse(&stream, "can't identify it");
            return;
        };
        let tx = self.ident_tx.clone();
        let fd = Arc::clone(&self.ident_fd);
        let identify = self.identify;
        let spawned = std::thread::Builder::new()
            .name(format!("{}-identify", self.app))
            .spawn(move || {
                let result = identify(std::os::fd::AsFd::as_fd(&theirs), pid);
                drop(theirs);
                let _ = tx.send((slot, result));
                let _ = rustix::io::write(&*fd, &1u64.to_ne_bytes());
            });
        if spawned.is_err() {
            self.log
                .refused(&format!("pid {pid}"), "can't start a thread to identify it");
            refuse(&stream, "can't identify it");
            return;
        }
        self.pending[slot] = Some(Pending {
            stream: Some(stream),
            pid,
            deadline: Instant::now() + self.ident_deadline,
        });
        self.reschedule();
    }

    /// Workers finished: their clients are judged and admitted, or
    /// refused, and their places freed.
    fn identified(&mut self, host: &mut dyn Host) {
        let mut count = [0u8; 8];
        let _ = rustix::io::read(&*self.ident_fd, &mut count);
        while let Ok((slot, result)) = self.ident_rx.try_recv() {
            let Some(p) = self.pending[slot].take() else {
                continue;
            };
            // Refused already for taking too long.
            let Some(stream) = p.stream else {
                continue;
            };
            match result {
                // A peer that hung up while it was read (a stale-socket
                // check, say) isn't asked about.
                Ok(_) if hung_up(&stream) => {
                    self.log.refused(
                        &format!("pid {}", p.pid),
                        "it left before it was identified",
                    );
                }
                Ok(process) => {
                    let who = peer::judge(&process, self.app);
                    self.admit(stream, who, host);
                }
                Err(why) => {
                    self.log.refused(&format!("pid {}", p.pid), &why);
                    refuse(&stream, &why);
                }
            }
        }
        self.reschedule();
    }

    /// Takes in an identified client: refused, approved, or waiting for a
    /// person.
    fn admit(&mut self, stream: UnixStream, who: Who, host: &mut dyn Host) {
        if self.stopped {
            refuse(&stream, "automation stopped: its log can't be written");
            return;
        }
        let mut refused = |why: &str| {
            self.log.refused(&who.detail, why);
            refuse(&stream, why);
        };
        if let Some(why) = &who.refuse {
            refused(why);
            return;
        }
        let Some(slot) = self.clients.iter().position(Option::is_none) else {
            refused("too many clients");
            return;
        };
        let approved = if self.headless {
            // A headless run never asks: pre-approved or refused.
            if !who
                .harness_path
                .as_deref()
                .is_some_and(|p| self.config.preapproves(p))
            {
                refused("not pre-approved for this headless run");
                return;
            }
            true
        } else if who
            .approval
            .as_ref()
            .is_some_and(|a| self.config.approves(a))
        {
            true
        } else if self.paused {
            // Logged once, when the pause began.
            refuse(&stream, &self.pause_reason());
            return;
        } else if self.denied.contains(&who.detail) {
            refused("denied earlier in this run");
            return;
        } else if self
            .clients
            .iter()
            .flatten()
            .filter(|c| !c.approved && !c.closing)
            .count()
            >= MAX_WAITING
        {
            refused("too many clients waiting for approval");
            return;
        } else {
            false
        };
        self.serial += 1;
        let mut c = Client {
            stream,
            who,
            approved,
            serial: self.serial,
            inbuf: Vec::new(),
            out: VecDeque::new(),
            out_off: 0,
            out_len: 0,
            closing: false,
            eof: false,
            wait_until: (!approved).then(|| Instant::now() + WAIT_DEADLINE),
            sent: 0,
            stall: None,
            settle: None,
        };
        let state = if approved {
            State::Approved
        } else {
            State::Waiting
        };
        c.queue(protocol::state(state, None).into_bytes());
        // In the epoll set before anything is logged as connected.
        if let Err(e) = epoll::add(&self.ep, &c.stream, c.token(slot), c.interest()) {
            let why = format!("can't watch its connection: {e}");
            self.log.refused(&c.who.detail, &why);
            refuse(&c.stream, &why);
            return;
        }
        self.log.write(&c.who.detail, &Entry::Connected);
        if approved {
            let how = if self.headless {
                "pre-approved for this headless run"
            } else {
                "approved before"
            };
            self.log.write(
                &c.who.detail,
                &Entry::Approved {
                    remembered: false,
                    how,
                },
            );
        }
        self.clients[slot] = Some(c);
        self.next_prompt(host);
        self.reschedule();
        self.service(slot, host);
    }

    /// "Automation connected" shows while an approved client is attached,
    /// and "Automation requests paused" once requests are paused.
    fn badge(&self, host: &mut dyn Host) {
        let connected = self.clients.iter().flatten().any(|c| c.approved);
        host.set_badge(connected, self.paused);
    }

    /// Shows the prompt for the longest-waiting client, if none is up.
    fn next_prompt(&mut self, host: &mut dyn Host) {
        self.badge(host);
        if self.prompt.is_some() {
            return;
        }
        let next = self
            .clients
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                c.as_ref()
                    .filter(|c| !c.approved && !c.closing)
                    .map(|c| (i, c))
            })
            .min_by_key(|(_, c)| c.serial)
            .map(|(i, _)| i);
        if let Some(slot) = next {
            let c = self.clients[slot].as_mut().expect("found above");
            // Its prompt is up: it waits for the person.
            c.wait_until = None;
            self.prompt_id = host.ask(Prompt {
                name: printable(&c.who.name),
                detail: printable(&c.who.detail),
                remember: c.who.approval.is_some(),
                relative_script: c.who.relative_script,
                reason: c.who.every_time.as_deref().map(printable),
            });
            self.prompt = Some(slot);
            self.arm_at = Some(Instant::now() + self.prompt_arming);
            self.reschedule();
        }
    }

    /// After input: a person may have answered the prompt. And while
    /// `settling`, after each frame and when pending work ends: the app
    /// may have settled.
    pub fn tick(&mut self, host: &mut dyn Host) {
        if !self.stopped {
            self.tick_inner(host);
            self.check_settled(host);
            self.stop_if_unlogged(host);
        }
    }

    /// Whether a client waits for the app to settle (`Host::settled`).
    pub fn settling(&self) -> bool {
        self.clients.iter().flatten().any(|c| c.settle.is_some())
    }

    /// Answers every waiting `settle` once the app has settled.
    fn check_settled(&mut self, host: &mut dyn Host) {
        if !self.settling() {
            return;
        }
        for slot in 0..MAX_CLIENTS {
            // Asked again for each: a client answered before may have run
            // something that left the app busy again.
            let waiting = self.clients[slot]
                .as_ref()
                .is_some_and(|c| c.settle.is_some());
            if waiting && host.settled() {
                self.end_settle(slot, true, host);
            }
        }
        self.reschedule();
    }

    /// Answers the client's `settle`, if it's waiting, and goes on with
    /// what it sent after.
    fn end_settle(&mut self, slot: usize, settled: bool, host: &mut dyn Host) {
        let Some(c) = self.clients[slot].as_mut() else {
            return;
        };
        let Some(s) = c.settle.take() else {
            return;
        };
        let waited = u64::try_from(s.since.elapsed().as_millis()).unwrap_or(u64::MAX);
        c.queue(protocol::settled(s.id, settled, waited).into_bytes());
        self.service(slot, host);
    }

    fn tick_inner(&mut self, host: &mut dyn Host) {
        // Only an answer to the prompt that's up counts: one to an earlier
        // prompt (its client left before it was taken) is dropped.
        let answer = host.take_answer(self.prompt_id);
        let (Some(answer), Some(slot)) = (answer, self.prompt) else {
            return;
        };
        self.prompt = None;
        self.arm_at = None;
        self.reschedule();
        if let Some(c) = self.clients[slot].as_mut() {
            match answer {
                Answer::Allow => {
                    c.approved = true;
                    c.wait_until = None;
                    let mut remembered = false;
                    if let (Some(store), Some(a)) = (&self.store, &c.who.approval) {
                        match append_approval(store, a) {
                            Ok(()) => remembered = true,
                            Err(e) => {
                                eprintln!("{}: can't remember the approval: {e}", self.app)
                            }
                        }
                        self.config.approved.push(a.clone());
                    }
                    self.log.write(
                        &c.who.detail,
                        &Entry::Approved {
                            remembered,
                            how: "by a person",
                        },
                    );
                    c.queue(protocol::state(State::Approved, None).into_bytes());
                }
                Answer::Deny => {
                    let detail = c.who.detail.clone();
                    self.denied.push(detail.clone());
                    self.denials += 1;
                    // Every client waiting with the same detail hears the
                    // same answer.
                    for other in 0..MAX_CLIENTS {
                        let Some(c) = self.clients[other].as_mut() else {
                            continue;
                        };
                        if c.approved || c.closing || c.who.detail != detail {
                            continue;
                        }
                        self.log.write(&c.who.detail, &Entry::Denied);
                        c.closing = true;
                        c.queue(protocol::state(State::Denied, None).into_bytes());
                        self.service(other, host);
                    }
                    if self.denials >= MAX_DENIALS && !self.paused {
                        self.pause(host);
                    }
                }
            }
            if self.clients[slot].is_some() {
                self.service(slot, host);
            }
        }
        self.next_prompt(host);
    }

    /// Too many denials: every client still waiting is refused, and so is
    /// every unapproved one after, until the app restarts.
    fn pause(&mut self, host: &mut dyn Host) {
        self.paused = true;
        self.log.write("(automation)", &Entry::Paused(MAX_DENIALS));
        let why = self.pause_reason();
        eprintln!("{}: {why}", self.app);
        if self.prompt.take().is_some() {
            self.arm_at = None;
            self.reschedule();
            host.cancel_prompt();
        }
        for slot in 0..MAX_CLIENTS {
            let Some(c) = self.clients[slot].as_mut() else {
                continue;
            };
            if c.approved || c.closing {
                continue;
            }
            c.closing = true;
            c.queue(protocol::state(State::Refused, Some(&why)).into_bytes());
            self.service(slot, host);
        }
        self.badge(host);
    }

    fn drop_client(&mut self, slot: usize, host: &mut dyn Host) {
        if let Some(c) = self.clients[slot].take() {
            let _ = epoll::delete(&self.ep, &c.stream);
            self.log.write(&c.who.detail, &Entry::Disconnected);
            // An fd came free.
            self.relisten();
            // Its deadlines (a `settle`'s, a stall's) go with it.
            self.reschedule();
        }
        if self.prompt == Some(slot) {
            self.prompt = None;
            self.arm_at = None;
            self.reschedule();
            host.cancel_prompt();
        }
        self.next_prompt(host);
    }

    /// Answers the client's complete request lines, until its queue passes
    /// `OUT_SOFT`.
    fn process(&mut self, slot: usize, host: &mut dyn Host) {
        loop {
            let Some(c) = self.clients[slot].as_mut() else {
                return;
            };
            if !c.approved || c.out_len > OUT_SOFT || c.settle.is_some() {
                return;
            }
            let Some(pos) = c.inbuf.iter().position(|b| *b == b'\n') else {
                if c.inbuf.len() >= protocol::MAX_LINE {
                    c.inbuf.clear();
                    c.closing = true;
                    let e = format!("a message is over {} bytes", protocol::MAX_LINE);
                    c.queue(protocol::error(None, &e).into_bytes());
                }
                return;
            };
            let line: Vec<u8> = c.inbuf.drain(..=pos).collect();
            if line.len() > protocol::MAX_LINE {
                c.inbuf.clear();
                c.closing = true;
                let e = format!("a message is over {} bytes", protocol::MAX_LINE);
                c.queue(protocol::error(None, &e).into_bytes());
                return;
            }
            let text = String::from_utf8_lossy(&line[..line.len() - 1]);
            let text = text.strip_suffix('\r').unwrap_or(&text);
            if text.trim().is_empty() {
                continue;
            }
            let who = c.who.detail.clone();
            let answer = self.answer(slot, &who, text, host);
            if let Some(c) = self.clients[slot].as_mut() {
                for a in answer {
                    c.queue(a);
                }
            }
        }
    }

    /// One request's answer: a line, or for a screenshot a line and the
    /// image. None yet for a `settle` the app isn't ready for: the
    /// client's `settle` holds it until it is.
    fn answer(&mut self, slot: usize, who: &str, line: &str, host: &mut dyn Host) -> Vec<Vec<u8>> {
        let parsed = protocol::parse(line);
        let id = parsed.id;
        let request = match parsed.request {
            Ok(r) => r,
            Err(e) => {
                self.log.write(who, &Entry::Error(&e));
                return vec![protocol::error(id, &e).into_bytes()];
            }
        };
        let blocked = "the approval prompt is up: only a person can answer it, and nothing else takes input until then";
        let one = |s: String| vec![s.into_bytes()];
        match request {
            Request::Ping => one(protocol::ping(
                id,
                self.app,
                self.version,
                &self.caps(host),
                self.headless,
            )),
            Request::Actions => one(protocol::actions(id, &host.actions())),
            Request::Run { action, arg } => {
                let name = match protocol::resolve(&host.actions(), &action, arg) {
                    Ok(name) => name,
                    Err(e) => {
                        self.log.write(who, &Entry::Error(&e));
                        return one(protocol::error(id, &e));
                    }
                };
                if host.prompting() {
                    self.log.write(who, &Entry::Error(blocked));
                    return one(protocol::error(id, blocked));
                }
                let ran = host.run(name, arg);
                self.log.write(who, &Entry::Ran { action: name, ran });
                one(protocol::ok(id, &format!("\"ran\":{ran}")))
            }
            Request::Input(input) => {
                if host.prompting() {
                    self.log.write(who, &Entry::Error(blocked));
                    return one(protocol::error(id, blocked));
                }
                // The same handling a person's input gets, marked as
                // automation's. Where each key goes decides whether the
                // log may hold it: focus is checked before every one, so
                // text that tabs into a password field is cut there.
                let mut chars = match &input.what {
                    Gesture::Text(t) => protocol::typed(t).collect(),
                    _ => Vec::new(),
                }
                .into_iter();
                let mut open = String::new();
                let mut hidden = 0;
                let mut session = 0;
                let mut ran: Vec<&str> = Vec::new();
                for &event in &input.events {
                    let key = matches!(event, EventKind::KeyPress { .. });
                    let typed = if key { chars.next() } else { None };
                    let secret = key && host.focus_is_secret();
                    match host.input(event) {
                        // Never logged but as a count: what's typed there
                        // may be a password.
                        Handled::Session => session += 1,
                        Handled::App(action) => {
                            if secret {
                                hidden += 1;
                            } else {
                                open.extend(typed);
                            }
                            ran.extend(action);
                        }
                    }
                }
                if session > 0 {
                    self.log.write(
                        who,
                        &Entry::Session {
                            gesture: &input.what,
                            events: session,
                        },
                    );
                }
                if session < input.events.len() || session == 0 {
                    self.log.write(
                        who,
                        &Entry::Input {
                            gesture: &input.what,
                            open: &open,
                            hidden,
                            ran: ran.first().copied(),
                        },
                    );
                }
                let mut list = String::new();
                for (i, name) in ran.iter().enumerate() {
                    if i > 0 {
                        list.push(',');
                    }
                    crate::json::write_str(&mut list, name);
                }
                one(protocol::ok(id, &format!("\"ran\":[{list}]")))
            }
            Request::State => {
                let Some(schema) = host.state_schema() else {
                    let e = "this app has no state";
                    self.log.write(who, &Entry::Error(e));
                    return one(protocol::error(id, e));
                };
                self.log.write(who, &Entry::Read("state"));
                one(protocol::app_state(id, schema, &host.state()))
            }
            Request::Clock(set) => {
                if !self.headless {
                    let e = "the clock can be set only in a --headless run";
                    self.log.write(who, &Entry::Error(e));
                    return one(protocol::error(id, e));
                }
                // First, so the line has the time it was set at.
                let to = crate::clock::target(set);
                let now = to / 1000;
                self.log.write(who, &Entry::Clock(now));
                crate::clock::fix(to);
                let now = crate::log::timestamp(now);
                one(protocol::ok(id, &format!("\"now\":\"{now}\"")))
            }
            // Not logged: it reads nothing and changes nothing.
            Request::Settle { timeout_ms } => {
                if host.settled() {
                    return one(protocol::settled(id, true, 0));
                }
                let since = Instant::now();
                if let Some(c) = self.clients[slot].as_mut() {
                    c.settle = Some(Settling {
                        id,
                        since,
                        until: since + Duration::from_millis(timeout_ms),
                    });
                }
                self.reschedule();
                Vec::new()
            }
            Request::Tree => {
                self.log.write(who, &Entry::Read("screen tree"));
                one(protocol::tree(id, &host.tree()))
            }
            Request::Screenshot(format) => {
                self.log.write(who, &Entry::Read("screenshot"));
                let mut f = host.screenshot();
                let (w, h) = (f.width, f.height);
                if f.bgra.len() != w * h * 4 {
                    let e = "the app's drawing isn't the size it says";
                    self.log.write(who, &Entry::Error(e));
                    return one(protocol::error(id, e));
                }
                image::redact(&mut f.bgra, w, h, &f.secrets, f.fill);
                let rgba = image::bgra_to_rgba(&f.bgra);
                drop(f.bgra);
                let bytes = match format {
                    ImageFormat::Rgba => rgba,
                    ImageFormat::Png => image::png(&rgba, w, h),
                };
                vec![
                    protocol::screenshot_header(id, format, w, h, f.scale, bytes.len())
                        .into_bytes(),
                    bytes,
                ]
            }
        }
    }
}

/// For an app's tests of its own `Host`.
#[cfg(any(test, feature = "test-support"))]
impl Server {
    /// A server whose socket, approvals (`automation.toml`) and log
    /// (`automation.log`) are all in `dir`, a folder only this user can
    /// open, with the settings `config`.
    pub fn in_folder(opts: &Options, dir: &std::path::Path, config: Config) -> Server {
        let path = socket::path_for(dir, opts.app, std::process::id());
        let sock = socket::bind(&path).expect("bind the socket");
        let store = (!opts.headless).then(|| dir.join("automation.toml"));
        let log = Log::new(opts.app, Some(dir.join("automation.log")));
        Server::new(opts, sock, config, store, log).expect("start the server")
    }

    /// Connects a client as if it were `who`, and returns its end.
    pub fn connect_as(&mut self, who: Who, host: &mut dyn Host) -> UnixStream {
        let (ours, theirs) = UnixStream::pair().expect("a socket pair");
        ours.set_nonblocking(true).expect("a non-blocking socket");
        self.admit(ours, who, host);
        theirs
    }
}

/// Whether the peer is gone: it closed its end, or the socket failed. A
/// half-close (it stopped writing) isn't: it may still read its answer.
fn hung_up(stream: &UnixStream) -> bool {
    use rustix::event::{PollFd, PollFlags, poll};
    let mut fds = [PollFd::new(stream, PollFlags::empty())];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    matches!(poll(&mut fds, Some(&zero)), Ok(n) if n > 0)
        && fds[0].revents().intersects(PollFlags::HUP | PollFlags::ERR)
}

/// Tells a client why it's refused, if its socket takes it now, and drops
/// it.
fn refuse(stream: &UnixStream, why: &str) {
    let mut s = stream;
    let _ = s.write(protocol::state(State::Refused, Some(why)).as_bytes());
}

/// Appends an approval to the config file (made 0600, in a 0700 folder).
fn append_approval(path: &std::path::Path, a: &config::Approval) -> io::Result<()> {
    let now = crate::log::timestamp(crate::clock::now());
    let entry = config::entry(a, &now)
        .ok_or_else(|| io::Error::other("a path with control characters can't be stored"))?;
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?
        .write_all(entry.as_bytes())
}

#[cfg(test)]
mod tests;

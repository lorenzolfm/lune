use std::collections::{BTreeMap, VecDeque};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::num::{NonZeroU8, NonZeroU64};
use std::os::fd::AsFd as _;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt as _;
use std::process::ExitStatus;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self as std_mpsc, Receiver, SyncSender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use libghostty_vt::Error;
use libghostty_vt::key::{Action, Key, Mods};
use lune_protocol::clipboard::ClipboardText;
use lune_protocol::shell::Doing;
use lune_protocol::{
    MUX_READ_ROWS_BYTES_MAX, MUX_SCROLLBACK_ROWS_MAX, RPC_MESSAGE_BYTES_MAX, ReadRowsCount,
};
use prost::Message as _;
use rustix::event::{PollFd, PollFlags, Timespec};
use tokio::sync::mpsc::{self, error::TryRecvError, error::TrySendError};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError, oneshot, watch};
use tonic::Status;

use crate::api;
use crate::asked::{ClientSessionId, Colours, Dumped, Input, Size, TerminalKey};
use crate::frame::{self, Flags, Scrollback};
use crate::front;
use crate::id::{Arrival, ClientId, TerminalId};
use crate::leader::Leader;
use crate::looker::{Ask, Foreground, Gone, InFlight, Looker, Seen, Taken};
use crate::marks::{Mark, RESUME_REPORTS_PER_TURN_MAX, push_bounded_resume_report};
use crate::mux::{AfterExit, MetaUpdate, Mux};
use crate::panics::{self, Panicked};
use crate::process::{self, Group, ProcessId};
use crate::program_resume::{OsInspector, ProgramResumes, ResumeToken};
use crate::pty::{Led, Pty, Queue, Raise, SignalKey};
use crate::ran::{Job, Now, Shell};
use crate::resume_exec;
use crate::screen::{
    Answers, ClipboardOp, Draw, Drawn, Looked, Pushed, Screen, ScrolledView, Since, View, Wheel,
};
use crate::unread::{Kept, Oldest, Refused, TYPED_BYTES_MAX, Unread};

use titles::Titles;

const SCROLLBACK_BYTES: usize = 10_000_000;

const FRAME_GAP: Duration = Duration::from_millis(16);

const SYNC_HOLD: Duration = Duration::from_secs(1);

const OWED_RETRY: Duration = Duration::from_millis(8);

const READ_BYTES: usize = 64 * 1024;

const READS_PER_TURN: usize = 16;

const FRONT_SETTLE_PASSES_MAX: usize = 4;

const MESSAGES_MAX: usize = 256;

const MESSAGES_PER_TURN: usize = 64;

const LAST_WORDS_BYTES_MAX: usize = 1024 * 1024;

const LOOK_AGAIN: Duration = Duration::from_millis(100);

const LOOK_WHILE_GOING: Duration = Duration::from_secs(1);

const INPUT_REPORT_GAP: Duration = Duration::from_secs(1);

const INITIAL_LOOK_RETRIES_MAX: u8 = 10;

const WHEEL_ROWS: isize = 3;

pub const CLIENT_MESSAGES: usize = 64;

pub const CLIENT_FRAMES_MAX: usize = 4;

pub const CLIENT_COPIES_MAX: usize = 4;

const FOR_WORDS: usize = 8;

const SESSION_WATERMARKS_MAX: usize = 256;

const SESSION_WATERMARK_TTL: Duration = Duration::from_secs(3600);

const _: () = assert!(SESSION_WATERMARKS_MAX > 0);
const _: () = assert!(!SESSION_WATERMARK_TTL.is_zero());

const _: () = assert!(INITIAL_LOOK_RETRIES_MAX > 0);
const _: () = assert!(FRONT_SETTLE_PASSES_MAX > 0);
const _: () = assert!(FOR_WORDS > 0);
const _: () = assert!(FOR_WORDS < CLIENT_MESSAGES);
const _: () = assert!(CLIENT_FRAMES_MAX > 0);
const _: () = assert!(CLIENT_COPIES_MAX > 0);
const _: () = assert!(CLIENT_COPIES_MAX + FOR_WORDS < CLIENT_MESSAGES);
const _: () = assert!(CLIENT_FRAMES_MAX + CLIENT_COPIES_MAX + FOR_WORDS <= CLIENT_MESSAGES);
const _: () = assert!(MESSAGES_PER_TURN <= MESSAGES_MAX);

pub struct Outgoing<M> {
    message: Result<M, Status>,
    _permit: Option<OwnedSemaphorePermit>,
}

impl<M> Outgoing<M> {
    pub fn into_message(self) -> Result<M, Status> {
        self.message
    }
}

#[derive(Clone)]
enum OutgoingTx {
    Legacy(mpsc::Sender<Outgoing<api::ToViewer>>),
    Packed(mpsc::Sender<Outgoing<api::PackedToViewer>>),
}

#[derive(Clone)]
pub struct ViewerOut {
    tx: OutgoingTx,
    copies: Arc<Semaphore>,
    frames: Arc<Semaphore>,
}

pub type ViewerGoing<M = api::ToViewer> = mpsc::Receiver<Outgoing<M>>;

#[must_use]
pub fn viewer_channel() -> (ViewerOut, ViewerGoing<api::ToViewer>) {
    let (tx, rx) = mpsc::channel(CLIENT_MESSAGES);
    let copies = Arc::new(Semaphore::new(CLIENT_COPIES_MAX));
    let frames = Arc::new(Semaphore::new(CLIENT_FRAMES_MAX));
    (
        ViewerOut {
            tx: OutgoingTx::Legacy(tx),
            copies,
            frames,
        },
        rx,
    )
}

#[must_use]
pub fn packed_viewer_channel() -> (ViewerOut, ViewerGoing<api::PackedToViewer>) {
    let (tx, rx) = mpsc::channel(CLIENT_MESSAGES);
    let copies = Arc::new(Semaphore::new(CLIENT_COPIES_MAX));
    let frames = Arc::new(Semaphore::new(CLIENT_FRAMES_MAX));
    (
        ViewerOut {
            tx: OutgoingTx::Packed(tx),
            copies,
            frames,
        },
        rx,
    )
}

fn try_send_with_permit<M>(
    tx: &mpsc::Sender<Outgoing<M>>,
    budget: &Arc<Semaphore>,
    message: M,
) -> Sent {
    if tx.is_closed() {
        return Sent::Closed;
    }
    if tx.capacity() <= FOR_WORDS {
        return Sent::Full;
    }
    let permit = match Arc::clone(budget).try_acquire_owned() {
        Ok(permit) => permit,
        Err(TryAcquireError::NoPermits) => return Sent::Full,
        Err(TryAcquireError::Closed) => return Sent::Closed,
    };
    match tx.try_send(Outgoing {
        message: Ok(message),
        _permit: Some(permit),
    }) {
        Ok(()) => Sent::Taken,
        Err(TrySendError::Full(_)) => Sent::Full,
        Err(TrySendError::Closed(_)) => Sent::Closed,
    }
}

impl ViewerOut {
    #[must_use]
    pub fn is_closed(&self) -> bool {
        match &self.tx {
            OutgoingTx::Legacy(tx) => tx.is_closed(),
            OutgoingTx::Packed(tx) => tx.is_closed(),
        }
    }

    fn capacity_raw(&self) -> usize {
        match &self.tx {
            OutgoingTx::Legacy(tx) => tx.capacity(),
            OutgoingTx::Packed(tx) => tx.capacity(),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity_raw()
    }

    #[cfg(test)]
    pub fn try_send(
        &self,
        message: Result<api::ToViewer, Status>,
    ) -> Result<(), TrySendError<Result<api::ToViewer, Status>>> {
        let OutgoingTx::Legacy(tx) = &self.tx else {
            panic!("try_send is only valid on a legacy viewer channel");
        };
        tx.try_send(Outgoing {
            message,
            _permit: None,
        })
        .map_err(|error| match error {
            TrySendError::Full(outgoing) => TrySendError::Full(outgoing.message),
            TrySendError::Closed(outgoing) => TrySendError::Closed(outgoing.message),
        })
    }

    pub fn try_send_closed(&self, key: api::TerminalKey) -> Result<(), TrySendError<()>> {
        fn map_error<M>(error: &TrySendError<M>) -> TrySendError<()> {
            match error {
                TrySendError::Full(_) => TrySendError::Full(()),
                TrySendError::Closed(_) => TrySendError::Closed(()),
            }
        }
        match &self.tx {
            OutgoingTx::Legacy(tx) => tx
                .try_send(Outgoing {
                    message: Ok(api::ToViewer {
                        event: Some(api::to_viewer::Event::Closed(api::Closed {
                            terminal: Some(key),
                        })),
                    }),
                    _permit: None,
                })
                .map_err(|error| map_error(&error)),
            OutgoingTx::Packed(tx) => tx
                .try_send(Outgoing {
                    message: Ok(api::PackedToViewer {
                        event: Some(api::packed_to_viewer::Event::Closed(api::Closed {
                            terminal: Some(key),
                        })),
                    }),
                    _permit: None,
                })
                .map_err(|error| map_error(&error)),
        }
    }

    fn try_send_refused(&self, reason: String) -> Sent {
        fn send<M>(tx: &mpsc::Sender<Outgoing<M>>, message: M) -> Sent {
            match tx.try_send(Outgoing {
                message: Ok(message),
                _permit: None,
            }) {
                Ok(()) => Sent::Taken,
                Err(TrySendError::Full(_)) => Sent::Full,
                Err(TrySendError::Closed(_)) => Sent::Closed,
            }
        }
        assert_ne!(reason, "");
        match &self.tx {
            OutgoingTx::Legacy(tx) => send(
                tx,
                api::ToViewer {
                    event: Some(api::to_viewer::Event::Refused(api::Refused { reason })),
                },
            ),
            OutgoingTx::Packed(tx) => send(
                tx,
                api::PackedToViewer {
                    event: Some(api::packed_to_viewer::Event::Refused(api::Refused {
                        reason,
                    })),
                },
            ),
        }
    }

    pub fn try_send_error(&self, status: Status) -> Result<(), TrySendError<Status>> {
        fn map_error<M>(error: TrySendError<Outgoing<M>>) -> TrySendError<Status> {
            match error {
                TrySendError::Full(outgoing) => {
                    TrySendError::Full(outgoing.message.err().expect("sent error status"))
                }
                TrySendError::Closed(outgoing) => {
                    TrySendError::Closed(outgoing.message.err().expect("sent error status"))
                }
            }
        }
        match &self.tx {
            OutgoingTx::Legacy(tx) => tx
                .try_send(Outgoing {
                    message: Err(status),
                    _permit: None,
                })
                .map_err(map_error),
            OutgoingTx::Packed(tx) => tx
                .try_send(Outgoing {
                    message: Err(status),
                    _permit: None,
                })
                .map_err(map_error),
        }
    }

    pub async fn send_refused(&self, reason: String) -> Result<(), ()> {
        match &self.tx {
            OutgoingTx::Legacy(tx) => tx
                .send(Outgoing {
                    message: Ok(api::ToViewer {
                        event: Some(api::to_viewer::Event::Refused(api::Refused { reason })),
                    }),
                    _permit: None,
                })
                .await
                .map_err(|_| ()),
            OutgoingTx::Packed(tx) => tx
                .send(Outgoing {
                    message: Ok(api::PackedToViewer {
                        event: Some(api::packed_to_viewer::Event::Refused(api::Refused {
                            reason,
                        })),
                    }),
                    _permit: None,
                })
                .await
                .map_err(|_| ()),
        }
    }

    fn has_frame_room(&self) -> bool {
        self.capacity_raw() > FOR_WORDS && self.frames.available_permits() > 0
    }

    #[cfg(test)]
    fn try_send_frame(&self, frame: api::Frame) -> Sent {
        let OutgoingTx::Legacy(tx) = &self.tx else {
            panic!("try_send_frame is only valid on a legacy viewer channel");
        };
        try_send_with_permit(
            tx,
            &self.frames,
            api::ToViewer {
                event: Some(api::to_viewer::Event::Frame(frame)),
            },
        )
    }

    fn try_send_single_frame(
        &self,
        key: TerminalKey,
        view: &View,
        since: &Since,
        flags: Flags,
    ) -> Sent {
        match &self.tx {
            OutgoingTx::Legacy(tx) => try_send_with_permit(
                tx,
                &self.frames,
                api::ToViewer {
                    event: Some(api::to_viewer::Event::Frame(frame::said(
                        key, view, since, flags,
                    ))),
                },
            ),
            OutgoingTx::Packed(tx) => try_send_with_permit(
                tx,
                &self.frames,
                api::PackedToViewer {
                    event: Some(api::packed_to_viewer::Event::Frame(frame::said_packed(
                        key, view, since, flags,
                    ))),
                },
            ),
        }
    }

    fn try_send_copied(&self, copied: api::Copied) -> Sent {
        match &self.tx {
            OutgoingTx::Legacy(tx) => try_send_with_permit(
                tx,
                &self.copies,
                api::ToViewer {
                    event: Some(api::to_viewer::Event::Copied(copied)),
                },
            ),
            OutgoingTx::Packed(tx) => try_send_with_permit(
                tx,
                &self.copies,
                api::PackedToViewer {
                    event: Some(api::packed_to_viewer::Event::Copied(copied)),
                },
            ),
        }
    }

    fn try_send_input_ack(&self, ack: api::InputAck) -> Sent {
        fn send<M>(tx: &mpsc::Sender<Outgoing<M>>, message: M) -> Sent {
            if tx.is_closed() {
                return Sent::Closed;
            }
            if tx.capacity() <= FOR_WORDS {
                return Sent::Full;
            }
            match tx.try_send(Outgoing {
                message: Ok(message),
                _permit: None,
            }) {
                Ok(()) => Sent::Taken,
                Err(TrySendError::Full(_)) => Sent::Full,
                Err(TrySendError::Closed(_)) => Sent::Closed,
            }
        }
        match &self.tx {
            OutgoingTx::Legacy(tx) => send(
                tx,
                api::ToViewer {
                    event: Some(api::to_viewer::Event::InputAck(ack)),
                },
            ),
            OutgoingTx::Packed(tx) => send(
                tx,
                api::PackedToViewer {
                    event: Some(api::packed_to_viewer::Event::InputAck(ack)),
                },
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

impl Exit {
    pub(crate) fn of(status: ExitStatus) -> Exit {
        match (status.code(), status.signal()) {
            (Some(code), _) => Exit::Code(code),
            (None, Some(signal)) => Exit::Signal(signal),
            (None, None) => unreachable!("{status} is neither a code nor a signal"),
        }
    }

    #[must_use]
    pub fn said(self) -> api::Exit {
        let how = match self {
            Exit::Code(code) => api::exit::How::Code(code),
            Exit::Signal(signal) => api::exit::How::Signal(signal),
        };
        api::Exit {
            how: Some(how),
            statuses: None,
        }
    }
}

#[derive(Clone)]
pub struct Viewer {
    pub client: ClientId,
    pub frames: ViewerOut,
    pub colours: Colours,
    pub came: Arrival,
    pub scroll_frames: bool,
    pub client_session_id: Option<ClientSessionId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sent {
    Taken,
    Full,
    Closed,
}

#[derive(Clone)]
pub struct Wanted {
    pub size: Size,
    pub viewers: Arc<[Viewer]>,
}

impl Wanted {
    fn same(&self, other: &Wanted) -> bool {
        let same = |one: &Viewer, other: &Viewer| {
            (one.client, one.colours, one.came) == (other.client, other.colours, other.came)
        };
        let viewers = self.viewers.iter().zip(other.viewers.iter());
        self.size == other.size
            && self.viewers.len() == other.viewers.len()
            && viewers.into_iter().all(|(one, other)| same(one, other))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Held {
    Still,
    LetGo,
}

pub enum ToTerminal {
    Input(ClientId, Input, Option<NonZeroU64>),
    Dump(Dumped, oneshot::Sender<Result<api::DumpResponse, Status>>),
    Look(oneshot::Sender<Result<Looked, Status>>),
    ReadRows {
        from: u32,
        count: ReadRowsCount,
        expected_epoch: Option<u64>,
        answer: oneshot::Sender<Result<api::ReadRowsResponse, Status>>,
    },
    Press(u64, Vec<Input>, oneshot::Sender<Result<(), Status>>),
}

#[derive(Clone)]
pub struct TerminalSender {
    to: mpsc::Sender<ToTerminal>,
    wake: Wake,
}

impl TerminalSender {
    pub async fn send(&self, message: ToTerminal) {
        if self.to.send(message).await.is_ok() {
            self.wake.wake();
        }
    }
}

pub struct TerminalControl {
    sender: TerminalSender,
    closed: Arc<AtomicBool>,
    wanted: watch::Sender<Wanted>,
}

impl TerminalControl {
    #[must_use]
    pub fn sender(&self) -> TerminalSender {
        self.sender.clone()
    }

    pub fn want(&self, wanted: Wanted) {
        let changed = self.wanted.send_if_modified(|was| {
            if was.same(&wanted) {
                return false;
            }
            *was = wanted;
            true
        });
        if changed {
            self.sender.wake.wake();
        }
    }

    pub fn close(self) {
        self.closed.store(true, Ordering::Release);
        self.sender.wake.wake();
    }
}

#[derive(Clone)]
struct Wake(Arc<UnixStream>);

impl Wake {
    fn wake(&self) {
        if let Err(error) = self.try_wake() {
            eprintln!("lune-mux: a terminal's wake failed: {error}");
        }
    }

    fn try_wake(&self) -> io::Result<()> {
        match (&*self.0).write(&[0]) {
            Ok(written) => {
                assert_eq!(written, 1);
                Ok(())
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::WouldBlock | ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
                ) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}

pub struct Started {
    pub control: TerminalControl,
    pub pid: ProcessId,
    pub placing: Placing,
}

pub struct Placing(SyncSender<()>);

impl Placing {
    pub fn placed(self) {
        self.0
            .send(())
            .expect("the terminal's thread waits to be placed");
    }
}

pub fn start(
    mux: Arc<Mux>,
    key: TerminalKey,
    pty: Pty,
    child: Led,
    size: Size,
    token: ResumeToken,
    resume_guard: Option<resume_exec::Guard>,
) -> io::Result<Started> {
    let terminal = key.id;
    let (to, inbox) = mpsc::channel(MESSAGES_MAX);
    let (placing, placed) = std_mpsc::sync_channel(1);
    let (wake, woken) = UnixStream::pair()?;
    wake.set_nonblocking(true)?;
    woken.set_nonblocking(true)?;
    let wake = Wake(Arc::new(wake));
    let closed = Arc::new(AtomicBool::new(false));
    let (wanted, wants) = watch::channel(Wanted {
        size,
        viewers: Arc::from(Vec::new()),
    });
    let control = TerminalControl {
        sender: TerminalSender {
            to,
            wake: wake.clone(),
        },
        closed: Arc::clone(&closed),
        wanted,
    };
    let waking = wake.clone();
    let (leader, exits) = Leader::waited(terminal, child, mux.leaders(), move || waking.wake())?;
    let pid = leader.pid();
    let pty_device = Some(pty.device().raw());
    let waking = wake.clone();
    let looker = Looker::started(terminal, move || waking.wake())?;
    thread::Builder::new()
        .name(format!("terminal {terminal}"))
        .spawn(move || {
            let _resume_guard = resume_guard;
            if placed.recv().is_err() {
                return;
            }
            let screen = match Screen::new(size, SCROLLBACK_BYTES) {
                Ok(screen) => screen,
                Err(error) => {
                    eprintln!("lune-mux: terminal {terminal}'s screen could not be made: {error}");
                    drop(pty);
                    drop(looker);
                    mux.lost(terminal);
                    leader.end();
                    return;
                }
            };
            {
                let mut thread = Thread {
                    key,
                    mux,
                    inbox,
                    wants,
                    exits,
                    closed,
                    woken,
                    screen,
                    program: Program::Runs(Box::new(Running {
                        pty,
                        unread: Unread::default(),
                        looks: Looks::first(looker),
                        initial_foreground: InitialForeground::pending(),
                        pid,
                        shell: Shell::default(),
                        told: Told::default(),
                    })),
                    buffer: vec![0; READ_BYTES].into_boxed_slice(),
                    watchers: Vec::new(),
                    dirty: false,
                    framed: Instant::now()
                        .checked_sub(FRAME_GAP)
                        .unwrap_or_else(Instant::now),
                    copied_at: None,
                    synced: None,
                    titles: Titles::default(),
                    host: host(),
                    statuses_version: 0,
                    resumes: Resumes::new(ProgramResumes::new(token, pid.get(), pty_device)),
                    last_input_told: None,
                    focus_told: false,
                    input_watermarks: InputWatermarks::default(),
                };
                let failed = match panics::contained(|| thread.run()) {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(error.to_string()),
                    Err(Panicked) => Some("it panicked".to_owned()),
                };
                thread.program = Program::Gone;
                if let Some(failed) = failed {
                    eprintln!("lune-mux: terminal {terminal} failed: {failed}");
                    thread.mux.lost(terminal);
                }
            }
            leader.end();
        })?;
    Ok(Started {
        control,
        pid,
        placing: Placing(placing),
    })
}

#[derive(Clone)]
struct Shown {
    at: At,
    flags: Flags,
}

#[derive(Clone)]
enum Back {
    Fresh(Arc<ScrolledView>),
    Stale(Arc<ScrolledView>),
    Invalidated(Arc<ScrolledView>),
}

impl Back {
    fn view(&self) -> &View {
        match self {
            Back::Fresh(scrolled) | Back::Stale(scrolled) | Back::Invalidated(scrolled) => {
                scrolled.view()
            }
        }
    }

    fn cached(&self) -> Option<&ScrolledView> {
        match self {
            Back::Fresh(scrolled) | Back::Stale(scrolled) => Some(scrolled),
            Back::Invalidated(_) => None,
        }
    }
}

#[derive(Clone)]
enum At {
    Bottom(Draw),
    Back(Back),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DroppedInput {
    None,
    Pending(NonZeroU64),
    Aborted,
}

struct Watcher {
    viewer: Viewer,
    back: usize,
    shown: Option<Shown>,
    owed: bool,
    focused: bool,
    copied: Option<Arc<ClipboardText>>,
    pending_ack: Option<u64>,
    dropped: DroppedInput,
}

#[derive(Clone, Copy, Debug)]
struct SessionWatermark {
    highest_seq: NonZeroU64,
    last_seen: Instant,
    order: u64,
}

#[derive(Default)]
struct InputWatermarks {
    entries: BTreeMap<ClientSessionId, SessionWatermark>,
    next_order: u64,
}

impl InputWatermarks {
    fn prune_expired(&mut self, now: Instant) {
        self.entries.retain(|_, entry| {
            now.saturating_duration_since(entry.last_seen) < SESSION_WATERMARK_TTL
        });
        assert!(self.entries.len() <= SESSION_WATERMARKS_MAX);
    }

    fn highest(&mut self, session: &ClientSessionId, now: Instant) -> Option<NonZeroU64> {
        let expired = self.entries.get(session).is_some_and(|entry| {
            now.saturating_duration_since(entry.last_seen) >= SESSION_WATERMARK_TTL
        });
        if expired {
            self.entries.remove(session);
            return None;
        }
        let entry = self.entries.get_mut(session)?;
        self.next_order = self.next_order.saturating_add(1);
        entry.last_seen = now;
        entry.order = self.next_order;
        Some(entry.highest_seq)
    }

    fn record(&mut self, session: ClientSessionId, seq: NonZeroU64, now: Instant) -> NonZeroU64 {
        self.next_order = self.next_order.saturating_add(1);
        let order = self.next_order;
        if let Some(entry) = self.entries.get_mut(&session) {
            if now.saturating_duration_since(entry.last_seen) >= SESSION_WATERMARK_TTL {
                entry.highest_seq = seq;
            } else {
                entry.highest_seq = entry.highest_seq.max(seq);
            }
            entry.last_seen = now;
            entry.order = order;
            let highest = entry.highest_seq;
            assert!(highest >= seq);
            assert!(self.entries.len() <= SESSION_WATERMARKS_MAX);
            return highest;
        }
        if self.entries.len() >= SESSION_WATERMARKS_MAX {
            self.prune_expired(now);
        }
        if self.entries.len() >= SESSION_WATERMARKS_MAX
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.order)
                .map(|(key, _)| key.clone())
        {
            self.entries.remove(&oldest);
        }
        self.entries.insert(
            session,
            SessionWatermark {
                highest_seq: seq,
                last_seen: now,
                order,
            },
        );
        assert!(self.entries.len() <= SESSION_WATERMARKS_MAX);
        seq
    }
}

enum Does {
    Write(Vec<u8>),
    Scroll(isize),
    Focus(bool),
    Nothing,
}

struct Running {
    pty: Pty,
    unread: Unread,
    looks: Looks,
    initial_foreground: InitialForeground,
    pid: ProcessId,
    shell: Shell,
    told: Told,
}

enum Program {
    Runs(Box<Running>),
    Gone,
}

impl Program {
    fn owed(&self) -> bool {
        matches!(self, Program::Runs(running) if !running.unread.is_empty())
    }
}

struct Thread {
    key: TerminalKey,
    mux: Arc<Mux>,
    inbox: mpsc::Receiver<ToTerminal>,
    wants: watch::Receiver<Wanted>,
    exits: Receiver<Exit>,
    closed: Arc<AtomicBool>,
    woken: UnixStream,
    screen: Screen,
    program: Program,
    buffer: Box<[u8]>,
    watchers: Vec<Watcher>,
    dirty: bool,
    framed: Instant,
    copied_at: Option<Instant>,
    synced: Option<Instant>,
    titles: Titles,
    host: String,
    statuses_version: u64,
    resumes: Resumes,
    last_input_told: Option<Instant>,
    focus_told: bool,
    input_watermarks: InputWatermarks,
}

struct Resumes {
    held: ProgramResumes,
    told: u64,
}

impl Resumes {
    fn new(held: ProgramResumes) -> Resumes {
        Resumes { held, told: 0 }
    }

    fn tell(&mut self, terminal: TerminalId, mux: &Mux) {
        let version = self.held.version();
        if version == self.told {
            return;
        }
        self.told = version;
        mux.program_resumes(terminal, self.held.snapshot());
    }

    fn looked(&mut self, terminal: TerminalId, mux: &Mux, look: Look) -> Schedule {
        let Look {
            last,
            heard,
            now,
            going,
        } = look;
        self.held.reap_exited(now, &OsInspector);
        self.tell(terminal, mux);
        let going = going || !self.held.is_empty();
        let schedule = Schedule::next(last, heard, now, going);
        if self.held.has_exiting() {
            schedule.by(now + LOOK_AGAIN)
        } else {
            schedule
        }
    }
}

#[derive(Clone, Copy)]
struct Look {
    last: Option<Instant>,
    heard: bool,
    now: Instant,
    going: bool,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Told {
    foreground: Option<Foreground>,
    ran: Option<Doing>,
}

mod titles {
    use std::time::{Duration, Instant};

    use crate::asked::AbsoluteCwd;
    use crate::mux::{FinalMeta, MetaUpdate};

    const TITLE_AGAIN: Duration = Duration::from_millis(100);

    #[derive(Default)]
    pub(super) struct Titles {
        told: String,
        pace: TitlePace,
        pwd: Option<String>,
    }

    #[derive(Default)]
    enum TitlePace {
        #[default]
        Fresh,
        Sent {
            at: Instant,
        },
        Pending {
            next: String,
            last: Instant,
        },
    }

    impl Titles {
        pub(super) fn due(&self) -> Option<Instant> {
            match self.pace {
                TitlePace::Pending { last, .. } => Some(last + TITLE_AGAIN),
                TitlePace::Fresh | TitlePace::Sent { .. } => None,
            }
        }

        pub(super) fn observed(
            &mut self,
            title: Option<String>,
            pwd: Option<String>,
            host: &str,
            now: Instant,
        ) -> Option<MetaUpdate> {
            let cwd = self.take_cwd(pwd, host);
            let pending_title = match title {
                Some(title) if title != self.told => Some(title),
                Some(_) => {
                    if let TitlePace::Pending { last, .. } = self.pace {
                        self.pace = TitlePace::Sent { at: last };
                    }
                    None
                }
                None => match &self.pace {
                    TitlePace::Pending { next, .. } => Some(next.clone()),
                    TitlePace::Fresh | TitlePace::Sent { .. } => None,
                },
            };
            if let Some(cwd) = cwd {
                if let Some(next) = pending_title {
                    self.told.clone_from(&next);
                    self.pace = TitlePace::Sent { at: now };
                    return Some(MetaUpdate::Both { title: next, cwd });
                }
                return Some(MetaUpdate::Cwd(cwd));
            }
            let next = pending_title?;
            assert_ne!(next, self.told);
            let last = match self.pace {
                TitlePace::Fresh => None,
                TitlePace::Sent { at } => Some(at),
                TitlePace::Pending { last, .. } => Some(last),
            };
            let Some(last) = last else {
                self.told.clone_from(&next);
                self.pace = TitlePace::Sent { at: now };
                return Some(MetaUpdate::Title(next));
            };
            if last + TITLE_AGAIN <= now {
                self.told.clone_from(&next);
                self.pace = TitlePace::Sent { at: now };
                return Some(MetaUpdate::Title(next));
            }
            self.pace = TitlePace::Pending { next, last };
            None
        }

        pub(super) fn take_due(&mut self, now: Instant) -> Option<String> {
            match std::mem::replace(&mut self.pace, TitlePace::Fresh) {
                TitlePace::Pending { next, last } if last + TITLE_AGAIN <= now => {
                    self.told.clone_from(&next);
                    self.pace = TitlePace::Sent { at: now };
                    Some(next)
                }
                other => {
                    self.pace = other;
                    None
                }
            }
        }

        pub(super) fn finish(
            &mut self,
            title: Option<String>,
            pwd: Option<String>,
            host: &str,
        ) -> FinalMeta {
            let cwd = self.take_cwd(pwd, host);
            let pending = match std::mem::replace(&mut self.pace, TitlePace::Fresh) {
                TitlePace::Pending { next, .. } => Some(next),
                TitlePace::Fresh | TitlePace::Sent { .. } => None,
            };
            let title = match title {
                Some(title) if title != self.told => Some(title),
                Some(_) => None,
                None => pending,
            };
            if let Some(title) = &title {
                self.told.clone_from(title);
            }
            FinalMeta { title, cwd }
        }

        fn take_cwd(&mut self, pwd: Option<String>, host: &str) -> Option<AbsoluteCwd> {
            match pwd {
                Some(pwd) if self.pwd.as_deref() != Some(pwd.as_str()) => {
                    let cwd = local_cwd(&pwd, host);
                    self.pwd = Some(pwd);
                    cwd
                }
                Some(_) | None => None,
            }
        }
    }

    pub(super) fn local_cwd(said: &str, host: &str) -> Option<AbsoluteCwd> {
        let after = said.strip_prefix("file://")?;
        let (named, path) = after.split_at(after.find('/')?);
        let local = named.is_empty()
            || named.eq_ignore_ascii_case("localhost")
            || named.eq_ignore_ascii_case(host);
        if !local {
            return None;
        }
        let path = percent_encoding::percent_decode_str(path)
            .decode_utf8()
            .ok()?;
        AbsoluteCwd::of_path(path.into_owned())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Schedule {
    Quiet {
        last: Instant,
    },
    Scheduled {
        due: Instant,
        last: Option<Instant>,
        heard: bool,
    },
}

impl Schedule {
    fn first(now: Instant) -> Schedule {
        Schedule::Scheduled {
            due: now,
            last: None,
            heard: false,
        }
    }

    #[must_use]
    fn due(self) -> Option<Instant> {
        match self {
            Schedule::Quiet { .. } => None,
            Schedule::Scheduled { due, .. } => Some(due),
        }
    }

    fn heard(&mut self, now: Instant) {
        *self = match *self {
            Schedule::Quiet { last } => Schedule::Scheduled {
                due: (last + LOOK_AGAIN).max(now),
                last: Some(last),
                heard: true,
            },
            Schedule::Scheduled { due, last, .. } => {
                let soonest = last.map_or(now, |last| (last + LOOK_AGAIN).max(now));
                Schedule::Scheduled {
                    due: due.min(soonest),
                    last,
                    heard: true,
                }
            }
        };
        self.assert_paced();
    }

    fn next(last: Option<Instant>, heard: bool, now: Instant, going: bool) -> Schedule {
        if let Some(last) = last {
            assert!(now >= last, "time does not go backwards");
        }
        let schedule = if heard {
            Schedule::Scheduled {
                due: now + LOOK_AGAIN,
                last: Some(now),
                heard: false,
            }
        } else if going {
            Schedule::Scheduled {
                due: now + LOOK_WHILE_GOING,
                last: Some(now),
                heard: false,
            }
        } else {
            Schedule::Quiet { last: now }
        };
        schedule.assert_paced();
        schedule
    }

    fn assert_paced(self) {
        if let Schedule::Scheduled {
            due,
            last: Some(last),
            ..
        } = self
        {
            assert!(
                due >= last + LOOK_AGAIN,
                "{:?} after the last",
                due.duration_since(last)
            );
        }
    }

    #[must_use]
    fn by(self, soon: Instant) -> Schedule {
        let schedule = match self {
            Schedule::Quiet { last } => Schedule::Scheduled {
                due: soon,
                last: Some(last),
                heard: false,
            },
            Schedule::Scheduled { due, last, heard } => Schedule::Scheduled {
                due: due.min(soon),
                last,
                heard,
            },
        };
        schedule.assert_paced();
        schedule
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InitialForeground {
    Pending { retries_left: NonZeroU8 },
    Settled,
}

impl InitialForeground {
    const fn pending() -> InitialForeground {
        InitialForeground::Pending {
            retries_left: NonZeroU8::new(INITIAL_LOOK_RETRIES_MAX)
                .expect("INITIAL_LOOK_RETRIES_MAX is non-zero"),
        }
    }

    fn observe(&mut self, found: bool) -> bool {
        match *self {
            InitialForeground::Settled => false,
            InitialForeground::Pending { .. } if found => {
                *self = InitialForeground::Settled;
                false
            }
            InitialForeground::Pending { retries_left } => {
                assert!(retries_left.get() <= INITIAL_LOOK_RETRIES_MAX);
                *self = match NonZeroU8::new(retries_left.get() - 1) {
                    Some(left) => InitialForeground::Pending { retries_left: left },
                    None => InitialForeground::Settled,
                };
                true
            }
        }
    }
}

enum Looks {
    Idle {
        looker: Looker,
        schedule: Schedule,
    },
    InFlight {
        waiting: InFlight,
        last: Option<Instant>,
        heard: bool,
    },
}

impl Looks {
    fn first(looker: Looker) -> Looks {
        Looks::Idle {
            looker,
            schedule: Schedule::first(Instant::now()),
        }
    }

    #[must_use]
    fn waits_until(&self) -> Option<Instant> {
        match self {
            Looks::Idle { schedule, .. } => schedule.due(),
            Looks::InFlight { .. } => None,
        }
    }

    fn heard(&mut self, now: Instant) {
        match self {
            Looks::Idle { schedule, .. } => schedule.heard(now),
            Looks::InFlight { heard, .. } => *heard = true,
        }
    }
}

impl Running {
    fn seen(
        mut self: Box<Running>,
        terminal: TerminalId,
        mux: &Mux,
        resumes: &mut Resumes,
    ) -> io::Result<Box<Running>> {
        let ready = match self.looks {
            idle @ Looks::Idle { .. } => {
                self.looks = idle;
                return Ok(self);
            }
            Looks::InFlight {
                waiting,
                last,
                heard,
            } => match waiting.take_seen().map_err(looks_gone)? {
                Taken::Pending(waiting) => {
                    self.looks = Looks::InFlight {
                        waiting,
                        last,
                        heard,
                    };
                    return Ok(self);
                }
                Taken::Ready {
                    looker,
                    shell_version,
                    seen,
                } => {
                    let going = self.shell.going();
                    let now = Instant::now();
                    let stale = shell_version != self.shell.version();
                    let saw_foreground = match &seen {
                        Seen::Foreground(foreground) | Seen::WithFront { foreground, .. } => {
                            foreground.is_some()
                        }
                    };
                    let look = Look {
                        last,
                        heard,
                        now,
                        going,
                    };
                    let mut schedule = resumes.looked(terminal, mux, look);
                    if !stale && self.initial_foreground.observe(saw_foreground) {
                        schedule = schedule.by(now + LOOK_AGAIN);
                    }
                    self.looks = Looks::Idle { looker, schedule };
                    (shell_version, seen)
                }
            },
        };
        let (shell_version, seen) = ready;
        if shell_version != self.shell.version() {
            return Ok(self);
        }
        let foreground = match seen {
            Seen::Foreground(foreground) => foreground,
            Seen::WithFront {
                foreground,
                group,
                front,
            } => {
                self.shell.saw(group, self.pid, front);
                foreground
            }
        };
        self.tell(terminal, mux, foreground);
        Ok(self)
    }

    fn look_if_due(
        mut self: Box<Running>,
        terminal: TerminalId,
        mux: &Mux,
        resumes: &mut Resumes,
    ) -> io::Result<Box<Running>> {
        let now = Instant::now();
        let (looker, last, heard) = match self.looks {
            Looks::Idle {
                looker,
                schedule: Schedule::Scheduled { due, last, heard },
            } if due <= now => (looker, last, heard),
            looks => {
                self.looks = looks;
                return Ok(self);
            }
        };
        let going = self.shell.going();
        let Some(group) = self.pty.front_group() else {
            let mut schedule = resumes.looked(
                terminal,
                mux,
                Look {
                    last,
                    heard,
                    now,
                    going,
                },
            );
            if self.initial_foreground.observe(false) {
                schedule = schedule.by(now + LOOK_AGAIN);
            }
            self.looks = Looks::Idle { looker, schedule };
            self.tell(terminal, mux, None);
            return Ok(self);
        };
        let snapshot = going
            .then(|| pty_modes(terminal, &self.pty))
            .flatten()
            .map(|modes| front::Snapshot {
                modes,
                device: self.pty.device(),
            });
        let ask = match snapshot {
            Some(snapshot) => Ask::WithFront {
                program: self.pid,
                group,
                snapshot,
            },
            None => Ask::Foreground {
                program: self.pid,
                group,
            },
        };
        let waiting = looker.ask(ask, self.shell.version()).map_err(looks_gone)?;
        self.looks = Looks::InFlight {
            waiting,
            last,
            heard,
        };
        Ok(self)
    }

    fn tell(&mut self, terminal: TerminalId, mux: &Mux, foreground: Option<Foreground>) {
        let told = Told {
            foreground,
            ran: self.shell.said(),
        };
        if told != self.told {
            self.told = told.clone();
            mux.looked(terminal, told.foreground, told.ran);
        }
    }
}

impl Thread {
    fn run(&mut self) -> io::Result<()> {
        loop {
            let timeout = self.timeout();
            let (readable, writable, woken) = self.poll(timeout)?;
            if woken {
                let mut drained = [0; 64];
                while matches!((&self.woken).read(&mut drained), Ok(read) if read > 0) {}
            }
            if self.closed.load(Ordering::Acquire) {
                self.program = Program::Gone;
                return Ok(());
            }
            if self.want()? == Held::LetGo {
                return Ok(());
            }
            if let Ok(exit) = self.exits.try_recv()
                && self.exited(exit)?
            {
                return Ok(());
            }
            for _ in 0..MESSAGES_PER_TURN {
                match self.inbox.try_recv() {
                    Ok(message) => self.take(message)?,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }
            if readable {
                self.read(READS_PER_TURN * READ_BYTES)?;
            }
            if writable || self.program.owed() {
                self.write()?;
            }
            if let Program::Runs(running) = std::mem::replace(&mut self.program, Program::Gone) {
                let running = running.seen(self.key.id, &self.mux, &mut self.resumes)?;
                let running = running.look_if_due(self.key.id, &self.mux, &mut self.resumes)?;
                self.program = Program::Runs(running);
            }
            if let Some(title) = self.titles.take_due(Instant::now()) {
                self.mux.titled(self.key.id, MetaUpdate::Title(title));
            }
            self.abort_dropped_watchers();
            self.tell_input_acks();
            self.frame()?;
            self.tell_copied(false);
        }
    }

    fn timeout(&self) -> Option<Duration> {
        let now = Instant::now();
        let due = |at: Option<Instant>| at.map(|at| at.saturating_duration_since(now));
        let look = match &self.program {
            Program::Runs(running) => running.looks.waits_until(),
            Program::Gone => None,
        };
        [
            self.framing(),
            self.copying(),
            self.acking(),
            self.aborting(),
            due(look),
            due(self.titles.due()),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn aborting(&self) -> Option<Duration> {
        if self.program.owed() {
            return None;
        }
        self.watchers
            .iter()
            .any(|watcher| matches!(watcher.dropped, DroppedInput::Pending(_)))
            .then_some(OWED_RETRY)
    }

    fn acking(&self) -> Option<Duration> {
        self.watchers
            .iter()
            .any(|watcher| watcher.pending_ack.is_some())
            .then_some(OWED_RETRY)
    }

    fn copying(&self) -> Option<Duration> {
        if !self.watchers.iter().any(|watcher| watcher.copied.is_some()) {
            return None;
        }
        let paced = self
            .copied_at
            .map_or(Duration::ZERO, |at| FRAME_GAP.saturating_sub(at.elapsed()));
        Some(paced.max(OWED_RETRY))
    }

    fn framing(&self) -> Option<Duration> {
        if !self.inbox.is_empty() {
            return Some(Duration::ZERO);
        }
        let owed = self.watchers.iter().any(|watcher| watcher.owed);
        if !self.dirty && !owed {
            return None;
        }
        let due = match self.synced {
            Some(since) => SYNC_HOLD.saturating_sub(since.elapsed()),
            None => FRAME_GAP.saturating_sub(self.framed.elapsed()),
        };
        Some(if owed { due.max(OWED_RETRY) } else { due })
    }

    fn poll(&self, timeout: Option<Duration>) -> io::Result<(bool, bool, bool)> {
        let wait = timeout.map(|timeout| Timespec {
            tv_sec: timeout.as_secs().try_into().unwrap_or(i64::MAX),
            tv_nsec: timeout.subsec_nanos().into(),
        });
        let mut fds = [
            PollFd::new(&self.woken, PollFlags::IN),
            PollFd::new(&self.woken, PollFlags::empty()),
        ];
        let mut count = 1;
        if let Program::Runs(running) = &self.program {
            let mut flags = PollFlags::IN;
            if !running.unread.is_empty() {
                flags |= PollFlags::OUT;
            }
            fds[1] = PollFd::from_borrowed_fd(running.pty.near.as_fd(), flags);
            count = 2;
        }
        match rustix::event::poll(&mut fds[..count], wait.as_ref()) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => return Ok((false, false, false)),
            Err(error) => return Err(error.into()),
        }
        let woken = !fds[0].revents().is_empty();
        let near = if count == 2 {
            fds[1].revents()
        } else {
            PollFlags::empty()
        };
        let readable = near.intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR);
        Ok((readable, near.contains(PollFlags::OUT), woken))
    }

    fn want(&mut self) -> io::Result<Held> {
        match self.wants.has_changed() {
            Ok(true) => {}
            Ok(false) => return Ok(Held::Still),
            Err(_) => return Ok(Held::LetGo),
        }
        let Wanted { size, viewers } = self.wants.borrow_and_update().clone();
        self.watchers
            .retain(|watcher| viewers.iter().any(|it| it.client == watcher.viewer.client));
        for viewer in viewers.iter().cloned() {
            if let Some(watcher) = self
                .watchers
                .iter_mut()
                .find(|watcher| watcher.viewer.client == viewer.client)
            {
                if watcher.viewer.came != viewer.came {
                    watcher.shown = None;
                    watcher.focused = false;
                    watcher.dropped = DroppedInput::None;
                    self.dirty = true;
                }
                watcher.viewer = viewer;
                continue;
            }
            if viewer.colours != Colours::default() {
                let Colours {
                    foreground,
                    background,
                } = viewer.colours;
                self.screen
                    .colour(foreground, background)
                    .map_err(io::Error::other)?;
            }
            let initial_ack = viewer.client_session_id.as_ref().map(|session| {
                self.input_watermarks
                    .highest(session, Instant::now())
                    .map_or(0, NonZeroU64::get)
            });
            self.watchers.push(Watcher {
                viewer,
                back: 0,
                shown: None,
                owed: false,
                focused: false,
                copied: None,
                pending_ack: initial_ack,
                dropped: DroppedInput::None,
            });
            self.dirty = true;
        }
        assert_eq!(
            self.watchers.len(),
            viewers.len(),
            "a watcher for each viewer the model wants"
        );
        self.tell_focus()?;
        self.resized(size)?;
        Ok(Held::Still)
    }

    fn take(&mut self, message: ToTerminal) -> io::Result<()> {
        match message {
            ToTerminal::Input(client, input, seq) => match self.want()? {
                Held::Still => self.input(client, input, seq)?,
                Held::LetGo => {}
            },
            ToTerminal::Dump(dumped, answer) => {
                let text = match dumped {
                    Dumped::Screen => self.screen.dumped_screen(),
                    Dumped::Text => self.screen.dumped_text(),
                };
                let failed = |error| Status::internal(format!("the dump failed: {error}"));
                let size = Some(self.screen.size().said());
                let dump = text.map(|text| api::DumpResponse { text, size });
                let _ = answer.send(dump.map_err(failed));
            }
            ToTerminal::Look(answer) => {
                let failed = |error| Status::internal(format!("the look failed: {error}"));
                let _ = answer.send(self.screen.looked().map_err(failed));
            }
            ToTerminal::ReadRows {
                from,
                count,
                expected_epoch,
                answer,
            } => {
                let _ = answer.send(self.read_rows(from, count, expected_epoch));
            }
            ToTerminal::Press(shown, inputs, answer) => {
                let pressed = match self.want()? {
                    Held::Still => self.press(shown, inputs),
                    Held::LetGo => {
                        Err(Status::not_found(format!("terminal {} ended", self.key.id)))
                    }
                };
                let _ = answer.send(pressed);
            }
        }
        Ok(())
    }

    fn read_rows(
        &self,
        from: u32,
        count: ReadRowsCount,
        expected_epoch: Option<u64>,
    ) -> Result<api::ReadRowsResponse, Status> {
        const { assert!(size_of::<usize>() >= size_of::<u32>()) };
        let epoch = self.screen.epoch();
        if let Some(expected) = expected_epoch
            && epoch != expected
        {
            return Err(Status::aborted("the terminal changed since rows were read"));
        }
        let failed = |error: Error| Status::internal(format!("reading rows failed: {error}"));
        let scrollback = u32::try_from(self.screen.scrollback())
            .ok()
            .filter(|&rows| rows <= MUX_SCROLLBACK_ROWS_MAX)
            .ok_or_else(|| Status::internal("scrollback exceeds MUX_SCROLLBACK_ROWS_MAX"))?;
        let first_row = usize::try_from(from).expect("u32 fits in usize");
        let row_count = count.as_usize();
        let raw_lines = self.screen.read_rows(first_row, count).map_err(failed)?;
        assert!(raw_lines.len() <= row_count);
        let size_wire = self.screen.size().said();
        let header_len = api::ReadRowsResponse {
            size: Some(size_wire),
            scrollback,
            from,
            lines: Vec::new(),
            epoch,
        }
        .encoded_len();
        let mut lines = Vec::with_capacity(raw_lines.len());
        let mut bytes = header_len;
        for line in &raw_lines {
            let wire = frame::line_said(line);
            let wire_len = wire.encoded_len();
            let entry_len = 1usize
                .saturating_add(prost::length_delimiter_len(wire_len))
                .saturating_add(wire_len);
            if header_len.saturating_add(entry_len) > RPC_MESSAGE_BYTES_MAX {
                return Err(Status::resource_exhausted(format!(
                    "row exceeds RPC message limit of {RPC_MESSAGE_BYTES_MAX} bytes"
                )));
            }
            if !lines.is_empty() && bytes.saturating_add(entry_len) > MUX_READ_ROWS_BYTES_MAX {
                break;
            }
            bytes = bytes.saturating_add(entry_len);
            lines.push(wire);
        }
        assert!(lines.len() <= raw_lines.len());
        assert!(lines.len() <= row_count);
        let response = api::ReadRowsResponse {
            size: Some(size_wire),
            scrollback,
            from,
            lines,
            epoch,
        };
        assert!(response.encoded_len() <= RPC_MESSAGE_BYTES_MAX);
        Ok(response)
    }

    fn press(&mut self, shown: u64, inputs: Vec<Input>) -> Result<(), Status> {
        assert!(!inputs.is_empty(), "something is pressed");
        let failed = |error: Error| Status::internal(format!("the press failed: {error}"));
        if self.screen.looked().map_err(failed)?.shown != shown {
            return Err(Status::aborted("the screen changed since it was looked at"));
        }
        let mut bytes = Vec::new();
        for input in inputs {
            assert!(
                matches!(input, Input::Key { .. } | Input::Paste(_)),
                "{input:?} is pressed"
            );
            match self.does(input).map_err(failed)? {
                Does::Write(written) => bytes.extend(written),
                Does::Scroll(_) | Does::Focus(_) | Does::Nothing => {}
            }
        }
        let terminal = self.key.id;
        let Program::Runs(running) = &mut self.program else {
            let ended = format!("terminal {terminal}'s program ended");
            return Err(Status::failed_precondition(ended));
        };
        let wrote =
            type_into(terminal, &running.pty, &mut running.unread, &bytes).map_err(|refused| {
                let told = refused_text(terminal, refused);
                match refused {
                    Refused::Behind { .. } => Status::resource_exhausted(told),
                    Refused::Larger { .. } => Status::invalid_argument(told),
                }
            });
        if wrote.is_ok() {
            self.note_input();
        }
        wrote
    }

    fn exited(&mut self, exit: Exit) -> io::Result<bool> {
        if let Program::Runs(running) = &mut self.program {
            running.unread.clear();
        }
        self.drain_pty(LAST_WORDS_BYTES_MAX)?;
        let final_meta = self
            .titles
            .finish(self.screen.title(), self.screen.pwd(), &self.host);
        let ended_statuses = self.screen.program_exited();
        self.statuses_version = self.screen.program_statuses_version();
        self.program = Program::Gone;
        self.dirty = true;
        self.frame()?;
        self.tell_copied(true);
        Ok(matches!(
            self.mux
                .ended(self.key.id, exit, ended_statuses, final_meta),
            AfterExit::Closed
        ))
    }

    fn tell_statuses(&mut self) {
        let version = self.screen.program_statuses_version();
        if version == self.statuses_version {
            return;
        }
        self.statuses_version = version;
        let statuses = self.screen.program_statuses();
        self.mux.program_statuses(self.key.id, statuses);
    }

    fn watcher(&mut self, client: ClientId) -> Option<&mut Watcher> {
        self.watchers
            .iter_mut()
            .find(|watcher| watcher.viewer.client == client)
    }

    fn resized(&mut self, size: Size) -> io::Result<()> {
        if self.screen.size() == size {
            return Ok(());
        }
        let answers = self.screen.resize(size).map_err(io::Error::other)?;
        if let Program::Runs(running) = &self.program {
            running.pty.resize(size)?;
        }
        self.answered(&answers);
        let scrollback = self.screen.scrollback();
        for watcher in &mut self.watchers {
            watcher.back = watcher.back.min(scrollback);
            watcher.invalidate_back();
        }
        self.dirty = true;
        Ok(())
    }

    fn note_input(&mut self) {
        let now = Instant::now();
        if self
            .last_input_told
            .is_some_and(|told| now.saturating_duration_since(told) < INPUT_REPORT_GAP)
        {
            return;
        }
        self.last_input_told = Some(now);
        self.mux.input_seen(self.key.id, SystemTime::now());
    }

    fn tell_focus(&mut self) -> io::Result<()> {
        let focused = self.watchers.iter().any(|watcher| watcher.focused);
        if focused == self.focus_told {
            return Ok(());
        }
        let bytes = self.screen.focus(focused).map_err(io::Error::other)?;
        if !bytes.is_empty() {
            let Program::Runs(running) = &mut self.program else {
                return Ok(());
            };
            if type_into(self.key.id, &running.pty, &mut running.unread, &bytes).is_err() {
                return Ok(());
            }
        }
        self.focus_told = focused;
        Ok(())
    }

    fn queue_input_ack(&mut self, client: ClientId, ack_seq: u64) {
        if let Some(watcher) = self.watcher(client) {
            assert!(!matches!(watcher.dropped, DroppedInput::Aborted));
            watcher.pending_ack = Some(
                watcher
                    .pending_ack
                    .map_or(ack_seq, |existing| existing.max(ack_seq)),
            );
        }
    }

    fn tell_input_acks(&mut self) {
        for watcher in &mut self.watchers {
            let Some(ack_seq) = watcher.pending_ack else {
                continue;
            };
            let ack = api::InputAck {
                terminal: Some(self.key.said()),
                ack_seq,
            };
            match watcher.viewer.frames.try_send_input_ack(ack) {
                Sent::Taken | Sent::Closed => {
                    watcher.pending_ack = None;
                }
                Sent::Full => {}
            }
        }
    }

    fn abort_dropped_watchers(&mut self) {
        assert!(
            self.watchers.len() <= crate::mux::CLIENTS_MAX,
            "a terminal has {} watchers, over {}",
            self.watchers.len(),
            crate::mux::CLIENTS_MAX
        );
        if self.program.owed() {
            return;
        }
        let terminal = self.key.id;
        for watcher in &mut self.watchers {
            let DroppedInput::Pending(_) = watcher.dropped else {
                continue;
            };
            let status = Status::aborted(format!(
                "terminal {terminal} input buffer drained after dropped input"
            ));
            match watcher.viewer.frames.try_send_error(status) {
                Ok(()) | Err(TrySendError::Closed(_)) => {
                    watcher.dropped = DroppedInput::Aborted;
                    watcher.pending_ack = None;
                }
                Err(TrySendError::Full(_)) => {}
            }
        }
    }

    fn signal_while_dropped(
        &mut self,
        client: ClientId,
        session_id: ClientSessionId,
        input: Input,
        seq: NonZeroU64,
        now: Instant,
    ) -> io::Result<()> {
        let dropped = self
            .watcher(client)
            .expect("dropped watcher exists")
            .dropped;
        let DroppedInput::Pending(dropped_seq) = dropped else {
            unreachable!("signal_while_dropped requires pending dropped input");
        };
        assert!(seq >= dropped_seq);
        let Input::Key {
            action,
            key,
            mods,
            text,
            unshifted,
        } = input
        else {
            return Ok(());
        };
        let bytes = self
            .screen
            .key(action, key, mods, text.as_deref(), unshifted)
            .map_err(io::Error::other)?;
        let [byte] = *bytes else {
            return Ok(());
        };
        let terminal = self.key.id;
        let Program::Runs(running) = &mut self.program else {
            return Ok(());
        };
        let key = match key_behind(&running.pty, &running.unread, byte) {
            Ok(Some(key)) => key,
            Ok(None) => return Ok(()),
            Err(error) => {
                eprintln!("lune-mux: terminal {terminal}'s input could not be read: {error}");
                return Ok(());
            }
        };
        let Some(queue) =
            raise_key_behind(terminal, &running.pty, &mut running.unread, key, "dropped")
        else {
            return Ok(());
        };
        self.back(client, None);
        self.note_input();
        if queue == Queue::Flushed {
            assert!(!self.program.owed());
            let watcher = self.watcher(client).expect("dropped watcher exists");
            watcher.dropped = DroppedInput::None;
            let ack = self.input_watermarks.record(session_id, seq, now);
            assert!(ack >= seq);
            self.queue_input_ack(client, ack.get());
        }
        Ok(())
    }

    fn input(&mut self, client: ClientId, input: Input, seq: Option<NonZeroU64>) -> io::Result<()> {
        let now = Instant::now();
        let (session_id, dropped) = match self.watcher(client) {
            Some(watcher) => (watcher.viewer.client_session_id.clone(), watcher.dropped),
            None => (None, DroppedInput::None),
        };
        if matches!(dropped, DroppedInput::Aborted) {
            return Ok(());
        }
        if let Some(seq) = seq {
            let Some(session_id) = session_id.as_ref() else {
                return Ok(());
            };
            if let Some(highest) = self.input_watermarks.highest(session_id, now)
                && seq <= highest
            {
                self.queue_input_ack(client, highest.get());
                return Ok(());
            }
            if let DroppedInput::Pending(dropped_seq) = dropped
                && seq >= dropped_seq
            {
                return self.signal_while_dropped(client, session_id.clone(), input, seq, now);
            }
        }
        if let (Some(seq), DroppedInput::Pending(dropped_seq)) = (seq, dropped) {
            assert!(seq < dropped_seq);
        }
        let typed = input.types();
        if typed {
            self.back(client, None);
        }
        let applied = match self.does(input).map_err(io::Error::other)? {
            Does::Write(bytes) => {
                let terminal = self.key.id;
                let mut wrote = false;
                let mut acked = false;
                let mut refused_reason = None;
                match &mut self.program {
                    Program::Runs(running) => {
                        match type_into(terminal, &running.pty, &mut running.unread, &bytes) {
                            Ok(()) => {
                                wrote = true;
                                acked = true;
                            }
                            Err(refused @ Refused::Larger { .. }) => {
                                let reason = refused_text(terminal, refused);
                                eprintln!("lune-mux: {reason}: input dropped");
                                refused_reason = Some(reason);
                                acked = true;
                            }
                            Err(refused @ Refused::Behind { .. }) => {
                                eprintln!(
                                    "lune-mux: {}: input dropped",
                                    refused_text(terminal, refused)
                                );
                            }
                        }
                    }
                    Program::Gone => {
                        acked = true;
                    }
                }
                if let Some(reason) = refused_reason
                    && let Some(watcher) = self.watcher(client)
                    && matches!(watcher.viewer.frames.try_send_refused(reason), Sent::Full)
                {
                    eprintln!(
                        "lune-mux: viewer {client} had no room to hear terminal {terminal} refused input"
                    );
                }
                if typed && wrote {
                    self.note_input();
                }
                acked
            }
            Does::Scroll(rows) => {
                self.back(client, Some(rows));
                true
            }
            Does::Focus(focused) => match self.watcher(client) {
                Some(watcher) => {
                    watcher.focused = focused;
                    self.tell_focus()?;
                    true
                }
                None => false,
            },
            Does::Nothing => true,
        };
        if let Some(seq) = seq {
            if applied {
                let session_id = session_id.expect("sequenced input checked session_id above");
                let ack = self.input_watermarks.record(session_id, seq, now);
                if let DroppedInput::Pending(dropped_seq) = dropped {
                    assert!(ack < dropped_seq);
                }
                self.queue_input_ack(client, ack.get());
            } else if let Some(watcher) = self.watcher(client) {
                watcher.dropped = match watcher.dropped {
                    DroppedInput::None => DroppedInput::Pending(seq),
                    DroppedInput::Pending(existing) => DroppedInput::Pending(existing.min(seq)),
                    DroppedInput::Aborted => {
                        unreachable!("aborted watcher returned before applying input")
                    }
                };
            }
        }
        Ok(())
    }

    fn does(&mut self, input: Input) -> Result<Does, Error> {
        let size = self.screen.size();
        let within = |column, row| size.holds(column, row);
        let screen = &mut self.screen;
        Ok(match input {
            Input::Key {
                action,
                key,
                mods,
                text,
                unshifted,
            } => Does::Write(screen.key(action, key, mods, text.as_deref(), unshifted)?),
            Input::Paste(text) => Does::Write(screen.paste(&text)?),
            Input::Mouse {
                click,
                mods,
                column,
                row,
            } if within(column, row) => Does::Write(screen.mouse(click, mods, column, row)?),
            Input::Wheel {
                wheel,
                mods,
                column,
                row,
            } if within(column, row) => wheeled(screen, wheel, mods, column, row)?,
            Input::Focus(focused) => Does::Focus(focused),
            Input::Mouse { .. } | Input::Wheel { .. } => Does::Nothing,
            Input::Scroll(rows) => {
                Does::Scroll(isize::try_from(rows).expect("an i32 fits in an isize"))
            }
        })
    }

    fn answered(&mut self, answers: &Answers) {
        let Program::Runs(running) = &mut self.program else {
            return;
        };
        answers_lost(self.key.id, running.unread.answer(answers));
    }

    fn back(&mut self, client: ClientId, by: Option<isize>) {
        let scrollback = self.screen.scrollback();
        let Some(watcher) = self.watcher(client) else {
            return;
        };
        let back = match by {
            None => 0,
            Some(by) => watcher.back.saturating_add_signed(by).min(scrollback),
        };
        assert!(back <= scrollback);
        if back != watcher.back {
            watcher.back = back;
            watcher.stale_back();
            self.dirty = true;
        }
    }

    fn read(&mut self, most: usize) -> io::Result<()> {
        if !self.drain_pty(most)? {
            return Ok(());
        }
        if let Some(update) = self.titles.observed(
            self.screen.title(),
            self.screen.pwd(),
            &self.host,
            Instant::now(),
        ) {
            self.mux.titled(self.key.id, update);
        }
        self.tell_statuses();
        Ok(())
    }

    fn drain_pty(&mut self, most: usize) -> io::Result<bool> {
        let Program::Runs(running) = &mut self.program else {
            return Ok(false);
        };
        let Running {
            pty,
            unread,
            looks,
            pid,
            shell,
            ..
        } = &mut **running;
        let mut drained = Drained::new();
        let first = drained.read_once(
            &mut &pty.near,
            &mut self.buffer,
            &mut self.screen,
            unread,
            most,
        )?;
        let in_front = if drained.marks.is_empty() {
            false
        } else {
            let own_group = Some(Group::of_process(*pid));
            drained.settle_marks(
                &mut &pty.near,
                &mut self.buffer,
                &mut self.screen,
                unread,
                most,
                || pty.front_group() == own_group,
            )?
        };
        answers_lost(
            self.key.id,
            Kept {
                too_long: drained.too_long,
                oldest: drained.oldest,
            },
        );
        if first == 0 {
            assert_eq!(drained.total, 0);
            assert_eq!(drained.marks.len(), 0);
            return Ok(false);
        }
        looks.heard(Instant::now());
        if !drained.marks.is_empty() {
            let now = Now::current();
            let job = |group: Group| {
                let leader = process::process(group.leader())?;
                Some(if leader.stopped {
                    Job::Stopped
                } else {
                    Job::Runs
                })
            };
            shell.read(drained.marks, now, in_front, job);
        }
        if !drained.resume_reports.is_empty() {
            assert!(drained.resume_reports.len() <= RESUME_REPORTS_PER_TURN_MAX);
            let now_wall = SystemTime::now();
            let real_uid = rustix::process::getuid().as_raw();
            let effective_uid = rustix::process::geteuid().as_raw();
            self.resumes.held.apply_reports(
                &drained.resume_reports,
                now_wall,
                real_uid,
                effective_uid,
                &OsInspector,
            );
            self.resumes.tell(self.key.id, &self.mux);
        }
        match drained.copied {
            Some(ClipboardOp::Copy(text)) => {
                let text = Arc::new(text);
                for watcher in &mut self.watchers {
                    watcher.copied = Some(Arc::clone(&text));
                }
            }
            Some(ClipboardOp::Clear) => {
                for watcher in &mut self.watchers {
                    watcher.copied = None;
                }
            }
            None => {}
        }
        self.dirty = true;
        self.advance_watchers(drained.pushed, drained.scrollback_invalidated);
        self.synced = match (self.screen.syncs(), self.synced) {
            (true, None) => Some(Instant::now()),
            (true, since) => since,
            (false, _) => None,
        };
        Ok(true)
    }

    fn tell_copied(&mut self, force: bool) {
        assert!(
            self.watchers.len() <= crate::mux::CLIENTS_MAX,
            "a terminal has {} watchers, over {}",
            self.watchers.len(),
            crate::mux::CLIENTS_MAX
        );
        if !self.watchers.iter().any(|watcher| watcher.copied.is_some()) {
            return;
        }
        if !force && self.copied_at.is_some_and(|at| at.elapsed() < FRAME_GAP) {
            return;
        }
        let mut sent_any = false;
        for watcher in &mut self.watchers {
            let Some(text) = watcher.copied.as_ref() else {
                continue;
            };
            let copied = api::Copied {
                terminal: Some(self.key.said()),
                text: text.as_str().to_owned(),
            };
            match watcher.viewer.frames.try_send_copied(copied) {
                Sent::Taken => {
                    watcher.copied = None;
                    sent_any = true;
                }
                Sent::Closed => {
                    watcher.copied = None;
                }
                Sent::Full => {}
            }
        }
        if sent_any {
            self.copied_at = Some(Instant::now());
        }
    }

    fn write(&mut self) -> io::Result<()> {
        let Program::Runs(running) = &mut self.program else {
            return Ok(());
        };
        let Running { pty, unread, .. } = &mut **running;
        while let Some(lined_up) = unread.line_up() {
            match pty.near.write(lined_up) {
                Ok(written) => {
                    assert!(
                        written > 0,
                        "the program took none of {} bytes",
                        lined_up.len()
                    );
                    unread.sent(written);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error)
                    if error.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) =>
                {
                    unread.clear();
                }
                Err(error) => return Err(error),
            }
        }
        if running.unread.is_empty() {
            self.abort_dropped_watchers();
        }
        Ok(())
    }

    fn frame(&mut self) -> io::Result<()> {
        self.watchers
            .retain(|watcher| !watcher.viewer.frames.is_closed());
        self.tell_focus()?;
        if self.watchers.is_empty() {
            self.dirty = false;
            return Ok(());
        }
        let owed = self.watchers.iter().any(|watcher| watcher.owed);
        let due = self.dirty || owed;
        if !due {
            return Ok(());
        }
        if self
            .synced
            .is_some_and(|since| since.elapsed() >= SYNC_HOLD)
        {
            self.screen.unsync().map_err(io::Error::other)?;
            self.synced = None;
        }
        if self.synced.is_some() || self.framed.elapsed() < FRAME_GAP {
            return Ok(());
        }
        self.framed = Instant::now();
        self.dirty = false;
        let (clusters, tracks) = (self.screen.clusters(), self.screen.tracks_mouse());
        let scrollback = self.screen.scrollback();
        let mut ready = Vec::with_capacity(self.watchers.len());
        for (index, watcher) in self.watchers.iter_mut().enumerate() {
            if watcher.viewer.frames.has_frame_room() {
                ready.push(index);
            } else {
                watcher.owed = true;
            }
        }
        if ready.iter().any(|&index| self.watchers[index].back == 0) {
            let flags = Flags {
                clusters,
                tracks,
                scrollback: Scrollback::at_bottom(scrollback)
                    .expect("a terminal's scrollback is counted in a u32"),
            };
            let drawn = self.screen.drawn().map_err(io::Error::other)?;
            let shown = Shown {
                at: At::Bottom(drawn.draw()),
                flags,
            };
            let mut groups = Vec::new();
            for &index in &ready {
                let watcher = &mut self.watchers[index];
                if watcher.back != 0 {
                    continue;
                }
                let Some(since) = bottom_since(
                    watcher.shown.as_ref(),
                    flags,
                    &drawn,
                    watcher.viewer.scroll_frames,
                ) else {
                    watcher.owed = false;
                    continue;
                };
                if ready.len() == 1 {
                    watcher.deliver_single(self.key, drawn.view(), &since, flags, shown.clone());
                } else {
                    push_since_group(&mut groups, index, since);
                }
            }
            deliver_view_groups(self.key, &mut self.watchers, drawn.view(), &shown, &groups);
        }
        let mut views: Vec<(usize, Arc<ScrolledView>)> = Vec::new();
        for &index in &ready {
            let watcher = &self.watchers[index];
            let back = watcher.back;
            if back == 0 || watcher.fresh_back().is_some() {
                continue;
            }
            if !views.iter().any(|(at, _)| *at == back) {
                let cached = watcher.back_cache();
                let view = Arc::new(
                    self.screen
                        .scrolled_from(back, cached)
                        .map_err(io::Error::other)?,
                );
                views.push((back, view));
            }
        }
        let size = self.screen.size();
        let mut batches: Vec<ScrolledBatch> = Vec::new();
        for &index in &ready {
            let watcher = &mut self.watchers[index];
            if watcher.back == 0 {
                continue;
            }
            let flags = Flags {
                clusters,
                tracks,
                scrollback: Scrollback::scrolled(watcher.back, scrollback)
                    .expect("a watcher's scrollback offset fits within the terminal's scrollback"),
            };
            let (since, scrolled) = if let Some((before, flags_before)) = watcher.fresh_back() {
                assert_eq!(
                    before.view().size(),
                    size,
                    "a fresh look back is the screen's size"
                );
                if flags_before == flags {
                    watcher.owed = false;
                    continue;
                }
                (Since::Changed(Vec::new()), Arc::clone(before))
            } else {
                let scrolled = views
                    .iter()
                    .find(|(back, _)| *back == watcher.back)
                    .map(|(_, view)| Arc::clone(view))
                    .expect("a view from where the client looks, drawn above");
                let Some(since) = back_since(
                    watcher.shown.as_ref(),
                    flags,
                    &scrolled,
                    watcher.viewer.scroll_frames,
                ) else {
                    watcher.freshen_back(scrolled);
                    watcher.owed = false;
                    continue;
                };
                (since, scrolled)
            };
            if ready.len() == 1 {
                let sent = watcher.viewer.frames.try_send_single_frame(
                    self.key,
                    scrolled.view(),
                    &since,
                    flags,
                );
                watcher.apply_sent(
                    sent,
                    Shown {
                        at: At::Back(Back::Fresh(scrolled)),
                        flags,
                    },
                );
            } else if let Some(batch) = batches
                .iter_mut()
                .find(|batch| Arc::ptr_eq(&batch.scrolled, &scrolled) && batch.flags == flags)
            {
                push_since_group(&mut batch.groups, index, since);
            } else {
                batches.push(ScrolledBatch {
                    scrolled,
                    flags,
                    groups: vec![SinceGroup::new(index, since)],
                });
            }
        }
        for batch in batches {
            let shown = Shown {
                at: At::Back(Back::Fresh(Arc::clone(&batch.scrolled))),
                flags: batch.flags,
            };
            deliver_view_groups(
                self.key,
                &mut self.watchers,
                batch.scrolled.view(),
                &shown,
                &batch.groups,
            );
        }
        assert!(views.len() <= self.watchers.len());
        Ok(())
    }

    fn advance_watchers(&mut self, pushed: Pushed, scrollback_invalidated: bool) {
        let scrollback = self.screen.scrollback();
        let rows = usize::from(self.screen.size().get().1);
        let invalidated = scrollback_invalidated || matches!(pushed, Pushed::Lost);
        for watcher in &mut self.watchers {
            let back_before = watcher.back;
            let back_after = pushed.moved(back_before, scrollback);
            assert!(back_after <= scrollback);
            watcher.back = back_after;
            if invalidated {
                watcher.invalidate_back();
            }
            if back_before == 0 {
                assert_eq!(back_after, 0, "a watcher at the bottom stays there");
                continue;
            }
            let pinned = !invalidated
                && match pushed {
                    Pushed::Rows(_) if back_before < rows => false,
                    Pushed::Rows(rows_pushed) => {
                        back_before.checked_add(rows_pushed) == Some(back_after)
                    }
                    Pushed::Lost => false,
                };
            if pinned {
                assert!(
                    back_after >= rows,
                    "a pinned look back shows only scrollback"
                );
            } else {
                watcher.stale_back();
            }
        }
    }
}

impl Watcher {
    fn apply_sent(&mut self, sent: Sent, shown: Shown) {
        match sent {
            Sent::Taken => {
                self.shown = Some(shown);
                self.owed = false;
            }
            Sent::Full => self.owed = true,
            Sent::Closed => self.owed = false,
        }
    }

    fn deliver_single(
        &mut self,
        key: TerminalKey,
        view: &View,
        since: &Since,
        flags: Flags,
        shown: Shown,
    ) {
        let sent = self
            .viewer
            .frames
            .try_send_single_frame(key, view, since, flags);
        self.apply_sent(sent, shown);
    }

    fn fresh_back(&self) -> Option<(&Arc<ScrolledView>, Flags)> {
        match &self.shown {
            Some(Shown {
                at: At::Back(Back::Fresh(scrolled)),
                flags,
            }) => Some((scrolled, *flags)),
            _ => None,
        }
    }

    fn back_cache(&self) -> Option<&ScrolledView> {
        match &self.shown {
            Some(Shown {
                at: At::Back(back), ..
            }) => back.cached(),
            _ => None,
        }
    }

    fn stale_back(&mut self) {
        if let Some(Shown {
            at: At::Back(back), ..
        }) = &mut self.shown
            && let Back::Fresh(scrolled) = back
        {
            *back = Back::Stale(Arc::clone(scrolled));
        }
    }

    fn invalidate_back(&mut self) {
        if let Some(Shown {
            at: At::Back(back), ..
        }) = &mut self.shown
        {
            let scrolled = match back {
                Back::Fresh(scrolled) | Back::Stale(scrolled) => Arc::clone(scrolled),
                Back::Invalidated(_) => return,
            };
            *back = Back::Invalidated(scrolled);
        }
    }

    fn freshen_back(&mut self, scrolled: Arc<ScrolledView>) {
        let Some(Shown {
            at: At::Back(back), ..
        }) = &mut self.shown
        else {
            unreachable!("a look back that needs no frame was shown from back");
        };
        *back = Back::Fresh(scrolled);
    }
}

struct SinceGroup {
    since: Since,
    last: usize,
    others: Vec<usize>,
}

impl SinceGroup {
    fn new(index: usize, since: Since) -> Self {
        Self {
            since,
            last: index,
            others: Vec::new(),
        }
    }

    fn push(&mut self, index: usize) {
        assert!(self.last < index);
        self.others.push(self.last);
        self.last = index;
    }
}

struct ScrolledBatch {
    scrolled: Arc<ScrolledView>,
    flags: Flags,
    groups: Vec<SinceGroup>,
}

fn push_since_group(groups: &mut Vec<SinceGroup>, watcher_index: usize, since: Since) {
    if let Some(group) = groups.iter_mut().find(|group| group.since == since) {
        group.push(watcher_index);
    } else {
        groups.push(SinceGroup::new(watcher_index, since));
    }
}

type TypedTargets<M> = Vec<(usize, mpsc::Sender<Outgoing<M>>)>;
type TypedGroups<'a, M> = Vec<(&'a Since, TypedTargets<M>)>;

fn deliver_view_groups(
    key: TerminalKey,
    watchers: &mut [Watcher],
    view: &View,
    shown: &Shown,
    groups: &[SinceGroup],
) {
    let mut legacy_groups: TypedGroups<'_, api::ToViewer> = Vec::new();
    let mut packed_groups: TypedGroups<'_, api::PackedToViewer> = Vec::new();
    for group in groups {
        let mut legacy = Vec::new();
        let mut packed = Vec::new();
        for &index in group.others.iter().chain(std::iter::once(&group.last)) {
            match &watchers[index].viewer.frames.tx {
                OutgoingTx::Legacy(tx) => legacy.push((index, tx.clone())),
                OutgoingTx::Packed(tx) => packed.push((index, tx.clone())),
            }
        }
        if !legacy.is_empty() {
            legacy_groups.push((&group.since, legacy));
        }
        if !packed.is_empty() {
            packed_groups.push((&group.since, packed));
        }
    }
    if !legacy_groups.is_empty() {
        let frames = frame::batch(
            key,
            view,
            legacy_groups.iter().map(|(since, _)| *since),
            shown.flags,
        );
        for ((_, targets), frame) in legacy_groups.iter().zip(frames) {
            let Some(((last_index, last_tx), others)) = targets.split_last() else {
                continue;
            };
            for (index, tx) in others {
                let sent = try_send_with_permit(
                    tx,
                    &watchers[*index].viewer.frames.frames,
                    api::ToViewer {
                        event: Some(api::to_viewer::Event::Frame(frame.clone())),
                    },
                );
                watchers[*index].apply_sent(sent, shown.clone());
            }
            let sent = try_send_with_permit(
                last_tx,
                &watchers[*last_index].viewer.frames.frames,
                api::ToViewer {
                    event: Some(api::to_viewer::Event::Frame(frame)),
                },
            );
            watchers[*last_index].apply_sent(sent, shown.clone());
        }
    }
    if !packed_groups.is_empty() {
        let frames = frame::batch_packed(
            key,
            view,
            packed_groups.iter().map(|(since, _)| *since),
            shown.flags,
        );
        for ((_, targets), frame) in packed_groups.iter().zip(frames) {
            let Some(((last_index, last_tx), others)) = targets.split_last() else {
                continue;
            };
            for (index, tx) in others {
                let sent = try_send_with_permit(
                    tx,
                    &watchers[*index].viewer.frames.frames,
                    api::PackedToViewer {
                        event: Some(api::packed_to_viewer::Event::Frame(frame.clone())),
                    },
                );
                watchers[*index].apply_sent(sent, shown.clone());
            }
            let sent = try_send_with_permit(
                last_tx,
                &watchers[*last_index].viewer.frames.frames,
                api::PackedToViewer {
                    event: Some(api::packed_to_viewer::Event::Frame(frame)),
                },
            );
            watchers[*last_index].apply_sent(sent, shown.clone());
        }
    }
}

struct Drained {
    total: usize,
    marks: Vec<Mark>,
    resume_reports: VecDeque<Vec<u8>>,
    copied: Option<ClipboardOp>,
    pushed: Pushed,
    scrollback_invalidated: bool,
    too_long: usize,
    oldest: Oldest,
}

impl Drained {
    fn new() -> Drained {
        Drained {
            total: 0,
            marks: Vec::new(),
            resume_reports: VecDeque::new(),
            copied: None,
            pushed: Pushed::Rows(0),
            scrollback_invalidated: false,
            too_long: 0,
            oldest: Oldest::Kept,
        }
    }

    fn read_once(
        &mut self,
        source: &mut impl io::Read,
        buffer: &mut [u8],
        screen: &mut Screen,
        unread: &mut Unread,
        most: usize,
    ) -> io::Result<usize> {
        assert!(most > 0);
        assert_ne!(buffer.len(), 0);
        let mut drained = 0;
        while drained < most {
            let cap = buffer.len().min(most - drained);
            match source.read(&mut buffer[..cap]) {
                Ok(0) => break,
                Ok(read) => {
                    drained += read;
                    let written = screen.write(&buffer[..read]).map_err(io::Error::other)?;
                    let invalidated = written.scrollback_invalidated();
                    let kept = unread.answer(&written.answers);
                    self.too_long += kept.too_long;
                    if kept.oldest == Oldest::Lost {
                        self.oldest = Oldest::Lost;
                    }
                    self.marks.extend(written.marks);
                    for body in written.resume_reports {
                        push_bounded_resume_report(&mut self.resume_reports, body);
                    }
                    if let Some(op) = written.copied {
                        self.copied = Some(op);
                    }
                    self.scrollback_invalidated |= invalidated;
                    self.pushed = self.pushed.then(written.pushed);
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error)
                    if error.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) =>
                {
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        assert!(drained <= most);
        self.total += drained;
        Ok(drained)
    }

    fn settle_marks(
        &mut self,
        source: &mut impl io::Read,
        buffer: &mut [u8],
        screen: &mut Screen,
        unread: &mut Unread,
        most: usize,
        mut is_in_front: impl FnMut() -> bool,
    ) -> io::Result<bool> {
        assert_ne!(self.marks.len(), 0);
        let mut in_front = is_in_front();
        for _ in 0..FRONT_SETTLE_PASSES_MAX {
            if in_front || matches!(self.marks.last(), Some(Mark::Command(_))) {
                break;
            }
            let extra = self.read_once(source, buffer, screen, unread, most)?;
            if extra == 0 {
                break;
            }
            in_front = is_in_front();
        }
        Ok(in_front)
    }
}

fn bottom_since(
    shown: Option<&Shown>,
    flags: Flags,
    drawn: &Drawn<'_>,
    scroll_frames: bool,
) -> Option<Since> {
    assert_eq!(flags.scrollback.back(), 0);
    let Some(shown) = shown else {
        return Some(Since::Whole);
    };
    match &shown.at {
        At::Bottom(draw) => {
            if shown.flags == flags && *draw == drawn.draw() {
                return None;
            }
            Some(if scroll_frames {
                drawn.since(*draw)
            } else {
                drawn.since_changed(*draw)
            })
        }
        At::Back(before) => Some(if scroll_frames {
            drawn.view().since(before.view())
        } else {
            drawn.view().since_changed(before.view())
        }),
    }
}

fn back_since(
    shown: Option<&Shown>,
    flags: Flags,
    scrolled: &ScrolledView,
    scroll_frames: bool,
) -> Option<Since> {
    assert!(flags.scrollback.back() > 0);
    let back = usize::try_from(flags.scrollback.back()).expect("scrollback offset fits usize");
    let total = usize::try_from(flags.scrollback.total()).expect("scrollback count fits usize");
    assert_eq!(scrolled.anchor().top().checked_add(back), Some(total));
    assert_eq!(
        scrolled.anchor().scrollback_rows(),
        back.min(scrolled.view().lines().len())
    );
    let Some(shown) = shown else {
        return Some(Since::Whole);
    };
    match &shown.at {
        At::Back(before) => {
            if shown.flags == flags && before.view() == scrolled.view() {
                return None;
            }
            Some(match (scroll_frames, before.cached()) {
                (true, Some(before)) => scrolled.since(before),
                (true, None) => scrolled.view().since(before.view()),
                (false, _) => scrolled.view().since_changed(before.view()),
            })
        }
        At::Bottom(_) => Some(Since::Whole),
    }
}

fn raise_key_behind(
    terminal: TerminalId,
    pty: &Pty,
    unread: &mut Unread,
    key: SignalKey,
    fallback_action: &str,
) -> Option<Queue> {
    assert_ne!(fallback_action, "");
    let signal = key.signal.name();
    let Raise { queue, signalled } = pty.raise(key);
    if queue == Queue::Flushed {
        unread.clear();
        assert!(unread.is_empty());
    }
    match signalled {
        Ok(()) => {
            eprintln!(
                "lune-mux: terminal {terminal}'s program is behind on its input: {signal} raised"
            );
            Some(queue)
        }
        Err(error) => {
            let queue = queue.name();
            eprintln!(
                "lune-mux: terminal {terminal}'s {signal} could not be raised, its input {queue}: \
                {error}: {fallback_action}"
            );
            None
        }
    }
}

fn type_into(
    terminal: TerminalId,
    pty: &Pty,
    unread: &mut Unread,
    bytes: &[u8],
) -> Result<(), Refused> {
    let [byte] = *bytes else {
        return unread.type_in(bytes);
    };
    let key = match key_behind(pty, unread, byte) {
        Ok(Some(key)) => key,
        Ok(None) => return unread.type_in(bytes),
        Err(error) => {
            eprintln!("lune-mux: terminal {terminal}'s input could not be read: {error}");
            return unread.type_in(bytes);
        }
    };
    if raise_key_behind(terminal, pty, unread, key, "typed").is_some() {
        return Ok(());
    }
    unread.type_in(bytes)
}

fn key_behind(pty: &Pty, unread: &Unread, byte: u8) -> io::Result<Option<SignalKey>> {
    if unread.is_empty() && !pty.line_full()? {
        return Ok(None);
    }
    pty.signal_key(byte)
}

fn refused_text(terminal: TerminalId, refused: Refused) -> String {
    match refused {
        Refused::Behind { typed_bytes } => {
            format!("terminal {terminal} has {typed_bytes} typed bytes unread")
        }
        Refused::Larger { bytes } => {
            format!("terminal {terminal} takes {TYPED_BYTES_MAX} typed bytes at most, not {bytes}")
        }
    }
}

fn answers_lost(terminal: TerminalId, kept: Kept) {
    if kept.too_long > 0 {
        let too_long = kept.too_long;
        eprintln!(
            "lune-mux: terminal {terminal}'s screen gave {too_long} answers too long to keep"
        );
    }
    if kept.oldest == Oldest::Lost {
        eprintln!(
            "lune-mux: terminal {terminal}'s program reads too few answers: the oldest are lost"
        );
    }
}

fn pty_modes(terminal: TerminalId, pty: &Pty) -> Option<crate::pty::Modes> {
    match pty.modes() {
        Ok(modes) => Some(modes),
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::IO.raw_os_error()) => None,
        Err(error) => {
            eprintln!("lune-mux: terminal {terminal}'s modes could not be read: {error}");
            None
        }
    }
}

fn looks_gone(Gone: Gone) -> io::Error {
    io::Error::other("its looks are gone")
}

fn host() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}

fn wheeled(
    screen: &mut Screen,
    wheel: Wheel,
    mods: Mods,
    column: u16,
    row: u16,
) -> Result<Does, Error> {
    if screen.tracks_mouse() {
        return Ok(Does::Write(screen.wheel(wheel, mods, column, row)?));
    }
    if screen.wheel_is_arrows() {
        return Ok(Does::Write(arrows(screen, wheel)?));
    }
    Ok(match wheel {
        Wheel::Up => Does::Scroll(WHEEL_ROWS),
        Wheel::Down => Does::Scroll(-WHEEL_ROWS),
        Wheel::Left | Wheel::Right => Does::Nothing,
    })
}

fn arrows(screen: &mut Screen, wheel: Wheel) -> Result<Vec<u8>, Error> {
    let key = match wheel {
        Wheel::Up => Key::ArrowUp,
        Wheel::Down => Key::ArrowDown,
        Wheel::Left => Key::ArrowLeft,
        Wheel::Right => Key::ArrowRight,
    };
    let mut bytes = Vec::new();
    for _ in 0..WHEEL_ROWS {
        bytes.extend(screen.key(Action::Press, key, Mods::empty(), None, None)?);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn a_signal_key_no_group_takes_is_typed_behind_what_waits() {
        let pty = Pty::opened(Size::new(80, 24).unwrap()).unwrap();
        assert!(pty.signal_key(0x03).unwrap().is_some());
        let mut unread = Unread::default();
        unread.type_in(b"waits").unwrap();
        type_into(TerminalId::next(&mut None), &pty, &mut unread, b"\x03").unwrap();
        assert_eq!(unread.line_up(), Some(&b"waits\x03"[..]));
    }

    #[test]
    fn what_the_program_writes_brings_a_later_look_forward() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let mut schedule = Schedule::first(start);
        schedule.heard(start);
        assert_eq!(schedule.due(), Some(start));
        let Schedule::Scheduled { last, heard, .. } = schedule else {
            panic!("scheduled")
        };
        schedule = Schedule::next(last, heard, start, true);
        assert_eq!(schedule.due(), Some(at(100)));
        let Schedule::Scheduled { last, heard, .. } = schedule else {
            panic!("scheduled")
        };
        schedule = Schedule::next(last, heard, at(100), true);
        assert_eq!(schedule.due(), Some(at(1100)));
        schedule.heard(at(300));
        assert_eq!(schedule.due(), Some(at(300)));
        let Schedule::Scheduled { last, heard, .. } = schedule else {
            panic!("scheduled")
        };
        schedule = Schedule::next(last, heard, at(300), true);
        schedule.heard(at(310));
        assert_eq!(schedule.due(), Some(at(400)));
        let Schedule::Scheduled { last, heard, .. } = schedule else {
            panic!("scheduled")
        };
        schedule = Schedule::next(last, heard, at(400), false);
        assert_eq!(schedule.due(), Some(at(500)));
        let Schedule::Scheduled { last, heard, .. } = schedule else {
            panic!("scheduled")
        };
        schedule = Schedule::next(last, heard, at(500), false);
        assert_eq!(schedule, Schedule::Quiet { last: at(500) });
        assert_eq!(schedule.due(), None);
        schedule.heard(at(520));
        assert_eq!(schedule.due(), Some(at(600)));
    }

    #[test]
    fn a_look_asked_holds_the_next_and_waits_after_it_finishes() {
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let looker = Looker::started(TerminalId::next(&mut None), || {}).unwrap();
        let pid = ProcessId::new(std::process::id()).unwrap();
        let ask = Ask::Foreground {
            program: pid,
            group: Group::of_process(pid),
        };
        let waiting = looker.ask(ask, 0).unwrap();
        let mut looks = Looks::InFlight {
            waiting,
            last: None,
            heard: false,
        };
        looks.heard(at(50));
        assert_eq!(looks.waits_until(), None);
        let Looks::InFlight { last, heard, .. } = looks else {
            panic!("in flight")
        };
        let schedule = Schedule::next(last, heard, at(250), true);
        assert_eq!(schedule.due(), Some(at(350)));
        let Schedule::Scheduled { last, heard, .. } = schedule else {
            panic!("scheduled")
        };
        let schedule = Schedule::next(last, heard, at(350), false);
        assert_eq!(schedule, Schedule::Quiet { last: at(350) });
        assert_eq!(schedule.due(), None);
    }

    #[test]
    fn a_missed_initial_foreground_retries_within_bounds_and_settles_once_seen() {
        let start = Instant::now();
        let mut initial = InitialForeground::pending();
        assert!(!initial.observe(true));
        assert_eq!(initial, InitialForeground::Settled);
        assert!(!initial.observe(false));

        let mut bounded = InitialForeground::pending();
        for attempt in 0..u32::from(INITIAL_LOOK_RETRIES_MAX) {
            let at = start + LOOK_AGAIN * attempt;
            let schedule = Schedule::next(None, false, at, false);
            assert_eq!(schedule, Schedule::Quiet { last: at });
            assert!(bounded.observe(false));
            assert_eq!(schedule.by(at + LOOK_AGAIN).due(), Some(at + LOOK_AGAIN));
        }
        assert_eq!(bounded, InitialForeground::Settled);
        assert!(!bounded.observe(false));

        let mut recovered = InitialForeground::pending();
        assert!(recovered.observe(false));
        assert!(!recovered.observe(true));
        assert_eq!(recovered, InitialForeground::Settled);
        assert!(!recovered.observe(false));
    }

    #[test]
    fn title_updates_coalesce_within_the_window_while_cwd_goes_at_once() {
        use crate::asked::AbsoluteCwd;
        use crate::mux::FinalMeta;

        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let cwd = |path: &str| AbsoluteCwd::of_path(path.to_owned()).unwrap();
        let mut titles = Titles::default();

        assert_eq!(
            titles.observed(Some(String::new()), None, "here", start),
            None
        );
        assert_eq!(titles.due(), None);

        assert_eq!(
            titles.observed(Some("⠋ Task".to_owned()), None, "here", start),
            Some(MetaUpdate::Title("⠋ Task".to_owned())),
        );
        assert_eq!(titles.due(), None);

        assert_eq!(
            titles.observed(Some("⠙ Task".to_owned()), None, "here", at(20)),
            None
        );
        assert_eq!(titles.due(), Some(at(100)));
        assert_eq!(titles.take_due(at(99)), None);

        assert_eq!(
            titles.observed(Some("⠹ Task".to_owned()), None, "here", at(50)),
            None
        );
        assert_eq!(titles.due(), Some(at(100)));

        assert_eq!(
            titles.observed(Some("⠋ Task".to_owned()), None, "here", at(60)),
            None
        );
        assert_eq!(titles.due(), None);

        assert_eq!(
            titles.observed(Some("⠸ Task".to_owned()), None, "here", at(70)),
            None
        );
        assert_eq!(titles.due(), Some(at(100)));
        assert_eq!(titles.take_due(at(100)), Some("⠸ Task".to_owned()));
        assert_eq!(titles.due(), None);

        assert_eq!(
            titles.observed(None, Some("file://there/tmp".to_owned()), "here", at(110)),
            None,
        );
        assert_eq!(
            titles.observed(None, Some("file://here/tmp".to_owned()), "here", at(115)),
            Some(MetaUpdate::Cwd(cwd("/tmp"))),
        );

        assert_eq!(
            titles.observed(Some("⠼ Task".to_owned()), None, "here", at(120)),
            None
        );
        assert_eq!(titles.due(), Some(at(200)));
        assert_eq!(
            titles.observed(None, Some("file://here/var".to_owned()), "here", at(130)),
            Some(MetaUpdate::Both {
                title: "⠼ Task".to_owned(),
                cwd: cwd("/var")
            }),
        );
        assert_eq!(titles.due(), None);

        assert_eq!(
            titles.observed(Some("⠴ Task".to_owned()), None, "here", at(150)),
            None
        );
        assert_eq!(titles.due(), Some(at(230)));
        assert_eq!(
            titles.finish(None, Some("file://here/opt".to_owned()), "here"),
            FinalMeta {
                title: Some("⠴ Task".to_owned()),
                cwd: Some(cwd("/opt"))
            },
        );
        assert_eq!(titles.due(), None);
        assert_eq!(titles.finish(None, None, "here"), FinalMeta::default());
    }

    #[test]
    fn a_cwd_is_one_this_machine_has() {
        let cwd = |said: &str| titles::local_cwd(said, "here").map(|cwd| cwd.as_str().to_owned());
        assert_eq!(cwd("file://here/home/a%20b"), Some("/home/a b".to_owned()));
        assert_eq!(cwd("file://HERE/tmp"), Some("/tmp".to_owned()));
        assert_eq!(cwd("file:///tmp"), Some("/tmp".to_owned()));
        assert_eq!(cwd("file://localhost/tmp"), Some("/tmp".to_owned()));
        assert_eq!(cwd("file://there/tmp"), None);
        assert_eq!(cwd("/tmp"), None);
        assert_eq!(cwd("file://here"), None);
        assert_eq!(cwd("file://here/%FE"), None);
        assert_eq!(cwd("file://here/a%00b"), None);
    }

    #[test]
    fn waking_a_closed_terminal_is_quiet_whether_or_not_bytes_waited() {
        let (wake, woken) = UnixStream::pair().unwrap();
        wake.set_nonblocking(true).unwrap();
        let wake = Wake(Arc::new(wake));
        drop(woken);
        assert!(wake.try_wake().is_ok());

        let (wake, woken) = UnixStream::pair().unwrap();
        wake.set_nonblocking(true).unwrap();
        let wake = Wake(Arc::new(wake));
        assert!(wake.try_wake().is_ok());
        drop(woken);
        assert!(wake.try_wake().is_ok());
    }

    #[test]
    fn viewer_out_bounds_queued_copies_and_preserves_frame_headroom() {
        let (out, mut going) = viewer_channel();
        let copy = || api::Copied {
            terminal: None,
            text: "kept".to_owned(),
        };
        for _ in 0..CLIENT_COPIES_MAX {
            assert_eq!(out.try_send_copied(copy()), Sent::Taken);
        }
        assert_eq!(
            out.try_send_copied(copy()),
            Sent::Full,
            "queued copies are capped at CLIENT_COPIES_MAX"
        );
        assert!(
            out.capacity() > FOR_WORDS,
            "capped copies leave room for frames"
        );

        let first = going.try_recv().unwrap();
        assert_eq!(
            out.try_send_copied(copy()),
            Sent::Full,
            "the permit stays held until Outgoing drops"
        );
        drop(first);
        assert_eq!(
            out.try_send_copied(copy()),
            Sent::Taken,
            "dropping an Outgoing releases its copy permit"
        );

        while going.try_recv().is_ok() {}
        for _ in 0..(CLIENT_MESSAGES - FOR_WORDS) {
            out.try_send(Ok(api::ToViewer { event: None })).unwrap();
        }
        assert_eq!(out.capacity(), FOR_WORDS);
        assert_eq!(
            out.try_send_copied(copy()),
            Sent::Full,
            "copies never consume FOR_WORDS control headroom"
        );
    }

    fn test_thread(size: Size, scrollback_bytes: usize) -> Thread {
        let (_, inbox) = mpsc::channel(MESSAGES_MAX);
        let (_, wants) = watch::channel(Wanted {
            size,
            viewers: Arc::from(Vec::new()),
        });
        let (_exit_tx, exits) = std_mpsc::channel();
        let (_wake, woken) = UnixStream::pair().unwrap();
        let past = Instant::now()
            .checked_sub(FRAME_GAP)
            .unwrap_or_else(Instant::now);
        Thread {
            key: TerminalKey::parse(
                "terminal",
                Some(api::TerminalKey {
                    id: 1,
                    made_at: Some(prost_types::Timestamp {
                        seconds: 60,
                        nanos: 0,
                    }),
                }),
            )
            .unwrap(),
            mux: Mux::new(),
            inbox,
            wants,
            exits,
            closed: Arc::new(AtomicBool::new(false)),
            woken,
            screen: Screen::new(size, scrollback_bytes).unwrap(),
            program: Program::Gone,
            buffer: vec![0; READ_BYTES].into_boxed_slice(),
            watchers: Vec::new(),
            dirty: true,
            framed: past,
            copied_at: None,
            synced: None,
            titles: Titles::default(),
            host: String::from("test"),
            statuses_version: 0,
            resumes: Resumes::new(ProgramResumes::new(
                ResumeToken::generate().unwrap(),
                1,
                None,
            )),
            last_input_told: None,
            focus_told: false,
            input_watermarks: InputWatermarks::default(),
        }
    }

    fn add_watcher(thread: &mut Thread, client: ClientId, back: usize) -> ViewerGoing {
        add_watcher_with_scroll(thread, client, back, false)
    }

    fn add_watcher_with_scroll(
        thread: &mut Thread,
        client: ClientId,
        back: usize,
        scroll_frames: bool,
    ) -> ViewerGoing {
        let (out, rx) = viewer_channel();
        thread.watchers.push(Watcher {
            viewer: Viewer {
                client,
                frames: out,
                colours: Colours::default(),
                came: Arrival::next(&mut None),
                scroll_frames,
                client_session_id: None,
            },
            back,
            shown: None,
            owed: false,
            focused: false,
            copied: None,
            pending_ack: None,
            dropped: DroppedInput::None,
        });
        rx
    }

    fn take_frame(rx: &mut ViewerGoing) -> api::Frame {
        let outgoing = rx.try_recv().unwrap();
        let event = outgoing.into_message().unwrap().event.unwrap();
        let api::to_viewer::Event::Frame(frame) = event else {
            panic!("expected a frame event");
        };
        frame
    }

    fn cached_back(watcher: &Watcher) -> Arc<ScrolledView> {
        let Some(Shown {
            at:
                At::Back(Back::Fresh(scrolled) | Back::Stale(scrolled) | Back::Invalidated(scrolled)),
            ..
        }) = watcher.shown.as_ref()
        else {
            panic!("expected cached At::Back view");
        };
        Arc::clone(scrolled)
    }

    fn fresh(watcher: &Watcher) -> bool {
        watcher.fresh_back().is_some()
    }

    #[test]
    fn pinned_scrolled_watcher_reuses_cached_view_during_streaming() {
        let size = Size::new(20, 4).unwrap();
        let mut thread = test_thread(size, SCROLLBACK_BYTES);
        for index in 0..12 {
            thread
                .screen
                .write(format!("seed-{index:02}\r\n").as_bytes())
                .unwrap();
        }
        let mut clients = None;
        let mut live_rx = add_watcher(&mut thread, ClientId::next(&mut clients), 0);
        let mut scrolled_rx = add_watcher(&mut thread, ClientId::next(&mut clients), 6);
        let past = Instant::now()
            .checked_sub(FRAME_GAP)
            .unwrap_or_else(Instant::now);

        thread.frame().unwrap();
        let _ = take_frame(&mut live_rx);
        let initial_scrolled = take_frame(&mut scrolled_rx);
        assert!(matches!(
            initial_scrolled.rows,
            Some(api::frame::Rows::Whole(_))
        ));
        let cached = cached_back(&thread.watchers[1]);
        assert!(fresh(&thread.watchers[1]));

        for index in 0..3 {
            let before_back = thread.watchers[1].back;
            let written = thread
                .screen
                .write(format!("stream-{index:02}\r\n").as_bytes())
                .unwrap();
            thread.advance_watchers(written.pushed, written.scrollback_invalidated());
            assert!(thread.watchers[1].back > before_back);
            assert!(fresh(&thread.watchers[1]));
            thread.dirty = true;
            thread.framed = past;
            thread.frame().unwrap();

            let _ = take_frame(&mut live_rx);
            let frame = take_frame(&mut scrolled_rx);
            let Some(api::frame::Rows::Changed(changed)) = frame.rows else {
                panic!("expected Changed rows for pinned scrolled viewer");
            };
            assert_eq!(changed.rows, []);
            assert_eq!(
                usize::try_from(frame.scrolled_back).unwrap(),
                thread.watchers[1].back
            );
            assert_eq!(
                usize::try_from(frame.scrollback).unwrap(),
                thread.screen.scrollback()
            );
            assert!(Arc::ptr_eq(&cached, &cached_back(&thread.watchers[1])));
            let back = thread.watchers[1].back;
            assert_eq!(*cached.view(), thread.screen.scrolled(back).unwrap());
        }

        let written = thread.screen.write(b"\ractive-only").unwrap();
        thread.advance_watchers(written.pushed, written.scrollback_invalidated());
        assert!(fresh(&thread.watchers[1]));
        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();

        let live_frame = take_frame(&mut live_rx);
        assert!(matches!(
            live_frame.rows,
            Some(api::frame::Rows::Changed(changed)) if changed.rows.len() == 1
        ));
        assert!(scrolled_rx.try_recv().is_err());
        assert!(Arc::ptr_eq(&cached, &cached_back(&thread.watchers[1])));
        let back = thread.watchers[1].back;
        assert_eq!(*cached.view(), thread.screen.scrolled(back).unwrap());
    }

    #[test]
    fn partial_overlap_scrolled_watcher_rereads_active_screen_changes() {
        let size = Size::new(20, 4).unwrap();
        let mut thread = test_thread(size, SCROLLBACK_BYTES);
        for index in 0..8 {
            thread
                .screen
                .write(format!("seed-{index:02}\r\n").as_bytes())
                .unwrap();
        }
        let mut clients = None;
        let mut scrolled_rx = add_watcher(&mut thread, ClientId::next(&mut clients), 2);
        let past = Instant::now()
            .checked_sub(FRAME_GAP)
            .unwrap_or_else(Instant::now);

        thread.frame().unwrap();
        let _ = take_frame(&mut scrolled_rx);
        let before = cached_back(&thread.watchers[0]);
        assert!(fresh(&thread.watchers[0]));

        let written = thread.screen.write(b"\x1b[1;1HCHANGED").unwrap();
        thread.advance_watchers(written.pushed, written.scrollback_invalidated());
        assert!(!fresh(&thread.watchers[0]));
        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();

        let frame = take_frame(&mut scrolled_rx);
        let Some(api::frame::Rows::Changed(changed)) = frame.rows else {
            panic!("expected Changed rows on partial overlap update");
        };
        assert_ne!(changed.rows, []);
        assert!(fresh(&thread.watchers[0]));
        assert!(!Arc::ptr_eq(&before, &cached_back(&thread.watchers[0])));
    }

    #[test]
    fn scrollback_cap_clamping_invalidates_cached_scrolled_view() {
        let size = Size::new(20, 4).unwrap();
        let mut thread = test_thread(size, SCROLLBACK_BYTES);
        for index in 0..16 {
            thread
                .screen
                .write(format!("cap-{index:04}\r\n").as_bytes())
                .unwrap();
        }
        let scrollback = thread.screen.scrollback();
        assert!(scrollback >= 8);
        let mut clients = None;
        let mut scrolled_rx =
            add_watcher(&mut thread, ClientId::next(&mut clients), scrollback - 2);
        let past = Instant::now()
            .checked_sub(FRAME_GAP)
            .unwrap_or_else(Instant::now);

        thread.frame().unwrap();
        let _ = take_frame(&mut scrolled_rx);
        let before = cached_back(&thread.watchers[0]);
        assert!(fresh(&thread.watchers[0]));

        thread.advance_watchers(Pushed::Rows(5), false);
        assert_eq!(thread.watchers[0].back, scrollback);
        assert!(!fresh(&thread.watchers[0]));

        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();
        let frame = take_frame(&mut scrolled_rx);
        assert_eq!(usize::try_from(frame.scrolled_back).unwrap(), scrollback);
        assert!(fresh(&thread.watchers[0]));
        assert!(!Arc::ptr_eq(&before, &cached_back(&thread.watchers[0])));
    }

    #[test]
    fn pushed_lost_resizes_and_offset_changes_invalidate_cached_scrolled_view() {
        let size = Size::new(20, 4).unwrap();
        let mut thread = test_thread(size, SCROLLBACK_BYTES);
        for index in 0..16 {
            thread
                .screen
                .write(format!("line-{index:02}\r\n").as_bytes())
                .unwrap();
        }
        let mut clients = None;
        let client = ClientId::next(&mut clients);
        let mut scrolled_rx = add_watcher(&mut thread, client, 8);
        let past = Instant::now()
            .checked_sub(FRAME_GAP)
            .unwrap_or_else(Instant::now);

        thread.frame().unwrap();
        let _ = take_frame(&mut scrolled_rx);
        assert!(fresh(&thread.watchers[0]));

        let written = thread.screen.write(b"\x1b[?40h\x1b[?3hwide").unwrap();
        assert!(written.resized);
        thread.advance_watchers(written.pushed, written.scrollback_invalidated());
        assert!(!fresh(&thread.watchers[0]));
        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();
        while scrolled_rx.try_recv().is_ok() {}
        assert!(fresh(&thread.watchers[0]));

        thread.resized(Size::new(24, 4).unwrap()).unwrap();
        assert!(!fresh(&thread.watchers[0]));
        thread.framed = past;
        thread.frame().unwrap();
        let _ = take_frame(&mut scrolled_rx);
        assert!(fresh(&thread.watchers[0]));

        thread.back(client, Some(1));
        assert!(!fresh(&thread.watchers[0]));
        thread.framed = past;
        thread.frame().unwrap();
        let _ = take_frame(&mut scrolled_rx);
        assert!(fresh(&thread.watchers[0]));

        thread.advance_watchers(Pushed::Lost, false);
        assert!(!fresh(&thread.watchers[0]));
    }

    fn cached_anchor(watcher: &Watcher) -> Option<(usize, usize)> {
        watcher
            .back_cache()
            .map(ScrolledView::anchor)
            .map(|anchor| (anchor.top(), anchor.scrollback_rows()))
    }

    #[test]
    fn scrollback_anchor_persists_across_offsets_and_partial_overlap_and_clears_on_eviction() {
        let size = Size::new(20, 4).unwrap();
        let mut thread = test_thread(size, SCROLLBACK_BYTES);
        for index in 0..12 {
            thread
                .screen
                .write(format!("seed-{index:02}\r\n").as_bytes())
                .unwrap();
        }
        let mut clients = None;
        let client = ClientId::next(&mut clients);
        let mut scrolled_rx = add_watcher(&mut thread, client, 2);
        let past = Instant::now()
            .checked_sub(FRAME_GAP)
            .unwrap_or_else(Instant::now);

        thread.frame().unwrap();
        let _ = take_frame(&mut scrolled_rx);
        let initial_scrollback = thread.screen.scrollback();
        assert_eq!(
            cached_anchor(&thread.watchers[0]),
            Some((initial_scrollback - 2, 2))
        );

        let written = thread.screen.write(b"\x1b[1;1HEDIT").unwrap();
        thread.advance_watchers(written.pushed, written.scrollback_invalidated());
        assert!(!fresh(&thread.watchers[0]));
        assert_eq!(
            cached_anchor(&thread.watchers[0]),
            Some((initial_scrollback - 2, 2))
        );
        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();
        let _ = take_frame(&mut scrolled_rx);
        assert_eq!(
            *cached_back(&thread.watchers[0]).view(),
            thread.screen.scrolled(2).unwrap()
        );

        let written = thread.screen.write(b"\x1b[4;1H\r\nstream-1").unwrap();
        thread.advance_watchers(written.pushed, written.scrollback_invalidated());
        assert!(!fresh(&thread.watchers[0]));
        assert!(cached_anchor(&thread.watchers[0]).is_some());
        let back_after_push = thread.watchers[0].back;
        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();
        let _ = take_frame(&mut scrolled_rx);
        assert_eq!(
            *cached_back(&thread.watchers[0]).view(),
            thread.screen.scrolled(back_after_push).unwrap()
        );
        assert_eq!(
            cached_anchor(&thread.watchers[0]),
            Some((
                thread.screen.scrollback() - back_after_push,
                back_after_push.min(4),
            ))
        );

        thread.back(client, Some(1));
        assert!(!fresh(&thread.watchers[0]));
        assert!(cached_anchor(&thread.watchers[0]).is_some());
        let back_after_scroll = thread.watchers[0].back;
        thread.framed = past;
        thread.frame().unwrap();
        let _ = take_frame(&mut scrolled_rx);
        assert_eq!(
            *cached_back(&thread.watchers[0]).view(),
            thread.screen.scrolled(back_after_scroll).unwrap()
        );

        thread.advance_watchers(Pushed::Lost, false);
        assert!(!fresh(&thread.watchers[0]));
        assert_eq!(cached_anchor(&thread.watchers[0]), None);
        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();
        let _ = take_frame(&mut scrolled_rx);
        assert!(cached_anchor(&thread.watchers[0]).is_some());

        thread.resized(Size::new(24, 4).unwrap()).unwrap();
        assert!(!fresh(&thread.watchers[0]));
        assert_eq!(cached_anchor(&thread.watchers[0]), None);

        let mut capped = test_thread(Size::new(200, 4).unwrap(), 1);
        let mut cap_clients = None;
        let cap_client = ClientId::next(&mut cap_clients);
        for index in 0..8 {
            capped
                .screen
                .write(format!("warm-{index:02}\r\n").as_bytes())
                .unwrap();
        }
        let mut cap_rx = add_watcher(&mut capped, cap_client, 3);
        capped.frame().unwrap();
        let _ = take_frame(&mut cap_rx);
        assert!(cached_anchor(&capped.watchers[0]).is_some());

        let mut saw_eviction = false;
        for chunk in 0..200 {
            use std::fmt::Write as _;
            let mut batch = String::new();
            for line in 0..32 {
                let index = chunk * 32 + line;
                let _ = write!(batch, "evict-{index:04}\r\n");
            }
            let written = capped.screen.write(batch.as_bytes()).unwrap();
            capped.advance_watchers(written.pushed, written.scrollback_invalidated());
            if written.evicted {
                saw_eviction = true;
                assert_eq!(cached_anchor(&capped.watchers[0]), None);
                assert!(!fresh(&capped.watchers[0]));
                break;
            }
        }
        assert!(saw_eviction, "expected real scrollback-cap eviction");
        let back_after_eviction = capped.watchers[0].back;
        capped.dirty = true;
        capped.framed = past;
        capped.frame().unwrap();
        let _ = take_frame(&mut cap_rx);
        assert_eq!(
            *cached_back(&capped.watchers[0]).view(),
            capped.screen.scrolled(back_after_eviction).unwrap()
        );
        assert!(cached_anchor(&capped.watchers[0]).is_some());
    }

    #[test]
    fn backpressure_keeps_the_shown_view_stale_until_retry() {
        let size = Size::new(20, 4).unwrap();
        let mut thread = test_thread(size, SCROLLBACK_BYTES);
        for index in 0..16 {
            thread
                .screen
                .write(format!("line-{index:02}\r\n").as_bytes())
                .unwrap();
        }
        let mut clients = None;
        let client = ClientId::next(&mut clients);
        let mut scrolled_rx = add_watcher(&mut thread, client, 6);
        let past = Instant::now()
            .checked_sub(FRAME_GAP)
            .unwrap_or_else(Instant::now);

        thread.frame().unwrap();
        let _ = take_frame(&mut scrolled_rx);
        let before = cached_back(&thread.watchers[0]);
        assert!(fresh(&thread.watchers[0]));

        thread.back(client, Some(2));
        assert!(!fresh(&thread.watchers[0]));

        let out = thread.watchers[0].viewer.frames.clone();
        while out.capacity() > FOR_WORDS {
            out.try_send(Ok(api::ToViewer { event: None })).unwrap();
        }
        thread.framed = past;
        thread.frame().unwrap();
        assert!(thread.watchers[0].owed);
        assert!(!fresh(&thread.watchers[0]));
        assert!(Arc::ptr_eq(&before, &cached_back(&thread.watchers[0])));

        while scrolled_rx.try_recv().is_ok() {}
        thread.framed = past;
        thread.frame().unwrap();
        let frame = take_frame(&mut scrolled_rx);
        assert_eq!(frame.scrolled_back, 8);
        assert!(!thread.watchers[0].owed);
        assert!(fresh(&thread.watchers[0]));
        assert!(!Arc::ptr_eq(&before, &cached_back(&thread.watchers[0])));
    }

    #[test]
    fn grouped_delivery_only_advances_viewers_that_take_the_frame() {
        let mut thread = test_thread(Size::new(8, 2).unwrap(), SCROLLBACK_BYTES);
        let mut clients = None;
        let mut first = add_watcher(&mut thread, ClientId::next(&mut clients), 0);
        let _full = add_watcher(&mut thread, ClientId::next(&mut clients), 0);
        let mut last = add_watcher(&mut thread, ClientId::next(&mut clients), 0);
        let closed = add_watcher(&mut thread, ClientId::next(&mut clients), 0);
        let mut groups = Vec::new();
        for index in 0..thread.watchers.len() {
            push_since_group(&mut groups, index, Since::Whole);
        }
        assert_eq!(groups.len(), 1);
        let out = &thread.watchers[1].viewer.frames;
        for _ in 0..out.capacity() {
            out.try_send(Ok(api::ToViewer { event: None })).unwrap();
        }
        drop(closed);
        thread.watchers[3].owed = true;
        let drawn = thread.screen.drawn().unwrap();
        let shown = Shown {
            at: At::Bottom(drawn.draw()),
            flags: Flags {
                clusters: false,
                tracks: false,
                scrollback: Scrollback::at_bottom(0).unwrap(),
            },
        };
        deliver_view_groups(
            thread.key,
            &mut thread.watchers,
            drawn.view(),
            &shown,
            &groups,
        );
        assert_eq!(take_frame(&mut first), take_frame(&mut last));
        assert!(thread.watchers[0].shown.is_some());
        assert!(thread.watchers[1].shown.is_none());
        assert!(thread.watchers[1].owed);
        assert!(thread.watchers[2].shown.is_some());
        assert!(thread.watchers[3].shown.is_none());
        assert!(!thread.watchers[3].owed);
    }

    #[test]
    fn multi_viewer_bottom_and_scrolled_broadcasts_match_and_preserve_backpressure() {
        let size = Size::new(24, 4).unwrap();
        let mut thread = test_thread(size, SCROLLBACK_BYTES);
        for index in 0..10 {
            thread
                .screen
                .write(format!("seed-{index:02} 中👍🏽\r\n").as_bytes())
                .unwrap();
        }
        let mut clients = None;
        let mut bottom_a = add_watcher(&mut thread, ClientId::next(&mut clients), 0);
        let mut bottom_b = add_watcher(&mut thread, ClientId::next(&mut clients), 0);
        let mut scrolled_a = add_watcher(&mut thread, ClientId::next(&mut clients), 2);
        let mut scrolled_b = add_watcher(&mut thread, ClientId::next(&mut clients), 2);
        let past = Instant::now()
            .checked_sub(FRAME_GAP)
            .unwrap_or_else(Instant::now);

        thread.frame().unwrap();
        let bottom_whole_a = take_frame(&mut bottom_a);
        let bottom_whole_b = take_frame(&mut bottom_b);
        assert_eq!(bottom_whole_a, bottom_whole_b);
        assert!(matches!(
            bottom_whole_a.rows,
            Some(api::frame::Rows::Whole(_))
        ));

        let scrolled_whole_a = take_frame(&mut scrolled_a);
        let scrolled_whole_b = take_frame(&mut scrolled_b);
        assert_eq!(scrolled_whole_a, scrolled_whole_b);
        assert!(Arc::ptr_eq(
            &cached_back(&thread.watchers[2]),
            &cached_back(&thread.watchers[3])
        ));

        let mut bottom_late = add_watcher(&mut thread, ClientId::next(&mut clients), 0);
        let bottom_closed = add_watcher(&mut thread, ClientId::next(&mut clients), 0);
        drop(bottom_closed);

        let full_out = thread.watchers[1].viewer.frames.clone();
        while full_out.capacity() > FOR_WORDS {
            full_out
                .try_send(Ok(api::ToViewer { event: None }))
                .unwrap();
        }

        let written = thread.screen.write(b"\x1b[1;1HEDIT-ROW-0").unwrap();
        thread.advance_watchers(written.pushed, written.scrollback_invalidated());
        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();

        let bottom_diff_a = take_frame(&mut bottom_a);
        assert!(matches!(
            bottom_diff_a.rows,
            Some(api::frame::Rows::Changed(ref changed)) if changed.rows.len() == 1
        ));
        let bottom_late_frame = take_frame(&mut bottom_late);
        assert!(matches!(
            bottom_late_frame.rows,
            Some(api::frame::Rows::Whole(_))
        ));
        assert!(thread.watchers[1].owed);

        let scrolled_diff_a = take_frame(&mut scrolled_a);
        let scrolled_diff_b = take_frame(&mut scrolled_b);
        assert_eq!(scrolled_diff_a, scrolled_diff_b);
        assert!(matches!(
            scrolled_diff_a.rows,
            Some(api::frame::Rows::Changed(ref changed)) if !changed.rows.is_empty()
        ));
        assert!(Arc::ptr_eq(
            &cached_back(&thread.watchers[2]),
            &cached_back(&thread.watchers[3])
        ));

        while bottom_b.try_recv().is_ok() {}
        let written = thread.screen.write(b"\x1b[2;1HEDIT-ROW-1").unwrap();
        thread.advance_watchers(written.pushed, written.scrollback_invalidated());
        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();

        let a_row1 = take_frame(&mut bottom_a);
        let late_row1 = take_frame(&mut bottom_late);
        assert_eq!(a_row1, late_row1);
        assert!(matches!(
            a_row1.rows,
            Some(api::frame::Rows::Changed(ref changed)) if changed.rows.len() == 1
        ));

        let b_rows01 = take_frame(&mut bottom_b);
        assert!(!thread.watchers[1].owed);
        let Some(api::frame::Rows::Changed(changed)) = b_rows01.rows else {
            panic!("expected Changed rows after backpressure recovery");
        };
        assert_eq!(changed.rows.len(), 2);
        assert_eq!(changed.rows[0].index, 0);
        assert_eq!(changed.rows[1].index, 1);
    }

    #[test]
    fn upgraded_watcher_gets_scrolled_frame_while_legacy_watcher_gets_changed() {
        let mut thread = test_thread(Size::new(20, 5).unwrap(), SCROLLBACK_BYTES);
        let mut clients = None;
        let mut upgraded =
            add_watcher_with_scroll(&mut thread, ClientId::next(&mut clients), 0, true);
        let mut legacy =
            add_watcher_with_scroll(&mut thread, ClientId::next(&mut clients), 0, false);

        thread.screen.write(b"a0\r\na1\r\na2\r\na3\r\na4").unwrap();
        let past = Instant::now()
            .checked_sub(FRAME_GAP + Duration::from_millis(10))
            .unwrap();
        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();

        assert!(matches!(
            take_frame(&mut upgraded).rows,
            Some(api::frame::Rows::Whole(_))
        ));
        assert!(matches!(
            take_frame(&mut legacy).rows,
            Some(api::frame::Rows::Whole(_))
        ));

        thread.screen.write(b"\r\na5").unwrap();
        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();

        let upgraded_frame = take_frame(&mut upgraded);
        let legacy_frame = take_frame(&mut legacy);
        let Some(api::frame::Rows::Scrolled(scrolled)) = upgraded_frame.rows else {
            panic!(
                "upgraded watcher should receive Scrolled, got {:?}",
                upgraded_frame.rows
            );
        };
        assert_eq!(scrolled.by, 1);
        assert_eq!(scrolled.rows.len(), 1);
        assert_eq!(scrolled.rows[0].index, 4);

        let Some(api::frame::Rows::Changed(changed)) = legacy_frame.rows else {
            panic!(
                "legacy watcher should receive Changed, got {:?}",
                legacy_frame.rows
            );
        };
        assert_eq!(changed.rows.len(), 5);
    }

    struct ChunkedReader(VecDeque<io::Result<Vec<u8>>>);

    impl io::Read for ChunkedReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some(next) = self.0.pop_front() else {
                return Err(io::Error::from(ErrorKind::WouldBlock));
            };
            let chunk = next?;
            let count = chunk.len().min(buf.len());
            buf[..count].copy_from_slice(&chunk[..count]);
            if count < chunk.len() {
                self.0.push_front(Ok(chunk[count..].to_vec()));
            }
            Ok(count)
        }
    }

    #[test]
    fn settle_marks_drains_following_command_or_shell_return_across_front_change() {
        let size = Size::new(40, 10).unwrap();
        let mut screen = Screen::new(size, SCROLLBACK_BYTES).unwrap();
        let mut unread = Unread::default();
        let mut buffer = vec![0; 1024];
        let mut shell = Shell::default();
        let mut reader = ChunkedReader(VecDeque::from([
            Ok(b"\x1b]133;A\x07".to_vec()),
            Err(io::Error::from(ErrorKind::WouldBlock)),
            Ok(b"\x1b]133;C;cmdline_url=sleep%2030\x07".to_vec()),
        ]));

        let mut drained = Drained::new();
        drained
            .read_once(&mut reader, &mut buffer, &mut screen, &mut unread, 1024)
            .unwrap();
        assert_eq!(drained.marks, [Mark::Prompt]);
        let in_front = drained
            .settle_marks(
                &mut reader,
                &mut buffer,
                &mut screen,
                &mut unread,
                1024,
                || false,
            )
            .unwrap();
        assert!(!in_front);
        shell.read(drained.marks, Now::current(), in_front, |_| None);
        assert!(matches!(
            shell.said(),
            Some(Doing::Going { command, .. })
                if command.as_ref().map(lune_protocol::said::Said::as_str) == Some("sleep 30")
        ));

        let mut reader = ChunkedReader(VecDeque::from([
            Ok(b"\x1b]133;D;0\x07\x1b]133;A\x07".to_vec()),
            Err(io::Error::from(ErrorKind::WouldBlock)),
            Ok(b"\x1b]133;C;cmdline_url=vim\x07".to_vec()),
        ]));
        let mut drained = Drained::new();
        drained
            .read_once(&mut reader, &mut buffer, &mut screen, &mut unread, 1024)
            .unwrap();
        let in_front = drained
            .settle_marks(
                &mut reader,
                &mut buffer,
                &mut screen,
                &mut unread,
                1024,
                || false,
            )
            .unwrap();
        shell.read(drained.marks, Now::current(), in_front, |_| None);
        assert!(matches!(
            shell.said(),
            Some(Doing::Going { command, .. })
                if command.as_ref().map(lune_protocol::said::Said::as_str) == Some("vim")
        ));

        let mut reader = ChunkedReader(VecDeque::from([
            Ok(b"\x1b]133;A\x07".to_vec()),
            Err(io::Error::from(ErrorKind::WouldBlock)),
            Ok(b"\x1b]133;D;0\x07".to_vec()),
        ]));
        let mut checks = VecDeque::from([false, true]);
        let mut drained = Drained::new();
        drained
            .read_once(&mut reader, &mut buffer, &mut screen, &mut unread, 1024)
            .unwrap();
        let in_front = drained
            .settle_marks(
                &mut reader,
                &mut buffer,
                &mut screen,
                &mut unread,
                1024,
                || checks.pop_front().unwrap_or(true),
            )
            .unwrap();
        assert!(in_front);
        shell.read(drained.marks, Now::current(), in_front, |_| None);
        assert!(matches!(
            shell.said(),
            Some(Doing::Ended { command, .. })
                if command.as_ref().map(lune_protocol::said::Said::as_str) == Some("vim")
        ));
    }

    #[test]
    fn settle_marks_ignores_child_prompt_and_bounds_passes() {
        let size = Size::new(40, 10).unwrap();
        let mut screen = Screen::new(size, SCROLLBACK_BYTES).unwrap();
        let mut unread = Unread::default();
        let mut buffer = vec![0; 1024];
        let mut shell = Shell::default();
        let mut reader = ChunkedReader(VecDeque::from([Ok(b"\x1b]133;A\x07".to_vec())]));

        let mut drained = Drained::new();
        drained
            .read_once(&mut reader, &mut buffer, &mut screen, &mut unread, 1024)
            .unwrap();
        let in_front = drained
            .settle_marks(
                &mut reader,
                &mut buffer,
                &mut screen,
                &mut unread,
                1024,
                || false,
            )
            .unwrap();
        assert!(!in_front);
        shell.read(drained.marks, Now::current(), in_front, |_| None);
        assert_eq!(shell.said(), None);

        let mut chunks = VecDeque::from([
            Ok(b"\x1b]133;A\x07".to_vec()),
            Err(io::Error::from(ErrorKind::WouldBlock)),
        ]);
        for _ in 0..(FRONT_SETTLE_PASSES_MAX + 3) {
            chunks.push_back(Ok(b"x".to_vec()));
            chunks.push_back(Err(io::Error::from(ErrorKind::WouldBlock)));
        }
        let mut reader = ChunkedReader(chunks);
        let mut checks = 0;
        let mut drained = Drained::new();
        drained
            .read_once(&mut reader, &mut buffer, &mut screen, &mut unread, 1024)
            .unwrap();
        let in_front = drained
            .settle_marks(
                &mut reader,
                &mut buffer,
                &mut screen,
                &mut unread,
                1024,
                || {
                    checks += 1;
                    false
                },
            )
            .unwrap();
        assert!(!in_front);
        assert_eq!(checks, FRONT_SETTLE_PASSES_MAX + 1);
    }

    #[test]
    fn viewer_out_bounds_queued_frames_and_preserves_word_and_copy_headroom() {
        let (out, mut going) = viewer_channel();
        for _ in 0..CLIENT_FRAMES_MAX {
            assert_eq!(out.try_send_frame(api::Frame::default()), Sent::Taken);
        }
        assert!(!out.has_frame_room());
        assert_eq!(
            out.try_send_frame(api::Frame::default()),
            Sent::Full,
            "queued frames are capped at CLIENT_FRAMES_MAX"
        );
        assert!(
            out.capacity() > FOR_WORDS,
            "capped frames leave FOR_WORDS control headroom"
        );
        assert_eq!(
            out.try_send_copied(api::Copied {
                terminal: None,
                text: "kept".to_owned(),
            }),
            Sent::Taken,
            "capped frames leave room for clipboard copies"
        );

        let first = going.try_recv().unwrap();
        assert_eq!(
            out.try_send_frame(api::Frame::default()),
            Sent::Full,
            "the frame permit stays held until Outgoing drops"
        );
        drop(first);
        assert!(out.has_frame_room());
        assert_eq!(
            out.try_send_frame(api::Frame::default()),
            Sent::Taken,
            "dropping an Outgoing releases its frame permit"
        );
    }

    #[test]
    fn sustained_burst_paces_frames_at_16ms_and_caps_queued_frames() {
        assert_eq!(FRAME_GAP, Duration::from_millis(16));
        let mut thread = test_thread(Size::new(24, 4).unwrap(), SCROLLBACK_BYTES);
        let mut clients = None;
        let mut rx = add_watcher(&mut thread, ClientId::next(&mut clients), 0);

        for index in 0..(CLIENT_FRAMES_MAX + 6) {
            thread
                .screen
                .write(format!("burst-{index:02}\r\n").as_bytes())
                .unwrap();
            thread.dirty = true;
            thread.framed = Instant::now()
                .checked_sub(FRAME_GAP)
                .unwrap_or_else(Instant::now);
            thread.frame().unwrap();
        }
        let mut queued = 0;
        while rx.try_recv().is_ok() {
            queued += 1;
        }
        assert_eq!(
            queued, CLIENT_FRAMES_MAX,
            "undrained viewer queues at most CLIENT_FRAMES_MAX frames"
        );
        assert!(thread.watchers[0].owed);

        let began = lune_waits::Began::now();
        thread.framed = Instant::now();
        thread.screen.write(b"within-gap\r\n").unwrap();
        thread.dirty = true;
        thread.frame().unwrap();
        assert!(
            rx.try_recv().is_err(),
            "no frame emits before FRAME_GAP elapses"
        );

        let target_frames = 4u32;
        let mut emitted = 0u32;
        let mut step = 0usize;
        lune_waits::eventually("burst emits paced frames at 16ms cadence", || {
            step += 1;
            thread
                .screen
                .write(format!("tick-{step}\r\n").as_bytes())
                .unwrap();
            thread.dirty = true;
            thread.frame().unwrap();
            while rx.try_recv().is_ok() {
                emitted += 1;
            }
            (emitted >= target_frames).then_some(())
        });
        assert_eq!(emitted, target_frames);
        began.lasted().at_least(
            FRAME_GAP * target_frames,
            "four paced frames span at least 4 * FRAME_GAP",
        );
    }

    fn add_packed_watcher(
        thread: &mut Thread,
        client: ClientId,
        back: usize,
    ) -> ViewerGoing<api::PackedToViewer> {
        let (out, rx) = packed_viewer_channel();
        thread.watchers.push(Watcher {
            viewer: Viewer {
                client,
                frames: out,
                colours: Colours::default(),
                came: Arrival::next(&mut None),
                scroll_frames: true,
                client_session_id: None,
            },
            back,
            shown: None,
            owed: false,
            focused: false,
            copied: None,
            pending_ack: None,
            dropped: DroppedInput::None,
        });
        rx
    }

    fn take_packed_frame(rx: &mut ViewerGoing<api::PackedToViewer>) -> api::PackedFrame {
        let outgoing = rx.try_recv().unwrap();
        let event = outgoing.into_message().unwrap().event.unwrap();
        let api::packed_to_viewer::Event::Frame(frame) = event else {
            panic!("expected a packed frame event");
        };
        frame
    }

    #[test]
    fn single_packed_viewer_receives_bottom_and_scrolled_back_frames() {
        let mut thread = test_thread(Size::new(16, 2).unwrap(), SCROLLBACK_BYTES);
        let mut clients = None;
        let client = ClientId::next(&mut clients);
        let mut rx = add_packed_watcher(&mut thread, client, 0);
        let past = Instant::now().checked_sub(FRAME_GAP).unwrap();

        for line in 0..8 {
            thread
                .screen
                .write(format!("\x1b[38;2;200;100;50mline-{line:02}\x1b[0m\r\n").as_bytes())
                .unwrap();
        }
        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();

        let bottom_frame = take_packed_frame(&mut rx);
        assert_eq!(bottom_frame.scrolled_back, 0);
        assert!(bottom_frame.scrollback > 0);
        assert_ne!(bottom_frame.styles.len(), 0);
        assert!(matches!(
            bottom_frame.rows,
            Some(api::packed_frame::Rows::Whole(_))
        ));

        thread.back(client, Some(3));
        thread.framed = past;
        thread.frame().unwrap();

        let scrolled_frame = take_packed_frame(&mut rx);
        assert_eq!(scrolled_frame.scrolled_back, 3);
        assert!(matches!(
            scrolled_frame.rows,
            Some(api::packed_frame::Rows::Whole(_))
        ));
    }

    #[test]
    fn mixed_legacy_and_packed_viewers_both_receive_frames_and_copies() {
        let mut thread = test_thread(Size::new(12, 2).unwrap(), SCROLLBACK_BYTES);
        let mut clients = None;
        let mut legacy_rx = add_watcher(&mut thread, ClientId::next(&mut clients), 0);
        let mut packed_rx = add_packed_watcher(&mut thread, ClientId::next(&mut clients), 0);
        let past = Instant::now().checked_sub(FRAME_GAP).unwrap();

        thread.screen.write(b"\x1b[31mhi\x1b[0m\r\nnext").unwrap();
        thread.dirty = true;
        thread.framed = past;
        thread.frame().unwrap();

        let legacy = take_frame(&mut legacy_rx);
        let packed = take_packed_frame(&mut packed_rx);
        assert_eq!(legacy.size, packed.size);
        assert_eq!(legacy.scrollback, packed.scrollback);
        assert!(matches!(legacy.rows, Some(api::frame::Rows::Whole(_))));
        assert!(matches!(
            packed.rows,
            Some(api::packed_frame::Rows::Whole(_))
        ));

        let text = Arc::new(ClipboardText::new("copied".to_owned()).unwrap());
        for watcher in &mut thread.watchers {
            watcher.copied = Some(Arc::clone(&text));
        }
        thread.tell_copied(true);
        let legacy_copy = legacy_rx.try_recv().unwrap().into_message().unwrap();
        let packed_copy = packed_rx.try_recv().unwrap().into_message().unwrap();
        assert!(matches!(
            legacy_copy.event,
            Some(api::to_viewer::Event::Copied(api::Copied { ref text, .. })) if text == "copied"
        ));
        assert!(matches!(
            packed_copy.event,
            Some(api::packed_to_viewer::Event::Copied(api::Copied { ref text, .. }))
                if text == "copied"
        ));
    }

    fn running_test_thread(size: Size) -> (Thread, watch::Sender<Wanted>) {
        let mut thread = test_thread(size, SCROLLBACK_BYTES);
        let (wanted, wants) = watch::channel(Wanted {
            size,
            viewers: Arc::from(Vec::new()),
        });
        let pty = Pty::opened(size).unwrap();
        let looker = Looker::started(thread.key.id, || {}).unwrap();
        let pid = ProcessId::new(std::process::id()).unwrap();
        thread.wants = wants;
        thread.program = Program::Runs(Box::new(Running {
            pty,
            unread: Unread::default(),
            looks: Looks::first(looker),
            initial_foreground: InitialForeground::pending(),
            pid,
            shell: Shell::default(),
            told: Told::default(),
        }));
        (thread, wanted)
    }

    fn take_unread(thread: &mut Thread) -> Vec<u8> {
        let Program::Runs(running) = &mut thread.program else {
            panic!("expected running program");
        };
        let bytes = running.unread.line_up().unwrap_or(&[]).to_vec();
        running.unread.clear();
        bytes
    }

    fn make_viewer(client: ClientId, arrivals: &mut Option<Arrival>) -> (Viewer, ViewerGoing) {
        let (frames, rx) = viewer_channel();
        (
            Viewer {
                client,
                frames,
                colours: Colours::default(),
                came: Arrival::next(arrivals),
                scroll_frames: false,
                client_session_id: None,
            },
            rx,
        )
    }

    #[test]
    fn multi_client_focus_emits_only_on_aggregate_transitions() {
        let size = Size::new(16, 4).unwrap();
        let (mut thread, wanted) = running_test_thread(size);
        thread.screen.write(b"\x1b[?1004h").unwrap();

        let mut clients = None;
        let client_a = ClientId::next(&mut clients);
        let client_b = ClientId::next(&mut clients);
        let stranger = ClientId::next(&mut clients);
        let mut arrivals = None;
        let (viewer_a, _rx_a) = make_viewer(client_a, &mut arrivals);
        let (viewer_b, _rx_b) = make_viewer(client_b, &mut arrivals);

        wanted
            .send(Wanted {
                size,
                viewers: Arc::from(vec![viewer_a.clone(), viewer_b.clone()]),
            })
            .unwrap();
        assert_eq!(thread.want().unwrap(), Held::Still);
        assert_eq!(take_unread(&mut thread), b"");

        thread.input(stranger, Input::Focus(true), None).unwrap();
        assert_eq!(take_unread(&mut thread), b"");

        thread.input(client_a, Input::Focus(true), None).unwrap();
        assert_eq!(take_unread(&mut thread), b"\x1b[I");

        thread.input(client_b, Input::Focus(true), None).unwrap();
        assert_eq!(take_unread(&mut thread), b"");

        thread.input(client_a, Input::Focus(false), None).unwrap();
        assert_eq!(take_unread(&mut thread), b"");

        thread.input(client_b, Input::Focus(false), None).unwrap();
        assert_eq!(take_unread(&mut thread), b"\x1b[O");

        thread.input(client_b, Input::Focus(false), None).unwrap();
        assert_eq!(take_unread(&mut thread), b"");
    }

    #[test]
    fn focus_out_emits_when_last_focused_watcher_departs_reconnects_or_drops() {
        let size = Size::new(16, 4).unwrap();
        let (mut thread, wanted) = running_test_thread(size);
        thread.screen.write(b"\x1b[?1004h").unwrap();

        let mut clients = None;
        let client_a = ClientId::next(&mut clients);
        let client_b = ClientId::next(&mut clients);
        let mut arrivals = None;
        let (viewer_a, _rx_a) = make_viewer(client_a, &mut arrivals);
        let (viewer_b, rx_b) = make_viewer(client_b, &mut arrivals);

        wanted
            .send(Wanted {
                size,
                viewers: Arc::from(vec![viewer_a, viewer_b.clone()]),
            })
            .unwrap();
        assert_eq!(thread.want().unwrap(), Held::Still);

        thread.input(client_a, Input::Focus(true), None).unwrap();
        thread.input(client_b, Input::Focus(true), None).unwrap();
        assert_eq!(take_unread(&mut thread), b"\x1b[I");

        wanted
            .send(Wanted {
                size,
                viewers: Arc::from(vec![viewer_b.clone()]),
            })
            .unwrap();
        assert_eq!(thread.want().unwrap(), Held::Still);
        assert_eq!(take_unread(&mut thread), b"");

        let (viewer_b_reconnected, rx_b_reconnected) = make_viewer(client_b, &mut arrivals);
        drop(rx_b);
        wanted
            .send(Wanted {
                size,
                viewers: Arc::from(vec![viewer_b_reconnected]),
            })
            .unwrap();
        assert_eq!(thread.want().unwrap(), Held::Still);
        assert_eq!(take_unread(&mut thread), b"\x1b[O");

        thread.input(client_b, Input::Focus(true), None).unwrap();
        assert_eq!(take_unread(&mut thread), b"\x1b[I");

        drop(rx_b_reconnected);
        thread.frame().unwrap();
        assert!(thread.watchers.is_empty());
        assert_eq!(take_unread(&mut thread), b"\x1b[O");
    }

    #[test]
    fn focus_a_full_program_refuses_is_told_once_it_reads() {
        let size = Size::new(16, 4).unwrap();
        let (mut thread, wanted) = running_test_thread(size);
        thread.screen.write(b"\x1b[?1004h").unwrap();
        let client = ClientId::next(&mut None);
        let (viewer, _rx) = make_viewer(client, &mut None);
        wanted
            .send(Wanted {
                size,
                viewers: Arc::from(vec![viewer]),
            })
            .unwrap();
        assert_eq!(thread.want().unwrap(), Held::Still);
        let Program::Runs(running) = &mut thread.program else {
            panic!("expected running program");
        };
        let full = vec![b'x'; crate::unread::TYPED_BYTES_MAX];
        running.unread.type_in(&full).unwrap();

        thread.input(client, Input::Focus(true), None).unwrap();
        assert_eq!(take_unread(&mut thread), full);

        thread.frame().unwrap();
        assert_eq!(take_unread(&mut thread), b"\x1b[I");
        thread.frame().unwrap();
        assert_eq!(take_unread(&mut thread), b"");
    }

    #[test]
    fn focus_state_tracks_before_focus_reporting_is_enabled() {
        let size = Size::new(16, 4).unwrap();
        let (mut thread, wanted) = running_test_thread(size);

        let mut clients = None;
        let client_a = ClientId::next(&mut clients);
        let client_b = ClientId::next(&mut clients);
        let mut arrivals = None;
        let (viewer_a, _rx_a) = make_viewer(client_a, &mut arrivals);
        let (viewer_b, _rx_b) = make_viewer(client_b, &mut arrivals);

        wanted
            .send(Wanted {
                size,
                viewers: Arc::from(vec![viewer_a, viewer_b]),
            })
            .unwrap();
        assert_eq!(thread.want().unwrap(), Held::Still);

        thread.input(client_a, Input::Focus(true), None).unwrap();
        thread.input(client_b, Input::Focus(true), None).unwrap();
        assert_eq!(take_unread(&mut thread), b"");

        thread.screen.write(b"\x1b[?1004h").unwrap();

        thread.input(client_a, Input::Focus(false), None).unwrap();
        assert_eq!(take_unread(&mut thread), b"");

        thread.input(client_b, Input::Focus(false), None).unwrap();
        assert_eq!(take_unread(&mut thread), b"\x1b[O");
    }

    #[test]
    fn input_watermarks_evict_lru_at_cap_and_expire_after_ttl() {
        let session = |name: String| {
            ClientSessionId::parse("client_session_id", Some(name))
                .unwrap()
                .unwrap()
        };
        let seq = |n: u64| NonZeroU64::new(n).unwrap();
        let mut watermarks = InputWatermarks::default();
        let start = Instant::now();

        for i in 0..SESSION_WATERMARKS_MAX {
            let id = session(format!("sess-{i}"));
            let expected = seq(u64::try_from(i + 1).unwrap());
            assert_eq!(watermarks.record(id, expected, start), expected);
        }
        assert_eq!(watermarks.entries.len(), SESSION_WATERMARKS_MAX);

        let touched = session("sess-0".to_owned());
        assert_eq!(watermarks.highest(&touched, start), Some(seq(1)));

        let extra = session("sess-overflow".to_owned());
        assert_eq!(watermarks.record(extra.clone(), seq(99), start), seq(99));
        assert_eq!(watermarks.entries.len(), SESSION_WATERMARKS_MAX);

        let evicted = session("sess-1".to_owned());
        assert_eq!(watermarks.highest(&evicted, start), None);
        assert_eq!(watermarks.highest(&touched, start), Some(seq(1)));
        assert_eq!(watermarks.highest(&extra, start), Some(seq(99)));

        assert_eq!(watermarks.record(extra.clone(), seq(50), start), seq(99));
        assert_eq!(watermarks.record(extra.clone(), seq(120), start), seq(120));

        let expired = start + SESSION_WATERMARK_TTL + Duration::from_secs(1);
        assert_eq!(watermarks.highest(&extra, expired), None);
        assert_eq!(watermarks.record(extra.clone(), seq(1), expired), seq(1));
    }

    #[test]
    fn input_ack_never_consumes_for_words_control_headroom() {
        let (out, _rx) = viewer_channel();
        for _ in 0..(CLIENT_MESSAGES - FOR_WORDS) {
            out.try_send(Ok(api::ToViewer { event: None })).unwrap();
        }
        assert_eq!(out.capacity(), FOR_WORDS);
        let ack = api::InputAck {
            terminal: None,
            ack_seq: 1,
        };
        assert_eq!(
            out.try_send_input_ack(ack),
            Sent::Full,
            "input acks never consume FOR_WORDS control headroom"
        );
        assert_eq!(out.capacity(), FOR_WORDS);
    }

    fn add_session_watcher(
        thread: &mut Thread,
        client: ClientId,
        session: ClientSessionId,
    ) -> ViewerGoing {
        let (out, rx) = viewer_channel();
        thread.watchers.push(Watcher {
            viewer: Viewer {
                client,
                frames: out,
                colours: Colours::default(),
                came: Arrival::next(&mut None),
                scroll_frames: true,
                client_session_id: Some(session),
            },
            back: 0,
            shown: None,
            owed: false,
            focused: false,
            copied: None,
            pending_ack: None,
            dropped: DroppedInput::None,
        });
        rx
    }

    #[test]
    fn dropped_sequenced_input_blocks_later_cumulative_ack() {
        let (mut thread, _wanted) = running_test_thread(Size::new(80, 24).unwrap());
        let Program::Runs(running) = &mut thread.program else {
            panic!("expected running program");
        };
        running
            .unread
            .type_in(&vec![b'x'; TYPED_BYTES_MAX])
            .unwrap();
        let client = ClientId::next(&mut None);
        let session = ClientSessionId::parse("client_session_id", Some("sess-drop".to_owned()))
            .unwrap()
            .unwrap();
        let mut rx = add_session_watcher(&mut thread, client, session.clone());

        let seq1 = NonZeroU64::new(1).unwrap();
        let seq2 = NonZeroU64::new(2).unwrap();
        thread
            .input(client, Input::Paste("dropped".to_owned()), Some(seq1))
            .unwrap();
        assert_eq!(thread.watchers[0].dropped, DroppedInput::Pending(seq1));
        assert_eq!(thread.watchers[0].pending_ack, None);
        assert!(rx.try_recv().is_err());

        thread.input(client, Input::Scroll(1), Some(seq2)).unwrap();
        assert_eq!(thread.watchers[0].pending_ack, None);
        assert_eq!(
            thread.input_watermarks.highest(&session, Instant::now()),
            None
        );
    }

    #[test]
    fn refused_larger_sends_refused_and_acknowledges_seq() {
        let (mut thread, _wanted) = running_test_thread(Size::new(80, 24).unwrap());
        let client = ClientId::next(&mut None);
        let session = ClientSessionId::parse("client_session_id", Some("sess-larger".to_owned()))
            .unwrap()
            .unwrap();
        let mut rx = add_session_watcher(&mut thread, client, session.clone());

        let seq1 = NonZeroU64::new(1).unwrap();
        let oversized = "x".repeat(TYPED_BYTES_MAX + 1);
        thread
            .input(client, Input::Paste(oversized), Some(seq1))
            .unwrap();
        assert_eq!(thread.watchers[0].dropped, DroppedInput::None);
        assert_eq!(thread.watchers[0].pending_ack, Some(seq1.get()));
        assert_eq!(
            thread.input_watermarks.highest(&session, Instant::now()),
            Some(seq1)
        );
        let event = rx
            .try_recv()
            .unwrap()
            .into_message()
            .unwrap()
            .event
            .unwrap();
        let expected = refused_text(
            thread.key.id,
            Refused::Larger {
                bytes: TYPED_BYTES_MAX + 1,
            },
        );
        assert!(
            matches!(
                event,
                api::to_viewer::Event::Refused(api::Refused { ref reason }) if reason == &expected
            ),
            "expected Refused event with {expected:?}, got {event:?}"
        );
    }

    #[test]
    fn program_gone_acknowledges_seq_without_refused_or_dropped_seq() {
        let mut thread = test_thread(Size::new(80, 24).unwrap(), 0);
        let client = ClientId::next(&mut None);
        let session = ClientSessionId::parse("client_session_id", Some("sess-gone".to_owned()))
            .unwrap()
            .unwrap();
        let mut rx = add_session_watcher(&mut thread, client, session.clone());

        let seq1 = NonZeroU64::new(1).unwrap();
        thread
            .input(client, Input::Paste("after-exit".to_owned()), Some(seq1))
            .unwrap();
        assert_eq!(thread.watchers[0].dropped, DroppedInput::None);
        assert_eq!(thread.watchers[0].pending_ack, Some(seq1.get()));
        assert_eq!(
            thread.input_watermarks.highest(&session, Instant::now()),
            Some(seq1)
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn abort_dropped_watchers_retries_after_full_channel() {
        let (mut thread, _wanted) = running_test_thread(Size::new(80, 24).unwrap());
        let client = ClientId::next(&mut None);
        let session = ClientSessionId::parse("client_session_id", Some("sess-abort".to_owned()))
            .unwrap()
            .unwrap();
        let mut rx = add_session_watcher(&mut thread, client, session.clone());

        let seq1 = NonZeroU64::new(1).unwrap();
        let seq2 = NonZeroU64::new(2).unwrap();
        thread.watchers[0].dropped = DroppedInput::Pending(seq1);
        thread.watchers[0].pending_ack = Some(0);
        for _ in 0..CLIENT_MESSAGES {
            thread.watchers[0]
                .viewer
                .frames
                .try_send(Ok(api::ToViewer { event: None }))
                .unwrap();
        }

        thread.write().unwrap();
        assert_eq!(thread.watchers[0].dropped, DroppedInput::Pending(seq1));
        assert_eq!(thread.watchers[0].pending_ack, Some(0));
        assert_eq!(thread.aborting(), Some(OWED_RETRY));

        let _ = rx.try_recv().unwrap();
        thread.abort_dropped_watchers();
        assert_eq!(thread.watchers[0].dropped, DroppedInput::Aborted);
        assert_eq!(thread.watchers[0].pending_ack, None);
        assert_eq!(thread.aborting(), None);
        assert_eq!(thread.acking(), None);

        thread.input(client, Input::Scroll(1), Some(seq2)).unwrap();
        thread.input(client, Input::Focus(true), None).unwrap();
        assert!(!thread.watchers[0].focused);
        assert_eq!(thread.watchers[0].pending_ack, None);
        assert_eq!(
            thread.input_watermarks.highest(&session, Instant::now()),
            None
        );

        let mut aborted = None;
        while let Ok(outgoing) = rx.try_recv() {
            if let Err(status) = outgoing.into_message() {
                aborted = Some(status);
            }
        }
        let status = aborted.expect("watcher received Status::aborted after retry");
        assert_eq!(status.code(), tonic::Code::Aborted);
    }

    #[test]
    fn signal_while_dropped_does_not_queue_out_of_order_when_raise_fails() {
        let (mut thread, _wanted) = running_test_thread(Size::new(80, 24).unwrap());
        let initial_bytes = TYPED_BYTES_MAX - 10;
        let Program::Runs(running) = &mut thread.program else {
            panic!("expected running program");
        };
        running.unread.type_in(&vec![b'x'; initial_bytes]).unwrap();

        let client = ClientId::next(&mut None);
        let session =
            ClientSessionId::parse("client_session_id", Some("sess-raise-fail".to_owned()))
                .unwrap()
                .unwrap();
        let _rx = add_session_watcher(&mut thread, client, session.clone());

        let seq1 = NonZeroU64::new(1).unwrap();
        let seq2 = NonZeroU64::new(2).unwrap();
        thread
            .input(
                client,
                Input::Paste("0123456789abcdef".to_owned()),
                Some(seq1),
            )
            .unwrap();
        assert_eq!(thread.watchers[0].dropped, DroppedInput::Pending(seq1));

        thread
            .input(
                client,
                Input::Key {
                    action: Action::Press,
                    key: Key::C,
                    mods: Mods::CTRL,
                    text: None,
                    unshifted: Some('c'),
                },
                Some(seq2),
            )
            .unwrap();
        assert_eq!(thread.watchers[0].dropped, DroppedInput::Pending(seq1));
        assert_eq!(thread.watchers[0].pending_ack, None);
        assert_eq!(
            thread.input_watermarks.highest(&session, Instant::now()),
            None
        );
        let unread_after = take_unread(&mut thread);
        assert_eq!(unread_after.len(), initial_bytes);
        assert!(!unread_after.contains(&0x03));
    }

    #[test]
    fn out_of_order_refused_larger_below_dropped_seq_acks_without_crossing_drop() {
        let (mut thread, _wanted) = running_test_thread(Size::new(80, 24).unwrap());
        let client = ClientId::next(&mut None);
        let session = ClientSessionId::parse("client_session_id", Some("sess-ooo".to_owned()))
            .unwrap()
            .unwrap();
        let mut rx = add_session_watcher(&mut thread, client, session.clone());

        let seq1 = NonZeroU64::new(1).unwrap();
        let seq2 = NonZeroU64::new(2).unwrap();
        thread.watchers[0].dropped = DroppedInput::Pending(seq2);

        let oversized = "x".repeat(TYPED_BYTES_MAX + 1);
        thread
            .input(client, Input::Paste(oversized), Some(seq1))
            .unwrap();
        assert_eq!(thread.watchers[0].dropped, DroppedInput::Pending(seq2));
        assert_eq!(thread.watchers[0].pending_ack, Some(seq1.get()));
        assert_eq!(
            thread.input_watermarks.highest(&session, Instant::now()),
            Some(seq1)
        );
        let event = rx
            .try_recv()
            .unwrap()
            .into_message()
            .unwrap()
            .event
            .unwrap();
        assert!(matches!(event, api::to_viewer::Event::Refused(_)));
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlacedState {
    Signalled,
    Dropped,
    Waiting,
}

#[cfg(test)]
pub(crate) struct StandInWake(Wake);

#[cfg(test)]
impl StandInWake {
    pub(crate) fn new() -> Self {
        let (wake, woken) = UnixStream::pair().expect("stand-in wake pair opens");
        wake.set_nonblocking(true)
            .expect("stand-in wake is nonblocking");
        drop(woken);
        Self(Wake(Arc::new(wake)))
    }

    pub(crate) fn terminal(
        &self,
        size: Size,
    ) -> (TerminalControl, Placing, StandIn, StandInPlacement) {
        let (to, _inbox) = mpsc::channel(MESSAGES_MAX);
        let (placing, placed) = std_mpsc::sync_channel(1);
        let closed = Arc::new(AtomicBool::new(false));
        let (wanted, wants) = watch::channel(Wanted {
            size,
            viewers: Arc::from(Vec::new()),
        });
        let control = TerminalControl {
            sender: TerminalSender {
                to: to.clone(),
                wake: self.0.clone(),
            },
            closed: Arc::clone(&closed),
            wanted,
        };
        let stand_in = StandIn { to, closed, wants };
        assert!(!stand_in.is_closed());
        assert!(stand_in.matches_sender(&control.sender()));
        (
            control,
            Placing(placing),
            stand_in,
            StandInPlacement(placed),
        )
    }
}

#[cfg(test)]
pub(crate) struct StandInPlacement(std_mpsc::Receiver<()>);

#[cfg(test)]
impl StandInPlacement {
    pub(crate) fn take(self) -> PlacedState {
        match self.0.try_recv() {
            Ok(()) => PlacedState::Signalled,
            Err(std_mpsc::TryRecvError::Disconnected) => PlacedState::Dropped,
            Err(std_mpsc::TryRecvError::Empty) => PlacedState::Waiting,
        }
    }
}

#[cfg(test)]
pub(crate) struct StandIn {
    to: mpsc::Sender<ToTerminal>,
    closed: Arc<AtomicBool>,
    wants: watch::Receiver<Wanted>,
}

#[cfg(test)]
impl StandIn {
    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub(crate) fn wanted(&self) -> Wanted {
        self.wants.borrow().clone()
    }

    pub(crate) fn take_wanted_changed(&mut self) -> bool {
        let changed = self.wants.has_changed().unwrap_or(false);
        let _ = self.wants.borrow_and_update();
        changed
    }

    pub(crate) fn matches_sender(&self, sender: &TerminalSender) -> bool {
        self.to.same_channel(&sender.to)
    }
}

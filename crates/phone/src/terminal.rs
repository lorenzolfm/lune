use std::borrow::Cow;
use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::hash::{BuildHasher as _, Hasher as _};
use std::num::{NonZeroU16, NonZeroU64};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

pub use lune_domain::projects::layout::SIDE_MAX;
use lune_domain::projects::{Side, Size};
use lune_protocol::grapheme::Grapheme;
use lune_protocol::moonlight;
use lune_protocol::mux::v1 as mux;
use lune_protocol::packed_frame::{
    DecodedCell, PACKED_STYLES_MAX, PackedColour, PackedEnding, StyleSpec, decode_line,
    decode_styles_with,
};
use lune_protocol::row_shift::RowShift;
use tokio::runtime::Handle;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::{Stream, StreamExt as _};
use tonic::{Code, Status, Streaming};

use crate::api::{self, frames_request, hold_size_request, hold_size_response, show_request};
use crate::core::Rpc;
use crate::model::TerminalKey;
use crate::unanswered::{Refusals, Unanswered};

pub const SAID_HELD: usize = 256;

pub const SIZE_SAID_HELD: usize = 64;

pub const PASTED_BYTES_MAX: usize = 512 * 1024;

pub const UNACKED_PASTE_BYTES_MAX: usize = 1024 * 1024;

const INPUT_STALL_AFTER: Duration = Duration::from_secs(2);

const INPUT_SESSIONS_MAX: usize = 64;

const FIRST_WORDS: usize = 2;

const HOLD_EVENTS_MAX: usize = 2;

const HOLD_TRANSITIONS_MAX: usize = HOLD_EVENTS_MAX + 1;

const NEXT_ATTEMPTS_MAX: usize = 2;

const _: () = assert!(FIRST_WORDS <= SAID_HELD);
const _: () = assert!(SAID_HELD <= u32::MAX as usize);
const _: () = assert!(UNACKED_PASTE_BYTES_MAX >= PASTED_BYTES_MAX);
const _: () = assert!(!INPUT_STALL_AFTER.is_zero());
const _: () = assert!(INPUT_SESSIONS_MAX > 0);
const _: () = assert!(SIZE_SAID_HELD > 1);
const _: () = assert!(PASTED_BYTES_MAX < lune_protocol::CLIPBOARD_BYTES_MAX);
const _: () = assert!(SIDE_MAX < u16::MAX);
const _: () = assert!((SIDE_MAX as usize) * (SIDE_MAX as usize) <= PACKED_STYLES_MAX);
const _: () = assert!(HOLD_EVENTS_MAX == 2);
const _: () = assert!(HOLD_TRANSITIONS_MAX == HOLD_EVENTS_MAX + 1);
const _: () = assert!(NEXT_ATTEMPTS_MAX == 2);

const CLOSED: &str = "the phone closed this terminal";

const HELD: &str = "the view holds the sender of what it is shown";

#[uniffi::export]
#[must_use]
pub fn terminal_side_max() -> u16 {
    SIDE_MAX
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Object)]
#[uniffi::export(Eq, Hash)]
pub struct TerminalSize(Size);

#[uniffi::export]
impl TerminalSize {
    #[uniffi::constructor]
    pub fn new(columns: u16, rows: u16) -> Result<Arc<TerminalSize>, Unanswered> {
        TerminalSize::of(columns, rows).map(Arc::new)
    }

    #[must_use]
    pub fn columns(&self) -> u16 {
        self.0.columns.get()
    }

    #[must_use]
    pub fn rows(&self) -> u16 {
        self.0.rows.get()
    }
}

impl TerminalSize {
    pub fn of(columns: u16, rows: u16) -> Result<TerminalSize, Unanswered> {
        Size::of(columns.into(), rows.into())
            .map(TerminalSize)
            .map_err(|why| Unanswered::refused(format!("size: {why}")))
    }

    #[must_use]
    pub(crate) fn domain(self) -> Size {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Record)]
pub struct Rgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a way a run is drawn apart from the rest, in any combination"
)]
pub struct Run {
    pub column: u16,
    pub width: u16,
    pub text: String,
    pub foreground: Rgb,
    pub background: Option<Rgb>,
    pub bold: bool,
    pub italic: bool,
    pub underlined: bool,
    pub struck: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Row {
    pub runs: Vec<Run>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum CursorShape {
    Block,
    Bar,
    Underline,
    BlockHollow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Cursor {
    pub row: u16,
    pub column: u16,
    pub shape: CursorShape,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Grid {
    pub width: u16,
    pub rows: Vec<Row>,
    pub cursor: Option<Cursor>,
    pub scrolled_back: u32,
    pub scrollback: u32,
    pub foreground: Rgb,
    pub background: Rgb,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ChangedRow {
    pub index: u16,
    pub row: Row,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum GridScroll {
    Up { rows: u16 },
    Down { rows: u16 },
}

impl From<RowShift> for GridScroll {
    fn from(shift: RowShift) -> GridScroll {
        match shift {
            RowShift::Up(rows) => GridScroll::Up { rows: rows.get() },
            RowShift::Down(rows) => GridScroll::Down { rows: rows.get() },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct GridDelta {
    pub scroll: Option<GridScroll>,
    pub rows: Vec<ChangedRow>,
    pub cursor: Option<Cursor>,
    pub scrolled_back: u32,
    pub scrollback: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Framed {
    Shown { grid: Grid },
    Changed { delta: GridDelta },
    Pending { count: u32 },
    Closed,
    Lost { why: String },
    Refused { why: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum End {
    Closed,
    Lost { why: String },
    Refused { why: String },
}

impl End {
    fn unanswered(unanswered: Unanswered) -> End {
        match unanswered {
            Unanswered::Refused { why } => End::Refused {
                why: why.into_message(),
            },
            Unanswered::InDoubt { why } => End::Lost {
                why: why.into_message(),
            },
        }
    }

    fn of(status: &Status) -> End {
        End::unanswered(Unanswered::of(status, Refusals::Others))
    }

    fn unread(why: impl std::fmt::Display) -> End {
        End::unanswered(Unanswered::unread(why))
    }

    fn framed(&self) -> Framed {
        match self {
            End::Closed => Framed::Closed,
            End::Lost { why } => Framed::Lost { why: why.clone() },
            End::Refused { why } => Framed::Refused { why: why.clone() },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum KeyName {
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
}

impl KeyName {
    fn named(self) -> mux::Named {
        match self {
            KeyName::Enter => mux::Named::Enter,
            KeyName::Tab => mux::Named::Tab,
            KeyName::Backspace => mux::Named::Backspace,
            KeyName::Escape => mux::Named::Escape,
            KeyName::Up => mux::Named::Up,
            KeyName::Down => mux::Named::Down,
            KeyName::Left => mux::Named::Left,
            KeyName::Right => mux::Named::Right,
        }
    }
}

struct Palette {
    foreground: Rgb,
    background: Rgb,
    ansi: [Rgb; 16],
}

const fn rgb(red: u8, green: u8, blue: u8) -> Rgb {
    Rgb { red, green, blue }
}

const fn rgb_of(moonlight::Rgb { red, green, blue }: moonlight::Rgb) -> Rgb {
    rgb(red, green, blue)
}

const fn same(one: Rgb, other: Rgb) -> bool {
    one.red == other.red && one.green == other.green && one.blue == other.blue
}

impl From<moonlight::Rgb> for Rgb {
    fn from(colour: moonlight::Rgb) -> Rgb {
        rgb_of(colour)
    }
}

const MOONLIGHT: Palette = Palette {
    foreground: rgb_of(moonlight::TEXT),
    background: rgb_of(moonlight::INK),
    ansi: [
        rgb_of(moonlight::LIFTED),
        rgb_of(moonlight::RED),
        rgb_of(moonlight::GREEN),
        rgb_of(moonlight::YELLOW),
        rgb_of(moonlight::BLUE),
        rgb_of(moonlight::MAUVE),
        rgb_of(moonlight::CYAN),
        rgb_of(moonlight::TEXT),
        rgb_of(moonlight::MUTE),
        rgb_of(moonlight::RED),
        rgb_of(moonlight::GREEN),
        rgb_of(moonlight::YELLOW),
        rgb_of(moonlight::BLUE),
        rgb_of(moonlight::MAUVE),
        rgb_of(moonlight::CYAN),
        rgb_of(moonlight::TEXT),
    ],
};

const _: () = assert!(!same(MOONLIGHT.foreground, MOONLIGHT.background));
const _: () = {
    let mut index = 0;
    while index < MOONLIGHT.ansi.len() {
        assert!(!same(MOONLIGHT.ansi[index], MOONLIGHT.background));
        index += 1;
    }
};

static NEXT_PHONE_SESSION: AtomicU64 = AtomicU64::new(1);

fn new_phone_session_id() -> String {
    let id = NEXT_PHONE_SESSION.fetch_add(1, Ordering::Relaxed);
    let hi = RandomState::new().build_hasher().finish();
    let lo = RandomState::new().build_hasher().finish();
    let session = format!("phone-{hi:016x}{lo:016x}-{id:x}");
    assert_ne!(session, "");
    assert!(session.len() <= lune_protocol::CLIENT_SESSION_ID_BYTES_MAX);
    assert!(!session.chars().any(char::is_control));
    session
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AckSupport {
    Unknown,
    Supported,
    Unsupported,
}

struct SequencedWord {
    seq: NonZeroU64,
    event: mux::typed::Event,
    sent_at: Instant,
}

pub(crate) struct InputReplay {
    client_session_id: String,
    next_seq: u64,
    pending: VecDeque<SequencedWord>,
    paste_bytes: usize,
    ack_support: AckSupport,
    reported_pending: u32,
}

impl InputReplay {
    pub(crate) fn new() -> InputReplay {
        InputReplay {
            client_session_id: new_phone_session_id(),
            next_seq: 0,
            pending: VecDeque::new(),
            paste_bytes: 0,
            ack_support: AckSupport::Unknown,
            reported_pending: 0,
        }
    }

    fn is_replayable(event: &mux::typed::Event) -> bool {
        matches!(
            event,
            mux::typed::Event::Key(_) | mux::typed::Event::Paste(_)
        )
    }

    fn paste_bytes(event: &mux::typed::Event) -> usize {
        match event {
            mux::typed::Event::Paste(paste) => paste.text.len(),
            _ => 0,
        }
    }

    fn on_connect(&mut self) -> String {
        self.ack_support = AckSupport::Unknown;
        self.reported_pending = 0;
        self.client_session_id.clone()
    }

    fn push(
        &mut self,
        event: mux::typed::Event,
        now: Instant,
    ) -> Result<Option<NonZeroU64>, Unanswered> {
        if !Self::is_replayable(&event) || self.ack_support == AckSupport::Unsupported {
            return Ok(None);
        }
        if self.pending.len() >= SAID_HELD {
            return Err(Unanswered::refused(format!(
                "{SAID_HELD} unacknowledged inputs wait already; wait for reconnect"
            )));
        }
        let bytes = Self::paste_bytes(&event);
        if self.paste_bytes.saturating_add(bytes) > UNACKED_PASTE_BYTES_MAX {
            return Err(Unanswered::refused(
                "unacknowledged paste buffer is full; wait for reconnect",
            ));
        }
        let next = self
            .next_seq
            .checked_add(1)
            .expect("sequence number fits in u64");
        let seq = NonZeroU64::new(next).expect("sequence number is non-zero");
        self.next_seq = next;
        self.pending.push_back(SequencedWord {
            seq,
            event,
            sent_at: now,
        });
        self.paste_bytes = self.paste_bytes.saturating_add(bytes);
        assert!(self.pending.len() <= SAID_HELD);
        assert!(self.paste_bytes <= UNACKED_PASTE_BYTES_MAX);
        Ok(Some(seq))
    }

    fn ack(&mut self, ack_seq: u64) -> Option<u32> {
        self.ack_support = AckSupport::Supported;
        while self
            .pending
            .front()
            .is_some_and(|front| front.seq.get() <= ack_seq)
        {
            let dropped = self.pending.pop_front().expect("front exists");
            self.paste_bytes = self
                .paste_bytes
                .saturating_sub(Self::paste_bytes(&dropped.event));
        }
        assert!(self.pending.len() <= SAID_HELD);
        assert!(self.paste_bytes <= UNACKED_PASTE_BYTES_MAX);
        if self.reported_pending > 0 {
            let count = self.pending_count();
            if count != self.reported_pending {
                self.reported_pending = count;
                return Some(count);
            }
        }
        None
    }

    fn note_frame(&mut self) -> Option<u32> {
        if self.ack_support != AckSupport::Unknown {
            return None;
        }
        self.ack_support = AckSupport::Unsupported;
        self.pending.clear();
        self.paste_bytes = 0;
        if self.reported_pending > 0 {
            self.reported_pending = 0;
            return Some(0);
        }
        None
    }

    fn next_stall_deadline(&self) -> Option<Instant> {
        if self.ack_support == AckSupport::Unsupported {
            return None;
        }
        let count = self.pending_count();
        if count == 0 || count == self.reported_pending {
            return None;
        }
        self.pending
            .front()
            .map(|front| front.sent_at + INPUT_STALL_AFTER)
    }

    fn check_stall(&mut self, now: Instant) -> Option<u32> {
        if self.ack_support == AckSupport::Unsupported {
            return None;
        }
        let stalled = self
            .pending
            .front()
            .is_some_and(|front| now.saturating_duration_since(front.sent_at) >= INPUT_STALL_AFTER);
        if !stalled {
            return None;
        }
        let count = self.pending_count();
        if count != self.reported_pending {
            self.reported_pending = count;
            return Some(count);
        }
        None
    }

    fn clear(&mut self) {
        self.pending.clear();
        self.paste_bytes = 0;
        self.reported_pending = 0;
    }

    fn pending_count(&self) -> u32 {
        u32::try_from(self.pending.len()).expect("pending count fits in u32")
    }

    fn replay_words(&self, terminal: mux::TerminalKey) -> Vec<api::FramesRequest> {
        self.pending
            .iter()
            .map(|item| {
                let typed = mux::Typed {
                    terminal: Some(terminal),
                    event: Some(item.event.clone()),
                    seq: Some(item.seq.get()),
                };
                word(mux::from_viewer::Event::Typed(typed))
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SessionKey {
    destination: Option<String>,
    id: u32,
    made_seconds: i64,
    made_nanos: i32,
}

impl SessionKey {
    fn of(on: Option<&api::On>, terminal: mux::TerminalKey) -> SessionKey {
        let (made_seconds, made_nanos) =
            terminal.made_at.map_or((0, 0), |ts| (ts.seconds, ts.nanos));
        SessionKey {
            destination: on.map(|on| on.destination.clone()),
            id: terminal.id,
            made_seconds,
            made_nanos,
        }
    }
}

#[derive(Default)]
pub(crate) struct InputSessions {
    entries: BTreeMap<SessionKey, (u64, Arc<Mutex<InputReplay>>)>,
    next_order: u64,
}

impl InputSessions {
    pub(crate) fn for_terminal(
        &mut self,
        on: Option<&api::On>,
        terminal: mux::TerminalKey,
    ) -> Arc<Mutex<InputReplay>> {
        let key = SessionKey::of(on, terminal);
        self.next_order = self.next_order.saturating_add(1);
        let order = self.next_order;
        if let Some((seen_order, replay)) = self.entries.get_mut(&key) {
            *seen_order = order;
            return Arc::clone(replay);
        }
        if self.entries.len() >= INPUT_SESSIONS_MAX
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (entry_order, _))| *entry_order)
                .map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        let replay = Arc::new(Mutex::new(InputReplay::new()));
        self.entries.insert(key, (order, Arc::clone(&replay)));
        assert!(self.entries.len() <= INPUT_SESSIONS_MAX);
        replay
    }
}

fn greeting(client_session_id: String) -> mux::Greeting {
    let mux_rgb = |Rgb { red, green, blue }: Rgb| mux::Rgb {
        red: red.into(),
        green: green.into(),
        blue: blue.into(),
    };
    let colours = mux::Colours {
        foreground: Some(mux_rgb(MOONLIGHT.foreground)),
        background: Some(mux_rgb(MOONLIGHT.background)),
    };
    mux::Greeting {
        colours: Some(colours),
        runs_in: None,
        scroll_frames: true,
        client_session_id: Some(client_session_id),
    }
}

fn indexed(index: u8) -> Rgb {
    let level = |step: u8| if step == 0 { 0 } else { 55 + 40 * step };
    match index {
        0..=15 => MOONLIGHT.ansi[usize::from(index)],
        16..=231 => {
            let cube = index - 16;
            rgb(level(cube / 36), level(cube / 6 % 6), level(cube % 6))
        }
        232..=255 => {
            let grey = 8 + 10 * (index - 232);
            rgb(grey, grey, grey)
        }
    }
}

fn colour(colour: Option<&mux::Colour>) -> Result<Option<Rgb>, String> {
    let Some(colour) = colour else {
        return Ok(None);
    };
    let byte = |value: u32| u8::try_from(value).ok();
    let read = match colour.is.as_ref().ok_or("a colour is none")? {
        mux::colour::Is::Palette(index) => byte(*index).map(indexed),
        mux::colour::Is::Rgb(given) => match (byte(given.red), byte(given.green), byte(given.blue))
        {
            (Some(red), Some(green), Some(blue)) => Some(rgb(red, green, blue)),
            _ => None,
        },
    };
    read.map(Some)
        .ok_or_else(|| format!("the colour {colour:?} is of none a terminal has"))
}

fn halfway(from: Rgb, to: Rgb) -> Rgb {
    let mid = u8::midpoint;
    rgb(
        mid(from.red, to.red),
        mid(from.green, to.green),
        mid(from.blue, to.blue),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is a way a run is drawn apart from the rest, in any combination"
)]
struct Look {
    foreground: Rgb,
    background: Option<Rgb>,
    bold: bool,
    italic: bool,
    underlined: bool,
    struck: bool,
}

fn packed_colour(colour: Option<PackedColour>) -> Option<Rgb> {
    match colour? {
        PackedColour::Palette(index) => Some(indexed(index)),
        PackedColour::Rgb([red, green, blue]) => Some(rgb(red, green, blue)),
    }
}

#[derive(Clone, Copy)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent terminal display attribute"
)]
struct LookAttrs {
    foreground: Option<Rgb>,
    background: Option<Rgb>,
    bold: bool,
    italic: bool,
    faint: bool,
    inverse: bool,
    invisible: bool,
    underlined: bool,
    struck: bool,
}

impl Look {
    const PLAIN: Look = Look {
        foreground: MOONLIGHT.foreground,
        background: None,
        bold: false,
        italic: false,
        underlined: false,
        struck: false,
    };

    fn resolve(attrs: LookAttrs) -> Look {
        let mut foreground = attrs.foreground.unwrap_or(MOONLIGHT.foreground);
        let mut background = attrs.background;
        if attrs.inverse {
            (foreground, background) =
                (background.unwrap_or(MOONLIGHT.background), Some(foreground));
        }
        let behind = background.unwrap_or(MOONLIGHT.background);
        if attrs.faint {
            foreground = halfway(foreground, behind);
        }
        if attrs.invisible {
            foreground = behind;
        }
        Look {
            foreground,
            background,
            bold: attrs.bold,
            italic: attrs.italic,
            underlined: attrs.underlined,
            struck: attrs.struck,
        }
    }

    fn of(style: Option<&mux::Style>) -> Result<Look, String> {
        let Some(style) = style else {
            return Ok(Look::PLAIN);
        };
        let underlined = !matches!(
            mux::Underline::try_from(style.underline),
            Ok(mux::Underline::None | mux::Underline::Unspecified) | Err(_)
        );
        Ok(Look::resolve(LookAttrs {
            foreground: colour(style.foreground.as_ref())?,
            background: colour(style.background.as_ref())?,
            bold: style.bold,
            italic: style.italic,
            faint: style.faint,
            inverse: style.inverse,
            invisible: style.invisible,
            underlined,
            struck: style.strikethrough,
        }))
    }

    fn from_spec(spec: StyleSpec) -> Look {
        Look::resolve(LookAttrs {
            foreground: packed_colour(spec.foreground),
            background: packed_colour(spec.background),
            bold: spec.bold,
            italic: spec.italic,
            faint: spec.faint,
            inverse: spec.inverse,
            invisible: spec.invisible,
            underlined: spec.underline.is_underlined(),
            struck: spec.strikethrough,
        })
    }

    fn draws(self, text: &str) -> bool {
        self.background.is_some()
            || self.underlined
            || self.struck
            || text.chars().any(|it| it != ' ')
    }
}

struct Open {
    look: Look,
    column: u16,
    text: String,
    width: u16,
}

impl Open {
    fn run(self) -> Option<Run> {
        let Open {
            look,
            column,
            text,
            width,
        } = self;
        if !look.draws(&text) {
            return None;
        }
        let Look {
            foreground,
            background,
            bold,
            italic,
            underlined,
            struck,
        } = look;
        Some(Run {
            column,
            width,
            text,
            foreground,
            background,
            bold,
            italic,
            underlined,
            struck,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CellWidth {
    Narrow,
    Wide,
}

impl CellWidth {
    const fn cells(self) -> u16 {
        match self {
            CellWidth::Narrow => 1,
            CellWidth::Wide => 2,
        }
    }
}

struct RowBuilder {
    width: Side,
    runs: Vec<Run>,
    open: Option<Open>,
    column: u16,
    said: String,
}

impl RowBuilder {
    fn new(width: Side) -> RowBuilder {
        let columns = width.get();
        assert!(columns > 0);
        assert!(columns <= SIDE_MAX);
        RowBuilder {
            width,
            runs: Vec::new(),
            open: None,
            column: 0,
            said: String::with_capacity(usize::from(columns)),
        }
    }

    fn push(
        &mut self,
        text: Cow<'_, str>,
        cell_width: CellWidth,
        look: Look,
    ) -> Result<(), String> {
        let width = self.width.get();
        assert!(self.column <= width);
        let glyph_width = cell_width.cells();
        let past = self
            .column
            .checked_add(glyph_width)
            .filter(|past| *past <= width)
            .ok_or_else(|| format!("a row of {width} columns has glyphs past it"))?;
        self.said.push_str(&text);
        match (cell_width, &mut self.open) {
            (CellWidth::Narrow, Some(held)) if held.look == look => {
                held.text.push_str(&text);
                held.width += 1;
            }
            (CellWidth::Narrow, _) => {
                self.runs.extend(self.open.take().and_then(Open::run));
                self.open = Some(Open {
                    look,
                    column: self.column,
                    text: text.into_owned(),
                    width: 1,
                });
            }
            (CellWidth::Wide, _) => {
                self.runs.extend(self.open.take().and_then(Open::run));
                let wide = Open {
                    look,
                    column: self.column,
                    text: text.into_owned(),
                    width: 2,
                };
                self.runs.extend(wide.run());
            }
        }
        self.column = past;
        assert!(self.column <= width);
        Ok(())
    }

    fn finish(mut self, ending: PackedEnding) -> Result<Row, String> {
        let width = self.width.get();
        assert!(self.column <= width);
        let blank_end = match ending {
            PackedEnding::Here | PackedEnding::Wraps => 0,
            PackedEnding::WrapsWide => 1,
        };
        self.runs.extend(self.open.take().and_then(Open::run));
        if self.column + blank_end != width {
            return Err(format!(
                "a row of {width} columns has glyphs of {}",
                self.column + blank_end
            ));
        }
        let mut drawn_to: u16 = 0;
        for run in &self.runs {
            assert!(
                drawn_to <= run.column,
                "a row's runs go left to right, apart: {:?}",
                self.runs
            );
            drawn_to = run.column + run.width;
        }
        assert!(
            drawn_to <= width,
            "a row's runs end inside its {width} columns: {:?}",
            self.runs
        );
        let text = match self.said.trim_end_matches(' ').len() {
            0 => String::new(),
            trimmed => {
                self.said.truncate(trimmed);
                self.said
            }
        };
        Ok(Row {
            runs: self.runs,
            text,
        })
    }
}

fn row(line: mux::Line, width: Side) -> Result<Row, String> {
    let ending = PackedEnding::from_api(line.ending)?;
    let mut builder = RowBuilder::new(width);
    for glyph in line.glyphs {
        let look = Look::of(glyph.style.as_ref())?;
        let (text, cell_width) = match glyph.shows.ok_or("a glyph shows nothing")? {
            mux::glyph::Shows::Blank(mux::Blank {}) => (Cow::Borrowed(" "), CellWidth::Narrow),
            mux::glyph::Shows::Narrow(mux::Narrow { grapheme: given }) => (
                Cow::Owned(
                    Grapheme::new(given)
                        .map_err(|error| error.to_string())?
                        .into_string(),
                ),
                CellWidth::Narrow,
            ),
            mux::glyph::Shows::Wide(mux::Wide { grapheme: given }) => (
                Cow::Owned(
                    Grapheme::new(given)
                        .map_err(|error| error.to_string())?
                        .into_string(),
                ),
                CellWidth::Wide,
            ),
        };
        builder.push(text, cell_width, look)?;
    }
    builder.finish(ending)
}

fn packed_row(line: &mux::PackedLine, width: Side, styles: &[Look]) -> Result<Row, String> {
    let columns = width.cells();
    assert!(columns.get() <= SIDE_MAX);
    let mut builder = RowBuilder::new(width);
    let ending = decode_line(line, columns, styles, &Look::PLAIN, |cell, &look| {
        let (text, cell_width) = match cell {
            DecodedCell::Blank => (Cow::Borrowed(" "), CellWidth::Narrow),
            DecodedCell::Narrow(grapheme) => {
                (Cow::Owned(grapheme.into_string()), CellWidth::Narrow)
            }
            DecodedCell::Wide(grapheme) => (Cow::Owned(grapheme.into_string()), CellWidth::Wide),
        };
        builder
            .push(text, cell_width, look)
            .expect("decode_line bounds cells to row columns");
    })?;
    Ok(builder
        .finish(ending)
        .expect("decode_line fills every column up to ending"))
}

struct ChangedRows {
    dirty: Vec<bool>,
    painted: Vec<(usize, Row)>,
}

fn collect_changed_rows<R, L>(
    rows: Vec<R>,
    size: Size,
    mut split: impl FnMut(R) -> (u32, Option<L>),
    mut decode: impl FnMut(L) -> Result<Row, String>,
) -> Result<ChangedRows, String> {
    let height = size.rows.get();
    let rows_max = usize::from(height);
    if rows.len() > rows_max {
        return Err(format!("a frame of {height} rows changes {}", rows.len()));
    }
    let expected_count = rows.len();
    assert!(expected_count <= rows_max);
    assert!(rows_max <= usize::from(SIDE_MAX));
    let mut dirty = vec![false; rows_max];
    let mut painted = Vec::with_capacity(expected_count);
    for item in rows {
        let (index, line) = split(item);
        let at = usize::try_from(index).ok().filter(|at| *at < dirty.len());
        let at = at.ok_or_else(|| format!("a frame has no row {index}"))?;
        if std::mem::replace(&mut dirty[at], true) {
            return Err(format!("a frame changes row {index} twice"));
        }
        let line = line.ok_or("a row of a frame has no line")?;
        painted.push((at, decode(line)?));
    }
    assert_eq!(painted.len(), expected_count);
    assert!(painted.len() <= rows_max);
    Ok(ChangedRows { dirty, painted })
}

fn changed_rows(rows: Vec<mux::Row>, size: Size) -> Result<ChangedRows, String> {
    collect_changed_rows(
        rows,
        size,
        |mux::Row { index, line }| (index, line),
        |line| row(line, size.columns),
    )
}

fn changed_packed_rows(
    rows: Vec<mux::PackedRow>,
    size: Size,
    styles: &[Look],
) -> Result<ChangedRows, String> {
    collect_changed_rows(
        rows,
        size,
        |mux::PackedRow { index, line }| (index, line),
        |line| packed_row(&line, size.columns, styles),
    )
}

fn frame_size(size: Option<mux::Size>) -> Result<Size, String> {
    let size = size.ok_or("a frame has no size")?;
    let columns = Side::of("columns", size.columns)
        .map_err(|_| format!("a frame's columns are {}", size.columns))?;
    let rows =
        Side::of("rows", size.rows).map_err(|_| format!("a frame's rows are {}", size.rows))?;
    Ok(Size { columns, rows })
}

fn shown_size(grid: &Grid) -> Size {
    let rows = u32::try_from(grid.rows.len()).expect("a grid has at most SIDE_MAX rows");
    Size::of(u32::from(grid.width), rows).expect("a shown grid has a valid size")
}

enum Pending {
    None,
    Whole,
    Changed {
        shift: Option<RowShift>,
        dirty: Vec<bool>,
    },
}

enum CombinedShift {
    Kept(Option<RowShift>),
    Whole,
}

fn combine_shift(prior: Option<RowShift>, shift: RowShift, rows: NonZeroU16) -> CombinedShift {
    let combined = prior.map_or(0, RowShift::by) + shift.by();
    let Some(magnitude) = u16::try_from(combined.unsigned_abs())
        .ok()
        .filter(|count| *count < rows.get())
    else {
        return CombinedShift::Whole;
    };
    match NonZeroU16::new(magnitude) {
        None => CombinedShift::Kept(None),
        Some(count) if combined > 0 => CombinedShift::Kept(Some(RowShift::Up(count))),
        Some(count) => CombinedShift::Kept(Some(RowShift::Down(count))),
    }
}

struct Shown {
    grid: Grid,
    pending: Pending,
    pending_input: Option<u32>,
}

enum Seen {
    Opening { pending_input: Option<u32> },
    Shown(Shown),
    Ended(End),
}

impl Seen {
    fn opening() -> Seen {
        Seen::Opening {
            pending_input: None,
        }
    }
}

#[derive(Clone, Copy)]
struct FrameMeta {
    size: Size,
    cursor: Option<Cursor>,
    scrolled_back: u32,
    scrollback: u32,
}

struct Painter {
    terminal: mux::TerminalKey,
}

impl Painter {
    fn new(terminal: mux::TerminalKey) -> Painter {
        Painter { terminal }
    }

    fn meta(
        &self,
        terminal: Option<&mux::TerminalKey>,
        size: Option<mux::Size>,
        scrolled_back: u32,
        scrollback: u32,
        cursor: Option<&mux::Cursor>,
    ) -> Result<FrameMeta, String> {
        if terminal != Some(&self.terminal) {
            return Err(format!(
                "a frame is of {terminal:?}, which the phone does not show"
            ));
        }
        let size = frame_size(size)?;
        if scrolled_back > scrollback {
            return Err(format!(
                "a frame is {scrolled_back} lines back of the {scrollback} it keeps"
            ));
        }
        let cursor = cursor.map(|cursor| cursor_of(cursor, size)).transpose()?;
        Ok(FrameMeta {
            size,
            cursor,
            scrolled_back,
            scrollback,
        })
    }

    fn apply_whole(seen: &mut Seen, meta: FrameMeta, rows: Vec<Row>) {
        assert_eq!(rows.len(), usize::from(meta.size.rows.get()));
        assert!(meta.scrolled_back <= meta.scrollback);
        let pending_input = match seen {
            Seen::Opening { pending_input } => *pending_input,
            Seen::Shown(shown) => shown.pending_input,
            Seen::Ended(_) => None,
        };
        let (foreground, background) = (MOONLIGHT.foreground, MOONLIGHT.background);
        let grid = Grid {
            width: meta.size.columns.get(),
            rows,
            cursor: meta.cursor,
            scrolled_back: meta.scrolled_back,
            scrollback: meta.scrollback,
            foreground,
            background,
        };
        *seen = Seen::Shown(Shown {
            grid,
            pending: Pending::Whole,
            pending_input,
        });
    }

    fn apply_changed(
        seen: &mut Seen,
        meta: FrameMeta,
        decode: impl FnOnce(Size) -> Result<ChangedRows, String>,
    ) -> Result<(), String> {
        assert!(meta.scrolled_back <= meta.scrollback);
        let (width, height) = meta.size.get();
        let shown = match seen {
            Seen::Shown(shown) if shown_size(&shown.grid) == meta.size => shown,
            Seen::Opening { .. } | Seen::Shown(_) | Seen::Ended(_) => {
                return Err(format!(
                    "a frame changes rows of a {width}x{height} screen the phone has not seen whole"
                ));
            }
        };
        assert_eq!(shown.grid.rows.len(), usize::from(height));
        let ChangedRows {
            dirty: changed,
            painted,
        } = decode(meta.size)?;
        assert_eq!(changed.len(), shown.grid.rows.len());
        match &mut shown.pending {
            Pending::Whole => {
                for (at, row) in painted {
                    shown.grid.rows[at] = row;
                }
            }
            Pending::None => {
                for (at, row) in painted {
                    shown.grid.rows[at] = row;
                }
                shown.pending = Pending::Changed {
                    shift: None,
                    dirty: changed,
                };
            }
            Pending::Changed { dirty, .. } => {
                assert_eq!(dirty.len(), shown.grid.rows.len());
                for (at, row) in painted {
                    shown.grid.rows[at] = row;
                    dirty[at] = true;
                }
            }
        }
        (
            shown.grid.cursor,
            shown.grid.scrolled_back,
            shown.grid.scrollback,
        ) = (meta.cursor, meta.scrolled_back, meta.scrollback);
        Ok(())
    }

    fn apply_scrolled(
        seen: &mut Seen,
        meta: FrameMeta,
        by: i32,
        decode: impl FnOnce(Size) -> Result<ChangedRows, String>,
    ) -> Result<(), String> {
        assert!(meta.scrolled_back <= meta.scrollback);
        let (width, height) = meta.size.get();
        let shown = match seen {
            Seen::Shown(shown) if shown_size(&shown.grid) == meta.size => shown,
            Seen::Opening { .. } | Seen::Shown(_) | Seen::Ended(_) => {
                return Err(format!(
                    "a frame scrolls rows of a {width}x{height} screen the phone has not seen whole"
                ));
            }
        };
        assert_eq!(shown.grid.rows.len(), usize::from(height));
        let shift =
            RowShift::within(by, meta.size.rows.cells()).map_err(|error| error.to_string())?;
        let ChangedRows {
            dirty: changed,
            painted,
        } = decode(meta.size)?;
        assert_eq!(changed.len(), shown.grid.rows.len());
        shift
            .said_by(painted.iter().map(|(at, _)| *at), usize::from(height))
            .map_err(|error| error.to_string())?;
        shift.rotate(&mut shown.grid.rows);
        match &mut shown.pending {
            Pending::Whole => {
                for (at, row) in painted {
                    shown.grid.rows[at] = row;
                }
            }
            Pending::None => {
                for (at, row) in painted {
                    shown.grid.rows[at] = row;
                }
                shown.pending = Pending::Changed {
                    shift: Some(shift),
                    dirty: changed,
                };
            }
            Pending::Changed {
                shift: prior,
                dirty,
            } => match combine_shift(*prior, shift, meta.size.rows.cells()) {
                CombinedShift::Whole => {
                    for (at, row) in painted {
                        shown.grid.rows[at] = row;
                    }
                    shown.pending = Pending::Whole;
                }
                CombinedShift::Kept(combined) => {
                    assert_eq!(dirty.len(), shown.grid.rows.len());
                    *prior = combined;
                    shift.rotate(dirty);
                    for (at, row) in painted {
                        shown.grid.rows[at] = row;
                        dirty[at] = true;
                    }
                }
            },
        }
        (
            shown.grid.cursor,
            shown.grid.scrolled_back,
            shown.grid.scrollback,
        ) = (meta.cursor, meta.scrolled_back, meta.scrollback);
        Ok(())
    }

    fn painted(&self, seen: &mut Seen, frame: mux::Frame) -> Result<bool, String> {
        if let Seen::Ended(_) = seen {
            return Ok(false);
        }
        let meta = self.meta(
            frame.terminal.as_ref(),
            frame.size,
            frame.scrolled_back,
            frame.scrollback,
            frame.cursor.as_ref(),
        )?;
        let height = meta.size.rows.get();
        match frame.rows.ok_or("a frame has no rows")? {
            mux::frame::Rows::Whole(mux::Whole { lines }) => {
                if lines.len() != usize::from(height) {
                    return Err(format!("a frame of {height} rows has {}", lines.len()));
                }
                let rows = lines.into_iter().map(|line| row(line, meta.size.columns));
                let rows = rows.collect::<Result<_, _>>()?;
                Painter::apply_whole(seen, meta, rows);
            }
            mux::frame::Rows::Changed(mux::Changed { rows }) => {
                Painter::apply_changed(seen, meta, |size| changed_rows(rows, size))?;
            }
            mux::frame::Rows::Scrolled(mux::Scrolled { by, rows }) => {
                Painter::apply_scrolled(seen, meta, by, |size| changed_rows(rows, size))?;
            }
        }
        Ok(true)
    }

    fn painted_packed(&self, seen: &mut Seen, frame: mux::PackedFrame) -> Result<bool, String> {
        if let Seen::Ended(_) = seen {
            return Ok(false);
        }
        let meta = self.meta(
            frame.terminal.as_ref(),
            frame.size,
            frame.scrolled_back,
            frame.scrollback,
            frame.cursor.as_ref(),
        )?;
        let raw_rows = frame.rows.ok_or("a frame has no rows")?;
        let (width, height) = meta.size.get();
        let max_styles = usize::from(width) * usize::from(height);
        assert!(max_styles <= PACKED_STYLES_MAX);
        match raw_rows {
            mux::packed_frame::Rows::Whole(mux::PackedWhole { lines }) => {
                if lines.len() != usize::from(height) {
                    return Err(format!("a frame of {height} rows has {}", lines.len()));
                }
                let styles = decode_styles_with(&frame.styles, max_styles, Look::from_spec)?;
                let rows = lines
                    .iter()
                    .map(|line| packed_row(line, meta.size.columns, &styles))
                    .collect::<Result<Vec<_>, _>>()?;
                Painter::apply_whole(seen, meta, rows);
            }
            mux::packed_frame::Rows::Changed(mux::PackedChanged { rows }) => {
                Painter::apply_changed(seen, meta, |size| {
                    let styles = decode_styles_with(&frame.styles, max_styles, Look::from_spec)?;
                    changed_packed_rows(rows, size, &styles)
                })?;
            }
            mux::packed_frame::Rows::Scrolled(mux::PackedScrolled { by, rows }) => {
                Painter::apply_scrolled(seen, meta, by, |size| {
                    let styles = decode_styles_with(&frame.styles, max_styles, Look::from_spec)?;
                    changed_packed_rows(rows, size, &styles)
                })?;
            }
        }
        Ok(true)
    }
}

fn cursor_of(cursor: &mux::Cursor, size: Size) -> Result<Cursor, String> {
    let (width, height) = size.get();
    let off = || {
        format!(
            "the cursor is off the frame, at {}:{}",
            cursor.row, cursor.column
        )
    };
    let row = u16::try_from(cursor.row)
        .ok()
        .filter(|row| *row < height)
        .ok_or_else(off)?;
    let column = u16::try_from(cursor.column)
        .ok()
        .filter(|column| *column < width)
        .ok_or_else(off)?;
    let shape = match mux::CursorShape::try_from(cursor.shape) {
        Ok(mux::CursorShape::Bar) => CursorShape::Bar,
        Ok(mux::CursorShape::Underline) => CursorShape::Underline,
        Ok(mux::CursorShape::BlockHollow) => CursorShape::BlockHollow,
        Ok(mux::CursorShape::Block | mux::CursorShape::Unspecified) | Err(_) => CursorShape::Block,
    };
    Ok(Cursor { row, column, shape })
}

fn modifiers(ctrl: bool, shift: bool) -> mux::Modifiers {
    mux::Modifiers {
        shift,
        alt: false,
        ctrl,
        super_key: false,
    }
}

fn key(named: mux::Named, ctrl: bool) -> mux::typed::Event {
    mux::typed::Event::Key(mux::Key {
        press: mux::Press::Down.into(),
        modifiers: Some(modifiers(ctrl, false)),
        key: Some(mux::key::Key::Named(named.into())),
        text: String::new(),
    })
}

fn paste(text: &str) -> Result<mux::typed::Event, String> {
    if text.is_empty() {
        return Err("there is no text to paste".to_owned());
    }
    if text.len() > PASTED_BYTES_MAX {
        return Err(format!(
            "the phone pastes {PASTED_BYTES_MAX} bytes at most, not {}",
            text.len()
        ));
    }
    Ok(mux::typed::Event::Paste(mux::Paste {
        text: text.to_owned(),
    }))
}

fn keystroke(text: &str, ctrl: bool) -> Result<Option<mux::typed::Event>, String> {
    let mut characters = text.chars();
    let (Some(character), None) = (characters.next(), characters.next()) else {
        if text.is_empty() {
            return Ok(None);
        }
        if ctrl {
            return Err(format!(
                "ctrl goes with one key, not the {} characters of {text:?}",
                text.chars().count()
            ));
        }
        return paste(text).map(Some);
    };
    match character {
        '\n' | '\r' => return Ok(Some(key(mux::Named::Enter, ctrl))),
        '\t' => return Ok(Some(key(mux::Named::Tab, ctrl))),
        character if character.is_control() => {
            return Err(format!("{character:?} is no key the phone types"));
        }
        _ => {}
    }
    let mut lower = character.to_lowercase();
    let unshifted = match (lower.next(), lower.next()) {
        (Some(lower), None) => lower,
        _ => character,
    };
    Ok(Some(mux::typed::Event::Key(mux::Key {
        press: mux::Press::Down.into(),
        modifiers: Some(modifiers(ctrl, unshifted != character)),
        key: Some(mux::key::Key::Character(unshifted.into())),
        text: character.to_string(),
    })))
}

fn shown(tell: &watch::Sender<Seen>, painter: &Painter, frame: mux::Frame) -> Result<(), String> {
    let mut unread = Ok(());
    tell.send_if_modified(|seen| {
        painter.painted(seen, frame).unwrap_or_else(|why| {
            unread = Err(why);
            false
        })
    });
    unread
}

fn shown_packed(
    tell: &watch::Sender<Seen>,
    painter: &Painter,
    frame: mux::PackedFrame,
) -> Result<(), String> {
    let mut unread = Ok(());
    tell.send_if_modified(|seen| {
        painter.painted_packed(seen, frame).unwrap_or_else(|why| {
            unread = Err(why);
            false
        })
    });
    unread
}

fn pending_input(tell: &watch::Sender<Seen>, count: u32) {
    tell.send_if_modified(|seen| match seen {
        Seen::Opening { pending_input } => {
            *pending_input = Some(count);
            false
        }
        Seen::Shown(shown) => {
            if shown.pending_input == Some(count) {
                return false;
            }
            shown.pending_input = Some(count);
            true
        }
        Seen::Ended(_) => false,
    });
}

fn ended(tell: &watch::Sender<Seen>, end: End) {
    tell.send_if_modified(|seen| {
        if let Seen::Ended(_) = seen {
            return false;
        }
        *seen = Seen::Ended(end);
        true
    });
}

enum LiveWords {
    Waiting(oneshot::Receiver<mpsc::Receiver<api::FramesRequest>>),
    Live(mpsc::Receiver<api::FramesRequest>),
    Done,
}

impl Stream for LiveWords {
    type Item = api::FramesRequest;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match &mut *self {
            LiveWords::Waiting(attach) => match Pin::new(attach).poll(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(Ok(mut words)) => match words.poll_recv(cx) {
                    Poll::Pending => {
                        *self = LiveWords::Live(words);
                        Poll::Pending
                    }
                    Poll::Ready(Some(word)) => {
                        *self = LiveWords::Live(words);
                        Poll::Ready(Some(word))
                    }
                    Poll::Ready(None) => {
                        *self = LiveWords::Done;
                        Poll::Ready(None)
                    }
                },
                Poll::Ready(Err(_)) => {
                    *self = LiveWords::Done;
                    Poll::Ready(None)
                }
            },
            LiveWords::Live(words) => match words.poll_recv(cx) {
                Poll::Pending => Poll::Pending,
                Poll::Ready(Some(word)) => Poll::Ready(Some(word)),
                Poll::Ready(None) => {
                    *self = LiveWords::Done;
                    Poll::Ready(None)
                }
            },
            LiveWords::Done => Poll::Ready(None),
        }
    }
}

enum WireEvent {
    Legacy(mux::Frame),
    Packed(mux::PackedFrame),
    InputAck {
        terminal: Option<mux::TerminalKey>,
        ack_seq: u64,
    },
    Closed(Option<mux::TerminalKey>),
    Refused(String),
    Copied,
}

impl WireEvent {
    fn from_legacy(word: mux::ToViewer) -> Option<WireEvent> {
        Some(match word.event? {
            mux::to_viewer::Event::Frame(frame) => WireEvent::Legacy(frame),
            mux::to_viewer::Event::InputAck(mux::InputAck { terminal, ack_seq }) => {
                WireEvent::InputAck { terminal, ack_seq }
            }
            mux::to_viewer::Event::Closed(mux::Closed { terminal }) => WireEvent::Closed(terminal),
            mux::to_viewer::Event::Refused(mux::Refused { reason }) => WireEvent::Refused(reason),
            mux::to_viewer::Event::Copied(_) => WireEvent::Copied,
        })
    }

    fn from_packed(word: mux::PackedToViewer) -> Option<WireEvent> {
        Some(match word.event? {
            mux::packed_to_viewer::Event::Frame(frame) => WireEvent::Packed(frame),
            mux::packed_to_viewer::Event::InputAck(mux::InputAck { terminal, ack_seq }) => {
                WireEvent::InputAck { terminal, ack_seq }
            }
            mux::packed_to_viewer::Event::Closed(mux::Closed { terminal }) => {
                WireEvent::Closed(terminal)
            }
            mux::packed_to_viewer::Event::Refused(mux::Refused { reason }) => {
                WireEvent::Refused(reason)
            }
            mux::packed_to_viewer::Event::Copied(_) => WireEvent::Copied,
        })
    }
}

async fn read_stream<M>(
    mut frames: Streaming<M>,
    decode: fn(M) -> Option<WireEvent>,
    painter: &Painter,
    tell: &watch::Sender<Seen>,
    replay: &Arc<Mutex<InputReplay>>,
    replay_wake: &Arc<Notify>,
) -> End {
    loop {
        let deadline = replay
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_stall_deadline();
        let next_message = match deadline {
            Some(at) => {
                let sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(at));
                tokio::pin!(sleep);
                tokio::select! {
                    biased;
                    message = frames.message() => Some(message),
                    () = &mut sleep => {
                        let now = at.max(Instant::now());
                        let stalled = replay
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .check_stall(now);
                        if let Some(count) = stalled {
                            pending_input(tell, count);
                        }
                        None
                    }
                    () = replay_wake.notified() => None,
                }
            }
            None => {
                tokio::select! {
                    biased;
                    message = frames.message() => Some(message),
                    () = replay_wake.notified() => None,
                }
            }
        };
        let Some(message) = next_message else {
            continue;
        };
        let event = match message {
            Ok(Some(word)) => match decode(word) {
                Some(event) => event,
                None => return End::unread("a word of the frames says nothing"),
            },
            Ok(None) => {
                return End::Lost {
                    why: "luned ended the terminal's frames".to_owned(),
                };
            }
            Err(status) => return End::of(&status),
        };
        match event {
            WireEvent::Legacy(frame) => {
                let cleared = replay
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .note_frame();
                if let Err(why) = shown(tell, painter, frame) {
                    return End::unread(why);
                }
                if let Some(count) = cleared {
                    pending_input(tell, count);
                }
            }
            WireEvent::Packed(frame) => {
                let cleared = replay
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .note_frame();
                if let Err(why) = shown_packed(tell, painter, frame) {
                    return End::unread(why);
                }
                if let Some(count) = cleared {
                    pending_input(tell, count);
                }
            }
            WireEvent::InputAck { terminal, ack_seq } => {
                if terminal.as_ref() != Some(&painter.terminal) {
                    return End::unread(format!(
                        "{terminal:?} acknowledged input, which the phone does not show"
                    ));
                }
                let updated = replay
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .ack(ack_seq);
                if let Some(count) = updated {
                    pending_input(tell, count);
                }
            }
            WireEvent::Closed(terminal) => {
                if terminal.as_ref() == Some(&painter.terminal) {
                    replay
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clear();
                    return End::Closed;
                }
                return End::unread(format!(
                    "{terminal:?} closed, which the phone does not show"
                ));
            }
            WireEvent::Refused(reason) => {
                return End::Refused { why: reason };
            }
            WireEvent::Copied => {}
        }
    }
}

async fn read(
    rpc: Rpc,
    painter: Painter,
    first: Vec<api::FramesRequest>,
    words: mpsc::Receiver<api::FramesRequest>,
    tell: &watch::Sender<Seen>,
    replay: Arc<Mutex<InputReplay>>,
    replay_wake: Arc<Notify>,
) -> End {
    let (attach_packed, attached_packed) = oneshot::channel();
    let packed_request =
        tokio_stream::iter(first.clone()).chain(LiveWords::Waiting(attached_packed));
    let packed = rpc
        .frames_or_unimplemented(Refusals::Others, |mut frames| async move {
            frames.packed_frames(packed_request).await
        })
        .await;
    match packed {
        Ok(Some(frames)) => {
            match attach_packed.send(words) {
                Ok(()) => {}
                Err(unsent) => drop(unsent),
            }
            read_stream(
                frames,
                WireEvent::from_packed,
                &painter,
                tell,
                &replay,
                &replay_wake,
            )
            .await
        }
        Ok(None) => {
            drop(attach_packed);
            let legacy_request = tokio_stream::iter(first).chain(ReceiverStream::new(words));
            let opened = rpc
                .unary(Refusals::Others, |mut daemon| async move {
                    daemon.frames(legacy_request).await
                })
                .await;
            let frames = match opened {
                Ok(frames) => frames,
                Err(unanswered) => return End::unanswered(unanswered),
            };
            read_stream(
                frames,
                WireEvent::from_legacy,
                &painter,
                tell,
                &replay,
                &replay_wake,
            )
            .await
        }
        Err(unanswered) => End::unanswered(unanswered),
    }
}

#[derive(uniffi::Object)]
pub struct TerminalView {
    terminal: mux::TerminalKey,
    says: mpsc::Sender<api::FramesRequest>,
    tell: Arc<watch::Sender<Seen>>,
    seen: tokio::sync::Mutex<watch::Receiver<Seen>>,
    replay: Arc<Mutex<InputReplay>>,
    replay_wake: Arc<Notify>,
    reading: JoinHandle<()>,
}

fn word(event: mux::from_viewer::Event) -> api::FramesRequest {
    let from_viewer = mux::FromViewer { event: Some(event) };
    api::FramesRequest {
        event: Some(frames_request::Event::Said(from_viewer)),
    }
}

impl TerminalView {
    #[cfg(test)]
    pub(crate) fn open(
        rpc: Rpc,
        handle: &Handle,
        on: Option<api::On>,
        key: &TerminalKey,
    ) -> Arc<TerminalView> {
        TerminalView::open_with_replay(
            rpc,
            handle,
            on,
            key,
            Arc::new(Mutex::new(InputReplay::new())),
        )
    }

    pub(crate) fn open_with_replay(
        rpc: Rpc,
        handle: &Handle,
        on: Option<api::On>,
        key: &TerminalKey,
        replay: Arc<Mutex<InputReplay>>,
    ) -> Arc<TerminalView> {
        let api::TerminalKey { id, made_at } = key.to_api();
        let terminal = mux::TerminalKey { id, made_at };
        let (says, heard) = mpsc::channel(SAID_HELD);
        let (session_id, replayed) = {
            let mut guard = replay.lock().unwrap_or_else(PoisonError::into_inner);
            let session_id = guard.on_connect();
            let replayed = guard.replay_words(terminal);
            (session_id, replayed)
        };
        let hello = frames_request::Hello {
            on,
            greeting: Some(greeting(session_id)),
        };
        let hello = api::FramesRequest {
            event: Some(frames_request::Event::Hello(hello)),
        };
        let showing = mux::Showing {
            terminals: vec![terminal],
        };
        let mut first = Vec::with_capacity(FIRST_WORDS + replayed.len());
        first.push(hello);
        first.push(word(mux::from_viewer::Event::Showing(showing)));
        first.extend(replayed);
        let painter = Painter::new(terminal);
        let (tell, seen) = watch::channel(Seen::opening());
        let tell = Arc::new(tell);
        let telling = Arc::clone(&tell);
        let replay_wake = Arc::new(Notify::new());
        let reading_replay = Arc::clone(&replay);
        let reading_wake = Arc::clone(&replay_wake);
        let reading = handle.spawn(async move {
            let end = read(
                rpc,
                painter,
                first,
                heard,
                &telling,
                reading_replay,
                reading_wake,
            )
            .await;
            ended(&telling, end);
        });
        let seen = tokio::sync::Mutex::new(seen);
        Arc::new(TerminalView {
            terminal,
            says,
            tell,
            seen,
            replay,
            replay_wake,
            reading,
        })
    }

    fn say(&self, event: mux::typed::Event) -> Result<(), Unanswered> {
        if let Seen::Ended(_) = *self.tell.borrow() {
            return Err(Unanswered::refused("the terminal is shown no more"));
        }
        let seq = {
            let mut guard = self.replay.lock().unwrap_or_else(PoisonError::into_inner);
            let permit = match self.says.try_reserve() {
                Ok(permit) => permit,
                Err(mpsc::error::TrySendError::Full(())) => {
                    return Err(Unanswered::refused(format!(
                        "{SAID_HELD} words to luned wait already"
                    )));
                }
                Err(mpsc::error::TrySendError::Closed(())) => {
                    return Err(Unanswered::refused("the terminal is shown no more"));
                }
            };
            let seq = guard.push(event.clone(), Instant::now())?;
            let typed = mux::Typed {
                terminal: Some(self.terminal),
                event: Some(event),
                seq: seq.map(NonZeroU64::get),
            };
            permit.send(word(mux::from_viewer::Event::Typed(typed)));
            seq
        };
        if seq.is_some() {
            self.replay_wake.notify_one();
        }
        Ok(())
    }
}

fn take_framed(seen: &mut Seen) -> Option<Framed> {
    match seen {
        Seen::Opening { .. } => None,
        Seen::Ended(end) => Some(end.framed()),
        Seen::Shown(shown) => match std::mem::replace(&mut shown.pending, Pending::None) {
            Pending::None => shown
                .pending_input
                .take()
                .map(|count| Framed::Pending { count }),
            Pending::Whole => Some(Framed::Shown {
                grid: shown.grid.clone(),
            }),
            Pending::Changed { shift, dirty } => {
                assert_eq!(dirty.len(), shown.grid.rows.len());
                assert!(shown.grid.scrolled_back <= shown.grid.scrollback);
                let dirty_count = dirty.iter().filter(|is_dirty| **is_dirty).count();
                let mut rows = Vec::with_capacity(dirty_count);
                for (index, is_dirty) in dirty.into_iter().enumerate() {
                    if is_dirty {
                        let row_index =
                            u16::try_from(index).expect("a grid has at most SIDE_MAX rows");
                        rows.push(ChangedRow {
                            index: row_index,
                            row: shown.grid.rows[index].clone(),
                        });
                    }
                }
                assert_eq!(rows.len(), dirty_count);
                if let Some(shift) = shift {
                    assert!(shift.count() < shown.grid.rows.len());
                    assert!(
                        shift
                            .said_by(
                                rows.iter().map(|changed| usize::from(changed.index)),
                                shown.grid.rows.len(),
                            )
                            .is_ok()
                    );
                }
                let scroll = shift
                    .filter(|_| dirty_count < shown.grid.rows.len())
                    .map(GridScroll::from);
                Some(Framed::Changed {
                    delta: GridDelta {
                        scroll,
                        rows,
                        cursor: shown.grid.cursor,
                        scrolled_back: shown.grid.scrolled_back,
                        scrollback: shown.grid.scrollback,
                    },
                })
            }
        },
    }
}

#[uniffi::export]
impl TerminalView {
    pub async fn next(&self) -> Framed {
        let mut seen = self.seen.lock().await;
        for _ in 0..NEXT_ATTEMPTS_MAX {
            seen.mark_unchanged();
            let mut framed = None;
            self.tell.send_if_modified(|current| {
                framed = take_framed(current);
                false
            });
            if let Some(framed) = framed {
                return framed;
            }
            seen.changed().await.expect(HELD);
        }
        unreachable!("a watch wakeup only fires when a frame or end is pending")
    }

    pub fn typed(&self, text: &str, ctrl: bool) -> Result<(), Unanswered> {
        match keystroke(text, ctrl).map_err(Unanswered::refused)? {
            Some(event) => self.say(event),
            None => Ok(()),
        }
    }

    pub fn pasted(&self, text: &str) -> Result<(), Unanswered> {
        self.say(paste(text).map_err(Unanswered::refused)?)
    }

    pub fn pressed(&self, key: KeyName, ctrl: bool) -> Result<(), Unanswered> {
        self.say(self::key(key.named(), ctrl))
    }

    pub fn scroll(&self, back: i32) -> Result<(), Unanswered> {
        self.say(mux::typed::Event::Scroll(mux::Scroll { back }))
    }

    #[must_use]
    pub fn pending_input_count(&self) -> u32 {
        self.replay
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending_count()
    }

    pub fn close(&self) {
        self.reading.abort();
        ended(
            &self.tell,
            End::Lost {
                why: CLOSED.to_owned(),
            },
        );
    }
}

impl Drop for TerminalView {
    fn drop(&mut self) {
        self.reading.abort();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum HoldEnd {
    TakenBack,
    Closed,
    Unsupported,
    Released,
    Lost { why: String },
    Refused { why: String },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum HoldStart {
    Held,
    Ended { end: HoldEnd },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum HoldResize {
    Sent,
    Ended,
}

impl HoldEnd {
    fn unanswered(unanswered: Unanswered) -> HoldEnd {
        match unanswered {
            Unanswered::Refused { why } => HoldEnd::Refused {
                why: why.into_message(),
            },
            Unanswered::InDoubt { why } => HoldEnd::Lost {
                why: why.into_message(),
            },
        }
    }

    fn of(status: &Status) -> HoldEnd {
        if status.code() == Code::Unimplemented {
            return HoldEnd::Unsupported;
        }
        HoldEnd::unanswered(Unanswered::of(status, Refusals::Others))
    }

    fn unread(why: impl std::fmt::Display) -> HoldEnd {
        HoldEnd::unanswered(Unanswered::unread(why))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HoldSeen {
    Opening,
    Held,
    Ended(HoldEnd),
}

fn api_size(size: Size) -> show_request::Size {
    let (columns, rows) = size.get();
    show_request::Size {
        columns: columns.into(),
        rows: rows.into(),
    }
}

fn hold_ended(tell: &watch::Sender<HoldSeen>, end: HoldEnd) {
    tell.send_if_modified(|seen| {
        if let HoldSeen::Ended(_) = seen {
            return false;
        }
        *seen = HoldSeen::Ended(end);
        true
    });
}

async fn read_hold(
    rpc: Rpc,
    words: mpsc::Receiver<api::HoldSizeRequest>,
    tell: &watch::Sender<HoldSeen>,
) -> HoldEnd {
    let opened = rpc
        .unary_or_unimplemented(Refusals::Others, |mut daemon| async move {
            daemon.hold_size(ReceiverStream::new(words)).await
        })
        .await;
    let mut responses = match opened {
        Ok(Some(responses)) => responses,
        Ok(None) => return HoldEnd::Unsupported,
        Err(unanswered) => return HoldEnd::unanswered(unanswered),
    };
    for _ in 0..HOLD_EVENTS_MAX {
        let event = match responses.message().await {
            Ok(Some(api::HoldSizeResponse { event: Some(event) })) => event,
            Ok(Some(api::HoldSizeResponse { event: None })) => {
                return HoldEnd::unread("a word of the size hold says nothing");
            }
            Ok(None) => {
                return HoldEnd::Lost {
                    why: "luned ended the terminal's size hold".to_owned(),
                };
            }
            Err(status) => return HoldEnd::of(&status),
        };
        match event {
            hold_size_response::Event::Held(()) => {
                let mut confirmed = false;
                tell.send_if_modified(|seen| {
                    if matches!(seen, HoldSeen::Opening) {
                        *seen = HoldSeen::Held;
                        confirmed = true;
                        true
                    } else {
                        false
                    }
                });
                if !confirmed {
                    return HoldEnd::unread("luned confirmed the size hold twice");
                }
            }
            hold_size_response::Event::TakenBack(()) => return HoldEnd::TakenBack,
            hold_size_response::Event::Closed(()) => return HoldEnd::Closed,
        }
    }
    HoldEnd::unread("luned sent more words than a size hold allows")
}

struct ActiveHold {
    says: mpsc::Sender<api::HoldSizeRequest>,
    last: Size,
}

#[derive(uniffi::Object)]
pub struct SizeHold {
    active: Arc<Mutex<Option<ActiveHold>>>,
    tell: Arc<watch::Sender<HoldSeen>>,
    seen: tokio::sync::Mutex<watch::Receiver<HoldSeen>>,
    reading: JoinHandle<()>,
}

impl SizeHold {
    pub(crate) fn open(
        rpc: Rpc,
        handle: &Handle,
        on: Option<api::On>,
        key: &TerminalKey,
        size: Size,
    ) -> Arc<SizeHold> {
        let (says, heard) = mpsc::channel(SIZE_SAID_HELD);
        let hello = hold_size_request::Hello {
            on,
            terminal: Some(key.to_api()),
            size: Some(api_size(size)),
        };
        let first = api::HoldSizeRequest {
            event: Some(hold_size_request::Event::Hello(hello)),
        };
        says.try_send(first)
            .expect("the first word fits before any other is said");
        let active = Arc::new(Mutex::new(Some(ActiveHold { says, last: size })));
        let active_reading = Arc::clone(&active);
        let (tell, seen) = watch::channel(HoldSeen::Opening);
        let tell = Arc::new(tell);
        let telling = Arc::clone(&tell);
        let reading = handle.spawn(async move {
            let end = read_hold(rpc, heard, &telling).await;
            let _ = active_reading
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            hold_ended(&telling, end);
        });
        Arc::new(SizeHold {
            active,
            tell,
            seen: tokio::sync::Mutex::new(seen),
            reading,
        })
    }
}

#[uniffi::export]
impl SizeHold {
    pub async fn started(&self) -> HoldStart {
        let mut seen = self.seen.lock().await;
        for _ in 0..HOLD_TRANSITIONS_MAX {
            {
                let now = seen.borrow_and_update();
                match &*now {
                    HoldSeen::Opening => {}
                    HoldSeen::Held => return HoldStart::Held,
                    HoldSeen::Ended(end) => return HoldStart::Ended { end: end.clone() },
                }
            }
            seen.changed().await.expect(HELD);
        }
        unreachable!("HoldSeen leaves Opening in one transition")
    }

    pub async fn ended(&self) -> HoldEnd {
        let mut seen = self.seen.lock().await;
        for _ in 0..HOLD_TRANSITIONS_MAX {
            {
                let now = seen.borrow_and_update();
                if let HoldSeen::Ended(end) = &*now {
                    return end.clone();
                }
            }
            seen.changed().await.expect(HELD);
        }
        unreachable!("HoldSeen reaches Ended in at most two transitions")
    }

    pub fn resize(&self, size: &TerminalSize) -> Result<HoldResize, Unanswered> {
        if let HoldSeen::Ended(_) = *self.tell.borrow() {
            return Ok(HoldResize::Ended);
        }
        let size = size.domain();
        let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(active) = active.as_mut() else {
            return Ok(HoldResize::Ended);
        };
        if active.last == size {
            return Ok(HoldResize::Sent);
        }
        let word = api::HoldSizeRequest {
            event: Some(hold_size_request::Event::Size(api_size(size))),
        };
        match active.says.try_send(word) {
            Ok(()) => {
                active.last = size;
                Ok(HoldResize::Sent)
            }
            Err(mpsc::error::TrySendError::Full(_)) => Err(Unanswered::refused(format!(
                "{SIZE_SAID_HELD} sizes to luned wait already"
            ))),
            Err(mpsc::error::TrySendError::Closed(_)) => Ok(HoldResize::Ended),
        }
    }

    pub fn release(&self) {
        let _ = self
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.reading.abort();
        hold_ended(&self.tell, HoldEnd::Released);
    }
}

impl Drop for SizeHold {
    fn drop(&mut self) {
        self.reading.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Screen {
        painter: Painter,
        seen: Seen,
    }

    impl Screen {
        fn new() -> Screen {
            Screen {
                painter: Painter::new(key_of()),
                seen: Seen::opening(),
            }
        }

        fn apply(&mut self, frame: mux::Frame) -> Result<Grid, String> {
            assert!(
                self.painter.painted(&mut self.seen, frame)?,
                "a frame before the end draws"
            );
            Ok(self.grid())
        }

        fn grid(&self) -> Grid {
            match &self.seen {
                Seen::Shown(shown) => shown.grid.clone(),
                Seen::Opening { .. } | Seen::Ended(_) => panic!("the screen shows no grid"),
            }
        }
    }

    fn key_of() -> mux::TerminalKey {
        mux::TerminalKey {
            id: 2,
            made_at: Some(prost_types::Timestamp {
                seconds: 60,
                nanos: 0,
            }),
        }
    }

    fn narrow(grapheme: &str) -> mux::Glyph {
        let shows = mux::glyph::Shows::Narrow(mux::Narrow {
            grapheme: grapheme.to_owned(),
        });
        mux::Glyph {
            shows: Some(shows),
            style: None,
        }
    }

    fn wide(grapheme: &str) -> mux::Glyph {
        let shows = mux::glyph::Shows::Wide(mux::Wide {
            grapheme: grapheme.to_owned(),
        });
        mux::Glyph {
            shows: Some(shows),
            style: None,
        }
    }

    fn blank() -> mux::Glyph {
        mux::Glyph {
            shows: Some(mux::glyph::Shows::Blank(mux::Blank {})),
            style: None,
        }
    }

    fn styled(glyph: mux::Glyph, style: mux::Style) -> mux::Glyph {
        mux::Glyph {
            style: Some(style),
            ..glyph
        }
    }

    fn line(glyphs: Vec<mux::Glyph>) -> mux::Line {
        mux::Line {
            glyphs,
            ending: mux::Ending::Here.into(),
        }
    }

    fn whole(columns: u32, lines: Vec<mux::Line>) -> mux::Frame {
        let rows = u32::try_from(lines.len()).unwrap();
        mux::Frame {
            terminal: Some(key_of()),
            size: Some(mux::Size { columns, rows }),
            rows: Some(mux::frame::Rows::Whole(mux::Whole { lines })),
            ..mux::Frame::default()
        }
    }

    fn changed(columns: u32, rows: u32, changed: Vec<(u32, mux::Line)>) -> mux::Frame {
        let rows_said = changed.into_iter().map(|(index, line)| mux::Row {
            index,
            line: Some(line),
        });
        mux::Frame {
            terminal: Some(key_of()),
            size: Some(mux::Size { columns, rows }),
            rows: Some(mux::frame::Rows::Changed(mux::Changed {
                rows: rows_said.collect(),
            })),
            ..mux::Frame::default()
        }
    }

    fn texts<'a>(grid: &'a Grid) -> Vec<Vec<(u16, &'a str)>> {
        let run = |run: &'a Run| (run.column, run.text.as_str());
        grid.rows
            .iter()
            .map(|row| row.runs.iter().map(run).collect())
            .collect()
    }

    fn palette_colour(index: u32) -> mux::Colour {
        mux::Colour {
            is: Some(mux::colour::Is::Palette(index)),
        }
    }

    #[test]
    fn a_row_is_drawn_in_runs_of_one_look_with_a_wide_glyph_alone_and_blank_ends_left_out() {
        let mut screen = Screen::new();
        let red = mux::Style {
            foreground: Some(palette_colour(1)),
            ..mux::Style::default()
        };
        let glyphs = vec![
            narrow("l"),
            narrow("s"),
            blank(),
            styled(narrow("x"), red),
            wide("日"),
            narrow("y"),
            blank(),
            blank(),
        ];
        let grid = screen
            .apply(whole(9, vec![line(glyphs), line(vec![blank(); 9])]))
            .unwrap();
        assert_eq!(
            texts(&grid),
            vec![vec![(0, "ls "), (3, "x"), (4, "日"), (6, "y  ")], vec![]]
        );
        let runs = &grid.rows[0].runs;
        assert_eq!((runs[2].width, runs[3].width), (2, 3));
        assert_eq!(runs[1].foreground, MOONLIGHT.ansi[1]);
        assert_eq!(
            runs[0].foreground, MOONLIGHT.foreground,
            "a glyph of no colour is in the palette's"
        );
        assert_eq!(
            (grid.foreground, grid.background),
            (MOONLIGHT.foreground, MOONLIGHT.background)
        );
    }

    #[test]
    fn a_row_reads_as_its_text_with_blanks_between_and_none_after() {
        let mut screen = Screen::new();
        let marked = mux::Style {
            background: Some(palette_colour(4)),
            ..mux::Style::default()
        };
        let glyphs = vec![
            blank(),
            narrow("l"),
            narrow("s"),
            blank(),
            blank(),
            wide("日"),
            narrow("y"),
            styled(blank(), marked),
            blank(),
        ];
        let grid = screen
            .apply(whole(10, vec![line(glyphs), line(vec![blank(); 10])]))
            .unwrap();
        let text: Vec<&str> = grid.rows.iter().map(|row| row.text.as_str()).collect();
        assert_eq!(text, vec![" ls  日y", ""]);
        assert_eq!(
            grid.rows[0].runs.last().map(|run| run.text.as_str()),
            Some(" "),
            "a marked blank is drawn, yet read as nothing at the row's end"
        );
    }

    #[test]
    fn a_changed_frame_redraws_only_its_rows_of_the_screen_seen_whole_before() {
        let mut screen = Screen::new();
        let unseen = screen.apply(changed(1, 2, vec![(0, line(vec![narrow("a")]))]));
        assert!(unseen.unwrap_err().contains("has not seen whole"));
        screen
            .apply(whole(
                1,
                vec![line(vec![narrow("a")]), line(vec![narrow("b")])],
            ))
            .unwrap();
        let grid = screen
            .apply(changed(1, 2, vec![(1, line(vec![narrow("c")]))]))
            .unwrap();
        assert_eq!(texts(&grid), vec![vec![(0, "a")], vec![(0, "c")]]);
        let resized = screen.apply(changed(2, 2, vec![(1, line(vec![narrow("c"), blank()]))]));
        assert!(
            resized.unwrap_err().contains("has not seen whole"),
            "a new size comes whole"
        );
        let twice = changed(
            1,
            2,
            vec![(0, line(vec![narrow("d")])), (0, line(vec![narrow("e")]))],
        );
        assert_eq!(
            screen.apply(twice).unwrap_err(),
            "a frame changes row 0 twice"
        );
        let past = changed(1, 2, vec![(2, line(vec![narrow("d")]))]);
        assert_eq!(screen.apply(past).unwrap_err(), "a frame has no row 2");
        assert_eq!(
            screen.grid(),
            grid,
            "a frame that does not draw leaves the screen as it was"
        );
    }

    #[test]
    fn a_frame_that_does_not_fit_its_size_or_terminal_does_not_draw() {
        let mut screen = Screen::new();
        let short = screen.apply(whole(3, vec![line(vec![narrow("a")])]));
        assert_eq!(short.unwrap_err(), "a row of 3 columns has glyphs of 1");
        let long = screen.apply(whole(2, vec![line(vec![narrow("a"), wide("日")])]));
        assert_eq!(long.unwrap_err(), "a row of 2 columns has glyphs past it");
        let early = mux::Line {
            glyphs: vec![narrow("a")],
            ending: mux::Ending::WrapsWide.into(),
        };
        assert!(
            screen.apply(whole(2, vec![early])).is_ok(),
            "a wide glyph wrapped early leaves its cell blank"
        );
        let rows = mux::Frame {
            size: Some(mux::Size {
                columns: 1,
                rows: 2,
            }),
            ..whole(1, vec![line(vec![narrow("a")])])
        };
        assert_eq!(screen.apply(rows).unwrap_err(), "a frame of 2 rows has 1");
        let other = mux::TerminalKey { id: 3, ..key_of() };
        let elsewhere = mux::Frame {
            terminal: Some(other),
            ..whole(1, vec![line(vec![narrow("a")])])
        };
        assert!(
            screen
                .apply(elsewhere)
                .unwrap_err()
                .contains("which the phone does not show")
        );
        let huge = whole(
            u32::from(SIDE_MAX) + 1,
            vec![line(vec![blank(); usize::from(SIDE_MAX) + 1])],
        );
        assert_eq!(
            screen.apply(huge).unwrap_err(),
            "a frame's columns are 1001"
        );
        let escape = screen.apply(whole(1, vec![line(vec![narrow("\u{1b}")])]));
        assert!(escape.unwrap_err().contains("control character"));
        let back = mux::Frame {
            scrolled_back: 4,
            scrollback: 3,
            ..whole(1, vec![line(vec![narrow("a")])])
        };
        assert_eq!(
            screen.apply(back).unwrap_err(),
            "a frame is 4 lines back of the 3 it keeps"
        );
        let cursor = Some(mux::Cursor {
            row: 0,
            column: 1,
            ..mux::Cursor::default()
        });
        let off = mux::Frame {
            cursor,
            ..whole(1, vec![line(vec![narrow("a")])])
        };
        assert_eq!(
            screen.apply(off).unwrap_err(),
            "the cursor is off the frame, at 0:1"
        );
        let cursor = Some(mux::Cursor {
            row: 0,
            column: 0,
            shape: mux::CursorShape::Bar.into(),
            blinking: true,
        });
        let on = screen
            .apply(mux::Frame {
                cursor,
                ..whole(1, vec![line(vec![narrow("a")])])
            })
            .unwrap();
        assert_eq!(
            on.cursor,
            Some(Cursor {
                row: 0,
                column: 0,
                shape: CursorShape::Bar
            })
        );
    }

    #[test]
    fn a_look_turns_inverse_faint_and_invisible_into_the_colours_it_paints() {
        let look = |style: mux::Style| Look::of(Some(&style)).unwrap();
        let blue = mux::Colour {
            is: Some(mux::colour::Is::Rgb(mux::Rgb {
                red: 0,
                green: 0,
                blue: 200,
            })),
        };
        let inverse = look(mux::Style {
            background: Some(blue),
            inverse: true,
            ..mux::Style::default()
        });
        assert_eq!(
            (inverse.foreground, inverse.background),
            (rgb(0, 0, 200), Some(MOONLIGHT.foreground))
        );
        let plain_inverse = look(mux::Style {
            inverse: true,
            ..mux::Style::default()
        });
        assert_eq!(
            (plain_inverse.foreground, plain_inverse.background),
            (MOONLIGHT.background, Some(MOONLIGHT.foreground))
        );
        let bright_white = Some(palette_colour(15));
        let faint = look(mux::Style {
            foreground: bright_white,
            faint: true,
            ..mux::Style::default()
        });
        assert_eq!(
            faint.foreground,
            halfway(MOONLIGHT.ansi[15], MOONLIGHT.background)
        );
        let hidden = look(mux::Style {
            invisible: true,
            ..mux::Style::default()
        });
        assert_eq!(hidden.foreground, MOONLIGHT.background);
        let curly = look(mux::Style {
            underline: mux::Underline::Curly.into(),
            ..mux::Style::default()
        });
        assert!(curly.underlined);
        assert!(
            !look(mux::Style {
                underline: mux::Underline::None.into(),
                ..mux::Style::default()
            })
            .underlined
        );
        let past = mux::Style {
            foreground: Some(palette_colour(256)),
            ..mux::Style::default()
        };
        assert!(
            Look::of(Some(&past))
                .unwrap_err()
                .contains("is of none a terminal has")
        );
    }

    #[test]
    fn the_256_colours_are_the_phone_s_sixteen_then_xterm_s_cube_and_greys() {
        assert_eq!(indexed(4), MOONLIGHT.ansi[4]);
        assert_eq!(indexed(16), rgb(0, 0, 0));
        assert_eq!(indexed(196), rgb(255, 0, 0));
        assert_eq!(indexed(110), rgb(135, 175, 215));
        assert_eq!(indexed(231), rgb(255, 255, 255));
        assert_eq!(indexed(232), rgb(8, 8, 8));
        assert_eq!(indexed(255), rgb(238, 238, 238));
    }

    fn pressed(
        event: Result<Option<mux::typed::Event>, String>,
    ) -> (mux::key::Key, bool, bool, String) {
        match event {
            Ok(Some(mux::typed::Event::Key(mux::Key {
                key: Some(key),
                modifiers: Some(modifiers),
                text,
                press,
            }))) => {
                assert_eq!(press, i32::from(mux::Press::Down));
                (key, modifiers.ctrl, modifiers.shift, text)
            }
            other => panic!("a key, not {other:?}"),
        }
    }

    fn character(typed: char) -> mux::key::Key {
        mux::key::Key::Character(typed.into())
    }

    fn named(named: mux::Named) -> mux::key::Key {
        mux::key::Key::Named(named.into())
    }

    #[test]
    fn a_keystroke_goes_up_as_a_key_and_more_than_one_character_as_a_paste_with_no_ctrl() {
        assert_eq!(
            pressed(keystroke("a", false)),
            (character('a'), false, false, "a".to_owned())
        );
        assert_eq!(
            pressed(keystroke("A", false)),
            (character('a'), false, true, "A".to_owned())
        );
        assert_eq!(
            pressed(keystroke("c", true)),
            (character('c'), true, false, "c".to_owned())
        );
        assert_eq!(
            pressed(keystroke("\n", false)),
            (named(mux::Named::Enter), false, false, String::new())
        );
        assert_eq!(
            pressed(keystroke("\t", true)),
            (named(mux::Named::Tab), true, false, String::new())
        );
        assert_eq!(
            pressed(keystroke("!", false)),
            (character('!'), false, false, "!".to_owned())
        );
        let pasted = keystroke("git status\n", false);
        assert_eq!(
            pasted,
            Ok(Some(mux::typed::Event::Paste(mux::Paste {
                text: "git status\n".to_owned()
            })))
        );
        let ctrl_pasted = keystroke("ab", true);
        assert_eq!(
            ctrl_pasted,
            Err("ctrl goes with one key, not the 2 characters of \"ab\"".to_owned())
        );
        assert_eq!(keystroke("", true), Ok(None));
        assert_eq!(
            keystroke("\u{7}", false),
            Err("'\\u{7}' is no key the phone types".to_owned())
        );
        assert_eq!(
            pressed(Ok(Some(key(KeyName::Escape.named(), false)))),
            (named(mux::Named::Escape), false, false, String::new())
        );
    }

    #[test]
    fn a_paste_is_never_a_key_and_is_refused_when_empty_or_over_the_most() {
        let most = "x".repeat(PASTED_BYTES_MAX);
        for text in ["\n", "y", "git status\n", most.as_str()] {
            let pasted = mux::typed::Event::Paste(mux::Paste {
                text: text.to_owned(),
            });
            assert!(paste(text) == Ok(pasted), "{} bytes", text.len());
        }
        assert_eq!(paste(""), Err("there is no text to paste".to_owned()));
        let over = format!("{most}x");
        let refused = "the phone pastes 524288 bytes at most, not 524289";
        assert_eq!(paste(&over), Err(refused.to_owned()));
        assert_eq!(keystroke(&over, false), Err(refused.to_owned()));
    }

    #[test]
    fn a_greeting_tells_luned_moonlight_s_colours() {
        let colours = greeting("session-1".to_owned()).colours.unwrap();
        let moonlight::Rgb { red, green, blue } = moonlight::INK;
        let ink = mux::Rgb {
            red: red.into(),
            green: green.into(),
            blue: blue.into(),
        };
        assert_eq!(colours.background, Some(ink));
        assert_eq!(greeting("session-1".to_owned()).runs_in, None);
    }

    #[test]
    fn a_frame_after_the_end_changes_nothing() {
        let painter = Painter::new(key_of());
        let (tell, seen) = watch::channel(Seen::opening());
        shown(&tell, &painter, whole(1, vec![line(vec![narrow("a")])])).unwrap();
        ended(&tell, End::Closed);
        ended(
            &tell,
            End::Refused {
                why: "later".to_owned(),
            },
        );
        shown(&tell, &painter, whole(1, vec![line(vec![narrow("b")])])).unwrap();
        assert!(matches!(*seen.borrow(), Seen::Ended(End::Closed)));
    }

    #[test]
    fn the_view_tells_the_latest_screen_once_and_then_its_end() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let painter = Painter::new(key_of());
        let (tell, heard) = mpsc::channel(SAID_HELD);
        let (tell_seen, seen) = watch::channel(Seen::opening());
        let tell_seen = Arc::new(tell_seen);
        let reading = runtime.spawn(async {});
        let terminal = key_of();
        let seen = tokio::sync::Mutex::new(seen);
        let view = TerminalView {
            terminal,
            says: tell,
            tell: Arc::clone(&tell_seen),
            seen,
            reading,
            replay: Arc::new(Mutex::new(InputReplay::new())),
            replay_wake: Arc::new(Notify::new()),
        };
        shown(
            &tell_seen,
            &painter,
            whole(1, vec![line(vec![narrow("a")])]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            whole(1, vec![line(vec![narrow("b")])]),
        )
        .unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("a screen is shown");
        };
        assert_eq!(
            texts(&grid),
            vec![vec![(0, "b")]],
            "frames piled up show only the latest"
        );
        let painted_later = async {
            tokio::task::yield_now().await;
            shown(
                &tell_seen,
                &painter,
                whole(1, vec![line(vec![narrow("c")])]),
            )
            .unwrap();
        };
        let (later, ()) = runtime.block_on(async { tokio::join!(view.next(), painted_later) });
        let Framed::Shown { grid } = later else {
            panic!("a screen painted while the view waits is shown");
        };
        assert_eq!(texts(&grid), vec![vec![(0, "c")]]);
        ended(&tell_seen, End::Closed);
        assert_eq!(runtime.block_on(view.next()), Framed::Closed);
        assert_eq!(
            runtime.block_on(view.next()),
            Framed::Closed,
            "an end is told again to each ask"
        );
        let typed = view.typed("x", false);
        assert!(
            matches!(typed, Err(Unanswered::Refused { .. })),
            "{typed:?}"
        );
        drop(heard);
    }

    #[test]
    fn terminal_input_is_refused_rather_than_dropped_when_queue_fills_or_stream_closes() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (_painter, _tell_seen, mut heard, view) = test_view(&runtime);

        for _ in 0..SAID_HELD {
            view.typed("a", false).unwrap();
        }

        let full = Unanswered::Refused {
            why: crate::unanswered::Explained::plain(format!(
                "{SAID_HELD} words to luned wait already"
            )),
        };
        assert_eq!(view.typed("b", false), Err(full.clone()));
        assert_eq!(view.pasted("prompt"), Err(full.clone()));
        assert_eq!(view.pressed(KeyName::Enter, false), Err(full.clone()));
        assert_eq!(view.scroll(1), Err(full));

        let recv_typed = |heard: &mut mpsc::Receiver<api::FramesRequest>| match heard.try_recv() {
            Ok(api::FramesRequest {
                event:
                    Some(frames_request::Event::Said(mux::FromViewer {
                        event: Some(mux::from_viewer::Event::Typed(typed)),
                    })),
            }) => typed,
            other => panic!("expected queued typed input, got {other:?}"),
        };
        let expected_a = mux::typed::Event::Key(mux::Key {
            press: mux::Press::Down.into(),
            modifiers: Some(mux::Modifiers {
                shift: false,
                alt: false,
                ctrl: false,
                super_key: false,
            }),
            key: Some(mux::key::Key::Character('a'.into())),
            text: "a".to_owned(),
        });
        for _ in 0..SAID_HELD {
            let typed = recv_typed(&mut heard);
            assert_eq!(typed.terminal, Some(key_of()));
            assert_eq!(typed.event.as_ref(), Some(&expected_a));
        }
        assert_eq!(heard.try_recv(), Err(mpsc::error::TryRecvError::Empty));

        view.scroll(1).unwrap();
        let scrolled = recv_typed(&mut heard);
        assert_eq!(scrolled.terminal, Some(key_of()));
        assert_eq!(
            scrolled.event,
            Some(mux::typed::Event::Scroll(mux::Scroll { back: 1 }))
        );
        assert_eq!(heard.try_recv(), Err(mpsc::error::TryRecvError::Empty));

        drop(heard);

        let closed = Unanswered::Refused {
            why: crate::unanswered::Explained::plain("the terminal is shown no more"),
        };
        assert_eq!(view.typed("c", false), Err(closed.clone()));
        assert_eq!(view.pasted("prompt"), Err(closed.clone()));
        assert_eq!(view.pressed(KeyName::Enter, false), Err(closed.clone()));
        assert_eq!(view.scroll(1), Err(closed));
    }

    #[test]
    fn size_hold_validates_deduplicates_resizes_and_reports_held_then_end() {
        assert!(TerminalSize::of(0, 24).is_err());
        assert!(TerminalSize::of(80, 0).is_err());
        assert!(TerminalSize::of(SIDE_MAX + 1, 24).is_err());
        assert!(TerminalSize::of(80, SIDE_MAX + 1).is_err());
        let initial = TerminalSize::of(42, 20).unwrap();
        assert_eq!((initial.columns(), initial.rows()), (42, 20));
        let resized = TerminalSize::of(50, 25).unwrap();
        let after_end = TerminalSize::of(60, 30).unwrap();

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (says, mut heard) = mpsc::channel(SIZE_SAID_HELD);
        let (tell, seen) = watch::channel(HoldSeen::Opening);
        let tell = Arc::new(tell);
        let reading = runtime.spawn(async {});
        let hold = SizeHold {
            active: Arc::new(Mutex::new(Some(ActiveHold {
                says,
                last: initial.domain(),
            }))),
            tell: Arc::clone(&tell),
            seen: tokio::sync::Mutex::new(seen),
            reading,
        };
        assert_eq!(hold.resize(&initial).unwrap(), HoldResize::Sent);
        assert!(
            heard.try_recv().is_err(),
            "an unchanged size sends nothing over the wire"
        );
        assert_eq!(hold.resize(&resized).unwrap(), HoldResize::Sent);
        let sent = heard.try_recv().unwrap();
        assert_eq!(
            sent.event,
            Some(hold_size_request::Event::Size(show_request::Size {
                columns: 50,
                rows: 25,
            }))
        );

        tell.send_replace(HoldSeen::Held);
        assert_eq!(runtime.block_on(hold.started()), HoldStart::Held);
        hold_ended(&tell, HoldEnd::TakenBack);
        assert_eq!(runtime.block_on(hold.ended()), HoldEnd::TakenBack);
        assert_eq!(runtime.block_on(hold.ended()), HoldEnd::TakenBack);
        assert_eq!(hold.resize(&after_end).unwrap(), HoldResize::Ended);

        let (says2, _heard2) = mpsc::channel(SIZE_SAID_HELD);
        let (tell2, seen2) = watch::channel(HoldSeen::Opening);
        let released = SizeHold {
            active: Arc::new(Mutex::new(Some(ActiveHold {
                says: says2,
                last: initial.domain(),
            }))),
            tell: Arc::new(tell2),
            seen: tokio::sync::Mutex::new(seen2),
            reading: runtime.spawn(async {}),
        };
        released.release();
        assert_eq!(
            runtime.block_on(released.started()),
            HoldStart::Ended {
                end: HoldEnd::Released
            }
        );
        assert_eq!(runtime.block_on(released.ended()), HoldEnd::Released);
    }

    fn test_view(
        runtime: &tokio::runtime::Runtime,
    ) -> (
        Painter,
        Arc<watch::Sender<Seen>>,
        mpsc::Receiver<api::FramesRequest>,
        TerminalView,
    ) {
        let painter = Painter::new(key_of());
        let (tell, heard) = mpsc::channel(SAID_HELD);
        let (tell_seen, seen) = watch::channel(Seen::opening());
        let tell_seen = Arc::new(tell_seen);
        let view = TerminalView {
            terminal: key_of(),
            says: tell,
            tell: Arc::clone(&tell_seen),
            seen: tokio::sync::Mutex::new(seen),
            reading: runtime.spawn(async {}),
            replay: Arc::new(Mutex::new(InputReplay::new())),
            replay_wake: Arc::new(Notify::new()),
        };
        (painter, tell_seen, heard, view)
    }

    #[test]
    fn incremental_changed_frames_emit_only_modified_rows_and_coalesce_unread_updates() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let initial = whole(
            3,
            vec![
                line(vec![narrow("a"), blank(), blank()]),
                line(vec![narrow("b"), blank(), blank()]),
                line(vec![narrow("c"), blank(), blank()]),
                line(vec![narrow("d"), blank(), blank()]),
            ],
        );
        shown(&tell_seen, &painter, initial).unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("first frame must be Framed::Shown");
        };
        assert_eq!(grid.rows.len(), 4);

        let single = mux::Frame {
            cursor: Some(mux::Cursor {
                row: 2,
                column: 1,
                shape: mux::CursorShape::Bar.into(),
                blinking: false,
            }),
            scrolled_back: 1,
            scrollback: 10,
            ..changed(
                3,
                4,
                vec![(2, line(vec![narrow("x"), narrow("y"), blank()]))],
            )
        };
        shown(&tell_seen, &painter, single).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("single-row Rows::Changed must emit Framed::Changed, not Framed::Shown");
        };
        assert_eq!(delta.rows.len(), 1);
        assert_eq!(delta.rows[0].index, 2);
        assert_eq!(delta.rows[0].row.text, "xy");
        assert_eq!(
            delta.cursor,
            Some(Cursor {
                row: 2,
                column: 1,
                shape: CursorShape::Bar,
            })
        );
        assert_eq!((delta.scrolled_back, delta.scrollback), (1, 10));

        shown(
            &tell_seen,
            &painter,
            changed(3, 4, vec![(3, line(vec![narrow("1"), blank(), blank()]))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            changed(
                3,
                4,
                vec![
                    (0, line(vec![narrow("2"), blank(), blank()])),
                    (3, line(vec![narrow("3"), blank(), blank()])),
                ],
            ),
        )
        .unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("coalesced Rows::Changed must emit Framed::Changed");
        };
        let indices: Vec<u16> = delta.rows.iter().map(|changed| changed.index).collect();
        let row_texts: Vec<&str> = delta
            .rows
            .iter()
            .map(|changed| changed.row.text.as_str())
            .collect();
        assert_eq!(indices, vec![0, 3]);
        assert_eq!(row_texts, vec!["2", "3"]);

        let cursor_only = mux::Frame {
            cursor: Some(mux::Cursor {
                row: 1,
                column: 2,
                shape: mux::CursorShape::Underline.into(),
                blinking: false,
            }),
            scrolled_back: 0,
            scrollback: 10,
            ..changed(3, 4, vec![])
        };
        shown(&tell_seen, &painter, cursor_only).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("cursor-only Rows::Changed must emit Framed::Changed");
        };
        assert_eq!(delta.rows, Vec::new());
        assert_eq!(
            delta.cursor,
            Some(Cursor {
                row: 1,
                column: 2,
                shape: CursorShape::Underline,
            })
        );
        assert_eq!((delta.scrolled_back, delta.scrollback), (0, 10));

        let painted_later = async {
            tokio::task::yield_now().await;
            shown(
                &tell_seen,
                &painter,
                changed(3, 4, vec![(1, line(vec![narrow("w"), blank(), blank()]))]),
            )
            .unwrap();
        };
        let (later, ()) = runtime.block_on(async { tokio::join!(view.next(), painted_later) });
        let Framed::Changed { delta } = later else {
            panic!("Rows::Changed while view.next() awaits must emit Framed::Changed");
        };
        assert_eq!(delta.rows.len(), 1);
        assert_eq!(delta.rows[0].index, 1);
        assert_eq!(delta.rows[0].row.text, "w");

        shown(
            &tell_seen,
            &painter,
            changed(3, 4, vec![(0, line(vec![narrow("k"), blank(), blank()]))]),
        )
        .unwrap();
        let bad = shown(
            &tell_seen,
            &painter,
            changed(3, 4, vec![(4, line(vec![narrow("e"), blank(), blank()]))]),
        );
        assert_eq!(bad.unwrap_err(), "a frame has no row 4");
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("failed Rows::Changed must leave prior pending delta intact");
        };
        assert_eq!(delta.rows.len(), 1);
        assert_eq!(delta.rows[0].index, 0);
        assert_eq!(delta.rows[0].row.text, "k");
    }

    #[test]
    fn scrolled_frame_shifts_rows_in_place_and_rejects_invalid_shifts_without_clobbering_pending() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let scrolled_frame = |by: i32, rows: Vec<(u32, mux::Line)>| mux::Frame {
            terminal: Some(key_of()),
            size: Some(mux::Size {
                columns: 3,
                rows: 4,
            }),
            rows: Some(mux::frame::Rows::Scrolled(mux::Scrolled {
                by,
                rows: rows
                    .into_iter()
                    .map(|(index, row_line)| mux::Row {
                        index,
                        line: Some(row_line),
                    })
                    .collect(),
            })),
            cursor: None,
            clusters: true,
            mouse_tracking: false,
            scrolled_back: 0,
            scrollback: 12,
        };
        let r = |ch: &str| line(vec![narrow(ch), blank(), blank()]);

        assert!(
            shown(&tell_seen, &painter, scrolled_frame(1, vec![(3, r("e"))])).is_err(),
            "scrolled frame before whole must fail"
        );

        shown(
            &tell_seen,
            &painter,
            whole(3, vec![r("a"), r("b"), r("c"), r("d")]),
        )
        .unwrap();
        let Framed::Shown { .. } = runtime.block_on(view.next()) else {
            panic!("initial whole frame");
        };

        shown(&tell_seen, &painter, scrolled_frame(1, vec![(3, r("e"))])).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("scrolled frame emits Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Up { rows: 1 }));
        assert_eq!(delta.rows.len(), 1);
        assert_eq!(delta.rows[0].index, 3);
        assert_eq!(delta.rows[0].row.text, "e");
        assert_eq!((delta.scrolled_back, delta.scrollback), (0, 12));

        let mut down = scrolled_frame(-2, vec![(0, r("x")), (1, r("y"))]);
        down.scrolled_back = 2;
        shown(&tell_seen, &painter, down).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("downward scrolled frame emits Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Down { rows: 2 }));
        let changed_rows: Vec<(u16, &str)> = delta
            .rows
            .iter()
            .map(|row| (row.index, row.row.text.as_str()))
            .collect();
        assert_eq!(changed_rows, vec![(0, "x"), (1, "y")]);
        assert_eq!((delta.scrolled_back, delta.scrollback), (2, 12));

        shown(&tell_seen, &painter, changed(3, 4, vec![(0, r("k"))])).unwrap();
        assert_eq!(
            shown(&tell_seen, &painter, scrolled_frame(0, vec![(0, r("z"))])).unwrap_err(),
            "a scrolled frame shifts by 0 rows"
        );
        assert_eq!(
            shown(&tell_seen, &painter, scrolled_frame(4, vec![(0, r("z"))])).unwrap_err(),
            "a frame of 4 rows cannot scroll by 4"
        );
        assert_eq!(
            shown(
                &tell_seen,
                &painter,
                scrolled_frame(i32::MIN, vec![(0, r("z"))])
            )
            .unwrap_err(),
            format!("a frame of 4 rows cannot scroll by {}", i32::MIN)
        );
        assert_eq!(
            shown(
                &tell_seen,
                &painter,
                scrolled_frame(1, vec![(0, r("z")), (0, r("q"))]),
            )
            .unwrap_err(),
            "a frame changes row 0 twice"
        );
        assert_eq!(
            shown(&tell_seen, &painter, scrolled_frame(2, vec![(3, r("z"))])).unwrap_err(),
            "a frame scrolled by 2 says 1 of the rows it reveals"
        );
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("failed Scrolled must leave prior pending delta intact");
        };
        assert_eq!(delta.scroll, None);
        assert_eq!(delta.rows.len(), 1);
        assert_eq!(delta.rows[0].index, 0);
        assert_eq!(delta.rows[0].row.text, "k");
    }

    fn apply_delta(grid: &mut Grid, delta: GridDelta) {
        let revealed = match delta.scroll {
            None => 0..0,
            Some(GridScroll::Up { rows }) => {
                let shift = usize::from(rows);
                assert!(shift > 0 && shift < grid.rows.len());
                for index in 0..(grid.rows.len() - shift) {
                    grid.rows[index] = grid.rows[index + shift].clone();
                }
                (grid.rows.len() - shift)..grid.rows.len()
            }
            Some(GridScroll::Down { rows }) => {
                let shift = usize::from(rows);
                assert!(shift > 0 && shift < grid.rows.len());
                for index in (shift..grid.rows.len()).rev() {
                    grid.rows[index] = grid.rows[index - shift].clone();
                }
                0..shift
            }
        };
        let mut seen_revealed = vec![false; revealed.len()];
        let mut covered_revealed = 0;
        for changed in delta.rows {
            let index = usize::from(changed.index);
            assert!(index < grid.rows.len());
            if revealed.contains(&index) {
                let offset = index - revealed.start;
                assert!(!seen_revealed[offset]);
                seen_revealed[offset] = true;
                covered_revealed += 1;
            }
            grid.rows[index] = changed.row;
        }
        assert_eq!(covered_revealed, revealed.len());
        grid.cursor = delta.cursor;
        grid.scrolled_back = delta.scrolled_back;
        grid.scrollback = delta.scrollback;
    }

    fn scrolled(cols: u32, rows: u32, by: i32, updates: Vec<(u32, mux::Line)>) -> mux::Frame {
        mux::Frame {
            terminal: Some(key_of()),
            size: Some(mux::Size {
                columns: cols,
                rows,
            }),
            rows: Some(mux::frame::Rows::Scrolled(mux::Scrolled {
                by,
                rows: updates
                    .into_iter()
                    .map(|(index, row_line)| mux::Row {
                        index,
                        line: Some(row_line),
                    })
                    .collect(),
            })),
            cursor: None,
            clusters: true,
            mouse_tracking: false,
            scrolled_back: 0,
            scrollback: 20,
        }
    }

    #[test]
    fn coalesced_scrolls_and_mixed_frames_preserve_grid_state() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let r = |ch: &str| line(vec![narrow(ch), blank(), blank()]);
        let row_texts =
            |grid: &Grid| -> Vec<String> { grid.rows.iter().map(|row| row.text.clone()).collect() };

        shown(
            &tell_seen,
            &painter,
            whole(3, vec![r("a"), r("b"), r("c"), r("d")]),
        )
        .unwrap();
        shown(&tell_seen, &painter, scrolled(3, 4, 1, vec![(3, r("e"))])).unwrap();
        let Framed::Shown { grid: mut client } = runtime.block_on(view.next()) else {
            panic!("unread Whole followed by Scrolled must stay Framed::Shown");
        };
        assert_eq!(row_texts(&client), vec!["b", "c", "d", "e"]);

        shown(&tell_seen, &painter, scrolled(3, 4, 1, vec![(3, r("f"))])).unwrap();
        shown(&tell_seen, &painter, scrolled(3, 4, 1, vec![(3, r("g"))])).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("two coalesced single-row scrolls must emit Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Up { rows: 2 }));
        let pairs: Vec<(u16, String)> = delta
            .rows
            .iter()
            .map(|changed| (changed.index, changed.row.text.clone()))
            .collect();
        assert_eq!(pairs, vec![(2, "f".to_owned()), (3, "g".to_owned())]);
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["d", "e", "f", "g"]);

        shown(&tell_seen, &painter, changed(3, 4, vec![(1, r("E"))])).unwrap();
        shown(&tell_seen, &painter, scrolled(3, 4, 1, vec![(3, r("h"))])).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("Changed followed by Scrolled must coalesce into Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Up { rows: 1 }));
        let pairs: Vec<(u16, String)> = delta
            .rows
            .iter()
            .map(|changed| (changed.index, changed.row.text.clone()))
            .collect();
        assert_eq!(pairs, vec![(0, "E".to_owned()), (3, "h".to_owned())]);
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["E", "f", "g", "h"]);

        shown(&tell_seen, &painter, scrolled(3, 4, -1, vec![(0, r("D"))])).unwrap();
        shown(&tell_seen, &painter, changed(3, 4, vec![(2, r("F"))])).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("Scrolled followed by Changed must coalesce into Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Down { rows: 1 }));
        let pairs: Vec<(u16, String)> = delta
            .rows
            .iter()
            .map(|changed| (changed.index, changed.row.text.clone()))
            .collect();
        assert_eq!(pairs, vec![(0, "D".to_owned()), (2, "F".to_owned())]);
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["D", "E", "F", "g"]);
    }

    #[test]
    fn opposite_direction_scrolls_coalesce_to_net_shift() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let r = |ch: &str| line(vec![narrow(ch), blank(), blank()]);
        let row_texts =
            |grid: &Grid| -> Vec<String> { grid.rows.iter().map(|row| row.text.clone()).collect() };

        shown(
            &tell_seen,
            &painter,
            whole(3, vec![r("a"), r("b"), r("c"), r("d")]),
        )
        .unwrap();
        let Framed::Shown { grid: mut client } = runtime.block_on(view.next()) else {
            panic!("initial whole frame");
        };

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(2, r("e")), (3, r("f"))]),
        )
        .unwrap();
        shown(&tell_seen, &painter, scrolled(3, 4, -1, vec![(0, r("x"))])).unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("opposite-direction scrolls with positive net shift must emit Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Up { rows: 1 }));
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["x", "c", "d", "e"]);

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(2, r("m")), (3, r("n"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, -2, vec![(0, r("p")), (1, r("q"))]),
        )
        .unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("opposite-direction scrolls cancelling to zero must emit Framed::Changed");
        };
        assert_eq!(delta.scroll, None);
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["p", "q", "d", "e"]);

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(2, r("r")), (3, r("s"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, -3, vec![(0, r("u")), (1, r("v")), (2, r("w"))]),
        )
        .unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("opposite-direction scrolls with negative net shift must emit Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Down { rows: 1 }));
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["u", "v", "w", "d"]);

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 3, vec![(1, r("1")), (2, r("2")), (3, r("3"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, -2, vec![(0, r("4")), (1, r("5"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(0, r("S")), (2, r("6")), (3, r("7"))]),
        )
        .unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("multi-step opposite scrolls with extra dirty row must emit Framed::Changed");
        };
        assert_eq!(delta.scroll, None);
        assert_eq!(delta.rows.len(), 4);
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["S", "1", "6", "7"]);

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 3, vec![(1, r("8")), (2, r("9")), (3, r("0"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, -2, vec![(0, r("A")), (1, r("B"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(2, r("C")), (3, r("D"))]),
        )
        .unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("multi-step opposite scrolls preserving one row must emit Framed::Changed");
        };
        assert_eq!(delta.scroll, Some(GridScroll::Up { rows: 3 }));
        assert_eq!(delta.rows.len(), 3);
        apply_delta(&mut client, delta);
        assert_eq!(row_texts(&client), vec!["7", "8", "C", "D"]);
    }

    #[test]
    fn coalesced_scroll_reaching_or_exceeding_height_promotes_to_shown() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let r = |ch: &str| line(vec![narrow(ch), blank(), blank()]);
        let row_texts =
            |grid: &Grid| -> Vec<String> { grid.rows.iter().map(|row| row.text.clone()).collect() };

        shown(
            &tell_seen,
            &painter,
            whole(3, vec![r("a"), r("b"), r("c"), r("d")]),
        )
        .unwrap();
        let Framed::Shown { .. } = runtime.block_on(view.next()) else {
            panic!("initial whole frame");
        };

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(2, r("e")), (3, r("f"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, 2, vec![(2, r("g")), (3, r("h"))]),
        )
        .unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("coalesced upward scroll reaching height must promote to Framed::Shown");
        };
        assert_eq!(row_texts(&grid), vec!["e", "f", "g", "h"]);

        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, -2, vec![(0, r("w")), (1, r("x"))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            scrolled(3, 4, -3, vec![(0, r("p")), (1, r("q")), (2, r("r"))]),
        )
        .unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("coalesced downward scroll exceeding height must promote to Framed::Shown");
        };
        assert_eq!(row_texts(&grid), vec!["p", "q", "r", "w"]);
    }

    #[test]
    fn whole_frame_or_resize_resets_dirty_tracking_to_full_snapshot() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        shown(
            &tell_seen,
            &painter,
            whole(
                2,
                vec![
                    line(vec![narrow("a"), blank()]),
                    line(vec![narrow("b"), blank()]),
                ],
            ),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            changed(2, 2, vec![(1, line(vec![narrow("z"), blank()]))]),
        )
        .unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("unread Whole followed by Changed must emit Framed::Shown");
        };
        assert_eq!(texts(&grid), vec![vec![(0, "a ")], vec![(0, "z ")]]);

        shown(
            &tell_seen,
            &painter,
            changed(2, 2, vec![(0, line(vec![narrow("q"), blank()]))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            whole(
                3,
                vec![
                    line(vec![narrow("r"), narrow("s"), blank()]),
                    line(vec![blank(), blank(), blank()]),
                    line(vec![narrow("t"), blank(), blank()]),
                ],
            ),
        )
        .unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("resize Whole after unread Changed must emit Framed::Shown");
        };
        assert_eq!(grid.width, 3);
        assert_eq!(grid.rows.len(), 3);
        assert_eq!(
            grid.rows
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            vec!["rs", "", "t"]
        );

        shown(
            &tell_seen,
            &painter,
            changed(3, 3, vec![(1, line(vec![narrow("m"), blank(), blank()]))]),
        )
        .unwrap();
        let Framed::Changed { delta } = runtime.block_on(view.next()) else {
            panic!("Changed after resized Shown must emit Framed::Changed");
        };
        assert_eq!(delta.rows.len(), 1);
        assert_eq!(delta.rows[0].index, 1);
        assert_eq!(delta.rows[0].row.text, "m");

        shown(
            &tell_seen,
            &painter,
            changed(3, 3, vec![(0, line(vec![narrow("p"), blank(), blank()]))]),
        )
        .unwrap();
        shown(
            &tell_seen,
            &painter,
            whole(
                3,
                vec![
                    line(vec![narrow("u"), blank(), blank()]),
                    line(vec![narrow("v"), blank(), blank()]),
                    line(vec![narrow("w"), blank(), blank()]),
                ],
            ),
        )
        .unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("same-size Whole after unread Changed must emit Framed::Shown");
        };
        assert_eq!(
            grid.rows
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            vec!["u", "v", "w"]
        );
    }

    #[test]
    fn row_preserves_runs_and_text_for_blank_narrow_wide_and_styled_glyphs() {
        let styled_bg = mux::Style {
            background: Some(palette_colour(2)),
            bold: true,
            ..mux::Style::default()
        };
        let styled_ul = mux::Style {
            underline: mux::Underline::Single.into(),
            ..mux::Style::default()
        };
        let built = row(
            line(vec![
                blank(),
                blank(),
                narrow("h"),
                narrow("i"),
                blank(),
                wide("漢"),
                styled(blank(), styled_bg),
                styled(blank(), styled_bg),
                styled(narrow("z"), styled_ul),
                blank(),
                blank(),
            ]),
            Side::of("columns", 12).unwrap(),
        )
        .unwrap();
        assert_eq!(built.text, "  hi 漢  z");
        let run_summary: Vec<_> = built
            .runs
            .iter()
            .map(|run| {
                (
                    run.column,
                    run.width,
                    run.text.as_str(),
                    run.background,
                    run.bold,
                    run.underlined,
                )
            })
            .collect();
        assert_eq!(
            run_summary,
            vec![
                (0, 5, "  hi ", None, false, false),
                (5, 2, "漢", None, false, false),
                (7, 2, "  ", Some(MOONLIGHT.ansi[2]), true, false),
                (9, 1, "z", None, false, true),
            ]
        );

        let all_blank = row(line(vec![blank(); 8]), Side::of("columns", 8).unwrap()).unwrap();
        assert_eq!(all_blank.runs, Vec::new());
        assert_eq!(all_blank.text, "");
    }

    fn bench_line(columns: usize, seed: usize) -> mux::Line {
        let mut glyphs = Vec::with_capacity(columns);
        let text_len = 80.min(columns);
        for col in 0..text_len {
            let ch = char::from(b'a' + u8::try_from((col + seed) % 26).unwrap());
            let mut buf = [0u8; 4];
            glyphs.push(narrow(ch.encode_utf8(&mut buf)));
        }
        for _ in text_len..columns {
            glyphs.push(blank());
        }
        line(glyphs)
    }

    fn row_bytes(row: &Row) -> usize {
        let runs_bytes: usize = row
            .runs
            .iter()
            .map(|run| std::mem::size_of::<Run>() + run.text.len())
            .sum();
        std::mem::size_of::<Row>() + row.text.len() + runs_bytes
    }

    #[test]
    fn incremental_delta_harness_100x200_marshals_only_changed_rows() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let rows: u16 = 100;
        let cols: u16 = 200;
        let initial_lines: Vec<mux::Line> = (0..usize::from(rows))
            .map(|i| bench_line(usize::from(cols), i))
            .collect();
        shown(&tell_seen, &painter, whole(u32::from(cols), initial_lines)).unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("initial frame must be Framed::Shown");
        };
        assert_eq!(grid.rows.len(), usize::from(rows));

        let iterations: usize = 1000;
        let rows_u32 = u32::from(rows);
        let cols_u32 = u32::from(cols);
        let single_frames: Vec<mux::Frame> = (0..iterations)
            .map(|i| {
                changed(
                    cols_u32,
                    rows_u32,
                    vec![(
                        u32::try_from(i).unwrap() % rows_u32,
                        bench_line(usize::from(cols), i),
                    )],
                )
            })
            .collect();
        let mut single_rows = 0usize;
        let mut single_bytes = 0usize;
        for frame in single_frames {
            shown(&tell_seen, &painter, frame).unwrap();
            let Framed::Changed { delta } = runtime.block_on(view.next()) else {
                panic!("single-row update must emit Framed::Changed");
            };
            single_rows += delta.rows.len();
            single_bytes += delta
                .rows
                .iter()
                .map(|changed| row_bytes(&changed.row))
                .sum::<usize>();
        }
        assert_eq!(single_rows, iterations);
        assert!(single_bytes > 0);

        let multi_frames: Vec<mux::Frame> = (0..iterations)
            .map(|i| {
                let updates = (0..10u16)
                    .map(|k| {
                        (
                            (u32::try_from(i).unwrap() + u32::from(k)) % rows_u32,
                            bench_line(usize::from(cols), i + usize::from(k)),
                        )
                    })
                    .collect();
                changed(cols_u32, rows_u32, updates)
            })
            .collect();
        let mut multi_rows = 0usize;
        let mut multi_bytes = 0usize;
        for frame in multi_frames {
            shown(&tell_seen, &painter, frame).unwrap();
            let Framed::Changed { delta } = runtime.block_on(view.next()) else {
                panic!("10-row update must emit Framed::Changed");
            };
            multi_rows += delta.rows.len();
            multi_bytes += delta
                .rows
                .iter()
                .map(|changed| row_bytes(&changed.row))
                .sum::<usize>();
        }
        assert_eq!(multi_rows, iterations * 10);
        assert!(multi_bytes > single_bytes);
    }

    #[test]
    fn scrolled_delta_harness_100x200_marshals_only_revealed_rows() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);
        let rows: u16 = 100;
        let cols: u16 = 200;
        let initial_lines: Vec<mux::Line> = (0..usize::from(rows))
            .map(|i| bench_line(usize::from(cols), i))
            .collect();
        shown(&tell_seen, &painter, whole(u32::from(cols), initial_lines)).unwrap();
        let Framed::Shown { grid } = runtime.block_on(view.next()) else {
            panic!("initial frame must be Framed::Shown");
        };
        let whole_grid_bytes: usize = grid.rows.iter().map(row_bytes).sum();
        assert_eq!(grid.rows.len(), usize::from(rows));

        let iterations: usize = 1000;
        let rows_u32 = u32::from(rows);
        let cols_u32 = u32::from(cols);

        let single_scroll_frames: Vec<mux::Frame> = (0..iterations)
            .map(|i| {
                scrolled(
                    cols_u32,
                    rows_u32,
                    1,
                    vec![(rows_u32 - 1, bench_line(usize::from(cols), i))],
                )
            })
            .collect();
        let mut single_rows = 0usize;
        let mut single_bytes = 0usize;
        for frame in single_scroll_frames {
            shown(&tell_seen, &painter, frame).unwrap();
            let Framed::Changed { delta } = runtime.block_on(view.next()) else {
                panic!("single-row scroll must emit Framed::Changed");
            };
            assert_eq!(delta.scroll, Some(GridScroll::Up { rows: 1 }));
            single_rows += delta.rows.len();
            single_bytes += delta
                .rows
                .iter()
                .map(|changed| row_bytes(&changed.row))
                .sum::<usize>();
        }
        assert_eq!(single_rows, iterations);
        assert!(single_bytes > 0);
        assert!(single_bytes * 50 < whole_grid_bytes * iterations);

        let multi_scroll_frames: Vec<mux::Frame> = (0..iterations)
            .map(|i| {
                let updates = (0..5u32)
                    .map(|k| {
                        (
                            k,
                            bench_line(usize::from(cols), i + usize::try_from(k).unwrap()),
                        )
                    })
                    .collect();
                scrolled(cols_u32, rows_u32, -5, updates)
            })
            .collect();
        let mut multi_rows = 0usize;
        let mut multi_bytes = 0usize;
        for frame in multi_scroll_frames {
            shown(&tell_seen, &painter, frame).unwrap();
            let Framed::Changed { delta } = runtime.block_on(view.next()) else {
                panic!("5-row scroll must emit Framed::Changed");
            };
            assert_eq!(delta.scroll, Some(GridScroll::Down { rows: 5 }));
            multi_rows += delta.rows.len();
            multi_bytes += delta
                .rows
                .iter()
                .map(|changed| row_bytes(&changed.row))
                .sum::<usize>();
        }
        assert_eq!(multi_rows, iterations * 5);
        assert!(multi_bytes > single_bytes);
        assert!(multi_bytes * 10 < whole_grid_bytes * iterations);
    }

    fn style_to_spec(style: Option<&mux::Style>) -> StyleSpec {
        use lune_protocol::packed_frame::PackedUnderline;

        let Some(style) = style else {
            return StyleSpec::PLAIN;
        };
        let to_colour = |colour: Option<&mux::Colour>| -> Option<PackedColour> {
            match colour?.is.as_ref()? {
                mux::colour::Is::Palette(index) => {
                    Some(PackedColour::Palette(u8::try_from(*index).unwrap()))
                }
                mux::colour::Is::Rgb(given) => Some(PackedColour::Rgb([
                    u8::try_from(given.red).unwrap(),
                    u8::try_from(given.green).unwrap(),
                    u8::try_from(given.blue).unwrap(),
                ])),
            }
        };
        let underline = match mux::Underline::try_from(style.underline) {
            Ok(mux::Underline::Single) => PackedUnderline::Single,
            Ok(mux::Underline::Double) => PackedUnderline::Double,
            Ok(mux::Underline::Curly) => PackedUnderline::Curly,
            Ok(mux::Underline::Dotted) => PackedUnderline::Dotted,
            Ok(mux::Underline::Dashed) => PackedUnderline::Dashed,
            Ok(mux::Underline::None | mux::Underline::Unspecified) | Err(_) => {
                PackedUnderline::None
            }
        };
        StyleSpec {
            foreground: to_colour(style.foreground.as_ref()),
            background: to_colour(style.background.as_ref()),
            underline_colour: to_colour(style.underline_colour.as_ref()),
            bold: style.bold,
            italic: style.italic,
            faint: style.faint,
            blink: style.blink,
            inverse: style.inverse,
            invisible: style.invisible,
            strikethrough: style.strikethrough,
            overline: style.overline,
            underline,
        }
    }

    fn pack_line(
        line: &mux::Line,
        table: &mut lune_protocol::packed_frame::StyleTable,
    ) -> mux::PackedLine {
        use lune_protocol::packed_frame::{CellRef, encode_line};

        let ending = PackedEnding::from_api(line.ending).unwrap();
        let owned: Vec<(Option<(bool, Grapheme)>, StyleSpec)> = line
            .glyphs
            .iter()
            .map(|glyph| {
                let spec = style_to_spec(glyph.style.as_ref());
                let cell = match glyph.shows.as_ref().unwrap() {
                    mux::glyph::Shows::Blank(_) => None,
                    mux::glyph::Shows::Narrow(mux::Narrow { grapheme }) => {
                        Some((false, Grapheme::from_str(grapheme).unwrap()))
                    }
                    mux::glyph::Shows::Wide(mux::Wide { grapheme }) => {
                        Some((true, Grapheme::from_str(grapheme).unwrap()))
                    }
                };
                (cell, spec)
            })
            .collect();
        encode_line(ending, &owned, table, |(cell, spec)| {
            let cell_ref = match cell {
                None => CellRef::Blank,
                Some((false, grapheme)) => CellRef::Narrow(grapheme),
                Some((true, grapheme)) => CellRef::Wide(grapheme),
            };
            (cell_ref, *spec)
        })
    }

    fn pack_frame(frame: &mux::Frame) -> mux::PackedFrame {
        let mut table = lune_protocol::packed_frame::StyleTable::new();
        let rows = match frame.rows.as_ref().unwrap() {
            mux::frame::Rows::Whole(mux::Whole { lines }) => {
                mux::packed_frame::Rows::Whole(mux::PackedWhole {
                    lines: lines
                        .iter()
                        .map(|line| pack_line(line, &mut table))
                        .collect(),
                })
            }
            mux::frame::Rows::Changed(mux::Changed { rows }) => {
                mux::packed_frame::Rows::Changed(mux::PackedChanged {
                    rows: rows
                        .iter()
                        .map(|row| mux::PackedRow {
                            index: row.index,
                            line: row.line.as_ref().map(|line| pack_line(line, &mut table)),
                        })
                        .collect(),
                })
            }
            mux::frame::Rows::Scrolled(mux::Scrolled { by, rows }) => {
                mux::packed_frame::Rows::Scrolled(mux::PackedScrolled {
                    by: *by,
                    rows: rows
                        .iter()
                        .map(|row| mux::PackedRow {
                            index: row.index,
                            line: row.line.as_ref().map(|line| pack_line(line, &mut table)),
                        })
                        .collect(),
                })
            }
        };
        mux::PackedFrame {
            terminal: frame.terminal,
            size: frame.size,
            rows: Some(rows),
            cursor: frame.cursor,
            clusters: frame.clusters,
            mouse_tracking: frame.mouse_tracking,
            scrolled_back: frame.scrolled_back,
            scrollback: frame.scrollback,
            styles: table.into_styles(),
        }
    }

    fn rgb_colour(red: u32, green: u32, blue: u32) -> mux::Colour {
        mux::Colour {
            is: Some(mux::colour::Is::Rgb(mux::Rgb { red, green, blue })),
        }
    }

    #[test]
    fn packed_and_legacy_frames_produce_identical_grids_and_deltas() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (legacy_painter, legacy_tell, _legacy_heard, legacy_view) = test_view(&runtime);
        let (packed_painter, packed_tell, _packed_heard, packed_view) = test_view(&runtime);

        let all_styles = [
            mux::Style {
                foreground: Some(palette_colour(1)),
                bold: true,
                ..mux::Style::default()
            },
            mux::Style {
                foreground: Some(palette_colour(200)),
                background: Some(rgb_colour(12, 34, 56)),
                italic: true,
                underline: mux::Underline::Curly.into(),
                ..mux::Style::default()
            },
            mux::Style {
                foreground: Some(rgb_colour(220, 180, 90)),
                background: Some(palette_colour(240)),
                inverse: true,
                faint: true,
                strikethrough: true,
                ..mux::Style::default()
            },
            mux::Style {
                foreground: Some(palette_colour(4)),
                background: Some(rgb_colour(10, 20, 30)),
                invisible: true,
                underline: mux::Underline::Double.into(),
                ..mux::Style::default()
            },
            mux::Style {
                inverse: true,
                underline: mux::Underline::Dotted.into(),
                ..mux::Style::default()
            },
            mux::Style {
                faint: true,
                underline: mux::Underline::Dashed.into(),
                ..mux::Style::default()
            },
            mux::Style {
                background: Some(palette_colour(6)),
                underline: mux::Underline::Single.into(),
                ..mux::Style::default()
            },
        ];

        let line0 = line(vec![
            narrow("a"),
            narrow("b"),
            blank(),
            styled(narrow("c"), all_styles[0]),
            styled(narrow("e\u{0301}"), all_styles[1]),
            styled(wide("日"), all_styles[2]),
            styled(narrow("z"), all_styles[3]),
            styled(blank(), all_styles[6]),
            blank(),
        ]);
        let line1 = mux::Line {
            glyphs: vec![
                styled(narrow("╭"), all_styles[4]),
                styled(narrow("─"), all_styles[4]),
                styled(wide("👍🏽"), all_styles[5]),
                blank(),
                blank(),
                narrow("q"),
                narrow("r"),
                narrow("s"),
            ],
            ending: mux::Ending::WrapsWide.into(),
        };
        let line2 = mux::Line {
            glyphs: vec![blank(); 10],
            ending: mux::Ending::Wraps.into(),
        };
        let line3 = line(vec![
            styled(blank(), all_styles[2]),
            styled(blank(), all_styles[2]),
            narrow("0"),
            narrow("1"),
            narrow("2"),
            narrow("3"),
            blank(),
            blank(),
            blank(),
            blank(),
        ]);

        let frames = vec![
            mux::Frame {
                cursor: Some(mux::Cursor {
                    row: 1,
                    column: 4,
                    shape: mux::CursorShape::Bar.into(),
                    blinking: true,
                }),
                scrolled_back: 2,
                scrollback: 20,
                ..whole(10, vec![line0.clone(), line1.clone(), line2, line3])
            },
            mux::Frame {
                cursor: Some(mux::Cursor {
                    row: 2,
                    column: 0,
                    shape: mux::CursorShape::Underline.into(),
                    blinking: false,
                }),
                scrolled_back: 1,
                scrollback: 20,
                ..changed(10, 4, vec![(2, line0.clone())])
            },
            mux::Frame {
                cursor: Some(mux::Cursor {
                    row: 3,
                    column: 9,
                    shape: mux::CursorShape::BlockHollow.into(),
                    blinking: false,
                }),
                scrolled_back: 0,
                scrollback: 21,
                ..scrolled(10, 4, 1, vec![(3, line1.clone())])
            },
            mux::Frame {
                cursor: None,
                scrolled_back: 3,
                scrollback: 21,
                ..scrolled(10, 4, -2, vec![(0, line1), (1, line0)])
            },
        ];

        for frame in frames {
            let packed = pack_frame(&frame);
            shown(&legacy_tell, &legacy_painter, frame).unwrap();
            shown_packed(&packed_tell, &packed_painter, packed).unwrap();
            let legacy_framed = runtime.block_on(legacy_view.next());
            let packed_framed = runtime.block_on(packed_view.next());
            assert_eq!(packed_framed, legacy_framed);
        }
    }

    #[test]
    fn packed_frame_rejects_malformed_inputs_without_panicking() {
        let painter = Painter::new(key_of());
        let base = |lines: Vec<mux::PackedLine>, styles: Vec<mux::PackedStyle>| mux::PackedFrame {
            terminal: Some(key_of()),
            size: Some(mux::Size {
                columns: 4,
                rows: 1,
            }),
            rows: Some(mux::packed_frame::Rows::Whole(mux::PackedWhole { lines })),
            styles,
            ..mux::PackedFrame::default()
        };

        let mut seen = Seen::opening();
        let too_many_styles = base(
            vec![mux::PackedLine {
                ending: mux::Ending::Here.into(),
                text: Vec::new(),
                ops: Vec::new(),
            }],
            vec![mux::PackedStyle::default(); 5],
        );
        assert!(
            painter
                .painted_packed(&mut seen, too_many_styles)
                .unwrap_err()
                .contains("over the limit")
        );

        let bad_style_flags = base(
            vec![mux::PackedLine {
                ending: mux::Ending::Here.into(),
                text: Vec::new(),
                ops: Vec::new(),
            }],
            vec![mux::PackedStyle {
                flags: 1 << 11,
                ..mux::PackedStyle::default()
            }],
        );
        assert!(painter.painted_packed(&mut seen, bad_style_flags).is_err());

        let out_of_range_style = base(
            vec![mux::PackedLine {
                ending: mux::Ending::Here.into(),
                text: Vec::new(),
                ops: vec![lune_protocol::packed_frame::OP_BLANK_RUN, 1, 1],
            }],
            Vec::new(),
        );
        assert!(
            painter
                .painted_packed(&mut seen, out_of_range_style)
                .unwrap_err()
                .contains("out of range")
        );

        let overflow_line = base(
            vec![mux::PackedLine {
                ending: mux::Ending::Here.into(),
                text: Vec::new(),
                ops: vec![lune_protocol::packed_frame::OP_BLANK_RUN, 0, 5],
            }],
            Vec::new(),
        );
        assert!(
            painter
                .painted_packed(&mut seen, overflow_line)
                .unwrap_err()
                .contains("overflows")
        );

        let wraps_wide_overflow = base(
            vec![mux::PackedLine {
                ending: mux::Ending::WrapsWide.into(),
                text: Vec::new(),
                ops: vec![lune_protocol::packed_frame::OP_BLANK_RUN, 0, 4],
            }],
            Vec::new(),
        );
        assert!(
            painter
                .painted_packed(&mut seen, wraps_wide_overflow)
                .unwrap_err()
                .contains("overflows")
        );

        let invalid_utf8 = base(
            vec![mux::PackedLine {
                ending: mux::Ending::Here.into(),
                text: vec![0xFF, 0xFE],
                ops: vec![lune_protocol::packed_frame::OP_NARROW_GRAPHEME, 0, 2],
            }],
            Vec::new(),
        );
        assert!(
            painter
                .painted_packed(&mut seen, invalid_utf8)
                .unwrap_err()
                .contains("utf-8")
        );

        let unknown_op = base(
            vec![mux::PackedLine {
                ending: mux::Ending::Here.into(),
                text: Vec::new(),
                ops: vec![0x99, 0, 1],
            }],
            Vec::new(),
        );
        assert!(
            painter
                .painted_packed(&mut seen, unknown_op)
                .unwrap_err()
                .contains("unknown opcode")
        );

        let missing_ending = base(
            vec![mux::PackedLine {
                ending: mux::Ending::Unspecified.into(),
                text: Vec::new(),
                ops: Vec::new(),
            }],
            Vec::new(),
        );
        assert!(
            painter
                .painted_packed(&mut seen, missing_ending)
                .unwrap_err()
                .contains("does not say how it ends")
        );

        let missing_rows = mux::PackedFrame {
            terminal: Some(key_of()),
            size: Some(mux::Size {
                columns: 4,
                rows: 1,
            }),
            rows: None,
            styles: vec![mux::PackedStyle::default(); 5],
            ..mux::PackedFrame::default()
        };
        assert_eq!(
            painter.painted_packed(&mut seen, missing_rows).unwrap_err(),
            "a frame has no rows"
        );

        painter
            .painted_packed(
                &mut seen,
                base(
                    vec![mux::PackedLine {
                        ending: mux::Ending::Here.into(),
                        text: Vec::new(),
                        ops: Vec::new(),
                    }],
                    Vec::new(),
                ),
            )
            .unwrap();
        let too_many_changed_rows = mux::PackedFrame {
            terminal: Some(key_of()),
            size: Some(mux::Size {
                columns: 4,
                rows: 1,
            }),
            rows: Some(mux::packed_frame::Rows::Changed(mux::PackedChanged {
                rows: vec![
                    mux::PackedRow {
                        index: 0,
                        line: None,
                    },
                    mux::PackedRow {
                        index: 0,
                        line: None,
                    },
                ],
            })),
            ..mux::PackedFrame::default()
        };
        assert_eq!(
            painter
                .painted_packed(&mut seen, too_many_changed_rows)
                .unwrap_err(),
            "a frame of 1 rows changes 2"
        );
    }

    struct TcpIncoming(tokio::net::TcpListener);

    impl Stream for TcpIncoming {
        type Item = Result<tokio::net::TcpStream, std::io::Error>;

        fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            match self.0.poll_accept(cx) {
                Poll::Ready(Ok((stream, _))) => Poll::Ready(Some(Ok(stream))),
                Poll::Ready(Err(err)) => Poll::Ready(Some(Err(err))),
                Poll::Pending => Poll::Pending,
            }
        }
    }

    #[derive(Clone)]
    struct FakeLegacySvc {
        received: Arc<Mutex<Vec<api::FramesRequest>>>,
        frame: mux::Frame,
        expected_key: mux::TerminalKey,
    }

    impl tonic::server::StreamingService<api::FramesRequest> for FakeLegacySvc {
        type Response = mux::ToViewer;
        type ResponseStream =
            Pin<Box<dyn Stream<Item = Result<mux::ToViewer, Status>> + Send + 'static>>;
        type Future = Pin<
            Box<
                dyn Future<Output = Result<tonic::Response<Self::ResponseStream>, Status>>
                    + Send
                    + 'static,
            >,
        >;

        fn call(&mut self, request: tonic::Request<Streaming<api::FramesRequest>>) -> Self::Future {
            let received = Arc::clone(&self.received);
            let frame = self.frame.clone();
            let expected_key = self.expected_key;
            Box::pin(async move {
                let mut incoming = request.into_inner();
                let (tx, rx) = mpsc::channel(8);
                tokio::spawn(async move {
                    let mut saw = 0usize;
                    while let Ok(Some(msg)) = incoming.message().await {
                        received.lock().unwrap().push(msg);
                        saw += 1;
                        if saw == 4 {
                            let _ = tx
                                .send(Ok(mux::ToViewer {
                                    event: Some(mux::to_viewer::Event::Frame(frame.clone())),
                                }))
                                .await;
                        } else if saw == 5 {
                            let _ = tx
                                .send(Ok(mux::ToViewer {
                                    event: Some(mux::to_viewer::Event::Copied(mux::Copied {
                                        terminal: Some(expected_key),
                                        text: "ignored".to_owned(),
                                    })),
                                }))
                                .await;
                            let _ = tx
                                .send(Ok(mux::ToViewer {
                                    event: Some(mux::to_viewer::Event::Closed(mux::Closed {
                                        terminal: Some(expected_key),
                                    })),
                                }))
                                .await;
                            break;
                        }
                    }
                });
                let stream: Self::ResponseStream = Box::pin(ReceiverStream::new(rx));
                Ok(tonic::Response::new(stream))
            })
        }
    }

    #[derive(Clone)]
    struct FakeDaemonRouter {
        legacy: FakeLegacySvc,
    }

    impl tonic::server::NamedService for FakeDaemonRouter {
        const NAME: &'static str = "lune.v1.Daemon";
    }

    impl tower::Service<tonic::codegen::http::Request<tonic::body::Body>> for FakeDaemonRouter {
        type Response = tonic::codegen::http::Response<tonic::body::Body>;
        type Error = std::convert::Infallible;
        type Future =
            Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send + 'static>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, req: tonic::codegen::http::Request<tonic::body::Body>) -> Self::Future {
            let legacy = self.legacy.clone();
            Box::pin(async move {
                let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
                Ok(grpc.streaming(legacy, req).await)
            })
        }
    }

    #[derive(Clone)]
    struct RejectPackedRouter {
        packed_hits: Arc<std::sync::atomic::AtomicUsize>,
        hit: Arc<tokio::sync::Notify>,
        gate: Arc<tokio::sync::Notify>,
        status: Status,
    }

    impl tonic::server::NamedService for RejectPackedRouter {
        const NAME: &'static str = "lune.v1.DaemonFrames";
    }

    impl tower::Service<tonic::codegen::http::Request<tonic::body::Body>> for RejectPackedRouter {
        type Response = tonic::codegen::http::Response<tonic::body::Body>;
        type Error = std::convert::Infallible;
        type Future =
            Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send + 'static>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, _req: tonic::codegen::http::Request<tonic::body::Body>) -> Self::Future {
            let hits = Arc::clone(&self.packed_hits);
            let hit = Arc::clone(&self.hit);
            let gate = Arc::clone(&self.gate);
            let status = self.status.clone();
            Box::pin(async move {
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                hit.notify_one();
                gate.notified().await;
                Ok(status.into_http())
            })
        }
    }

    #[derive(Clone)]
    struct FakePackedSvc {
        received: Arc<Mutex<Vec<api::FramesRequest>>>,
        frame: mux::PackedFrame,
        expected_key: mux::TerminalKey,
    }

    impl tonic::server::StreamingService<api::FramesRequest> for FakePackedSvc {
        type Response = mux::PackedToViewer;
        type ResponseStream =
            Pin<Box<dyn Stream<Item = Result<mux::PackedToViewer, Status>> + Send + 'static>>;
        type Future = Pin<
            Box<
                dyn Future<Output = Result<tonic::Response<Self::ResponseStream>, Status>>
                    + Send
                    + 'static,
            >,
        >;

        fn call(&mut self, request: tonic::Request<Streaming<api::FramesRequest>>) -> Self::Future {
            let received = Arc::clone(&self.received);
            let frame = self.frame.clone();
            let expected_key = self.expected_key;
            Box::pin(async move {
                let mut incoming = request.into_inner();
                let (tx, rx) = mpsc::channel(8);
                tokio::spawn(async move {
                    let mut saw = 0usize;
                    while let Ok(Some(msg)) = incoming.message().await {
                        received.lock().unwrap().push(msg);
                        saw += 1;
                        if saw == 2 {
                            let _ = tx
                                .send(Ok(mux::PackedToViewer {
                                    event: Some(mux::packed_to_viewer::Event::Frame(frame.clone())),
                                }))
                                .await;
                        } else if saw == 3 {
                            let _ = tx
                                .send(Ok(mux::PackedToViewer {
                                    event: Some(mux::packed_to_viewer::Event::Copied(
                                        mux::Copied {
                                            terminal: Some(expected_key),
                                            text: "ok".to_owned(),
                                        },
                                    )),
                                }))
                                .await;
                            let _ = tx
                                .send(Ok(mux::PackedToViewer {
                                    event: Some(mux::packed_to_viewer::Event::Closed(
                                        mux::Closed {
                                            terminal: Some(expected_key),
                                        },
                                    )),
                                }))
                                .await;
                            break;
                        }
                    }
                });
                let stream: Self::ResponseStream = Box::pin(ReceiverStream::new(rx));
                Ok(tonic::Response::new(stream))
            })
        }
    }

    #[derive(Clone)]
    struct PackedOnlyRouter {
        packed: FakePackedSvc,
    }

    impl tonic::server::NamedService for PackedOnlyRouter {
        const NAME: &'static str = "lune.v1.DaemonFrames";
    }

    impl tower::Service<tonic::codegen::http::Request<tonic::body::Body>> for PackedOnlyRouter {
        type Response = tonic::codegen::http::Response<tonic::body::Body>;
        type Error = std::convert::Infallible;
        type Future =
            Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send + 'static>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, req: tonic::codegen::http::Request<tonic::body::Body>) -> Self::Future {
            let packed = self.packed.clone();
            Box::pin(async move {
                let mut grpc = tonic::server::Grpc::new(tonic_prost::ProstCodec::default());
                Ok(grpc.streaming(packed, req).await)
            })
        }
    }

    #[test]
    fn packed_frames_unimplemented_falls_back_to_legacy_replaying_setup_and_queued_input() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let received = Arc::new(Mutex::new(Vec::new()));
            let packed_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let hit = Arc::new(tokio::sync::Notify::new());
            let gate = Arc::new(tokio::sync::Notify::new());
            let frame = whole(
                4,
                vec![line(vec![narrow("o"), narrow("k"), blank(), blank()])],
            );
            let legacy_svc = FakeLegacySvc {
                received: Arc::clone(&received),
                frame,
                expected_key: key_of(),
            };
            let server = tokio::spawn(
                tonic::transport::Server::builder()
                    .add_service(FakeDaemonRouter { legacy: legacy_svc })
                    .add_service(RejectPackedRouter {
                        packed_hits: Arc::clone(&packed_hits),
                        hit: Arc::clone(&hit),
                        gate: Arc::clone(&gate),
                        status: Status::unimplemented("legacy daemon"),
                    })
                    .serve_with_incoming(TcpIncoming(listener)),
            );

            let channel = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))
                .unwrap()
                .connect()
                .await
                .unwrap();
            let rpc = Rpc::new(
                channel,
                crate::waits::NonZeroDuration::new(std::time::Duration::from_secs(5)).unwrap(),
            );
            let key = crate::model::terminal_key_from_parts("box", 2, 60_000_000_000).unwrap();
            let view = TerminalView::open(
                rpc,
                &Handle::current(),
                Some(api::On {
                    destination: "box".to_owned(),
                }),
                &key,
            );

            lune_waits::Patience::begun()
                .awaited("packed_frames attempt reaches server", hit.notified())
                .await;
            view.typed("a", false).unwrap();
            view.pressed(KeyName::Enter, false).unwrap();
            gate.notify_one();

            let Framed::Shown { grid } = view.next().await else {
                panic!("fallback stream must render initial whole frame");
            };
            assert_eq!(grid.rows[0].text, "ok");
            view.typed("b", false).unwrap();
            assert_eq!(view.next().await, Framed::Closed);

            let got = received.lock().unwrap().clone();
            assert_eq!(got.len(), 5);
            assert!(matches!(
                got[0].event,
                Some(frames_request::Event::Hello(frames_request::Hello {
                    on: Some(api::On { ref destination }),
                    greeting: Some(_),
                })) if destination == "box"
            ));
            assert!(matches!(
                got[1].event,
                Some(frames_request::Event::Said(mux::FromViewer {
                    event: Some(mux::from_viewer::Event::Showing(_)),
                }))
            ));
            assert!(matches!(
                got[2].event,
                Some(frames_request::Event::Said(mux::FromViewer {
                    event: Some(mux::from_viewer::Event::Typed(mux::Typed {
                        event: Some(mux::typed::Event::Key(mux::Key { ref text, .. })),
                        ..
                    })),
                })) if text == "a"
            ));
            assert!(matches!(
                got[3].event,
                Some(frames_request::Event::Said(mux::FromViewer {
                    event: Some(mux::from_viewer::Event::Typed(mux::Typed {
                        event: Some(mux::typed::Event::Key(mux::Key {
                            key: Some(mux::key::Key::Named(_)),
                            ..
                        })),
                        ..
                    })),
                }))
            ));
            assert!(matches!(
                got[4].event,
                Some(frames_request::Event::Said(mux::FromViewer {
                    event: Some(mux::from_viewer::Event::Typed(mux::Typed {
                        event: Some(mux::typed::Event::Key(mux::Key { ref text, .. })),
                        ..
                    })),
                })) if text == "b"
            ));
            assert_eq!(packed_hits.load(std::sync::atomic::Ordering::SeqCst), 1);

            server.abort();
        });
    }

    #[test]
    fn packed_frames_non_unimplemented_error_does_not_fall_back_to_legacy() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let received = Arc::new(Mutex::new(Vec::new()));
            let packed_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let hit = Arc::new(tokio::sync::Notify::new());
            let gate = Arc::new(tokio::sync::Notify::new());
            let frame = whole(
                4,
                vec![line(vec![narrow("o"), narrow("k"), blank(), blank()])],
            );
            let legacy_svc = FakeLegacySvc {
                received: Arc::clone(&received),
                frame,
                expected_key: key_of(),
            };
            let server = tokio::spawn(
                tonic::transport::Server::builder()
                    .add_service(FakeDaemonRouter { legacy: legacy_svc })
                    .add_service(RejectPackedRouter {
                        packed_hits: Arc::clone(&packed_hits),
                        hit: Arc::clone(&hit),
                        gate: Arc::clone(&gate),
                        status: Status::permission_denied("denied"),
                    })
                    .serve_with_incoming(TcpIncoming(listener)),
            );

            let channel = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))
                .unwrap()
                .connect()
                .await
                .unwrap();
            let rpc = Rpc::new(
                channel,
                crate::waits::NonZeroDuration::new(std::time::Duration::from_secs(5)).unwrap(),
            );
            let key = crate::model::terminal_key_from_parts("box", 2, 60_000_000_000).unwrap();
            let view = TerminalView::open(rpc, &Handle::current(), None, &key);

            lune_waits::Patience::begun()
                .awaited("packed_frames attempt reaches server", hit.notified())
                .await;
            gate.notify_one();

            let Framed::Refused { why } = view.next().await else {
                panic!("permission denied must surface Framed::Refused without fallback");
            };
            assert!(why.contains("denied"));
            assert_eq!(packed_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
            assert!(received.lock().unwrap().is_empty());

            server.abort();
        });
    }

    #[test]
    fn packed_frames_stream_delivers_frames_and_forwards_live_input() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let received = Arc::new(Mutex::new(Vec::new()));
            let legacy = whole(
                5,
                vec![line(vec![narrow("h"), narrow("i"), wide("日"), blank()])],
            );
            let packed = pack_frame(&legacy);
            let server = tokio::spawn(
                tonic::transport::Server::builder()
                    .add_service(PackedOnlyRouter {
                        packed: FakePackedSvc {
                            received: Arc::clone(&received),
                            frame: packed,
                            expected_key: key_of(),
                        },
                    })
                    .serve_with_incoming(TcpIncoming(listener)),
            );

            let channel = tonic::transport::Endpoint::from_shared(format!("http://{addr}"))
                .unwrap()
                .connect()
                .await
                .unwrap();
            let rpc = Rpc::new(
                channel,
                crate::waits::NonZeroDuration::new(std::time::Duration::from_secs(5)).unwrap(),
            );
            let key = crate::model::terminal_key_from_parts("here", 2, 60_000_000_000).unwrap();
            let view = TerminalView::open(rpc, &Handle::current(), None, &key);

            let Framed::Shown { grid } = view.next().await else {
                panic!("packed stream must render initial whole frame");
            };
            assert_eq!(grid.rows[0].text, "hi日");
            view.typed("x", false).unwrap();
            assert_eq!(view.next().await, Framed::Closed);

            let got = received.lock().unwrap().clone();
            assert_eq!(got.len(), 3);
            assert!(matches!(
                got[0].event,
                Some(frames_request::Event::Hello(_))
            ));
            assert!(matches!(
                got[1].event,
                Some(frames_request::Event::Said(mux::FromViewer {
                    event: Some(mux::from_viewer::Event::Showing(_)),
                }))
            ));
            assert!(matches!(
                got[2].event,
                Some(frames_request::Event::Said(mux::FromViewer {
                    event: Some(mux::from_viewer::Event::Typed(_)),
                }))
            ));

            server.abort();
        });
    }

    #[derive(Clone)]
    struct RejectDaemonRouter {
        status: Status,
        paths: Arc<Mutex<Vec<String>>>,
    }

    impl RejectDaemonRouter {
        fn new(status: Status, paths: Arc<Mutex<Vec<String>>>) -> RejectDaemonRouter {
            assert_ne!(status.code(), Code::Ok);
            RejectDaemonRouter { status, paths }
        }
    }

    impl tonic::server::NamedService for RejectDaemonRouter {
        const NAME: &'static str = "lune.v1.Daemon";
    }

    impl tower::Service<tonic::codegen::http::Request<tonic::body::Body>> for RejectDaemonRouter {
        type Response = tonic::codegen::http::Response<tonic::body::Body>;
        type Error = std::convert::Infallible;
        type Future =
            Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send + 'static>>;

        fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
            Poll::Ready(Ok(()))
        }

        fn call(&mut self, req: tonic::codegen::http::Request<tonic::body::Body>) -> Self::Future {
            let path = req.uri().path().to_owned();
            assert_ne!(path, "");
            self.paths.lock().unwrap().push(path);
            let status = self.status.clone();
            assert_ne!(status.code(), Code::Ok);
            Box::pin(async move { Ok(status.into_http()) })
        }
    }

    async fn rejected_size_hold(status: Status) -> (HoldStart, HoldEnd, HoldResize) {
        assert_ne!(status.code(), Code::Ok);
        let key = crate::model::terminal_key_from_parts("box", 2, 60_000_000_000).unwrap();
        let initial = TerminalSize::of(80, 24).unwrap().domain();
        let resized = TerminalSize::of(90, 30).unwrap();
        let paths = Arc::new(Mutex::new(Vec::new()));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(
            tonic::transport::Server::builder()
                .add_service(RejectDaemonRouter::new(status, Arc::clone(&paths)))
                .serve_with_incoming(TcpIncoming(listener)),
        );

        let channel = tonic::transport::Endpoint::from_shared(format!("http://{address}"))
            .unwrap()
            .connect()
            .await
            .unwrap();
        let rpc = Rpc::new(
            channel,
            crate::waits::NonZeroDuration::new(std::time::Duration::from_secs(5)).unwrap(),
        );
        let hold = SizeHold::open(rpc, &Handle::current(), None, &key, initial);
        let started = hold.started().await;
        let ended = hold.ended().await;
        let resize = hold.resize(&resized).unwrap();
        hold.release();
        assert_eq!(hold.ended().await, ended);

        server.abort();
        let stopped = server.await;
        assert!(
            stopped
                .as_ref()
                .is_err_and(tokio::task::JoinError::is_cancelled),
            "rejecting server must stop on abort, got {stopped:?}"
        );
        assert_eq!(
            *paths.lock().unwrap(),
            vec!["/lune.v1.Daemon/HoldSize".to_owned()]
        );

        (started, ended, resize)
    }

    #[test]
    fn hold_size_unimplemented_reports_unsupported_while_refusals_and_losses_surface() {
        assert_eq!(
            HoldEnd::of(&Status::unimplemented("legacy daemon")),
            HoldEnd::Unsupported
        );
        assert_eq!(
            HoldEnd::of(&Status::failed_precondition("not held")),
            HoldEnd::Refused {
                why: "not held".to_owned(),
            }
        );
        assert_eq!(
            HoldEnd::of(&Status::unavailable("daemon down")),
            HoldEnd::Lost {
                why: "daemon down".to_owned(),
            }
        );

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let cases = [
                (Status::unimplemented("legacy daemon"), HoldEnd::Unsupported),
                (
                    Status::failed_precondition("not held"),
                    HoldEnd::Refused {
                        why: "not held".to_owned(),
                    },
                ),
                (
                    Status::unavailable("daemon down"),
                    HoldEnd::Lost {
                        why: "daemon down".to_owned(),
                    },
                ),
            ];
            for (status, expected) in cases {
                let (started, ended, resize) = rejected_size_hold(status).await;
                assert_eq!(
                    started,
                    HoldStart::Ended {
                        end: expected.clone(),
                    }
                );
                assert_eq!(ended, expected);
                assert_eq!(resize, HoldResize::Ended);
            }
        });
    }

    fn fixture_160x50_legacy_frame() -> mux::Frame {
        let cols: usize = 160;
        let rows: usize = 50;
        let bg_code = Some(rgb_colour(24, 26, 34));
        let style_rgb = |fg: (u32, u32, u32), bg: Option<mux::Colour>| mux::Style {
            foreground: Some(rgb_colour(fg.0, fg.1, fg.2)),
            background: bg,
            ..mux::Style::default()
        };
        let s_kw = style_rgb((198, 120, 221), bg_code);
        let s_fn = style_rgb((97, 175, 239), bg_code);
        let s_str = style_rgb((152, 195, 121), bg_code);
        let s_num = style_rgb((209, 154, 102), bg_code);
        let s_muted = style_rgb((127, 132, 142), bg_code);
        let s_text = style_rgb((220, 223, 228), bg_code);
        let s_add = style_rgb((152, 195, 121), Some(rgb_colour(30, 52, 38)));
        let s_del = style_rgb((224, 108, 117), Some(rgb_colour(56, 32, 36)));

        let push_ascii = |glyphs: &mut Vec<mux::Glyph>, text: &str, style: mux::Style| {
            for ch in text.chars() {
                if glyphs.len() >= cols {
                    break;
                }
                let mut buf = [0u8; 4];
                glyphs.push(styled(narrow(ch.encode_utf8(&mut buf)), style));
            }
        };

        let mut lines = Vec::with_capacity(rows);
        for row_idx in 0..rows {
            let mut glyphs = Vec::with_capacity(cols);
            match row_idx % 5 {
                0 => {
                    push_ascii(&mut glyphs, "│ ", s_muted);
                    push_ascii(&mut glyphs, "pub fn ", s_kw);
                    push_ascii(&mut glyphs, "encode_line", s_fn);
                    push_ascii(
                        &mut glyphs,
                        "<I>(cells: I, table: &mut StyleTable, text: &mut Vec<u8>) -> usize",
                        s_text,
                    );
                }
                1 => {
                    push_ascii(
                        &mut glyphs,
                        "+   let style_index = table.intern(style); packed style table dedupes 24-bit RGB runs",
                        s_add,
                    );
                }
                2 => {
                    push_ascii(
                        &mut glyphs,
                        "-   glyphs.push(api::Glyph { shows: Some(Narrow { grapheme }), style: Some(rgb) });",
                        s_del,
                    );
                }
                3 => {
                    push_ascii(&mut glyphs, "    Status: ", s_text);
                    push_ascii(&mut glyphs, "passed  ", s_str);
                    for ch in ["日", "本", "語", "ワ", "イ", "ド"] {
                        glyphs.push(styled(wide(ch), s_muted));
                    }
                    push_ascii(&mut glyphs, "  encode/decode  ", s_fn);
                    push_ascii(&mut glyphs, "160x50", s_num);
                }
                _ => {
                    push_ascii(
                        &mut glyphs,
                        "  > cargo test -p lune-protocol -p lune-mux -p lune-phone --lib",
                        s_text,
                    );
                }
            }
            let used: usize = glyphs
                .iter()
                .map(|g| match g.shows {
                    Some(mux::glyph::Shows::Wide(_)) => 2,
                    _ => 1,
                })
                .sum();
            for _ in used..cols {
                glyphs.push(blank());
            }
            lines.push(line(glyphs));
        }
        whole(u32::try_from(cols).unwrap(), lines)
    }

    #[test]
    fn packed_frame_reduces_wire_size_and_matches_legacy_on_160x50_fixture() {
        use prost::Message as _;

        let legacy_frame = fixture_160x50_legacy_frame();
        let packed_frame = pack_frame(&legacy_frame);

        let legacy_wire = mux::ToViewer {
            event: Some(mux::to_viewer::Event::Frame(legacy_frame.clone())),
        }
        .encode_to_vec();
        let packed_wire = mux::PackedToViewer {
            event: Some(mux::packed_to_viewer::Event::Frame(packed_frame.clone())),
        }
        .encode_to_vec();

        assert!(
            packed_wire.len() < 15_000,
            "packed 160x50 frame must stay under 15 KB, got {} bytes (legacy={})",
            packed_wire.len(),
            legacy_wire.len()
        );
        assert!(
            legacy_wire.len() >= packed_wire.len() * 15,
            "packed 160x50 frame must achieve >=15x wire reduction (legacy={}, packed={})",
            legacy_wire.len(),
            packed_wire.len()
        );

        let painter = Painter::new(key_of());
        let mut legacy_seen = Seen::opening();
        let mut packed_seen = Seen::opening();
        painter.painted(&mut legacy_seen, legacy_frame).unwrap();
        painter
            .painted_packed(&mut packed_seen, packed_frame)
            .unwrap();
        let Seen::Shown(legacy_shown) = legacy_seen else {
            panic!("legacy fixture must paint");
        };
        let Seen::Shown(packed_shown) = packed_seen else {
            panic!("packed fixture must paint");
        };
        assert_eq!(packed_shown.grid, legacy_shown.grid);
    }

    #[test]
    #[ignore = "benchmark; run with -- --ignored --nocapture"]
    fn bench_phone_packed_vs_legacy_decode_160x50() {
        use lune_waits::{Began, Lasted};
        use prost::Message as _;

        let legacy_frame = fixture_160x50_legacy_frame();
        let packed_frame = pack_frame(&legacy_frame);
        let legacy_wire = mux::ToViewer {
            event: Some(mux::to_viewer::Event::Frame(legacy_frame)),
        }
        .encode_to_vec();
        let packed_wire = mux::PackedToViewer {
            event: Some(mux::packed_to_viewer::Event::Frame(packed_frame)),
        }
        .encode_to_vec();

        let iters = 100usize;
        let painter = Painter::new(key_of());
        let mut legacy_times: Vec<Lasted> = Vec::with_capacity(iters);
        let mut packed_times: Vec<Lasted> = Vec::with_capacity(iters);

        for _ in 0..iters {
            let start = Began::now();
            let decoded = mux::ToViewer::decode(legacy_wire.as_slice()).unwrap();
            let Some(mux::to_viewer::Event::Frame(frame)) = decoded.event else {
                panic!("legacy frame");
            };
            let mut seen = Seen::opening();
            painter.painted(&mut seen, frame).unwrap();
            legacy_times.push(start.lasted());

            let start = Began::now();
            let decoded = mux::PackedToViewer::decode(packed_wire.as_slice()).unwrap();
            let Some(mux::packed_to_viewer::Event::Frame(frame)) = decoded.event else {
                panic!("packed frame");
            };
            let mut seen = Seen::opening();
            painter.painted_packed(&mut seen, frame).unwrap();
            packed_times.push(start.lasted());
        }

        legacy_times.sort_unstable();
        packed_times.sort_unstable();
        let legacy_p50 = legacy_times[iters / 2];
        let packed_p50 = packed_times[iters / 2];
        eprintln!(
            "160x50 wire: legacy={} bytes, packed={} bytes ({:.1}x reduction)",
            legacy_wire.len(),
            packed_wire.len(),
            legacy_wire.len() as f64 / packed_wire.len() as f64
        );
        eprintln!("160x50 phone decode p50: legacy={legacy_p50:?}, packed={packed_p50:?}");
        assert!(legacy_wire.len() >= packed_wire.len() * 15);
        assert!(
            packed_p50 < legacy_p50,
            "packed phone decode p50 ({packed_p50:?}) must be lower than legacy ({legacy_p50:?})"
        );
    }

    #[test]
    fn input_replay_sequences_replays_prunes_falls_back_and_enforces_bounds() {
        let now = Instant::now();
        let mut replay = InputReplay::new();
        let session_a = replay.on_connect();
        assert_ne!(session_a, "");

        let key = mux::typed::Event::Key(mux::Key {
            press: mux::Press::Down.into(),
            modifiers: Some(mux::Modifiers::default()),
            key: Some(mux::key::Key::Character('k'.into())),
            text: "k".to_owned(),
        });
        let paste = mux::typed::Event::Paste(mux::Paste {
            text: "payload".to_owned(),
        });
        let scroll = mux::typed::Event::Scroll(mux::Scroll { back: 2 });

        assert_eq!(replay.push(scroll, now).unwrap(), None);
        assert_eq!(replay.pending_count(), 0);

        let s1 = replay.push(key.clone(), now).unwrap().unwrap();
        let s2 = replay.push(paste, now).unwrap().unwrap();
        assert_eq!(s1.get(), 1);
        assert_eq!(s2.get(), 2);
        assert_eq!(replay.pending_count(), 2);

        assert_eq!(replay.check_stall(now), None);
        assert_eq!(replay.check_stall(now + INPUT_STALL_AFTER), Some(2));
        assert_eq!(replay.check_stall(now + INPUT_STALL_AFTER), None);

        let session_b = replay.on_connect();
        assert_eq!(session_a, session_b);
        let words = replay.replay_words(key_of());
        assert_eq!(words.len(), 2);

        assert_eq!(replay.ack(1), None);
        assert_eq!(replay.pending_count(), 1);
        assert_eq!(replay.ack(2), None);
        assert_eq!(replay.pending_count(), 0);

        let huge = mux::typed::Event::Paste(mux::Paste {
            text: "p".repeat(UNACKED_PASTE_BYTES_MAX + 1),
        });
        assert!(matches!(
            replay.push(huge, now),
            Err(Unanswered::Refused { .. })
        ));

        for _ in 0..SAID_HELD {
            replay.push(key.clone(), now).unwrap();
        }
        assert!(matches!(
            replay.push(key.clone(), now),
            Err(Unanswered::Refused { .. })
        ));
        replay.clear();
        assert_eq!(replay.pending_count(), 0);

        let _ = replay.on_connect();
        replay.push(key.clone(), now).unwrap();
        assert_eq!(replay.pending_count(), 1);
        assert_eq!(replay.note_frame(), None);
        assert_eq!(replay.pending_count(), 0);
        assert_eq!(replay.push(key, now).unwrap(), None);
        assert_eq!(replay.pending_count(), 0);
    }

    #[test]
    fn say_does_not_buffer_replay_when_channel_is_full_or_closed() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (_painter, _tell_seen, heard, view) = test_view(&runtime);

        for _ in 0..SAID_HELD {
            view.scroll(1).unwrap();
        }
        assert_eq!(view.pending_input_count(), 0);
        assert!(matches!(
            view.typed("a", false),
            Err(Unanswered::Refused { .. })
        ));
        assert_eq!(
            view.pending_input_count(),
            0,
            "full outgoing channel must not leave rejected input in replay buffer"
        );

        drop(heard);
        assert!(matches!(
            view.typed("b", false),
            Err(Unanswered::Refused { .. })
        ));
        assert_eq!(
            view.pending_input_count(),
            0,
            "closed outgoing channel must not leave rejected input in replay buffer"
        );
    }

    #[test]
    fn pending_input_notice_survives_opening_and_whole_frame_updates() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (painter, tell_seen, _heard, view) = test_view(&runtime);

        pending_input(&tell_seen, 2);
        shown(
            &tell_seen,
            &painter,
            whole(1, vec![line(vec![narrow("a")])]),
        )
        .unwrap();
        assert!(matches!(
            runtime.block_on(view.next()),
            Framed::Shown { .. }
        ));
        assert_eq!(
            runtime.block_on(view.next()),
            Framed::Pending { count: 2 },
            "stall notice recorded while opening must surface after first Whole frame"
        );

        pending_input(&tell_seen, 0);
        shown(
            &tell_seen,
            &painter,
            whole(1, vec![line(vec![narrow("b")])]),
        )
        .unwrap();
        assert!(matches!(
            runtime.block_on(view.next()),
            Framed::Shown { .. }
        ));
        assert_eq!(
            runtime.block_on(view.next()),
            Framed::Pending { count: 0 },
            "Whole frame must not wipe unread pending-input clear notification"
        );
    }
}

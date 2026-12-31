use std::collections::{BTreeSet, VecDeque};
use std::fmt;
use std::io;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll};

use lune_domain::mux::TerminalKey;
use lune_domain::projects::LAYOUT_VIEWS_MAX;
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::{Stream, StreamExt as _};
use tonic::{Status, Streaming};

use super::api::{self, from_viewer, packed_to_viewer, to_viewer, typed};
use super::frames::{Copied, Frame, colours};
use super::server::{
    RELAYED_MAX, Reached, Reply, Room, Roomed, reached_at, refused, socket, unreached_at,
};
use crate::api::{FramesRequest, On, frames_request};
use crate::folder::Folder;
use crate::remote::Destination;
use crate::streams::{self, Dropped, Inbox, Outbox, Outgoing};
use crate::tasks;

pub const SHOWN_MAX: usize = 1024;

pub const FRAMES_MAX: usize = 4;

const COALESCED_MAX: usize = FRAMES_MAX;

pub const COPIES_MAX: usize = 4;

pub const SAID_MAX: usize = 1024;

const OUTBOX_SLACK: usize = 16;

const _: () = assert!(LAYOUT_VIEWS_MAX <= SHOWN_MAX);
const _: () = assert!(COPIES_MAX > 0);
const _: () = assert!(COPIES_MAX <= FRAMES_MAX);
const _: () = assert!(OUTBOX_SLACK > 0);

#[derive(Clone, Copy, Debug)]
pub struct Greeting {
    pub foreground: Option<[u8; 3]>,
    pub background: Option<[u8; 3]>,
}

impl Greeting {
    fn greeted(
        self,
        runs_in: Option<TerminalKey>,
        client_session_id: Option<&str>,
    ) -> api::Greeting {
        api::Greeting {
            colours: Some(colours(self.foreground, self.background)),
            runs_in: runs_in.map(TerminalKey::said),
            scroll_frames: true,
            client_session_id: client_session_id.map(str::to_owned),
        }
    }
}

#[derive(Debug)]
pub struct Framed {
    frame: Frame,
    taken: OwnedSemaphorePermit,
}

impl Framed {
    #[must_use]
    pub fn frame(&self) -> &Frame {
        &self.frame
    }

    pub fn take<R>(self, with: impl FnOnce(Frame) -> R) -> R {
        let Framed { frame, taken } = self;
        let result = with(frame);
        drop(taken);
        result
    }
}

#[derive(Debug)]
pub struct HeldCopy {
    copied: Copied,
    taken: OwnedSemaphorePermit,
}

impl HeldCopy {
    pub fn take<R>(self, with: impl FnOnce(Copied) -> R) -> R {
        let HeldCopy { copied, taken } = self;
        let result = with(copied);
        drop(taken);
        result
    }
}

#[derive(Debug)]
pub enum Seen {
    Frame(Framed),
    Copied(HeldCopy),
    InputAck { terminal: TerminalKey, ack_seq: u64 },
    Refused(String),
    Lost(String),
}

enum Saying {
    Showing(BTreeSet<TerminalKey>),
    Typed(TerminalKey, typed::Event, Option<NonZeroU64>),
}

impl Saying {
    fn said(self) -> api::FromViewer {
        let event = match self {
            Saying::Showing(keys) => {
                let terminals = keys.into_iter().map(TerminalKey::said).collect();
                from_viewer::Event::Showing(api::Showing { terminals })
            }
            Saying::Typed(key, event, seq) => {
                let typed = api::Typed {
                    terminal: Some(key.said()),
                    event: Some(event),
                    seq: seq.map(NonZeroU64::get),
                };
                from_viewer::Event::Typed(typed)
            }
        };
        api::FromViewer { event: Some(event) }
    }
}

pub struct Viewer {
    outbox: Outbox<Saying>,
    frames: Arc<Semaphore>,
    copies: Arc<Semaphore>,
}

impl Viewer {
    pub fn show(&self, keys: BTreeSet<TerminalKey>) {
        assert!(
            keys.len() <= SHOWN_MAX,
            "a viewer shows at most {SHOWN_MAX} terminals"
        );
        self.outbox.say(Saying::Showing(keys));
    }

    pub fn typed(&self, key: TerminalKey, event: typed::Event) {
        self.outbox.say(Saying::Typed(key, event, None));
    }

    pub fn typed_sequenced(&self, key: TerminalKey, event: typed::Event, seq: NonZeroU64) {
        self.outbox.say(Saying::Typed(key, event, Some(seq)));
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.frames.close();
        self.copies.close();
    }
}

#[derive(Clone, Debug)]
pub enum Reach {
    Mux {
        socket: PathBuf,
        runs_in: Option<TerminalKey>,
    },
    On {
        luned: Folder,
        destination: Destination,
    },
}

pub fn start<Told: FnMut(Seen) + Send + 'static>(
    reach: Reach,
    greeting: Greeting,
    told: Told,
) -> Viewer {
    start_with_session(reach, greeting, None, told)
}

pub fn start_with_session<Told: FnMut(Seen) + Send + 'static>(
    reach: Reach,
    greeting: Greeting,
    client_session_id: Option<String>,
    mut told: Told,
) -> Viewer {
    let (outbox, inbox) = streams::boxes(SAID_MAX + OUTBOX_SLACK);
    let frames = Arc::new(Semaphore::new(FRAMES_MAX));
    let copies = Arc::new(Semaphore::new(COPIES_MAX));
    let frame_budget = Arc::clone(&frames);
    let copy_budget = Arc::clone(&copies);
    drop(tasks::shared().spawn(async move {
        let mut told_aside = |seen| tokio::task::block_in_place(|| told(seen));
        if let Ok(last) = stream(
            &reach,
            greeting,
            client_session_id.as_deref(),
            inbox,
            &frame_budget,
            &copy_budget,
            &mut told_aside,
        )
        .await
        {
            told_aside(Seen::Lost(last));
        }
    }));
    Viewer {
        outbox,
        frames,
        copies,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unrelayed {
    Full,
    Socket(String),
    Unreached(String),
    Mux(Reply),
}

impl fmt::Display for Unrelayed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unrelayed::Full => write!(
                f,
                "luned relays at most {RELAYED_MAX} viewers of lune-mux at once"
            ),
            Unrelayed::Socket(why) | Unrelayed::Unreached(why) => f.write_str(why),
            Unrelayed::Mux(reply) => write!(f, "lune-mux: {reply}"),
        }
    }
}

impl std::error::Error for Unrelayed {}

pub(crate) async fn relayed(
    said: impl Stream<Item = api::FromViewer> + Send + 'static,
) -> Result<impl Stream<Item = Result<api::ToViewer, Reply>> + Send + 'static, Unrelayed> {
    let room = Room::relayed().ok_or(Unrelayed::Full)?;
    let socket = socket().map_err(|failure| Unrelayed::Socket(failure.to_string()))?;
    let unreached = |error: io::Error| Unrelayed::Unreached(unreached_at(&socket, &error));
    let streams = match reached_at(&socket).await.map_err(unreached)? {
        Reached::Matched(matched) => matched.streams(room),
        Reached::Unreached => return Err(Unrelayed::Unreached("lune-mux does not run".to_owned())),
        Reached::Incompatible(incompatible) => {
            return Err(Unrelayed::Unreached(incompatible.to_string()));
        }
    };
    let heard = streams
        .show(said)
        .await
        .map_err(|status| Unrelayed::Mux(Reply::of(&status)))?;
    Ok(heard.map(|heard| heard.map_err(|status| Reply::of(&status))))
}

pub(crate) async fn relayed_packed(
    said: impl Stream<Item = api::FromViewer> + Send + 'static,
) -> Result<impl Stream<Item = Result<api::PackedToViewer, Reply>> + Send + 'static, Unrelayed> {
    let room = Room::relayed().ok_or(Unrelayed::Full)?;
    let socket = socket().map_err(|failure| Unrelayed::Socket(failure.to_string()))?;
    let unreached = |error: io::Error| Unrelayed::Unreached(unreached_at(&socket, &error));
    let streams = match reached_at(&socket).await.map_err(unreached)? {
        Reached::Matched(matched) => matched.streams(room),
        Reached::Unreached => return Err(Unrelayed::Unreached("lune-mux does not run".to_owned())),
        Reached::Incompatible(incompatible) => {
            return Err(Unrelayed::Unreached(incompatible.to_string()));
        }
    };
    let heard = streams
        .show_packed(said)
        .await
        .map_err(|(_, status)| Unrelayed::Mux(Reply::of(&status)))?;
    Ok(heard.map(|heard| heard.map_err(|status| Reply::of(&status))))
}

fn said_by_luned(status: &Status) -> String {
    match status.message() {
        "" => format!("luned: {}", status.code().description()),
        said => said.to_owned(),
    }
}

fn heard_from(reach: &Reach, status: &Status) -> String {
    match reach {
        Reach::Mux { .. } => refused(status).to_string(),
        Reach::On { .. } => said_by_luned(status),
    }
}

fn untaken() -> String {
    format!("lune-mux has yet to take the last {SAID_MAX} events sent its viewer")
}

enum WireMessage {
    Legacy(api::ToViewer),
    Packed(api::PackedToViewer),
}

enum Hearing {
    Mux(Roomed<Streaming<api::ToViewer>>),
    MuxPacked(Roomed<Streaming<api::PackedToViewer>>),
    On(crate::Held<Streaming<api::ToViewer>>),
    OnPacked(crate::Held<Streaming<api::PackedToViewer>>),
}

impl Stream for Hearing {
    type Item = Result<WireMessage, Status>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.get_mut() {
            Hearing::Mux(heard) => Pin::new(heard)
                .poll_next(context)
                .map(|item| item.map(|res| res.map(WireMessage::Legacy))),
            Hearing::MuxPacked(heard) => Pin::new(heard)
                .poll_next(context)
                .map(|item| item.map(|res| res.map(WireMessage::Packed))),
            Hearing::On(heard) => Pin::new(heard)
                .poll_next(context)
                .map(|item| item.map(|res| res.map(WireMessage::Legacy))),
            Hearing::OnPacked(heard) => Pin::new(heard)
                .poll_next(context)
                .map(|item| item.map(|res| res.map(WireMessage::Packed))),
        }
    }
}

async fn hearing(
    reach: &Reach,
    greeting: Greeting,
    client_session_id: Option<&str>,
) -> Result<(Hearing, mpsc::Sender<api::FromViewer>), String> {
    match reach {
        Reach::Mux { socket, runs_in } => {
            let room = Room::relayed().ok_or_else(|| format!("lune-mux: {}", Unrelayed::Full))?;
            let streams = match reached_at(socket).await {
                Ok(Reached::Matched(matched)) => matched.streams(room),
                Ok(Reached::Unreached) => return Err("lune-mux does not run".to_owned()),
                Ok(Reached::Incompatible(incompatible)) => return Err(incompatible.to_string()),
                Err(error) => return Err(unreached_at(socket, &error)),
            };
            let first = || api::FromViewer {
                event: Some(from_viewer::Event::Hello(
                    greeting.greeted(*runs_in, client_session_id),
                )),
            };
            let (sending, sent) = mpsc::channel(SAID_MAX + OUTBOX_SLACK);
            match streams
                .show_packed(tokio_stream::once(first()).chain(ReceiverStream::new(sent)))
                .await
            {
                Ok(heard) => Ok((Hearing::MuxPacked(heard), sending)),
                Err((streams, status)) if status.code() == tonic::Code::Unimplemented => {
                    drop(sending);
                    let (sending, sent) = mpsc::channel(SAID_MAX + OUTBOX_SLACK);
                    let heard = streams
                        .show(tokio_stream::once(first()).chain(ReceiverStream::new(sent)))
                        .await
                        .map_err(|status| refused(&status).to_string())?;
                    Ok((Hearing::Mux(heard), sending))
                }
                Err((_, status)) => Err(refused(&status).to_string()),
            }
        }
        Reach::On { luned, destination } => {
            let daemon = match crate::reach(luned).await {
                Ok(crate::Reached::Matched(daemon)) => daemon,
                Ok(crate::Reached::Incompatible(incompatible)) => {
                    return Err(incompatible.to_string());
                }
                Err(error) => return Err(format!("luned is not reached: {error}")),
            };
            let make_first = || {
                let on = Some(On {
                    destination: destination.to_string(),
                });
                let hello = frames_request::Hello {
                    on,
                    greeting: Some(greeting.greeted(None, client_session_id)),
                };
                FramesRequest {
                    event: Some(frames_request::Event::Hello(hello)),
                }
            };
            let wrap_said = |said| FramesRequest {
                event: Some(frames_request::Event::Said(said)),
            };
            let map_unasked = |unasked| match unasked {
                crate::Unasked::Unsent(unsent) => unsent.to_string(),
                crate::Unasked::Asked(status) => said_by_luned(&status),
            };
            let (sending, sent) = mpsc::channel(SAID_MAX + OUTBOX_SLACK);
            let words =
                tokio_stream::once(make_first()).chain(ReceiverStream::new(sent).map(wrap_said));
            match daemon.packed_frames(crate::ANSWER, words).await {
                Ok(heard) => Ok((Hearing::OnPacked(heard), sending)),
                Err(crate::Unasked::Asked(status))
                    if status.code() == tonic::Code::Unimplemented =>
                {
                    drop(sending);
                    let (sending, sent) = mpsc::channel(SAID_MAX + OUTBOX_SLACK);
                    let words = tokio_stream::once(make_first())
                        .chain(ReceiverStream::new(sent).map(wrap_said));
                    let heard = daemon
                        .frames(crate::ANSWER, words)
                        .await
                        .map_err(map_unasked)?;
                    Ok((Hearing::On(heard), sending))
                }
                Err(unasked) => Err(map_unasked(unasked)),
            }
        }
    }
}

pub(super) enum ViewerEvent {
    Frame(Frame),
    Copied(Copied),
    InputAck {
        terminal: TerminalKey,
        ack_seq: u64,
    },
    Refused(String),
    Closed(
        #[cfg_attr(
            not(test),
            expect(
                dead_code,
                reason = "validated at the wire boundary; viewer stream ignores closed events"
            )
        )]
        TerminalKey,
    ),
}

pub(super) fn to_viewer_heard(said: api::ToViewer) -> Result<ViewerEvent, String> {
    match said.event {
        Some(to_viewer::Event::Frame(frame)) => Frame::heard(frame)
            .map(ViewerEvent::Frame)
            .map_err(|why| format!("lune-mux said what lune cannot read: {why}")),
        Some(to_viewer::Event::Copied(copied)) => Copied::heard(copied)
            .map(ViewerEvent::Copied)
            .map_err(|why| format!("lune-mux said what lune cannot read: {why}")),
        Some(to_viewer::Event::InputAck(ack)) => TerminalKey::read(ack.terminal)
            .map(|terminal| ViewerEvent::InputAck {
                terminal,
                ack_seq: ack.ack_seq,
            })
            .map_err(|why| format!("lune-mux said what lune cannot read: {why}")),
        Some(to_viewer::Event::Refused(api::Refused { reason })) => {
            Ok(ViewerEvent::Refused(reason))
        }
        Some(to_viewer::Event::Closed(closed)) => TerminalKey::read(closed.terminal)
            .map(ViewerEvent::Closed)
            .map_err(|why| format!("lune-mux said what lune cannot read: {why}")),
        None => Err("lune-mux said nothing to its viewer".to_owned()),
    }
}

pub(super) fn packed_to_viewer_heard(said: api::PackedToViewer) -> Result<ViewerEvent, String> {
    match said.event {
        Some(packed_to_viewer::Event::Frame(frame)) => Frame::heard_packed(frame)
            .map(ViewerEvent::Frame)
            .map_err(|why| format!("lune-mux said what lune cannot read: {why}")),
        Some(packed_to_viewer::Event::Copied(copied)) => Copied::heard(copied)
            .map(ViewerEvent::Copied)
            .map_err(|why| format!("lune-mux said what lune cannot read: {why}")),
        Some(packed_to_viewer::Event::InputAck(ack)) => TerminalKey::read(ack.terminal)
            .map(|terminal| ViewerEvent::InputAck {
                terminal,
                ack_seq: ack.ack_seq,
            })
            .map_err(|why| format!("lune-mux said what lune cannot read: {why}")),
        Some(packed_to_viewer::Event::Refused(api::Refused { reason })) => {
            Ok(ViewerEvent::Refused(reason))
        }
        Some(packed_to_viewer::Event::Closed(closed)) => TerminalKey::read(closed.terminal)
            .map(ViewerEvent::Closed)
            .map_err(|why| format!("lune-mux said what lune cannot read: {why}")),
        None => Err("lune-mux said nothing to its viewer".to_owned()),
    }
}

fn wire_message_heard(said: WireMessage) -> Result<ViewerEvent, String> {
    match said {
        WireMessage::Legacy(said) => to_viewer_heard(said),
        WireMessage::Packed(said) => packed_to_viewer_heard(said),
    }
}

#[derive(Default)]
struct PendingFrames {
    frames: VecDeque<Frame>,
    coalesced: usize,
}

impl PendingFrames {
    fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    fn can_hear(&self) -> bool {
        assert!(self.frames.len() <= self.coalesced);
        assert!(self.coalesced <= COALESCED_MAX);
        self.coalesced < COALESCED_MAX
    }

    fn push(&mut self, frame: Frame) -> Result<(), String> {
        assert!(
            self.can_hear(),
            "pending frames only accept new frames while below COALESCED_MAX"
        );
        let key = frame.terminal();
        if let Some(index) = self
            .frames
            .iter()
            .position(|existing| existing.terminal() == key)
        {
            let previous = self
                .frames
                .remove(index)
                .expect("located pending frame index exists");
            let merged = previous.coalesce(frame)?;
            self.frames.insert(index, merged);
        } else {
            self.frames.push_back(frame);
        }
        self.coalesced += 1;
        assert!(self.frames.len() <= self.coalesced);
        assert!(self.coalesced <= COALESCED_MAX);
        Ok(())
    }

    fn pop_front(&mut self) -> Option<Frame> {
        let frame = self.frames.pop_front()?;
        self.coalesced = self.frames.len();
        assert!(self.coalesced < COALESCED_MAX);
        Some(frame)
    }
}

impl From<api::ToViewer> for WireMessage {
    fn from(said: api::ToViewer) -> Self {
        WireMessage::Legacy(said)
    }
}

impl From<api::PackedToViewer> for WireMessage {
    fn from(said: api::PackedToViewer) -> Self {
        WireMessage::Packed(said)
    }
}

async fn stream(
    reach: &Reach,
    greeting: Greeting,
    client_session_id: Option<&str>,
    inbox: Inbox<Saying>,
    frame_budget: &Arc<Semaphore>,
    copy_budget: &Arc<Semaphore>,
    told: &mut impl FnMut(Seen),
) -> Result<String, Dropped> {
    let (hearing, sending) = match hearing(reach, greeting, client_session_id).await {
        Ok(pair) => pair,
        Err(why) => return Ok(why),
    };
    pump(
        reach,
        inbox,
        hearing,
        sending,
        frame_budget,
        copy_budget,
        told,
    )
    .await
}

async fn pump<M: Into<WireMessage>>(
    reach: &Reach,
    inbox: Inbox<Saying>,
    hearing: impl Stream<Item = Result<M, Status>>,
    sending: mpsc::Sender<api::FromViewer>,
    frame_budget: &Arc<Semaphore>,
    copy_budget: &Arc<Semaphore>,
    told: &mut impl FnMut(Seen),
) -> Result<String, Dropped> {
    let mut outgoing = pin!(inbox.outgoing());
    let mut hearing = pin!(hearing);
    let mut pending_copy: Option<Copied> = None;
    let mut pending_frames = PendingFrames::default();
    loop {
        let can_hear = pending_frames.can_hear();
        tokio::select! {
            biased;
            item = outgoing.next() => match item {
                Some(Outgoing::Said(saying)) => {
                    if let Err(TrySendError::Full(_)) = sending.try_send(saying.said()) {
                        return Ok(untaken());
                    }
                }
                Some(Outgoing::Untaken) => return Ok(untaken()),
                Some(Outgoing::Dropped) | None => return Err(Dropped),
            },
            permit = Arc::clone(copy_budget).acquire_owned(), if pending_copy.is_some() => match permit {
                Ok(taken) => {
                    let copied = pending_copy
                        .take()
                        .expect("a pending copy waits for a copy permit");
                    told(Seen::Copied(HeldCopy { copied, taken }));
                }
                Err(_closed) => return Err(Dropped),
            },
            permit = Arc::clone(frame_budget).acquire_owned(), if !pending_frames.is_empty() => match permit {
                Ok(taken) => {
                    let frame = pending_frames
                        .pop_front()
                        .expect("a pending frame waits for a frame permit");
                    told(Seen::Frame(Framed { frame, taken }));
                }
                Err(_closed) => return Err(Dropped),
            },
            heard = hearing.next(), if can_hear => {
                let said = match heard {
                    Some(Ok(said)) => said,
                    Some(Err(status)) => return Ok(heard_from(reach, &status)),
                    None => return Ok("lune-mux let go of it".to_owned()),
                };
                match wire_message_heard(said.into()) {
                    Ok(ViewerEvent::Frame(frame)) => {
                        if pending_frames.is_empty() {
                            match Arc::clone(frame_budget).try_acquire_owned() {
                                Ok(taken) => told(Seen::Frame(Framed { frame, taken })),
                                Err(TryAcquireError::NoPermits) => {
                                    if let Err(why) = pending_frames.push(frame) {
                                        return Ok(format!(
                                            "lune-mux said what lune cannot read: {why}"
                                        ));
                                    }
                                }
                                Err(TryAcquireError::Closed) => return Err(Dropped),
                            }
                        } else if let Err(why) = pending_frames.push(frame) {
                            return Ok(format!(
                                "lune-mux said what lune cannot read: {why}"
                            ));
                        }
                    }
                    Ok(ViewerEvent::Copied(copied)) => match Arc::clone(copy_budget).try_acquire_owned() {
                        Ok(taken) => {
                            pending_copy = None;
                            told(Seen::Copied(HeldCopy { copied, taken }));
                        }
                        Err(TryAcquireError::NoPermits) => {
                            pending_copy = Some(copied);
                        }
                        Err(TryAcquireError::Closed) => return Err(Dropped),
                    },
                    Ok(ViewerEvent::InputAck { terminal, ack_seq }) => {
                        told(Seen::InputAck { terminal, ack_seq });
                    }
                    Ok(ViewerEvent::Refused(reason)) => told(Seen::Refused(reason)),
                    Ok(ViewerEvent::Closed(_)) => {}
                    Err(why) => return Ok(why),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::sync::Arc;

    use lune_domain::mux::TerminalKey;
    use tokio::sync::Semaphore;
    use tonic::{Code, Status};

    use super::{Framed, HeldCopy, relayed};
    use crate::mux::own::OwnMade;
    use crate::mux::own::frames::{
        self, Copied, Ending, Frame, Glyph, Line, Rows, Shows, Side, Size,
    };
    use crate::mux::own::server::{RELAYED, RELAYED_MAX};

    #[test]
    fn a_framed_holds_its_permit_until_take_finishes() {
        let budget = Arc::new(Semaphore::new(1));
        let permit = Arc::clone(&budget).try_acquire_owned().unwrap();
        let size = Size {
            columns: Side::MIN,
            rows: Side::MIN,
        };
        let glyph = Glyph {
            shows: Shows::Blank,
            style: frames::Style::PLAIN,
        };
        let line = Line::new(vec![glyph], Ending::Here, Side::MIN).unwrap();
        let key = TerminalKey {
            id: NonZeroU32::MIN,
            made: OwnMade::from_nanos(0),
        };
        let frame = Frame::new(key, size, Rows::Whole(vec![line]), None, false).unwrap();
        let framed = Framed {
            frame,
            taken: permit,
        };
        let terminal = framed.take(|frame| {
            assert_eq!(
                budget.available_permits(),
                0,
                "the permit stays held while take runs"
            );
            frame.terminal()
        });
        assert_eq!(terminal, key);
        assert_eq!(
            budget.available_permits(),
            1,
            "the permit returns once take finishes"
        );
    }

    #[test]
    fn a_held_copy_holds_its_permit_until_take_finishes() {
        let budget = Arc::new(Semaphore::new(1));
        let permit = Arc::clone(&budget).try_acquire_owned().unwrap();
        let key = TerminalKey {
            id: NonZeroU32::MIN,
            made: OwnMade::from_nanos(0),
        };
        let text = lune_protocol::clipboard::ClipboardText::new("kept".to_owned()).unwrap();
        let copied = Copied::new(key, text.clone());
        let held = HeldCopy {
            copied,
            taken: permit,
        };
        let parts = held.take(|copied| {
            assert_eq!(
                budget.available_permits(),
                0,
                "the permit stays held while take runs"
            );
            copied.into_parts()
        });
        assert_eq!(parts, (key, text));
        assert_eq!(
            budget.available_permits(),
            1,
            "the permit returns once take finishes"
        );
    }

    #[test]
    fn a_closed_viewer_event_requires_a_valid_terminal_key() {
        let key = TerminalKey {
            id: NonZeroU32::MIN,
            made: OwnMade::from_nanos(60),
        };
        let valid = super::api::ToViewer {
            event: Some(super::to_viewer::Event::Closed(super::api::Closed {
                terminal: Some(key.said()),
            })),
        };
        assert!(matches!(
            super::to_viewer_heard(valid),
            Ok(super::ViewerEvent::Closed(heard)) if heard == key
        ));
        let missing = super::api::ToViewer {
            event: Some(super::to_viewer::Event::Closed(super::api::Closed {
                terminal: None,
            })),
        };
        assert!(super::to_viewer_heard(missing).is_err());
        let zero_id = super::api::ToViewer {
            event: Some(super::to_viewer::Event::Closed(super::api::Closed {
                terminal: Some(super::api::TerminalKey {
                    id: 0,
                    made_at: Some(prost_types::Timestamp {
                        seconds: 1,
                        nanos: 0,
                    }),
                }),
            })),
        };
        assert!(super::to_viewer_heard(zero_id).is_err());
    }

    #[test]
    fn luned_refuses_to_relay_a_viewer_past_the_most_it_relays_at_once() {
        let most = u32::try_from(RELAYED_MAX).unwrap();
        let held = RELAYED.try_acquire_many(most).unwrap();
        let tasks = crate::tasks::shared();
        let Err(refused) = tasks.block_on(relayed(tokio_stream::empty())) else {
            panic!("a viewer past the most is relayed");
        };
        let refused = Status::from(refused);
        assert_eq!(refused.code(), Code::ResourceExhausted, "{refused:?}");
        let said = format!("at most {RELAYED_MAX} viewers");
        assert!(refused.message().contains(&said), "{}", refused.message());
        drop(held);
    }

    fn wire_line(text: &str) -> super::api::Line {
        let glyphs = text
            .chars()
            .map(|ch| super::api::Glyph {
                shows: Some(super::api::glyph::Shows::Narrow(super::api::Narrow {
                    grapheme: ch.to_string(),
                })),
                style: None,
            })
            .collect();
        super::api::Line {
            glyphs,
            ending: super::api::Ending::Here.into(),
        }
    }

    fn wire_whole(key: TerminalKey, rows: &[&str]) -> super::api::ToViewer {
        let columns = u32::try_from(rows[0].len()).unwrap();
        let lines = rows.iter().map(|row| wire_line(row)).collect();
        super::api::ToViewer {
            event: Some(super::to_viewer::Event::Frame(super::api::Frame {
                terminal: Some(key.said()),
                size: Some(super::api::Size {
                    columns,
                    rows: u32::try_from(rows.len()).unwrap(),
                }),
                rows: Some(super::api::frame::Rows::Whole(super::api::Whole { lines })),
                ..super::api::Frame::default()
            })),
        }
    }

    fn wire_changed(
        key: TerminalKey,
        total_rows: u32,
        rows: &[(u32, &str)],
    ) -> super::api::ToViewer {
        let columns = u32::try_from(rows[0].1.len()).unwrap();
        let rows = rows
            .iter()
            .map(|(index, text)| super::api::Row {
                index: *index,
                line: Some(wire_line(text)),
            })
            .collect();
        super::api::ToViewer {
            event: Some(super::to_viewer::Event::Frame(super::api::Frame {
                terminal: Some(key.said()),
                size: Some(super::api::Size {
                    columns,
                    rows: total_rows,
                }),
                rows: Some(super::api::frame::Rows::Changed(super::api::Changed {
                    rows,
                })),
                ..super::api::Frame::default()
            })),
        }
    }

    #[test]
    fn typed_input_forwards_immediately_while_frame_budget_is_exhausted() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let key = TerminalKey {
                id: NonZeroU32::MIN,
                made: OwnMade::from_nanos(60),
            };
            let (outbox, inbox) = super::streams::boxes(super::SAID_MAX);
            let (hearing_tx, hearing_rx) = super::mpsc::channel(64);
            let (sending_tx, mut sending_rx) = super::mpsc::channel(super::SAID_MAX);
            let frame_budget = Arc::new(Semaphore::new(super::FRAMES_MAX));
            let copy_budget = Arc::new(Semaphore::new(super::COPIES_MAX));
            let (seen_tx, mut seen_rx) = super::mpsc::unbounded_channel();
            let reach = super::Reach::Mux {
                socket: std::path::PathBuf::from("/tmp/unused.sock"),
                runs_in: None,
            };

            let task_frames = Arc::clone(&frame_budget);
            let task_copies = Arc::clone(&copy_budget);
            let task = tokio::spawn(async move {
                let mut told = |seen| {
                    let _ = seen_tx.send(seen);
                };
                super::pump(
                    &reach,
                    inbox,
                    super::ReceiverStream::new(hearing_rx),
                    sending_tx,
                    &task_frames,
                    &task_copies,
                    &mut told,
                )
                .await
            });

            let mut held = Vec::new();
            for _ in 0..super::FRAMES_MAX {
                hearing_tx
                    .send(Ok(wire_whole(key, &["aa", "bb"])))
                    .await
                    .unwrap();
                let seen = seen_rx.recv().await.unwrap();
                let super::Seen::Frame(framed) = seen else {
                    panic!("expected frame");
                };
                held.push(framed);
            }
            assert_eq!(frame_budget.available_permits(), 0);

            hearing_tx
                .send(Ok(wire_changed(key, 2, &[(0, "c0")])))
                .await
                .unwrap();
            hearing_tx
                .send(Ok(wire_changed(key, 2, &[(1, "c1")])))
                .await
                .unwrap();
            hearing_tx
                .send(Ok(super::api::ToViewer {
                    event: Some(super::to_viewer::Event::Refused(super::api::Refused {
                        reason: "still responsive".to_owned(),
                    })),
                }))
                .await
                .unwrap();

            outbox.say(super::Saying::Typed(
                key,
                super::typed::Event::Paste(super::api::Paste {
                    text: "x".to_owned(),
                }),
                None,
            ));
            let mut showing = std::collections::BTreeSet::new();
            showing.insert(key);
            outbox.say(super::Saying::Showing(showing));

            let first_sent = lune_waits::awaited(
                "typed input must not stall behind exhausted frame_budget",
                sending_rx.recv(),
            )
            .await
            .unwrap();
            assert!(matches!(
                first_sent.event,
                Some(super::from_viewer::Event::Typed(_))
            ));
            let second_sent = lune_waits::awaited(
                "showing update must not stall behind exhausted frame_budget",
                sending_rx.recv(),
            )
            .await
            .unwrap();
            assert!(matches!(
                second_sent.event,
                Some(super::from_viewer::Event::Showing(_))
            ));

            let refused = lune_waits::awaited(
                "refused event must not stall behind exhausted frame_budget",
                seen_rx.recv(),
            )
            .await
            .unwrap();
            assert!(matches!(
                refused,
                super::Seen::Refused(reason) if reason == "still responsive"
            ));

            drop(held.pop());
            let coalesced = lune_waits::awaited(
                "coalesced frame delivers when a permit is released",
                seen_rx.recv(),
            )
            .await
            .unwrap();
            let super::Seen::Frame(framed) = coalesced else {
                panic!("expected coalesced frame");
            };
            let Rows::Changed(rows) = framed.frame().rows() else {
                panic!("expected coalesced changed rows");
            };
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].0, 0);
            assert_eq!(rows[1].0, 1);

            drop(outbox);
            frame_budget.close();
            copy_budget.close();
            let _ = task.await;
        });
    }

    #[test]
    fn pending_frames_coalesce_per_terminal_while_copied_and_closed_stay_functional() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let key_a = TerminalKey {
                id: NonZeroU32::new(1).unwrap(),
                made: OwnMade::from_nanos(60),
            };
            let key_b = TerminalKey {
                id: NonZeroU32::new(2).unwrap(),
                made: OwnMade::from_nanos(60),
            };
            let (outbox, inbox) = super::streams::boxes(super::SAID_MAX);
            let (hearing_tx, hearing_rx) = super::mpsc::channel(64);
            let (sending_tx, _sending_rx) = super::mpsc::channel(super::SAID_MAX);
            let frame_budget = Arc::new(Semaphore::new(super::FRAMES_MAX));
            let copy_budget = Arc::new(Semaphore::new(1));
            let (seen_tx, mut seen_rx) = super::mpsc::unbounded_channel();
            let reach = super::Reach::Mux {
                socket: std::path::PathBuf::from("/tmp/unused.sock"),
                runs_in: None,
            };

            let task_frames = Arc::clone(&frame_budget);
            let task_copies = Arc::clone(&copy_budget);
            let task = tokio::spawn(async move {
                let mut told = |seen| {
                    let _ = seen_tx.send(seen);
                };
                super::pump(
                    &reach,
                    inbox,
                    super::ReceiverStream::new(hearing_rx),
                    sending_tx,
                    &task_frames,
                    &task_copies,
                    &mut told,
                )
                .await
            });

            let mut held_frames = Vec::new();
            for _ in 0..super::FRAMES_MAX {
                hearing_tx
                    .send(Ok(wire_whole(key_a, &["aa", "bb"])))
                    .await
                    .unwrap();
                let super::Seen::Frame(framed) = seen_rx.recv().await.unwrap() else {
                    panic!("expected frame");
                };
                held_frames.push(framed);
            }

            hearing_tx
                .send(Ok(wire_changed(key_a, 2, &[(0, "a0")])))
                .await
                .unwrap();
            hearing_tx
                .send(Ok(wire_changed(key_b, 2, &[(1, "b1")])))
                .await
                .unwrap();
            hearing_tx
                .send(Ok(wire_changed(key_a, 2, &[(1, "a1")])))
                .await
                .unwrap();
            hearing_tx
                .send(Ok(super::api::ToViewer {
                    event: Some(super::to_viewer::Event::Closed(super::api::Closed {
                        terminal: Some(key_b.said()),
                    })),
                }))
                .await
                .unwrap();
            hearing_tx
                .send(Ok(super::api::ToViewer {
                    event: Some(super::to_viewer::Event::Copied(super::api::Copied {
                        terminal: Some(key_a.said()),
                        text: "first".to_owned(),
                    })),
                }))
                .await
                .unwrap();
            let super::Seen::Copied(held_copy) = lune_waits::awaited(
                "first copy delivers even while frame_budget is exhausted",
                seen_rx.recv(),
            )
            .await
            .unwrap() else {
                panic!("expected copy");
            };

            hearing_tx
                .send(Ok(super::api::ToViewer {
                    event: Some(super::to_viewer::Event::Copied(super::api::Copied {
                        terminal: Some(key_a.said()),
                        text: "second".to_owned(),
                    })),
                }))
                .await
                .unwrap();
            drop(held_copy);
            let super::Seen::Copied(second_copy) = lune_waits::awaited(
                "pending copy delivers once copy permit is released",
                seen_rx.recv(),
            )
            .await
            .unwrap() else {
                panic!("expected pending copy");
            };
            assert_eq!(second_copy.take(|c| c.into_parts().1).as_str(), "second");

            drop(held_frames.pop());
            let super::Seen::Frame(first_pending) =
                lune_waits::awaited("first pending frame delivers", seen_rx.recv())
                    .await
                    .unwrap()
            else {
                panic!("expected first pending frame");
            };
            assert_eq!(first_pending.frame().terminal(), key_a);
            let Rows::Changed(rows_a) = first_pending.frame().rows() else {
                panic!("expected coalesced rows for key_a");
            };
            assert_eq!(rows_a.len(), 2);

            drop(held_frames.pop());
            let super::Seen::Frame(second_pending) =
                lune_waits::awaited("second pending frame delivers", seen_rx.recv())
                    .await
                    .unwrap()
            else {
                panic!("expected second pending frame");
            };
            assert_eq!(second_pending.frame().terminal(), key_b);
            let Rows::Changed(rows_b) = second_pending.frame().rows() else {
                panic!("expected rows for key_b");
            };
            assert_eq!(rows_b.len(), 1);

            drop(outbox);
            frame_budget.close();
            copy_budget.close();
            let _ = task.await;
        });
    }

    #[test]
    fn pending_frames_bounds_distinct_terminals_across_permit_releases() {
        const PAUSED_CHECK: lune_waits::Span =
            lune_waits::Span::of(std::time::Duration::from_millis(50));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let terminal = |id: u32| TerminalKey {
                id: NonZeroU32::new(id).unwrap(),
                made: OwnMade::from_nanos(60),
            };
            let (outbox, inbox) = super::streams::boxes(super::SAID_MAX);
            let (hearing_tx, hearing_rx) = super::mpsc::channel(1);
            let (sending_tx, _sending_rx) = super::mpsc::channel(super::SAID_MAX);
            let frame_budget = Arc::new(Semaphore::new(super::FRAMES_MAX));
            let copy_budget = Arc::new(Semaphore::new(super::COPIES_MAX));
            let (seen_tx, mut seen_rx) = super::mpsc::unbounded_channel();
            let reach = super::Reach::Mux {
                socket: std::path::PathBuf::from("/tmp/unused.sock"),
                runs_in: None,
            };

            let task_frames = Arc::clone(&frame_budget);
            let task_copies = Arc::clone(&copy_budget);
            let task = tokio::spawn(async move {
                let mut told = |seen| {
                    let _ = seen_tx.send(seen);
                };
                super::pump(
                    &reach,
                    inbox,
                    super::ReceiverStream::new(hearing_rx),
                    sending_tx,
                    &task_frames,
                    &task_copies,
                    &mut told,
                )
                .await
            });

            let mut held = Vec::new();
            for index in 1..=u32::try_from(super::FRAMES_MAX).unwrap() {
                hearing_tx
                    .send(Ok(wire_whole(terminal(index), &["aa", "bb"])))
                    .await
                    .unwrap();
                let super::Seen::Frame(framed) = seen_rx.recv().await.unwrap() else {
                    panic!("expected frame");
                };
                held.push(framed);
            }

            let mut next_id = u32::try_from(super::FRAMES_MAX).unwrap() + 1;
            for _ in 0..super::COALESCED_MAX {
                hearing_tx
                    .send(Ok(wire_whole(terminal(next_id), &["aa", "bb"])))
                    .await
                    .unwrap();
                next_id += 1;
            }
            hearing_tx
                .send(Ok(wire_whole(terminal(next_id), &["aa", "bb"])))
                .await
                .unwrap();
            next_id += 1;

            lune_waits::through_async(
                PAUSED_CHECK,
                "hearing pauses once COALESCED_MAX distinct terminals are buffered",
                || hearing_tx.try_reserve().ok().map(|_| ()),
            )
            .await;

            let patience = lune_waits::Patience::begun();
            for _ in 0..(super::COALESCED_MAX * 2) {
                drop(held.pop());
                let super::Seen::Frame(framed) = patience
                    .awaited("releasing a permit pops one pending frame", seen_rx.recv())
                    .await
                    .unwrap()
                else {
                    panic!("expected frame");
                };
                held.push(framed);

                patience
                    .awaited(
                        "one slot opens in hearing after one pending frame pops",
                        hearing_tx.send(Ok(wire_whole(terminal(next_id), &["aa", "bb"]))),
                    )
                    .await
                    .unwrap();
                next_id += 1;

                lune_waits::through_async(
                    PAUSED_CHECK,
                    "hearing pauses again after one replacement terminal refills the cap",
                    || hearing_tx.try_reserve().ok().map(|_| ()),
                )
                .await;
            }

            drop(outbox);
            frame_budget.close();
            copy_budget.close();
            let _ = task.await;
        });
    }

    #[test]
    fn coalescing_rejects_mismatched_size_delta_over_pending_resize() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let key = TerminalKey {
                id: NonZeroU32::MIN,
                made: OwnMade::from_nanos(60),
            };
            let (outbox, inbox) = super::streams::boxes(super::SAID_MAX);
            let (hearing_tx, hearing_rx) = super::mpsc::channel(16);
            let (sending_tx, _sending_rx) = super::mpsc::channel(super::SAID_MAX);
            let frame_budget = Arc::new(Semaphore::new(super::FRAMES_MAX));
            let copy_budget = Arc::new(Semaphore::new(super::COPIES_MAX));
            let (seen_tx, mut seen_rx) = super::mpsc::unbounded_channel();
            let reach = super::Reach::Mux {
                socket: std::path::PathBuf::from("/tmp/unused.sock"),
                runs_in: None,
            };

            let task_frames = Arc::clone(&frame_budget);
            let task_copies = Arc::clone(&copy_budget);
            let task = tokio::spawn(async move {
                let mut told = |seen| {
                    let _ = seen_tx.send(seen);
                };
                super::pump(
                    &reach,
                    inbox,
                    super::ReceiverStream::new(hearing_rx),
                    sending_tx,
                    &task_frames,
                    &task_copies,
                    &mut told,
                )
                .await
            });

            let mut held = Vec::new();
            for _ in 0..super::FRAMES_MAX {
                hearing_tx
                    .send(Ok(wire_whole(key, &["aa", "bb"])))
                    .await
                    .unwrap();
                let super::Seen::Frame(framed) = seen_rx.recv().await.unwrap() else {
                    panic!("expected frame");
                };
                held.push(framed);
            }

            hearing_tx
                .send(Ok(wire_whole(key, &["aaa", "bbb", "ccc"])))
                .await
                .unwrap();
            hearing_tx
                .send(Ok(wire_changed(key, 2, &[(0, "xx")])))
                .await
                .unwrap();

            let ended =
                lune_waits::awaited("pump exits on mismatched-size delta during coalesce", task)
                    .await
                    .unwrap();
            let Ok(why) = ended else {
                panic!("expected protocol error, got Dropped");
            };
            assert!(why.contains("changes the rows of 3x3"), "{why}");

            drop(held);
            drop(outbox);
        });
    }

    struct LegacyOnlyMux {
        key: TerminalKey,
    }

    #[tonic::async_trait]
    impl lune_mux::api::mux_server::Mux for LegacyOnlyMux {
        type WatchStream = tokio_stream::Empty<Result<lune_mux::api::Watched, tonic::Status>>;
        type ShowStream =
            tokio_stream::Iter<std::vec::IntoIter<Result<lune_mux::api::ToViewer, tonic::Status>>>;

        async fn info(
            &self,
            _: tonic::Request<lune_mux::api::InfoRequest>,
        ) -> Result<tonic::Response<lune_mux::api::InfoResponse>, tonic::Status> {
            Ok(tonic::Response::new(lune_mux::api::InfoResponse {
                version: crate::release::VERSION.to_owned(),
                built: crate::release::built(),
                protocol: Some(lune_protocol::PROTOCOL),
                protocol_min: Some(lune_protocol::PROTOCOL_MIN),
            }))
        }

        async fn look(
            &self,
            _: tonic::Request<lune_mux::api::LookRequest>,
        ) -> Result<tonic::Response<lune_mux::api::Looked>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }

        async fn new_terminal(
            &self,
            _: tonic::Request<lune_mux::api::NewTerminalRequest>,
        ) -> Result<tonic::Response<lune_mux::api::NewTerminalResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }

        async fn list(
            &self,
            _: tonic::Request<lune_mux::api::ListRequest>,
        ) -> Result<tonic::Response<lune_mux::api::Listing>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }

        async fn watch(
            &self,
            _: tonic::Request<lune_mux::api::WatchRequest>,
        ) -> Result<tonic::Response<Self::WatchStream>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }

        async fn press(
            &self,
            _: tonic::Request<lune_mux::api::PressRequest>,
        ) -> Result<tonic::Response<lune_mux::api::PressResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }

        async fn close_terminal(
            &self,
            _: tonic::Request<lune_mux::api::CloseTerminalRequest>,
        ) -> Result<tonic::Response<lune_mux::api::CloseTerminalResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }

        async fn size_terminal(
            &self,
            _: tonic::Request<lune_mux::api::SizeTerminalRequest>,
        ) -> Result<tonic::Response<lune_mux::api::SizeTerminalResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }

        async fn tag_terminal(
            &self,
            _: tonic::Request<lune_mux::api::TagTerminalRequest>,
        ) -> Result<tonic::Response<lune_mux::api::TagTerminalResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }

        async fn dump(
            &self,
            _: tonic::Request<lune_mux::api::DumpRequest>,
        ) -> Result<tonic::Response<lune_mux::api::DumpResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }

        async fn read_rows(
            &self,
            _: tonic::Request<lune_mux::api::ReadRowsRequest>,
        ) -> Result<tonic::Response<lune_mux::api::ReadRowsResponse>, tonic::Status> {
            Err(tonic::Status::unimplemented("unused"))
        }

        async fn show(
            &self,
            _: tonic::Request<tonic::Streaming<lune_mux::api::FromViewer>>,
        ) -> Result<tonic::Response<Self::ShowStream>, tonic::Status> {
            let wire = wire_whole(self.key, &["ok"]);
            let bytes = prost::Message::encode_to_vec(&wire);
            let msg = prost::Message::decode(bytes.as_slice()).unwrap();
            Ok(tonic::Response::new(tokio_stream::iter(vec![Ok(msg)])))
        }
    }

    #[test]
    fn viewer_falls_back_to_legacy_mux_show_when_show_packed_is_unimplemented() {
        use tokio_stream::StreamExt as _;

        lune_protocol::stamp!();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("legacy-mux.sock");
            let listener = tokio::net::UnixListener::bind(&socket).unwrap();
            let key = TerminalKey {
                id: NonZeroU32::MIN,
                made: OwnMade::from_nanos(77),
            };
            let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
            let server = tokio::spawn(
                tonic::transport::Server::builder()
                    .add_service(lune_mux::api::mux_server::MuxServer::new(LegacyOnlyMux {
                        key,
                    }))
                    .serve_with_incoming_shutdown(
                        tokio_stream::wrappers::UnixListenerStream::new(listener),
                        async {
                            let _ = shutdown_rx.await;
                        },
                    ),
            );

            let reach = super::Reach::Mux {
                socket,
                runs_in: None,
            };
            let greeting = super::Greeting {
                foreground: None,
                background: None,
            };
            let (heard, _sending_tx) = super::hearing(&reach, greeting, None).await.unwrap();
            let super::Hearing::Mux(mut stream) = heard else {
                panic!("expected fallback to legacy Mux.Show stream");
            };
            let first = stream
                .next()
                .await
                .expect("stream yields frame")
                .expect("frame is ok");
            let super::ViewerEvent::Frame(frame) = super::to_viewer_heard(first).unwrap() else {
                panic!("expected frame event");
            };
            assert_eq!(frame.terminal(), key);
            assert_eq!(frame.size().get(), (2, 1));

            let _ = shutdown_tx.send(());
            let _ = server.await;
        });
    }
}

use std::path::PathBuf;
use std::sync::Arc;
use std::time::SystemTime;

use lune_protocol::program_resume::{TOKEN_VAR, TerminalResumes};
use lune_protocol::shell::Doing;
use lune_protocol::socket::Unreached;
use tokio::sync::{oneshot, watch};
use tonic::Status;

use crate::api;
use crate::asked::{
    AbsoluteCwd, Ends, Greeting, Launch, Opens, SHOWN_MAX, ShownKeys, Size, SpawnSpec, Tag,
    TerminalKey,
};
use crate::id::{ClientId, TerminalId};
use crate::leader::Leaders;
use crate::looker::Foreground;
use crate::panics::Shared;
use crate::program_resume::ResumeToken;
use crate::program_status::{EndedProgramStatuses, Snapshot as ProgramStatuses};
use crate::pty::{self, Pty};
use crate::resume_exec;
use crate::terminal::{self, Exit, Placing, TerminalSender, ViewerOut};

use model::{EndedOutcome, MetaMut, Model, Terminal};

#[cfg(test)]
mod bench;
#[cfg(test)]
mod frame_bench;
#[cfg(test)]
mod fuzz;

pub const TERMINALS_MAX: usize = lune_protocol::MUX_TERMINALS_MAX;

pub const CLIENTS_MAX: usize = 256;

const _: () = assert!(TERMINALS_MAX > 0);
const _: () = assert!(CLIENTS_MAX > 0);
const _: () = assert!(SHOWN_MAX > 0);
const _: () = assert!(SHOWN_MAX <= TERMINALS_MAX);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetaUpdate {
    Title(String),
    Cwd(AbsoluteCwd),
    Both { title: String, cwd: AbsoluteCwd },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterExit {
    Closed,
    Holds,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FinalMeta {
    pub title: Option<String>,
    pub cwd: Option<AbsoluteCwd>,
}

pub struct Mux {
    model: Shared<Model>,
    listing: watch::Sender<Listed>,
    leaders: Leaders,
    runtime_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Listed {
    Holds(api::Listing),
    Ended(Ending),
}

impl Listed {
    fn listing_mut(&mut self) -> &mut api::Listing {
        match self {
            Listed::Holds(listing) => listing,
            Listed::Ended(_) => unreachable!("an ended listing hears of no terminal"),
        }
    }

    fn held_mut(&mut self) -> &mut Vec<api::Terminal> {
        &mut self.listing_mut().terminals
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ending {
    Emptied,
    Unreached(Unreached),
}

impl Ending {
    #[must_use]
    pub fn said(&self) -> api::watched::Ended {
        let why = match self {
            Ending::Emptied => api::watched::ended::Why::Emptied(api::watched::Emptied {}),
            Ending::Unreached(unreached) => {
                let why = unreached.to_string();
                api::watched::ended::Why::Unreached(api::watched::Unreached { why })
            }
        };
        api::watched::Ended { why: Some(why) }
    }
}

#[must_use]
struct Reserved {
    mux: Arc<Mux>,
    key: Option<TerminalKey>,
}

impl Reserved {
    fn key(&self) -> TerminalKey {
        self.key.expect("active Reserved holds its TerminalKey")
    }

    fn start(self, opens: &Opens, tag: Tag, size: Size) -> Result<TerminalKey, Status> {
        let key = self.key();
        let started = spawned(&self.mux, key, tag, opens, size);
        self.place(started)
    }

    fn place(
        mut self,
        started: Result<(Terminal, Placing), Status>,
    ) -> Result<TerminalKey, Status> {
        let key = self.key.take().expect("Reserved is placed at most once");
        self.mux.place_terminal(key, started)
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.mux.unreserve_terminal(key.id);
        }
    }
}

#[must_use]
struct Asker {
    mux: Arc<Mux>,
    key: TerminalKey,
    waits: bool,
}

impl Asker {
    fn answered(mut self) -> TerminalKey {
        self.waits = false;
        self.key
    }
}

impl Drop for Asker {
    fn drop(&mut self) {
        if self.waits {
            self.mux.abandon_terminal(self.key);
        }
    }
}

impl Mux {
    #[cfg(test)]
    #[must_use]
    pub fn new() -> Arc<Mux> {
        Mux::serving(None)
    }

    #[must_use]
    pub fn serving(runtime_dir: Option<PathBuf>) -> Arc<Mux> {
        let (listing, _) = watch::channel(Listed::Holds(api::Listing::default()));
        let model = Shared::new(Model::new());
        Arc::new(Mux {
            model,
            listing,
            leaders: Leaders::new(),
            runtime_dir,
        })
    }

    pub fn watched(&self) -> watch::Receiver<Listed> {
        self.listing.subscribe()
    }

    pub fn leaders(&self) -> &Leaders {
        &self.leaders
    }

    pub fn end_if_unused(&self) {
        let mut model = self.model.write();
        if model.end_if_unused() {
            self.publish_ended(Ending::Emptied);
        }
    }

    pub fn end_unreached(&self, unreached: Unreached) -> Option<usize> {
        let mut model = self.model.write();
        let closed = model.end_unreached(unreached.clone())?;
        self.publish_ended(Ending::Unreached(unreached));
        Some(closed)
    }

    fn place_terminal(
        &self,
        key: TerminalKey,
        started: Result<(Terminal, Placing), Status>,
    ) -> Result<TerminalKey, Status> {
        self.change_terminal(key.id, |model| {
            let placed = model.place(key, started);
            let changed = placed.is_ok() || model.ended_state().is_some();
            (placed, changed)
        })
    }

    fn unreserve_terminal(&self, terminal: TerminalId) {
        let mut model = self.model.write();
        let placed_before = model.placed_up_to();
        if model.unreserve(terminal) {
            self.publish_ended(Ending::Emptied);
        } else if let (Some(before), Some(after)) = (placed_before, model.placed_up_to()) {
            assert!(before <= after, "placed_up_to watermark never decreases");
            if after != before {
                self.publish_placed_up_to(after);
            }
        }
    }

    fn abandon_terminal(&self, key: TerminalKey) {
        self.change_terminal(key.id, |model| ((), model.abandon(key)));
    }

    fn change_terminal<T>(
        &self,
        terminal: TerminalId,
        change: impl FnOnce(&mut Model) -> (T, bool),
    ) -> T {
        let mut model = self.model.write();
        let was_bounded = model.is_bounded();
        let placed_before = model.placed_up_to();
        let (answer, changed) = change(&mut model);
        if changed {
            let viewer_updates = model.settle();
            assert!(
                viewer_updates.is_empty(),
                "a change to terminal {terminal} moves no viewer count"
            );
            self.publish_terminal(&model, terminal, was_bounded);
        } else if let (Some(before), Some(after)) = (placed_before, model.placed_up_to()) {
            assert!(before <= after, "placed_up_to watermark never decreases");
            if after != before {
                self.publish_placed_up_to(after);
            }
        }
        assert!(
            model.is_settled(),
            "a change to terminal {terminal} is settled before the model is let go"
        );
        answer
    }

    fn change_viewers<T>(
        &self,
        when_ended: impl FnOnce(&Ending) -> T,
        change: impl FnOnce(&mut model::Holding) -> T,
    ) -> T {
        let mut model = self.model.write();
        let (changed, viewer_updates) = model.change_viewers(when_ended, change);
        if !viewer_updates.is_empty() {
            self.publish_viewers(&viewer_updates);
        }
        changed
    }

    fn publish_terminal(&self, model: &Model, terminal: TerminalId, was_bounded: bool) {
        if let Some(ending) = model.ended_state() {
            self.publish_ended(ending);
        } else if was_bounded || model.is_bounded() {
            self.publish_listed(model.listed());
        } else if let Some(entry) = model.terminal_said(terminal) {
            let placed_up_to = model
                .placed_up_to()
                .expect("a non-ended model has a placed_up_to watermark");
            self.publish_upsert(terminal, entry, placed_up_to);
        } else {
            let placed_up_to = model
                .placed_up_to()
                .expect("a non-ended model has a placed_up_to watermark");
            self.publish_remove(terminal, placed_up_to);
        }
    }

    fn publish_ended(&self, ending: Ending) {
        self.publish_listed(Listed::Ended(ending));
    }

    fn publish_listed(&self, listed: Listed) {
        self.listing.send_if_modified(|said| {
            if let (Listed::Holds(current), Listed::Holds(next)) = (&*said, &listed) {
                assert!(
                    current.placed_up_to <= next.placed_up_to,
                    "placed_up_to watermark never decreases"
                );
            }
            let modified = *said != listed;
            *said = listed;
            modified
        });
    }

    fn publish_placed_up_to(&self, placed_up_to: u32) {
        self.listing.send_if_modified(|said| {
            let listing = said.listing_mut();
            assert!(
                listing.placed_up_to <= placed_up_to,
                "placed_up_to watermark never decreases"
            );
            if listing.placed_up_to == placed_up_to {
                return false;
            }
            listing.placed_up_to = placed_up_to;
            true
        });
    }

    fn publish_upsert(&self, id: TerminalId, entry: api::Terminal, placed_up_to: u32) {
        self.listing.send_if_modified(|said| {
            let listing = said.listing_mut();
            assert!(
                listing.placed_up_to <= placed_up_to,
                "placed_up_to watermark never decreases"
            );
            let watermark_changed = listing.placed_up_to != placed_up_to;
            listing.placed_up_to = placed_up_to;
            let terminals = &mut listing.terminals;
            match listed_at(terminals, id) {
                Ok(index) if terminals[index] == entry => return watermark_changed,
                Ok(index) => terminals[index] = entry,
                Err(index) => terminals.insert(index, entry),
            }
            true
        });
    }

    fn publish_remove(&self, id: TerminalId, placed_up_to: u32) {
        self.listing.send_if_modified(|said| {
            let listing = said.listing_mut();
            assert!(
                listing.placed_up_to <= placed_up_to,
                "placed_up_to watermark never decreases"
            );
            listing.placed_up_to = placed_up_to;
            let terminals = &mut listing.terminals;
            let index = listed_at(terminals, id).expect("a removed terminal was listed");
            terminals.remove(index);
            true
        });
    }

    fn publish_viewers(&self, updates: &[(TerminalId, u32)]) {
        self.listing.send_if_modified(|said| {
            let terminals = said.held_mut();
            for &(id, count) in updates {
                let index = listed_at(terminals, id).expect("a viewed terminal is listed");
                model::said_running(&mut terminals[index]).viewers = count;
            }
            true
        });
    }

    pub async fn new_terminal(
        self: &Arc<Mux>,
        opens: Opens,
        tag: Tag,
        size: Size,
    ) -> Result<TerminalKey, Status> {
        let (reserved, asker) = self.reserve_terminal()?;
        let started = tokio::task::spawn_blocking(move || reserved.start(&opens, tag, size));
        let answer = started
            .await
            .map_err(|error| {
                Status::internal(format!("the terminal's start was not waited for: {error}"))
            })
            .and_then(|started| started);
        let reserved_key = asker.answered();
        let key = answer?;
        assert_eq!(key, reserved_key, "terminal {} is the one reserved", key.id);
        Ok(key)
    }

    fn reserve_terminal(self: &Arc<Mux>) -> Result<(Reserved, Asker), Status> {
        let key = self.model.write().reserve()?;
        let reserved = Reserved {
            mux: Arc::clone(self),
            key: Some(key),
        };
        let asker = Asker {
            mux: Arc::clone(self),
            key,
            waits: true,
        };
        Ok((reserved, asker))
    }

    pub fn close_terminal(&self, key: TerminalKey) -> Result<(), Status> {
        self.change_terminal(key.id, |model| {
            if let Err(refusal) = model.terminal(key) {
                return (Err(refusal), false);
            }
            let closed = model.close_placed(key.id);
            assert!(closed, "checked terminal {} closes", key.id);
            (Ok(()), true)
        })
    }

    pub fn size_terminal(&self, key: TerminalKey, size: Size) -> Result<(), Status> {
        self.change_terminal_by_key(key, |model| model.size_terminal(key, size))
    }

    fn change_terminal_by_key(
        &self,
        key: TerminalKey,
        change: impl FnOnce(&mut Model) -> Result<bool, Status>,
    ) -> Result<(), Status> {
        self.change_terminal(key.id, |model| match change(model) {
            Ok(changed) => (Ok(()), changed),
            Err(refusal) => (Err(refusal), false),
        })
    }

    pub fn terminal(&self, key: TerminalKey) -> Result<TerminalSender, Status> {
        Ok(self.model.read().terminal(key)?.sender())
    }

    pub fn view(
        &self,
        greeting: Greeting,
        out: ViewerOut,
        gone: oneshot::Sender<()>,
    ) -> Result<ClientId, Status> {
        self.change_viewers(
            |ending| Err(model::ending_status(ending)),
            |holding| holding.view(greeting, out, gone),
        )
    }

    pub fn show(&self, client: ClientId, keys: &ShownKeys) -> Result<Vec<Status>, Status> {
        self.change_viewers(
            |_| Err(model::no_client(client)),
            |holding| holding.show(client, keys),
        )
    }

    pub fn typed(
        &self,
        client: ClientId,
        terminal: TerminalKey,
        seq: Option<std::num::NonZeroU64>,
    ) -> Result<TerminalSender, Status> {
        self.model.read().typed(client, terminal, seq)
    }

    pub fn unview(&self, client: ClientId) {
        self.change_viewers(|_| {}, |holding| holding.unview(client));
    }

    fn wait_for_changes_under_way_to_publish(&self) {
        drop(self.model.read());
    }

    pub fn listing(&self) -> api::Listing {
        self.wait_for_changes_under_way_to_publish();
        match &*self.listing.borrow() {
            Listed::Holds(listing) => listing.clone(),
            Listed::Ended(_) => api::Listing::default(),
        }
    }

    pub fn lost(&self, terminal: TerminalId) {
        self.change_terminal(terminal, |model| ((), model.close_placed(terminal)));
    }

    fn change_terminal_meta_by_id(
        &self,
        terminal: TerminalId,
        change: impl FnOnce(&mut MetaMut<'_>),
    ) {
        self.change_terminal(terminal, |model| {
            ((), model.mutate_meta_by_id(terminal, change))
        });
    }

    pub fn titled(&self, terminal: TerminalId, update: MetaUpdate) {
        self.change_terminal_meta_by_id(terminal, |meta| match update {
            MetaUpdate::Title(title) => meta.set_title(title),
            MetaUpdate::Cwd(cwd) => meta.set_cwd(cwd),
            MetaUpdate::Both { title, cwd } => {
                meta.set_title(title);
                meta.set_cwd(cwd);
            }
        });
    }

    pub fn looked(&self, terminal: TerminalId, foreground: Option<Foreground>, ran: Option<Doing>) {
        self.change_terminal_meta_by_id(terminal, |meta| meta.set_looked(foreground, ran));
    }

    pub fn program_statuses(&self, terminal: TerminalId, statuses: ProgramStatuses) {
        self.change_terminal_meta_by_id(terminal, |meta| meta.set_program_statuses(statuses));
    }

    pub fn program_resumes(&self, terminal: TerminalId, resumes: Option<TerminalResumes>) {
        self.change_terminal_meta_by_id(terminal, |meta| meta.set_program_resumes(resumes));
    }

    pub fn input_seen(&self, terminal: TerminalId, at: SystemTime) {
        self.change_terminal_meta_by_id(terminal, |meta| meta.set_last_input_at(at));
    }

    pub fn ended(
        &self,
        terminal: TerminalId,
        exit: Exit,
        statuses: EndedProgramStatuses,
        final_meta: FinalMeta,
    ) -> AfterExit {
        self.change_terminal(terminal, |model| {
            match model.ended(terminal, exit, statuses, final_meta) {
                EndedOutcome::Missing => (AfterExit::Closed, false),
                EndedOutcome::Closed => (AfterExit::Closed, true),
                EndedOutcome::Held => (AfterExit::Holds, true),
                EndedOutcome::AlreadyEnded => (AfterExit::Holds, false),
            }
        })
    }
}

fn listed_at(terminals: &[api::Terminal], id: TerminalId) -> Result<usize, usize> {
    let id = id.said();
    terminals.binary_search_by_key(&id, |terminal| {
        terminal.key.expect("a listed terminal has its key").id
    })
}

mod model {
    use std::collections::{BTreeMap, BTreeSet};
    use std::time::SystemTime;

    use lune_protocol::made::Made;
    use lune_protocol::program_resume::TerminalResumes;
    use lune_protocol::program_status::bound_fair;
    use lune_protocol::shell::Doing;
    use lune_protocol::socket::Unreached;
    use lune_protocol::{LISTING_CHILDREN_BYTES_MAX, LISTING_RESUMES_BYTES_MAX};
    use prost::Message as _;
    use tokio::sync::mpsc::error::TrySendError;
    use tokio::sync::oneshot;
    use tonic::Status;

    use super::{CLIENTS_MAX, Ending, FinalMeta, Listed, TERMINALS_MAX};
    use crate::api;
    use crate::asked::{
        AbsoluteCwd, ClientSessionId, Colours, Ends, Greeting, SHOWN_MAX, ShownKeys, Size, Tag,
        TerminalKey,
    };
    use crate::id::{Arrival, ClientId, TerminalId};
    use crate::looker::Foreground;
    use crate::process::ProcessId;
    use crate::program_status::{EndedProgramStatuses, Snapshot as ProgramStatuses};
    use crate::terminal::{
        Exit, Placing, TerminalControl, TerminalSender, Viewer, ViewerOut, Wanted,
    };

    pub(super) enum Model {
        Holds(Holding),
        Ended(Ending),
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum EndedOutcome {
        Missing,
        Closed,
        Held,
        AlreadyEnded,
    }

    type ShownBy = BTreeMap<TerminalKey, BTreeMap<ClientId, Arrival>>;

    #[derive(Default)]
    pub(super) struct Holding {
        terminals: Terminals,
        viewers: Viewers,
        by_terminal: ShownBy,
        dirty: BTreeSet<TerminalKey>,
    }

    #[derive(Default)]
    struct Terminals {
        last: Option<TerminalId>,
        placed: Option<TerminalId>,
        slots: Slots,
        total_children_bytes: usize,
        total_resumes_bytes: usize,
    }

    #[derive(Default)]
    struct Viewers {
        last_client: Option<ClientId>,
        last_arrival: Option<Arrival>,
        viewing: BTreeMap<ClientId, Viewing>,
    }

    enum PendingSlot {
        Starting,
        Abandoned,
    }

    enum Slot {
        Starting,
        Abandoned,
        Placed(Box<Terminal>),
    }

    struct ActiveSlots(BTreeMap<TerminalId, Slot>);

    impl ActiveSlots {
        fn from_placed(
            pending: BTreeMap<TerminalId, PendingSlot>,
            placed_id: TerminalId,
            terminal: Box<Terminal>,
        ) -> ActiveSlots {
            let mut active: BTreeMap<TerminalId, Slot> = pending
                .into_iter()
                .map(|(id, slot)| {
                    let slot = match slot {
                        PendingSlot::Starting => Slot::Starting,
                        PendingSlot::Abandoned => Slot::Abandoned,
                    };
                    (id, slot)
                })
                .collect();
            let previous = active.insert(placed_id, Slot::Placed(terminal));
            assert!(
                matches!(previous, Some(Slot::Starting)),
                "placed terminal {placed_id} transitions from Starting"
            );
            ActiveSlots(active)
        }

        fn try_from_pending(pending: BTreeMap<TerminalId, PendingSlot>) -> Option<ActiveSlots> {
            if pending.is_empty() {
                return None;
            }
            let active = pending
                .into_iter()
                .map(|(id, slot)| {
                    let slot = match slot {
                        PendingSlot::Starting => Slot::Starting,
                        PendingSlot::Abandoned => Slot::Abandoned,
                    };
                    (id, slot)
                })
                .collect();
            Some(ActiveSlots(active))
        }

        fn len(&self) -> usize {
            self.0.len()
        }

        fn get(&self, id: TerminalId) -> Option<&Slot> {
            self.0.get(&id)
        }

        fn get_mut(&mut self, id: TerminalId) -> Option<&mut Slot> {
            self.0.get_mut(&id)
        }

        fn insert_starting(&mut self, id: TerminalId) {
            let previous = self.0.insert(id, Slot::Starting);
            assert!(previous.is_none(), "terminal {id} is new");
        }

        fn iter(&self) -> impl Iterator<Item = (&TerminalId, &Slot)> {
            self.0.iter()
        }

        fn last_id(&self) -> Option<TerminalId> {
            self.0.last_key_value().map(|(&id, _)| id)
        }

        fn take_slot(mut self, id: TerminalId) -> (Option<Slot>, Option<ActiveSlots>) {
            let removed = self.0.remove(&id);
            let remaining = (!self.0.is_empty()).then_some(self);
            (removed, remaining)
        }

        fn into_placed(self) -> impl Iterator<Item = Box<Terminal>> {
            self.0.into_values().filter_map(|slot| match slot {
                Slot::Placed(terminal) => Some(terminal),
                Slot::Starting | Slot::Abandoned => None,
            })
        }
    }

    enum Slots {
        WaitingFirst(BTreeMap<TerminalId, PendingSlot>),
        Active(ActiveSlots),
    }

    impl Default for Slots {
        fn default() -> Self {
            Slots::WaitingFirst(BTreeMap::new())
        }
    }

    impl Slots {
        fn len(&self) -> usize {
            match self {
                Slots::WaitingFirst(pending) => pending.len(),
                Slots::Active(active) => active.len(),
            }
        }

        fn last_id(&self) -> Option<TerminalId> {
            match self {
                Slots::WaitingFirst(pending) => pending.last_key_value().map(|(&id, _)| id),
                Slots::Active(active) => active.last_id(),
            }
        }

        fn lowest_starting(&self) -> Option<TerminalId> {
            match self {
                Slots::WaitingFirst(pending) => pending
                    .iter()
                    .find_map(|(&id, slot)| matches!(slot, PendingSlot::Starting).then_some(id)),
                Slots::Active(active) => active
                    .iter()
                    .find_map(|(&id, slot)| matches!(slot, Slot::Starting).then_some(id)),
            }
        }

        fn insert_starting(&mut self, id: TerminalId) {
            match self {
                Slots::WaitingFirst(pending) => {
                    let previous = pending.insert(id, PendingSlot::Starting);
                    assert!(previous.is_none(), "terminal {id} is new");
                }
                Slots::Active(active) => active.insert_starting(id),
            }
        }

        fn end_first_wait(self) -> Option<Slots> {
            match self {
                Slots::WaitingFirst(pending) => {
                    ActiveSlots::try_from_pending(pending).map(Slots::Active)
                }
                Slots::Active(active) => Some(Slots::Active(active)),
            }
        }

        fn unreserve(self, id: TerminalId) -> Option<Slots> {
            match self {
                Slots::WaitingFirst(mut pending) => {
                    pending.remove(&id);
                    Some(Slots::WaitingFirst(pending))
                }
                Slots::Active(active) => match active.get(id) {
                    Some(Slot::Starting | Slot::Abandoned) => {
                        let (removed, remaining) = active.take_slot(id);
                        assert!(matches!(removed, Some(Slot::Starting | Slot::Abandoned)));
                        remaining.map(Slots::Active)
                    }
                    Some(Slot::Placed(_)) | None => Some(Slots::Active(active)),
                },
            }
        }

        fn remove_placed(self, id: TerminalId) -> (Option<Box<Terminal>>, Option<Slots>) {
            match self {
                Slots::WaitingFirst(pending) => (None, Some(Slots::WaitingFirst(pending))),
                Slots::Active(active) => {
                    if !matches!(active.get(id), Some(Slot::Placed(_))) {
                        return (None, Some(Slots::Active(active)));
                    }
                    let (removed, remaining) = active.take_slot(id);
                    let Some(Slot::Placed(terminal)) = removed else {
                        unreachable!("checked placed slot above");
                    };
                    (Some(terminal), remaining.map(Slots::Active))
                }
            }
        }

        fn place(
            self,
            id: TerminalId,
            terminal: Box<Terminal>,
        ) -> Result<Slots, (Option<Slots>, Status)> {
            match self {
                Slots::WaitingFirst(mut pending) => {
                    match pending.get(&id).expect("a reserved terminal has its slot") {
                        PendingSlot::Starting => Ok(Slots::Active(ActiveSlots::from_placed(
                            pending, id, terminal,
                        ))),
                        PendingSlot::Abandoned => {
                            pending.remove(&id);
                            Err((
                                Some(Slots::WaitingFirst(pending)),
                                Status::cancelled(format!(
                                    "terminal {id}'s asker went before it was placed"
                                )),
                            ))
                        }
                    }
                }
                Slots::Active(mut active) => {
                    match active
                        .get_mut(id)
                        .expect("a reserved terminal has its slot")
                    {
                        slot @ Slot::Starting => {
                            *slot = Slot::Placed(terminal);
                            Ok(Slots::Active(active))
                        }
                        Slot::Abandoned => {
                            let (removed, remaining) = active.take_slot(id);
                            assert!(matches!(removed, Some(Slot::Abandoned)));
                            Err((
                                remaining.map(Slots::Active),
                                Status::cancelled(format!(
                                    "terminal {id}'s asker went before it was placed"
                                )),
                            ))
                        }
                        Slot::Placed(_) => unreachable!("terminal {id} is placed once"),
                    }
                }
            }
        }
    }

    pub(super) struct Terminal {
        key: TerminalKey,
        tag: Tag,
        size: Size,
        title: String,
        cwd: AbsoluteCwd,
        program: Program,
        control: TerminalControl,
        said: api::Terminal,
        children_bytes: usize,
        resumes_bytes: usize,
    }

    enum Program {
        Runs {
            pid: ProcessId,
            ends: Ends,
            foreground: Option<Foreground>,
            ran: Option<Doing>,
            statuses: ProgramStatuses,
            resumes: Option<Box<TerminalResumes>>,
            viewers: u32,
            last_input_at: Option<SystemTime>,
        },
        Ended {
            exit: Exit,
            statuses: EndedProgramStatuses,
        },
    }

    struct ViewerShows {
        runs_in: Option<TerminalKey>,
        shows: BTreeMap<TerminalKey, Arrival>,
    }

    impl ViewerShows {
        fn new(runs_in: Option<TerminalKey>) -> ViewerShows {
            ViewerShows {
                runs_in,
                shows: BTreeMap::new(),
            }
        }

        fn replace(
            &mut self,
            keys: &ShownKeys,
            mut map_key: impl FnMut(TerminalKey, Option<Arrival>) -> Result<Arrival, Status>,
        ) -> Result<(Vec<Status>, BTreeMap<TerminalKey, Arrival>), Status> {
            if let Some(runs_in) = self.runs_in
                && keys.contains(&runs_in)
            {
                return Err(Status::failed_precondition(format!(
                    "the viewer runs in terminal {}, and never shows itself",
                    runs_in.id
                )));
            }
            let mut now = BTreeMap::new();
            let mut gone = Vec::new();
            for &key in keys.iter() {
                match map_key(key, self.shows.get(&key).copied()) {
                    Ok(came) => {
                        now.insert(key, came);
                    }
                    Err(refusal) => gone.push(refusal),
                }
            }
            assert_eq!(now.len() + gone.len(), keys.len());
            assert!(now.len() <= SHOWN_MAX);
            let previous = std::mem::replace(&mut self.shows, now);
            Ok((gone, previous))
        }

        fn remove(&mut self, key: &TerminalKey) -> bool {
            self.shows.remove(key).is_some()
        }

        fn contains(&self, key: &TerminalKey) -> bool {
            self.shows.contains_key(key)
        }

        fn iter(&self) -> impl Iterator<Item = (&TerminalKey, &Arrival)> {
            self.shows.iter()
        }
    }

    struct Viewing {
        out: ViewerOut,
        colours: Colours,
        scroll_frames: bool,
        client_session_id: Option<ClientSessionId>,
        shows: ViewerShows,
        _gone: oneshot::Sender<()>,
    }

    pub(super) struct MetaMut<'a> {
        terminal: &'a mut Terminal,
        modified: bool,
    }

    pub(super) fn mutate_meta(
        terminal: &mut Terminal,
        change: impl FnOnce(&mut MetaMut<'_>),
    ) -> bool {
        let mut meta = MetaMut {
            terminal,
            modified: false,
        };
        change(&mut meta);
        meta.modified
    }

    fn normalize_statuses(statuses: Option<api::ProgramStatuses>) -> Option<api::ProgramStatuses> {
        statuses.filter(|s| s.root.is_some() || !s.children.is_empty())
    }

    fn normalize_ended_statuses(
        statuses: Option<api::EndedProgramStatuses>,
    ) -> Option<api::EndedProgramStatuses> {
        statuses.filter(|s| s.root.is_some() || !s.children.is_empty())
    }

    pub(super) fn said_running(said: &mut api::Terminal) -> &mut api::Running {
        match &mut said.program {
            Some(api::terminal::Program::Runs(runs)) => runs,
            Some(api::terminal::Program::Ended(_)) | None => {
                unreachable!("a running terminal is said to run")
            }
        }
    }

    fn child_bytes(child: &impl prost::Message) -> usize {
        child.encoded_len().saturating_add(16)
    }

    fn record_bytes(record: &api::ResumeRecord) -> usize {
        record.encoded_len().saturating_add(16)
    }

    fn children_bytes_of(statuses: Option<&api::ProgramStatuses>) -> usize {
        statuses.map_or(0, |statuses| {
            statuses.children.iter().map(child_bytes).sum()
        })
    }

    fn ended_children_bytes_of(statuses: Option<&api::EndedProgramStatuses>) -> usize {
        statuses.map_or(0, |statuses| {
            statuses.children.iter().map(child_bytes).sum()
        })
    }

    fn resumes_bytes_of(resumes: Option<&api::TerminalResumes>) -> usize {
        resumes.map_or(0, |resumes| {
            let records = resumes.chosen.iter().chain(&resumes.others);
            records.map(record_bytes).sum()
        })
    }

    impl MetaMut<'_> {
        pub(super) fn set_title(&mut self, title: String) {
            if matches!(self.terminal.program, Program::Runs { .. }) && self.terminal.title != title
            {
                self.terminal.title = title;
                self.terminal.said.title.clone_from(&self.terminal.title);
                self.modified = true;
            }
        }

        pub(super) fn set_cwd(&mut self, cwd: AbsoluteCwd) {
            if matches!(self.terminal.program, Program::Runs { .. }) && self.terminal.cwd != cwd {
                self.terminal.cwd = cwd;
                self.terminal
                    .cwd
                    .as_str()
                    .clone_into(&mut self.terminal.said.cwd);
                self.modified = true;
            }
        }

        pub(super) fn set_looked(&mut self, foreground: Option<Foreground>, ran: Option<Doing>) {
            let Program::Runs {
                foreground: was,
                ran: said,
                ..
            } = &mut self.terminal.program
            else {
                return;
            };
            if *was == foreground && *said == ran {
                return;
            }
            (*was, *said) = (foreground, ran);
            let runs = said_running(&mut self.terminal.said);
            runs.foreground = was.as_ref().map(Foreground::said);
            runs.ran = said.as_ref().map(Doing::to_mux);
            self.modified = true;
        }

        pub(super) fn set_program_statuses(&mut self, statuses: ProgramStatuses) {
            let Program::Runs { statuses: was, .. } = &mut self.terminal.program else {
                return;
            };
            if *was == statuses {
                return;
            }
            *was = statuses;
            let said_statuses = normalize_statuses(was.to_mux());
            self.terminal.children_bytes = children_bytes_of(said_statuses.as_ref());
            said_running(&mut self.terminal.said).statuses = said_statuses;
            self.modified = true;
        }

        pub(super) fn set_program_resumes(&mut self, resumes: Option<TerminalResumes>) {
            let Program::Runs { resumes: was, .. } = &mut self.terminal.program else {
                return;
            };
            let resumes = resumes.map(Box::new);
            if *was == resumes {
                return;
            }
            *was = resumes;
            let said_resumes = was.as_deref().map(TerminalResumes::to_mux);
            self.terminal.resumes_bytes = resumes_bytes_of(said_resumes.as_ref());
            said_running(&mut self.terminal.said).resumes = said_resumes;
            self.modified = true;
        }

        pub(super) fn set_last_input_at(&mut self, at: SystemTime) {
            let Program::Runs {
                last_input_at: was, ..
            } = &mut self.terminal.program
            else {
                return;
            };
            if *was == Some(at) {
                return;
            }
            *was = Some(at);
            said_running(&mut self.terminal.said).last_input_at = Some(at.into());
            self.modified = true;
        }
    }

    impl Terminal {
        pub(super) fn running(
            key: TerminalKey,
            tag: Tag,
            size: Size,
            cwd: AbsoluteCwd,
            pid: ProcessId,
            ends: Ends,
            control: TerminalControl,
        ) -> Terminal {
            let said = api::Terminal {
                key: Some(key.said()),
                tag: tag.said(),
                size: Some(size.said()),
                title: String::new(),
                cwd: cwd.as_str().to_owned(),
                program: Some(api::terminal::Program::Runs(api::Running {
                    pid: pid.get(),
                    foreground: None,
                    ran: None,
                    resumes: None,
                    statuses: None,
                    viewers: 0,
                    last_input_at: None,
                })),
            };
            Terminal {
                key,
                tag,
                size,
                title: String::new(),
                cwd,
                program: Program::Runs {
                    pid,
                    ends,
                    foreground: None,
                    ran: None,
                    statuses: ProgramStatuses::default(),
                    resumes: None,
                    viewers: 0,
                    last_input_at: None,
                },
                control,
                said,
                children_bytes: 0,
                resumes_bytes: 0,
            }
        }

        pub(super) fn sender(&self) -> TerminalSender {
            self.control.sender()
        }

        pub(super) fn set_size(&mut self, size: Size) -> bool {
            if self.size == size {
                return false;
            }
            self.size = size;
            self.said.size = Some(size.said());
            true
        }

        fn rebuild_said(&mut self) {
            let (program, children_cost, resumes_cost) = match &self.program {
                Program::Runs {
                    pid,
                    foreground,
                    ran,
                    statuses,
                    resumes,
                    viewers,
                    last_input_at,
                    ..
                } => {
                    let foreground = foreground.as_ref().map(Foreground::said);
                    let ran = ran.as_ref().map(Doing::to_mux);
                    let resumes = resumes.as_deref().map(TerminalResumes::to_mux);
                    let resumes_cost = resumes_bytes_of(resumes.as_ref());
                    let said_statuses = normalize_statuses(statuses.to_mux());
                    let children_cost = children_bytes_of(said_statuses.as_ref());
                    let last_input_at = last_input_at.map(Into::into);
                    let program = api::terminal::Program::Runs(api::Running {
                        pid: pid.get(),
                        foreground,
                        ran,
                        resumes,
                        statuses: said_statuses,
                        viewers: *viewers,
                        last_input_at,
                    });
                    (program, children_cost, resumes_cost)
                }
                Program::Ended { exit, statuses } => {
                    let mut ended = exit.said();
                    ended.statuses = normalize_ended_statuses(statuses.to_ended_mux());
                    let children_cost = ended_children_bytes_of(ended.statuses.as_ref());
                    (api::terminal::Program::Ended(ended), children_cost, 0)
                }
            };
            self.children_bytes = children_cost;
            self.resumes_bytes = resumes_cost;
            self.said = api::Terminal {
                key: Some(self.key.said()),
                tag: self.tag.said(),
                size: Some(self.size.said()),
                title: self.title.clone(),
                cwd: self.cwd.as_str().to_owned(),
                program: Some(program),
            };
        }
    }

    impl Model {
        pub(super) fn new() -> Model {
            Model::Holds(Holding::default())
        }

        pub(super) fn is_bounded(&self) -> bool {
            match self {
                Model::Holds(holding) => holding.terminals.is_bounded(),
                Model::Ended(_) => false,
            }
        }

        pub(super) fn ended_state(&self) -> Option<Ending> {
            match self {
                Model::Holds(_) => None,
                Model::Ended(ending) => Some(ending.clone()),
            }
        }

        pub(super) fn placed_up_to(&self) -> Option<u32> {
            match self {
                Model::Holds(holding) => Some(holding.terminals.placed_up_to()),
                Model::Ended(_) => None,
            }
        }

        pub(super) fn terminal_said(&self, id: TerminalId) -> Option<api::Terminal> {
            let Model::Holds(holding) = self else {
                return None;
            };
            holding.terminals.placed_get(id).map(|t| t.said.clone())
        }

        pub(super) fn settle(&mut self) -> Vec<(TerminalId, u32)> {
            match self {
                Model::Holds(holding) => holding.settle(),
                Model::Ended(_) => Vec::new(),
            }
        }

        pub(super) fn is_settled(&self) -> bool {
            match self {
                Model::Holds(holding) => holding.dirty.is_empty(),
                Model::Ended(_) => true,
            }
        }

        pub(super) fn change_viewers<T>(
            &mut self,
            when_ended: impl FnOnce(&Ending) -> T,
            change: impl FnOnce(&mut Holding) -> T,
        ) -> (T, Vec<(TerminalId, u32)>) {
            match self {
                Model::Holds(holding) => {
                    let changed = change(holding);
                    let viewer_updates = holding.settle();
                    (changed, viewer_updates)
                }
                Model::Ended(ending) => (when_ended(ending), Vec::new()),
            }
        }

        pub(super) fn listed(&self) -> Listed {
            match self {
                Model::Holds(holding) => Listed::Holds(holding.terminals.listing()),
                Model::Ended(ending) => Listed::Ended(ending.clone()),
            }
        }

        pub(super) fn size_terminal(
            &mut self,
            key: TerminalKey,
            size: Size,
        ) -> Result<bool, Status> {
            let Model::Holds(holding) = self else {
                return Err(unmade(key));
            };
            let found = holding
                .terminals
                .placed_mut(key.id)
                .filter(|found| found.key == key)
                .ok_or_else(|| unmade(key))?;
            if found.set_size(size) {
                holding.dirty.insert(key);
                Ok(true)
            } else {
                Ok(false)
            }
        }

        pub(super) fn mutate_meta_by_id(
            &mut self,
            id: TerminalId,
            change: impl FnOnce(&mut MetaMut<'_>),
        ) -> bool {
            let Model::Holds(holding) = self else {
                return false;
            };
            holding.terminals.mutate_meta_by_id(id, change)
        }

        fn holding(&mut self) -> Result<&mut Holding, Status> {
            match self {
                Model::Holds(holding) => Ok(holding),
                Model::Ended(ending) => Err(ending_status(ending)),
            }
        }

        pub(super) fn reserve(&mut self) -> Result<TerminalKey, Status> {
            let holding = self.holding()?;
            refuse_if_full(holding.terminals.slots.len(), TERMINALS_MAX, "terminals")?;
            let made = made_now()?;
            let id = TerminalId::next(&mut holding.terminals.last);
            holding.terminals.slots.insert_starting(id);
            assert!(holding.terminals.slots.len() <= TERMINALS_MAX);
            Ok(TerminalKey { id, made })
        }

        pub(super) fn place(
            &mut self,
            key: TerminalKey,
            spawned: Result<(Terminal, Placing), Status>,
        ) -> Result<TerminalKey, Status> {
            let (terminal, placing) = match spawned {
                Ok(started) => started,
                Err(refusal) => {
                    self.unreserve(key.id);
                    return Err(refusal);
                }
            };
            let holding = self.holding()?;
            assert_eq!(terminal.key, key, "terminal {} is placed as itself", key.id);
            let added_children = terminal.children_bytes;
            let added_resumes = terminal.resumes_bytes;
            let slots = std::mem::take(&mut holding.terminals.slots);
            match slots.place(key.id, Box::new(terminal)) {
                Ok(next) => {
                    holding.terminals.slots = next;
                    holding.terminals.placed = Some(
                        holding
                            .terminals
                            .placed
                            .map_or(key.id, |placed| placed.max(key.id)),
                    );
                    holding.terminals.total_children_bytes = holding
                        .terminals
                        .total_children_bytes
                        .checked_add(added_children)
                        .expect("total children bytes fits usize");
                    holding.terminals.total_resumes_bytes = holding
                        .terminals
                        .total_resumes_bytes
                        .checked_add(added_resumes)
                        .expect("total resumes bytes fits usize");
                    holding.dirty.insert(key);
                    placing.placed();
                    Ok(key)
                }
                Err((Some(next), refusal)) => {
                    holding.terminals.slots = next;
                    Err(refusal)
                }
                Err((None, refusal)) => {
                    *self = Model::Ended(Ending::Emptied);
                    Err(refusal)
                }
            }
        }

        pub(super) fn abandon(&mut self, key: TerminalKey) -> bool {
            let Model::Holds(holding) = self else {
                return false;
            };
            match &mut holding.terminals.slots {
                Slots::WaitingFirst(pending) => {
                    let Some(slot) = pending.get_mut(&key.id) else {
                        return false;
                    };
                    match slot {
                        PendingSlot::Starting => {
                            *slot = PendingSlot::Abandoned;
                            false
                        }
                        PendingSlot::Abandoned => {
                            unreachable!("terminal {} is abandoned once", key.id)
                        }
                    }
                }
                Slots::Active(active) => {
                    let Some(slot) = active.get_mut(key.id) else {
                        return false;
                    };
                    match slot {
                        Slot::Starting => {
                            *slot = Slot::Abandoned;
                            false
                        }
                        Slot::Abandoned => {
                            unreachable!("terminal {} is abandoned once", key.id)
                        }
                        Slot::Placed(placed) => {
                            assert_eq!(placed.key, key, "terminal {} keeps its key", key.id);
                            let closed = self.close_placed(key.id);
                            assert!(closed, "placed terminal {} closes", key.id);
                            true
                        }
                    }
                }
            }
        }

        pub(super) fn unreserve(&mut self, terminal: TerminalId) -> bool {
            let Model::Holds(holding) = self else {
                return false;
            };
            let slots = std::mem::take(&mut holding.terminals.slots);
            if let Some(next) = slots.unreserve(terminal) {
                holding.terminals.slots = next;
                false
            } else {
                *self = Model::Ended(Ending::Emptied);
                true
            }
        }

        pub(super) fn end_if_unused(&mut self) -> bool {
            let Model::Holds(holding) = self else {
                return false;
            };
            let slots = std::mem::take(&mut holding.terminals.slots);
            if let Some(next) = slots.end_first_wait() {
                holding.terminals.slots = next;
                false
            } else {
                *self = Model::Ended(Ending::Emptied);
                true
            }
        }

        pub(super) fn end_unreached(&mut self, unreached: Unreached) -> Option<usize> {
            if matches!(self, Model::Ended(_)) {
                return None;
            }
            let previous = std::mem::replace(self, Model::Ended(Ending::Unreached(unreached)));
            let Model::Holds(holding) = previous else {
                unreachable!("checked Holds above");
            };
            let closed = holding.terminals.slots.len();
            assert!(closed <= TERMINALS_MAX);
            if let Slots::Active(active) = holding.terminals.slots {
                for terminal in active.into_placed() {
                    terminal.control.close();
                }
            }
            Some(closed)
        }

        pub(super) fn close_placed(&mut self, terminal: TerminalId) -> bool {
            let Model::Holds(holding) = self else {
                return false;
            };
            let slots = std::mem::take(&mut holding.terminals.slots);
            let (removed, remaining) = slots.remove_placed(terminal);
            let Some(closed) = removed else {
                holding.terminals.slots = remaining.expect("unremoved slots stay intact");
                return false;
            };
            let key = closed.key;
            holding.terminals.total_children_bytes = holding
                .terminals
                .total_children_bytes
                .checked_sub(closed.children_bytes)
                .expect("total children bytes tracks placed terminals");
            holding.terminals.total_resumes_bytes = holding
                .terminals
                .total_resumes_bytes
                .checked_sub(closed.resumes_bytes)
                .expect("total resumes bytes tracks placed terminals");
            closed.control.close();
            assert!(holding.viewers.viewing.len() <= CLIENTS_MAX);
            if let Some(clients) = holding.by_terminal.remove(&key) {
                for client in clients.keys() {
                    let viewing = holding
                        .viewers
                        .viewing
                        .get_mut(client)
                        .expect("tracked viewer exists");
                    let removed = viewing.shows.remove(&key);
                    assert!(removed, "tracked viewer shows closed terminal");
                    told_closed(*client, &viewing.out, key);
                }
            }
            holding.dirty.insert(key);
            match remaining {
                Some(next) => holding.terminals.slots = next,
                None => *self = Model::Ended(Ending::Emptied),
            }
            true
        }

        pub(super) fn ended(
            &mut self,
            terminal: TerminalId,
            exit: Exit,
            statuses: EndedProgramStatuses,
            final_meta: FinalMeta,
        ) -> EndedOutcome {
            let Model::Holds(holding) = self else {
                return EndedOutcome::Missing;
            };
            let Some(found) = holding.terminals.placed_mut(terminal) else {
                return EndedOutcome::Missing;
            };
            match found.program {
                Program::Runs {
                    ends: Ends::Closes, ..
                } => {
                    let closed = self.close_placed(terminal);
                    assert!(closed, "closing terminal {terminal} removes its slot");
                    EndedOutcome::Closed
                }
                Program::Runs {
                    ends: Ends::Holds, ..
                } => {
                    let old_children = found.children_bytes;
                    let old_resumes = found.resumes_bytes;
                    if let Some(title) = final_meta.title {
                        found.title = title;
                    }
                    if let Some(cwd) = final_meta.cwd {
                        found.cwd = cwd;
                    }
                    found.program = Program::Ended { exit, statuses };
                    found.rebuild_said();
                    let new_children = found.children_bytes;
                    let new_resumes = found.resumes_bytes;
                    holding.terminals.adjust_totals(
                        old_children,
                        new_children,
                        old_resumes,
                        new_resumes,
                    );
                    EndedOutcome::Held
                }
                Program::Ended { .. } => EndedOutcome::AlreadyEnded,
            }
        }

        pub(super) fn terminal(&self, key: TerminalKey) -> Result<&Terminal, Status> {
            let Model::Holds(holding) = self else {
                return Err(unmade(key));
            };
            holding.terminals.terminal(key)
        }

        pub(super) fn typed(
            &self,
            client: ClientId,
            terminal: TerminalKey,
            seq: Option<std::num::NonZeroU64>,
        ) -> Result<TerminalSender, Status> {
            let Model::Holds(holding) = self else {
                return Err(no_client(client));
            };
            holding.typed(client, terminal, seq)
        }
    }

    impl Terminals {
        fn placed(&self) -> impl Iterator<Item = (TerminalId, &Terminal)> {
            let iter = match &self.slots {
                Slots::WaitingFirst(_) => None,
                Slots::Active(active) => Some(active.iter().filter_map(|(&id, slot)| match slot {
                    Slot::Placed(terminal) => Some((id, terminal.as_ref())),
                    Slot::Starting | Slot::Abandoned => None,
                })),
            };
            iter.into_iter().flatten()
        }

        fn placed_get(&self, terminal: TerminalId) -> Option<&Terminal> {
            let Slots::Active(active) = &self.slots else {
                return None;
            };
            match active.get(terminal)? {
                Slot::Placed(terminal) => Some(terminal.as_ref()),
                Slot::Starting | Slot::Abandoned => None,
            }
        }

        fn placed_mut(&mut self, terminal: TerminalId) -> Option<&mut Terminal> {
            let Slots::Active(active) = &mut self.slots else {
                return None;
            };
            match active.get_mut(terminal)? {
                Slot::Placed(terminal) => Some(terminal.as_mut()),
                Slot::Starting | Slot::Abandoned => None,
            }
        }

        fn terminal(&self, key: TerminalKey) -> Result<&Terminal, Status> {
            let Slots::Active(active) = &self.slots else {
                return Err(unmade(key));
            };
            match active.get(key.id) {
                Some(Slot::Placed(terminal)) if terminal.key == key => Ok(terminal),
                Some(Slot::Placed(_) | Slot::Starting | Slot::Abandoned) | None => Err(unmade(key)),
            }
        }

        fn adjust_totals(
            &mut self,
            old_children: usize,
            new_children: usize,
            old_resumes: usize,
            new_resumes: usize,
        ) {
            self.total_children_bytes = self
                .total_children_bytes
                .checked_sub(old_children)
                .expect("total children bytes tracks placed terminals")
                .checked_add(new_children)
                .expect("total children bytes fits usize");
            self.total_resumes_bytes = self
                .total_resumes_bytes
                .checked_sub(old_resumes)
                .expect("total resumes bytes tracks placed terminals")
                .checked_add(new_resumes)
                .expect("total resumes bytes fits usize");
        }

        fn mutate_meta_by_id(
            &mut self,
            id: TerminalId,
            change: impl FnOnce(&mut MetaMut<'_>),
        ) -> bool {
            let Some(found) = self.placed_mut(id) else {
                return false;
            };
            let old_children = found.children_bytes;
            let old_resumes = found.resumes_bytes;
            let modified = mutate_meta(found, change);
            if modified {
                let new_children = found.children_bytes;
                let new_resumes = found.resumes_bytes;
                self.adjust_totals(old_children, new_children, old_resumes, new_resumes);
            }
            modified
        }

        fn is_bounded(&self) -> bool {
            self.total_children_bytes > LISTING_CHILDREN_BYTES_MAX
                || self.total_resumes_bytes > LISTING_RESUMES_BYTES_MAX
        }

        fn placed_up_to(&self) -> u32 {
            let Some(placed) = self.placed else {
                return 0;
            };
            assert!(
                self.last.is_some_and(|last| placed <= last),
                "placed watermark never exceeds the highest issued terminal id"
            );
            match self.slots.lowest_starting() {
                Some(starting) => {
                    let watermark = placed.said().min(starting.said() - 1);
                    assert!(
                        watermark < starting.said(),
                        "placed_up_to watermark stays strictly below any starting slot"
                    );
                    watermark
                }
                None => placed.said(),
            }
        }

        fn listing(&self) -> api::Listing {
            let mut terminals: Vec<api::Terminal> = self
                .placed()
                .map(|(_, terminal)| terminal.said.clone())
                .collect();
            assert!(terminals.len() <= TERMINALS_MAX);
            if self.total_children_bytes > LISTING_CHILDREN_BYTES_MAX {
                bound_listing_children(&mut terminals, LISTING_CHILDREN_BYTES_MAX);
            }
            if self.total_resumes_bytes > LISTING_RESUMES_BYTES_MAX {
                bound_listing_resumes(&mut terminals, LISTING_RESUMES_BYTES_MAX);
            }
            api::Listing {
                terminals,
                placed_up_to: self.placed_up_to(),
            }
        }
    }

    pub(super) fn bound_listing_children(terminals: &mut [api::Terminal], budget: usize) {
        let mut costs: Vec<Option<Vec<usize>>> = terminals
            .iter()
            .map(|terminal| match &terminal.program {
                Some(api::terminal::Program::Runs(runs)) => runs
                    .statuses
                    .as_ref()
                    .map(|statuses| statuses.children.iter().map(child_bytes).collect()),
                Some(api::terminal::Program::Ended(exit)) => exit
                    .statuses
                    .as_ref()
                    .map(|statuses| statuses.children.iter().map(child_bytes).collect()),
                None => None,
            })
            .collect();
        bound_fair(&mut costs, Option::as_mut, |cost| *cost, budget);
        for (terminal, kept) in terminals.iter_mut().zip(costs) {
            let kept_children = kept.map_or(0, |costs| costs.len());
            match &mut terminal.program {
                Some(api::terminal::Program::Runs(runs)) => {
                    if let Some(statuses) = &mut runs.statuses {
                        statuses.children.truncate(kept_children);
                        if statuses.root.is_none() && statuses.children.is_empty() {
                            runs.statuses = None;
                        }
                    }
                }
                Some(api::terminal::Program::Ended(exit)) => {
                    if let Some(statuses) = &mut exit.statuses {
                        statuses.children.truncate(kept_children);
                        if statuses.root.is_none() && statuses.children.is_empty() {
                            exit.statuses = None;
                        }
                    }
                }
                None => {}
            }
        }
    }

    pub(super) fn bound_listing_resumes(terminals: &mut [api::Terminal], budget: usize) {
        let mut lists: Vec<Option<Vec<api::ResumeRecord>>> = terminals
            .iter_mut()
            .map(|terminal| {
                let Some(api::terminal::Program::Runs(runs)) = &mut terminal.program else {
                    return None;
                };
                let resumes = runs.resumes.take()?;
                let mut records = Vec::with_capacity(1 + resumes.others.len());
                if let Some(chosen) = resumes.chosen {
                    records.push(chosen);
                }
                records.extend(resumes.others);
                (!records.is_empty()).then_some(records)
            })
            .collect();
        bound_fair(&mut lists, Option::as_mut, record_bytes, budget);
        for (terminal, records) in terminals.iter_mut().zip(lists) {
            let Some(api::terminal::Program::Runs(runs)) = &mut terminal.program else {
                continue;
            };
            let Some(mut records) = records else {
                continue;
            };
            if records.is_empty() {
                continue;
            }
            let chosen = records.remove(0);
            runs.resumes = Some(api::TerminalResumes {
                chosen: Some(chosen),
                others: records,
            });
        }
    }

    fn untrack(by_terminal: &mut ShownBy, key: TerminalKey, client: ClientId) {
        let clients = by_terminal
            .get_mut(&key)
            .expect("a shown terminal tracks its viewers");
        let removed = clients.remove(&client);
        assert!(removed.is_some(), "shown terminal tracks its viewer");
        if clients.is_empty() {
            by_terminal.remove(&key);
        }
    }

    impl Holding {
        pub(super) fn view(
            &mut self,
            greeting: Greeting,
            out: ViewerOut,
            gone: oneshot::Sender<()>,
        ) -> Result<ClientId, Status> {
            refuse_if_full(self.viewers.viewing.len(), CLIENTS_MAX, "clients")?;
            let client = ClientId::next(&mut self.viewers.last_client);
            let Greeting {
                colours,
                runs_in,
                scroll_frames,
                client_session_id,
            } = greeting;
            let viewing = Viewing {
                out,
                colours,
                scroll_frames,
                client_session_id,
                shows: ViewerShows::new(runs_in),
                _gone: gone,
            };
            let was = self.viewers.viewing.insert(client, viewing);
            assert!(was.is_none(), "viewer {client} is new");
            assert!(self.viewers.viewing.len() <= CLIENTS_MAX);
            Ok(client)
        }

        pub(super) fn show(
            &mut self,
            client: ClientId,
            keys: &ShownKeys,
        ) -> Result<Vec<Status>, Status> {
            let viewing = self
                .viewers
                .viewing
                .get_mut(&client)
                .ok_or_else(|| no_client(client))?;
            let terminals = &self.terminals;
            let last_arrival = &mut self.viewers.last_arrival;
            let (gone, previous) = viewing.shows.replace(keys, |key, existing| {
                terminals.terminal(key)?;
                Ok(existing.unwrap_or_else(|| Arrival::next(last_arrival)))
            })?;
            for &key in previous.keys() {
                if !viewing.shows.contains(&key) {
                    untrack(&mut self.by_terminal, key, client);
                    self.dirty.insert(key);
                }
            }
            for (&key, &came) in viewing.shows.iter() {
                if previous.get(&key) != Some(&came) {
                    let previous_entry = self
                        .by_terminal
                        .entry(key)
                        .or_default()
                        .insert(client, came);
                    assert!(previous_entry.is_none(), "viewer added once per terminal");
                    self.dirty.insert(key);
                }
            }
            Ok(gone)
        }

        pub(super) fn unview(&mut self, client: ClientId) {
            let Some(viewing) = self.viewers.viewing.remove(&client) else {
                return;
            };
            for (&key, _) in viewing.shows.iter() {
                untrack(&mut self.by_terminal, key, client);
                self.dirty.insert(key);
            }
        }

        fn typed(
            &self,
            client: ClientId,
            terminal: TerminalKey,
            seq: Option<std::num::NonZeroU64>,
        ) -> Result<TerminalSender, Status> {
            let viewing = self
                .viewers
                .viewing
                .get(&client)
                .ok_or_else(|| no_client(client))?;
            if !viewing.shows.contains(&terminal) {
                let not_shown = format!("terminal {} is not shown", terminal.id);
                return Err(Status::failed_precondition(not_shown));
            }
            if seq.is_some() && viewing.client_session_id.is_none() {
                return Err(Status::failed_precondition(
                    "sequenced input requires hello.client_session_id",
                ));
            }
            let terminal = self
                .terminals
                .terminal(terminal)
                .expect("a shown terminal is the model's");
            Ok(terminal.sender())
        }

        fn settle(&mut self) -> Vec<(TerminalId, u32)> {
            assert!(self.viewers.viewing.len() <= CLIENTS_MAX);
            assert!(self.terminals.slots.len() <= TERMINALS_MAX);
            if let Some(max_id) = self.terminals.slots.last_id() {
                let last = self
                    .terminals
                    .last
                    .expect("a held slot has a last terminal id");
                assert!(max_id <= last, "terminal {max_id} never passes last {last}");
            }
            if let Some((&max_client, _)) = self.viewers.viewing.last_key_value() {
                let last_client = self
                    .viewers
                    .last_client
                    .expect("a viewer has a last client id");
                assert!(
                    max_client <= last_client,
                    "viewer {max_client} never passes last {last_client}"
                );
            }
            let dirty = std::mem::take(&mut self.dirty);
            let mut viewer_updates = Vec::new();
            for key in dirty {
                let placed = self.terminals.placed_mut(key.id);
                let Some(terminal) = placed.filter(|placed| placed.key == key) else {
                    assert!(
                        !self.by_terminal.contains_key(&key),
                        "every shown terminal is the model's"
                    );
                    continue;
                };
                let viewers: Vec<Viewer> = match self.by_terminal.get(&key) {
                    Some(clients) => {
                        let last_arrival = self
                            .viewers
                            .last_arrival
                            .expect("a shown terminal has a last arrival");
                        clients
                            .iter()
                            .map(|(&client, &came)| {
                                assert!(
                                    came <= last_arrival,
                                    "viewer arrival never passes counter"
                                );
                                let viewing = self
                                    .viewers
                                    .viewing
                                    .get(&client)
                                    .expect("tracked viewer exists");
                                Viewer {
                                    client,
                                    frames: viewing.out.clone(),
                                    colours: viewing.colours,
                                    came,
                                    scroll_frames: viewing.scroll_frames,
                                    client_session_id: viewing.client_session_id.clone(),
                                }
                            })
                            .collect()
                    }
                    None => Vec::new(),
                };
                let count = u32::try_from(viewers.len()).expect("viewer count fits u32");
                if let Program::Runs { viewers: held, .. } = &mut terminal.program
                    && *held != count
                {
                    *held = count;
                    said_running(&mut terminal.said).viewers = count;
                    viewer_updates.push((key.id, count));
                }
                terminal.control.want(Wanted {
                    size: terminal.size,
                    viewers: viewers.into(),
                });
            }
            viewer_updates
        }
    }

    pub(super) fn ending_status(ending: &Ending) -> Status {
        match ending {
            Ending::Emptied => Status::unavailable("it is ending, as nothing is left in it"),
            Ending::Unreached(unreached) => {
                Status::unavailable(format!("it is ending: {unreached}"))
            }
        }
    }

    pub(super) fn no_client(client: ClientId) -> Status {
        Status::not_found(format!("no client {client}"))
    }

    fn made_now() -> Result<Made, Status> {
        Made::of(SystemTime::now()).ok_or_else(|| {
            Status::failed_precondition("the clock says a time before 1970, or after 2554")
        })
    }

    fn unmade(key: TerminalKey) -> Status {
        Status::not_found(format!("no terminal {} made then", key.id))
    }

    fn told_closed(client: ClientId, out: &ViewerOut, key: TerminalKey) {
        if let Err(TrySendError::Full(())) = out.try_send_closed(key.said()) {
            eprintln!(
                "lune-mux: viewer {client} had no room to hear terminal {} closed",
                key.id
            );
        }
    }

    fn refuse_if_full(count: usize, max: usize, what: &str) -> Result<(), Status> {
        if count < max {
            return Ok(());
        }
        Err(Status::resource_exhausted(format!(
            "it holds {max} {what} at most"
        )))
    }
}

fn spawned(
    mux: &Arc<Mux>,
    key: TerminalKey,
    tag: Tag,
    opens: &Opens,
    size: Size,
) -> Result<(Terminal, Placing), Status> {
    let failed = |what: &str, error: std::io::Error| Status::internal(format!("{what}: {error}"));
    let token =
        ResumeToken::generate().map_err(|error| failed("no resume token generated", error))?;
    let (spec, ends, extra_vars, resume_guard) = match &opens.launch {
        Launch::Direct { program, ends, env } => {
            let value = |name: &str| {
                env.iter()
                    .find(|entry| entry.name() == name)
                    .map(|entry| std::ffi::OsString::from(entry.value()))
                    .or_else(|| std::env::var_os(name))
            };
            let trust = crate::codex::worktree_arg(
                opens.codex_worktree.as_ref(),
                opens.cwd.as_ref(),
                program.program(),
                program.args(),
                value,
            );
            let args = trust
                .into_iter()
                .chain(program.args().iter().cloned())
                .collect();
            (
                SpawnSpec {
                    cwd: opens.cwd.clone(),
                    program: program.program().to_owned(),
                    args,
                },
                *ends,
                env.iter()
                    .map(|entry| (entry.name().to_owned(), entry.value().to_owned()))
                    .collect(),
                None,
            )
        }
        Launch::ResumeInShell { shell, resume } => {
            let prep = resume_exec::prepare_in_worktree(
                mux.runtime_dir.as_deref(),
                &opens.cwd,
                shell.path(),
                shell.kind(),
                resume,
                opens.codex_worktree.as_ref(),
            )
            .map_err(Status::failed_precondition)?;
            (prep.spec, Ends::Closes, prep.vars, Some(prep.guard))
        }
    };
    let mut vars: Vec<(&str, String)> = Vec::with_capacity(extra_vars.len() + 3);
    for (name, value) in &extra_vars {
        vars.push((name.as_str(), value.clone()));
    }
    vars.push((pty::TERMINAL_VAR, key.id.to_string()));
    vars.push((pty::TERMINAL_MADE_VAR, key.made.nanos().to_string()));
    vars.push((TOKEN_VAR, token.as_str().to_owned()));
    assert_eq!(vars.len(), extra_vars.len() + 3);
    let pty = Pty::opened(size).map_err(|error| failed("no pseudoterminal opened", error))?;
    let child = pty
        .spawned(&spec, &vars)
        .map_err(|error| Status::failed_precondition(format!("opens did not start: {error}")))?;
    let started = terminal::start(Arc::clone(mux), key, pty, child, size, token, resume_guard)
        .map_err(|error| failed("the terminal did not start", error))?;
    let terminal = Terminal::running(
        key,
        tag,
        size,
        opens.cwd.clone(),
        started.pid,
        ends,
        started.control,
    );
    Ok((terminal, started.placing))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::future::poll_fn;
    use std::pin::pin;
    use std::sync::mpsc as std_mpsc;
    use std::task::Poll;

    use lune_protocol::socket::{self, Found, Unreached};
    use lune_waits::{Patience, eventually};
    use prost::Message as _;
    use rustix::io::Errno;
    use rustix::process::{self, Pid};
    use tokio::runtime::{self, Runtime};
    use tonic::Code;

    use super::model::{Terminal, bound_listing_children, bound_listing_resumes};
    use super::{AfterExit, Ending, FinalMeta, Listed, MetaUpdate, Mux, Reserved, spawned};
    use crate::api::{self, Listing};
    use crate::asked::{AbsoluteCwd, Ends, Launch, Opens, ShownKeys, Size, Tag, TerminalKey};
    use crate::process::ProcessId;
    use crate::program_status::EndedProgramStatuses;
    use crate::terminal::{Exit, PlacedState, StandIn, StandInWake};

    pub(crate) fn panic_holding_the_model() {
        let mux = Mux::new();
        let _held = mux.model.write();
        panic!("the model's assertion fails");
    }

    pub(crate) fn panic_reading_the_model() {
        let mux = Mux::new();
        let _held = mux.model.read();
        panic!("the model's assertion fails");
    }

    fn cwd(path: &str) -> AbsoluteCwd {
        AbsoluteCwd::of_path(path.to_owned()).unwrap()
    }

    fn opens() -> Opens {
        script("read x", &[])
    }

    fn script(script: &str, args: &[&str]) -> Opens {
        let words: Vec<String> = ["/bin/sh", "-c", script]
            .iter()
            .chain(args)
            .map(|arg| (*arg).to_owned())
            .collect();
        Opens {
            codex_worktree: None,
            cwd: cwd("/"),
            launch: Launch::Direct {
                program: crate::asked::DirectProgram::parse("argv", words).unwrap(),
                ends: Ends::Holds,
                env: lune_protocol::env::MuxEnv::new(),
            },
        }
    }

    fn unstartable() -> Opens {
        let argv = vec!["/nonexistent/program".to_owned()];
        Opens {
            codex_worktree: None,
            cwd: cwd("/"),
            launch: Launch::Direct {
                program: crate::asked::DirectProgram::parse("argv", argv).unwrap(),
                ends: Ends::Holds,
                env: lune_protocol::env::MuxEnv::new(),
            },
        }
    }

    fn size() -> Size {
        Size::new(20, 4).unwrap()
    }

    fn reserve_untracked(mux: &std::sync::Arc<Mux>) -> Reserved {
        let (reserved, asker) = mux.reserve_terminal().unwrap();
        let _ = asker.answered();
        reserved
    }

    pub(super) fn place_stand_in(
        mux: &std::sync::Arc<Mux>,
        wake: &StandInWake,
        ends: Ends,
    ) -> (TerminalKey, StandIn) {
        let reserved = reserve_untracked(mux);
        let key = reserved.key();
        let pid = ProcessId::new(key.id.said()).expect("terminal id is a valid test pid");
        let (control, placing, stand_in, placement) = wake.terminal(size());
        let terminal = Terminal::running(key, tag(), size(), cwd("/"), pid, ends, control);
        let placed = reserved
            .place(Ok((terminal, placing)))
            .expect("stand-in terminal places into live mux");
        assert_eq!(placed, key);
        assert_eq!(placement.take(), PlacedState::Signalled);
        assert!(!stand_in.is_closed());
        (key, stand_in)
    }

    fn tag() -> Tag {
        Tag::parse(b"t".to_vec()).unwrap()
    }

    fn assert_published_as_rebuilt(mux: &Mux) {
        let rebuilt = mux.model.read().listed();
        assert_eq!(*mux.watched().borrow(), rebuilt);
    }

    fn listed(mux: &Mux) -> Vec<u32> {
        let listing = mux.listing().terminals.into_iter();
        listing.map(|terminal| terminal.key.unwrap().id).collect()
    }

    fn one_blocking_thread() -> Runtime {
        runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_time()
            .build()
            .unwrap()
    }

    fn all_reaped(runtime: &Runtime, mux: &Mux) {
        let reaped = mux.leaders().all_reaped();
        runtime.block_on(Patience::begun().awaited("every program is reaped", reaped));
    }

    fn unreached() -> Unreached {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("socket");
        let (_listener, bound) = socket::bind(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let Found::Lost(unreached) = bound.found().unwrap() else {
            panic!("a removed socket is lost");
        };
        unreached
    }

    #[test]
    fn a_terminal_that_starts_keeps_the_mux_from_ending_as_empty() {
        let mux = Mux::new();
        let reserved = reserve_untracked(&mux);
        mux.end_if_unused();
        let key = reserved.start(&opens(), tag(), size()).unwrap();
        assert_eq!(listed(&mux), [key.id.said()]);
        mux.close_terminal(key).unwrap();
        assert_eq!(*mux.watched().borrow(), Listed::Ended(Ending::Emptied));
    }

    #[test]
    fn a_first_terminal_that_fails_to_start_leaves_the_mux_waiting_for_one() {
        let mux = Mux::new();
        let reserved = reserve_untracked(&mux);
        let refusal = reserved.start(&unstartable(), tag(), size()).unwrap_err();
        assert_eq!(refusal.code(), Code::FailedPrecondition);
        assert!(
            refusal.message().starts_with("opens did not start: "),
            "{refusal:?}"
        );
        assert_eq!(*mux.watched().borrow(), Listed::Holds(Listing::default()));
        let key = reserve_untracked(&mux)
            .start(&opens(), tag(), size())
            .unwrap();
        assert_eq!(listed(&mux), [key.id.said()]);
    }

    #[test]
    fn a_reservation_dropped_unstarted_gives_its_place_back() {
        let mux = Mux::new();
        drop(reserve_untracked(&mux));
        assert_eq!(*mux.watched().borrow(), Listed::Holds(Listing::default()));
        mux.end_if_unused();
        assert_eq!(*mux.watched().borrow(), Listed::Ended(Ending::Emptied));
    }

    #[test]
    fn a_start_that_fails_once_the_first_wait_is_over_ends_the_mux() {
        let mux = Mux::new();
        let reserved = reserve_untracked(&mux);
        mux.end_if_unused();
        reserved.start(&unstartable(), tag(), size()).unwrap_err();
        assert_eq!(*mux.watched().borrow(), Listed::Ended(Ending::Emptied));
    }

    #[test]
    fn a_start_that_fails_once_the_last_terminal_closed_ends_the_mux() {
        let mux = Mux::new();
        let placed = reserve_untracked(&mux)
            .start(&opens(), tag(), size())
            .unwrap();
        let reserved = reserve_untracked(&mux);
        mux.close_terminal(placed).unwrap();
        assert_eq!(
            *mux.watched().borrow(),
            Listed::Holds(Listing {
                terminals: Vec::new(),
                placed_up_to: placed.id.said(),
            })
        );
        reserved.start(&unstartable(), tag(), size()).unwrap_err();
        assert_eq!(*mux.watched().borrow(), Listed::Ended(Ending::Emptied));
    }

    #[test]
    fn a_terminal_that_starts_as_the_mux_ends_is_not_placed() {
        let folder = tempfile::tempdir().unwrap();
        let said = folder.path().join("pid");
        let mux = Mux::new();
        let reserved = reserve_untracked(&mux);
        let holds = r#"trap '' HUP TERM; echo $$ > "$0.new" && mv "$0.new" "$0"
            while :; do sleep 1; done"#;
        let holds = script(holds, &[said.to_str().unwrap()]);
        let started = spawned(&mux, reserved.key(), tag(), &holds, size());
        let pid = eventually("the program says its pid", || {
            fs::read_to_string(&said).ok()?.trim().parse::<i32>().ok()
        });
        let pid = Pid::from_raw(pid).unwrap();
        let unreached = unreached();
        assert_eq!(mux.end_unreached(unreached.clone()), Some(1));
        let refusal = reserved.place(started).unwrap_err();
        assert_eq!(refusal.code(), Code::Unavailable);
        assert_eq!(
            *mux.watched().borrow(),
            Listed::Ended(Ending::Unreached(unreached))
        );
        assert_eq!(listed(&mux), [] as [u32; 0]);
        eventually(
            "the program ends, though it ignores hangups and terms",
            || (process::test_kill_process(pid) == Err(Errno::SRCH)).then_some(()),
        );
    }

    #[test]
    fn a_new_terminal_whose_asker_goes_while_it_starts_is_not_placed() {
        let runtime = one_blocking_thread();
        let (free, freed) = std_mpsc::channel::<()>();
        let busy = runtime.spawn_blocking(move || freed.recv());
        let mux = Mux::new();
        let waited = runtime.block_on(async {
            let mut asked = pin!(mux.new_terminal(opens(), tag(), size()));
            poll_fn(|context| Poll::Ready(asked.as_mut().poll(context).is_pending())).await
        });
        assert!(waited, "the start waits behind the busy blocking thread");
        mux.end_if_unused();
        assert!(matches!(*mux.watched().borrow(), Listed::Holds(_)));
        assert!(
            listed(&mux).is_empty(),
            "the abandoned terminal is not listed"
        );
        free.send(()).unwrap();
        runtime.block_on(busy).unwrap().unwrap();
        eventually("the abandoned terminal gives its place back", || {
            (*mux.watched().borrow() == Listed::Ended(Ending::Emptied)).then_some(())
        });
        all_reaped(&runtime, &mux);
    }

    #[test]
    fn a_terminal_whose_asker_goes_once_it_is_placed_is_closed() {
        let runtime = one_blocking_thread();
        let mux = Mux::new();
        let (reserved, asker) = mux.reserve_terminal().unwrap();
        let key = reserved.start(&opens(), tag(), size()).unwrap();
        assert_eq!(listed(&mux), [key.id.said()]);
        drop(asker);
        assert_eq!(*mux.watched().borrow(), Listed::Ended(Ending::Emptied));
        all_reaped(&runtime, &mux);
    }

    #[test]
    fn a_terminal_that_fails_to_start_as_the_mux_ends_says_why_it_failed() {
        let mux = Mux::new();
        let reserved = reserve_untracked(&mux);
        assert_eq!(mux.end_unreached(unreached()), Some(1));
        let refusal = reserved.start(&unstartable(), tag(), size()).unwrap_err();
        assert_eq!(refusal.code(), Code::FailedPrecondition);
    }

    #[test]
    fn what_a_terminal_says_before_it_is_placed_is_not_lost() {
        let folder = tempfile::tempdir().unwrap();
        let said = folder.path().join("said");
        let mux = Mux::new();
        let reserved = reserve_untracked(&mux);
        let titles = r#"printf '\033]2;early\007'; : > "$0"; read x"#;
        let titles = script(titles, &[said.to_str().unwrap()]);
        let started = spawned(&mux, reserved.key(), tag(), &titles, size());
        eventually("the program said its title", || said.exists().then_some(()));
        reserved.place(started).unwrap();
        eventually("the title is listed", || {
            let listing = mux.listing();
            listing
                .terminals
                .iter()
                .any(|terminal| terminal.title == "early")
                .then_some(())
        });
    }

    #[test]
    fn listing_resumes_are_fair_bounded_preserving_chosen_before_others() {
        let make_record = |pid: u32, payload_bytes: usize| api::ResumeRecord {
            pid,
            proc_start: "100".to_owned(),
            uid: 1000,
            process_name: "nvim".to_owned(),
            process_exe: None,
            process_argv: None,
            placement: api::ProcessPlacement::ShellHosted.into(),
            argv: vec!["nvim".to_owned(), "x".repeat(payload_bytes)],
            cwd: None,
            reported_at: None,
        };
        let make_terminal =
            |id: u32, chosen: api::ResumeRecord, others: Vec<api::ResumeRecord>| api::Terminal {
                key: Some(api::TerminalKey { id, made_at: None }),
                program: Some(api::terminal::Program::Runs(api::Running {
                    pid: id,
                    foreground: None,
                    ran: None,
                    resumes: Some(api::TerminalResumes {
                        chosen: Some(chosen),
                        others,
                    }),
                    statuses: None,
                    viewers: 0,
                    last_input_at: None,
                })),
                ..api::Terminal::default()
            };
        let unit_cost = make_record(1, 200).encoded_len() + 16;
        let mut terminals = vec![
            make_terminal(
                1,
                make_record(10, 200),
                vec![make_record(11, 200), make_record(12, 200)],
            ),
            make_terminal(2, make_record(20, 200), vec![make_record(21, 200)]),
            make_terminal(
                3,
                make_record(30, 200),
                vec![make_record(31, 200), make_record(32, 200)],
            ),
        ];
        bound_listing_resumes(&mut terminals, unit_cost * 4);
        let counts: Vec<(Option<u32>, usize)> = terminals
            .iter()
            .map(|t| match t.program.as_ref() {
                Some(api::terminal::Program::Runs(runs)) => match &runs.resumes {
                    Some(res) => (res.chosen.as_ref().map(|r| r.pid), res.others.len()),
                    None => (None, 0),
                },
                _ => (None, 0),
            })
            .collect();
        assert_eq!(counts, [(Some(10), 1), (Some(20), 0), (Some(30), 0)]);

        bound_listing_resumes(&mut terminals, unit_cost);
        let kept: Vec<bool> = terminals
            .iter()
            .map(|t| match t.program.as_ref() {
                Some(api::terminal::Program::Runs(runs)) => runs.resumes.is_some(),
                _ => false,
            })
            .collect();
        assert_eq!(kept, [true, false, false]);
    }

    #[test]
    fn listing_children_are_fair_bounded_across_running_and_ended_statuses() {
        let make_running_child = |id: &str| api::ChildProgramStatus {
            id: id.to_owned(),
            status: Some(api::ProgramStatus {
                phase: Some(api::program_status::Phase::Done(api::ProgramStatusDone {
                    message: Some("x".repeat(200)),
                })),
                app: None,
                title: None,
                at: None,
            }),
        };
        let make_ended_child = |id: &str| api::EndedChildProgramStatus {
            id: id.to_owned(),
            status: Some(api::EndedProgramStatus {
                phase: Some(api::ended_program_status::Phase::Done(
                    api::ProgramStatusDone {
                        message: Some("x".repeat(200)),
                    },
                )),
                app: None,
                title: None,
                at: None,
            }),
        };
        let running_root = api::ProgramStatus {
            phase: Some(api::program_status::Phase::Idle(api::ProgramStatusIdle {})),
            app: None,
            title: None,
            at: None,
        };
        let ended_root = api::EndedProgramStatus {
            phase: Some(api::ended_program_status::Phase::Done(
                api::ProgramStatusDone { message: None },
            )),
            app: None,
            title: None,
            at: None,
        };
        let make_running = |id: u32, with_root: bool, child_ids: &[&str]| {
            let statuses = api::ProgramStatuses {
                root: with_root.then(|| running_root.clone()),
                children: child_ids
                    .iter()
                    .map(|cid| make_running_child(cid))
                    .collect(),
            };
            api::Terminal {
                key: Some(api::TerminalKey { id, made_at: None }),
                program: Some(api::terminal::Program::Runs(api::Running {
                    pid: id,
                    foreground: None,
                    ran: None,
                    resumes: None,
                    statuses: Some(statuses),
                    viewers: 0,
                    last_input_at: None,
                })),
                ..api::Terminal::default()
            }
        };
        let make_ended = |id: u32, with_root: bool, child_ids: &[&str]| api::Terminal {
            key: Some(api::TerminalKey { id, made_at: None }),
            program: Some(api::terminal::Program::Ended(api::Exit {
                how: Some(api::exit::How::Code(0)),
                statuses: Some(api::EndedProgramStatuses {
                    root: with_root.then(|| ended_root.clone()),
                    children: child_ids.iter().map(|cid| make_ended_child(cid)).collect(),
                }),
            })),
            ..api::Terminal::default()
        };

        let unit_cost = make_running_child("c1").encoded_len() + 16;
        assert_eq!(
            make_ended_child("c1").encoded_len(),
            make_running_child("c1").encoded_len()
        );
        let mut terminals = vec![
            make_running(1, true, &["c1", "c2", "c3"]),
            make_ended(2, true, &["c1", "c2"]),
            make_running(3, false, &["c1", "c2"]),
            make_ended(4, false, &["c1", "c2"]),
        ];

        bound_listing_children(&mut terminals, unit_cost * 5);
        let summary = |terminals: &[api::Terminal]| -> Vec<Option<usize>> {
            terminals
                .iter()
                .map(|t| match t.program.as_ref() {
                    Some(api::terminal::Program::Runs(r)) => {
                        r.statuses.as_ref().map(|s| s.children.len())
                    }
                    Some(api::terminal::Program::Ended(e)) => {
                        e.statuses.as_ref().map(|s| s.children.len())
                    }
                    None => None,
                })
                .collect()
        };
        assert_eq!(summary(&terminals), [Some(2), Some(1), Some(1), Some(1)]);

        bound_listing_children(&mut terminals, unit_cost * 2);
        assert_eq!(summary(&terminals), [Some(1), Some(1), None, None]);

        bound_listing_children(&mut terminals, 0);
        assert_eq!(summary(&terminals), [Some(0), Some(0), None, None]);
    }

    #[test]
    fn unchanged_metadata_and_viewer_changes_wake_no_listing_watch() {
        use std::collections::BTreeSet;

        use tokio::sync::oneshot;

        use crate::asked::{Colours, Greeting};

        let mux = Mux::new();
        let wake = StandInWake::new();
        let (key, stand_in) = place_stand_in(&mux, &wake, Ends::Holds);
        let mut watched = mux.watched();
        let _ = watched.borrow_and_update();

        mux.titled(key.id, MetaUpdate::Title("one".to_owned()));
        assert!(watched.has_changed().unwrap());
        let _ = watched.borrow_and_update();

        mux.titled(key.id, MetaUpdate::Title("one".to_owned()));
        assert!(!watched.has_changed().unwrap());

        mux.titled(key.id, MetaUpdate::Cwd(cwd("/")));
        assert!(!watched.has_changed().unwrap());

        mux.size_terminal(key, size()).unwrap();
        assert!(!watched.has_changed().unwrap());

        let (out, _in) = crate::terminal::viewer_channel();
        let (gone, _let_go) = oneshot::channel();
        let client = mux
            .view(
                Greeting {
                    colours: Colours::default(),
                    runs_in: None,
                    scroll_frames: false,
                    client_session_id: None,
                },
                out,
                gone,
            )
            .unwrap();
        assert!(!watched.has_changed().unwrap());
        let shown = ShownKeys::try_from_set(BTreeSet::from([key])).unwrap();
        assert!(mux.show(client, &shown).unwrap().is_empty());
        assert!(watched.has_changed().unwrap());
        let _ = watched.borrow_and_update();
        assert!(mux.show(client, &shown).unwrap().is_empty());
        assert!(!watched.has_changed().unwrap());
        mux.unview(client);
        assert!(watched.has_changed().unwrap());

        mux.titled(key.id, MetaUpdate::Cwd(cwd("/tmp")));
        assert!(watched.has_changed().unwrap());
        let _ = watched.borrow_and_update();

        assert_eq!(
            mux.ended(
                key.id,
                Exit::Code(0),
                EndedProgramStatuses::default(),
                FinalMeta {
                    title: Some("done".to_owned()),
                    cwd: Some(cwd("/var"))
                },
            ),
            AfterExit::Holds
        );
        assert!(!stand_in.is_closed());
        assert!(watched.has_changed().unwrap());
        let listed = watched.borrow_and_update().clone();
        let Listed::Holds(listing) = listed else {
            panic!("held")
        };
        assert_eq!(listing.terminals[0].title, "done");
        assert_eq!(listing.terminals[0].cwd, "/var");

        mux.titled(
            key.id,
            MetaUpdate::Both {
                title: "late".to_owned(),
                cwd: cwd("/opt"),
            },
        );
        assert!(!watched.has_changed().unwrap());
        assert_eq!(
            mux.ended(
                key.id,
                Exit::Code(1),
                EndedProgramStatuses::default(),
                FinalMeta {
                    title: Some("again".to_owned()),
                    cwd: None
                },
            ),
            AfterExit::Holds
        );
        assert!(!watched.has_changed().unwrap());
        let listing = mux.listing();
        assert_eq!(listing.terminals[0].title, "done");
        assert_eq!(listing.terminals[0].cwd, "/var");

        mux.close_terminal(key).unwrap();
        assert!(stand_in.is_closed());
    }

    #[test]
    fn closing_terminal_ended_removes_it_without_applying_final_metadata() {
        let mux = Mux::new();
        let wake = StandInWake::new();
        let (keeper, keeper_stand_in) = place_stand_in(&mux, &wake, Ends::Holds);
        let (closing, closing_stand_in) = place_stand_in(&mux, &wake, Ends::Closes);
        let mut watched = mux.watched();
        let _ = watched.borrow_and_update();

        assert_eq!(
            mux.ended(
                closing.id,
                Exit::Code(0),
                EndedProgramStatuses::default(),
                FinalMeta {
                    title: Some("bye".to_owned()),
                    cwd: Some(cwd("/tmp"))
                },
            ),
            AfterExit::Closed
        );
        assert!(closing_stand_in.is_closed());
        assert!(!keeper_stand_in.is_closed());
        assert!(watched.has_changed().unwrap());
        let Listed::Holds(listing) = watched.borrow_and_update().clone() else {
            panic!("keeper holds the mux open");
        };
        assert_eq!(listing.terminals.len(), 1);
        assert_eq!(listing.terminals[0].key.unwrap().id, keeper.id.said());

        mux.close_terminal(keeper).unwrap();
        assert!(keeper_stand_in.is_closed());
    }

    #[test]
    fn single_terminal_updates_skip_bounding_under_budget_and_settle_only_affected() {
        use std::collections::BTreeSet;

        use tokio::sync::oneshot;

        use crate::asked::{Colours, Greeting};
        use crate::program_status::{
            AppName, ChildId, ChildProgramStatus, Message, ProgramPhase, ProgramStatus,
            Snapshot as ProgramStatuses, Title,
        };

        let mux = Mux::new();
        let wake = StandInWake::new();
        let count = 64usize;
        let mut keys = Vec::with_capacity(count);
        let mut stand_ins = Vec::with_capacity(count);
        for _ in 0..count {
            let (key, mut stand_in) = place_stand_in(&mux, &wake, Ends::Holds);
            let _ = stand_in.take_wanted_changed();
            keys.push(key);
            stand_ins.push(stand_in);
        }

        let (out, _going) = crate::terminal::viewer_channel();
        let (gone, _let_go) = oneshot::channel();
        let client = mux
            .view(
                Greeting {
                    colours: Colours::default(),
                    runs_in: None,
                    scroll_frames: false,
                    client_session_id: None,
                },
                out,
                gone,
            )
            .unwrap();
        let shown_a = ShownKeys::try_from_set(BTreeSet::from([keys[0]])).unwrap();
        assert!(mux.show(client, &shown_a).unwrap().is_empty());
        assert!(stand_ins[0].take_wanted_changed());
        for stand_in in &mut stand_ins[1..] {
            assert!(!stand_in.take_wanted_changed());
        }

        let status = ProgramStatus {
            phase: ProgramPhase::Done {
                message: Message::from_raw_bytes(b"ok"),
            },
            app: Some(AppName::parse("agent").unwrap()),
            title: Title::from_raw_bytes(b"step"),
            at: None,
        };
        let statuses = ProgramStatuses::new(
            Some(status.clone()),
            vec![ChildProgramStatus {
                id: ChildId::parse("c1").unwrap(),
                status,
            }],
        )
        .unwrap();
        mux.program_statuses(keys[5].id, statuses);
        mux.titled(keys[5].id, MetaUpdate::Title("updated".to_owned()));
        for stand_in in &mut stand_ins {
            assert!(!stand_in.take_wanted_changed());
        }
        assert!(!mux.model.read().is_bounded());
        let listing = mux.listing();
        assert_eq!(listing.terminals.len(), count);
        assert_eq!(listing.terminals[5].title, "updated");
        assert_eq!(
            match listing.terminals[5].program.as_ref() {
                Some(api::terminal::Program::Runs(runs)) => {
                    runs.statuses.as_ref().map(|s| s.children.len())
                }
                _ => None,
            },
            Some(1)
        );

        let resized = Size::new(100, 30).unwrap();
        mux.size_terminal(keys[7], resized).unwrap();
        for (idx, stand_in) in stand_ins.iter_mut().enumerate() {
            assert_eq!(stand_in.take_wanted_changed(), idx == 7);
        }
        assert_eq!(stand_ins[7].wanted().size, resized);

        let shown_b = ShownKeys::try_from_set(BTreeSet::from([keys[3]])).unwrap();
        assert!(mux.show(client, &shown_b).unwrap().is_empty());
        for (idx, stand_in) in stand_ins.iter_mut().enumerate() {
            assert_eq!(stand_in.take_wanted_changed(), idx == 0 || idx == 3);
        }

        mux.unview(client);
        for (idx, stand_in) in stand_ins.iter_mut().enumerate() {
            assert_eq!(stand_in.take_wanted_changed(), idx == 3);
        }
    }

    fn heavy_children() -> crate::program_status::Snapshot {
        use crate::program_status::{
            AppName, ChildId, ChildProgramStatus, Message, ProgramPhase, ProgramStatus,
            RECORDS_MAX, Snapshot, Title,
        };

        let text = vec![b'x'; 256];
        let children = (0..RECORDS_MAX)
            .map(|index| ChildProgramStatus {
                id: ChildId::parse(&format!("c{index:02}")).unwrap(),
                status: ProgramStatus {
                    phase: ProgramPhase::Done {
                        message: Message::from_raw_bytes(&text),
                    },
                    app: Some(AppName::parse("agent").unwrap()),
                    title: Title::from_raw_bytes(&text),
                    at: None,
                },
            })
            .collect();
        Snapshot::new(None, children).unwrap()
    }

    fn heavy_resumes() -> lune_protocol::program_resume::TerminalResumes {
        use lune_protocol::program_resume::{
            ProcStart, ProcessName, ProcessPid, ProcessPlacement, RECORDS_PER_TERMINAL_MAX,
            ReportedAt, ResumeArgv, ResumeRecord, TerminalResumes,
        };

        let mut records = (1..=u32::try_from(RECORDS_PER_TERMINAL_MAX).unwrap()).map(|pid| {
            ResumeRecord::new(
                ProcessPid::new(pid).unwrap(),
                ProcStart::parse("100".to_owned()).unwrap(),
                1000,
                ProcessName::parse("nvim".to_owned()).unwrap(),
                None,
                None,
                ProcessPlacement::ShellHosted,
                ResumeArgv::parse(vec!["nvim".to_owned(), "x".repeat(8 * 1024)]).unwrap(),
                None,
                ReportedAt::from_parts(1_700_000_000, 0).unwrap(),
            )
        });
        let chosen = records.next().unwrap();
        TerminalResumes::new(chosen, records.collect()).unwrap()
    }

    fn children_listed(listing: &Listing) -> Vec<&api::ChildProgramStatus> {
        listing
            .terminals
            .iter()
            .filter_map(|t| match t.program.as_ref() {
                Some(api::terminal::Program::Runs(runs)) => runs.statuses.as_ref(),
                Some(api::terminal::Program::Ended(_)) | None => None,
            })
            .flat_map(|statuses| &statuses.children)
            .collect()
    }

    fn resumes_listed(listing: &Listing) -> Vec<&api::ResumeRecord> {
        let programs = listing.terminals.iter().map(|t| t.program.as_ref());
        programs
            .filter_map(|program| match program {
                Some(api::terminal::Program::Runs(runs)) => runs.resumes.as_ref(),
                Some(api::terminal::Program::Ended(_)) | None => None,
            })
            .flat_map(|resumes| resumes.chosen.iter().chain(&resumes.others))
            .collect()
    }

    fn fill_past_the_budget(
        mux: &std::sync::Arc<Mux>,
        wake: &StandInWake,
        weigh: impl Fn(&Mux, TerminalKey),
    ) -> Vec<(TerminalKey, StandIn)> {
        let mut placed = Vec::new();
        while !mux.model.read().is_bounded() {
            assert!(placed.len() < super::TERMINALS_MAX);
            let terminal = place_stand_in(mux, wake, Ends::Holds);
            weigh(mux, terminal.0);
            assert_published_as_rebuilt(mux);
            placed.push(terminal);
        }
        placed
    }

    fn change_each_way_past_the_budget(
        mux: &std::sync::Arc<Mux>,
        wake: &StandInWake,
        first: TerminalKey,
    ) {
        use std::collections::BTreeSet;

        use tokio::sync::oneshot;

        use crate::asked::{Colours, Greeting};

        mux.titled(first.id, MetaUpdate::Title("over".to_owned()));
        assert_eq!(mux.listing().terminals[0].title, "over");
        assert_published_as_rebuilt(mux);
        mux.size_terminal(first, Size::new(100, 30).unwrap())
            .unwrap();
        assert_published_as_rebuilt(mux);

        let (out, _going) = crate::terminal::viewer_channel();
        let (gone, _let_go) = oneshot::channel();
        let greeting = Greeting {
            colours: Colours::default(),
            runs_in: None,
            scroll_frames: false,
            client_session_id: None,
        };
        let client = mux.view(greeting, out, gone).unwrap();
        let shown = ShownKeys::try_from_set(BTreeSet::from([first])).unwrap();
        assert!(mux.show(client, &shown).unwrap().is_empty());
        assert_published_as_rebuilt(mux);
        mux.unview(client);
        assert_published_as_rebuilt(mux);

        let (light, _stand_in) = place_stand_in(mux, wake, Ends::Holds);
        assert_published_as_rebuilt(mux);
        mux.close_terminal(light).unwrap();
        assert_published_as_rebuilt(mux);
        assert!(mux.model.read().is_bounded());
    }

    #[test]
    fn a_listing_past_its_children_budget_is_published_as_rebuilt_and_recovers() {
        use lune_protocol::LISTING_CHILDREN_BYTES_MAX;

        use crate::program_status::{RECORDS_MAX, Snapshot};

        let mux = Mux::new();
        let wake = StandInWake::new();
        let placed = fill_past_the_budget(&mux, &wake, |mux, key| {
            mux.program_statuses(key.id, heavy_children());
        });
        let all = placed.len() * RECORDS_MAX;
        let bounded = mux.listing();
        let kept = children_listed(&bounded);
        assert!(kept.len() < all);
        let bytes: usize = kept.iter().map(|child| child.encoded_len() + 16).sum();
        assert!(bytes > LISTING_CHILDREN_BYTES_MAX / 2);
        assert!(bytes <= LISTING_CHILDREN_BYTES_MAX);
        change_each_way_past_the_budget(&mux, &wake, placed[0].0);

        let last = placed.last().unwrap().0;
        mux.program_statuses(last.id, Snapshot::default());
        assert!(!mux.model.read().is_bounded());
        assert_published_as_rebuilt(&mux);
        assert_eq!(children_listed(&mux.listing()).len(), all - RECORDS_MAX);

        mux.program_statuses(last.id, heavy_children());
        assert!(mux.model.read().is_bounded());
        assert_published_as_rebuilt(&mux);
        let exit = mux.ended(
            last.id,
            Exit::Code(0),
            EndedProgramStatuses::default(),
            FinalMeta::default(),
        );
        assert_eq!(exit, AfterExit::Holds);
        assert!(!mux.model.read().is_bounded());
        assert_published_as_rebuilt(&mux);
        assert_eq!(children_listed(&mux.listing()).len(), all - RECORDS_MAX);

        mux.close_terminal(placed[0].0).unwrap();
        assert_published_as_rebuilt(&mux);
        assert_eq!(children_listed(&mux.listing()).len(), all - 2 * RECORDS_MAX);
    }

    #[test]
    fn a_listing_past_its_resumes_budget_is_published_as_rebuilt_and_recovers() {
        use lune_protocol::LISTING_RESUMES_BYTES_MAX;
        use lune_protocol::program_resume::RECORDS_PER_TERMINAL_MAX;

        let mux = Mux::new();
        let wake = StandInWake::new();
        let placed = fill_past_the_budget(&mux, &wake, |mux, key| {
            mux.program_resumes(key.id, Some(heavy_resumes()));
        });
        let all = placed.len() * RECORDS_PER_TERMINAL_MAX;
        let bounded = mux.listing();
        let kept = resumes_listed(&bounded);
        assert!(kept.len() < all);
        let bytes: usize = kept.iter().map(|record| record.encoded_len() + 16).sum();
        assert!(bytes <= LISTING_RESUMES_BYTES_MAX);
        change_each_way_past_the_budget(&mux, &wake, placed[0].0);

        mux.close_terminal(placed.last().unwrap().0).unwrap();
        assert!(!mux.model.read().is_bounded());
        assert_published_as_rebuilt(&mux);
        let recovered = resumes_listed(&mux.listing()).len();
        assert_eq!(recovered, all - RECORDS_PER_TERMINAL_MAX);
    }

    #[test]
    fn a_listing_asked_for_once_a_terminal_is_closed_waits_to_be_without_it() {
        let mux = Mux::new();
        let wake = StandInWake::new();
        let (keeper, _keeper_stand_in) = place_stand_in(&mux, &wake, Ends::Holds);
        let (closing, closing_stand_in) = place_stand_in(&mux, &wake, Ends::Holds);
        let (said, heard) = std_mpsc::channel();

        let mut model = mux.model.write();
        assert!(model.close_placed(closing.id));
        assert!(closing_stand_in.is_closed());
        let asking = std::thread::spawn({
            let mux = std::sync::Arc::clone(&mux);
            move || said.send(listed(&mux)).unwrap()
        });
        lune_waits::never("a listing from before the close", || heard.try_recv().ok());
        assert_eq!(model.settle(), []);
        mux.publish_terminal(&model, closing.id, false);
        drop(model);

        assert_eq!(lune_waits::heard("the listing", &heard), [keeper.id.said()]);
        asking.join().unwrap();
    }

    #[test]
    fn placed_up_to_caps_below_starting_slots_and_advances_when_they_clear() {
        let mux = Mux::new();
        let wake = StandInWake::new();
        let mut watched = mux.watched();
        assert_eq!(
            watched.borrow_and_update().clone(),
            Listed::Holds(api::Listing::default())
        );

        let (first, _first_stand_in) = place_stand_in(&mux, &wake, Ends::Holds);
        assert_eq!(mux.listing().placed_up_to, first.id.said());
        assert!(watched.has_changed().unwrap());
        let _ = watched.borrow_and_update();

        let (slow_reserved, slow_asker) = mux.reserve_terminal().unwrap();
        let slow_key = slow_reserved.key();
        assert_eq!(mux.listing().placed_up_to, first.id.said());
        assert!(!watched.has_changed().unwrap());

        let (fast_reserved, fast_asker) = mux.reserve_terminal().unwrap();
        let fast_key = fast_reserved.key();
        let (control, placing, _fast_stand_in, _placement) = wake.terminal(size());
        let fast_terminal = Terminal::running(
            fast_key,
            tag(),
            size(),
            cwd("/fast"),
            ProcessId::new(200).unwrap(),
            Ends::Closes,
            control,
        );
        assert_eq!(
            fast_reserved.place(Ok((fast_terminal, placing))).unwrap(),
            fast_key
        );
        let _ = fast_asker.answered();
        assert_eq!(mux.listing().placed_up_to, slow_key.id.said() - 1);
        assert!(watched.has_changed().unwrap());
        let _ = watched.borrow_and_update();

        assert_eq!(
            mux.ended(
                fast_key.id,
                Exit::Code(0),
                EndedProgramStatuses::default(),
                FinalMeta::default(),
            ),
            AfterExit::Closed
        );
        assert_eq!(mux.listing().placed_up_to, slow_key.id.said() - 1);
        assert!(watched.has_changed().unwrap());
        let _ = watched.borrow_and_update();

        drop(slow_asker);
        assert_eq!(mux.listing().placed_up_to, fast_key.id.said());
        assert!(watched.has_changed().unwrap());
        let _ = watched.borrow_and_update();

        let (failed_reserved, failed_asker) = mux.reserve_terminal().unwrap();
        let failed_key = failed_reserved.key();
        let (later_reserved, later_asker) = mux.reserve_terminal().unwrap();
        let later_key = later_reserved.key();
        let (control, placing, _later_stand_in, _placement) = wake.terminal(size());
        let later_terminal = Terminal::running(
            later_key,
            tag(),
            size(),
            cwd("/later"),
            ProcessId::new(201).unwrap(),
            Ends::Holds,
            control,
        );
        assert_eq!(
            later_reserved.place(Ok((later_terminal, placing))).unwrap(),
            later_key
        );
        let _ = later_asker.answered();
        assert_eq!(mux.listing().placed_up_to, failed_key.id.said() - 1);
        assert!(watched.has_changed().unwrap());
        let _ = watched.borrow_and_update();

        drop(failed_reserved);
        let _ = failed_asker.answered();
        assert_eq!(mux.listing().placed_up_to, later_key.id.said());
        assert!(watched.has_changed().unwrap());
        let _ = watched.borrow_and_update();

        drop(slow_reserved);
        assert_eq!(mux.listing().placed_up_to, later_key.id.said());
        assert!(!watched.has_changed().unwrap());
    }
}

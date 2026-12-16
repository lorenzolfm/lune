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
        self.mux.change(|model| model.place(key, started))
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.mux.change(|model| model.unreserve(key.id));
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
            self.mux.change(|model| model.abandon(self.key));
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
        self.change(Model::end_if_unused);
    }

    pub fn end_unreached(&self, unreached: Unreached) -> Option<usize> {
        self.change(|model| model.end_unreached(unreached))
    }

    fn change<T>(&self, change: impl FnOnce(&mut Model) -> T) -> T {
        let mut model = self.model.lock();
        let changed = change(&mut model);
        model.settle();
        self.publish(&model);
        changed
    }

    fn change_viewers<T>(
        &self,
        when_ended: impl FnOnce(&Ending) -> T,
        change: impl FnOnce(&mut model::Holding) -> T,
    ) -> T {
        let mut model = self.model.lock();
        let (changed, viewers_changed) = model.change_viewers(when_ended, change);
        if viewers_changed {
            self.publish(&model);
        }
        changed
    }

    fn change_terminal_meta<E>(
        &self,
        lookup: impl FnOnce(&mut Model) -> Result<&mut Terminal, E>,
        change: impl FnOnce(&mut MetaMut<'_>),
    ) -> Result<(), E> {
        let mut model = self.model.lock();
        let terminal = lookup(&mut model)?;
        let modified = model::mutate_meta(terminal, change);
        if modified {
            self.publish(&model);
        }
        Ok(())
    }

    fn publish(&self, model: &Model) {
        let listed = model.listed();
        self.listing.send_if_modified(|said| {
            let modified = *said != listed;
            *said = listed;
            modified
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
        let key = self.change(Model::reserve)?;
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
        self.change(|model| {
            model.terminal(key)?;
            model.close(key.id);
            Ok(())
        })
    }

    pub fn size_terminal(&self, key: TerminalKey, size: Size) -> Result<(), Status> {
        let mut model = self.model.lock();
        if model.terminal_mut(key)?.set_size(size) {
            model.settle();
            self.publish(&model);
        }
        Ok(())
    }

    pub fn tag_terminal(&self, key: TerminalKey, tag: Tag) -> Result<(), Status> {
        self.change_terminal_meta(|model| model.terminal_mut(key), |meta| meta.set_tag(tag))
    }

    pub fn terminal(&self, key: TerminalKey) -> Result<TerminalSender, Status> {
        Ok(self.model.lock().terminal(key)?.sender())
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

    pub fn typed(&self, client: ClientId, terminal: TerminalKey) -> Result<TerminalSender, Status> {
        self.model.lock().typed(client, terminal)
    }

    pub fn unview(&self, client: ClientId) {
        self.change_viewers(|_| {}, |holding| holding.unview(client));
    }

    pub fn listing(&self) -> api::Listing {
        self.model.lock().listing()
    }

    pub fn lost(&self, terminal: TerminalId) {
        self.change(|model| model.close(terminal));
    }

    pub fn titled(&self, terminal: TerminalId, update: MetaUpdate) {
        let _ = self.change_terminal_meta(
            |model| model.terminal_of_id_mut(terminal).ok_or(()),
            |meta| match update {
                MetaUpdate::Title(title) => meta.set_title(title),
                MetaUpdate::Cwd(cwd) => meta.set_cwd(cwd),
                MetaUpdate::Both { title, cwd } => {
                    meta.set_title(title);
                    meta.set_cwd(cwd);
                }
            },
        );
    }

    pub fn looked(&self, terminal: TerminalId, foreground: Option<Foreground>, ran: Option<Doing>) {
        let _ = self.change_terminal_meta(
            |model| model.terminal_of_id_mut(terminal).ok_or(()),
            |meta| meta.set_looked(foreground, ran),
        );
    }

    pub fn program_statuses(&self, terminal: TerminalId, statuses: ProgramStatuses) {
        let _ = self.change_terminal_meta(
            |model| model.terminal_of_id_mut(terminal).ok_or(()),
            |meta| meta.set_program_statuses(statuses),
        );
    }

    pub fn program_resumes(&self, terminal: TerminalId, resumes: Option<TerminalResumes>) {
        let _ = self.change_terminal_meta(
            |model| model.terminal_of_id_mut(terminal).ok_or(()),
            |meta| meta.set_program_resumes(resumes),
        );
    }

    pub fn input_seen(&self, terminal: TerminalId, at: SystemTime) {
        let _ = self.change_terminal_meta(
            |model| model.terminal_of_id_mut(terminal).ok_or(()),
            |meta| meta.set_last_input_at(at),
        );
    }

    pub fn ended(
        &self,
        terminal: TerminalId,
        exit: Exit,
        statuses: EndedProgramStatuses,
        final_meta: FinalMeta,
    ) -> AfterExit {
        let mut model = self.model.lock();
        let outcome = model.ended(terminal, exit, statuses, final_meta);
        let (after, changed) = match outcome {
            EndedOutcome::Missing => (AfterExit::Closed, false),
            EndedOutcome::Closed => (AfterExit::Closed, true),
            EndedOutcome::Held => (AfterExit::Holds, true),
            EndedOutcome::AlreadyEnded => (AfterExit::Holds, false),
        };
        if changed {
            model.settle();
            self.publish(&model);
        }
        after
    }
}

mod model {
    use std::collections::BTreeMap;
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
        AbsoluteCwd, Colours, Ends, Greeting, SHOWN_MAX, ShownKeys, Size, Tag, TerminalKey,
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

    #[derive(Default)]
    pub(super) struct Holding {
        terminals: Terminals,
        viewers: Viewers,
    }

    #[derive(Default)]
    struct Terminals {
        last: Option<TerminalId>,
        slots: Slots,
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

        fn iter_mut(&mut self) -> impl Iterator<Item = (&TerminalId, &mut Slot)> {
            self.0.iter_mut()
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
        made: Made,
        tag: Tag,
        size: Size,
        title: String,
        cwd: AbsoluteCwd,
        program: Program,
        control: TerminalControl,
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
        ) -> Result<Vec<Status>, Status> {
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
            self.shows = now;
            Ok(gone)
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

    impl MetaMut<'_> {
        pub(super) fn set_tag(&mut self, tag: Tag) {
            if self.terminal.tag != tag {
                self.terminal.tag = tag;
                self.modified = true;
            }
        }

        pub(super) fn set_title(&mut self, title: String) {
            if matches!(self.terminal.program, Program::Runs { .. }) && self.terminal.title != title
            {
                self.terminal.title = title;
                self.modified = true;
            }
        }

        pub(super) fn set_cwd(&mut self, cwd: AbsoluteCwd) {
            if matches!(self.terminal.program, Program::Runs { .. }) && self.terminal.cwd != cwd {
                self.terminal.cwd = cwd;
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
            self.modified = true;
        }
    }

    impl Terminal {
        pub(super) fn running(
            made: Made,
            tag: Tag,
            size: Size,
            cwd: AbsoluteCwd,
            pid: ProcessId,
            ends: Ends,
            control: TerminalControl,
        ) -> Terminal {
            Terminal {
                made,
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
            true
        }

        fn key(&self, id: TerminalId) -> TerminalKey {
            TerminalKey {
                id,
                made: self.made,
            }
        }

        fn said(&self, id: TerminalId) -> api::Terminal {
            let (program, statuses) = match &self.program {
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
                    let said_statuses = statuses.to_mux();
                    let last_input_at = last_input_at.map(Into::into);
                    let program = api::terminal::Program::Runs(api::Running {
                        pid: pid.get(),
                        foreground,
                        ran,
                        resumes,
                        statuses: said_statuses.clone(),
                        viewers: *viewers,
                        last_input_at,
                    });
                    (program, said_statuses)
                }
                Program::Ended { exit, statuses } => {
                    let mut ended = exit.said();
                    ended.statuses = statuses.to_ended_mux();
                    (api::terminal::Program::Ended(ended), statuses.to_mux())
                }
            };
            api::Terminal {
                key: Some(self.key(id).said()),
                tag: self.tag.said(),
                size: Some(self.size.said()),
                title: self.title.clone(),
                cwd: self.cwd.as_str().to_owned(),
                program: Some(program),
                statuses,
            }
        }
    }

    impl Model {
        pub(super) fn new() -> Model {
            Model::Holds(Holding::default())
        }

        pub(super) fn settle(&mut self) {
            if let Model::Holds(holding) = self {
                let _ = holding.settle();
            }
        }

        pub(super) fn change_viewers<T>(
            &mut self,
            when_ended: impl FnOnce(&Ending) -> T,
            change: impl FnOnce(&mut Holding) -> T,
        ) -> (T, bool) {
            match self {
                Model::Holds(holding) => {
                    let changed = change(holding);
                    let viewers_changed = holding.settle();
                    (changed, viewers_changed)
                }
                Model::Ended(ending) => (when_ended(ending), false),
            }
        }

        pub(super) fn listed(&self) -> Listed {
            match self {
                Model::Holds(holding) => Listed::Holds(holding.terminals.listing()),
                Model::Ended(ending) => Listed::Ended(ending.clone()),
            }
        }

        pub(super) fn listing(&self) -> api::Listing {
            match self {
                Model::Holds(holding) => holding.terminals.listing(),
                Model::Ended(_) => api::Listing::default(),
            }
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
            assert_eq!(terminal.made, key.made);
            let slots = std::mem::take(&mut holding.terminals.slots);
            match slots.place(key.id, Box::new(terminal)) {
                Ok(next) => {
                    holding.terminals.slots = next;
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

        pub(super) fn abandon(&mut self, key: TerminalKey) {
            let Model::Holds(holding) = self else {
                return;
            };
            match &mut holding.terminals.slots {
                Slots::WaitingFirst(pending) => {
                    let Some(slot) = pending.get_mut(&key.id) else {
                        return;
                    };
                    match slot {
                        PendingSlot::Starting => *slot = PendingSlot::Abandoned,
                        PendingSlot::Abandoned => {
                            unreachable!("terminal {} is abandoned once", key.id)
                        }
                    }
                }
                Slots::Active(active) => {
                    let Some(slot) = active.get_mut(key.id) else {
                        return;
                    };
                    match slot {
                        Slot::Starting => *slot = Slot::Abandoned,
                        Slot::Abandoned => {
                            unreachable!("terminal {} is abandoned once", key.id)
                        }
                        Slot::Placed(placed) => {
                            assert_eq!(placed.made, key.made, "terminal {} keeps its key", key.id);
                            let closed = self.close_placed(key.id);
                            assert!(closed, "placed terminal {} closes", key.id);
                        }
                    }
                }
            }
        }

        pub(super) fn unreserve(&mut self, terminal: TerminalId) {
            let Model::Holds(holding) = self else {
                return;
            };
            let slots = std::mem::take(&mut holding.terminals.slots);
            match slots.unreserve(terminal) {
                Some(next) => holding.terminals.slots = next,
                None => *self = Model::Ended(Ending::Emptied),
            }
        }

        pub(super) fn end_if_unused(&mut self) {
            let Model::Holds(holding) = self else {
                return;
            };
            let slots = std::mem::take(&mut holding.terminals.slots);
            match slots.end_first_wait() {
                Some(next) => holding.terminals.slots = next,
                None => *self = Model::Ended(Ending::Emptied),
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

        pub(super) fn close(&mut self, terminal: TerminalId) {
            let _ = self.close_placed(terminal);
        }

        fn close_placed(&mut self, terminal: TerminalId) -> bool {
            let Model::Holds(holding) = self else {
                return false;
            };
            let slots = std::mem::take(&mut holding.terminals.slots);
            let (removed, remaining) = slots.remove_placed(terminal);
            let Some(closed) = removed else {
                holding.terminals.slots = remaining.expect("unremoved slots stay intact");
                return false;
            };
            let key = closed.key(terminal);
            closed.control.close();
            assert!(holding.viewers.viewing.len() <= CLIENTS_MAX);
            for (client, viewing) in &mut holding.viewers.viewing {
                if viewing.shows.remove(&key) {
                    told_closed(*client, &viewing.out, key);
                }
            }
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
            let Some(found) = self.terminal_of_id_mut(terminal) else {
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
                    if let Some(title) = final_meta.title {
                        found.title = title;
                    }
                    if let Some(cwd) = final_meta.cwd {
                        found.cwd = cwd;
                    }
                    found.program = Program::Ended { exit, statuses };
                    EndedOutcome::Held
                }
                Program::Ended { .. } => EndedOutcome::AlreadyEnded,
            }
        }

        pub(super) fn terminal_of_id_mut(&mut self, terminal: TerminalId) -> Option<&mut Terminal> {
            let Model::Holds(holding) = self else {
                return None;
            };
            holding.terminals.placed_mut(terminal)
        }

        pub(super) fn terminal(&self, key: TerminalKey) -> Result<&Terminal, Status> {
            let Model::Holds(holding) = self else {
                return Err(unmade(key));
            };
            holding.terminals.terminal(key)
        }

        pub(super) fn terminal_mut(&mut self, key: TerminalKey) -> Result<&mut Terminal, Status> {
            let Model::Holds(holding) = self else {
                return Err(unmade(key));
            };
            let found = holding
                .terminals
                .placed_mut(key.id)
                .filter(|found| found.made == key.made);
            found.ok_or_else(|| unmade(key))
        }

        pub(super) fn typed(
            &self,
            client: ClientId,
            terminal: TerminalKey,
        ) -> Result<TerminalSender, Status> {
            let Model::Holds(holding) = self else {
                return Err(no_client(client));
            };
            holding.typed(client, terminal)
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

        fn placed_iter_mut(&mut self) -> impl Iterator<Item = (TerminalId, &mut Terminal)> {
            let iter = match &mut self.slots {
                Slots::WaitingFirst(_) => None,
                Slots::Active(active) => {
                    Some(active.iter_mut().filter_map(|(&id, slot)| match slot {
                        Slot::Placed(terminal) => Some((id, terminal.as_mut())),
                        Slot::Starting | Slot::Abandoned => None,
                    }))
                }
            };
            iter.into_iter().flatten()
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
                Some(Slot::Placed(terminal)) if terminal.made == key.made => Ok(terminal),
                Some(Slot::Placed(_) | Slot::Starting | Slot::Abandoned) | None => Err(unmade(key)),
            }
        }

        fn listing(&self) -> api::Listing {
            let mut terminals: Vec<api::Terminal> = self
                .placed()
                .map(|(id, terminal)| terminal.said(id))
                .collect();
            assert!(terminals.len() <= TERMINALS_MAX);
            bound_listing_children(
                &mut terminals,
                LISTING_CHILDREN_BYTES_MAX / LISTING_CHILDREN_DUAL_WRITE_COPIES,
            );
            bound_listing_resumes(&mut terminals, LISTING_RESUMES_BYTES_MAX);
            api::Listing { terminals }
        }
    }

    const LISTING_CHILDREN_DUAL_WRITE_COPIES: usize = 2;

    pub(super) fn bound_listing_children(terminals: &mut [api::Terminal], budget: usize) {
        bound_fair(
            terminals,
            |terminal| {
                terminal
                    .statuses
                    .as_mut()
                    .map(|statuses| &mut statuses.children)
            },
            |child| child.encoded_len().saturating_add(16),
            budget,
        );
        for terminal in terminals {
            let kept_children = terminal
                .statuses
                .as_ref()
                .map_or(0, |statuses| statuses.children.len());
            if terminal
                .statuses
                .as_ref()
                .is_some_and(|statuses| statuses.root.is_none() && statuses.children.is_empty())
            {
                terminal.statuses = None;
            }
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
        bound_fair(
            &mut lists,
            Option::as_mut,
            |record| record.encoded_len().saturating_add(16),
            budget,
        );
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

    impl Holding {
        pub(super) fn view(
            &mut self,
            greeting: Greeting,
            out: ViewerOut,
            gone: oneshot::Sender<()>,
        ) -> Result<ClientId, Status> {
            refuse_if_full(self.viewers.viewing.len(), CLIENTS_MAX, "clients")?;
            let client = ClientId::next(&mut self.viewers.last_client);
            let Greeting { colours, runs_in } = greeting;
            let viewing = Viewing {
                out,
                colours,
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
            viewing.shows.replace(keys, |key, existing| {
                terminals.terminal(key)?;
                Ok(existing.unwrap_or_else(|| Arrival::next(last_arrival)))
            })
        }

        pub(super) fn unview(&mut self, client: ClientId) {
            self.viewers.viewing.remove(&client);
        }

        fn typed(&self, client: ClientId, terminal: TerminalKey) -> Result<TerminalSender, Status> {
            let viewing = self
                .viewers
                .viewing
                .get(&client)
                .ok_or_else(|| no_client(client))?;
            if !viewing.shows.contains(&terminal) {
                let not_shown = format!("terminal {} is not shown", terminal.id);
                return Err(Status::failed_precondition(not_shown));
            }
            let terminal = self
                .terminals
                .terminal(terminal)
                .expect("a shown terminal is the model's");
            Ok(terminal.sender())
        }

        fn settle(&mut self) -> bool {
            assert!(self.viewers.viewing.len() <= CLIENTS_MAX);
            assert!(self.terminals.slots.len() <= TERMINALS_MAX);
            match &self.terminals.slots {
                Slots::WaitingFirst(pending) => {
                    for &id in pending.keys() {
                        let last = self
                            .terminals
                            .last
                            .expect("a held slot has a last terminal id");
                        assert!(id <= last, "terminal {id} never passes last {last}");
                    }
                }
                Slots::Active(active) => {
                    for (&id, _) in active.iter() {
                        let last = self
                            .terminals
                            .last
                            .expect("a held slot has a last terminal id");
                        assert!(id <= last, "terminal {id} never passes last {last}");
                    }
                }
            }
            let mut by_terminal: BTreeMap<TerminalKey, Vec<Viewer>> = BTreeMap::new();
            for (client, viewing) in &self.viewers.viewing {
                let last_client = self
                    .viewers
                    .last_client
                    .expect("a viewer has a last client id");
                assert!(
                    *client <= last_client,
                    "viewer {client} never passes last {last_client}"
                );
                for (key, &came) in viewing.shows.iter() {
                    let last_arrival = self
                        .viewers
                        .last_arrival
                        .expect("a shown terminal has a last arrival");
                    assert!(came <= last_arrival, "viewer arrival never passes counter");
                    let frames = viewing.out.clone();
                    let colours = viewing.colours;
                    let viewer = Viewer {
                        client: *client,
                        frames,
                        colours,
                        came,
                    };
                    by_terminal.entry(*key).or_default().push(viewer);
                }
            }
            let mut viewers_changed = false;
            for (id, terminal) in self.terminals.placed_iter_mut() {
                let viewers = by_terminal.remove(&terminal.key(id)).unwrap_or_default();
                let count = u32::try_from(viewers.len()).expect("viewer count fits u32");
                if let Program::Runs { viewers: held, .. } = &mut terminal.program
                    && *held != count
                {
                    *held = count;
                    viewers_changed = true;
                }
                terminal.control.want(Wanted {
                    size: terminal.size,
                    viewers: viewers.into(),
                });
            }
            assert!(
                by_terminal.is_empty(),
                "every shown terminal is the model's"
            );
            viewers_changed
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
        let closed = api::to_viewer::Event::Closed(api::Closed {
            terminal: Some(key.said()),
        });
        if let Err(TrySendError::Full(_)) = out.try_send(Ok(api::ToViewer {
            event: Some(closed),
        })) {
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
        key.made,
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
        Mux::new().change(|_| panic!("the model's assertion fails"));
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

    fn place_stand_in(
        mux: &std::sync::Arc<Mux>,
        wake: &StandInWake,
        ends: Ends,
    ) -> (TerminalKey, StandIn) {
        let reserved = reserve_untracked(mux);
        let key = reserved.key();
        let pid = ProcessId::new(key.id.said()).expect("terminal id is a valid test pid");
        let (control, placing, stand_in, placement) = wake.terminal(size());
        let terminal = Terminal::running(key.made, tag(), size(), cwd("/"), pid, ends, control);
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
        assert_eq!(*mux.watched().borrow(), Listed::Holds(Listing::default()));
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
    fn listing_children_are_fair_bounded_across_legacy_and_scoped_statuses() {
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
        let ended_legacy_root = api::ProgramStatus {
            phase: Some(api::program_status::Phase::Done(api::ProgramStatusDone {
                message: None,
            })),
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
                    statuses: Some(statuses.clone()),
                    viewers: 0,
                    last_input_at: None,
                })),
                statuses: Some(statuses),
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
            statuses: Some(api::ProgramStatuses {
                root: with_root.then(|| ended_legacy_root.clone()),
                children: child_ids
                    .iter()
                    .map(|cid| make_running_child(cid))
                    .collect(),
            }),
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
        let summary = |terminals: &[api::Terminal]| -> Vec<(Option<usize>, Option<usize>)> {
            terminals
                .iter()
                .map(|t| {
                    let legacy = t.statuses.as_ref().map(|s| s.children.len());
                    let scoped = match t.program.as_ref() {
                        Some(api::terminal::Program::Runs(r)) => {
                            r.statuses.as_ref().map(|s| s.children.len())
                        }
                        Some(api::terminal::Program::Ended(e)) => {
                            e.statuses.as_ref().map(|s| s.children.len())
                        }
                        None => None,
                    };
                    (legacy, scoped)
                })
                .collect()
        };
        assert_eq!(
            summary(&terminals),
            [
                (Some(2), Some(2)),
                (Some(1), Some(1)),
                (Some(1), Some(1)),
                (Some(1), Some(1)),
            ]
        );

        bound_listing_children(&mut terminals, unit_cost * 2);
        assert_eq!(
            summary(&terminals),
            [
                (Some(1), Some(1)),
                (Some(1), Some(1)),
                (None, None),
                (None, None),
            ]
        );

        bound_listing_children(&mut terminals, 0);
        assert_eq!(
            summary(&terminals),
            [
                (Some(0), Some(0)),
                (Some(0), Some(0)),
                (None, None),
                (None, None),
            ]
        );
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
}

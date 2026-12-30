use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use lune_protocol::said::Said;
use luned::folder;

use crate::folder_watch::{System, Watch};
use crate::host::{Event, ToLoop};
use crate::ledger::{self, Key, Ledger, Mark, Marks, Session};
use crate::live::{Lists, Missing};
use crate::machines::Machine;
use crate::state::{self, Changes, DirTarget, Loaded, Observed, ReadOutcome, WriteClock};

const DWELL: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub enum Lost<'a> {
    Folder(&'a folder::Refusal),
    Unshared(&'a Said),
    Ledger(&'a ledger::Lost),
}

impl fmt::Display for Lost<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Lost::Folder(refusal) => refusal.fmt(f),
            Lost::Unshared(why) => why.fmt(f),
            Lost::Ledger(lost) => lost.fmt(f),
        }
    }
}

enum Unshared {
    Folder(folder::Refusal),
    Why(Said),
}

#[derive(Default)]
struct Local {
    seen: Marks<Key>,
    stayed: Marks<Session>,
    unread: Marks<Key>,
}

struct Shared {
    seen: Ledger<Key>,
    stayed: Ledger<Session>,
    unread: Ledger<Key>,
}

enum Ledgers {
    Shared(Box<Shared>),
    Unshared { local: Local, why: Option<Unshared> },
}

impl Default for Ledgers {
    fn default() -> Self {
        Ledgers::Unshared {
            local: Local::default(),
            why: None,
        }
    }
}

impl Ledgers {
    fn seen_get(&self, key: Key) -> Option<SystemTime> {
        match self {
            Ledgers::Shared(shared) => shared.seen.get(key),
            Ledgers::Unshared { local, .. } => local.seen.get(key),
        }
    }

    fn seen_set(&mut self, key: Key, moment: Option<SystemTime>) -> bool {
        match self {
            Ledgers::Shared(shared) => shared.seen.set(key, moment),
            Ledgers::Unshared { local, .. } => {
                local.seen.set(key, moment);
                false
            }
        }
    }

    fn stayed_get(&self, session: Session) -> Option<SystemTime> {
        match self {
            Ledgers::Shared(shared) => shared.stayed.get(session),
            Ledgers::Unshared { local, .. } => local.stayed.get(session),
        }
    }

    fn stayed_set(&mut self, session: Session, moment: Option<SystemTime>) -> bool {
        match self {
            Ledgers::Shared(shared) => shared.stayed.set(session, moment),
            Ledgers::Unshared { local, .. } => {
                local.stayed.set(session, moment);
                false
            }
        }
    }

    fn unread_get(&self, key: Key) -> Option<SystemTime> {
        match self {
            Ledgers::Shared(shared) => shared.unread.get(key),
            Ledgers::Unshared { local, .. } => local.unread.get(key),
        }
    }

    fn unread_set(&mut self, key: Key, moment: Option<SystemTime>) -> bool {
        match self {
            Ledgers::Shared(shared) => shared.unread.set(key, moment),
            Ledgers::Unshared { local, .. } => {
                local.unread.set(key, moment);
                false
            }
        }
    }

    fn kept_sessions(&self) -> BTreeSet<Session> {
        match self {
            Ledgers::Shared(shared) => shared.stayed.kept().collect(),
            Ledgers::Unshared { local, .. } => local.stayed.kept().collect(),
        }
    }

    fn kept_views(&self) -> BTreeSet<Key> {
        match self {
            Ledgers::Shared(shared) => shared.seen.kept().chain(shared.unread.kept()).collect(),
            Ledgers::Unshared { local, .. } => {
                local.seen.kept().chain(local.unread.kept()).collect()
            }
        }
    }

    fn forget_sessions(&mut self, gone: &BTreeSet<Session>) -> bool {
        match self {
            Ledgers::Shared(shared) => shared.stayed.forget(gone),
            Ledgers::Unshared { local, .. } => {
                local.stayed.forget(gone);
                false
            }
        }
    }

    fn forget_views(&mut self, gone: &BTreeSet<Key>) -> bool {
        match self {
            Ledgers::Shared(shared) => shared.seen.forget(gone) | shared.unread.forget(gone),
            Ledgers::Unshared { local, .. } => {
                local.seen.forget(gone);
                local.unread.forget(gone);
                false
            }
        }
    }

    fn revisions(&self) -> [u64; 3] {
        match self {
            Ledgers::Shared(shared) => [
                shared.seen.kept_revision(),
                shared.stayed.kept_revision(),
                shared.unread.kept_revision(),
            ],
            Ledgers::Unshared { local, .. } => [
                local.seen.kept_revision(),
                local.stayed.kept_revision(),
                local.unread.kept_revision(),
            ],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(test, derive(Default))]
pub struct Update {
    pub seen: Option<ledger::Update<Key>>,
    pub stayed: Option<ledger::Update<Session>>,
    pub unread: Option<ledger::Update<Key>>,
}

impl Update {
    fn is_empty(&self) -> bool {
        self.seen.is_none() && self.stayed.is_none() && self.unread.is_none()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dwell {
    pub rows: bool,
    pub lost: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Forgot {
    pub rows: bool,
    pub lost: bool,
}

#[derive(Default)]
pub struct News {
    ledgers: Ledgers,
    dwelling: Option<(Machine, Key, SystemTime, Instant)>,
    projects_missing: Missing<Session>,
    views_missing: Missing<Key>,
    listed_revisions: Option<[u64; 3]>,
}

impl News {
    pub fn within(runtime: &Path) -> Self {
        let ledgers = match folder::make(runtime) {
            Ok(folder) => Ledgers::Shared(Box::new(Shared {
                seen: Ledger::within(folder.path().join("seen")),
                stayed: Ledger::within(folder.path().join("stayed")),
                unread: Ledger::within(folder.path().join("unread")),
            })),
            Err(refusal) => Ledgers::Unshared {
                local: Local::default(),
                why: Some(Unshared::Folder(refusal)),
            },
        };
        News {
            ledgers,
            ..News::default()
        }
    }

    pub fn unshared(why: Said) -> Self {
        News {
            ledgers: Ledgers::Unshared {
                local: Local::default(),
                why: Some(Unshared::Why(why)),
            },
            ..News::default()
        }
    }

    pub fn lost(&self) -> Option<Lost<'_>> {
        match &self.ledgers {
            Ledgers::Unshared { why: None, .. } => None,
            Ledgers::Unshared {
                why: Some(Unshared::Folder(refusal)),
                ..
            } => Some(Lost::Folder(refusal)),
            Ledgers::Unshared {
                why: Some(Unshared::Why(why)),
                ..
            } => Some(Lost::Unshared(why)),
            Ledgers::Shared(shared) => shared
                .seen
                .lost()
                .or(shared.stayed.lost())
                .or(shared.unread.lost())
                .map(Lost::Ledger),
        }
    }

    pub fn apply(&mut self, update: Update) -> bool {
        let Ledgers::Shared(shared) = &mut self.ledgers else {
            return false;
        };
        if let Some(stayed) = update.stayed {
            shared.stayed.apply(stayed);
        }
        let seen = update.seen.is_some_and(|seen| shared.seen.apply(seen));
        let unread = update
            .unread
            .is_some_and(|unread| shared.unread.apply(unread));
        unread || seen
    }

    #[cfg(test)]
    pub fn reload(&mut self) -> bool {
        let Ledgers::Shared(shared) = &mut self.ledgers else {
            return false;
        };
        shared.stayed.reload();
        let seen = shared.seen.reload();
        shared.unread.reload() || seen
    }

    pub fn is_new(&self, key: Key, finished: Option<SystemTime>) -> bool {
        finished.is_some_and(|finished| {
            self.ledgers
                .seen_get(key)
                .is_none_or(|seen| seen < finished)
        })
    }

    pub fn is_unread(&self, key: Key) -> bool {
        self.ledgers.unread_get(key).is_some()
    }

    pub fn last_seen(&self, session: Session) -> Option<SystemTime> {
        self.ledgers.stayed_get(session)
    }

    pub fn mark_unread(&mut self, key: Key, now: SystemTime) {
        let _ = self.ledgers.unread_set(key, Some(now));
    }

    pub fn read(&mut self, key: Key, finished: Option<SystemTime>, _now: SystemTime) {
        let _ = self.saw(key, finished);
        if self.is_unread(key) {
            let _ = self.ledgers.unread_set(key, None);
        }
    }

    pub fn dwell(
        &mut self,
        here: Option<(&Machine, Key)>,
        finished: impl Fn(&Machine, Key) -> Option<SystemTime>,
        now: SystemTime,
        at: Instant,
    ) -> Dwell {
        let (left, dwelling) = match (self.dwelling.take(), here) {
            (Some(was), Some((machine, here))) if was.0 == *machine && was.1 == here => {
                (None, Some(was))
            }
            (was, here) => (
                was,
                here.map(|(machine, here)| (machine.clone(), here, now, at)),
            ),
        };
        let mut dwell = Dwell::default();
        for (machine, key, since, from) in left.as_ref().into_iter().chain(dwelling.as_ref()) {
            if at.duration_since(*from) >= DWELL {
                let visited = self.visit(*key, *since, finished(machine, *key), now);
                dwell.rows |= visited.rows;
                dwell.lost |= visited.lost;
            }
        }
        self.dwelling = dwelling;
        dwell
    }

    fn visit(
        &mut self,
        key: Key,
        since: SystemTime,
        finished: Option<SystemTime>,
        now: SystemTime,
    ) -> Dwell {
        let mut lost = false;
        if self
            .ledgers
            .stayed_get(key.session)
            .is_none_or(|stayed| stayed < since)
        {
            lost |= self.ledgers.stayed_set(key.session, Some(now));
        }
        let mut dwell = self.saw(key, finished);
        dwell.lost |= lost;
        if self
            .ledgers
            .unread_get(key)
            .is_some_and(|marked| marked < since)
        {
            dwell.lost |= self.ledgers.unread_set(key, None);
            dwell.rows = true;
        }
        dwell
    }

    fn saw(&mut self, key: Key, finished: Option<SystemTime>) -> Dwell {
        if !self.is_new(key, finished) {
            return Dwell::default();
        }
        let lost = self.ledgers.seen_set(key, finished);
        Dwell { rows: true, lost }
    }

    pub fn list(&mut self, live_moved: bool, live: Option<&Lists>, at: Instant) -> Forgot {
        if !live_moved && !self.relists(at) {
            return Forgot::default();
        }
        self.listed(live, at)
    }

    fn relists(&self, at: Instant) -> bool {
        let due = [self.projects_missing.due(), self.views_missing.due()];
        self.listed_revisions != Some(self.revisions())
            || due.into_iter().flatten().any(|due| due <= at)
    }

    fn listed(&mut self, live: Option<&Lists>, at: Instant) -> Forgot {
        let mut lost = false;
        let kept = self.ledgers.kept_sessions();
        let gone = self.projects_missing.gone(&kept, live, at);
        lost |= self.ledgers.forget_sessions(&gone);
        let kept = self.ledgers.kept_views();
        let gone = self.views_missing.gone(&kept, live, at);
        let rows = gone.iter().any(|key| {
            self.ledgers.seen_get(*key).is_some() || self.ledgers.unread_get(*key).is_some()
        });
        lost |= self.ledgers.forget_views(&gone);
        self.listed_revisions = Some(self.revisions());
        assert!(!self.relists(at), "the news lists nothing again at once");
        Forgot { rows, lost }
    }

    fn revisions(&self) -> [u64; 3] {
        self.ledgers.revisions()
    }

    fn dirs(&self) -> Vec<&Path> {
        match &self.ledgers {
            Ledgers::Shared(shared) => {
                [shared.seen.dir(), shared.stayed.dir(), shared.unread.dir()]
                    .into_iter()
                    .flatten()
                    .collect()
            }
            Ledgers::Unshared { .. } => Vec::new(),
        }
    }
    fn targets(&self) -> Option<Targets> {
        let Ledgers::Shared(shared) = &self.ledgers else {
            return None;
        };
        Some(Targets {
            seen: Target::of(&shared.seen),
            stayed: Target::of(&shared.stayed),
            unread: Target::of(&shared.unread),
        })
    }
}

enum LoadedLedger<M> {
    Delta(Vec<ledger::Change<M>>),
    Snapshot(ledger::Scanned<M>),
}

impl<M> LoadedLedger<M> {
    fn into_update(self, observed: Observed) -> ledger::Update<M> {
        match self {
            LoadedLedger::Delta(changes) => ledger::Update::Delta { observed, changes },
            LoadedLedger::Snapshot(ledger::Scanned { moments, leftovers }) => {
                ledger::Update::Snapshot {
                    observed,
                    moments,
                    leftovers,
                }
            }
        }
    }
}

struct Target {
    dir: DirTarget,
    write_clock: WriteClock,
}

impl Target {
    fn of<M: Mark>(ledger: &Ledger<M>) -> Option<Self> {
        let dir = ledger.dir()?.to_owned();
        Some(Self {
            dir: DirTarget::new(dir),
            write_clock: ledger.write_clock(),
        })
    }

    fn read_snapshot<M: Mark>(&self) -> Option<LoadedLedger<M>> {
        ledger::scan(self.dir.dir()).map(LoadedLedger::Snapshot)
    }

    fn read_changes<M: Mark>(&self, changes: &Changes) -> Option<LoadedLedger<M>> {
        match changes {
            Changes::Rescan => self.read_snapshot(),
            Changes::Paths(paths) => {
                assert!(!paths.is_empty(), "watched news paths are never empty");
                assert!(
                    paths.len() <= state::PATHS_MAX,
                    "watched news paths never exceed PATHS_MAX"
                );
                let mut rescan = false;
                let mut deltas = Vec::new();
                for path in paths {
                    if self.dir.matches_dir(path) {
                        rescan = true;
                        break;
                    }
                    if self.dir.owns(path)
                        && let Some(change) = ledger::read_path::<M>(path)
                    {
                        deltas.push(change);
                    }
                }
                if rescan {
                    self.read_snapshot()
                } else if deltas.is_empty() {
                    None
                } else {
                    Some(LoadedLedger::Delta(deltas))
                }
            }
        }
    }

    fn load<M: Mark>(&self, changes: &Changes) -> (Option<ledger::Update<M>>, bool) {
        match self
            .write_clock
            .read_stable(|| self.read_changes::<M>(changes))
        {
            ReadOutcome::Settled(observed, loaded) => (Some(loaded.into_update(observed)), false),
            ReadOutcome::Raced(observed, loaded) => (Some(loaded.into_update(observed)), true),
            ReadOutcome::Empty => (None, false),
            ReadOutcome::RacedEmpty => (None, true),
        }
    }
}

struct Targets {
    seen: Option<Target>,
    stayed: Option<Target>,
    unread: Option<Target>,
}

impl Targets {
    fn load(&self, changes: &Changes) -> (Option<Update>, bool) {
        let (seen, seen_raced) = self
            .seen
            .as_ref()
            .map_or((None, false), |target| target.load(changes));
        let (stayed, stayed_raced) = self
            .stayed
            .as_ref()
            .map_or((None, false), |target| target.load(changes));
        let (unread, unread_raced) = self
            .unread
            .as_ref()
            .map_or((None, false), |target| target.load(changes));
        let update = Update {
            seen,
            stayed,
            unread,
        };
        let raced = seen_raced || stayed_raced || unread_raced;
        ((!update.is_empty()).then_some(update), raced)
    }
}

pub fn watch(system: &System, news: &News, events: ToLoop) -> notify::Result<Watch> {
    let dirs = news.dirs();
    let targets = news.targets();
    state::watch(system, &dirs, events, move |changes| {
        let Some(targets) = targets.as_ref() else {
            return Loaded {
                event: None,
                raced: false,
            };
        };
        let (update, raced) = targets.load(changes);
        Loaded {
            event: update.map(|update| Event::News(Box::new(update))),
            raced,
        }
    })
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::LazyLock;

    use super::*;
    use crate::live::GONE;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    fn ms(millis: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(millis)
    }

    fn steady(now: SystemTime) -> Instant {
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        *START + now.duration_since(SystemTime::UNIX_EPOCH).unwrap()
    }

    fn dwell(news: &mut News, here: Option<Key>, now: SystemTime) -> bool {
        news.dwell(
            here.map(|key| (&Machine::Local, key)),
            |_, key| finished(key),
            now,
            steady(now),
        )
        .rows
    }

    fn session(project: u64) -> Session {
        Session::Project(lune_domain::projects::ProjectId::of(project).unwrap())
    }

    fn id(view: u64) -> lune_domain::projects::ViewId {
        lune_domain::projects::ViewId::of(view).unwrap()
    }

    fn view(view: u64) -> Key {
        Key {
            session: session(10),
            view: id(view),
        }
    }

    fn finished(key: Key) -> Option<SystemTime> {
        match key.view.get() {
            1 => Some(at(100)),
            2 => Some(ms(101_999)),
            _ => None,
        }
    }

    fn new(news: &News) -> [bool; 2] {
        [1, 2].map(|id| news.is_new(view(id), finished(view(id))))
    }

    fn listing(session: Session, views: &[u64]) -> Lists {
        let mut live = Lists::default();
        live.lists(
            &Machine::Local,
            [(session, views.iter().map(|view| id(*view)))],
            true,
        );
        live
    }

    #[test]
    fn what_finished_is_new_until_you_stay_in_its_view() {
        let mut news = News::default();
        dwell(&mut news, Some(view(1)), ms(100_000));
        dwell(&mut news, Some(view(2)), ms(100_500));
        assert!(!dwell(&mut news, Some(view(2)), ms(101_000)));
        assert!(dwell(&mut news, Some(view(2)), ms(101_500)));
        dwell(&mut news, None, ms(101_600));
        assert_eq!(new(&news), [true, false]);

        let later = |key: Key| finished(key).map(|at| at + Duration::from_secs(10));
        assert!(
            [1, 2]
                .iter()
                .all(|id| news.is_new(view(*id), later(view(*id))))
        );
    }

    #[test]
    fn a_stay_dates_the_session_with_nothing_new_in_it() {
        let other = |view: u64| Key {
            session: session(20),
            view: id(view),
        };
        let nothing = |_: &Machine, _: Key| None;
        let mut news = News::default();
        let local = Machine::Local;

        news.dwell(Some((&local, view(3))), nothing, at(200), steady(at(200)));
        news.dwell(
            Some((&local, other(3))),
            nothing,
            ms(200_500),
            steady(ms(200_500)),
        );
        news.dwell(
            Some((&local, other(3))),
            nothing,
            ms(201_500),
            steady(ms(201_500)),
        );
        assert_eq!(news.last_seen(session(10)), None);
        assert_eq!(news.last_seen(session(20)), Some(ms(201_500)));

        news.dwell(Some((&local, other(3))), nothing, at(900), steady(at(900)));
        assert_eq!(news.last_seen(session(20)), Some(ms(201_500)));

        news.dwell(
            Some((&local, view(3))),
            nothing,
            at(1_000),
            steady(at(1_000)),
        );
        news.dwell(
            Some((&local, view(3))),
            nothing,
            at(1_001),
            steady(at(1_001)),
        );
        assert_eq!(news.last_seen(session(10)), Some(at(1_001)));
        assert!(news.is_new(view(3), Some(at(1_002))));
    }

    #[test]
    fn a_view_passed_through_as_the_clock_jumps_keeps_its_dot() {
        let mut news = News::default();
        let local = Machine::Local;
        news.dwell(
            Some((&local, view(1))),
            |_, key| finished(key),
            at(200),
            steady(at(200)),
        );
        news.dwell(None, |_, key| finished(key), at(3_800), steady(ms(200_500)));
        assert_eq!(new(&news), [true, true]);
    }

    #[test]
    fn a_view_marked_unread_stays_so_until_you_come_back_to_it() {
        let mut news = News::default();
        dwell(&mut news, Some(view(1)), at(200));
        news.mark_unread(view(1), at(201));
        news.mark_unread(view(3), at(201));
        dwell(&mut news, Some(view(1)), at(205));
        assert!(news.is_unread(view(1)));

        dwell(&mut news, Some(view(3)), at(206));
        dwell(&mut news, Some(view(1)), ms(206_500));
        dwell(&mut news, None, at(207));
        assert!(news.is_unread(view(1)) && news.is_unread(view(3)));
        dwell(&mut news, Some(view(1)), at(208));
        dwell(&mut news, Some(view(1)), at(209));
        assert!(!news.is_unread(view(1)) && news.is_unread(view(3)));

        news.read(view(3), None, at(210));
        assert!(!news.is_unread(view(3)));
    }

    #[test]
    fn a_view_marked_read_loses_its_dot_until_something_new_finishes() {
        let mut news = News::default();
        news.mark_unread(view(2), at(101));
        news.read(view(1), finished(view(1)), ms(101_500));
        news.read(view(2), finished(view(2)), ms(101_500));
        assert_eq!(new(&news), [false, false]);
        assert!(!news.is_unread(view(2)));

        let later = |key: Key| finished(key).map(|at| at + Duration::from_secs(10));
        assert!(
            [1, 2]
                .iter()
                .all(|id| news.is_new(view(*id), later(view(*id))))
        );
    }

    #[test]
    fn marking_a_view_read_does_not_say_you_were_in_it() {
        let mut news = News::default();
        news.read(view(1), finished(view(1)), at(200));
        assert_eq!(news.last_seen(session(10)), None);
    }

    #[test]
    fn remote_completions_remain_detectable_and_clearable_under_leading_and_lagging_clock_skew() {
        let mut news = News::default();
        let local_now = at(10_000);

        let lagging_first = local_now - Duration::from_mins(5);
        assert!(news.is_new(view(1), Some(lagging_first)));
        news.read(view(1), Some(lagging_first), local_now);
        assert!(!news.is_new(view(1), Some(lagging_first)));

        let lagging_second = lagging_first + Duration::from_secs(10);
        assert!(news.is_new(view(1), Some(lagging_second)));
        news.read(
            view(1),
            Some(lagging_second),
            local_now + Duration::from_secs(10),
        );
        assert!(!news.is_new(view(1), Some(lagging_second)));

        let leading_first = local_now + Duration::from_mins(5);
        assert!(news.is_new(view(2), Some(leading_first)));
        news.read(view(2), Some(leading_first), local_now);
        assert!(!news.is_new(view(2), Some(leading_first)));

        let leading_second = leading_first + Duration::from_secs(10);
        assert!(news.is_new(view(2), Some(leading_second)));
    }

    #[test]
    fn a_session_gone_takes_its_news_with_it() {
        let mut news = News::default();
        dwell(&mut news, Some(view(1)), at(200));
        dwell(&mut news, Some(view(1)), at(201));
        news.mark_unread(view(2), at(201));
        let (live, other) = (listing(session(10), &[1, 2]), listing(session(20), &[1]));
        news.listed(Some(&other), steady(at(210)));
        news.listed(Some(&live), steady(at(215)));
        news.listed(Some(&other), steady(at(220)));
        news.listed(None, steady(at(225)));
        news.listed(Some(&other), steady(at(231)));
        assert_eq!(new(&news), [false, true]);
        assert!(news.is_unread(view(2)));
        assert_eq!(news.last_seen(session(10)), Some(at(201)));

        news.listed(Some(&other), steady(at(240)));
        news.listed(Some(&other), steady(at(241)));
        assert_eq!(new(&news), [true, true]);
        assert!(!news.is_unread(view(2)));
        assert_eq!(news.last_seen(session(10)), None);
    }

    #[test]
    fn the_news_lists_again_once_its_marks_move_or_a_missing_one_is_due() {
        let mut news = News::default();
        let start = steady(at(200));
        assert!(news.relists(start), "news never listed lists");
        let live = listing(session(10), &[1]);
        news.listed(Some(&live), start);
        assert!(!news.relists(start + GONE * 2));

        news.mark_unread(view(1), at(201));
        assert!(news.relists(start), "a new mark lists again");
        news.listed(Some(&live), start);
        news.mark_unread(view(1), at(202));
        assert!(!news.relists(start), "a mark kept again moves nothing");

        news.mark_unread(view(2), at(203));
        news.listed(Some(&live), start);
        let before = (start + GONE)
            .checked_sub(Duration::from_millis(1))
            .unwrap();
        assert!(!news.relists(before));
        assert!(news.relists(start + GONE), "a missing mark is due");
        news.listed(Some(&live), start + GONE);
        assert!(!news.is_unread(view(2)));
        assert!(news.is_unread(view(1)));
        assert!(!news.relists(start + GONE * 3));
    }

    #[test]
    fn the_news_lists_live_lists_that_moved_though_its_marks_stay() {
        let mut news = News::default();
        let start = steady(at(200));
        news.mark_unread(view(1), at(201));
        let live = listing(session(10), &[1]);
        assert_eq!(news.list(false, Some(&live), start), Forgot::default());
        let closed = listing(session(10), &[]);
        let _ = news.list(false, Some(&closed), start);
        let _ = news.list(false, Some(&closed), start + GONE);
        assert!(
            news.is_unread(view(1)),
            "lists that stayed are not listed again"
        );

        let _ = news.list(true, Some(&closed), start + GONE);
        let forgot = news.list(false, Some(&closed), start + GONE * 2);
        assert!(forgot.rows, "forgetting an unread mark reports row changes");
        assert!(!news.is_unread(view(1)), "lists that moved are listed");
    }

    #[test]
    fn a_view_closed_takes_its_marks_and_leaves_its_project_s_moment() {
        let scratch = tempfile::tempdir().unwrap();
        let runtime = scratch.path().join("lune");
        let mut news = News::within(&runtime);
        dwell(&mut news, Some(view(1)), at(200));
        dwell(&mut news, Some(view(1)), at(201));
        news.mark_unread(view(1), at(202));
        news.mark_unread(view(2), at(202));
        let mut open = listing(session(10), &[2]);
        open.unreached(&Machine::Remote("me@vps".parse().unwrap()));
        news.listed(Some(&open), steady(at(210)));
        news.listed(Some(&open), steady(at(219)));
        assert_eq!((new(&news), news.is_unread(view(1))), ([false, true], true));

        news.listed(Some(&open), steady(at(220)));
        for news in [&news, &News::within(&runtime)] {
            assert_eq!(new(news), [true, true]);
            assert_eq!([1, 2].map(|id| news.is_unread(view(id))), [false, true]);
            assert_eq!(news.last_seen(session(10)), Some(at(201)));
        }
    }

    #[test]
    fn the_runtime_folder_the_news_makes_is_one_a_daemon_takes() {
        let scratch = tempfile::tempdir().unwrap();
        let runtime = scratch.path().join("lune");
        let news = News::within(&runtime);
        assert!(matches!(folder::open(&runtime), Ok(Some(_))));
        assert!(news.lost().is_none());
        assert_eq!(news.dirs().len(), 3);

        fs::set_permissions(&runtime, Permissions::from_mode(0o755)).unwrap();
        let news = News::within(&runtime);
        assert!(
            matches!(news.lost(), Some(Lost::Folder(folder::Refusal::Open(path))) if path == &runtime),
            "{:?}",
            news.lost()
        );
    }

    #[test]
    fn dwelling_resets_when_switching_machines_on_the_same_view_key() {
        let local = Machine::Local;
        let remote = Machine::Remote("me@vps".parse().unwrap());
        let local_finished = |machine: &Machine, key: Key| {
            (*machine == Machine::Local && key == view(1)).then_some(at(100))
        };

        let mut news = News::default();
        news.dwell(
            Some((&remote, view(1))),
            local_finished,
            at(200),
            steady(at(200)),
        );
        news.dwell(
            Some((&remote, view(1))),
            local_finished,
            at(202),
            steady(at(202)),
        );
        assert!(
            !news
                .dwell(
                    Some((&local, view(1))),
                    local_finished,
                    at(203),
                    steady(at(203))
                )
                .rows
        );
        assert!(
            news.is_new(view(1), Some(at(100))),
            "switching from remote to local on the same key resets the dwell timer"
        );

        assert!(
            news.dwell(
                Some((&local, view(1))),
                local_finished,
                at(204),
                steady(at(204))
            )
            .rows
        );
        assert!(!news.is_new(view(1), Some(at(100))));

        let mut news = News::default();
        news.dwell(
            Some((&local, view(1))),
            local_finished,
            at(300),
            steady(at(300)),
        );
        assert!(
            news.dwell(
                Some((&remote, view(1))),
                local_finished,
                at(302),
                steady(at(302))
            )
            .rows,
            "leaving local for remote on the same key attributes the completed dwell to local"
        );
        assert!(!news.is_new(view(1), Some(at(100))));
    }

    #[test]
    fn single_file_update_reads_only_changed_file_and_apply_does_zero_ui_disk_io() {
        let scratch = tempfile::tempdir().unwrap();
        let runtime = scratch.path().join("lune");
        let mut peer = News::within(&runtime);
        for index in 1..=100 {
            let key = view(index);
            peer.mark_unread(key, at(100 + index));
            peer.read(key, Some(at(50 + index)), at(100 + index));
            peer.mark_unread(key, at(200 + index));
            let _ = peer
                .ledgers
                .stayed_set(session(index), Some(at(300 + index)));
        }

        let mut here = News::within(&runtime);
        let targets = here.targets().unwrap();

        let target_key = view(101);
        let unnotified_key = view(102);
        peer.mark_unread(target_key, at(500));
        peer.mark_unread(unnotified_key, at(501));

        let changed_path = runtime.join("unread").join(target_key.name());
        let (update, raced) = targets.load(&Changes::Paths(vec![changed_path]));
        assert!(!raced);
        let update = update.unwrap();
        assert!(update.seen.is_none());
        assert!(update.stayed.is_none());
        match &update.unread {
            Some(ledger::Update::Delta { changes, .. }) => assert_eq!(changes.len(), 1),
            other => panic!("expected single-file unread delta, got {other:?}"),
        }

        fs::remove_dir_all(&runtime).unwrap();
        assert!(here.apply(update));
        assert!(here.is_unread(target_key));
        assert!(
            !here.is_unread(unnotified_key),
            "only the notified file is read and applied without scanning the directory"
        );
    }

    #[test]
    fn rescan_fallback_and_stayed_updates_match_reload_semantics() {
        let scratch = tempfile::tempdir().unwrap();
        let runtime = scratch.path().join("lune");
        let mut here = News::within(&runtime);
        let mut peer = News::within(&runtime);
        let targets = here.targets().unwrap();

        let _ = peer.ledgers.stayed_set(session(10), Some(at(250)));
        let stayed_path = runtime.join("stayed").join(session(10).name());
        let (stayed_update, raced) = targets.load(&Changes::Paths(vec![stayed_path]));
        assert!(!raced);
        assert!(
            !here.apply(stayed_update.unwrap()),
            "stayed-only updates do not trigger a sidebar row rebuild"
        );
        assert_eq!(here.last_seen(session(10)), Some(at(250)));

        peer.mark_unread(view(1), at(300));
        peer.read(view(2), finished(view(2)), at(301));
        let (rescan, raced) = targets.load(&Changes::Rescan);
        assert!(!raced);
        assert!(here.apply(rescan.unwrap()));
        assert!(here.is_unread(view(1)));
        assert!(!here.is_new(view(2), finished(view(2))));
        assert!(!here.reload());
    }

    #[test]
    fn news_made_elsewhere_is_heard_and_applied_incrementally() {
        use crate::folder_watch::simulated::{Answer, Simulated};
        use lune_waits::eventually;
        use notify::EventKind;
        use notify::event::CreateKind;

        let scratch = tempfile::tempdir().unwrap();
        let runtime = scratch.path().join("lune");
        let mut here = News::within(&runtime);
        let (events, heard) = crate::host::events();
        let simulated = Simulated::that(Answer::Stands);
        let watcher = watch(&simulated.system(), &here, events.to_loop()).unwrap();
        watcher.wait_until_ready();
        eventually("the folders of the news are watched", || {
            let mut dirs = here.dirs().into_iter();
            dirs.all(|dir| simulated.watches(dir)).then_some(())
        });

        let mut peer = News::within(&runtime);
        peer.mark_unread(view(1), at(400));
        let made = EventKind::Create(CreateKind::File);
        let file = runtime.join("unread").join(view(1).name());
        assert!(simulated.tells(made, &file));
        let update = eventually("news marked elsewhere", || match heard.try_recv().ok()? {
            Event::News(update) => {
                let one = matches!(update.unread, Some(ledger::Update::Delta { .. }));
                one.then_some(update)
            }
            _ => panic!("expected Event::News"),
        });
        assert!(here.apply(*update));
        assert!(here.is_unread(view(1)));
    }
}

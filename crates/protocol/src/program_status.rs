use std::borrow::Borrow;
use std::collections::HashSet;
use std::time::SystemTime;

use crate::mux::v1 as mux;

pub const RECORDS_MAX: usize = 256;

pub const PROGRESS_PERCENT_MAX: u8 = 100;

pub const ID_BYTES_MAX: usize = 256;

pub const ID_DEPTH_MAX: usize = 16;

pub const APP_BYTES_MAX: usize = 128;

pub const TITLE_BYTES_MAX: usize = 256;

pub const MESSAGE_BYTES_MAX: usize = 1024;

const SANITIZE_INPUT_FACTOR: usize = 4;

const _: () = assert!(RECORDS_MAX >= 64);
const _: () = assert!(PROGRESS_PERCENT_MAX == 100);
const _: () = assert!(ID_BYTES_MAX > 0);
const _: () = assert!(ID_DEPTH_MAX > 0);
const _: () = assert!(APP_BYTES_MAX > 0);
const _: () = assert!(TITLE_BYTES_MAX > 0);
const _: () = assert!(MESSAGE_BYTES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Progress(u8);

impl Progress {
    #[must_use]
    pub const fn new(value: u8) -> Option<Self> {
        if value <= PROGRESS_PERCENT_MAX {
            Some(Self(value))
        } else {
            None
        }
    }

    pub fn of_u32(value: u32) -> Result<Self, String> {
        u8::try_from(value)
            .ok()
            .and_then(Self::new)
            .ok_or_else(|| format!("progress {value} is over {PROGRESS_PERCENT_MAX}"))
    }

    #[must_use]
    pub const fn get(self) -> u8 {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChildId(String);

impl ChildId {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("id is empty".to_owned());
        }
        if raw.len() > ID_BYTES_MAX {
            return Err(format!("id is {} bytes, over {ID_BYTES_MAX}", raw.len()));
        }
        if raw.chars().any(is_invisible_formatting) {
            return Err("id holds control or invisible formatting characters".to_owned());
        }
        let mut depth = 0usize;
        for segment in raw.split('/') {
            if segment.is_empty() {
                return Err("id holds an empty path segment".to_owned());
            }
            depth += 1;
            if depth > ID_DEPTH_MAX {
                return Err(format!("id depth is over {ID_DEPTH_MAX}"));
            }
        }
        Ok(Self(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn parent(&self) -> Option<&str> {
        self.0.rfind('/').map(|slash| &self.0[..slash])
    }

    #[must_use]
    pub fn is_self_or_child(&self, prefix: &Self) -> bool {
        self.0
            .strip_prefix(prefix.0.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    }
}

impl Borrow<str> for ChildId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl From<ChildId> for String {
    fn from(id: ChildId) -> Self {
        id.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AppName(String);

impl AppName {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("app is empty".to_owned());
        }
        if raw.len() > APP_BYTES_MAX {
            return Err(format!("app is {} bytes, over {APP_BYTES_MAX}", raw.len()));
        }
        if raw.chars().any(is_invisible_formatting) {
            return Err("app holds control or invisible formatting characters".to_owned());
        }
        Ok(Self(raw.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<AppName> for String {
    fn from(app: AppName) -> Self {
        app.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BoundedText<const MAX: usize>(String);

pub type Title = BoundedText<TITLE_BYTES_MAX>;
pub type Message = BoundedText<MESSAGE_BYTES_MAX>;

impl<const MAX: usize> BoundedText<MAX> {
    pub fn parse(field: &str, raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err(format!("{field} is empty"));
        }
        if raw.trim() != raw {
            return Err(format!("{field} holds leading or trailing whitespace"));
        }
        if raw.len() > MAX {
            return Err(format!("{field} is {} bytes, over {MAX}", raw.len()));
        }
        if raw.chars().any(is_invisible_formatting) {
            return Err(format!(
                "{field} holds control or invisible formatting characters"
            ));
        }
        Ok(Self(raw.to_owned()))
    }

    #[must_use]
    pub fn from_raw_bytes(bytes: &[u8]) -> Option<Self> {
        let raw_limit = MAX.saturating_mul(SANITIZE_INPUT_FACTOR);
        let bounded = &bytes[..bytes.len().min(raw_limit)];
        let text = String::from_utf8_lossy(bounded);
        let mut cleaned = String::with_capacity(bounded.len().min(MAX));
        for character in text.chars() {
            if is_invisible_formatting(character) {
                continue;
            }
            if cleaned.is_empty() && character.is_whitespace() {
                continue;
            }
            if cleaned.len() + character.len_utf8() > MAX {
                break;
            }
            cleaned.push(character);
        }
        let trimmed = cleaned.trim_end();
        (!trimmed.is_empty()).then(|| Self(trimmed.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<const MAX: usize> From<BoundedText<MAX>> for String {
    fn from(text: BoundedText<MAX>) -> Self {
        text.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OscBlockedKind {
    Permission,
    Question,
    Auth,
}

impl OscBlockedKind {
    #[must_use]
    pub const fn to_mux(self) -> mux::ProgramStatusKind {
        match self {
            OscBlockedKind::Permission => mux::ProgramStatusKind::Permission,
            OscBlockedKind::Question => mux::ProgramStatusKind::Question,
            OscBlockedKind::Auth => mux::ProgramStatusKind::Auth,
        }
    }

    pub fn of_mux(raw: i32) -> Result<Self, String> {
        match mux::ProgramStatusKind::try_from(raw) {
            Ok(mux::ProgramStatusKind::Permission) => Ok(OscBlockedKind::Permission),
            Ok(mux::ProgramStatusKind::Question) => Ok(OscBlockedKind::Question),
            Ok(mux::ProgramStatusKind::Auth) => Ok(OscBlockedKind::Auth),
            Ok(mux::ProgramStatusKind::Unspecified) => Err("kind is unspecified".to_owned()),
            Err(_) => Err(format!("kind {raw} is unknown")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramPhase {
    Idle,
    Working {
        progress: Option<Progress>,
    },
    Done {
        message: Option<Message>,
    },
    Blocked {
        kind: Option<OscBlockedKind>,
        message: Option<Message>,
    },
    Error {
        message: Option<Message>,
    },
}

impl ProgramPhase {
    #[must_use]
    pub const fn is_active(&self) -> bool {
        matches!(
            self,
            ProgramPhase::Working { .. } | ProgramPhase::Blocked { .. }
        )
    }

    #[must_use]
    pub fn into_terminal(self) -> Option<TerminalPhase> {
        match self {
            ProgramPhase::Done { message } => Some(TerminalPhase::Done { message }),
            ProgramPhase::Error { message } => Some(TerminalPhase::Error { message }),
            ProgramPhase::Idle | ProgramPhase::Working { .. } | ProgramPhase::Blocked { .. } => {
                None
            }
        }
    }

    #[must_use]
    pub fn to_mux(&self) -> mux::program_status::Phase {
        use mux::program_status::Phase;
        match self {
            ProgramPhase::Idle => Phase::Idle(mux::ProgramStatusIdle {}),
            ProgramPhase::Working { progress } => Phase::Working(mux::ProgramStatusWorking {
                progress: progress.map(|p| u32::from(p.get())),
            }),
            ProgramPhase::Done { message } => Phase::Done(mux::ProgramStatusDone {
                message: message.clone().map(String::from),
            }),
            ProgramPhase::Blocked { kind, message } => Phase::Blocked(mux::ProgramStatusBlocked {
                kind: kind.map(|k| k.to_mux().into()),
                message: message.clone().map(String::from),
            }),
            ProgramPhase::Error { message } => Phase::Error(mux::ProgramStatusError {
                message: message.clone().map(String::from),
            }),
        }
    }

    pub fn of_mux(phase: &mux::program_status::Phase) -> Result<Self, String> {
        use mux::program_status::Phase;
        match phase {
            Phase::Idle(_) => Ok(ProgramPhase::Idle),
            Phase::Working(working) => Ok(ProgramPhase::Working {
                progress: working.progress.map(Progress::of_u32).transpose()?,
            }),
            Phase::Done(done) => Ok(ProgramPhase::Done {
                message: done
                    .message
                    .as_deref()
                    .map(|m| Message::parse("message", m))
                    .transpose()?,
            }),
            Phase::Blocked(blocked) => Ok(ProgramPhase::Blocked {
                kind: blocked.kind.map(OscBlockedKind::of_mux).transpose()?,
                message: blocked
                    .message
                    .as_deref()
                    .map(|m| Message::parse("message", m))
                    .transpose()?,
            }),
            Phase::Error(error) => Ok(ProgramPhase::Error {
                message: error
                    .message
                    .as_deref()
                    .map(|m| Message::parse("message", m))
                    .transpose()?,
            }),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalPhase {
    Done { message: Option<Message> },
    Error { message: Option<Message> },
}

impl TerminalPhase {
    #[must_use]
    pub fn to_ended_mux(&self) -> mux::ended_program_status::Phase {
        use mux::ended_program_status::Phase;
        match self {
            TerminalPhase::Done { message } => Phase::Done(mux::ProgramStatusDone {
                message: message.clone().map(String::from),
            }),
            TerminalPhase::Error { message } => Phase::Error(mux::ProgramStatusError {
                message: message.clone().map(String::from),
            }),
        }
    }

    pub fn of_ended_mux(phase: &mux::ended_program_status::Phase) -> Result<Self, String> {
        use mux::ended_program_status::Phase;
        match phase {
            Phase::Done(done) => Ok(TerminalPhase::Done {
                message: done
                    .message
                    .as_deref()
                    .map(|m| Message::parse("message", m))
                    .transpose()?,
            }),
            Phase::Error(error) => Ok(TerminalPhase::Error {
                message: error
                    .message
                    .as_deref()
                    .map(|m| Message::parse("message", m))
                    .transpose()?,
            }),
        }
    }
}

struct ParsedStatus<P> {
    phase: P,
    app: Option<AppName>,
    title: Option<Title>,
    at: Option<SystemTime>,
}

fn parse_status_record<RawPhase, P>(
    raw_phase: Option<&RawPhase>,
    raw_app: Option<&str>,
    raw_title: Option<&str>,
    raw_at: Option<prost_types::Timestamp>,
    parse_phase: impl FnOnce(&RawPhase) -> Result<P, String>,
) -> Result<ParsedStatus<P>, String> {
    let raw_phase = raw_phase.ok_or_else(|| "phase is missing".to_owned())?;
    let phase = parse_phase(raw_phase)?;
    let app = raw_app.map(AppName::parse).transpose()?;
    let title = raw_title.map(|t| Title::parse("title", t)).transpose()?;
    let at = raw_at
        .map(|ts| SystemTime::try_from(ts).map_err(|_| "timestamp is out of range".to_owned()))
        .transpose()?;
    Ok(ParsedStatus {
        phase,
        app,
        title,
        at,
    })
}

fn validate_children<C>(
    children: &[C],
    child_id: impl Fn(&C) -> &ChildId,
    label_prefix: &str,
) -> Result<(), String> {
    if children.len() > RECORDS_MAX {
        return Err(format!(
            "{label_prefix}program statuses holds {} children, over the limit of {RECORDS_MAX}",
            children.len()
        ));
    }
    let mut seen = HashSet::with_capacity(children.len());
    for child in children {
        let id = child_id(child).as_str();
        if !seen.insert(id) {
            return Err(format!(
                "{label_prefix}program statuses repeats child id {id:?}"
            ));
        }
    }
    Ok(())
}

fn encode_statuses_to_mux<S, C, RawS, RawC, RawCollection>(
    root: Option<&S>,
    children: &[C],
    encode_status: impl Fn(&S) -> RawS,
    child_parts: impl Fn(&C) -> (&ChildId, &S),
    build_child: impl Fn(String, Option<RawS>) -> RawC,
    build_collection: impl FnOnce(Option<RawS>, Vec<RawC>) -> RawCollection,
) -> Option<RawCollection> {
    if root.is_none() && children.is_empty() {
        return None;
    }
    let raw_root = root.map(&encode_status);
    let raw_children = children
        .iter()
        .map(|child| {
            let (id, status) = child_parts(child);
            build_child(id.as_str().to_owned(), Some(encode_status(status)))
        })
        .collect();
    Some(build_collection(raw_root, raw_children))
}

fn decode_statuses_of_mux<RawCollection, RawStatus, RawChild, S, C, Collection>(
    raw: Option<RawCollection>,
    terminal_id: u32,
    label_prefix: &str,
    unpack_collection: impl FnOnce(RawCollection) -> (Option<RawStatus>, Vec<RawChild>),
    unpack_child: impl Fn(RawChild) -> (String, Option<RawStatus>),
    decode_status: impl Fn(&RawStatus) -> Result<S, String>,
    build_child: impl Fn(ChildId, S) -> C,
    build_collection: impl FnOnce(Option<S>, Vec<C>) -> Collection,
) -> Result<(Collection, Vec<String>), String>
where
    Collection: Default,
{
    let Some(raw) = raw else {
        return Ok((Collection::default(), Vec::new()));
    };
    let (raw_root, raw_children) = unpack_collection(raw);
    if raw_children.len() > RECORDS_MAX {
        return Err(format!(
            "terminal {terminal_id} reported {} {label_prefix}child program statuses, over the limit of {RECORDS_MAX}",
            raw_children.len(),
        ));
    }
    let mut warnings = Vec::new();
    let root = match raw_root {
        Some(raw_root) => match decode_status(&raw_root) {
            Ok(status) => Some(status),
            Err(why) => {
                warnings.push(format!(
                    "terminal {terminal_id}'s {label_prefix}root program status: {why}"
                ));
                None
            }
        },
        None => None,
    };
    let mut children = Vec::with_capacity(raw_children.len());
    let mut seen = HashSet::with_capacity(raw_children.len());
    for raw_child in raw_children {
        let (raw_id, raw_status) = unpack_child(raw_child);
        let id = match ChildId::parse(&raw_id) {
            Ok(id) => id,
            Err(why) => {
                warnings.push(format!(
                    "terminal {terminal_id}'s {label_prefix}child program status: {why}"
                ));
                continue;
            }
        };
        let Some(raw_status) = raw_status else {
            warnings.push(format!(
                "terminal {terminal_id}'s {label_prefix}child program status {:?} has no status",
                id.as_str()
            ));
            continue;
        };
        let status = match decode_status(&raw_status) {
            Ok(status) => status,
            Err(why) => {
                warnings.push(format!(
                    "terminal {terminal_id}'s {label_prefix}child program status {:?}: {why}",
                    id.as_str()
                ));
                continue;
            }
        };
        if seen.insert(id.clone()) {
            children.push(build_child(id, status));
        } else {
            warnings.push(format!(
                "terminal {terminal_id}'s {label_prefix}child program status {:?} came twice",
                id.as_str()
            ));
        }
    }
    Ok((build_collection(root, children), warnings))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProgramStatus {
    pub phase: ProgramPhase,
    pub app: Option<AppName>,
    pub title: Option<Title>,
    pub at: Option<SystemTime>,
}

impl ProgramStatus {
    #[must_use]
    pub fn to_mux(&self) -> mux::ProgramStatus {
        mux::ProgramStatus {
            phase: Some(self.phase.to_mux()),
            app: self.app.clone().map(String::from),
            title: self.title.clone().map(String::from),
            at: self.at.map(Into::into),
        }
    }

    pub fn of_mux(raw: &mux::ProgramStatus) -> Result<Self, String> {
        let parsed = parse_status_record(
            raw.phase.as_ref(),
            raw.app.as_deref(),
            raw.title.as_deref(),
            raw.at,
            ProgramPhase::of_mux,
        )?;
        Ok(ProgramStatus {
            phase: parsed.phase,
            app: parsed.app,
            title: parsed.title,
            at: parsed.at,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildProgramStatus {
    pub id: ChildId,
    pub status: ProgramStatus,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProgramStatuses {
    pub root: Option<ProgramStatus>,
    children: Vec<ChildProgramStatus>,
}

impl ProgramStatuses {
    pub fn new(
        root: Option<ProgramStatus>,
        children: Vec<ChildProgramStatus>,
    ) -> Result<Self, String> {
        validate_children(&children, |child| &child.id, "")?;
        Ok(Self { root, children })
    }

    #[must_use]
    pub fn with_root(root: ProgramStatus) -> Self {
        Self {
            root: Some(root),
            children: Vec::new(),
        }
    }

    #[must_use]
    pub fn children(&self) -> &[ChildProgramStatus] {
        &self.children
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.root.is_none() && self.children.is_empty()
    }

    #[must_use]
    pub fn to_mux(&self) -> Option<mux::ProgramStatuses> {
        encode_statuses_to_mux(
            self.root.as_ref(),
            &self.children,
            ProgramStatus::to_mux,
            |child| (&child.id, &child.status),
            |id, status| mux::ChildProgramStatus { id, status },
            |root, children| mux::ProgramStatuses { root, children },
        )
    }

    pub fn of_mux(
        raw: Option<mux::ProgramStatuses>,
        terminal_id: u32,
    ) -> Result<(Self, Vec<String>), String> {
        decode_statuses_of_mux(
            raw,
            terminal_id,
            "",
            |raw| (raw.root, raw.children),
            |child| (child.id, child.status),
            ProgramStatus::of_mux,
            |id, status| ChildProgramStatus { id, status },
            |root, children| ProgramStatuses { root, children },
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndedProgramStatus {
    pub phase: TerminalPhase,
    pub app: Option<AppName>,
    pub title: Option<Title>,
    pub at: Option<SystemTime>,
}

impl EndedProgramStatus {
    #[must_use]
    pub fn to_ended_mux(&self) -> mux::EndedProgramStatus {
        mux::EndedProgramStatus {
            phase: Some(self.phase.to_ended_mux()),
            app: self.app.clone().map(String::from),
            title: self.title.clone().map(String::from),
            at: self.at.map(Into::into),
        }
    }

    pub fn of_ended_mux(raw: &mux::EndedProgramStatus) -> Result<Self, String> {
        let parsed = parse_status_record(
            raw.phase.as_ref(),
            raw.app.as_deref(),
            raw.title.as_deref(),
            raw.at,
            TerminalPhase::of_ended_mux,
        )?;
        Ok(EndedProgramStatus {
            phase: parsed.phase,
            app: parsed.app,
            title: parsed.title,
            at: parsed.at,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndedChildProgramStatus {
    pub id: ChildId,
    pub status: EndedProgramStatus,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EndedProgramStatuses {
    pub root: Option<EndedProgramStatus>,
    children: Vec<EndedChildProgramStatus>,
}

impl EndedProgramStatuses {
    pub fn new(
        root: Option<EndedProgramStatus>,
        children: Vec<EndedChildProgramStatus>,
    ) -> Result<Self, String> {
        validate_children(&children, |child| &child.id, "ended ")?;
        Ok(Self { root, children })
    }

    #[must_use]
    pub fn children(&self) -> &[EndedChildProgramStatus] {
        &self.children
    }

    #[must_use]
    pub fn to_ended_mux(&self) -> Option<mux::EndedProgramStatuses> {
        encode_statuses_to_mux(
            self.root.as_ref(),
            &self.children,
            EndedProgramStatus::to_ended_mux,
            |child| (&child.id, &child.status),
            |id, status| mux::EndedChildProgramStatus { id, status },
            |root, children| mux::EndedProgramStatuses { root, children },
        )
    }

    pub fn of_ended_mux(
        raw: Option<mux::EndedProgramStatuses>,
        terminal_id: u32,
    ) -> Result<(Self, Vec<String>), String> {
        decode_statuses_of_mux(
            raw,
            terminal_id,
            "ended ",
            |raw| (raw.root, raw.children),
            |child| (child.id, child.status),
            EndedProgramStatus::of_ended_mux,
            |id, status| EndedChildProgramStatus { id, status },
            |root, children| EndedProgramStatuses { root, children },
        )
    }
}

#[must_use]
pub fn sanitize(bytes: &[u8], bytes_max: usize) -> String {
    assert!(bytes_max > 0);
    let raw_limit = bytes_max.saturating_mul(SANITIZE_INPUT_FACTOR);
    let bounded = &bytes[..bytes.len().min(raw_limit)];
    let text = String::from_utf8_lossy(bounded);
    let mut cleaned = String::with_capacity(bounded.len().min(bytes_max));
    for character in text.chars() {
        if is_invisible_formatting(character) {
            continue;
        }
        if cleaned.len() + character.len_utf8() > bytes_max {
            break;
        }
        cleaned.push(character);
    }
    assert!(cleaned.len() <= bytes_max);
    cleaned
}

pub fn bound_fair<G, I>(
    groups: &mut [G],
    mut items: impl FnMut(&mut G) -> Option<&mut Vec<I>>,
    mut bytes: impl FnMut(&I) -> usize,
    budget: usize,
) {
    let total: usize = groups
        .iter_mut()
        .filter_map(&mut items)
        .map(|list| list.iter().map(&mut bytes).sum::<usize>())
        .sum();
    if total <= budget {
        return;
    }
    let mut taken = vec![0usize; groups.len()];
    let mut used = 0usize;
    loop {
        let mut progressed = false;
        for (index, group) in groups.iter_mut().enumerate() {
            let Some(list) = items(group) else {
                continue;
            };
            let cursor = taken[index];
            if cursor >= list.len() {
                continue;
            }
            let cost = bytes(&list[cursor]);
            if used.saturating_add(cost) <= budget {
                used += cost;
                taken[index] = cursor + 1;
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    for (group, keep) in groups.iter_mut().zip(taken) {
        if let Some(list) = items(group) {
            list.truncate(keep);
        }
    }
    assert!(used <= budget);
}

#[must_use]
pub fn is_invisible_formatting(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{00AD}'
                | '\u{0600}'..='\u{0605}'
                | '\u{061C}'
                | '\u{06DD}'
                | '\u{070F}'
                | '\u{0890}'..='\u{0891}'
                | '\u{08E2}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{110BD}'
                | '\u{110CD}'
                | '\u{13430}'..='\u{1343F}'
                | '\u{1BCA0}'..='\u{1BCA3}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0001}'
                | '\u{E0020}'..='\u{E007F}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_id_validates_segments_depth_length_and_characters() {
        assert!(ChildId::parse("").is_err());
        assert!(ChildId::parse("/").is_err());
        assert!(ChildId::parse("/a").is_err());
        assert!(ChildId::parse("a/").is_err());
        assert!(ChildId::parse("a//b").is_err());
        assert!(ChildId::parse("a\u{202e}b").is_err());
        assert!(ChildId::parse("a\nb").is_err());
        assert!(ChildId::parse(&"a".repeat(ID_BYTES_MAX + 1)).is_err());
        let too_deep = (0..=ID_DEPTH_MAX)
            .map(|i| format!("s{i}"))
            .collect::<Vec<_>>()
            .join("/");
        assert!(ChildId::parse(&too_deep).is_err());

        let id = ChildId::parse("build/test/unit").unwrap();
        assert_eq!(id.parent(), Some("build/test"));
        let prefix = ChildId::parse("build").unwrap();
        let sibling = ChildId::parse("buildx").unwrap();
        assert!(id.is_self_or_child(&prefix));
        assert!(prefix.is_self_or_child(&prefix));
        assert!(!sibling.is_self_or_child(&prefix));
    }

    #[test]
    fn sanitize_strips_controls_and_invisible_formatting_characters() {
        let input =
            "allow \u{202e}rm -rf\u{202c}\u{200b}\u{feff}\u{00ad}\u{2066}safe\u{2069}\x07\n";
        assert_eq!(
            sanitize(input.as_bytes(), MESSAGE_BYTES_MAX),
            "allow rm -rfsafe"
        );
        assert_eq!(sanitize("café 👍".as_bytes(), MESSAGE_BYTES_MAX), "café 👍");
        assert_eq!(sanitize("café".as_bytes(), 4), "caf");
    }

    #[test]
    fn progress_and_bounded_text_reject_out_of_range_and_invisible_chars() {
        assert_eq!(Progress::of_u32(0).unwrap().get(), 0);
        assert_eq!(Progress::of_u32(100).unwrap().get(), 100);
        assert!(Progress::of_u32(101).is_err());
        assert!(AppName::parse("").is_err());
        assert!(AppName::parse("claude\x07").is_err());
        assert!(Message::parse("message", "").is_err());
        assert!(Message::parse("message", "   ").is_err());
        assert!(Message::parse("message", " padded ").is_err());
        assert!(Message::parse("message", "bad\u{202e}text").is_err());
        assert!(Message::parse("message", &"x".repeat(MESSAGE_BYTES_MAX + 1)).is_err());
        assert_eq!(
            Message::from_raw_bytes(b"  rate limited  "),
            Message::parse("message", "rate limited").ok()
        );
        assert_eq!(Message::from_raw_bytes(b"   "), None);
        assert_eq!(Message::from_raw_bytes("\u{200b}\u{202e}".as_bytes()), None);
    }

    #[test]
    fn bound_fair_distributes_across_groups_and_stays_within_budget() {
        let mut within = vec![Some(vec![10usize, 10]), None, Some(vec![10])];
        bound_fair(&mut within, Option::as_mut, |cost| *cost, 30);
        assert_eq!(within, [Some(vec![10, 10]), None, Some(vec![10])]);

        let mut groups = vec![
            Some(vec![(0, 10usize), (1, 10), (2, 10), (3, 10)]),
            None,
            Some(vec![(10, 10), (11, 10)]),
            Some(vec![(20, 10), (21, 10), (22, 10)]),
        ];
        bound_fair(&mut groups, Option::as_mut, |(_, cost)| *cost, 50);
        assert_eq!(
            groups,
            [
                Some(vec![(0, 10), (1, 10)]),
                None,
                Some(vec![(10, 10), (11, 10)]),
                Some(vec![(20, 10)]),
            ]
        );

        let mut skewed = vec![Some(vec![100usize, 10]), Some(vec![10, 10])];
        bound_fair(&mut skewed, Option::as_mut, |cost| *cost, 20);
        assert_eq!(skewed, [Some(Vec::new()), Some(vec![10, 10])]);
    }

    #[test]
    fn program_statuses_constructors_enforce_bounds_and_uniqueness_and_roundtrip() {
        let status = |phase| ProgramStatus {
            phase,
            app: Some(AppName::parse("agent").unwrap()),
            title: None,
            at: None,
        };
        let dup_children = vec![
            ChildProgramStatus {
                id: ChildId::parse("dup").unwrap(),
                status: status(ProgramPhase::Idle),
            },
            ChildProgramStatus {
                id: ChildId::parse("dup").unwrap(),
                status: status(ProgramPhase::Working { progress: None }),
            },
        ];
        assert_eq!(
            ProgramStatuses::new(None, dup_children).unwrap_err(),
            "program statuses repeats child id \"dup\""
        );

        let too_many: Vec<ChildProgramStatus> = (0..=RECORDS_MAX)
            .map(|i| ChildProgramStatus {
                id: ChildId::parse(&format!("c{i}")).unwrap(),
                status: status(ProgramPhase::Idle),
            })
            .collect();
        assert_eq!(
            ProgramStatuses::new(None, too_many).unwrap_err(),
            format!(
                "program statuses holds {} children, over the limit of {RECORDS_MAX}",
                RECORDS_MAX + 1
            )
        );

        let running = ProgramStatuses::new(
            Some(ProgramStatus {
                phase: ProgramPhase::Working {
                    progress: Progress::new(50),
                },
                app: Some(AppName::parse("agent").unwrap()),
                title: Title::parse("title", "build").ok(),
                at: Some(SystemTime::UNIX_EPOCH),
            }),
            vec![ChildProgramStatus {
                id: ChildId::parse("child").unwrap(),
                status: ProgramStatus {
                    phase: ProgramPhase::Blocked {
                        kind: Some(OscBlockedKind::Permission),
                        message: Message::parse("message", "approve").ok(),
                    },
                    app: None,
                    title: None,
                    at: None,
                },
            }],
        )
        .unwrap();
        let running_wire = running.to_mux();
        let (parsed_running, running_warnings) = ProgramStatuses::of_mux(running_wire, 1).unwrap();
        assert!(running_warnings.is_empty(), "{running_warnings:?}");
        assert_eq!(parsed_running, running);

        assert_eq!(ProgramStatuses::default().to_mux(), None);
        let (empty_running, empty_running_warnings) = ProgramStatuses::of_mux(None, 1).unwrap();
        assert_eq!(empty_running, ProgramStatuses::default());
        assert!(
            empty_running_warnings.is_empty(),
            "{empty_running_warnings:?}"
        );

        let ended_status = |phase| EndedProgramStatus {
            phase,
            app: Some(AppName::parse("agent").unwrap()),
            title: None,
            at: None,
        };
        let dup_ended_children = vec![
            EndedChildProgramStatus {
                id: ChildId::parse("dup").unwrap(),
                status: ended_status(TerminalPhase::Done { message: None }),
            },
            EndedChildProgramStatus {
                id: ChildId::parse("dup").unwrap(),
                status: ended_status(TerminalPhase::Error { message: None }),
            },
        ];
        assert_eq!(
            EndedProgramStatuses::new(None, dup_ended_children).unwrap_err(),
            "ended program statuses repeats child id \"dup\""
        );

        let too_many_ended: Vec<EndedChildProgramStatus> = (0..=RECORDS_MAX)
            .map(|i| EndedChildProgramStatus {
                id: ChildId::parse(&format!("c{i}")).unwrap(),
                status: ended_status(TerminalPhase::Done { message: None }),
            })
            .collect();
        assert_eq!(
            EndedProgramStatuses::new(None, too_many_ended).unwrap_err(),
            format!(
                "ended program statuses holds {} children, over the limit of {RECORDS_MAX}",
                RECORDS_MAX + 1
            )
        );

        let ended = EndedProgramStatuses::new(
            Some(EndedProgramStatus {
                phase: TerminalPhase::Done {
                    message: Message::parse("message", "ok").ok(),
                },
                app: Some(AppName::parse("agent").unwrap()),
                title: None,
                at: None,
            }),
            vec![EndedChildProgramStatus {
                id: ChildId::parse("child").unwrap(),
                status: EndedProgramStatus {
                    phase: TerminalPhase::Error {
                        message: Message::parse("message", "boom").ok(),
                    },
                    app: None,
                    title: None,
                    at: None,
                },
            }],
        )
        .unwrap();
        let wire = ended.to_ended_mux();
        let (parsed, warnings) = EndedProgramStatuses::of_ended_mux(wire, 1).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(parsed, ended);

        assert_eq!(EndedProgramStatuses::default().to_ended_mux(), None);
        let (empty_ended, empty_ended_warnings) =
            EndedProgramStatuses::of_ended_mux(None, 1).unwrap();
        assert_eq!(empty_ended, EndedProgramStatuses::default());
        assert!(empty_ended_warnings.is_empty(), "{empty_ended_warnings:?}");
    }

    #[test]
    fn status_record_parsers_preserve_field_validation_order() {
        let out_of_range_ts = prost_types::Timestamp {
            seconds: i64::MIN,
            nanos: -1,
        };

        assert_eq!(
            ProgramStatus::of_mux(&mux::ProgramStatus {
                phase: None,
                app: Some(String::new()),
                title: Some(String::new()),
                at: Some(out_of_range_ts),
            })
            .unwrap_err(),
            "phase is missing"
        );
        assert_eq!(
            ProgramStatus::of_mux(&mux::ProgramStatus {
                phase: Some(mux::program_status::Phase::Working(
                    mux::ProgramStatusWorking {
                        progress: Some(101),
                    },
                )),
                app: Some(String::new()),
                title: Some(String::new()),
                at: Some(out_of_range_ts),
            })
            .unwrap_err(),
            "progress 101 is over 100"
        );
        assert_eq!(
            ProgramStatus::of_mux(&mux::ProgramStatus {
                phase: Some(mux::program_status::Phase::Idle(mux::ProgramStatusIdle {})),
                app: Some(String::new()),
                title: Some(String::new()),
                at: Some(out_of_range_ts),
            })
            .unwrap_err(),
            "app is empty"
        );
        assert_eq!(
            ProgramStatus::of_mux(&mux::ProgramStatus {
                phase: Some(mux::program_status::Phase::Idle(mux::ProgramStatusIdle {})),
                app: Some("agent".to_owned()),
                title: Some(String::new()),
                at: Some(out_of_range_ts),
            })
            .unwrap_err(),
            "title is empty"
        );
        assert_eq!(
            ProgramStatus::of_mux(&mux::ProgramStatus {
                phase: Some(mux::program_status::Phase::Idle(mux::ProgramStatusIdle {})),
                app: Some("agent".to_owned()),
                title: Some("ok".to_owned()),
                at: Some(out_of_range_ts),
            })
            .unwrap_err(),
            "timestamp is out of range"
        );

        assert_eq!(
            EndedProgramStatus::of_ended_mux(&mux::EndedProgramStatus {
                phase: None,
                app: Some(String::new()),
                title: Some(String::new()),
                at: Some(out_of_range_ts),
            })
            .unwrap_err(),
            "phase is missing"
        );
        assert_eq!(
            EndedProgramStatus::of_ended_mux(&mux::EndedProgramStatus {
                phase: Some(mux::ended_program_status::Phase::Done(
                    mux::ProgramStatusDone {
                        message: Some(String::new()),
                    },
                )),
                app: Some(String::new()),
                title: Some(String::new()),
                at: Some(out_of_range_ts),
            })
            .unwrap_err(),
            "message is empty"
        );
        assert_eq!(
            EndedProgramStatus::of_ended_mux(&mux::EndedProgramStatus {
                phase: Some(mux::ended_program_status::Phase::Done(
                    mux::ProgramStatusDone { message: None },
                )),
                app: Some(String::new()),
                title: Some(String::new()),
                at: Some(out_of_range_ts),
            })
            .unwrap_err(),
            "app is empty"
        );
        assert_eq!(
            EndedProgramStatus::of_ended_mux(&mux::EndedProgramStatus {
                phase: Some(mux::ended_program_status::Phase::Done(
                    mux::ProgramStatusDone { message: None },
                )),
                app: Some("agent".to_owned()),
                title: Some(String::new()),
                at: Some(out_of_range_ts),
            })
            .unwrap_err(),
            "title is empty"
        );
        assert_eq!(
            EndedProgramStatus::of_ended_mux(&mux::EndedProgramStatus {
                phase: Some(mux::ended_program_status::Phase::Done(
                    mux::ProgramStatusDone { message: None },
                )),
                app: Some("agent".to_owned()),
                title: Some("ok".to_owned()),
                at: Some(out_of_range_ts),
            })
            .unwrap_err(),
            "timestamp is out of range"
        );
    }

    #[test]
    fn mux_decoders_enforce_limits_and_collect_warnings_with_prefixes() {
        let valid_running = mux::ProgramStatus {
            phase: Some(mux::program_status::Phase::Idle(mux::ProgramStatusIdle {})),
            app: None,
            title: None,
            at: None,
        };
        let invalid_running = mux::ProgramStatus {
            phase: None,
            app: None,
            title: None,
            at: None,
        };

        let too_many_running = mux::ProgramStatuses {
            root: None,
            children: (0..=RECORDS_MAX)
                .map(|i| mux::ChildProgramStatus {
                    id: format!("c{i}"),
                    status: Some(valid_running.clone()),
                })
                .collect(),
        };
        assert_eq!(
            ProgramStatuses::of_mux(Some(too_many_running), 7).unwrap_err(),
            format!(
                "terminal 7 reported {} child program statuses, over the limit of {RECORDS_MAX}",
                RECORDS_MAX + 1
            )
        );

        let running_with_warnings = mux::ProgramStatuses {
            root: Some(invalid_running.clone()),
            children: vec![
                mux::ChildProgramStatus {
                    id: String::new(),
                    status: Some(valid_running.clone()),
                },
                mux::ChildProgramStatus {
                    id: "missing".to_owned(),
                    status: None,
                },
                mux::ChildProgramStatus {
                    id: "bad-status".to_owned(),
                    status: Some(invalid_running),
                },
                mux::ChildProgramStatus {
                    id: "good".to_owned(),
                    status: Some(valid_running.clone()),
                },
                mux::ChildProgramStatus {
                    id: "good".to_owned(),
                    status: Some(mux::ProgramStatus {
                        phase: Some(mux::program_status::Phase::Working(
                            mux::ProgramStatusWorking { progress: Some(10) },
                        )),
                        app: None,
                        title: None,
                        at: None,
                    }),
                },
            ],
        };
        let (decoded_running, running_warnings) =
            ProgramStatuses::of_mux(Some(running_with_warnings), 7).unwrap();
        assert_eq!(decoded_running.root, None);
        assert_eq!(decoded_running.children().len(), 1);
        assert_eq!(decoded_running.children()[0].id.as_str(), "good");
        assert_eq!(
            decoded_running.children()[0].status.phase,
            ProgramPhase::Idle
        );
        assert_eq!(
            running_warnings,
            vec![
                "terminal 7's root program status: phase is missing",
                "terminal 7's child program status: id is empty",
                "terminal 7's child program status \"missing\" has no status",
                "terminal 7's child program status \"bad-status\": phase is missing",
                "terminal 7's child program status \"good\" came twice",
            ]
        );

        let valid_ended = mux::EndedProgramStatus {
            phase: Some(mux::ended_program_status::Phase::Done(
                mux::ProgramStatusDone { message: None },
            )),
            app: None,
            title: None,
            at: None,
        };
        let invalid_ended = mux::EndedProgramStatus {
            phase: None,
            app: None,
            title: None,
            at: None,
        };

        let too_many_ended = mux::EndedProgramStatuses {
            root: None,
            children: (0..=RECORDS_MAX)
                .map(|i| mux::EndedChildProgramStatus {
                    id: format!("c{i}"),
                    status: Some(valid_ended.clone()),
                })
                .collect(),
        };
        assert_eq!(
            EndedProgramStatuses::of_ended_mux(Some(too_many_ended), 9).unwrap_err(),
            format!(
                "terminal 9 reported {} ended child program statuses, over the limit of {RECORDS_MAX}",
                RECORDS_MAX + 1
            )
        );

        let ended_with_warnings = mux::EndedProgramStatuses {
            root: Some(invalid_ended.clone()),
            children: vec![
                mux::EndedChildProgramStatus {
                    id: String::new(),
                    status: Some(valid_ended.clone()),
                },
                mux::EndedChildProgramStatus {
                    id: "missing".to_owned(),
                    status: None,
                },
                mux::EndedChildProgramStatus {
                    id: "bad-status".to_owned(),
                    status: Some(invalid_ended),
                },
                mux::EndedChildProgramStatus {
                    id: "good".to_owned(),
                    status: Some(valid_ended),
                },
                mux::EndedChildProgramStatus {
                    id: "good".to_owned(),
                    status: Some(mux::EndedProgramStatus {
                        phase: Some(mux::ended_program_status::Phase::Error(
                            mux::ProgramStatusError { message: None },
                        )),
                        app: None,
                        title: None,
                        at: None,
                    }),
                },
            ],
        };
        let (decoded_ended, ended_warnings) =
            EndedProgramStatuses::of_ended_mux(Some(ended_with_warnings), 9).unwrap();
        assert_eq!(decoded_ended.root, None);
        assert_eq!(decoded_ended.children().len(), 1);
        assert_eq!(decoded_ended.children()[0].id.as_str(), "good");
        assert_eq!(
            decoded_ended.children()[0].status.phase,
            TerminalPhase::Done { message: None }
        );
        assert_eq!(
            ended_warnings,
            vec![
                "terminal 9's ended root program status: phase is missing",
                "terminal 9's ended child program status: id is empty",
                "terminal 9's ended child program status \"missing\" has no status",
                "terminal 9's ended child program status \"bad-status\": phase is missing",
                "terminal 9's ended child program status \"good\" came twice",
            ]
        );
    }
}

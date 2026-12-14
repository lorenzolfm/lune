use std::fmt;
use std::num::NonZeroU32;

use crate::v1;

const HARNESSES: [v1::Harness; 6] = [
    v1::Harness::ClaudeCode,
    v1::Harness::Pi,
    v1::Harness::Antigravity,
    v1::Harness::Codex,
    v1::Harness::Custom,
    v1::Harness::Unspecified,
];

#[must_use]
pub const fn file_of(harness: v1::Harness) -> &'static str {
    match harness {
        v1::Harness::ClaudeCode => "Claude Code's session file",
        v1::Harness::Pi => "pi's status file",
        v1::Harness::Antigravity => "Antigravity's status file",
        v1::Harness::Codex => "Codex's status file",
        v1::Harness::Custom => "a custom agent's status file",
        v1::Harness::Unspecified => "the file, of a harness this lune does not know,",
    }
}

const fn files_of(harness: v1::Harness) -> &'static str {
    match harness {
        v1::Harness::ClaudeCode => "Claude Code's session files",
        v1::Harness::Pi => "pi's status files",
        v1::Harness::Antigravity => "Antigravity's status files",
        v1::Harness::Codex => "Codex's status files",
        v1::Harness::Custom => "custom agents' status files",
        v1::Harness::Unspecified => "the files of harnesses this lune does not know",
    }
}

const fn place(harness: v1::Harness) -> usize {
    match harness {
        v1::Harness::ClaudeCode => 0,
        v1::Harness::Pi => 1,
        v1::Harness::Antigravity => 2,
        v1::Harness::Codex => 3,
        v1::Harness::Custom => 4,
        v1::Harness::Unspecified => 5,
    }
}

const _: () = {
    let mut index = 0;
    while index < HARNESSES.len() {
        assert!(place(HARNESSES[index]) == index);
        index += 1;
    }
};

impl v1::UnreadFile {
    #[must_use]
    pub fn runs_in(&self) -> v1::Harness {
        v1::Harness::said(self.harness)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unread {
    counts: [u32; HARNESSES.len()],
}

impl Unread {
    #[must_use]
    pub fn of(told: u32, listed: &[v1::UnreadFile]) -> Option<Self> {
        let mut counts = [0_u32; HARNESSES.len()];
        for file in listed {
            let count = &mut counts[place(file.runs_in())];
            *count = count.saturating_add(1);
        }
        let listed = u32::try_from(listed.len()).unwrap_or(u32::MAX);
        let unlisted = &mut counts[place(v1::Harness::ClaudeCode)];
        *unlisted = unlisted.saturating_add(told.saturating_sub(listed));
        let unread = Unread { counts };
        let count = unread.count();
        assert!(count >= told, "{count} unread of {told} told");
        assert!(count >= listed, "{count} unread of {listed} listed");
        (count > 0).then_some(unread)
    }

    #[must_use]
    pub fn count(&self) -> u32 {
        self.counts
            .iter()
            .fold(0_u32, |sum, count| sum.saturating_add(*count))
    }
}

impl fmt::Display for Unread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let said: Vec<String> = HARNESSES
            .iter()
            .zip(self.counts)
            .filter(|(_, count)| *count > 0)
            .map(|(harness, count)| format!("{count} of {}", files_of(*harness)))
            .collect();
        let (last, first) = said.split_last().expect("an unread count is never 0");
        f.write_str("luned cannot read ")?;
        if !first.is_empty() {
            write!(f, "{} and ", first.join(", "))?;
        }
        f.write_str(last)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unplaced {
    unread: Unread,
    unplaced: NonZeroU32,
}

impl Unplaced {
    #[must_use]
    pub fn new(unread: Unread, unplaced: NonZeroU32) -> Self {
        let count = unread.count();
        assert!(
            unplaced.get() <= count,
            "{unplaced} files unplaced of {count} unread"
        );
        Unplaced { unread, unplaced }
    }
}

impl fmt::Display for Unplaced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Unplaced { unread, unplaced } = *self;
        let count = unread.count();
        let runs = match unplaced.get() {
            1 if count == 1 => "its agent runs".to_owned(),
            all if all == count => "their agents run".to_owned(),
            1 => "1 of their agents runs".to_owned(),
            some => format!("{some} of their agents run"),
        };
        write!(f, "{unread}, nor tell where {runs}")
    }
}

impl v1::Host {
    #[must_use]
    pub fn unread_count(&self) -> Option<Unread> {
        Unread::of(self.unread, &self.unread_files)
    }
}

impl v1::ListAgentsResponse {
    #[must_use]
    pub fn unread_count(&self) -> Option<Unread> {
        Unread::of(self.unread, &self.unread_files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(harness: Option<v1::Harness>) -> v1::UnreadFile {
        v1::UnreadFile {
            pid: 7,
            terminal: None,
            harness: harness.map(Into::into),
        }
    }

    fn claude_code(told: u32) -> Unread {
        Unread::of(told, &[]).unwrap()
    }

    fn unplaced(unread: Unread, unplaced: u32) -> Unplaced {
        Unplaced::new(unread, NonZeroU32::new(unplaced).unwrap())
    }

    #[test]
    fn it_says_how_many_files_it_cannot_read_and_place() {
        let said = "luned cannot read 1 of Claude Code's session files";
        assert_eq!(claude_code(1).to_string(), said);
        assert_eq!(
            unplaced(claude_code(1), 1).to_string(),
            format!("{said}, nor tell where its agent runs")
        );
        let two = "luned cannot read 2 of Claude Code's session files, nor tell where";
        assert_eq!(
            unplaced(claude_code(2), 2).to_string(),
            format!("{two} their agents run")
        );
        assert_eq!(
            unplaced(claude_code(2), 1).to_string(),
            format!("{two} 1 of their agents runs")
        );
        let three = "luned cannot read 3 of Claude Code's session files, nor tell where";
        assert_eq!(
            unplaced(claude_code(3), 2).to_string(),
            format!("{three} 2 of their agents run")
        );
    }

    #[test]
    fn it_names_the_harness_each_file_it_cannot_read_belongs_to() {
        let pi = of(Some(v1::Harness::Pi));
        let claude = of(Some(v1::Harness::ClaudeCode));
        let unsaid = of(None);
        let unknown = v1::UnreadFile {
            harness: Some(99),
            ..of(None)
        };
        let said = |told, files: &[v1::UnreadFile]| Unread::of(told, files).unwrap().to_string();
        assert_eq!(said(1, &[pi]), "luned cannot read 1 of pi's status files");
        assert_eq!(
            said(2, &[claude, unsaid]),
            "luned cannot read 2 of Claude Code's session files"
        );
        assert_eq!(
            said(3, &[pi, claude, pi]),
            "luned cannot read 1 of Claude Code's session files and 2 of pi's status files"
        );
        assert_eq!(
            said(3, &[unknown, pi, claude]),
            "luned cannot read 1 of Claude Code's session files, 1 of pi's status files and 1 \
             of the files of harnesses this lune does not know"
        );
        assert_eq!(
            said(2, &[pi]),
            "luned cannot read 1 of Claude Code's session files and 1 of pi's status files"
        );
        let unread = Unread::of(1, &[pi]).unwrap();
        assert_eq!(
            unplaced(unread, 1).to_string(),
            "luned cannot read 1 of pi's status files, nor tell where its agent runs"
        );
        assert_eq!(Unread::of(0, &[]), None);
    }
}

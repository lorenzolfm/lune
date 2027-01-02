use std::fmt;
use std::sync::OnceLock;

pub use crate::level::Side;
use crate::level::{Fit, Levels, Speaks};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const _: () = assert!(
    env!("CARGO_PKG_VERSION_PRE").is_empty(),
    "a release has no pre-release"
);

const RELEASE: Release = match (
    number(env!("CARGO_PKG_VERSION_MAJOR")),
    number(env!("CARGO_PKG_VERSION_MINOR")),
    number(env!("CARGO_PKG_VERSION_PATCH")),
) {
    (Some(major), Some(minor), Some(patch)) => Release(major, minor, patch),
    _ => panic!("CARGO_PKG_VERSION is no three numbers"),
};

#[macro_export]
macro_rules! stamp {
    () => {{
        const BUILT: Option<u64> = match option_env!("LUNE_BUILT") {
            Some(seconds) => match u64::from_str_radix(seconds, 10) {
                Ok(seconds) => Some(seconds),
                Err(_) => panic!("LUNE_BUILT is no number of seconds"),
            },
            None => None,
        };
        const SLOT: Option<&str> = option_env!("LUNE_BUILD_SLOT");
        const _: () = if let Some(slot) = SLOT {
            assert!(BUILT.is_none(), "LUNE_BUILD_SLOT conflicts with LUNE_BUILT");
            assert!(
                matches!(slot.as_bytes(), b"LUNE_BUILT=____________________"),
                "invalid LUNE_BUILD_SLOT"
            );
        };
        let built = match SLOT {
            Some(slot) => $crate::release::build_slot(std::hint::black_box(slot)),
            None => BUILT,
        };
        $crate::release::stamp_from_macro(built)
    }};
}

struct Stamped {
    own: Build,
    said: String,
}

static STAMPED: OnceLock<Stamped> = OnceLock::new();

#[doc(hidden)]
#[must_use]
pub fn build_slot(slot: &str) -> Option<u64> {
    let field = slot
        .strip_prefix("LUNE_BUILT=")
        .expect("a build slot starts with LUNE_BUILT=");
    assert_eq!(field.len(), 20, "packaging preserves the build slot width");
    let seconds = field.trim_start_matches('_');
    (!seconds.is_empty()).then(|| seconds.parse().expect("a numeric build time"))
}

#[doc(hidden)]
pub fn stamp_from_macro(built: Option<u64>) {
    let stamped = STAMPED.get_or_init(|| {
        let own = Build {
            release: RELEASE,
            built,
        };
        let said = own.to_string();
        assert_eq!(
            Build::parse(&said),
            Some(own),
            "a build reads back as it is spelled"
        );
        Stamped { own, said }
    });
    assert_eq!(stamped.own.built, built, "a process is of one build");
}

fn stamped() -> &'static Stamped {
    STAMPED
        .get()
        .expect("a program stamps its build with lune_protocol::stamp! before it reads it")
}

#[must_use]
pub fn built() -> Option<u64> {
    stamped().own.built
}

#[must_use]
pub fn own() -> Build {
    stamped().own
}

#[must_use]
pub fn own_if_stamped() -> Option<Build> {
    STAMPED.get().map(|stamped| stamped.own)
}

#[must_use]
pub fn said() -> &'static str {
    &stamped().said
}

const fn number(said: &str) -> Option<u64> {
    match u64::from_str_radix(said, 10) {
        Ok(number) => Some(number),
        Err(_) => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Release(u64, u64, u64);

impl Release {
    #[must_use]
    pub fn parse(version: &str) -> Option<Release> {
        let mut numbers = version.split('.').map(|number| number.parse().ok());
        match (
            numbers.next(),
            numbers.next(),
            numbers.next(),
            numbers.next(),
        ) {
            (Some(Some(major)), Some(Some(minor)), Some(Some(patch)), None) => {
                Some(Release(major, minor, patch))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Build {
    release: Release,
    built: Option<u64>,
}

impl Build {
    #[must_use]
    pub fn of(version: &str, built: Option<u64>) -> Option<Build> {
        Some(Build {
            release: Release::parse(version)?,
            built,
        })
    }

    #[must_use]
    pub fn parse(said: &str) -> Option<Build> {
        match said.split_once('+') {
            Some((version, built)) => Build::of(version, Some(built.parse().ok()?)),
            None => Build::of(said, None),
        }
    }
}

impl fmt::Display for Build {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Release(major, minor, patch) = self.release;
        write!(f, "{major}.{minor}.{patch}")?;
        match self.built {
            Some(built) => write!(f, "+{built}"),
            None => Ok(()),
        }
    }
}

#[must_use]
pub fn talks(one: Build, other: Build) -> bool {
    one == other
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    spelled: String,
    build: Option<Build>,
    speaks: Speaks,
}

impl Peer {
    #[must_use]
    pub fn said(version: &str, built: Option<u64>, level: Option<u32>, min: Option<u32>) -> Peer {
        Peer {
            spelled: spelled(version, built),
            build: Build::of(version, built),
            speaks: Speaks::said(level, min),
        }
    }

    #[must_use]
    pub fn build(&self) -> Option<Build> {
        self.build
    }

    #[must_use]
    pub fn named(&self, name: &str, pid: Option<impl fmt::Display>) -> String {
        let pid = pid.map_or_default(|pid| format!("pid {pid}; "));
        format!("{name} {self} ({pid}{})", self.speaks)
    }
}

impl fmt::Display for Peer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.spelled)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Incompatible {
    peer: Peer,
    side: Side,
}

impl Incompatible {
    #[must_use]
    pub fn peer(&self) -> &Peer {
        &self.peer
    }

    #[must_use]
    pub fn side(&self) -> Side {
        self.side
    }

    #[must_use]
    pub fn said(&self, name: &str, pid: Option<impl fmt::Display>, own: &str) -> String {
        format!(
            "{} can't talk with this {}",
            self.peer.named(name, pid),
            own_named(own)
        )
    }

    #[must_use]
    pub fn update(&self, name: &str, own: &str) -> String {
        match self.side {
            Side::Behind => format!("update {name}"),
            Side::Ahead => format!("update this {own}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Of {
    Compatible(Peer),
    Incompatible(Incompatible),
}

#[must_use]
pub fn of(version: &str, built: Option<u64>, level: Option<u32>, min: Option<u32>) -> Of {
    let peer = Peer::said(version, built, level, min);
    match peer.speaks.fit() {
        Fit::Compatible => Of::Compatible(peer),
        Fit::Incompatible(side) => Of::Incompatible(Incompatible { peer, side }),
    }
}

#[must_use]
pub fn own_named(name: &str) -> String {
    format!("{name} {} ({})", said(), Levels::OWN)
}

#[must_use]
pub fn spelled(version: &str, built: Option<u64>) -> String {
    match built {
        Some(built) => format!("{version}+{built}"),
        None => version.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PROTOCOL, PROTOCOL_MIN};

    #[test]
    fn packaging_distinguishes_an_empty_slot_from_zero_and_fits_every_build_time() {
        assert_eq!(build_slot("LUNE_BUILT=____________________"), None);
        assert_eq!(build_slot("LUNE_BUILT=___________________0"), Some(0));
        assert_eq!(
            build_slot("LUNE_BUILT=__________1793301121"),
            Some(1793301121)
        );
        assert_eq!(
            build_slot("LUNE_BUILT=18446744073709551615"),
            Some(u64::MAX)
        );
    }

    #[test]
    fn a_build_reads_back_as_it_is_spelled() {
        crate::stamp!();
        for built in [None, Some(1793301121)] {
            assert_eq!(
                Build::parse(&spelled("0.2.2", built)),
                Build::of("0.2.2", built)
            );
        }
        assert_eq!(Build::parse(said()), Some(own()));
        assert_eq!(own().to_string(), said());
        assert_eq!(Build::parse("0.2.2+"), None);
        assert_eq!(Build::parse("0.2.2+x"), None);
        assert_eq!(Build::parse("0.2+1"), None);
    }

    #[test]
    fn another_build_at_a_compatible_level_is_compatible_and_says_how_it_is_spelled() {
        crate::stamp!();
        let (level, min) = (Some(PROTOCOL), Some(PROTOCOL_MIN));
        let Of::Compatible(own) = of(VERSION, built(), level, min) else {
            panic!("this build is compatible with itself");
        };
        assert_eq!(own.build(), Some(super::own()));
        let theirs = Some(built().map_or(0, |built| built + 1));
        let Of::Compatible(other) = of("99.0.0", theirs, level, min) else {
            panic!("another build at this level is compatible");
        };
        assert_ne!(other.build(), Some(super::own()));
        assert_eq!(other.to_string(), spelled("99.0.0", theirs));
        let unread = Peer::said("0.3.0-rc.1", built(), level, min);
        assert_eq!(unread.build(), None);
    }

    #[test]
    fn an_incompatible_peer_names_both_builds_and_levels_and_what_to_update() {
        crate::stamp!();
        let incompatible = |level, min| match of("99.0.0", None, level, min) {
            Of::Incompatible(incompatible) => incompatible,
            Of::Compatible(peer) => panic!("{peer} is incompatible"),
        };
        let ahead = incompatible(Some(PROTOCOL + 1), Some(PROTOCOL + 1));
        assert_eq!(ahead.side(), Side::Ahead);
        let next = PROTOCOL + 1;
        assert_eq!(
            ahead.said("luned", Some(7), "lune"),
            format!(
                "luned 99.0.0 (pid 7; protocol {next}, talks to {next} and up) can't talk with \
                 this lune {} (protocol {PROTOCOL}, talks to {PROTOCOL_MIN} and up)",
                said()
            )
        );
        assert_eq!(ahead.update("luned", "lune"), "update this lune");
        let unsaid = incompatible(None, None);
        assert_eq!(unsaid.side(), Side::Behind);
        assert_eq!(unsaid.update("luned", "lune"), "update luned");
        let said = unsaid.said("luned", None::<u32>, "lune");
        assert!(
            said.starts_with("luned 99.0.0 (no protocol level, as builds before levels) can't"),
            "{said}"
        );
        assert_eq!(
            incompatible(Some(PROTOCOL_MIN - 1), Some(0)).side(),
            Side::Behind
        );
    }

    #[test]
    fn any_two_builds_read_each_other_s_info() {
        use prost::Message as _;
        use prost::encoding::{bytes, string, uint32, uint64};

        use crate::v1::InfoResponse;

        let said = |zellij_folder: Option<&[u8]>| {
            let mut said = Vec::new();
            string::encode(1, &"0.3.0".to_owned(), &mut said);
            uint32::encode(2, &7, &mut said);
            if let Some(folder) = zellij_folder {
                bytes::encode(4, &folder.to_vec(), &mut said);
            }
            bytes::encode(5, &b"/home/you/.claude".to_vec(), &mut said);
            uint64::encode(6, &1_793_301_121, &mut said);
            uint32::encode(8, &3, &mut said);
            uint32::encode(9, &2, &mut said);
            said
        };
        let info = InfoResponse {
            version: "0.3.0".to_owned(),
            pid: 7,
            started_at: None,
            claude_folder: Some(b"/home/you/.claude".to_vec()),
            built: Some(1_793_301_121),
            agy_folder: None,
            protocol: Some(3),
            protocol_min: Some(2),
            mux: None,
            graphql_usage: None,
            harnesses: Vec::new(),
        };
        assert_eq!(
            info.encode_to_vec(),
            said(None),
            "an older lune reads this luned's"
        );
        let older = InfoResponse::decode(said(Some(b"/tmp/zellij-1000")).as_slice());
        assert_eq!(older.unwrap(), info, "and this lune reads an older luned's");
    }
}

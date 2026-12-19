use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};

pub use lune_domain::agent::Harness;
use lune_domain::agent::LaunchOptions;
use lune_domain::projects::Argv;
use luned::api;
use luned::skills::NameRef;

use notify::RecommendedWatcher;

use crate::host::{Event, ToLoop};
use crate::state;

const FILE: &str = "agent";

const LAUNCH_FILE: &str = "agent-launch.json";

const FILE_BYTES_MAX: u64 = 64;

const LAUNCH_FILE_BYTES_MAX: u64 = 4096;

const _: () = assert!(FILE_BYTES_MAX >= 16);
const _: () = assert!(LAUNCH_FILE_BYTES_MAX >= 256);

pub const fn name(harness: Harness) -> &'static str {
    harness.program()
}

pub const fn next(harness: Harness) -> Harness {
    match harness {
        Harness::ClaudeCode => Harness::Pi,
        Harness::Pi => Harness::Antigravity,
        Harness::Antigravity => Harness::Codex,
        Harness::Codex => Harness::ClaudeCode,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picked {
    ByView(Harness),
    ByYou(Harness),
}

impl Picked {
    pub const fn harness(self) -> Harness {
        match self {
            Picked::ByView(harness) | Picked::ByYou(harness) => harness,
        }
    }

    pub const fn next(self) -> Picked {
        Picked::ByYou(next(self.harness()))
    }
}

pub fn spelled(harness: Harness, skill: NameRef<'_>) -> String {
    match harness {
        Harness::ClaudeCode | Harness::Antigravity => format!("/{skill}"),
        Harness::Pi => format!("/skill:{skill}"),
        Harness::Codex => format!("${skill}"),
    }
}

pub fn of(agent: &api::Agent) -> Option<Harness> {
    match agent.runs_in() {
        api::Harness::ClaudeCode => Some(Harness::ClaudeCode),
        api::Harness::Pi => Some(Harness::Pi),
        api::Harness::Antigravity => Some(Harness::Antigravity),
        api::Harness::Codex => Some(Harness::Codex),
        api::Harness::Custom | api::Harness::Unspecified => None,
    }
}

pub fn on_skill(harness: Harness, skill: NameRef<'_>, given: Option<&str>) -> Result<Argv, String> {
    let spelled = spelled(harness, skill);
    let prompt = match given {
        Some(given) => format!("{spelled} {given}"),
        None => spelled,
    };
    let words = match harness {
        Harness::ClaudeCode | Harness::Pi | Harness::Codex => {
            vec![name(harness).to_owned(), prompt]
        }
        Harness::Antigravity => vec![name(harness).to_owned(), "-i".to_owned(), prompt],
    };
    Argv::parse(words)
}

#[derive(Debug)]
struct StoreFile {
    dir: PathBuf,
    path: PathBuf,
}

impl StoreFile {
    fn new(path: PathBuf) -> Result<Self, String> {
        let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) else {
            return Err(format!("{}: no parent folder", path.display()));
        };
        Ok(StoreFile {
            dir: dir.to_owned(),
            path,
        })
    }
}

#[derive(Debug)]
enum Backing {
    Memory,
    Unready(StoreFile),
    File(StoreFile),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchPresets {
    claude: LaunchOptions,
    pi: LaunchOptions,
    antigravity: LaunchOptions,
    codex: LaunchOptions,
}

impl LaunchPresets {
    #[must_use]
    pub fn get(&self, harness: Harness) -> LaunchOptions {
        match harness {
            Harness::ClaudeCode => self.claude.clone(),
            Harness::Pi => self.pi.clone(),
            Harness::Antigravity => self.antigravity.clone(),
            Harness::Codex => self.codex.clone(),
        }
    }

    pub fn set(&mut self, harness: Harness, options: LaunchOptions) {
        match harness {
            Harness::ClaudeCode => self.claude = options,
            Harness::Pi => self.pi = options,
            Harness::Antigravity => self.antigravity = options,
            Harness::Codex => self.codex = options,
        }
    }
}

#[derive(Debug)]
pub struct Kept {
    harness: Harness,
    launch: BTreeMap<u8, LaunchOptions>,
    backing: Backing,
}

impl Default for Kept {
    fn default() -> Self {
        Kept {
            harness: Harness::ClaudeCode,
            launch: BTreeMap::new(),
            backing: Backing::Memory,
        }
    }
}

impl Kept {
    pub fn shared(state_folder: &state::Folder) -> (Self, Option<String>) {
        match state_folder.path(FILE) {
            Ok(file) => Kept::within(file),
            Err(unset) => (Kept::default(), Some(unset.to_string())),
        }
    }

    pub fn within(file: PathBuf) -> (Self, Option<String>) {
        let store = match StoreFile::new(file) {
            Ok(store) => store,
            Err(why) => return (Kept::default(), Some(why)),
        };
        if let Err(error) = fs::create_dir_all(&store.dir) {
            let why = format!("{}: {error}", store.path.display());
            let kept = Kept {
                harness: Harness::ClaudeCode,
                launch: BTreeMap::new(),
                backing: Backing::Unready(store),
            };
            return (kept, Some(why));
        }
        let mut kept = Kept {
            harness: Harness::ClaudeCode,
            launch: BTreeMap::new(),
            backing: Backing::File(store),
        };
        let unread = kept.reload().err();
        (kept, unread)
    }

    pub fn harness(&self) -> Harness {
        self.harness
    }

    #[must_use]
    pub fn launch_options(&self, harness: Harness) -> LaunchOptions {
        let defaults = luned::agent_defaults::load().for_harness(harness);
        self.launch
            .get(&(harness as u8))
            .cloned()
            .unwrap_or_default()
            .with_defaults(&defaults)
    }

    #[must_use]
    pub fn launch_presets(&self) -> LaunchPresets {
        LaunchPresets {
            claude: self.launch_options(Harness::ClaudeCode),
            pi: self.launch_options(Harness::Pi),
            antigravity: self.launch_options(Harness::Antigravity),
            codex: self.launch_options(Harness::Codex),
        }
    }

    pub fn file(&self) -> Option<&Path> {
        match &self.backing {
            Backing::File(store) => Some(&store.path),
            Backing::Memory | Backing::Unready(_) => None,
        }
    }

    pub fn reload(&mut self) -> Result<(), String> {
        let Backing::File(store) = &self.backing else {
            return Ok(());
        };
        self.harness = read_file(&store.path)?;
        self.launch = read_launch_file(&store.dir.join(LAUNCH_FILE)).unwrap_or_default();
        Ok(())
    }

    pub fn keep(&mut self, harness: Harness) -> Result<(), String> {
        let store = match &self.backing {
            Backing::Memory => {
                self.harness = harness;
                return Ok(());
            }
            Backing::File(store) | Backing::Unready(store) => store,
        };
        let unfinished = store.dir.join(format!("{FILE}.{}", state::unfinished()));
        let written = fs::create_dir_all(&store.dir)
            .and_then(|()| fs::write(&unfinished, format!("{}\n", name(harness))))
            .and_then(|()| fs::rename(&unfinished, &store.path));
        if let Err(error) = written {
            let _ = fs::remove_file(&unfinished);
            return Err(format!("{}: {error}", store.path.display()));
        }
        self.backing = match std::mem::replace(&mut self.backing, Backing::Memory) {
            Backing::File(store) | Backing::Unready(store) => Backing::File(store),
            Backing::Memory => Backing::Memory,
        };
        self.harness = harness;
        Ok(())
    }

    pub fn keep_launch_options(
        &mut self,
        harness: Harness,
        options: LaunchOptions,
    ) -> Result<(), String> {
        options.validate(harness)?;
        let mut next_map = self.launch.clone();
        if options.is_empty() {
            next_map.remove(&(harness as u8));
        } else {
            next_map.insert(harness as u8, options);
        }
        let store = match &self.backing {
            Backing::Memory => {
                self.launch = next_map;
                return Ok(());
            }
            Backing::File(store) | Backing::Unready(store) => store,
        };
        let target = store.dir.join(LAUNCH_FILE);
        let serialized = serialize_launch_map(&next_map)?;
        let unfinished = store
            .dir
            .join(format!("{LAUNCH_FILE}.{}", state::unfinished()));
        let written = fs::create_dir_all(&store.dir)
            .and_then(|()| fs::write(&unfinished, serialized))
            .and_then(|()| fs::rename(&unfinished, &target));
        if let Err(error) = written {
            let _ = fs::remove_file(&unfinished);
            return Err(format!("{}: {error}", target.display()));
        }
        self.launch = next_map;
        Ok(())
    }
}

pub fn read_kept(state_folder: &state::Folder) -> Result<Harness, String> {
    let path = state_folder.path(FILE).map_err(|unset| unset.to_string())?;
    read_file(&path)
}

fn serialize_launch_map(map: &BTreeMap<u8, LaunchOptions>) -> Result<String, String> {
    let mut named: BTreeMap<&'static str, &LaunchOptions> = BTreeMap::new();
    for harness in Harness::ALL {
        if let Some(options) = map.get(&(harness as u8))
            && !options.is_empty()
        {
            named.insert(harness.program(), options);
        }
    }
    serde_json::to_string_pretty(&named)
        .map_err(|error| format!("launch options did not serialize: {error}"))
}

fn read_launch_file(path: &Path) -> Result<BTreeMap<u8, LaunchOptions>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take(LAUNCH_FILE_BYTES_MAX + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let len = u64::try_from(bytes.len()).expect("small bounded file length fits u64");
    if len > LAUNCH_FILE_BYTES_MAX {
        return Err(format!(
            "{}: it holds more than {LAUNCH_FILE_BYTES_MAX} bytes",
            path.display()
        ));
    }
    let text = String::from_utf8(bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    let parsed: BTreeMap<String, LaunchOptions> =
        serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut result = BTreeMap::new();
    for (key, options) in parsed {
        if let Some(harness) = Harness::from_config_key(&key)
            && options.validate(harness).is_ok()
        {
            result.insert(harness as u8, options);
        }
    }
    Ok(result)
}

fn read_file(path: &Path) -> Result<Harness, String> {
    let text = match read_bounded(path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Harness::ClaudeCode),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let program = text.trim();
    Harness::from_program(program)
        .ok_or_else(|| format!("{}: {program:?} is no harness lune knows", path.display()))
}

fn read_bounded(path: &Path) -> std::io::Result<String> {
    let file = File::open(path)?;
    let mut bytes = Vec::new();
    file.take(FILE_BYTES_MAX + 1).read_to_end(&mut bytes)?;
    let len = u64::try_from(bytes.len()).expect("a small bounded file length fits a u64");
    if len > FILE_BYTES_MAX {
        return Err(std::io::Error::new(
            ErrorKind::FileTooLarge,
            format!("it holds more than {FILE_BYTES_MAX} bytes"),
        ));
    }
    String::from_utf8(bytes).map_err(|error| std::io::Error::new(ErrorKind::InvalidData, error))
}

pub fn watch(file: &Path, events: ToLoop) -> notify::Result<RecommendedWatcher> {
    state::watch_file(file, events, || Event::Agent)
}

#[cfg(test)]
mod tests {
    use lune_domain::projects::{LINE_BYTES_MAX, Line};

    use super::*;

    #[test]
    fn a_skill_starts_an_unnamed_agent_in_its_harness_s_spelling() {
        let tigerstyle = NameRef::from_static("tigerstyle");
        let code_review = NameRef::from_static("code-review");
        assert_eq!(
            on_skill(Harness::ClaudeCode, tigerstyle, None)
                .unwrap()
                .words(),
            ["claude", "/tigerstyle"]
        );
        assert_eq!(
            on_skill(Harness::ClaudeCode, code_review, Some("since main"))
                .unwrap()
                .words(),
            ["claude", "/code-review since main"]
        );
        assert_eq!(
            on_skill(Harness::Pi, tigerstyle, None).unwrap().words(),
            ["pi", "/skill:tigerstyle"]
        );
        assert_eq!(
            on_skill(Harness::Pi, code_review, Some("since main"))
                .unwrap()
                .words(),
            ["pi", "/skill:code-review since main"]
        );
        assert_eq!(
            on_skill(Harness::Antigravity, tigerstyle, None)
                .unwrap()
                .words(),
            ["agy", "-i", "/tigerstyle"]
        );
        assert_eq!(
            on_skill(Harness::Antigravity, code_review, Some("since main"))
                .unwrap()
                .words(),
            ["agy", "-i", "/code-review since main"]
        );
        assert_eq!(
            on_skill(Harness::Codex, tigerstyle, None).unwrap().words(),
            ["codex", "$tigerstyle"]
        );
        assert_eq!(
            on_skill(Harness::Codex, code_review, Some("since main"))
                .unwrap()
                .words(),
            ["codex", "$code-review since main"]
        );
    }

    #[test]
    fn an_agent_is_refused_words_that_no_command_line_holds() {
        let defaults = LaunchOptions::default();
        let refused = Err(Line::parse(&"x".repeat(LINE_BYTES_MAX + 1)).unwrap_err());
        let fits = "x".repeat(LINE_BYTES_MAX - "pi -- ".len());
        let argv = Argv::launch(Harness::Pi, &defaults, Some(fits.clone()));
        let argv = argv.expect("pi and the words fill a command line");
        assert_eq!(
            argv.words(),
            ["pi".to_owned(), "--".to_owned(), fits.clone()]
        );
        assert_eq!(
            Argv::launch(Harness::Pi, &defaults, Some(format!("{fits}x"))),
            refused
        );
        assert_eq!(
            Argv::launch(Harness::Pi, &defaults, Some("x".repeat(LINE_BYTES_MAX))),
            refused
        );
        assert_eq!(
            on_skill(
                Harness::Pi,
                NameRef::from_static("tdd"),
                Some(&"x".repeat(LINE_BYTES_MAX)),
            ),
            refused
        );
    }

    #[test]
    fn kept_persists_per_harness_launch_options_across_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let (mut kept, unread) = Kept::within(file.clone());
        assert_eq!(unread, None);
        let claude_opts = LaunchOptions {
            model: Some("claude-opus-4-6".to_owned()),
            effort: Some("high".parse().unwrap()),
            permission_mode: Some(lune_domain::agent::PermissionMode::AutoAcceptEdits),
        };
        let codex_opts = LaunchOptions {
            model: Some("gpt-5.4".to_owned()),
            effort: Some("xhigh".parse().unwrap()),
            permission_mode: Some(lune_domain::agent::PermissionMode::Auto),
        };
        kept.keep_launch_options(Harness::ClaudeCode, claude_opts.clone())
            .unwrap();
        kept.keep_launch_options(Harness::Codex, codex_opts.clone())
            .unwrap();
        let (reloaded, unread) = Kept::within(file);
        assert_eq!(unread, None);
        assert_eq!(reloaded.launch_options(Harness::ClaudeCode), claude_opts);
        assert_eq!(reloaded.launch_options(Harness::Codex), codex_opts);
    }

    #[test]
    fn a_harness_is_known_by_its_program_s_name() {
        let mut picked = Harness::ClaudeCode;
        for harness in Harness::ALL {
            assert_eq!(Harness::from_program(name(harness)), Some(harness));
            assert_eq!(picked, harness, "the pick steps through every harness");
            picked = next(picked);
        }
        assert_eq!(picked, Harness::ClaudeCode, "and comes back round");
        assert_eq!(Harness::from_program("opencode"), None);
    }

    #[test]
    fn the_harness_picked_is_kept_for_every_lune() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("lune").join(FILE);
        let (mut one, unread) = Kept::within(file.clone());
        assert_eq!((one.harness(), unread), (Harness::ClaudeCode, None));
        let (mut two, _) = Kept::within(file.clone());

        one.keep(Harness::Pi).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "pi\n");
        assert_eq!(Kept::within(file.clone()).0.harness(), Harness::Pi);
        two.reload().unwrap();
        assert_eq!(two.harness(), Harness::Pi);
    }

    #[test]
    fn a_file_that_names_no_harness_says_why() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join(FILE);
        fs::write(&file, "opencode\n").unwrap();
        let (mut kept, unread) = Kept::within(file.clone());
        assert_eq!(kept.harness(), Harness::ClaudeCode);
        assert!(unread.is_some_and(|why| why.contains("\"opencode\" is no harness")));
        kept.keep(Harness::Pi).unwrap();
        assert_eq!(Kept::within(file).0.harness(), Harness::Pi);

        let blocker = scratch.path().join("not a folder");
        fs::write(&blocker, "").unwrap();
        let (mut kept, unread) = Kept::within(blocker.join(FILE));
        assert!(unread.is_some_and(|why| why.contains("not a folder")));
        assert_eq!(kept.file(), None);
        assert!(kept.keep(Harness::Pi).is_err());
        assert_eq!(
            kept.harness(),
            Harness::ClaudeCode,
            "a failed write does not diverge memory from disk"
        );

        let file = scratch.path().join("reset").join(FILE);
        let (mut kept, unread) = Kept::within(file.clone());
        assert_eq!(unread, None);
        kept.keep(Harness::Pi).unwrap();
        assert_eq!(kept.harness(), Harness::Pi);
        fs::remove_file(&file).unwrap();
        kept.reload().unwrap();
        assert_eq!(
            kept.harness(),
            Harness::ClaudeCode,
            "removing the agent file returns to the default harness"
        );

        fs::write(
            &file,
            "x".repeat(usize::try_from(FILE_BYTES_MAX + 1).unwrap()),
        )
        .unwrap();
        assert!(kept.reload().is_err());
    }

    #[test]
    fn read_kept_reports_corrupt_files_and_does_not_create_missing_folders() {
        let scratch = tempfile::tempdir().unwrap();
        let missing_dir = scratch.path().join("uncreated");
        let missing = state::Folder::at(missing_dir.clone());
        assert_eq!(read_kept(&missing), Ok(Harness::ClaudeCode));
        assert!(
            !missing_dir.exists(),
            "read-only lookup does not create the state directory"
        );

        let folder = state::Folder::at(scratch.path().to_path_buf());
        let file = scratch.path().join(FILE);
        fs::write(&file, "pi\n").unwrap();
        assert_eq!(read_kept(&folder), Ok(Harness::Pi));

        fs::write(&file, "opencode\n").unwrap();
        let why = read_kept(&folder).unwrap_err();
        assert!(why.contains("\"opencode\" is no harness"), "{why}");
    }
}

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{ErrorKind, Read as _};
use std::path::{Path, PathBuf};

pub use lune_domain::agent::Harness;
use lune_domain::agent::{LaunchOptions, LaunchPresets};
use lune_domain::projects::Argv;
use luned::agent_defaults::AgentDefaults;
use luned::api;
use luned::skills::NameRef;

use crate::folder_watch::{System, Watch};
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
pub struct LaunchChoices {
    picks: LaunchPresets,
    defaults: LaunchPresets,
    prompt_runner: Option<Harness>,
}

impl LaunchChoices {
    #[must_use]
    pub const fn new(picks: LaunchPresets, defaults: LaunchPresets) -> Self {
        LaunchChoices {
            picks,
            defaults,
            prompt_runner: None,
        }
    }

    #[must_use]
    pub const fn with_prompt_runner(mut self, prompt_runner: Option<Harness>) -> Self {
        self.prompt_runner = prompt_runner;
        self
    }

    #[must_use]
    pub const fn prompt_runner(&self) -> Option<Harness> {
        self.prompt_runner
    }

    #[must_use]
    pub const fn picked(&self, harness: Harness) -> &LaunchOptions {
        self.picks.get(harness)
    }

    #[must_use]
    pub const fn default_of(&self, harness: Harness) -> &LaunchOptions {
        self.defaults.get(harness)
    }

    #[must_use]
    pub fn resolved(&self, harness: Harness) -> LaunchOptions {
        self.picked(harness).with_defaults(self.default_of(harness))
    }

    pub fn pick(&mut self, harness: Harness, options: LaunchOptions) -> Result<(), String> {
        self.picks.set(harness, options)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DefaultsFrom {
    Nowhere,
    Config,
    #[cfg(test)]
    File(PathBuf),
}

#[derive(Debug)]
pub struct Kept {
    harness: Harness,
    launch: LaunchPresets,
    defaults_from: DefaultsFrom,
    backing: Backing,
}

impl Default for Kept {
    fn default() -> Self {
        Kept {
            harness: Harness::ClaudeCode,
            launch: LaunchPresets::default(),
            defaults_from: DefaultsFrom::Nowhere,
            backing: Backing::Memory,
        }
    }
}

impl Kept {
    pub fn shared(state_folder: &state::Folder) -> (Self, Option<String>) {
        let (kept, unread) = match state_folder.path(FILE) {
            Ok(file) => Kept::within(file),
            Err(unset) => (Kept::default(), Some(unset.to_string())),
        };
        let kept = Kept {
            defaults_from: DefaultsFrom::Config,
            ..kept
        };
        (kept, unread)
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
                launch: LaunchPresets::default(),
                defaults_from: DefaultsFrom::Nowhere,
                backing: Backing::Unready(store),
            };
            return (kept, Some(why));
        }
        let mut kept = Kept {
            harness: Harness::ClaudeCode,
            launch: LaunchPresets::default(),
            defaults_from: DefaultsFrom::Nowhere,
            backing: Backing::File(store),
        };
        let unread = kept.reload().err();
        (kept, unread)
    }

    pub fn harness(&self) -> Harness {
        self.harness
    }

    #[cfg(test)]
    pub fn with_config_file(mut self, path: PathBuf) -> Self {
        self.defaults_from = DefaultsFrom::File(path);
        self
    }

    #[must_use]
    pub fn launch_choices(&self) -> (LaunchChoices, Vec<String>) {
        let AgentDefaults {
            presets,
            prompt_runner,
            warnings,
        } = match &self.defaults_from {
            DefaultsFrom::Nowhere => AgentDefaults::default(),
            DefaultsFrom::Config => luned::agent_defaults::load(),
            #[cfg(test)]
            DefaultsFrom::File(path) => luned::agent_defaults::load_from(path),
        };
        (
            LaunchChoices::new(self.launch.clone(), presets).with_prompt_runner(prompt_runner),
            warnings,
        )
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
        self.launch = read_launch_file(&store.dir.join(LAUNCH_FILE))?;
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
        self.launch.set(harness, options.clone())?;
        let store = match &self.backing {
            Backing::Memory => return Ok(()),
            Backing::File(store) | Backing::Unready(store) => store,
        };
        let target = store.dir.join(LAUNCH_FILE);
        if let Ok(mut shared) = read_launch_file(&target) {
            shared.set(harness, options)?;
            self.launch = shared;
        }
        let serialized = serialize_launch(&self.launch)?;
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
        Ok(())
    }
}

pub fn read_kept(state_folder: &state::Folder) -> Result<Harness, String> {
    let path = state_folder.path(FILE).map_err(|unset| unset.to_string())?;
    read_file(&path)
}

fn serialize_launch(presets: &LaunchPresets) -> Result<String, String> {
    let named: BTreeMap<&'static str, &LaunchOptions> = Harness::ALL
        .into_iter()
        .map(|harness| (harness.program(), presets.get(harness)))
        .filter(|(_, options)| !options.is_empty())
        .collect();
    serde_json::to_string_pretty(&named)
        .map_err(|error| format!("launch options did not serialize: {error}"))
}

fn read_launch_file(path: &Path) -> Result<LaunchPresets, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(LaunchPresets::default()),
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
    let mut parsed: BTreeMap<String, LaunchOptions> =
        serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut presets = LaunchPresets::default();
    for harness in Harness::ALL {
        if let Some(options) = parsed.remove(harness.program()) {
            presets
                .set(harness, options)
                .map_err(|why| format!("{}: {why}", path.display()))?;
        }
    }
    Ok(presets)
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

pub fn watch(system: &System, file: &Path, events: ToLoop) -> notify::Result<Watch> {
    state::watch_file(system, file, events, || Event::Agent)
}

#[cfg(test)]
mod tests {
    use lune_domain::agent::PermissionMode;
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
            model: Some("claude-opus-4-6".parse().unwrap()),
            effort: Some("high".parse().unwrap()),
            permission_mode: Some(PermissionMode::AutoAcceptEdits),
        };
        let codex_opts = LaunchOptions {
            model: Some("gpt-5.4".parse().unwrap()),
            effort: Some("xhigh".parse().unwrap()),
            permission_mode: Some(PermissionMode::Auto),
        };
        kept.keep_launch_options(Harness::ClaudeCode, claude_opts.clone())
            .unwrap();
        kept.keep_launch_options(Harness::Codex, codex_opts.clone())
            .unwrap();
        let (reloaded, unread) = Kept::within(file);
        assert_eq!(unread, None);
        let (choices, _) = reloaded.launch_choices();
        assert_eq!(choices.picked(Harness::ClaudeCode), &claude_opts);
        assert_eq!(choices.picked(Harness::Codex), &codex_opts);
    }

    #[test]
    fn two_lunes_keep_the_options_of_different_harnesses_without_losing_either() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(FILE);
        let (mut one, _) = Kept::within(file.clone());
        let (mut two, _) = Kept::within(file.clone());
        let supervised = LaunchOptions {
            permission_mode: Some(PermissionMode::Supervised),
            ..LaunchOptions::default()
        };
        one.keep_launch_options(Harness::ClaudeCode, supervised.clone())
            .unwrap();
        two.keep_launch_options(Harness::Codex, supervised.clone())
            .unwrap();
        let (choices, _) = Kept::within(file).0.launch_choices();
        assert_eq!(choices.picked(Harness::ClaudeCode), &supervised);
        assert_eq!(choices.picked(Harness::Codex), &supervised);
    }

    #[test]
    fn options_that_could_not_be_written_still_hold_for_this_lune() {
        let dir = tempfile::tempdir().unwrap();
        let (mut kept, _) = Kept::within(dir.path().join(FILE));
        fs::create_dir(dir.path().join(LAUNCH_FILE)).unwrap();
        let supervised = LaunchOptions {
            permission_mode: Some(PermissionMode::Supervised),
            ..LaunchOptions::default()
        };
        assert!(
            kept.keep_launch_options(Harness::ClaudeCode, supervised.clone())
                .is_err()
        );
        let (choices, _) = kept.launch_choices();
        assert_eq!(choices.picked(Harness::ClaudeCode), &supervised);
    }

    #[test]
    fn a_pick_beats_the_config_default_and_the_rest_falls_through() {
        let mut defaults = LaunchPresets::default();
        defaults
            .set(
                Harness::ClaudeCode,
                LaunchOptions {
                    model: Some("opus".parse().unwrap()),
                    effort: None,
                    permission_mode: Some(PermissionMode::FullAccess),
                },
            )
            .unwrap();
        let mut choices = LaunchChoices::new(LaunchPresets::default(), defaults);
        let supervised = LaunchOptions {
            permission_mode: Some(PermissionMode::Supervised),
            ..LaunchOptions::default()
        };
        choices
            .pick(Harness::ClaudeCode, supervised.clone())
            .unwrap();
        assert_eq!(choices.picked(Harness::ClaudeCode), &supervised);
        let resolved = choices.resolved(Harness::ClaudeCode);
        assert_eq!(resolved.permission_mode, Some(PermissionMode::Supervised));
        assert_eq!(resolved.model, Some("opus".parse().unwrap()));
    }

    #[test]
    fn kept_launch_choices_retains_prompt_runner_and_surfaces_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");

        fs::write(&config, "[agents]\nprompt_runner = \"pi\"\n").unwrap();
        let kept = Kept::default().with_config_file(config.clone());
        let (choices, warnings) = kept.launch_choices();
        assert_eq!(choices.prompt_runner(), Some(Harness::Pi));
        assert!(warnings.is_empty(), "{warnings:?}");

        fs::write(&config, "[agents]\nprompt_runner = \"codex\"\n").unwrap();
        let (choices, warnings) = kept.launch_choices();
        assert_eq!(choices.prompt_runner(), Some(Harness::Codex));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("Talk") && warnings[0].contains("codex"));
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

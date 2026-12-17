use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use luned::tray_config::{self, TrayConfig};

#[cfg(any(target_os = "macos", test))]
pub const DEFAULT_MACOS_BUNDLE_ID: &str = "com.mitchellh.ghostty";

const PATH_ENTRIES_MAX: usize = 256;

const _: () = assert!(PATH_ENTRIES_MAX > 0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    #[cfg(any(not(target_os = "macos"), test))]
    Linux,
    #[cfg(any(target_os = "macos", test))]
    MacOs,
}

impl Platform {
    #[must_use]
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::Linux
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalKind {
    Ghostty,
    Kitty,
    WezTerm,
    Alacritty,
    Foot,
    ITerm2,
    TerminalApp,
}

impl TerminalKind {
    #[cfg(any(not(target_os = "macos"), test))]
    pub const LINUX_ORDER: [Self; 5] = [
        Self::Ghostty,
        Self::Kitty,
        Self::WezTerm,
        Self::Alacritty,
        Self::Foot,
    ];

    #[cfg(any(target_os = "macos", test))]
    pub const MACOS_ORDER: [Self; 6] = [
        Self::Ghostty,
        Self::Kitty,
        Self::WezTerm,
        Self::Alacritty,
        Self::ITerm2,
        Self::TerminalApp,
    ];

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let leaf = Path::new(trimmed)
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or(trimmed);
        match leaf.to_ascii_lowercase().as_str() {
            "ghostty" | "ghostty.app" | "com.mitchellh.ghostty" => Some(Self::Ghostty),
            "kitty" | "kitty.app" | "net.kovidgoyal.kitty" => Some(Self::Kitty),
            "wezterm" | "wezterm-gui" | "wezterm.app" | "com.github.wez.wezterm" => {
                Some(Self::WezTerm)
            }
            "alacritty" | "alacritty.app" | "org.alacritty" => Some(Self::Alacritty),
            "foot" | "footclient" => Some(Self::Foot),
            "iterm2" | "iterm" | "iterm.app" | "com.googlecode.iterm2" => Some(Self::ITerm2),
            "terminal" | "terminal.app" | "com.apple.terminal" => Some(Self::TerminalApp),
            _ => None,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ghostty => "ghostty",
            Self::Kitty => "kitty",
            Self::WezTerm => "wezterm",
            Self::Alacritty => "alacritty",
            Self::Foot => "foot",
            Self::ITerm2 => "iTerm2",
            Self::TerminalApp => "Terminal.app",
        }
    }

    #[must_use]
    pub const fn linux_executable(self) -> Option<&'static str> {
        match self {
            Self::Ghostty => Some("ghostty"),
            Self::Kitty => Some("kitty"),
            Self::WezTerm => Some("wezterm"),
            Self::Alacritty => Some("alacritty"),
            Self::Foot => Some("foot"),
            Self::ITerm2 | Self::TerminalApp => None,
        }
    }

    #[cfg(any(target_os = "macos", test))]
    #[must_use]
    pub const fn macos_bundle_id(self) -> Option<&'static str> {
        match self {
            Self::Ghostty => Some("com.mitchellh.ghostty"),
            Self::Kitty => Some("net.kovidgoyal.kitty"),
            Self::WezTerm => Some("com.github.wez.wezterm"),
            Self::Alacritty => Some("org.alacritty"),
            Self::Foot => None,
            Self::ITerm2 => Some("com.googlecode.iterm2"),
            Self::TerminalApp => Some("com.apple.Terminal"),
        }
    }

    #[cfg(target_os = "macos")]
    #[must_use]
    pub const fn macos_app_bundle(self) -> Option<&'static str> {
        match self {
            Self::Ghostty => Some("Ghostty.app"),
            Self::Kitty => Some("kitty.app"),
            Self::WezTerm => Some("WezTerm.app"),
            Self::Alacritty => Some("Alacritty.app"),
            Self::Foot => None,
            Self::ITerm2 => Some("iTerm.app"),
            Self::TerminalApp => Some("Terminal.app"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TerminalProvider {
    Builtin {
        kind: TerminalKind,
        executable: Option<PathBuf>,
    },
    Custom {
        program: PathBuf,
    },
}

impl TerminalProvider {
    #[must_use]
    pub fn display_name(&self) -> String {
        match self {
            Self::Builtin {
                executable: Some(program),
                ..
            }
            | Self::Custom { program } => program.display().to_string(),
            Self::Builtin {
                kind,
                executable: None,
            } => kind.name().to_owned(),
        }
    }
}

#[cfg(any(not(target_os = "macos"), test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinuxTerminal {
    Ghostty,
    Kitty,
    WezTerm,
    Alacritty,
    Foot,
}

#[cfg(any(not(target_os = "macos"), test))]
impl LinuxTerminal {
    const fn from_kind(kind: TerminalKind) -> Option<Self> {
        match kind {
            TerminalKind::Ghostty => Some(Self::Ghostty),
            TerminalKind::Kitty => Some(Self::Kitty),
            TerminalKind::WezTerm => Some(Self::WezTerm),
            TerminalKind::Alacritty => Some(Self::Alacritty),
            TerminalKind::Foot => Some(Self::Foot),
            TerminalKind::ITerm2 | TerminalKind::TerminalApp => None,
        }
    }

    const fn executable(self) -> &'static str {
        match self {
            Self::Ghostty => "ghostty",
            Self::Kitty => "kitty",
            Self::WezTerm => "wezterm",
            Self::Alacritty => "alacritty",
            Self::Foot => "foot",
        }
    }
}

#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MacOsTerminal {
    Ghostty,
    Kitty,
    WezTerm,
    Alacritty,
    ITerm2,
    TerminalApp,
}

#[cfg(any(target_os = "macos", test))]
impl MacOsTerminal {
    const fn from_kind(kind: TerminalKind) -> Option<Self> {
        match kind {
            TerminalKind::Ghostty => Some(Self::Ghostty),
            TerminalKind::Kitty => Some(Self::Kitty),
            TerminalKind::WezTerm => Some(Self::WezTerm),
            TerminalKind::Alacritty => Some(Self::Alacritty),
            TerminalKind::ITerm2 => Some(Self::ITerm2),
            TerminalKind::TerminalApp => Some(Self::TerminalApp),
            TerminalKind::Foot => None,
        }
    }

    const fn bundle_id(self) -> &'static str {
        match self {
            Self::Ghostty => "com.mitchellh.ghostty",
            Self::Kitty => "net.kovidgoyal.kitty",
            Self::WezTerm => "com.github.wez.wezterm",
            Self::Alacritty => "org.alacritty",
            Self::ITerm2 => "com.googlecode.iterm2",
            Self::TerminalApp => "com.apple.Terminal",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSpec {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(OsString, OsString)>,
    pub env_remove: Vec<OsString>,
    pub display_name: String,
}

#[must_use]
pub fn load_config() -> TrayConfig {
    let loaded = tray_config::load();
    for warning in &loaded.warnings {
        luned::log::say(&format!("tray config: {warning}"));
    }
    loaded.config
}

#[must_use]
pub fn find_on_path(program: &str) -> Option<PathBuf> {
    if program.is_empty() {
        return None;
    }
    let path = Path::new(program);
    if path.components().count() > 1 {
        return is_executable_file(path).then(|| path.to_path_buf());
    }
    let path_var = env::var_os("PATH")?;
    find_in_path_var(program, &path_var)
}

fn find_in_path_var(program: &str, path_var: &OsStr) -> Option<PathBuf> {
    assert!(!program.is_empty(), "program name must be non-empty");
    let mut scanned = 0_usize;
    for dir in env::split_paths(path_var).take(PATH_ENTRIES_MAX) {
        scanned += 1;
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(program);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    assert!(scanned <= PATH_ENTRIES_MAX);
    None
}

fn is_executable_file(path: &Path) -> bool {
    match fs::metadata(path) {
        Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

#[cfg(target_os = "macos")]
fn macos_app_roots() -> Vec<PathBuf> {
    let mut roots = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/Applications/Nix Apps"),
        PathBuf::from("/System/Applications/Utilities"),
    ];
    if let Some(home) = env::var_os("HOME").map(PathBuf::from)
        && home.is_absolute()
    {
        roots.push(home.join("Applications"));
        roots.push(home.join("Applications/Home Manager Apps"));
    }
    roots
}

#[cfg(target_os = "macos")]
fn is_installed_on_macos(kind: TerminalKind, app_roots: &[PathBuf]) -> bool {
    if let Some(bundle) = kind.macos_app_bundle()
        && app_roots.iter().any(|root| root.join(bundle).is_dir())
    {
        return true;
    }
    kind.linux_executable()
        .is_some_and(|exe| find_on_path(exe).is_some())
}

fn is_installed_on_platform(kind: TerminalKind, platform: Platform) -> bool {
    match platform {
        #[cfg(any(not(target_os = "macos"), test))]
        Platform::Linux => kind
            .linux_executable()
            .is_some_and(|exe| find_on_path(exe).is_some()),
        #[cfg(target_os = "macos")]
        Platform::MacOs => {
            let roots = macos_app_roots();
            is_installed_on_macos(kind, &roots)
        }
        #[cfg(all(not(target_os = "macos"), test))]
        Platform::MacOs => false,
    }
}

fn env_non_empty(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|value| !value.is_empty())
}

#[cfg(any(not(target_os = "macos"), test))]
fn explicit_linux_executable(raw: &str) -> Option<PathBuf> {
    let path = Path::new(raw);
    if path.components().count() > 1 {
        return Some(path.to_path_buf());
    }
    match raw.to_ascii_lowercase().as_str() {
        "footclient" | "wezterm-gui" => Some(PathBuf::from(raw)),
        _ => None,
    }
}

pub fn resolve_provider(
    platform: Platform,
    config: &TrayConfig,
    lune_terminal_env: Option<&str>,
    terminal_env: Option<&str>,
    probe: impl Fn(TerminalKind) -> bool,
) -> Result<TerminalProvider, String> {
    let explicit = non_empty_trimmed(config.terminal.as_deref())
        .or_else(|| non_empty_trimmed(lune_terminal_env))
        .or_else(|| non_empty_trimmed(terminal_env));

    if let Some(raw) = explicit {
        if let Some(kind) = TerminalKind::parse(raw) {
            match platform {
                #[cfg(any(not(target_os = "macos"), test))]
                Platform::Linux => {
                    if LinuxTerminal::from_kind(kind).is_none() {
                        return Err(format!(
                            "{} is only supported on macOS; set [tray].terminal in config.toml to a Linux terminal (ghostty, kitty, wezterm, alacritty, or foot)",
                            kind.name()
                        ));
                    }
                    return Ok(TerminalProvider::Builtin {
                        kind,
                        executable: explicit_linux_executable(raw),
                    });
                }
                #[cfg(any(target_os = "macos", test))]
                Platform::MacOs => {
                    if MacOsTerminal::from_kind(kind).is_none() {
                        return Err(format!(
                            "{} is only supported on Linux; set [tray].terminal in config.toml to a macOS terminal (ghostty, kitty, wezterm, alacritty, iterm2, or terminal)",
                            kind.name()
                        ));
                    }
                    return Ok(TerminalProvider::Builtin {
                        kind,
                        executable: None,
                    });
                }
            }
        }
        return Ok(TerminalProvider::Custom {
            program: PathBuf::from(raw),
        });
    }

    let order: &[TerminalKind] = match platform {
        #[cfg(any(not(target_os = "macos"), test))]
        Platform::Linux => &TerminalKind::LINUX_ORDER,
        #[cfg(any(target_os = "macos", test))]
        Platform::MacOs => &TerminalKind::MACOS_ORDER,
    };
    for &kind in order {
        if probe(kind) {
            return Ok(TerminalProvider::Builtin {
                kind,
                executable: None,
            });
        }
    }

    let tried: Vec<&str> = order.iter().map(|kind| kind.name()).collect();
    Err(format!(
        "no supported terminal found (tried {}); install one or set [tray].terminal in config.toml",
        tried.join(", ")
    ))
}

#[cfg(any(target_os = "macos", test))]
#[must_use]
pub fn resolve_macos_bundle_id_with(
    config: &TrayConfig,
    lune_terminal_env: Option<&str>,
    terminal_env: Option<&str>,
    probe: impl Fn(TerminalKind) -> bool,
) -> String {
    if let Some(bundle_id) = non_empty_trimmed(config.macos_bundle_id.as_deref()) {
        return bundle_id.to_owned();
    }
    if let Ok(TerminalProvider::Builtin { kind, .. }) = resolve_provider(
        Platform::MacOs,
        config,
        lune_terminal_env,
        terminal_env,
        probe,
    ) && let Some(bundle_id) = kind.macos_bundle_id()
    {
        return bundle_id.to_owned();
    }
    DEFAULT_MACOS_BUNDLE_ID.to_owned()
}

#[cfg(target_os = "macos")]
#[must_use]
pub fn macos_bundle_id() -> String {
    let config = load_config();
    let lune_terminal = env_non_empty("LUNE_TERMINAL");
    let terminal_env = env_non_empty("TERMINAL");
    let roots = macos_app_roots();
    resolve_macos_bundle_id_with(
        &config,
        lune_terminal.as_deref(),
        terminal_env.as_deref(),
        |kind| is_installed_on_macos(kind, &roots),
    )
}

pub fn build_launch_spec(
    platform: Platform,
    config: &TrayConfig,
    lune_terminal_env: Option<&str>,
    terminal_env: Option<&str>,
    lune_exe: &Path,
    shell: &OsStr,
    folder: Option<&Path>,
    probe: impl Fn(TerminalKind) -> bool,
) -> Result<LaunchSpec, String> {
    assert!(
        !lune_exe.as_os_str().is_empty(),
        "lune executable path must be non-empty"
    );
    assert!(!shell.is_empty(), "shell path must be non-empty");

    if let Some(hook) = non_empty_trimmed(config.launch_command.as_deref()) {
        let mut env_vars = vec![(OsString::from("LUNE_BIN"), lune_exe.as_os_str().to_owned())];
        let mut env_remove = Vec::new();
        if let Some(dir) = folder {
            env_vars.push((OsString::from("LUNE_DIR"), dir.as_os_str().to_owned()));
        } else {
            env_remove.push(OsString::from("LUNE_DIR"));
        }
        return Ok(LaunchSpec {
            program: shell.to_owned(),
            args: vec![OsString::from("-c"), OsString::from(hook)],
            cwd: folder.map(Path::to_path_buf),
            env: env_vars,
            env_remove,
            display_name: "tray.launch_command".to_owned(),
        });
    }

    let provider = resolve_provider(platform, config, lune_terminal_env, terminal_env, probe)?;
    let quoted_lune = format!("exec {}", shell_quote(&lune_exe.to_string_lossy()));

    match platform {
        #[cfg(any(not(target_os = "macos"), test))]
        Platform::Linux => Ok(build_linux_spec(&provider, shell, &quoted_lune, folder)),
        #[cfg(any(target_os = "macos", test))]
        Platform::MacOs => Ok(build_macos_spec(
            &provider,
            non_empty_trimmed(config.macos_bundle_id.as_deref()),
            shell,
            &quoted_lune,
            folder,
        )),
    }
}

pub fn launch_spec_for_current_env(
    lune_exe: &Path,
    shell: &OsStr,
    folder: Option<&Path>,
) -> Result<LaunchSpec, String> {
    let platform = Platform::current();
    let config = load_config();
    let lune_terminal = env_non_empty("LUNE_TERMINAL");
    let terminal_env = env_non_empty("TERMINAL");
    build_launch_spec(
        platform,
        &config,
        lune_terminal.as_deref(),
        terminal_env.as_deref(),
        lune_exe,
        shell,
        folder,
        |kind| is_installed_on_platform(kind, platform),
    )
}

fn working_directory_flag(dir: &Path) -> OsString {
    let mut flag = OsString::from("--working-directory=");
    flag.push(dir.as_os_str());
    flag
}

#[cfg(any(not(target_os = "macos"), test))]
fn build_linux_spec(
    provider: &TerminalProvider,
    shell: &OsStr,
    quoted_lune: &str,
    folder: Option<&Path>,
) -> LaunchSpec {
    assert!(!shell.is_empty(), "shell path must be non-empty");
    assert!(
        !quoted_lune.is_empty(),
        "quoted lune command must be non-empty"
    );
    let mut args: Vec<OsString> = Vec::new();
    let (program, cwd) = match provider {
        TerminalProvider::Builtin { kind, executable } => {
            let terminal = LinuxTerminal::from_kind(*kind)
                .expect("resolve_provider only returns Linux terminals on Linux");
            let program = executable.as_ref().map_or_else(
                || OsString::from(terminal.executable()),
                |path| path.as_os_str().to_owned(),
            );
            match terminal {
                LinuxTerminal::Ghostty => {
                    if let Some(dir) = folder {
                        args.push(working_directory_flag(dir));
                    }
                    args.push(OsString::from("-e"));
                    args.push(shell.to_owned());
                    args.push(OsString::from("-l"));
                    args.push(OsString::from("-c"));
                    args.push(OsString::from(quoted_lune));
                }
                LinuxTerminal::Kitty => {
                    if let Some(dir) = folder {
                        args.push(OsString::from("--directory"));
                        args.push(dir.as_os_str().to_owned());
                    }
                    args.push(shell.to_owned());
                    args.push(OsString::from("-l"));
                    args.push(OsString::from("-c"));
                    args.push(OsString::from(quoted_lune));
                }
                LinuxTerminal::WezTerm => {
                    args.push(OsString::from("start"));
                    if let Some(dir) = folder {
                        args.push(OsString::from("--cwd"));
                        args.push(dir.as_os_str().to_owned());
                    }
                    args.push(OsString::from("--"));
                    args.push(shell.to_owned());
                    args.push(OsString::from("-l"));
                    args.push(OsString::from("-c"));
                    args.push(OsString::from(quoted_lune));
                }
                LinuxTerminal::Alacritty => {
                    if let Some(dir) = folder {
                        args.push(OsString::from("--working-directory"));
                        args.push(dir.as_os_str().to_owned());
                    }
                    args.push(OsString::from("-e"));
                    args.push(shell.to_owned());
                    args.push(OsString::from("-l"));
                    args.push(OsString::from("-c"));
                    args.push(OsString::from(quoted_lune));
                }
                LinuxTerminal::Foot => {
                    if let Some(dir) = folder {
                        args.push(working_directory_flag(dir));
                    }
                    args.push(shell.to_owned());
                    args.push(OsString::from("-l"));
                    args.push(OsString::from("-c"));
                    args.push(OsString::from(quoted_lune));
                }
            }
            (program, None)
        }
        TerminalProvider::Custom { program } => {
            args.push(OsString::from("-e"));
            args.push(shell.to_owned());
            args.push(OsString::from("-l"));
            args.push(OsString::from("-c"));
            args.push(OsString::from(quoted_lune));
            (
                program.as_os_str().to_owned(),
                folder.map(Path::to_path_buf),
            )
        }
    };

    LaunchSpec {
        program,
        args,
        cwd,
        env: Vec::new(),
        env_remove: Vec::new(),
        display_name: provider.display_name(),
    }
}

#[cfg(any(target_os = "macos", test))]
fn build_macos_spec(
    provider: &TerminalProvider,
    bundle_override: Option<&str>,
    shell: &OsStr,
    quoted_lune: &str,
    folder: Option<&Path>,
) -> LaunchSpec {
    assert!(!shell.is_empty(), "shell path must be non-empty");
    assert!(
        !quoted_lune.is_empty(),
        "quoted lune command must be non-empty"
    );
    match provider {
        TerminalProvider::Builtin { kind, .. } => {
            let terminal = MacOsTerminal::from_kind(*kind)
                .expect("resolve_provider only returns macOS terminals on macOS");
            let bundle = bundle_override.unwrap_or_else(|| terminal.bundle_id());
            match terminal {
                MacOsTerminal::Ghostty => {
                    let mut args = vec![
                        OsString::from("-n"),
                        OsString::from("-b"),
                        OsString::from(bundle),
                        OsString::from("--args"),
                    ];
                    if let Some(dir) = folder {
                        args.push(working_directory_flag(dir));
                    }
                    args.push(OsString::from("-e"));
                    args.push(shell.to_owned());
                    args.push(OsString::from("-l"));
                    args.push(OsString::from("-c"));
                    args.push(OsString::from(quoted_lune));
                    LaunchSpec {
                        program: OsString::from("open"),
                        args,
                        cwd: None,
                        env: Vec::new(),
                        env_remove: Vec::new(),
                        display_name: provider.display_name(),
                    }
                }
                MacOsTerminal::Kitty => {
                    let mut args = vec![
                        OsString::from("-n"),
                        OsString::from("-b"),
                        OsString::from(bundle),
                        OsString::from("--args"),
                    ];
                    if let Some(dir) = folder {
                        args.push(OsString::from("--directory"));
                        args.push(dir.as_os_str().to_owned());
                    }
                    args.push(shell.to_owned());
                    args.push(OsString::from("-l"));
                    args.push(OsString::from("-c"));
                    args.push(OsString::from(quoted_lune));
                    LaunchSpec {
                        program: OsString::from("open"),
                        args,
                        cwd: None,
                        env: Vec::new(),
                        env_remove: Vec::new(),
                        display_name: provider.display_name(),
                    }
                }
                MacOsTerminal::WezTerm => {
                    let mut args = vec![
                        OsString::from("-n"),
                        OsString::from("-b"),
                        OsString::from(bundle),
                        OsString::from("--args"),
                        OsString::from("start"),
                    ];
                    if let Some(dir) = folder {
                        args.push(OsString::from("--cwd"));
                        args.push(dir.as_os_str().to_owned());
                    }
                    args.push(OsString::from("--"));
                    args.push(shell.to_owned());
                    args.push(OsString::from("-l"));
                    args.push(OsString::from("-c"));
                    args.push(OsString::from(quoted_lune));
                    LaunchSpec {
                        program: OsString::from("open"),
                        args,
                        cwd: None,
                        env: Vec::new(),
                        env_remove: Vec::new(),
                        display_name: provider.display_name(),
                    }
                }
                MacOsTerminal::Alacritty => {
                    let mut args = vec![
                        OsString::from("-n"),
                        OsString::from("-b"),
                        OsString::from(bundle),
                        OsString::from("--args"),
                    ];
                    if let Some(dir) = folder {
                        args.push(OsString::from("--working-directory"));
                        args.push(dir.as_os_str().to_owned());
                    }
                    args.push(OsString::from("-e"));
                    args.push(shell.to_owned());
                    args.push(OsString::from("-l"));
                    args.push(OsString::from("-c"));
                    args.push(OsString::from(quoted_lune));
                    LaunchSpec {
                        program: OsString::from("open"),
                        args,
                        cwd: None,
                        env: Vec::new(),
                        env_remove: Vec::new(),
                        display_name: provider.display_name(),
                    }
                }
                MacOsTerminal::ITerm2 => {
                    let command = iterm2_command(shell, quoted_lune, folder);
                    LaunchSpec {
                        program: OsString::from("osascript"),
                        args: vec![
                            OsString::from("-e"),
                            OsString::from("on run argv"),
                            OsString::from("-e"),
                            OsString::from(r#"tell application id "com.googlecode.iterm2""#),
                            OsString::from("-e"),
                            OsString::from("activate"),
                            OsString::from("-e"),
                            OsString::from(
                                "create window with default profile command (item 1 of argv)",
                            ),
                            OsString::from("-e"),
                            OsString::from("end tell"),
                            OsString::from("-e"),
                            OsString::from("end run"),
                            OsString::from("--"),
                            OsString::from(command),
                        ],
                        cwd: None,
                        env: Vec::new(),
                        env_remove: Vec::new(),
                        display_name: provider.display_name(),
                    }
                }
                MacOsTerminal::TerminalApp => {
                    let command = terminal_app_command(shell, quoted_lune, folder);
                    LaunchSpec {
                        program: OsString::from("osascript"),
                        args: vec![
                            OsString::from("-e"),
                            OsString::from("on run argv"),
                            OsString::from("-e"),
                            OsString::from(r#"tell application id "com.apple.Terminal""#),
                            OsString::from("-e"),
                            OsString::from("activate"),
                            OsString::from("-e"),
                            OsString::from("do script (item 1 of argv)"),
                            OsString::from("-e"),
                            OsString::from("end tell"),
                            OsString::from("-e"),
                            OsString::from("end run"),
                            OsString::from("--"),
                            OsString::from(command),
                        ],
                        cwd: None,
                        env: Vec::new(),
                        env_remove: Vec::new(),
                        display_name: provider.display_name(),
                    }
                }
            }
        }
        TerminalProvider::Custom { program } => {
            if let Some(bundle) = bundle_override {
                LaunchSpec {
                    program: OsString::from("open"),
                    args: vec![
                        OsString::from("-n"),
                        OsString::from("-b"),
                        OsString::from(bundle),
                        OsString::from("--args"),
                        OsString::from("-e"),
                        shell.to_owned(),
                        OsString::from("-l"),
                        OsString::from("-c"),
                        OsString::from(quoted_lune),
                    ],
                    cwd: None,
                    env: Vec::new(),
                    env_remove: Vec::new(),
                    display_name: provider.display_name(),
                }
            } else {
                LaunchSpec {
                    program: program.as_os_str().to_owned(),
                    args: vec![
                        OsString::from("-e"),
                        shell.to_owned(),
                        OsString::from("-l"),
                        OsString::from("-c"),
                        OsString::from(quoted_lune),
                    ],
                    cwd: folder.map(Path::to_path_buf),
                    env: Vec::new(),
                    env_remove: Vec::new(),
                    display_name: provider.display_name(),
                }
            }
        }
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

#[cfg(any(target_os = "macos", test))]
fn posix_shell_script(shell: &OsStr, quoted_lune: &str, folder: Option<&Path>) -> String {
    let run_shell = format!(
        "exec {} -l -c {}",
        shell_quote(&shell.to_string_lossy()),
        shell_quote(quoted_lune)
    );
    match folder {
        Some(dir) => format!("cd {} && {run_shell}", shell_quote(&dir.to_string_lossy())),
        None => run_shell,
    }
}

#[cfg(any(target_os = "macos", test))]
fn iterm2_command(shell: &OsStr, quoted_lune: &str, folder: Option<&Path>) -> String {
    format!(
        "/bin/sh -c {}",
        shell_quote(&posix_shell_script(shell, quoted_lune, folder))
    )
}

#[cfg(any(target_os = "macos", test))]
fn terminal_app_command(shell: &OsStr, quoted_lune: &str, folder: Option<&Path>) -> String {
    format!("exec {}", iterm2_command(shell, quoted_lune, folder))
}

#[cfg(test)]
mod tests {
    use lune_protocol::said::Said;

    use super::*;

    fn said(text: &str) -> Said {
        Said::new(text.to_owned()).expect("non-empty test setting")
    }

    fn builtin(kind: TerminalKind) -> TerminalProvider {
        TerminalProvider::Builtin {
            kind,
            executable: None,
        }
    }

    fn args_str(spec: &LaunchSpec) -> Vec<String> {
        spec.args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn provider_resolution_prefers_config_then_env_then_autodetect_with_ghostty_first() {
        let mut config = TrayConfig::default();

        let picked = resolve_provider(Platform::Linux, &config, None, None, |kind| {
            matches!(kind, TerminalKind::Ghostty | TerminalKind::Kitty)
        })
        .expect("ghostty detected");
        assert_eq!(picked, builtin(TerminalKind::Ghostty));

        let picked = resolve_provider(Platform::Linux, &config, None, None, |kind| {
            matches!(kind, TerminalKind::WezTerm | TerminalKind::Alacritty)
        })
        .expect("wezterm detected");
        assert_eq!(picked, builtin(TerminalKind::WezTerm));

        let picked = resolve_provider(Platform::Linux, &config, None, Some("foot"), |_| true)
            .expect("TERMINAL env");
        assert_eq!(picked, builtin(TerminalKind::Foot));

        let picked = resolve_provider(Platform::Linux, &config, Some("   "), Some("foot"), |_| {
            true
        })
        .expect("blank LUNE_TERMINAL falls through to TERMINAL");
        assert_eq!(picked, builtin(TerminalKind::Foot));

        let picked = resolve_provider(
            Platform::Linux,
            &config,
            Some("alacritty"),
            Some("foot"),
            |_| true,
        )
        .expect("LUNE_TERMINAL env");
        assert_eq!(picked, builtin(TerminalKind::Alacritty));

        config.terminal = Some(said("kitty"));
        let picked = resolve_provider(
            Platform::Linux,
            &config,
            Some("alacritty"),
            Some("foot"),
            |_| true,
        )
        .expect("config terminal");
        assert_eq!(picked, builtin(TerminalKind::Kitty));
    }

    #[test]
    fn provider_resolution_preserves_explicit_linux_path_and_aliases() {
        let lune = Path::new("/usr/bin/lune");
        let shell = OsStr::new("/bin/zsh");
        let dir = Path::new("/tmp/work");

        for (configured, expected_prog, expected_flag) in [
            (
                "/nix/store/abc-kitty/bin/kitty",
                "/nix/store/abc-kitty/bin/kitty",
                "--directory",
            ),
            ("footclient", "footclient", "--working-directory=/tmp/work"),
            ("wezterm-gui", "wezterm-gui", "--cwd"),
        ] {
            let config = TrayConfig {
                terminal: Some(said(configured)),
                ..TrayConfig::default()
            };
            let spec = build_launch_spec(
                Platform::Linux,
                &config,
                None,
                None,
                lune,
                shell,
                Some(dir),
                |_| false,
            )
            .expect("explicit linux path or alias");
            assert_eq!(spec.program, OsStr::new(expected_prog));
            let args = args_str(&spec);
            assert!(
                args.iter().any(|arg| arg == expected_flag),
                "{configured}: {args:?}"
            );
        }
    }

    #[test]
    fn provider_resolution_errors_with_recovery_hint_when_none_found() {
        let err = resolve_provider(Platform::Linux, &TrayConfig::default(), None, None, |_| {
            false
        })
        .expect_err("no terminal installed");
        assert!(err.contains("ghostty"), "{err}");
        assert!(err.contains("[tray].terminal"), "{err}");

        let mac_on_linux = resolve_provider(
            Platform::Linux,
            &TrayConfig {
                terminal: Some(said("iterm2")),
                ..TrayConfig::default()
            },
            None,
            None,
            |_| true,
        )
        .expect_err("iTerm2 rejected on Linux");
        assert!(mac_on_linux.contains("macOS"), "{mac_on_linux}");
    }

    #[test]
    fn linux_launch_specs_cover_all_five_linux_terminals() {
        let lune = Path::new("/usr/bin/lune");
        let shell = OsStr::new("/bin/zsh");
        let dir = Path::new("/tmp/work");

        for (name, expected_prog, expected_cwd_flag) in [
            ("ghostty", "ghostty", "--working-directory=/tmp/work"),
            ("kitty", "kitty", "--directory"),
            ("wezterm", "wezterm", "--cwd"),
            ("alacritty", "alacritty", "--working-directory"),
            ("foot", "foot", "--working-directory=/tmp/work"),
        ] {
            let config = TrayConfig {
                terminal: Some(said(name)),
                ..TrayConfig::default()
            };
            let spec = build_launch_spec(
                Platform::Linux,
                &config,
                None,
                None,
                lune,
                shell,
                Some(dir),
                |_| true,
            )
            .expect("linux spec");
            assert_eq!(spec.program, OsStr::new(expected_prog));
            let args = args_str(&spec);
            assert!(
                args.iter().any(|arg| arg == expected_cwd_flag),
                "{name}: {args:?}"
            );
            assert!(
                args.iter().any(|arg| arg == "exec '/usr/bin/lune'"),
                "{name}: {args:?}"
            );
        }
    }

    #[test]
    fn macos_launch_specs_cover_all_six_macos_terminals_and_bundle_override() {
        let lune = Path::new("/opt/bin/lune");
        let shell = OsStr::new("/bin/zsh");
        let dir = Path::new("/Users/me/work");

        for (name, bundle) in [
            ("ghostty", "com.mitchellh.ghostty"),
            ("kitty", "net.kovidgoyal.kitty"),
            ("wezterm", "com.github.wez.wezterm"),
            ("alacritty", "org.alacritty"),
        ] {
            let config = TrayConfig {
                terminal: Some(said(name)),
                ..TrayConfig::default()
            };
            let spec = build_launch_spec(
                Platform::MacOs,
                &config,
                None,
                None,
                lune,
                shell,
                Some(dir),
                |_| true,
            )
            .expect("macos open spec");
            assert_eq!(spec.program, OsStr::new("open"));
            let args = args_str(&spec);
            assert_eq!(&args[..4], ["-n", "-b", bundle, "--args"]);
        }

        for (name, expected_prefix) in [("iterm2", "/bin/sh -c "), ("terminal", "exec /bin/sh -c ")]
        {
            let config = TrayConfig {
                terminal: Some(said(name)),
                ..TrayConfig::default()
            };
            let spec = build_launch_spec(
                Platform::MacOs,
                &config,
                None,
                None,
                lune,
                shell,
                Some(dir),
                |_| true,
            )
            .expect("macos osascript spec");
            assert_eq!(spec.program, OsStr::new("osascript"));
            let args = args_str(&spec);
            assert_eq!(args[args.len() - 2], "--");
            let command = args.last().expect("argv command");
            assert!(command.starts_with(expected_prefix), "{name}: {command}");
            assert!(command.contains("/opt/bin/lune"), "{name}: {command}");
        }

        let bundle = resolve_macos_bundle_id_with(
            &TrayConfig {
                macos_bundle_id: Some(said("com.custom.term")),
                ..TrayConfig::default()
            },
            None,
            None,
            |_| true,
        );
        assert_eq!(bundle, "com.custom.term");

        let auto_bundle =
            resolve_macos_bundle_id_with(&TrayConfig::default(), None, None, |kind| {
                kind == TerminalKind::ITerm2
            });
        assert_eq!(auto_bundle, "com.googlecode.iterm2");
    }

    #[test]
    fn explicit_launch_command_hook_sets_lune_env_and_cwd() {
        let config = TrayConfig {
            launch_command: Some(said("my-term \"$LUNE_BIN\"")),
            ..TrayConfig::default()
        };
        let spec = build_launch_spec(
            Platform::Linux,
            &config,
            None,
            None,
            Path::new("/usr/bin/lune"),
            OsStr::new("/bin/sh"),
            Some(Path::new("/tmp/proj")),
            |_| false,
        )
        .expect("hook spec");
        assert_eq!(spec.program, OsStr::new("/bin/sh"));
        assert_eq!(args_str(&spec), ["-c", "my-term \"$LUNE_BIN\""]);
        assert_eq!(spec.cwd.as_deref(), Some(Path::new("/tmp/proj")));
        assert!(
            spec.env
                .contains(&(OsString::from("LUNE_BIN"), OsString::from("/usr/bin/lune")))
        );
        assert!(
            spec.env
                .contains(&(OsString::from("LUNE_DIR"), OsString::from("/tmp/proj")))
        );
        assert_eq!(spec.env_remove, Vec::<OsString>::new());

        let no_dir = build_launch_spec(
            Platform::Linux,
            &config,
            None,
            None,
            Path::new("/usr/bin/lune"),
            OsStr::new("/bin/sh"),
            None,
            |_| false,
        )
        .expect("hook spec without dir");
        assert_eq!(no_dir.env_remove, [OsString::from("LUNE_DIR")]);
    }
}

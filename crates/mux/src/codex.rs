use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};

use lune_domain::agent::codex::{Invocation, invocation, trust_arg};
use lune_domain::projects::Dir;
use lune_protocol::program_resume::{ARGV_BYTES_MAX, ARGV_ELEMENTS_MAX};
use rustix::fs::{Mode, OFlags};

const CONFIG_BYTES_MAX: u64 = 1024 * 1024;

fn read_optional(path: &Path, limit: u64) -> io::Result<Option<String>> {
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = match rustix::fs::open(path, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let file = File::from(fd);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut text = String::new();
    let bytes = file.take(limit + 1).read_to_string(&mut text)?;
    if bytes as u64 > limit {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(Some(text))
}

fn settings(path: &Path) -> Option<toml::Table> {
    match read_optional(path, CONFIG_BYTES_MAX).ok()? {
        Some(text) => text.parse().ok(),
        None => Some(toml::Table::new()),
    }
}

fn main_checkout(checkout: &Path) -> Option<[PathBuf; 2]> {
    let pointer = read_optional(&checkout.join(".git"), 64 * 1024).ok()??;
    let gitdir = checkout.join(pointer.trim().strip_prefix("gitdir:")?.trim());
    let canonical = gitdir.canonicalize().ok()?;
    let worktrees = canonical.parent()?;
    if !worktrees.ends_with("worktrees") {
        return None;
    }
    let main = worktrees.parent()?.parent()?;
    Some([
        main.to_owned(),
        gitdir.ancestors().nth(3).unwrap_or(main).to_owned(),
    ])
}

fn has_project_decision(
    path: &Path,
    directories: [&Path; 2],
    checkout: Option<&Path>,
    main: Option<&[PathBuf; 2]>,
) -> Option<bool> {
    let config = settings(path)?;
    let Some(projects) = config.get("projects") else {
        return Some(false);
    };
    let projects = projects.as_table()?;
    for (key, entry) in projects {
        let path = Path::new(key);
        if let Some(level) = entry.get("trust_level")
            && (directories.contains(&path)
                || checkout == Some(path)
                || main.is_some_and(|roots| roots.iter().any(|root| root == path))
                || level.as_str() == Some("untrusted")
                    && directories.iter().any(|dir| dir.starts_with(path)))
        {
            return Some(true);
        }
    }
    Some(false)
}

pub(super) fn worktree_arg(
    worktree: Option<&Dir>,
    launch_dir: &Path,
    program: &str,
    args: &[String],
    env: impl Fn(&str) -> Option<OsString>,
) -> Option<String> {
    let root = worktree?;
    if !Path::new(program).ends_with("codex") || args.len() > ARGV_ELEMENTS_MAX - 2 {
        return None;
    }
    let Invocation::Local(local) = invocation(args) else {
        return None;
    };
    if env("CODEX_EXEC_SERVER_URL").is_some()
        || env("CODEX_EXEC_SERVER_NOISE_REGISTRY_URL").is_some()
    {
        return None;
    }
    let logical = launch_dir.join(local.cd.unwrap_or("."));
    if logical
        .components()
        .any(|part| part == Component::ParentDir)
        && logical.ancestors().any(Path::is_symlink)
    {
        return None;
    }
    if !launch_dir.canonicalize().ok()?.starts_with(root.as_path()) {
        return None;
    }
    let home = match env("CODEX_HOME").filter(|value| !value.is_empty()) {
        Some(home) => launch_dir.join(home.to_str()?),
        None => PathBuf::from(env("HOME")?).join(".codex"),
    };
    if !home.is_absolute() {
        return None;
    }
    let environments = settings(&home.join("environments.toml"))?;
    if let Some(include) = environments.get("include_local")
        && !include.as_bool()?
    {
        return None;
    }
    if let Some(default) = environments.get("default")
        && default.as_str()?.trim() != "local"
    {
        return None;
    }
    let directory = logical.canonicalize().ok()?;
    if !directory.starts_with(root.as_path()) || !directory.is_dir() {
        return None;
    }
    let cwd = Dir::parse(directory.to_str()?).ok()?;
    let checkout = directory.ancestors().find(|dir| {
        let dot_git = dir.join(".git");
        dot_git.is_file() || dot_git.join("HEAD").is_file()
    });
    let main = checkout.and_then(main_checkout);
    let decided =
        |path: &Path| has_project_decision(path, [&directory, &logical], checkout, main.as_ref());
    if decided(Path::new("/etc/codex/config.toml"))?
        || decided(Path::new("/etc/codex/managed_config.toml"))?
        || decided(&home.join("config.toml"))?
    {
        return None;
    }
    if let Some(profile) = local.profile
        && decided(&home.join(format!("{profile}.config.toml")))?
    {
        return None;
    }
    let arg = trust_arg(&cwd);
    let bytes =
        args.iter().map(|value| value.len() + 1).sum::<usize>() + program.len() + arg.len() + 2;
    (bytes <= ARGV_BYTES_MAX).then_some(arg)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};

    use lune_domain::agent::codex::is_worktree_trust_arg;

    use super::*;

    #[test]
    fn only_local_interactive_launches_get_one_canonical_project_key() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().canonicalize().unwrap();
        let checkout = home.join("checkout");
        let sub = r#"lib.v2 = "code" \ files"#;
        fs::create_dir_all(checkout.join(sub)).unwrap();
        symlink(&home, checkout.join("outside")).unwrap();
        let root = Dir::parse(checkout.to_str().unwrap()).unwrap();
        let run = |root: Option<&Dir>, cwd: &Path, args: &[&str]| {
            let args = args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
            worktree_arg(root, cwd, "codex", &args, |key| {
                (key == "CODEX_HOME").then(|| home.clone().into_os_string())
            })
        };
        for (args, path) in [
            (vec!["--", "--remote"], checkout.clone()),
            (vec!["-i", "one", "exec", "--", "review"], checkout.clone()),
            (vec!["resume", "exec", "--cd", sub], checkout.join(sub)),
        ] {
            let arg = run(Some(&root), &checkout, &args).unwrap();
            assert!(is_worktree_trust_arg(&arg));
            let table: toml::Table = arg.strip_prefix("-c=").unwrap().parse().unwrap();
            let projects = table["projects"].as_table().unwrap();
            assert_eq!(projects.len(), 1);
            assert_eq!(
                projects[path.to_str().unwrap()]["trust_level"].as_str(),
                Some("trusted")
            );
        }
        for args in [
            &["exec", "--json"][..],
            &["prompt", "exec"],
            &["git-credential", "get"],
            &["-i", "one", "two", "-m", "o3", "exec"],
            &["--image=one", "exec"],
            &["agents"],
            &["--remote=unix:///tmp/unused"],
            &["--worktree"],
            &["fork", "--cloud"],
            &["-C", ".."],
            &["--cd=outside"],
            &["--profile=../ignored"],
            &["--config", "projects={}"],
        ] {
            assert_eq!(run(Some(&root), &checkout, args), None, "{args:?}");
        }
        assert_eq!(run(None, &checkout, &[]), None);
        assert_eq!(run(Some(&root), &home, &[]), None);
        let args = ["--".to_owned(), "p".repeat(ARGV_BYTES_MAX)];
        assert!(
            worktree_arg(Some(&root), &checkout, "codex", &args, |name| {
                (name == "HOME").then(|| home.clone().into_os_string())
            })
            .is_none()
        );
    }

    #[test]
    fn saved_folder_decisions_profiles_and_remote_executors_keep_control() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().canonicalize().unwrap();
        let checkout = home.join("worktree");
        fs::create_dir(&checkout).unwrap();
        let root = Dir::parse(checkout.to_str().unwrap()).unwrap();
        let run = |args: &[String], remote: bool| {
            worktree_arg(Some(&root), &checkout, "codex", args, |name| match name {
                "CODEX_HOME" => Some(home.clone().into_os_string()),
                "CODEX_EXEC_SERVER_URL" if remote => Some("ws://unused".into()),
                _ => None,
            })
        };
        let file = home.join("read-only");
        let config = home.join("config.toml");
        symlink(&file, &config).unwrap();
        fs::write(
            &file,
            "[projects.'/unrelated']\ntrust_level = 'untrusted'\n",
        )
        .unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o444)).unwrap();
        let link = fs::symlink_metadata(&config).unwrap();
        assert_eq!(run(&[], false), Some(trust_arg(&root)));
        assert_eq!(run(&[], true), None);
        assert_eq!(link.ino(), fs::symlink_metadata(&config).unwrap().ino());
        assert_eq!(fs::read_link(&config).unwrap(), file);
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "[projects.'/unrelated']\ntrust_level = 'untrusted'\n"
        );

        let decision = format!(
            "[projects.'{}']\ntrust_level = 'untrusted'\n",
            root.as_str()
        );
        fs::write(home.join("work.config.toml"), &decision).unwrap();
        assert_eq!(run(&["-pwork".to_owned()], false), None);
        let environments = home.join("environments.toml");
        fs::write(&environments, "default = 'remote'").unwrap();
        assert_eq!(run(&[], false), None);
        fs::write(&environments, "include_local = false").unwrap();
        assert_eq!(run(&[], false), None);
        fs::write(&environments, "default = 'local'").unwrap();
        assert_eq!(run(&[], false), Some(trust_arg(&root)));

        fs::remove_file(&config).unwrap();
        let alias = checkout.join("alias");
        symlink(&checkout, &alias).unwrap();
        fs::create_dir(checkout.join("nested")).unwrap();
        fs::write(
            &config,
            decision.replace(root.as_str(), alias.to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(run(&["--cd=alias".to_owned()], false), None);
        assert_eq!(run(&["--cd=nested/../alias".to_owned()], false), None);
        let main = home.join("main");
        let linked = home.join("linked");
        fs::create_dir_all(main.join(".git/worktrees/review")).unwrap();
        symlink(&main, &linked).unwrap();
        fs::write(
            checkout.join(".git"),
            format!("gitdir: {}/.git/worktrees/review\n", linked.display()),
        )
        .unwrap();
        for root_key in [main, linked] {
            fs::write(
                &config,
                decision.replace(root.as_str(), root_key.to_str().unwrap()),
            )
            .unwrap();
            assert_eq!(run(&[], false), None);
        }
        for text in [
            decision.clone(),
            decision.replace("untrusted", "trusted"),
            "[".to_owned(),
        ] {
            fs::write(&config, text).unwrap();
            assert_eq!(run(&[], false), None);
        }
    }
}

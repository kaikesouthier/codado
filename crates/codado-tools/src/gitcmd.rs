//! The one hardened git invocation, shared by the daemon (session context, workspace info) and
//! the `git` tool.
//!
//! A repository can name programs in its own configuration (`core.fsmonitor`, a pager, hooks, a
//! signature program, an external diff, textconv and content filters), and both callers run git
//! in folders that may come from an untrusted source, before or without any permission prompt. So
//! git starts with an empty environment (no provider keys; only what it needs to find itself and
//! the user's own configuration), without the system configuration, never takes repository locks,
//! and every setting that could run a program is overridden on the command line (`-c` outranks
//! every configuration file, the repository's too, and reaches child git processes through
//! `GIT_CONFIG_PARAMETERS`).
//!
//! Content filters (`filter.<driver>.clean`, chosen by `.gitattributes`) cannot be switched off
//! that way: any command that reads the working tree (`status`, `diff` against it) may run them.
//! Those commands run only in folders the user listed under `[git] trusted_dirs` (see
//! [`is_trusted`]), and only on a repository found inside that folder (see [`confine`]).

use codado_core::config::GitConfig;
use std::path::{Path, PathBuf};

/// The hardened `git -C <dir>` command: empty environment plus [`crate::childenv::essential_env`],
/// no system configuration, no optional locks, and every program-running setting overridden.
/// stdin is closed, stdout piped, stderr discarded (callers that report errors pipe it), the
/// process dies with the handle (`kill_on_drop`) and never opens a console window on Windows.
pub fn command(dir: &Path) -> tokio::process::Command {
    let null_device = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut cmd = tokio::process::Command::new("git");
    cmd.env_clear();
    for (k, v) in crate::childenv::essential_env() {
        cmd.env(k, v);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        // Never take index.lock: the user may be running git in this repository right now.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_PAGER", "cat")
        .env("GCM_INTERACTIVE", "never");
    cmd.arg("--no-optional-locks").arg("-C").arg(dir);
    for setting in [
        "core.fsmonitor=false".to_owned(),
        "core.untrackedCache=false".to_owned(),
        "core.pager=cat".to_owned(),
        "core.editor=true".to_owned(),
        "core.askPass=".to_owned(),
        "core.sshCommand=false".to_owned(),
        format!("core.hooksPath={null_device}"),
        // Non-ASCII paths as they are, not as octal escapes.
        "core.quotepath=off".to_owned(),
        "color.ui=never".to_owned(),
        // One entry per line (`branch` output is counted by lines).
        "column.ui=never".to_owned(),
        "diff.external=".to_owned(),
        "log.showSignature=false".to_owned(),
        "credential.helper=".to_owned(),
        "safe.bareRepository=explicit".to_owned(),
        // Never sign: a commit or merge would run the signature program the configuration names.
        "commit.gpgSign=false".to_owned(),
        "tag.gpgSign=false".to_owned(),
        "gpg.program=false".to_owned(),
        "gpg.ssh.program=false".to_owned(),
        "gpg.x509.program=false".to_owned(),
        "gpg.ssh.defaultKeyCommand=false".to_owned(),
    ] {
        cmd.arg("-c").arg(setting);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd
}

/// Whether commands that read the working tree (`status`, `diff`) may run in `dir`: only in
/// folders the user listed under `[git] trusted_dirs` (and below them). Relative and blank entries
/// are ignored. Both sides are compared after following symlinks.
pub fn is_trusted(dir: &Path, config: &GitConfig) -> bool {
    trusted_root(dir, config).is_some()
}

/// The `[git] trusted_dirs` entry that makes `dir` trusted (the outermost one when several do),
/// resolved through symlinks; `None` when `dir` is not trusted (see [`is_trusted`]).
pub fn trusted_root(dir: &Path, config: &GitConfig) -> Option<PathBuf> {
    if crate::is_network_path(dir) {
        return None;
    }
    let real = crate::real_path(dir);
    config
        .trusted_dirs
        .iter()
        .filter(|t| !t.trim().is_empty())
        .map(|t| crate::resolve_path_as(Path::new(""), t, false))
        .filter(|t| t.is_absolute() && !crate::is_network_path(t) && crate::is_within(&real, t))
        .map(|t| crate::real_path(&t))
        .min_by_key(|t| t.components().count())
}

/// The folder `status` and `diff` may use in `Auto` without a `trusted_dirs` entry: the repository
/// `dir` lies in (in `Auto` the shell runs the same commands, and the repository's builds, unasked;
/// read-only agents of such a session get it too).
/// `None` for the home folder, anything above it, and network paths.
pub fn auto_root(dir: &Path) -> Option<PathBuf> {
    if crate::is_network_path(dir) {
        return None;
    }
    let real = crate::real_path(dir);
    // A mapped drive or a link to a share.
    if crate::is_network_path(&real) {
        return None;
    }
    let project = |d: &&Path| !is_home_or_above(d);
    let top = real.ancestors().take_while(project).find(|d| d.join(".git").exists());
    top.or_else(|| Some(real.as_path()).filter(project)).map(Path::to_path_buf)
}

/// Keeps git's repository discovery inside the trusted folder `root` (see [`trusted_root`]): trust
/// is judged on the folder git starts in, but git looks for the repository upward, and a
/// repository above `root` (with its own configuration and filters) was never vouched for.
/// `GIT_CEILING_DIRECTORIES` names `root`'s parent, so git does not search there or above.
pub fn confine(cmd: &mut tokio::process::Command, root: &Path) {
    let Some(parent) = root.parent().filter(|p| !p.as_os_str().is_empty()) else { return };
    ceiling(cmd, parent);
}

/// Keeps git's repository discovery below the home folder: a repository there or above it (a
/// dotfiles repository in the home folder) is never taken for the repository of a folder inside
/// it. A command started in the home folder itself still finds a repository there: callers that
/// must not use one check the top level with [`is_home_or_above`].
pub fn below_home(cmd: &mut tokio::process::Command) {
    if let Some(home) = crate::access::home_dir().filter(|h| h.is_absolute()) {
        ceiling(cmd, &home);
    }
}

/// `GIT_CEILING_DIRECTORIES=<dir>`: git does not search `dir` or above for a repository (it still
/// looks in the folder it starts in).
fn ceiling(cmd: &mut tokio::process::Command, dir: &Path) {
    let ceiling = dir.to_string_lossy();
    // Git compares its own forward-slash form on Windows.
    let ceiling = if cfg!(windows) { ceiling.replace('\\', "/") } else { ceiling.into_owned() };
    cmd.env("GIT_CEILING_DIRECTORIES", ceiling);
}

/// Whether `dir` is the home folder, a folder above it, or the root of a file system (a drive, a
/// share): never one project. Neither a repository top an agent's worktree is cut from nor a folder
/// whose language servers may run (they would run the code of every project below it). Symlinks
/// are followed on both sides.
pub fn is_home_or_above(dir: &Path) -> bool {
    let real = crate::real_path(dir);
    if real.parent().is_none() {
        return true;
    }
    crate::access::home_dir().is_some_and(|home| crate::is_within(&crate::real_path(&home), &real))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_runs_with_an_empty_environment_and_program_running_settings_overridden() {
        let cmd = command(Path::new("repo dir"));
        let std_cmd = cmd.as_std();
        let args: Vec<String> = std_cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let has = |setting: &str| args.windows(2).any(|w| w[0] == "-c" && w[1] == setting);
        for setting in [
            "core.fsmonitor=false",
            "core.pager=cat",
            "diff.external=",
            "log.showSignature=false",
            "core.untrackedCache=false",
            "core.quotepath=off",
            "credential.helper=",
            "column.ui=never",
            "commit.gpgSign=false",
            "tag.gpgSign=false",
            "gpg.program=false",
            "gpg.ssh.program=false",
            "gpg.x509.program=false",
        ] {
            assert!(has(setting), "missing -c {setting}: {args:?}");
        }
        assert!(args.iter().any(|a| a.starts_with("core.hooksPath=")), "{args:?}");
        assert!(args.contains(&"--no-optional-locks".to_owned()));
        assert!(!args.iter().any(|a| a.contains("safe.directory")), "never widen safe.directory: {args:?}");
        let envs: Vec<(String, Option<String>)> = std_cmd
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
            .collect();
        let get = |k: &str| envs.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).and_then(|(_, v)| v.clone());
        assert_eq!(get("GIT_TERMINAL_PROMPT").as_deref(), Some("0"));
        assert_eq!(get("GIT_OPTIONAL_LOCKS").as_deref(), Some("0"));
        assert_eq!(get("GIT_CONFIG_NOSYSTEM").as_deref(), Some("1"));
        assert!(envs.iter().all(|(n, _)| !crate::childenv::looks_like_secret(n)), "{envs:?}");
    }

    #[test]
    fn trust_comes_from_the_configuration_only() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("a").join("b");
        std::fs::create_dir_all(&sub).unwrap();
        let config = |dirs: Vec<String>| GitConfig { trusted_dirs: dirs };
        assert!(!is_trusted(&sub, &GitConfig::default()), "untrusted by default");
        assert!(is_trusted(&sub, &config(vec![dir.path().to_string_lossy().into_owned()])), "below a trusted directory");
        assert!(is_trusted(&sub, &config(vec![sub.to_string_lossy().into_owned()])));
        assert!(!is_trusted(dir.path(), &config(vec![sub.to_string_lossy().into_owned()])), "a parent is not trusted");
        assert!(!is_trusted(&sub, &config(vec!["relative/dir".into(), "  ".into()])));
        #[cfg(windows)]
        assert!(!is_trusted(Path::new(r"\\server\share\repo"), &config(vec![r"\\server\share".into()])));
        // The outermost matching entry is the boundary git's repository search stops at.
        let both = config(vec![sub.to_string_lossy().into_owned(), dir.path().join("a").to_string_lossy().into_owned()]);
        assert_eq!(trusted_root(&sub, &both), Some(crate::real_path(&dir.path().join("a"))));
        let mut cmd = command(&sub);
        confine(&mut cmd, &crate::real_path(&dir.path().join("a")));
        let ceiling = cmd.as_std().get_envs().find(|(k, _)| *k == "GIT_CEILING_DIRECTORIES").and_then(|(_, v)| v);
        let expected = crate::real_path(dir.path()).to_string_lossy().replace('\\', if cfg!(windows) { "/" } else { "\\" });
        assert_eq!(ceiling.map(|v| v.to_string_lossy().into_owned()), Some(expected));
    }

    #[test]
    fn the_home_folder_its_ancestors_and_roots_are_never_one_project() {
        let root = if cfg!(windows) { Path::new(r"C:\") } else { Path::new("/") };
        assert!(is_home_or_above(root));
        #[cfg(windows)]
        assert!(is_home_or_above(Path::new(r"\\server\share")));
        if let Some(home) = crate::access::home_dir() {
            assert!(is_home_or_above(&home));
            assert!(is_home_or_above(home.parent().unwrap_or(&home)));
            assert!(!is_home_or_above(&home.join("projects").join("app")));
            let mut cmd = command(&home);
            below_home(&mut cmd);
            let ceiling = cmd.as_std().get_envs().find(|(k, _)| *k == "GIT_CEILING_DIRECTORIES").and_then(|(_, v)| v);
            assert!(ceiling.is_some());
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_home_or_above(dir.path()));
    }
}

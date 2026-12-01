//! `get_workspace_info`: branch, uncommitted changes, upstream distance and remote host of a
//! directory, read with the hardened git invocation of `prompt::git_command` (empty environment,
//! no system configuration, no optional locks, every program-running setting overridden). `git
//! status` runs content filters a repository can name, so the number of changed files is counted
//! only in folders listed under `[git] trusted_dirs`, like the session context.

use crate::prompt;
use codado_core::config::GitConfig;
use codado_core::protocol::WorkspaceInfo;
use std::path::Path;

pub(crate) async fn workspace_info(cwd: &str, git: &GitConfig) -> WorkspaceInfo {
    let dir = Path::new(cwd);
    let mut info = WorkspaceInfo {
        cwd: cwd.to_owned(),
        is_git: false,
        branch: None,
        dirty_count: 0,
        ahead: 0,
        behind: 0,
        remote_host: None,
        dirty_known: false,
        upstream: None,
    };
    let inside = prompt::git_output(dir, &["rev-parse", "--is-inside-work-tree"]).await;
    if inside.as_deref().map(str::trim) != Some("true") {
        return info;
    }
    info.is_git = true;
    info.branch = prompt::git_branch(dir).await.filter(|b| !b.starts_with('('));
    if let Some(status) =
        prompt::git_trusted_output(dir, git, &["status", "--porcelain=v1", "--untracked-files=normal", "--ignore-submodules=all"]).await
    {
        info.dirty_count = u32::try_from(status.lines().filter(|l| !l.trim().is_empty()).count()).unwrap_or(u32::MAX);
        info.dirty_known = true;
    }
    let upstream = prompt::git_output(dir, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"])
        .await
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if let Some(up) = &upstream
        && let Some(counts) = prompt::git_output(dir, &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"]).await
    {
        let mut parts = counts.split_whitespace().map(|n| n.parse::<u32>().unwrap_or(0));
        info.ahead = parts.next().unwrap_or(0);
        info.behind = parts.next().unwrap_or(0);
        info.upstream = Some(up.clone());
    }
    let remote = match &info.branch {
        Some(b) => prompt::git_output(dir, &["config", "--get", &format!("branch.{b}.remote")]).await,
        None => None,
    }
    .map(|r| r.trim().to_owned())
    .filter(|r| !r.is_empty() && r != ".")
    .unwrap_or_else(|| "origin".to_owned());
    if let Some(url) = prompt::git_output(dir, &["config", "--get", &format!("remote.{remote}.url")]).await {
        info.remote_host = remote_host(url.trim());
    }
    info
}

/// The host of a git remote URL, never its user name, password or path: `https://user:tok@host/x`,
/// `ssh://git@host:22/x` and `git@host:owner/repo` all give `host`; local paths and `file://` give
/// `None`.
pub(crate) fn remote_host(url: &str) -> Option<String> {
    let url = url.trim();
    let authority = if let Some((scheme, rest)) = url.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        rest.split(['/', '?', '#']).next().unwrap_or("")
    } else {
        // scp-like syntax `[user@]host:path`; a Windows drive (`C:\x`) or a path is not a host.
        let (head, _) = url.split_once(':')?;
        if head.contains(['/', '\\']) || head.len() <= 1 {
            return None;
        }
        head
    };
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let host = host.trim().to_ascii_lowercase();
    let plain = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_'));
    plain.then_some(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_hosts_carry_no_credentials() {
        for (url, host) in [
            ("https://github.com/alice/codado.git", Some("github.com")),
            ("https://user:ghp_secret@github.com/alice/codado.git", Some("github.com")),
            ("http://token@gitlab.example.org:8443/group/repo", Some("gitlab.example.org")),
            ("ssh://git@git.sr.ht:22/~alice/codado", Some("git.sr.ht")),
            ("git@github.com:alice/codado.git", Some("github.com")),
            ("GitHub.COM:owner/repo", Some("github.com")),
            ("ssh://[::1]:2222/repo", Some("::1")),
            ("file:///srv/git/repo.git", None),
            ("C:\\repos\\codado", None),
            ("/srv/git/repo.git", None),
            ("../sibling", None),
            ("", None),
        ] {
            assert_eq!(remote_host(url).as_deref(), host, "{url}");
        }
    }

    #[tokio::test]
    async fn a_plain_directory_is_not_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        let info = workspace_info(&dir.path().to_string_lossy(), &GitConfig::default()).await;
        assert!(!info.is_git);
        assert_eq!((info.branch, info.dirty_count, info.ahead, info.behind, info.remote_host), (None, 0, 0, 0, None));
    }
}

//! Which group a tmux session belongs to in the dashboard's Sessions
//! section. Derived from where the session lives, not from its name, so
//! it works for sessions however they were created or named:
//!
//! 1. the session's `@tad-group` user option, when set (explicit override);
//! 2. otherwise the git repository containing `session_path` — the main
//!    repository, so linked worktrees group with the repo they belong to;
//! 3. otherwise the last component of `session_path`;
//! 4. sessions started in `$HOME` (or with no path) go to [`OTHER`].

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

/// Group for sessions with no meaningful directory (started in `$HOME`).
pub const OTHER: &str = "other";

/// Group of a session with user option `tag` (`@tad-group`) whose start
/// directory is `path`.
pub fn group_of(tag: &str, path: &str) -> String {
    let home = dirs::home_dir();
    resolve(tag, path, home.as_deref(), cached_repo_name)
}

/// Pure precedence rules; `repo_name` looks up the repository of a
/// directory. Split out so it is testable without git.
fn resolve(
    tag: &str,
    path: &str,
    home: Option<&Path>,
    repo_name: impl Fn(&str) -> Option<String>,
) -> String {
    let tag = tag.trim();
    if !tag.is_empty() {
        return tag.to_string();
    }
    let p = Path::new(path.trim_end_matches('/'));
    if path.is_empty() || Some(p) == home || p == Path::new("/") {
        return OTHER.to_string();
    }
    if let Some(repo) = repo_name(path) {
        return repo;
    }
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| OTHER.to_string())
}

/// `repo_name` memoised per directory for the life of the process: the
/// dashboard asks on every ~1.5s refresh and a session's start
/// directory never changes, so each directory costs one `git` call.
fn cached_repo_name(path: &str) -> Option<String> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(hit) = cache.lock().ok().and_then(|c| c.get(path).cloned()) {
        return hit;
    }
    let name = repo_name(path);
    if let Ok(mut c) = cache.lock() {
        c.insert(path.to_string(), name.clone());
    }
    name
}

/// Name of the main repository containing `path`, or `None` outside a
/// repository. Uses the common git dir so a linked worktree resolves
/// to the repository it was added from, not to its own directory.
fn repo_name(path: &str) -> Option<String> {
    let out = std::process::Command::new("git")
        .args([
            "-C",
            path,
            "rev-parse",
            "--path-format=absolute",
            "--git-common-dir",
        ])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    repo_name_from_common_dir(String::from_utf8_lossy(&out.stdout).trim())
}

/// `/x/repo/.git` → `repo`; a bare repo `/x/repo.git` → `repo`.
fn repo_name_from_common_dir(common_dir: &str) -> Option<String> {
    let p = Path::new(common_dir);
    let dir = if p.file_name()? == ".git" {
        p.parent()?
    } else {
        p
    };
    let name = dir.file_name()?.to_string_lossy();
    Some(name.strip_suffix(".git").unwrap_or(&name).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "/Users/me";

    fn group(tag: &str, path: &str) -> String {
        resolve(tag, path, Some(Path::new(HOME)), |p| {
            p.starts_with("/Users/me/code/app")
                .then(|| "app".to_string())
        })
    }

    #[test]
    fn tag_wins_over_everything() {
        assert_eq!(group("work", "/Users/me/code/app"), "work");
        assert_eq!(group("work", HOME), "work");
    }

    #[test]
    fn blank_tag_is_ignored() {
        assert_eq!(group("  ", "/Users/me/code/app"), "app");
    }

    #[test]
    fn repo_groups_its_subdirectories_and_worktrees() {
        assert_eq!(group("", "/Users/me/code/app/src"), "app");
        assert_eq!(group("", "/Users/me/code/app/.claude/worktrees/x"), "app");
    }

    #[test]
    fn non_repo_dir_groups_by_its_name() {
        assert_eq!(group("", "/Users/me/notes"), "notes");
        assert_eq!(group("", "/Users/me/notes/"), "notes");
    }

    #[test]
    fn home_root_and_empty_go_to_other() {
        assert_eq!(group("", HOME), OTHER);
        assert_eq!(group("", "/Users/me/"), OTHER);
        assert_eq!(group("", "/"), OTHER);
        assert_eq!(group("", ""), OTHER);
    }

    #[test]
    fn repo_name_from_common_dir_handles_normal_and_bare() {
        assert_eq!(
            repo_name_from_common_dir("/x/fwteam/.git").as_deref(),
            Some("fwteam")
        );
        assert_eq!(
            repo_name_from_common_dir("/x/mirror.git").as_deref(),
            Some("mirror")
        );
    }
}

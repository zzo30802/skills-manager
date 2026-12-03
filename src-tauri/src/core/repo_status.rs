//! Read-only git status of the clones in the library: what is not committed,
//! not pushed or not pulled yet. Nothing here touches the network or writes to
//! a clone; `behind` is as of the last fetch (`repo_fetch`).

use anyhow::{Context, Result};
use std::path::Path;
use std::process::Command;

use super::central_repo;
use super::git_command::git_command;
use super::repo_fetch;
use super::repo_library;
use super::skill_store::SkillStore;

/// One clone's state. Several can hold at once; a clone is in sync only when
/// [`RepoStatus::error`] is `None` and nothing below is pending.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RepoStatus {
    /// Relative to the skills directory.
    pub rel_path: String,
    /// `None` on a detached HEAD.
    pub branch: Option<String>,
    pub has_commits: bool,
    pub has_remote: bool,
    /// `origin/main`; `None` when the branch tracks nothing.
    pub upstream: Option<String>,
    /// The tracked branch no longer exists on the remote.
    pub upstream_gone: bool,
    /// Files with changes that are not committed, untracked ones included.
    pub uncommitted: usize,
    /// How many of them are unresolved conflicts.
    pub conflicts: usize,
    /// Commits the remote does not have: ahead of the upstream, or on no
    /// remote branch when there is no upstream. `None` without a remote.
    pub unpushed: Option<usize>,
    /// Commits the upstream has and this branch does not, as of the last
    /// fetch. `None` without an upstream.
    pub behind: Option<usize>,
    /// `merge`, `rebase`, `cherry-pick`, `revert` or `bisect` in progress.
    pub operation: Option<&'static str>,
    /// When a fetch last succeeded, in milliseconds.
    pub fetched_at: Option<i64>,
    /// Why the last fetch failed: `behind` may be out of date.
    pub fetch_error: Option<String>,
    /// Why the status could not be read; the other fields mean nothing then.
    pub error: Option<String>,
}

/// A git command for exactly the repository at `root`.
pub(super) fn git_in(root: &Path) -> Command {
    let mut cmd = git_command();
    // Never climb to a repository around a clone whose own `.git` is broken.
    if let Some(parent) = root.parent() {
        cmd.env("GIT_CEILING_DIRECTORIES", parent);
    }
    cmd.arg("-C")
        .arg(root)
        // `status` would rewrite the index to refresh it, which is a write to
        // the clone and can collide with the user's own git command.
        .arg("--no-optional-locks")
        .args(["-c", "core.fsmonitor=false"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("LC_ALL", "C");
    cmd
}

/// Run a read-only git command in exactly the repository at `root`.
pub(super) fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = git_in(root)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .context("Failed to run git")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("{}", stderr.trim());
    }
    Ok(output.stdout)
}

/// Fill `status` from `git status --porcelain=v2 --branch -z`.
fn parse_porcelain(out: &[u8], status: &mut RepoStatus) {
    let mut tracked_counts = false;
    let mut records = out.split(|b| *b == 0);
    while let Some(record) = records.next() {
        let record = String::from_utf8_lossy(record);
        if let Some(header) = record.strip_prefix("# ") {
            let (key, value) = header.split_once(' ').unwrap_or((header, ""));
            match key {
                "branch.oid" => status.has_commits = value != "(initial)",
                "branch.head" => {
                    status.branch = (value != "(detached)").then(|| value.to_string());
                }
                "branch.upstream" => status.upstream = Some(value.to_string()),
                "branch.ab" => {
                    let mut counts = value
                        .split(' ')
                        .map(|n| n.trim_start_matches(['+', '-']).parse::<usize>().ok());
                    status.unpushed = counts.next().flatten();
                    status.behind = counts.next().flatten();
                    tracked_counts = true;
                }
                _ => {}
            }
            continue;
        }
        match record.as_bytes().first() {
            Some(b'1' | b'?') => status.uncommitted += 1,
            Some(b'2') => {
                status.uncommitted += 1;
                // A rename is followed by its old path.
                records.next();
            }
            Some(b'u') => {
                status.uncommitted += 1;
                status.conflicts += 1;
            }
            _ => {}
        }
    }
    status.upstream_gone = status.upstream.is_some() && status.has_commits && !tracked_counts;
}

fn operation_in(git_dir: &Path) -> Option<&'static str> {
    [
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
        ("BISECT_LOG", "bisect"),
    ]
    .iter()
    .find_map(|(marker, name)| git_dir.join(marker).exists().then_some(*name))
}

fn read_into(root: &Path, status: &mut RepoStatus) -> Result<()> {
    let out = git(
        root,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            // Not left to the user's `status.showUntrackedFiles`.
            "--untracked-files=normal",
        ],
    )?;
    parse_porcelain(&out, status);

    status.has_remote = !git(root, &["remote"])?.is_empty();
    if !status.has_remote {
        // A branch can track another local branch; there is nowhere to push.
        status.unpushed = None;
    } else if status.unpushed.is_none() && status.has_commits {
        let out = git(root, &["rev-list", "--count", "HEAD", "--not", "--remotes"])?;
        status.unpushed = Some(String::from_utf8_lossy(&out).trim().parse()?);
    }

    let git_dir = git(root, &["rev-parse", "--absolute-git-dir"])?;
    let git_dir = String::from_utf8_lossy(&git_dir).trim_end().to_string();
    status.operation = operation_in(Path::new(&git_dir));
    Ok(())
}

/// The status of the clone at `root`.
pub fn read_status(root: &Path, rel_path: &str) -> RepoStatus {
    let mut status = RepoStatus {
        rel_path: rel_path.to_string(),
        ..Default::default()
    };
    match read_into(root, &mut status) {
        Ok(()) => status,
        Err(err) => RepoStatus {
            rel_path: rel_path.to_string(),
            error: Some(format!("{err:#}")),
            ..Default::default()
        },
    }
}

/// The status of every clone in the library that is on disk.
pub fn list_status(store: &SkillStore) -> Vec<RepoStatus> {
    let library = central_repo::skills_dir();
    let mut fetches = repo_fetch::read_state(store);
    repo_library::list_repos()
        .into_iter()
        .filter(|repo| !repo.missing)
        .map(|repo| {
            let mut status = read_status(&library.join(&repo.rel_path), &repo.rel_path);
            if let Some(fetch) = fetches.remove(&repo.rel_path).filter(|_| status.has_remote) {
                status.fetched_at = fetch.succeeded_at;
                status.fetch_error = fetch.error;
            }
            status
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use tempfile::{TempDir, tempdir};

    fn run(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn commit(dir: &Path, file: &str, body: &str) {
        fs::write(dir.join(file), body).unwrap();
        run(dir, &["add", "-A"]);
        run(dir, &["commit", "-q", "-m", file]);
    }

    /// A bare remote and a clone of it on `main`, pushed and clean.
    fn cloned() -> (TempDir, PathBuf, PathBuf) {
        let tmp = tempdir().unwrap();
        let remote = tmp.path().join("remote.git");
        run(
            tmp.path(),
            &["init", "-q", "--bare", "-b", "main", "remote.git"],
        );
        run(tmp.path(), &["clone", "-q", "remote.git", "clone"]);
        let clone = tmp.path().join("clone");
        run(&clone, &["checkout", "-q", "-B", "main"]);
        commit(&clone, "a.txt", "a");
        run(&clone, &["push", "-q", "-u", "origin", "main"]);
        (tmp, remote, clone)
    }

    /// Another clone pushes a commit to the remote.
    fn push_from_elsewhere(tmp: &TempDir, file: &str, body: &str) {
        let other = tmp.path().join("other");
        if !other.exists() {
            run(tmp.path(), &["clone", "-q", "remote.git", "other"]);
        }
        commit(&other, file, body);
        run(&other, &["push", "-q", "origin", "main"]);
    }

    fn synced() -> RepoStatus {
        RepoStatus {
            rel_path: "r".to_string(),
            branch: Some("main".to_string()),
            has_commits: true,
            has_remote: true,
            upstream: Some("origin/main".to_string()),
            unpushed: Some(0),
            behind: Some(0),
            ..Default::default()
        }
    }

    #[test]
    fn a_clean_pushed_clone_is_in_sync() {
        let (_tmp, _remote, clone) = cloned();
        assert_eq!(read_status(&clone, "r"), synced());
    }

    #[test]
    fn uncommitted_counts_modified_staged_renamed_and_untracked_files() {
        let (_tmp, _remote, clone) = cloned();
        commit(
            &clone,
            "? old name.txt",
            "renamed later, long enough to match",
        );
        commit(&clone, "b.txt", "b");
        run(&clone, &["push", "-q"]);
        // The user's setting must not hide untracked files.
        run(&clone, &["config", "status.showUntrackedFiles", "no"]);
        fs::write(clone.join("a.txt"), "changed").unwrap();
        fs::write(clone.join("b.txt"), "staged").unwrap();
        run(&clone, &["add", "b.txt"]);
        run(&clone, &["mv", "? old name.txt", "new name.txt"]);
        fs::write(clone.join("new.txt"), "untracked").unwrap();
        fs::write(clone.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(clone.join("ignored.txt"), "x").unwrap();
        let expected = RepoStatus {
            // a, b, the rename, new.txt and .gitignore.
            uncommitted: 5,
            ..synced()
        };
        assert_eq!(read_status(&clone, "r"), expected);
    }

    #[test]
    fn unpushed_and_behind_can_hold_together() {
        let (tmp, _remote, clone) = cloned();
        commit(&clone, "mine.txt", "1");
        commit(&clone, "mine2.txt", "2");
        push_from_elsewhere(&tmp, "theirs.txt", "3");
        assert_eq!(read_status(&clone, "r").behind, Some(0), "not fetched yet");
        run(&clone, &["fetch", "-q"]);
        let expected = RepoStatus {
            unpushed: Some(2),
            behind: Some(1),
            ..synced()
        };
        assert_eq!(read_status(&clone, "r"), expected);
    }

    #[test]
    fn a_branch_without_an_upstream_counts_the_commits_on_no_remote_branch() {
        let (_tmp, _remote, clone) = cloned();
        run(&clone, &["checkout", "-q", "--no-track", "-b", "try-x"]);
        let expected = RepoStatus {
            branch: Some("try-x".to_string()),
            upstream: None,
            behind: None,
            ..synced()
        };
        assert_eq!(read_status(&clone, "r"), expected);
        commit(&clone, "x.txt", "x");
        assert_eq!(read_status(&clone, "r").unpushed, Some(1));
    }

    #[test]
    fn an_upstream_deleted_on_the_remote_is_reported_gone() {
        let (_tmp, remote, clone) = cloned();
        run(&clone, &["checkout", "-q", "-b", "feature"]);
        commit(&clone, "f.txt", "f");
        run(&clone, &["push", "-q", "-u", "origin", "feature"]);
        run(&remote, &["branch", "-D", "feature"]);
        run(&clone, &["fetch", "-q", "--prune"]);
        let status = read_status(&clone, "r");
        assert!(status.upstream_gone);
        assert_eq!((status.unpushed, status.behind), (Some(1), None));
    }

    #[test]
    fn a_repository_without_a_remote_or_commits_is_not_called_pushed() {
        let tmp = tempdir().unwrap();
        run(tmp.path(), &["init", "-q", "-b", "main", "local"]);
        let local = tmp.path().join("local");
        let empty = read_status(&local, "r");
        assert_eq!(empty.error, None);
        assert_eq!(empty.branch.as_deref(), Some("main"));
        assert!(!empty.has_commits && !empty.has_remote);
        commit(&local, "a.txt", "a");
        // Tracking a local branch is not a remote.
        run(&local, &["checkout", "-q", "--track", "-b", "work"]);
        commit(&local, "b.txt", "b");
        let status = read_status(&local, "r");
        assert!(status.has_commits && !status.has_remote);
        assert_eq!(status.unpushed, None);
    }

    #[test]
    fn a_detached_head_has_no_branch_and_still_counts_unpushed_commits() {
        let (_tmp, _remote, clone) = cloned();
        run(&clone, &["checkout", "-q", "--detach"]);
        commit(&clone, "d.txt", "d");
        let expected = RepoStatus {
            branch: None,
            upstream: None,
            behind: None,
            unpushed: Some(1),
            ..synced()
        };
        assert_eq!(read_status(&clone, "r"), expected);
    }

    #[test]
    fn a_conflicted_merge_and_a_rebase_are_reported_in_progress() {
        let (tmp, _remote, clone) = cloned();
        push_from_elsewhere(&tmp, "a.txt", "theirs");
        commit(&clone, "a.txt", "mine");
        run(&clone, &["fetch", "-q"]);
        let conflict = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&clone)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
                .args(args)
                .output()
                .unwrap();
            assert!(!out.status.success(), "{args:?} conflicts");
            read_status(&clone, "r")
        };
        let merging = conflict(&["merge", "origin/main"]);
        assert_eq!((merging.operation, merging.conflicts), (Some("merge"), 1));
        assert_eq!(merging.uncommitted, 1);
        run(&clone, &["merge", "--abort"]);
        let rebasing = conflict(&["rebase", "origin/main"]);
        assert_eq!(
            (rebasing.operation, rebasing.conflicts),
            (Some("rebase"), 1)
        );
        run(&clone, &["rebase", "--abort"]);
        let picking = conflict(&["cherry-pick", "origin/main"]);
        assert_eq!(picking.operation, Some("cherry-pick"));
    }

    #[test]
    fn a_broken_clone_is_an_error_not_the_repository_around_it() {
        let (_tmp, _remote, clone) = cloned();
        let broken = clone.join("broken");
        fs::create_dir_all(broken.join(".git")).unwrap();
        let status = read_status(&broken, "r");
        assert!(status.error.is_some(), "{status:?}");
        assert_eq!(status.branch, None);
    }

    #[test]
    fn reading_the_status_writes_nothing_to_the_clone() {
        let (_tmp, _remote, clone) = cloned();
        // Same content, newer mtime: a plain `git status` refreshes the index.
        let newer = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        fs::File::options()
            .write(true)
            .open(clone.join("a.txt"))
            .unwrap()
            .set_modified(newer)
            .unwrap();
        let index = clone.join(".git/index");
        let before = fs::read(&index).unwrap();
        assert_eq!(read_status(&clone, "r"), synced());
        assert_eq!(fs::read(&index).unwrap(), before);
    }

    #[test]
    fn only_the_clones_on_disk_are_listed() {
        let _lock = central_repo::test_base_dir_lock();
        let tmp = tempdir().unwrap();
        central_repo::set_test_base_dir_override(Some(tmp.path().to_path_buf()));
        let skills = central_repo::skills_dir();
        fs::create_dir_all(&skills).unwrap();
        let store = crate::core::skill_store::SkillStore::new(&tmp.path().join("test.db")).unwrap();
        for name in ["here", "gone"] {
            run(&skills, &["init", "-q", "-b", "main", name]);
        }
        repo_library::sync_repo_skills_unlocked(&store).unwrap();
        fs::remove_dir_all(skills.join("gone")).unwrap();
        let listed: Vec<String> = list_status(&store)
            .into_iter()
            .map(|s| s.rel_path)
            .collect();
        central_repo::set_test_base_dir_override(None);
        assert_eq!(listed, vec!["here".to_string()]);
    }
}

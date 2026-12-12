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
use super::repo_update;
use super::skill_store::{SkillRecord, SkillStore};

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
    /// The clone was recorded but is gone from the library; nothing else is
    /// filled in.
    pub missing: bool,
    /// The branch the remote's HEAD points at (`main`); `None` when the clone
    /// does not know it.
    pub default_branch: Option<String>,
    /// The skills of this clone with changes not committed.
    pub changed_skill_ids: Vec<String>,
    /// Off the default branch only: the projects with a skill of this clone
    /// deployed, by name, and whether one is deployed to an agent globally.
    pub used_by: Vec<String>,
    pub used_globally: bool,
    /// Someone else's repository (see [`repo_library::is_others`]): the
    /// user tries it out and does not push to it, so its commits stay local
    /// and `unpushed` is nothing to do.
    pub others: bool,
    /// The App can fast-forward it to its upstream (see
    /// [`repo_update::update_block`]).
    pub can_update: bool,
    /// Paths with changes not committed, relative to the clone; an untracked
    /// folder ends in `/`.
    #[serde(skip)]
    changed_paths: Vec<String>,
    /// How many of the uncommitted changes are to files git tracks: untracked
    /// files are not among them.
    #[serde(skip)]
    pub(crate) tracked_changes: usize,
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

/// The path at the end of a porcelain v2 record of `fields` fields; paths can
/// hold spaces.
fn record_path(record: &str, fields: usize) -> Option<String> {
    record
        .splitn(fields, ' ')
        .nth(fields - 1)
        .map(str::to_string)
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
        let kind = record.as_bytes().first().copied();
        if matches!(kind, Some(b'1' | b'2' | b'u')) {
            status.tracked_changes += 1;
        }
        let path = match kind {
            Some(b'1') => record_path(&record, 9),
            Some(b'?') => record_path(&record, 2),
            Some(b'2') => {
                // A rename is followed by its old path, which changed too.
                if let Some(old) = records.next() {
                    status
                        .changed_paths
                        .push(String::from_utf8_lossy(old).into_owned());
                }
                record_path(&record, 10)
            }
            Some(b'u') => {
                status.conflicts += 1;
                record_path(&record, 11)
            }
            _ => continue,
        };
        status.uncommitted += 1;
        status.changed_paths.extend(path);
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

    status.default_branch = default_branch(root);

    let git_dir = git(root, &["rev-parse", "--absolute-git-dir"])?;
    let git_dir = String::from_utf8_lossy(&git_dir).trim_end().to_string();
    status.operation = operation_in(Path::new(&git_dir));
    Ok(())
}

/// The branch the HEAD of the remote that is fetched points at, as of the
/// clone or the last `git remote set-head`.
fn default_branch(root: &Path) -> Option<String> {
    let remote = repo_fetch::remote_to_fetch(root).ok()??;
    let out = git(
        root,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            &format!("refs/remotes/{remote}/HEAD"),
        ],
    )
    .ok()?;
    let head = String::from_utf8_lossy(&out).trim().to_string();
    head.strip_prefix(&format!("{remote}/")).map(str::to_string)
}

/// Whether a change at `changed` (relative to the clone) is inside the skill
/// at `skill` (relative to the clone, `""` for the clone itself).
pub(super) fn change_is_in(changed: &str, skill: &str) -> bool {
    skill.is_empty()
        || changed == skill
        || changed
            .strip_prefix(skill)
            .is_some_and(|rest| rest.starts_with('/'))
        // An untracked folder around the skill.
        || (changed.ends_with('/') && skill.starts_with(changed))
}

/// `(rel_path, id)` of the skills recorded inside the clone at `root`.
pub(super) fn skills_in(skills: &[SkillRecord], root: &Path) -> Vec<(String, String)> {
    skills
        .iter()
        .filter_map(|skill| {
            let rel = Path::new(&skill.central_path).strip_prefix(root).ok()?;
            let rel = rel.to_string_lossy().replace('\\', "/");
            Some((rel, skill.id.clone()))
        })
        .collect()
}

/// The projects with a skill folder that is, or links into, the clone at `root`, and
/// whether a skill of it is deployed to an agent globally.
fn users_of(store: &SkillStore, root: &Path, skills: &[(String, String)]) -> (Vec<String>, bool) {
    let globally = skills.iter().any(|(_, id)| {
        store
            .get_targets_for_skill(id)
            .is_ok_and(|targets| !targets.is_empty())
    });
    let Ok(root) = std::fs::canonicalize(root) else {
        return (Vec::new(), globally);
    };
    let projects = crate::commands::projects::project_skill_roots(store).unwrap_or_default();
    let mut names: Vec<String> = projects
        .into_iter()
        .filter(|(_, folders)| {
            folders.iter().any(|folder| {
                std::fs::read_dir(folder).is_ok_and(|entries| {
                    entries.flatten().any(|entry| {
                        std::fs::canonicalize(entry.path())
                            .is_ok_and(|target| target.starts_with(&root))
                    })
                })
            })
        })
        .map(|(project, _)| project.name)
        .collect();
    names.sort();
    names.dedup();
    (names, globally)
}

/// Whether the git repository around `path`, if there is one, tracks a file
/// at or under it. Not a repository, or git failing, reads as not tracked.
pub(crate) fn tracked_by_git(path: &Path) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    git_command()
        .arg("-C")
        .arg(dir)
        .args(["--no-optional-locks", "ls-files", "-z", "--"])
        .arg(name)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|out| out.status.success() && !out.stdout.is_empty())
}

/// The status of the clone at `root`.
pub fn read_status(root: &Path, rel_path: &str) -> RepoStatus {
    let mut status = RepoStatus {
        rel_path: rel_path.to_string(),
        ..Default::default()
    };
    match read_into(root, &mut status) {
        Ok(()) => {
            status.can_update = repo_update::update_block(&status).is_none();
            status
        }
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
    let skills = store.get_all_skills().unwrap_or_default();
    let accounts = repo_library::my_accounts(store);
    repo_library::list_repos()
        .into_iter()
        .map(|repo| {
            if repo.missing {
                return RepoStatus {
                    rel_path: repo.rel_path,
                    missing: true,
                    ..Default::default()
                };
            }
            let root = library.join(&repo.rel_path);
            let mut status = read_status(&root, &repo.rel_path);
            status.others = repo_library::is_others(repo.origin_url.as_deref(), &accounts);
            if let Some(fetch) = fetches.remove(&repo.rel_path).filter(|_| status.has_remote) {
                status.fetched_at = fetch.succeeded_at;
                status.fetch_error = fetch.error;
            }
            let in_clone = skills_in(&skills, &root);
            status.changed_skill_ids = in_clone
                .iter()
                .filter(|(rel, _)| status.changed_paths.iter().any(|c| change_is_in(c, rel)))
                .map(|(_, id)| id.clone())
                .collect();
            if status
                .default_branch
                .as_ref()
                .is_some_and(|default| status.branch.as_ref() != Some(default))
            {
                (status.used_by, status.used_globally) = users_of(store, &root, &in_clone);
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
            // a, b and the rename: git tracks those.
            tracked_changes: 3,
            changed_paths: [
                "a.txt",
                "b.txt",
                "? old name.txt",
                "new name.txt",
                ".gitignore",
                "new.txt",
            ]
            .map(String::from)
            .to_vec(),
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
            // The fetch learned where the remote's HEAD points.
            default_branch: Some("main".to_string()),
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

    struct Library {
        _lock: std::sync::MutexGuard<'static, ()>,
        tmp: TempDir,
        store: SkillStore,
    }

    impl Drop for Library {
        fn drop(&mut self) {
            central_repo::set_test_base_dir_override(None);
        }
    }

    impl Library {
        fn new() -> Self {
            let lock = central_repo::test_base_dir_lock();
            let tmp = tempdir().unwrap();
            central_repo::set_test_base_dir_override(Some(tmp.path().join("base")));
            fs::create_dir_all(central_repo::skills_dir()).unwrap();
            let store = SkillStore::new(&tmp.path().join("test.db")).unwrap();
            Library {
                _lock: lock,
                tmp,
                store,
            }
        }

        /// A clone in the library of a remote whose `main` has `skills`.
        fn clone(&self, name: &str, skills: &[&str]) -> PathBuf {
            let work = self.tmp.path().join(format!("{name}-work"));
            run(
                self.tmp.path(),
                &["init", "-q", "-b", "main", work.to_str().unwrap()],
            );
            for skill in skills {
                fs::create_dir_all(work.join(skill)).unwrap();
                fs::write(
                    work.join(skill).join("SKILL.md"),
                    format!("---\nname: {skill}\ndescription: d\n---\n"),
                )
                .unwrap();
            }
            commit(&work, "README.md", "r");
            let remote = self.tmp.path().join(format!("{name}.git"));
            run(
                self.tmp.path(),
                &[
                    "clone",
                    "-q",
                    "--bare",
                    work.to_str().unwrap(),
                    remote.to_str().unwrap(),
                ],
            );
            let skills_dir = central_repo::skills_dir();
            run(
                &skills_dir,
                &["clone", "-q", remote.to_str().unwrap(), name],
            );
            self.scan();
            skills_dir.join(name)
        }

        fn scan(&self) {
            repo_library::sync_repo_skills_unlocked(&self.store).unwrap();
        }

        fn status(&self, name: &str) -> RepoStatus {
            list_status(&self.store)
                .into_iter()
                .find(|s| s.rel_path == name)
                .unwrap()
        }

        fn id_of(&self, central: &Path) -> String {
            self.store
                .get_all_skills()
                .unwrap()
                .into_iter()
                .find(|skill| Path::new(&skill.central_path) == central)
                .unwrap_or_else(|| panic!("no record for {}", central.display()))
                .id
        }

        /// A project with `.claude/skills/<link>` linking to `target`.
        fn project(&self, name: &str, link: Option<(&str, &Path)>) {
            let path = self.tmp.path().join(name);
            let folder = path.join(".claude/skills");
            fs::create_dir_all(&folder).unwrap();
            if let Some((link, target)) = link {
                std::os::unix::fs::symlink(target, folder.join(link)).unwrap();
            }
            self.store
                .insert_project(&crate::core::skill_store::ProjectRecord {
                    id: name.to_string(),
                    name: name.to_string(),
                    path: path.to_string_lossy().to_string(),
                    workspace_type: "project".to_string(),
                    linked_agent_key: None,
                    linked_agent_name: None,
                    disabled_path: None,
                    sort_order: 0,
                    created_at: 0,
                    updated_at: 0,
                })
                .unwrap();
        }
    }

    #[test]
    fn a_change_is_in_the_skill_whose_folder_holds_it() {
        assert!(change_is_in("review/SKILL.md", "review"));
        assert!(change_is_in("review", "review"));
        assert!(change_is_in("group/deep/a.md", "group/deep"));
        assert!(!change_is_in("review-old/SKILL.md", "review"));
        assert!(!change_is_in("README.md", "review"));
        assert!(!change_is_in("group/other/a.md", "group/deep"));
        // An untracked folder holding the skill, and the clone as the skill.
        assert!(change_is_in("group/", "group/deep"));
        assert!(!change_is_in("gro/", "group/deep"));
        assert!(change_is_in("README.md", ""));
    }

    #[test]
    fn the_skills_with_changes_not_committed_are_named() {
        let lib = Library::new();
        let clone = lib.clone("ios", &["edited", "group/deep", "renamed", "clean", "gone"]);
        fs::write(clone.join("edited/SKILL.md"), "changed").unwrap();
        fs::write(clone.join("group/deep/notes.md"), "untracked").unwrap();
        run(&clone, &["mv", "renamed", "moved-away"]);
        fs::remove_dir_all(clone.join("gone")).unwrap();
        fs::write(clone.join("README.md"), "not in a skill").unwrap();
        let mut changed = lib.status("ios").changed_skill_ids;
        changed.sort();
        let mut expected: Vec<String> = ["edited", "group/deep", "renamed", "gone"]
            .iter()
            .map(|skill| lib.id_of(&clone.join(skill)))
            .collect();
        expected.sort();
        assert_eq!(changed, expected);
    }

    #[test]
    fn a_clone_whose_remote_names_none_of_my_accounts_is_someone_elses() {
        let lib = Library::new();
        let ios = lib.clone("ios", &["review"]);
        let android = lib.clone("android", &["compose"]);
        run(
            &ios,
            &[
                "remote",
                "set-url",
                "origin",
                "https://github.com/them/ios.git",
            ],
        );
        run(
            &android,
            &[
                "remote",
                "set-url",
                "origin",
                "git@github.com:Me/android.git",
            ],
        );
        lib.scan();
        assert!(!lib.status("ios").others, "no accounts set");

        lib.store
            .set_setting(repo_library::MY_GIT_ACCOUNTS_KEY, "me")
            .unwrap();
        assert!(lib.status("ios").others);
        assert!(!lib.status("android").others);
    }

    #[test]
    fn a_new_skill_in_an_untracked_folder_is_changed() {
        let lib = Library::new();
        let clone = lib.clone("ios", &["clean"]);
        fs::create_dir_all(clone.join("group/fresh")).unwrap();
        fs::write(
            clone.join("group/fresh/SKILL.md"),
            "---\nname: fresh\ndescription: d\n---\n",
        )
        .unwrap();
        lib.scan();
        let status = lib.status("ios");
        assert_eq!(
            status.changed_skill_ids,
            vec![lib.id_of(&clone.join("group/fresh"))]
        );
    }

    #[test]
    fn off_the_default_branch_names_the_projects_and_agents_using_the_clone() {
        let lib = Library::new();
        let clone = lib.clone("ios", &["review", "other"]);
        let android = lib.clone("android", &["compose"]);
        lib.project("app-b", Some(("review", &clone.join("review"))));
        lib.project("app-a", Some(("renamed-link", &clone.join("other"))));
        lib.project("unrelated", Some(("compose", &android.join("compose"))));
        lib.project("empty", None);

        let status = lib.status("ios");
        assert_eq!(status.default_branch.as_deref(), Some("main"));
        assert!(status.used_by.is_empty(), "on the default branch");

        run(&clone, &["checkout", "-q", "-b", "try-x"]);
        let status = lib.status("ios");
        assert_eq!(
            status.used_by,
            vec!["app-a".to_string(), "app-b".to_string()]
        );
        assert!(!status.used_globally);

        lib.store
            .insert_target(&crate::core::skill_store::SkillTargetRecord {
                id: "t1".to_string(),
                skill_id: lib.id_of(&clone.join("review")),
                tool: "claude_code".to_string(),
                target_path: lib
                    .tmp
                    .path()
                    .join("agent/review")
                    .to_string_lossy()
                    .to_string(),
                mode: "symlink".to_string(),
                status: "ok".to_string(),
                synced_at: None,
                last_error: None,
                source_hash: None,
            })
            .unwrap();
        assert!(lib.status("ios").used_globally);
        assert!(!lib.status("android").used_globally, "on main");
    }

    #[test]
    fn a_detached_head_is_off_the_default_branch() {
        let lib = Library::new();
        let clone = lib.clone("ios", &["review"]);
        lib.project("app", Some(("review", &clone.join("review"))));
        run(&clone, &["checkout", "-q", "--detach"]);
        assert_eq!(lib.status("ios").used_by, vec!["app".to_string()]);
    }

    #[test]
    fn without_a_known_default_branch_nothing_is_flagged() {
        let lib = Library::new();
        let clone = lib.clone("ios", &["review"]);
        lib.project("app", Some(("review", &clone.join("review"))));
        run(&clone, &["remote", "set-head", "origin", "--delete"]);
        run(&clone, &["checkout", "-q", "-b", "try-x"]);
        let status = lib.status("ios");
        assert_eq!(status.default_branch, None);
        assert!(status.used_by.is_empty());
    }

    #[test]
    fn a_clone_gone_from_the_library_is_listed_as_missing() {
        let lib = Library::new();
        let skills = central_repo::skills_dir();
        for name in ["here", "gone"] {
            run(&skills, &["init", "-q", "-b", "main", name]);
        }
        lib.scan();
        fs::remove_dir_all(skills.join("gone")).unwrap();
        let gone = lib.status("gone");
        assert_eq!(
            gone,
            RepoStatus {
                rel_path: "gone".to_string(),
                missing: true,
                ..Default::default()
            }
        );
        assert!(!lib.status("here").missing);
    }
}

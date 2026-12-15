//! Bring a clone in the library up to its upstream as of the last fetch, when
//! that only moves it forward and nothing of the user's is in the way. Only
//! a fast-forward: never a merge, and a file the user changed is never
//! overwritten. Files git does not track are left where they are; git itself
//! refuses when the author added one at the same path.

use std::fmt;
use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail};

use super::audit_log::AuditDraft;
use super::central_repo;
use super::error::AppError;
use super::repo_fetch;
use super::repo_library;
use super::repo_lock::RepoLock;
use super::repo_status::{self, RepoStatus};
use super::skill_auto_updater;
use super::skill_store::SkillStore;
use super::source_tracking;

/// Why a clone cannot be fast-forwarded now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateBlock {
    Unreadable(String),
    Missing,
    Detached,
    Operation(&'static str),
    NoUpstream,
    UpstreamGone,
    UpToDate,
    /// Commits of the user's that the upstream does not have.
    LocalCommits(usize),
    /// Tracked files with changes not committed.
    Modified(usize),
}

impl fmt::Display for UpdateBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(error) => write!(f, "its status cannot be read: {error}"),
            Self::Missing => write!(f, "it is gone from the library"),
            Self::Detached => write!(f, "no branch is checked out"),
            Self::Operation(name) => write!(f, "a {name} is in progress"),
            Self::NoUpstream => write!(f, "its branch tracks no remote branch"),
            Self::UpstreamGone => write!(f, "the remote branch it tracks is gone"),
            Self::UpToDate => write!(f, "it is up to date"),
            Self::LocalCommits(count) => write!(f, "it has {count} commit(s) of its own"),
            Self::Modified(count) => write!(f, "{count} file(s) of it are changed"),
        }
    }
}

/// Why the clone with `status` cannot be fast-forwarded, or `None` when it
/// can: it is on a branch tracking a remote one that has commits it lacks,
/// with no commit and no tracked file change of its own.
pub fn update_block(status: &RepoStatus) -> Option<UpdateBlock> {
    if let Some(error) = &status.error {
        return Some(UpdateBlock::Unreadable(error.clone()));
    }
    if status.missing {
        return Some(UpdateBlock::Missing);
    }
    if status.branch.is_none() {
        return Some(UpdateBlock::Detached);
    }
    if let Some(name) = status.operation {
        return Some(UpdateBlock::Operation(name));
    }
    if status.upstream_gone {
        return Some(UpdateBlock::UpstreamGone);
    }
    if status.upstream.is_none() || !status.has_remote {
        return Some(UpdateBlock::NoUpstream);
    }
    if status.behind.unwrap_or(0) == 0 {
        return Some(UpdateBlock::UpToDate);
    }
    let ahead = status.unpushed.unwrap_or(0);
    if ahead > 0 {
        return Some(UpdateBlock::LocalCommits(ahead));
    }
    if status.tracked_changes > 0 {
        return Some(UpdateBlock::Modified(status.tracked_changes));
    }
    None
}

/// Fast-forward the clone at `root`, which nothing blocks (see
/// [`update_block`]), to the commit its upstream was at when last fetched.
/// Offline. On failure git's own words are returned and git has left the
/// clone as it was.
fn fast_forward(root: &Path) -> Result<()> {
    let target = repo_status::git(root, &["rev-parse", "--verify", "@{upstream}^{commit}"])?;
    let target = String::from_utf8_lossy(&target).trim().to_string();
    let output = repo_status::git_in(root)
        .env("GIT_MERGE_AUTOEDIT", "no")
        .args(["merge", "--ff-only", "--no-edit", &target])
        .stdin(Stdio::null())
        .output()
        .context("Failed to run git")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

fn log_update(store: &SkillStore, rel_path: &str, how: &str) {
    store.log_audit(
        AuditDraft::new("update")
            .detail(format!(
                "git repository {rel_path} fast-forwarded to its upstream ({how})"
            ))
            .ok(),
    );
}

/// Fast-forward the library clone `rel_path` (the 「更新」 button), then scan
/// the library: new skills appear, ones the author removed go by the usual
/// rules.
pub fn update_repo(store: &SkillStore, rel_path: &str) -> Result<(), AppError> {
    if !repo_library::list_repos()
        .iter()
        .any(|repo| repo.rel_path == rel_path)
    {
        return Err(AppError::not_found(format!(
            "No git repository {rel_path} in the library"
        )));
    }
    let root = central_repo::skills_dir().join(rel_path);
    let _lock = RepoLock::acquire_foreground("update a git repository").map_err(AppError::db)?;
    if let Some(block) = update_block(&repo_status::read_status(&root, rel_path)) {
        return Err(AppError::invalid_input(format!(
            "Cannot update {rel_path}: {block}"
        )));
    }
    fast_forward(&root).map_err(AppError::git)?;
    log_update(store, rel_path, "by hand");
    repo_library::sync_repo_skills_unlocked(store).map_err(AppError::db)?;
    repo_library::refresh_hashes_under(store, &root).map_err(AppError::db)?;
    Ok(())
}

/// Fast-forward every library clone that can be, and scan the library when
/// any was. A clone that cannot be is left as it is; one git refuses is
/// logged. Returns the clones updated.
pub fn update_all(store: &SkillStore) -> Result<Vec<String>> {
    let library = central_repo::skills_dir();
    let _lock = RepoLock::acquire_foreground("update git repositories")?;
    let mut updated = Vec::new();
    for repo in repo_library::list_repos() {
        let root = library.join(&repo.rel_path);
        if update_block(&repo_status::read_status(&root, &repo.rel_path)).is_some() {
            continue;
        }
        match fast_forward(&root) {
            Ok(()) => {
                log_update(store, &repo.rel_path, "automatically");
                updated.push(repo.rel_path);
            }
            Err(err) => log::warn!("auto-update of {} refused: {err:#}", repo.rel_path),
        }
    }
    if !updated.is_empty() {
        repo_library::sync_repo_skills_unlocked(store)?;
        for rel_path in &updated {
            repo_library::refresh_hashes_under(store, &library.join(rel_path))?;
        }
    }
    Ok(updated)
}

/// What a fetch of the library's clones did.
#[derive(Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct FetchReport {
    /// A clone or an author's repository was fetched.
    pub tried: bool,
    /// The clones fast-forwarded after it, because the user lets updates be
    /// applied automatically.
    pub updated: Vec<String>,
}

/// Fetch the clones and the authors' repositories (see
/// [`repo_fetch::fetch_all`]); with 「自動套用更新」 on, then fast-forward
/// the clones that can be.
pub fn fetch_and_update(store: &SkillStore, force: bool) -> Result<FetchReport> {
    let clones = repo_fetch::fetch_all(store, force);
    let sources = source_tracking::fetch_sources(store, force);
    let tried = clones? | sources?;
    let updated = if skill_auto_updater::apply_enabled(store) {
        update_all(store)?
    } else {
        Vec::new()
    };
    Ok(FetchReport { tried, updated })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::content_hash;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::MutexGuard;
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

    fn write(dir: &Path, file: &str, body: &str) {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn commit(dir: &Path, file: &str, body: &str) {
        write(dir, file, body);
        run(dir, &["add", "-A"]);
        run(dir, &["commit", "-qm", file]);
    }

    fn skill_md(name: &str) -> String {
        format!("---\nname: {name}\n---\n")
    }

    /// A bare remote with one skill, the author's clone that pushes to it,
    /// and the library with a store.
    struct Fx {
        _lock: MutexGuard<'static, ()>,
        tmp: TempDir,
        author: PathBuf,
        store: SkillStore,
    }

    impl Drop for Fx {
        fn drop(&mut self) {
            central_repo::set_test_base_dir_override(None);
        }
    }

    impl Fx {
        fn new() -> Self {
            let lock = central_repo::test_base_dir_lock();
            let tmp = tempdir().unwrap();
            let base = tmp.path().join("base");
            central_repo::set_test_base_dir_override(Some(base.clone()));
            fs::create_dir_all(central_repo::skills_dir()).unwrap();
            let store = SkillStore::new(&base.join("test.db")).unwrap();
            run(
                tmp.path(),
                &["init", "-q", "--bare", "-b", "main", "remote.git"],
            );
            run(tmp.path(), &["clone", "-q", "remote.git", "author"]);
            let author = tmp.path().join("author");
            run(&author, &["checkout", "-q", "-B", "main"]);
            commit(&author, "skills/review/SKILL.md", &skill_md("review"));
            run(&author, &["push", "-q", "-u", "origin", "main"]);
            Fx {
                _lock: lock,
                tmp,
                author,
                store,
            }
        }

        /// A clone of the remote in the library as `folder`, scanned.
        fn clone(&self, folder: &str) -> PathBuf {
            let dest = central_repo::skills_dir().join(folder);
            run(
                self.tmp.path(),
                &["clone", "-q", "remote.git", dest.to_string_lossy().as_ref()],
            );
            repo_library::sync_repo_skills(&self.store).unwrap();
            dest
        }

        /// The author adds `file` and pushes; `clone` fetches it.
        fn author_pushes(&self, file: &str, body: &str, clones: &[&Path]) {
            commit(&self.author, file, body);
            run(&self.author, &["push", "-q"]);
            for clone in clones {
                run(clone, &["fetch", "-q"]);
            }
        }

        fn head(&self, dir: &Path) -> String {
            run(dir, &["rev-parse", "HEAD"])
        }

        fn status(&self, clone: &Path) -> RepoStatus {
            let rel = clone.file_name().unwrap().to_string_lossy().to_string();
            repo_status::read_status(clone, &rel)
        }

        fn skill_names(&self) -> Vec<String> {
            let mut names: Vec<String> = self
                .store
                .get_all_skills()
                .unwrap()
                .into_iter()
                .filter(|s| s.status == "ok")
                .map(|s| s.name)
                .collect();
            names.sort();
            names
        }
    }

    #[test]
    fn a_clone_behind_and_untouched_is_fast_forwarded_and_rescanned() {
        let fx = Fx::new();
        let mine = fx.clone("Tools");
        fx.author_pushes("skills/plan/SKILL.md", &skill_md("plan"), &[&mine]);
        let status = fx.status(&mine);
        assert_eq!(update_block(&status), None);
        assert!(status.can_update);
        assert_eq!(fx.skill_names(), vec!["review"]);

        update_repo(&fx.store, "Tools").unwrap();

        assert_eq!(fx.head(&mine), fx.head(&fx.author));
        assert_eq!(fx.skill_names(), vec!["plan", "review"]);
        assert!(!fx.status(&mine).can_update, "nothing left to update");
    }

    /// The content hash of an updated skill is read again, so its note shows
    /// as out of date right away; the same skill in another clone is not
    /// touched.
    #[test]
    fn an_update_reads_the_changed_skills_again() {
        let fx = Fx::new();
        let mine = fx.clone("Tools");
        let other = fx.clone("Other");
        let hash_of = |clone: &Path| {
            let path = clone.join("skills/review").to_string_lossy().to_string();
            fx.store
                .get_all_skills()
                .unwrap()
                .into_iter()
                .find(|s| s.central_path == path)
                .unwrap()
                .content_hash
        };
        let before = hash_of(&mine);
        assert!(before.is_some());
        fx.author_pushes(
            "skills/review/SKILL.md",
            &format!("{}\nNew step.\n", skill_md("review")),
            &[&mine, &other],
        );

        update_repo(&fx.store, "Tools").unwrap();

        let after = hash_of(&mine);
        assert_ne!(after, before);
        assert_eq!(
            after,
            content_hash::hash_directory(&mine.join("skills/review")).ok()
        );
        assert_eq!(hash_of(&other), before);

        update_all(&fx.store).unwrap();
        assert_eq!(hash_of(&other), after);
    }

    #[test]
    fn a_changed_file_blocks_the_update_and_stays() {
        let fx = Fx::new();
        let mine = fx.clone("Tools");
        fx.author_pushes("README.md", "author\n", &[&mine]);
        write(&mine, "skills/review/SKILL.md", "mine\n");
        let before = fx.head(&mine);

        let status = fx.status(&mine);
        assert_eq!(update_block(&status), Some(UpdateBlock::Modified(1)));
        assert!(!status.can_update);
        let err = update_repo(&fx.store, "Tools").unwrap_err();

        assert!(err.message.contains("1 file(s)"), "{}", err.message);
        assert_eq!(fx.head(&mine), before);
        assert_eq!(
            fs::read_to_string(mine.join("skills/review/SKILL.md")).unwrap(),
            "mine\n"
        );
    }

    #[test]
    fn only_a_clone_in_the_library_is_updated() {
        let fx = Fx::new();
        fx.clone("Tools");
        let err = update_repo(&fx.store, "../../author").unwrap_err();
        assert_eq!(
            err.kind,
            crate::core::error::ErrorKind::NotFound,
            "{}",
            err.message
        );
    }

    #[test]
    fn a_commit_of_my_own_blocks_the_update() {
        let fx = Fx::new();
        let mine = fx.clone("Tools");
        fx.author_pushes("README.md", "author\n", &[&mine]);
        commit(&mine, "mine.md", "mine\n");
        let before = fx.head(&mine);

        assert_eq!(
            update_block(&fx.status(&mine)),
            Some(UpdateBlock::LocalCommits(1))
        );
        assert!(update_repo(&fx.store, "Tools").is_err());
        assert_eq!(fx.head(&mine), before);
    }

    #[test]
    fn files_git_does_not_track_do_not_block_and_stay() {
        let fx = Fx::new();
        let mine = fx.clone("Tools");
        fx.author_pushes("README.md", "author\n", &[&mine]);
        write(&mine, ".DS_Store", "finder\n");
        write(&mine, "notes/todo.md", "mine\n");

        assert!(fx.status(&mine).can_update);
        update_repo(&fx.store, "Tools").unwrap();

        assert_eq!(fx.head(&mine), fx.head(&fx.author));
        assert_eq!(
            fs::read_to_string(mine.join(".DS_Store")).unwrap(),
            "finder\n"
        );
        assert_eq!(
            fs::read_to_string(mine.join("notes/todo.md")).unwrap(),
            "mine\n"
        );
    }

    #[test]
    fn an_untracked_file_the_author_adds_too_is_refused_and_nothing_changes() {
        let fx = Fx::new();
        let mine = fx.clone("Tools");
        fx.author_pushes("notes.md", "author\n", &[&mine]);
        write(&mine, "notes.md", "mine\n");
        let before = fx.head(&mine);

        assert!(fx.status(&mine).can_update, "git decides this one");
        let err = update_repo(&fx.store, "Tools").unwrap_err();

        assert!(err.message.contains("notes.md"), "{}", err.message);
        assert_eq!(fx.head(&mine), before);
        assert_eq!(fs::read_to_string(mine.join("notes.md")).unwrap(), "mine\n");
    }

    #[test]
    fn a_clone_off_a_tracking_branch_or_mid_operation_is_not_updated() {
        let fx = Fx::new();
        let mine = fx.clone("Tools");
        assert_eq!(update_block(&fx.status(&mine)), Some(UpdateBlock::UpToDate));

        fx.author_pushes("README.md", "author\n", &[&mine]);
        let git_dir = mine.join(".git");
        fs::write(git_dir.join("MERGE_HEAD"), fx.head(&mine)).unwrap();
        assert_eq!(
            update_block(&fx.status(&mine)),
            Some(UpdateBlock::Operation("merge"))
        );
        fs::remove_file(git_dir.join("MERGE_HEAD")).unwrap();

        run(&mine, &["checkout", "-q", "--detach"]);
        assert_eq!(update_block(&fx.status(&mine)), Some(UpdateBlock::Detached));

        run(&mine, &["checkout", "-q", "-b", "local"]);
        assert_eq!(
            update_block(&fx.status(&mine)),
            Some(UpdateBlock::NoUpstream)
        );

        run(&mine, &["checkout", "-q", "main"]);
        run(&fx.author, &["push", "-q", "origin", "HEAD:gone"]);
        run(&mine, &["fetch", "-q"]);
        run(
            &mine,
            &["checkout", "-q", "-b", "follows", "--track", "origin/gone"],
        );
        run(&fx.author, &["push", "-q", "origin", "--delete", "gone"]);
        run(&mine, &["fetch", "-q", "--prune"]);
        assert_eq!(
            update_block(&fx.status(&mine)),
            Some(UpdateBlock::UpstreamGone)
        );

        // Tracking a branch of its own, with no remote to update from.
        let local = fx.clone("Local");
        run(&local, &["remote", "remove", "origin"]);
        run(&local, &["branch", "follows", "--track", "main"]);
        commit(&local, "ahead.md", "1");
        run(&local, &["checkout", "-q", "follows"]);
        let status = fx.status(&local);
        assert_eq!(status.behind, Some(1), "{status:?}");
        assert_eq!(update_block(&status), Some(UpdateBlock::NoUpstream));

        let mut broken = fx.status(&mine);
        broken.error = Some("bad".into());
        assert_eq!(
            update_block(&broken),
            Some(UpdateBlock::Unreadable("bad".into()))
        );
        let mut gone = RepoStatus::default();
        gone.missing = true;
        assert_eq!(update_block(&gone), Some(UpdateBlock::Missing));
    }

    #[test]
    fn updating_all_takes_only_the_clones_that_can_be() {
        let fx = Fx::new();
        let clean = fx.clone("Clean");
        let changed = fx.clone("Changed");
        fx.author_pushes(
            "skills/plan/SKILL.md",
            &skill_md("plan"),
            &[&clean, &changed],
        );
        write(&changed, "skills/review/SKILL.md", "mine\n");
        let before = fx.head(&changed);

        assert_eq!(update_all(&fx.store).unwrap(), vec!["Clean"]);

        assert_eq!(fx.head(&clean), fx.head(&fx.author));
        assert_eq!(fx.head(&changed), before);
        assert!(clean.join("skills/plan/SKILL.md").is_file());
        assert!(
            fx.store
                .get_all_skills()
                .unwrap()
                .iter()
                .any(|s| s.name == "plan" && s.central_path.contains("Clean")),
            "the new skill is recorded"
        );
    }

    #[test]
    fn a_fetch_updates_the_clones_only_when_updates_are_applied_automatically() {
        let fx = Fx::new();
        let mine = fx.clone("Tools");
        commit(&fx.author, "README.md", "author\n");
        run(&fx.author, &["push", "-q"]);
        let before = fx.head(&mine);

        let report = fetch_and_update(&fx.store, true).unwrap();
        assert!(report.tried);
        assert!(report.updated.is_empty());
        assert_eq!(fx.head(&mine), before, "fetched, not updated");
        assert!(fx.status(&mine).can_update);

        fx.store
            .set_setting(skill_auto_updater::SETTING_APPLY, "on")
            .unwrap();
        let report = fetch_and_update(&fx.store, true).unwrap();
        assert_eq!(report.updated, vec!["Tools"]);
        assert_eq!(fx.head(&mine), fx.head(&fx.author));
    }
}

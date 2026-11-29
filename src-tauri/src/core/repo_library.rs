//! Skill repositories the user cloned into the library (`git clone` inside
//! the skills directory).
//!
//! Their skills are recorded with source type [`SOURCE_TYPE_REPO`]. The files
//! belong to the user's clone and are versioned there: the app finds them,
//! records them and deploys them, but must never replace or delete them.
//!
//! Only folders inside a clone are affected. A skill directory that is not in
//! any clone keeps the behaviour it had before this module existed.

use anyhow::Result;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use super::central_repo;
use super::content_hash;
use super::error::AppError;
use super::repo_lock::RepoLock;
use super::skill_metadata;
use super::skill_store::{SkillRecord, SkillStore};
use super::sync_metadata;

/// Source type of a skill that lives inside a clone in the library.
pub const SOURCE_TYPE_REPO: &str = "repo";

/// How deep below the skills directory the scan looks, matching the other
/// library walks (`db_library_is_intact`, `reconcile_skills_index_unlocked`).
const MAX_DEPTH: usize = 6;

/// A clone found in the library.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RepoInfo {
    /// The clone's root directory.
    pub root: PathBuf,
    /// `root` relative to the skills directory, `/`-separated.
    pub rel_path: String,
    /// `origin`'s URL with any embedded credentials removed; `None` without
    /// an `origin` remote.
    pub origin_url: Option<String>,
    /// The checked-out branch; `None` on a detached HEAD.
    pub branch: Option<String>,
}

/// A skill directory inside a clone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSkillDir {
    pub dir: PathBuf,
    /// Index into [`LibraryScan::repos`].
    pub repo: usize,
    /// `dir` relative to its clone's root, `/`-separated; `None` when the
    /// clone's root is itself the skill.
    pub subpath: Option<String>,
}

#[derive(Debug, Default)]
pub struct LibraryScan {
    pub repos: Vec<RepoInfo>,
    pub skills: Vec<RepoSkillDir>,
}

/// What [`sync_repo_skills_unlocked`] changed.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RepoSyncReport {
    pub repos: usize,
    pub added: usize,
    pub converted: usize,
    pub updated: usize,
}

impl RepoSyncReport {
    fn changed(&self) -> bool {
        self.added + self.converted + self.updated > 0
    }
}

/// Hidden entries are never walked: `.git`, the app's `.skills-manager`, the
/// `.<name>.staged-*` / `.<name>.backup-*` folders of an in-flight swap, and a
/// repository's own tool folders such as `.claude/skills`, which configure
/// work on that repository rather than hold library skills.
fn is_hidden(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

/// `.git` is a directory in a normal clone and a file in a worktree or a
/// submodule; both mark a repository root.
pub fn is_repo_root(dir: &Path) -> bool {
    dir.join(".git").symlink_metadata().is_ok()
}

fn rel_string(path: &Path, base: &Path) -> Option<String> {
    let rel = path.strip_prefix(base).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// The clone that holds `path`: the nearest directory from `path` itself up
/// to, but not including, `library_root` that is a repository root. `None`
/// for a path outside the library or not inside any clone. The library root
/// is excluded because a `.git` there belongs to the backup feature, not to a
/// user's clone.
pub fn enclosing_repo_root(path: &Path, library_root: &Path) -> Option<PathBuf> {
    if !path.starts_with(library_root) {
        return None;
    }
    let mut current = Some(path);
    while let Some(dir) = current {
        if dir == library_root {
            return None;
        }
        if is_repo_root(dir) {
            return Some(dir.to_path_buf());
        }
        current = dir.parent();
    }
    None
}

/// Whether `path` lies inside a clone in the current library.
pub fn is_inside_repo(path: &Path) -> bool {
    enclosing_repo_root(path, &central_repo::skills_dir()).is_some()
}

/// Refuse to replace, delete or rewrite `path` when it lies inside a clone.
///
/// The last line of defence for the user's clones, checked where a library
/// folder is actually removed or swapped (the installer, the staged swap
/// behind update / reimport / set-source, and delete), so it holds whatever
/// the source type says and whichever command got there.
pub fn ensure_path_not_in_repo(path: &Path, action: &str) -> Result<(), AppError> {
    let library_root = central_repo::skills_dir();
    match enclosing_repo_root(path, &library_root) {
        Some(root) => Err(AppError::invalid_input(format!(
            "Refusing to {action} {}: it is inside the git repository {}, whose files Skills \
             Manager never changes. Use git in that repository instead.",
            path.display(),
            root.display()
        ))),
        None => Ok(()),
    }
}

/// Refuse a content-replacing operation (update, reimport, set source,
/// relink) on a skill that belongs to a clone, before any work or network
/// access starts.
pub fn ensure_skill_not_in_repo(skill: &SkillRecord, action: &str) -> Result<(), AppError> {
    if skill.source_type == SOURCE_TYPE_REPO {
        return Err(AppError::invalid_input(format!(
            "Cannot {action} '{}': it is a Git project skill, versioned in its own repository. \
             Use git in that repository instead.",
            skill.name
        )));
    }
    ensure_path_not_in_repo(Path::new(&skill.central_path), action)
}

/// Remove `user[:password]@` from a URL so a token pasted into a clone URL is
/// neither stored nor shown. scp-style SSH remotes (`git@host:owner/repo`)
/// carry a user name, not a secret, and are kept as they are.
pub fn strip_url_credentials(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let auth_start = scheme_end + 3;
    let host_end = url[auth_start..]
        .find(['/', '?', '#'])
        .map(|i| auth_start + i)
        .unwrap_or(url.len());
    match url[auth_start..host_end].rfind('@') {
        Some(at) => format!("{}{}", &url[..auth_start], &url[auth_start + at + 1..]),
        None => url.to_string(),
    }
}

fn read_repo_info(root: &Path, library_root: &Path) -> RepoInfo {
    let rel_path = rel_string(root, library_root).unwrap_or_default();
    let Ok(repo) = git2::Repository::open(root) else {
        return RepoInfo {
            root: root.to_path_buf(),
            rel_path,
            origin_url: None,
            branch: None,
        };
    };
    let origin_url = repo
        .find_remote("origin")
        .ok()
        .and_then(|remote| remote.url().map(strip_url_credentials))
        .filter(|url| !url.is_empty());
    // `head()` fails on a branch with no commits yet, so read the symbolic
    // HEAD instead; a detached HEAD has no symbolic target.
    let branch = repo
        .find_reference("HEAD")
        .ok()
        .and_then(|head| head.symbolic_target().map(str::to_string))
        .and_then(|target| target.strip_prefix("refs/heads/").map(str::to_string));
    RepoInfo {
        root: root.to_path_buf(),
        rel_path,
        origin_url,
        branch,
    }
}

/// Find every clone below `library_root` and the skill directories inside
/// them. Read-only. A skill directory's own subfolders are its content, so a
/// nested `SKILL.md` never becomes a second skill. Folders outside any clone
/// are not reported.
pub fn scan_library(library_root: &Path) -> LibraryScan {
    let mut scan = LibraryScan::default();
    let mut walk = WalkDir::new(library_root)
        .min_depth(1)
        .max_depth(MAX_DEPTH)
        .into_iter()
        .filter_entry(|entry| !is_hidden(entry.file_name()));
    while let Some(entry) = walk.next() {
        let Ok(entry) = entry else {
            continue;
        };
        if !entry.file_type().is_dir() {
            continue;
        }
        let dir = entry.path();
        if is_repo_root(dir) {
            scan.repos.push(read_repo_info(dir, library_root));
        }
        if !skill_metadata::is_valid_skill_dir(dir) {
            continue;
        }
        walk.skip_current_dir();
        let Some(root) = enclosing_repo_root(dir, library_root) else {
            continue;
        };
        // Walk order is depth-first, so the clone holding `dir` was pushed
        // before `dir` was reached.
        let Some(repo) = scan.repos.iter().rposition(|r| r.root == root) else {
            continue;
        };
        scan.skills.push(RepoSkillDir {
            dir: dir.to_path_buf(),
            repo,
            subpath: rel_string(dir, &root),
        });
    }
    scan
}

fn skill_name(dir: &Path, parsed: &skill_metadata::SkillMeta) -> String {
    parsed
        .name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| {
            dir.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| "unknown-skill".to_string())
        })
}

/// Record every skill found in a clone. New ones get a `repo` record; an
/// `import` or `local` record already at that path becomes `repo` under the
/// same id, so its presets and tags stay; a `repo` record gets its remote,
/// path and branch refreshed. Records of other source types are left alone.
/// Every change is written to the sync metadata too, or the next reindex
/// would drop it. The caller holds the repo lock.
pub fn sync_repo_skills_unlocked(store: &SkillStore) -> Result<RepoSyncReport> {
    let library_root = central_repo::skills_dir();
    let scan = scan_library(&library_root);
    let mut report = RepoSyncReport {
        repos: scan.repos.len(),
        ..Default::default()
    };
    let now = chrono::Utc::now().timestamp_millis();
    let ignored = read_ignored();

    for found in &scan.skills {
        let repo = &scan.repos[found.repo];
        let central_path = found.dir.to_string_lossy().to_string();
        if rel_string(&found.dir, &library_root)
            .is_some_and(|rel| ignored.contains(&sync_metadata::path_key(&rel)))
        {
            continue;
        }
        match store.get_skill_by_central_path(&central_path)? {
            Some(mut record) => {
                let was = record.source_type.clone();
                match was.as_str() {
                    SOURCE_TYPE_REPO => {}
                    "import" | "local" => record.source_type = SOURCE_TYPE_REPO.to_string(),
                    other => {
                        log::warn!(
                            "repo scan: {central_path} is inside a clone but recorded as '{other}'; leaving it"
                        );
                        continue;
                    }
                }
                let fields_changed = record.source_ref != repo.origin_url
                    || record.source_subpath != found.subpath
                    || record.source_branch != repo.branch;
                if was == SOURCE_TYPE_REPO && !fields_changed {
                    continue;
                }
                record.source_ref = repo.origin_url.clone();
                record.source_ref_resolved = None;
                record.source_subpath = found.subpath.clone();
                record.source_branch = repo.branch.clone();
                record.update_status = "local_only".to_string();
                store.upsert_skill(&record)?;
                if was == SOURCE_TYPE_REPO {
                    report.updated += 1;
                } else {
                    report.converted += 1;
                }
            }
            None => {
                let parsed = skill_metadata::parse_skill_md(&found.dir);
                let record = SkillRecord {
                    id: uuid::Uuid::new_v4().to_string(),
                    name: skill_name(&found.dir, &parsed),
                    description: parsed.description,
                    source_type: SOURCE_TYPE_REPO.to_string(),
                    source_ref: repo.origin_url.clone(),
                    source_ref_resolved: None,
                    source_subpath: found.subpath.clone(),
                    source_branch: repo.branch.clone(),
                    source_revision: None,
                    remote_revision: None,
                    central_path,
                    content_hash: content_hash::hash_directory(&found.dir).ok(),
                    enabled: true,
                    created_at: now,
                    updated_at: now,
                    status: "ok".to_string(),
                    update_status: "local_only".to_string(),
                    last_checked_at: None,
                    last_check_error: None,
                };
                store.insert_skill(&record)?;
                report.added += 1;
            }
        }
    }

    if report.changed() {
        sync_metadata::write_all_from_db_unlocked(store)?;
    }
    Ok(report)
}

// ── Ignored skills ──
//
// Deleting a Git project skill only drops the app's record: the folder stays
// in the clone, so the next scan would record it again. Deleted skills are
// therefore listed here, by path relative to the skills directory, until the
// user un-ignores them. Kept in the sync metadata directory with the other
// library records.

const IGNORED_FILE: &str = "repo-ignored.json";
const IGNORED_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct IgnoredFile {
    schema_version: u32,
    /// Relative paths, `/`-separated, as the user's clone spells them.
    paths: Vec<String>,
}

fn ignored_file_path() -> PathBuf {
    sync_metadata::metadata_dir().join(IGNORED_FILE)
}

fn read_ignored_file() -> IgnoredFile {
    let path = ignored_file_path();
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return IgnoredFile::default(),
        Err(err) => {
            log::warn!("repo scan: cannot read {}: {err}", path.display());
            return IgnoredFile::default();
        }
    };
    // Unreadable means deleted skills come back on the next scan: visible and
    // undoable, never data loss, so it does not stop the scan.
    serde_json::from_str(&raw).unwrap_or_else(|err| {
        log::warn!("repo scan: ignoring corrupt {}: {err}", path.display());
        IgnoredFile::default()
    })
}

/// Path keys (case- and Unicode-folded, as the metadata compares paths) of
/// the ignored skills.
fn read_ignored() -> std::collections::HashSet<String> {
    read_ignored_file()
        .paths
        .iter()
        .map(|p| sync_metadata::path_key(p))
        .collect()
}

fn write_ignored_file(file: &IgnoredFile) -> Result<()> {
    std::fs::create_dir_all(sync_metadata::metadata_dir())?;
    sync_metadata::atomic_write_json(&ignored_file_path(), file)
}

/// Keep the scan from recording the skill at `dir` again. The caller holds
/// the repo lock.
pub fn ignore_skill_dir_unlocked(dir: &Path) -> Result<()> {
    let rel = rel_string(dir, &central_repo::skills_dir())
        .ok_or_else(|| anyhow::anyhow!("{} is not inside the library", dir.display()))?;
    let mut file = read_ignored_file();
    let key = sync_metadata::path_key(&rel);
    if file.paths.iter().any(|p| sync_metadata::path_key(p) == key) {
        return Ok(());
    }
    file.schema_version = IGNORED_SCHEMA_VERSION;
    file.paths.push(rel);
    file.paths.sort();
    write_ignored_file(&file)
}

/// A skill the user removed from the app, whose folder stays in its clone.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct IgnoredRepoSkill {
    /// Relative to the skills directory.
    pub path: String,
    /// Whether the folder is still there.
    pub exists: bool,
}

pub fn list_ignored() -> Vec<IgnoredRepoSkill> {
    let root = central_repo::skills_dir();
    read_ignored_file()
        .paths
        .into_iter()
        .map(|path| IgnoredRepoSkill {
            exists: skill_metadata::is_valid_skill_dir(&root.join(&path)),
            path,
        })
        .collect()
}

/// Take `path` off the ignore list and scan, so the skill is recorded again
/// at once. `false` if it was not listed.
pub fn unignore_and_rescan(store: &SkillStore, path: &str) -> Result<(bool, RepoSyncReport)> {
    let _lock = RepoLock::acquire_foreground("un-ignore library skill")?;
    let mut file = read_ignored_file();
    let key = sync_metadata::path_key(path);
    let before = file.paths.len();
    file.paths.retain(|p| sync_metadata::path_key(p) != key);
    let removed = file.paths.len() != before;
    if removed {
        file.schema_version = IGNORED_SCHEMA_VERSION;
        write_ignored_file(&file)?;
    }
    Ok((removed, sync_repo_skills_unlocked(store)?))
}

/// [`sync_repo_skills_unlocked`] under the repo lock, for startup, the CLI
/// and a manual rescan.
pub fn sync_repo_skills(store: &SkillStore) -> Result<RepoSyncReport> {
    let _lock = RepoLock::acquire_foreground("scan library repositories")?;
    sync_repo_skills_unlocked(store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::MutexGuard;
    use tempfile::{TempDir, tempdir};

    struct Library {
        _lock: MutexGuard<'static, ()>,
        _tmp: TempDir,
        base: PathBuf,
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
            let base = tmp.path().join("base");
            central_repo::set_test_base_dir_override(Some(base.clone()));
            fs::create_dir_all(central_repo::skills_dir()).unwrap();
            let store = SkillStore::new(&base.join("test.db")).unwrap();
            Library {
                _lock: lock,
                _tmp: tmp,
                base,
                store,
            }
        }

        /// Reopen the database the way a new launch does, then reindex.
        fn relaunch(&mut self) {
            self.store = SkillStore::new(&self.base.join("test.db")).unwrap();
            sync_metadata::reindex_from_metadata_unlocked(&self.store).unwrap();
            sync_repo_skills_unlocked(&self.store).unwrap();
        }

        fn skill_at(&self, dir: &Path) -> Option<SkillRecord> {
            self.store
                .get_skill_by_central_path(&dir.to_string_lossy())
                .unwrap()
        }
    }

    fn clone_at(rel: &str, origin: Option<&str>) -> PathBuf {
        let root = central_repo::skills_dir().join(rel);
        fs::create_dir_all(&root).unwrap();
        let repo = git2::Repository::init(&root).unwrap();
        repo.set_head("refs/heads/main").unwrap();
        if let Some(url) = origin {
            repo.remote("origin", url).unwrap();
        }
        root
    }

    fn write_skill(dir: &Path, name: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
    }

    fn import_record(id: &str, dir: &Path) -> SkillRecord {
        SkillRecord {
            id: id.to_string(),
            name: id.to_string(),
            description: None,
            source_type: "import".to_string(),
            source_ref: Some(dir.to_string_lossy().to_string()),
            source_ref_resolved: None,
            source_subpath: None,
            source_branch: None,
            source_revision: None,
            remote_revision: None,
            central_path: dir.to_string_lossy().to_string(),
            content_hash: None,
            enabled: true,
            created_at: 1,
            updated_at: 1,
            status: "ok".to_string(),
            update_status: "local_only".to_string(),
            last_checked_at: None,
            last_check_error: None,
        }
    }

    #[test]
    fn enclosing_repo_root_stops_below_the_library_root() {
        let tmp = tempdir().unwrap();
        let library = tmp.path().join("skills");
        let clone = library.join("skills-ios");
        fs::create_dir_all(clone.join(".git")).unwrap();
        fs::create_dir_all(clone.join("a/b")).unwrap();
        fs::create_dir_all(library.join("plain")).unwrap();

        assert_eq!(
            enclosing_repo_root(&clone.join("a/b"), &library),
            Some(clone.clone())
        );
        assert_eq!(enclosing_repo_root(&clone, &library), Some(clone.clone()));
        assert_eq!(enclosing_repo_root(&library.join("plain"), &library), None);
        // A `.git` at the library root is the backup repository, not a clone.
        fs::create_dir_all(library.join(".git")).unwrap();
        assert_eq!(enclosing_repo_root(&library.join("plain"), &library), None);
        assert_eq!(enclosing_repo_root(tmp.path(), &library), None);
    }

    #[test]
    fn a_git_file_marks_a_worktree_or_submodule_root() {
        let tmp = tempdir().unwrap();
        let library = tmp.path().join("skills");
        let worktree = library.join("wt");
        fs::create_dir_all(worktree.join("s")).unwrap();
        fs::write(worktree.join(".git"), "gitdir: /elsewhere\n").unwrap();
        assert_eq!(
            enclosing_repo_root(&worktree.join("s"), &library),
            Some(worktree)
        );
    }

    #[test]
    fn strip_url_credentials_drops_userinfo_only() {
        assert_eq!(
            strip_url_credentials("https://user:ghp_secret@github.com/me/skills.git"),
            "https://github.com/me/skills.git"
        );
        assert_eq!(
            strip_url_credentials("https://ghp_secret@github.com/me/skills.git"),
            "https://github.com/me/skills.git"
        );
        assert_eq!(
            strip_url_credentials("https://github.com/me/a@b.git"),
            "https://github.com/me/a@b.git"
        );
        assert_eq!(
            strip_url_credentials("git@github.com:me/skills.git"),
            "git@github.com:me/skills.git"
        );
        assert_eq!(
            strip_url_credentials("ssh://git@github.com/me/skills.git"),
            "ssh://github.com/me/skills.git"
        );
    }

    #[test]
    fn scan_finds_skills_in_clones_and_nothing_else() {
        let _lib = Library::new();
        let root = central_repo::skills_dir();
        let ios = clone_at(
            "skills-ios",
            Some("https://tok@github.com/me/skills-ios.git"),
        );
        write_skill(&ios.join("swiftui-review"), "swiftui-review");
        // Nested SKILL.md inside a skill is content, not a second skill.
        write_skill(&ios.join("swiftui-review/examples/inner"), "inner");
        // A repository's own tool folder is hidden and skipped.
        write_skill(&ios.join(".claude/skills/repo-tool"), "repo-tool");
        // A skill grouped one level down.
        write_skill(&ios.join("group/deep-skill"), "deep-skill");
        // A clone whose root is the skill.
        let single = clone_at("single", None);
        write_skill(&single, "single");
        // Not in any clone: not reported.
        write_skill(&root.join("installed"), "installed");

        let scan = scan_library(&root);
        let mut found: Vec<(String, Option<String>)> = scan
            .skills
            .iter()
            .map(|s| (scan.repos[s.repo].rel_path.clone(), s.subpath.clone()))
            .collect();
        found.sort();
        assert_eq!(
            found,
            vec![
                ("single".to_string(), None),
                (
                    "skills-ios".to_string(),
                    Some("group/deep-skill".to_string())
                ),
                ("skills-ios".to_string(), Some("swiftui-review".to_string())),
            ]
        );
        let ios_info = scan
            .repos
            .iter()
            .find(|r| r.rel_path == "skills-ios")
            .unwrap();
        assert_eq!(
            ios_info.origin_url.as_deref(),
            Some("https://github.com/me/skills-ios.git")
        );
        assert_eq!(ios_info.branch.as_deref(), Some("main"));
        let single_info = scan.repos.iter().find(|r| r.rel_path == "single").unwrap();
        assert_eq!(single_info.origin_url, None);
    }

    fn metadata_source_type(id: &str) -> String {
        let raw = fs::read_to_string(
            sync_metadata::metadata_dir()
                .join("skills")
                .join(format!("{id}.json")),
        )
        .unwrap();
        let meta: sync_metadata::SkillMetaFile = serde_json::from_str(&raw).unwrap();
        meta.source.source_type
    }

    #[test]
    fn repo_skills_are_recorded_and_survive_a_relaunch() {
        let mut lib = Library::new();
        // An existing library: metadata is present, so the next launch's
        // reindex deletes any record it does not list.
        sync_metadata::write_all_from_db_unlocked(&lib.store).unwrap();
        let ios = clone_at("skills-ios", Some("https://github.com/me/skills-ios.git"));
        let skill = ios.join("swiftui-review");
        write_skill(&skill, "swiftui-review");

        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(report.added, 1);
        let record = lib.skill_at(&skill).unwrap();
        assert_eq!(record.source_type, SOURCE_TYPE_REPO);
        assert_eq!(
            record.source_ref.as_deref(),
            Some("https://github.com/me/skills-ios.git")
        );
        assert_eq!(record.source_subpath.as_deref(), Some("swiftui-review"));
        assert_eq!(record.source_branch.as_deref(), Some("main"));

        // Without the metadata write, the reindex drops the new record.
        lib.relaunch();
        let after = lib.skill_at(&skill).unwrap();
        assert_eq!(after.id, record.id);
        assert_eq!(after.source_type, SOURCE_TYPE_REPO);
        assert_eq!(after.source_ref, record.source_ref);

        // A second scan of an unchanged library changes nothing.
        assert_eq!(
            sync_repo_skills_unlocked(&lib.store).unwrap(),
            RepoSyncReport {
                repos: 1,
                ..Default::default()
            }
        );
    }

    #[test]
    fn an_imported_record_in_a_clone_becomes_repo_and_keeps_its_id_and_tags() {
        let mut lib = Library::new();
        let ios = clone_at("skills-ios", None);
        let skill = ios.join("swiftui-review");
        write_skill(&skill, "swiftui-review");
        lib.store
            .insert_skill(&import_record("kept-id", &skill))
            .unwrap();
        lib.store
            .set_tags_for_skill("kept-id", &["ios".to_string()])
            .unwrap();
        sync_metadata::write_all_from_db_unlocked(&lib.store).unwrap();

        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(report.converted, 1);
        assert_eq!(report.added, 0);
        assert_eq!(metadata_source_type("kept-id"), SOURCE_TYPE_REPO);

        lib.relaunch();
        let record = lib.skill_at(&skill).unwrap();
        assert_eq!(record.id, "kept-id");
        assert_eq!(record.source_type, SOURCE_TYPE_REPO);
        assert_eq!(record.source_subpath.as_deref(), Some("swiftui-review"));
        assert_eq!(
            lib.store.get_tags_map().unwrap().remove("kept-id"),
            Some(vec!["ios".to_string()])
        );
    }

    #[test]
    fn a_branch_switch_is_picked_up_by_the_next_scan() {
        let lib = Library::new();
        let ios = clone_at("skills-ios", None);
        let skill = ios.join("swiftui-review");
        write_skill(&skill, "swiftui-review");
        sync_repo_skills_unlocked(&lib.store).unwrap();

        git2::Repository::open(&ios)
            .unwrap()
            .set_head("refs/heads/feature")
            .unwrap();
        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(report.updated, 1);
        assert_eq!(
            lib.skill_at(&skill).unwrap().source_branch.as_deref(),
            Some("feature")
        );
    }

    #[test]
    fn skills_outside_clones_and_other_source_types_are_left_alone() {
        let lib = Library::new();
        let root = central_repo::skills_dir();
        let plain = root.join("installed");
        write_skill(&plain, "installed");
        let ios = clone_at("skills-ios", None);
        let git_skill = ios.join("from-git");
        write_skill(&git_skill, "from-git");
        let mut git_record = import_record("git-id", &git_skill);
        git_record.source_type = "git".to_string();
        lib.store.insert_skill(&git_record).unwrap();

        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(report.added + report.converted + report.updated, 0);
        assert!(lib.skill_at(&plain).is_none());
        assert_eq!(lib.skill_at(&git_skill).unwrap().source_type, "git");
    }
}

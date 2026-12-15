//! "Move into my repo" (§7.1 step 4): copy skills from a trial clone into
//! one of the user's own clones, with the user's changes, record where they
//! came from in that clone's `.skill-sources.json`, and point the app's
//! deployments at the copy. The skill's record moves with it, so its presets
//! and tags do too; the trial clone is only read, and the scan lists its
//! folder again as a new skill, marked as moved. The app never commits: the
//! copy shows as uncommitted in the user's clone.

use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::State;

use crate::commands::repo_adopt::{folders_in, join_folder};
use crate::core::audit_log::AuditDraft;
use crate::core::error::AppError;
use crate::core::repo_library::{FolderProblem, LibraryRepo};
use crate::core::repo_lock::RepoLock;
use crate::core::skill_sources::{self, OriginProblem, SkillSource, SourceEntry};
use crate::core::skill_store::{SkillRecord, SkillStore};
use crate::core::{
    central_repo, content_hash, repo_library, skill_metadata, sync_engine, sync_metadata,
};

/// Why a skill cannot be moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum MoveRefusal {
    /// Not a skill in a Git repo of the library.
    NotRepoSkill,
    /// Its folder is not on disk.
    Missing,
    /// Its clone has no remote to record as the source.
    NoRemote { repo: String },
    /// Its clone has no commit to record as the source.
    NoCommit { repo: String },
    /// Already moved; `to` is the copy, relative to the skills directory.
    AlreadyMoved { to: String },
    /// Another library skill deploys under this name, which covers two
    /// selected skills of one name.
    SameName { path: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveSkillPreview {
    pub id: String,
    pub name: String,
    /// The skill's clone, relative to the skills directory; `""` when there
    /// is none.
    pub repo: String,
    pub refusal: Option<MoveRefusal>,
}

/// A clone the skills can go into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MoveTarget {
    /// Relative to the skills directory.
    pub repo: String,
    /// The folders that already hold skills (`""`: the clone itself), the
    /// default first. A new folder can be typed too.
    pub folders: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveToRepoPreview {
    pub skills: Vec<MoveSkillPreview>,
    pub targets: Vec<MoveTarget>,
}

/// Whether the movable skills can go into `folder` of a clone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MoveFolderCheck {
    pub problem: Option<FolderProblem>,
    /// The skill names already taken there.
    pub taken: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MovedSkill {
    pub id: String,
    pub name: String,
    /// The copy, relative to the skills directory.
    pub to: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MoveToRepoResult {
    pub moved: Vec<MovedSkill>,
}

/// A skill that can be moved.
struct Movable {
    record: SkillRecord,
    /// The folder name it deploys under, which the copy keeps.
    name: String,
    /// Its clone's root.
    root: PathBuf,
    source: SkillSource,
}

/// The skill folder the author's (`url_key`, folder) went to, for every
/// clone on disk.
fn moved_map(repos: &[LibraryRepo]) -> HashMap<(String, String), String> {
    let roots: Vec<PathBuf> = repos
        .iter()
        .filter(|repo| !repo.missing)
        .map(|repo| PathBuf::from(&repo.root))
        .collect();
    skill_sources::moved_map(&central_repo::skills_dir(), &roots)
}

/// Where each Git repo skill in `library` was moved to, by id.
pub fn moved_skills(library: &[SkillRecord]) -> HashMap<String, String> {
    let moved = moved_map(&repo_library::list_repos());
    if moved.is_empty() {
        return HashMap::new();
    }
    library
        .iter()
        .filter(|record| record.source_type == repo_library::SOURCE_TYPE_REPO)
        .filter_map(|record| {
            let url = record.source_ref.as_deref()?;
            let key = (
                skill_sources::url_key(url),
                record.source_subpath.clone().unwrap_or_default(),
            );
            moved.get(&key).map(|to| (record.id.clone(), to.clone()))
        })
        .collect()
}

fn deploy_name(record: &SkillRecord) -> String {
    sync_engine::target_dir_name(Path::new(&record.central_path), &record.name)
}

fn movable(
    record: &SkillRecord,
    library: &[SkillRecord],
    moved: &HashMap<(String, String), String>,
) -> Result<Movable, MoveRefusal> {
    if record.source_type != repo_library::SOURCE_TYPE_REPO {
        return Err(MoveRefusal::NotRepoSkill);
    }
    let library_root = central_repo::skills_dir();
    let dir = Path::new(&record.central_path);
    if !dir.is_dir() {
        return Err(MoveRefusal::Missing);
    }
    let root =
        repo_library::enclosing_repo_root(dir, &library_root).ok_or(MoveRefusal::NotRepoSkill)?;
    let repo = repo_library::rel_string(&root, &library_root).unwrap_or_default();
    let sub = repo_library::rel_string(dir, &root).unwrap_or_default();
    let source = skill_sources::origin_of(&root, &sub).map_err(|problem| match problem {
        OriginProblem::NoRemote => MoveRefusal::NoRemote { repo: repo.clone() },
        OriginProblem::NoCommit => MoveRefusal::NoCommit { repo: repo.clone() },
    })?;
    if let Some(to) = moved.get(&(skill_sources::url_key(&source.url), sub)) {
        return Err(MoveRefusal::AlreadyMoved { to: to.clone() });
    }
    let name = deploy_name(record);
    if let Some(other) = library
        .iter()
        .find(|other| other.id != record.id && deploy_name(other).eq_ignore_ascii_case(&name))
    {
        return Err(MoveRefusal::SameName {
            path: other.central_path.clone(),
        });
    }
    Ok(Movable {
        record: record.clone(),
        name,
        root,
        source,
    })
}

/// A selected skill, movable or why not.
type Assessed = (SkillRecord, Result<Movable, MoveRefusal>);

/// Each selected skill, in the order given.
fn assess(
    store: &SkillStore,
    library: &[SkillRecord],
    repos: &[LibraryRepo],
    skill_ids: &[String],
) -> Result<Vec<Assessed>, AppError> {
    let moved = moved_map(repos);
    let mut out = Vec::new();
    for id in skill_ids {
        let record = store
            .get_skill_by_id(id)
            .map_err(AppError::db)?
            .ok_or_else(|| AppError::not_found(format!("Skill {id} not found")))?;
        let result = movable(&record, library, &moved);
        out.push((record, result));
    }
    Ok(out)
}

fn has_skills(root: &Path, library: &[SkillRecord]) -> bool {
    library
        .iter()
        .any(|record| Path::new(&record.central_path).starts_with(root))
}

/// The clones the skills from `from` (clone roots) can go into.
fn targets(repos: &[LibraryRepo], library: &[SkillRecord], from: &[PathBuf]) -> Vec<MoveTarget> {
    let library_root = central_repo::skills_dir();
    repos
        .iter()
        .filter(|repo| !repo.missing)
        .filter_map(|repo| {
            let root = PathBuf::from(&repo.root);
            if from.contains(&root) {
                return None;
            }
            let has = has_skills(&root, library);
            let folders = folders_in(&root, library)?
                .into_iter()
                .filter(|folder| {
                    repo_library::folder_problem(&library_root, &root, folder, has).is_none()
                })
                .collect();
            Some(MoveTarget {
                repo: repo.rel_path.clone(),
                folders,
            })
        })
        .collect()
}

pub fn preview_move_to_repo_internal(
    store: &SkillStore,
    skill_ids: &[String],
) -> Result<MoveToRepoPreview, AppError> {
    let library = store.get_all_skills().map_err(AppError::db)?;
    let repos = repo_library::list_repos();
    let assessed = assess(store, &library, &repos, skill_ids)?;
    let from: Vec<PathBuf> = assessed
        .iter()
        .filter_map(|(_, result)| result.as_ref().ok().map(|m| m.root.clone()))
        .collect();
    let skills = assessed
        .into_iter()
        .map(|(record, result)| {
            let library_root = central_repo::skills_dir();
            let repo =
                repo_library::enclosing_repo_root(Path::new(&record.central_path), &library_root)
                    .and_then(|root| repo_library::rel_string(&root, &library_root))
                    .unwrap_or_default();
            MoveSkillPreview {
                name: deploy_name(&record),
                id: record.id,
                repo,
                refusal: result.err(),
            }
        })
        .collect();
    Ok(MoveToRepoPreview {
        skills,
        targets: targets(&repos, &library, &from),
    })
}

/// The `names` already taken in `parent`. A library record there would
/// share its name and is refused before this.
fn taken_in(parent: &Path, names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| std::fs::symlink_metadata(parent.join(name)).is_ok())
        .cloned()
        .collect()
}

/// The clone `repo` the movable skills go into, or why it cannot be one.
fn target_root(
    repos: &[LibraryRepo],
    library: &[SkillRecord],
    from: &[PathBuf],
    repo: &str,
) -> Result<PathBuf, AppError> {
    targets(repos, library, from)
        .into_iter()
        .find(|target| target.repo == repo)
        .map(|target| central_repo::skills_dir().join(target.repo))
        .ok_or_else(|| AppError::invalid_input(format!("{repo} cannot take these skills")))
}

pub fn check_move_folder_internal(
    store: &SkillStore,
    skill_ids: &[String],
    repo: &str,
    folder: &str,
) -> Result<MoveFolderCheck, AppError> {
    let library = store.get_all_skills().map_err(AppError::db)?;
    let repos = repo_library::list_repos();
    let movables: Vec<Movable> = assess(store, &library, &repos, skill_ids)?
        .into_iter()
        .filter_map(|(_, result)| result.ok())
        .collect();
    let from: Vec<PathBuf> = movables.iter().map(|m| m.root.clone()).collect();
    let root = target_root(&repos, &library, &from, repo)?;
    let problem = repo_library::folder_problem(
        &central_repo::skills_dir(),
        &root,
        folder,
        has_skills(&root, &library),
    );
    let taken = if problem.is_some() {
        Vec::new()
    } else {
        let names: Vec<String> = movables.iter().map(|m| m.name.clone()).collect();
        taken_in(&join_folder(&root, folder), &names)
    };
    Ok(MoveFolderCheck { problem, taken })
}

fn describe_refusal(name: &str, refusal: &MoveRefusal) -> String {
    match refusal {
        MoveRefusal::NotRepoSkill => format!("{name} is not a skill in a Git repo"),
        MoveRefusal::Missing => format!("The folder of {name} is missing"),
        MoveRefusal::NoRemote { repo } => format!("{repo} has no remote to record"),
        MoveRefusal::NoCommit { repo } => format!("{repo} has no commit to record"),
        MoveRefusal::AlreadyMoved { to } => format!("{name} was already moved to {to}"),
        MoveRefusal::SameName { path } => {
            format!("The library already has a skill named {name}: {path}")
        }
    }
}

fn describe_problem(folder: &str, problem: &FolderProblem) -> String {
    match problem {
        FolderProblem::Invalid => format!("\"{folder}\" is not a folder path"),
        FolderProblem::OutsideStandard { dirs } => format!(
            "\"{folder}\" is outside the folders this repo keeps skills in: {}",
            dirs.join(", ")
        ),
        FolderProblem::WouldHideOthers { dir } => format!(
            "\"{folder}\" is in {dir}; the app would then look only there and leave out the repo's other skills"
        ),
        FolderProblem::Hidden => format!("\"{folder}\" is hidden; the app does not look there"),
        FolderProblem::TooDeep => format!("\"{folder}\" is deeper than the app looks"),
        FolderProblem::InsideSkill { path } => {
            format!("\"{folder}\" is inside {path}, a skill or another repository")
        }
    }
}

/// What has been done so far, undone in reverse when a later step fails.
#[derive(Default)]
struct Undo {
    /// Folders made for the copies, deepest first.
    made_dirs: Vec<PathBuf>,
    copies: Vec<PathBuf>,
    /// The clone's sources file before it was written: `Some(None)` when
    /// there was none.
    sources: Option<(PathBuf, Option<Vec<u8>>)>,
    /// Records as they were before they moved.
    records: Vec<SkillRecord>,
    /// (link, where it pointed, where it points now)
    links: Vec<(PathBuf, PathBuf, PathBuf)>,
}

impl Undo {
    fn run(self, store: &SkillStore) {
        for (link, before, now) in self.links.iter().rev() {
            if !repo_library::repoint_link(link, now, before) {
                log::error!(
                    "move to repo: cannot point {} back at {}",
                    link.display(),
                    before.display()
                );
            }
        }
        for record in self.records.iter().rev() {
            // A scan may already have recorded the trial folder anew.
            if let Ok(Some(other)) = store.get_skill_by_central_path(&record.central_path) {
                if other.id != record.id {
                    if let Err(err) = store.delete_skill(&other.id) {
                        log::warn!("move to repo: cannot remove the record {}: {err}", other.id);
                    }
                }
            }
            if let Err(err) = store.upsert_skill(record) {
                log::error!(
                    "move to repo: cannot restore the record {}: {err}",
                    record.id
                );
            }
        }
        if let Some((path, before)) = &self.sources {
            let restored = match before {
                Some(bytes) => std::fs::write(path, bytes),
                None => std::fs::remove_file(path),
            };
            if let Err(err) = restored {
                log::error!("move to repo: cannot restore {}: {err}", path.display());
            }
        }
        for copy in self.copies.iter().rev() {
            if let Err(err) = std::fs::remove_dir_all(copy) {
                log::warn!("move to repo: cannot remove {}: {err}", copy.display());
            }
        }
        for dir in &self.made_dirs {
            let _ = std::fs::remove_dir(dir);
        }
        if let Err(err) = sync_metadata::write_all_from_db_unlocked(store) {
            log::warn!("move to repo: cannot rewrite the metadata: {err}");
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Make the move fail once the records have moved and the scan has
    /// recorded the trial folders anew, to test the undo.
    static FAIL_AFTER_SCAN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn move_skills_to_repo_internal(
    store: &SkillStore,
    skill_ids: &[String],
    repo: &str,
    folder: &str,
) -> Result<MoveToRepoResult, AppError> {
    if skill_ids.is_empty() {
        return Err(AppError::invalid_input("No skill to move"));
    }
    // Checked again under the lock: the preview the user saw may be stale.
    let _lock = RepoLock::acquire_foreground("move skills into a repo").map_err(AppError::io)?;
    let library = store.get_all_skills().map_err(AppError::db)?;
    let repos = repo_library::list_repos();
    let mut movables = Vec::new();
    for (record, result) in assess(store, &library, &repos, skill_ids)? {
        match result {
            Ok(movable) => movables.push(movable),
            Err(refusal) => {
                return Err(AppError::invalid_input(describe_refusal(
                    &deploy_name(&record),
                    &refusal,
                )));
            }
        }
    }
    let from: Vec<PathBuf> = movables.iter().map(|m| m.root.clone()).collect();
    let root = target_root(&repos, &library, &from, repo)?;
    if let Some(problem) = repo_library::folder_problem(
        &central_repo::skills_dir(),
        &root,
        folder,
        has_skills(&root, &library),
    ) {
        return Err(AppError::invalid_input(describe_problem(folder, &problem)));
    }
    let parent = join_folder(&root, folder);
    let names: Vec<String> = movables.iter().map(|m| m.name.clone()).collect();
    let taken = taken_in(&parent, &names);
    if !taken.is_empty() {
        return Err(AppError::invalid_input(format!(
            "{} already holds {}",
            parent.display(),
            taken.join(", ")
        )));
    }
    // Read before anything is written: a file that cannot be read must not
    // be written over.
    let sources = skill_sources::read(&root).map_err(|err| AppError::io(format!("{err:#}")))?;
    let target = repos
        .iter()
        .find(|r| r.rel_path == repo)
        .cloned()
        .ok_or_else(|| AppError::not_found(format!("No clone {repo} in the library")))?;

    let mut undo = Undo::default();
    match carry_out(
        store, &movables, &root, &parent, &target, sources, &mut undo,
    ) {
        Ok(result) => Ok(result),
        Err(err) => {
            undo.run(store);
            Err(err)
        }
    }
}

fn carry_out(
    store: &SkillStore,
    movables: &[Movable],
    root: &Path,
    parent: &Path,
    target: &LibraryRepo,
    mut sources: skill_sources::SourcesFile,
    undo: &mut Undo,
) -> Result<MoveToRepoResult, AppError> {
    let library_root = central_repo::skills_dir();
    crate::core::file_watcher::mute_self_writes(root);
    let mut dir = parent.to_path_buf();
    while !dir.exists() && dir.starts_with(root) {
        undo.made_dirs.push(dir.clone());
        let Some(up) = dir.parent() else { break };
        dir = up.to_path_buf();
    }
    std::fs::create_dir_all(parent)?;

    let mut copies = Vec::new();
    for movable in movables {
        let from = Path::new(&movable.record.central_path);
        let files = skill_sources::skill_files(&movable.root, &movable.source.path)
            .map_err(|err| AppError::io(format!("{err:#}")))?;
        // A hidden name the scan skips until the copy is complete and checked.
        let staged = parent.join(format!(".{}.moving-{}", movable.name, std::process::id()));
        let copied = skill_sources::copy_files(from, &files, &staged)
            .map_err(|err| AppError::io(format!("{err:#}")))
            .and_then(|()| {
                if skill_metadata::is_valid_skill_dir(&staged) {
                    Ok(())
                } else {
                    Err(AppError::invalid_input(format!(
                        "SKILL.md of {} is not among the files git sees: it is ignored or deleted",
                        movable.name
                    )))
                }
            });
        if let Err(err) = copied {
            let _ = std::fs::remove_dir_all(&staged);
            return Err(err);
        }
        let dest = parent.join(&movable.name);
        if let Err(err) = std::fs::rename(&staged, &dest) {
            let _ = std::fs::remove_dir_all(&staged);
            return Err(AppError::io(err));
        }
        undo.copies.push(dest.clone());
        let path = repo_library::rel_string(&dest, root).unwrap_or_default();
        sources.put(SourceEntry {
            path: path.clone(),
            source: movable.source.clone(),
        });
        copies.push((dest, path));
    }

    let sources_path = skill_sources::sources_path(root);
    undo.sources = Some((sources_path.clone(), std::fs::read(&sources_path).ok()));
    skill_sources::write(root, &sources).map_err(|err| AppError::io(format!("{err:#}")))?;

    let now = chrono::Utc::now().timestamp_millis();
    for (movable, (dest, path)) in movables.iter().zip(&copies) {
        let before = movable.record.clone();
        let from = PathBuf::from(&before.central_path);
        for link in repo_library::deployment_link_paths(store, &before).map_err(AppError::db)? {
            crate::core::file_watcher::mute_self_writes(&link);
            if repo_library::repoint_link(&link, &from, dest) {
                undo.links.push((link, from.clone(), dest.clone()));
            }
        }
        let mut record = before.clone();
        record.central_path = dest.to_string_lossy().to_string();
        record.source_ref = target.origin_url.clone();
        record.source_ref_resolved = None;
        record.source_subpath = Some(path.clone());
        record.source_branch = target.branch.clone();
        record.content_hash = content_hash::hash_directory(dest).ok();
        record.status = "ok".to_string();
        record.updated_at = now;
        store.upsert_skill(&record).map_err(AppError::db)?;
        undo.records.push(before);
    }
    sync_metadata::write_all_from_db_unlocked(store).map_err(AppError::io)?;
    repo_library::sync_repo_skills_unlocked(store).map_err(AppError::io)?;
    #[cfg(test)]
    if FAIL_AFTER_SCAN.with(|fail| fail.replace(false)) {
        return Err(AppError::io("injected failure"));
    }

    let mut moved = Vec::new();
    for (movable, (dest, _)) in movables.iter().zip(&copies) {
        let id = &movable.record.id;
        let now_at = store
            .get_skill_by_id(id)
            .map_err(AppError::db)?
            .map(|record| PathBuf::from(record.central_path));
        if now_at.as_deref() != Some(dest.as_path()) {
            return Err(AppError::io(format!(
                "The record of {} did not stay at {}",
                movable.name,
                dest.display()
            )));
        }
        let to = repo_library::rel_string(dest, &library_root).unwrap_or_default();
        store.log_audit(
            AuditDraft::new("move")
                .skill(id.clone(), movable.record.name.clone())
                .detail(format!(
                    "moved from {} into {to}; the trial copy stays",
                    movable.record.central_path
                ))
                .ok(),
        );
        moved.push(MovedSkill {
            id: id.clone(),
            name: movable.name.clone(),
            to,
        });
    }
    Ok(MoveToRepoResult { moved })
}

#[tauri::command]
pub async fn preview_move_to_repo(
    store: State<'_, Arc<SkillStore>>,
    skill_ids: Vec<String>,
) -> Result<MoveToRepoPreview, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || preview_move_to_repo_internal(&store, &skill_ids))
        .await?
}

#[tauri::command]
pub async fn check_move_folder(
    store: State<'_, Arc<SkillStore>>,
    skill_ids: Vec<String>,
    repo: String,
    folder: String,
) -> Result<MoveFolderCheck, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        check_move_folder_internal(&store, &skill_ids, &repo, &folder)
    })
    .await?
}

#[tauri::command]
pub async fn move_skills_to_repo(
    store: State<'_, Arc<SkillStore>>,
    skill_ids: Vec<String>,
    repo: String,
    folder: String,
) -> Result<MoveToRepoResult, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        move_skills_to_repo_internal(&store, &skill_ids, &repo, &folder)
    })
    .await?
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::commands::projects::add_project_internal;
    use crate::core::skill_store::{ScenarioRecord, SkillTargetRecord};
    use std::fs;
    use std::process::Command;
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

    fn write_skill(dir: &Path, name: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: d\n---\n"),
        )
        .unwrap();
    }

    struct Fx {
        _guard: std::sync::MutexGuard<'static, ()>,
        tmp: TempDir,
        store: SkillStore,
        project: PathBuf,
        /// The author's repository, outside the library.
        author: PathBuf,
        /// The trial clone of it, in the library.
        trial: PathBuf,
        /// The user's own clone, in the library.
        mine: PathBuf,
    }

    impl Drop for Fx {
        fn drop(&mut self) {
            central_repo::set_test_base_dir_override(None);
        }
    }

    impl Fx {
        /// An author repository with `skills/loop`, `skills/define` and
        /// `skills/review`, its trial clone `demo`, and the user's
        /// `me/my-skills` with `android/review-android`; a project where
        /// Claude Code counts as installed.
        fn new() -> Self {
            let guard = central_repo::test_base_dir_lock();
            let tmp = tempdir().unwrap();
            central_repo::set_test_base_dir_override(Some(tmp.path().join("center")));
            let skills = central_repo::skills_dir();
            fs::create_dir_all(&skills).unwrap();
            let store = SkillStore::new(&tmp.path().join("skills.db")).unwrap();
            let global = tmp.path().join("global/claude_code");
            store
                .set_setting(
                    "custom_tool_paths",
                    &serde_json::json!({ "claude_code": global.to_string_lossy() }).to_string(),
                )
                .unwrap();
            let project = tmp.path().join("app");
            fs::create_dir_all(&project).unwrap();
            add_project_internal(&store, project.to_string_lossy().to_string()).unwrap();
            let project = dunce::canonicalize(&project).unwrap();

            let author = tmp.path().join("author");
            fs::create_dir_all(&author).unwrap();
            run(&author, &["init", "-q", "-b", "main"]);
            for name in ["loop", "define"] {
                write_skill(&author.join("skills").join(name), name);
            }
            run(&author, &["add", "-A"]);
            run(&author, &["commit", "-qm", "author"]);
            let trial = skills.join("demo");
            run(&skills, &["clone", "-q", author.to_str().unwrap(), "demo"]);

            let mine = skills.join("me/my-skills");
            fs::create_dir_all(&mine).unwrap();
            run(&mine, &["init", "-q", "-b", "main"]);
            run(
                &mine,
                &[
                    "remote",
                    "add",
                    "origin",
                    "https://github.com/me/my-skills.git",
                ],
            );
            write_skill(&mine.join("android/review-android"), "review-android");
            run(&mine, &["add", "-A"]);
            run(&mine, &["commit", "-qm", "mine"]);
            repo_library::sync_repo_skills_unlocked(&store).unwrap();
            Fx {
                _guard: guard,
                tmp,
                store,
                project,
                author,
                trial,
                mine,
            }
        }

        fn record_at(&self, dir: &Path) -> Option<SkillRecord> {
            self.store
                .get_skill_by_central_path(&dir.to_string_lossy())
                .unwrap()
        }

        fn id_of(&self, dir: &Path) -> String {
            self.record_at(dir).unwrap().id
        }

        fn loop_dir(&self) -> PathBuf {
            self.trial.join("skills/loop")
        }

        /// Deploy the skill at `dir` to the project and to Claude Code, as
        /// links, with a tag and a preset.
        fn deploy(&self, dir: &Path) -> (PathBuf, PathBuf) {
            let id = self.id_of(dir);
            let in_project = self.project.join(".claude/skills/loop");
            fs::create_dir_all(in_project.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(dir, &in_project).unwrap();
            let global = self.tmp.path().join("global/claude_code/loop");
            fs::create_dir_all(global.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(dir, &global).unwrap();
            self.store
                .insert_target(&SkillTargetRecord {
                    id: "t1".into(),
                    skill_id: id.clone(),
                    tool: "claude_code".into(),
                    target_path: global.to_string_lossy().to_string(),
                    mode: "symlink".into(),
                    status: "ok".into(),
                    synced_at: None,
                    last_error: None,
                    source_hash: None,
                })
                .unwrap();
            self.store.set_tags_for_skill(&id, &["ios".into()]).unwrap();
            self.store
                .insert_scenario(&ScenarioRecord {
                    id: "p1".into(),
                    name: "Preset".into(),
                    description: None,
                    icon: None,
                    sort_order: 0,
                    created_at: 0,
                    updated_at: 0,
                })
                .unwrap();
            self.store.add_skill_to_scenario("p1", &id).unwrap();
            (in_project, global)
        }

        fn move_to(&self, ids: &[String], folder: &str) -> Result<MoveToRepoResult, AppError> {
            move_skills_to_repo_internal(&self.store, ids, "me/my-skills", folder)
        }

        fn status(&self, dir: &Path) -> String {
            run(dir, &["status", "--porcelain", "--untracked-files=all"])
        }
    }

    fn refusal(preview: &MoveToRepoPreview, id: &str) -> Option<MoveRefusal> {
        preview
            .skills
            .iter()
            .find(|skill| skill.id == id)
            .unwrap()
            .refusal
            .clone()
    }

    #[test]
    fn a_trial_skill_moves_with_my_changes_and_its_deployments() {
        let fx = Fx::new();
        let from = fx.loop_dir();
        let id = fx.id_of(&from);
        let (in_project, global) = fx.deploy(&from);
        fs::write(from.join("SKILL.md"), "---\nname: loop\n---\n## My note\n").unwrap();
        fs::create_dir_all(from.join("rules")).unwrap();
        fs::write(from.join("rules/mine.md"), "mine").unwrap();
        fs::write(fx.trial.join(".git/info/exclude"), "*.log\n").unwrap();
        fs::write(from.join("debug.log"), "ignored").unwrap();
        let trial_before = fx.status(&fx.trial);
        let author_head = run(&fx.author, &["rev-parse", "HEAD"]);

        let result = fx.move_to(std::slice::from_ref(&id), "ios").unwrap();

        let dest = fx.mine.join("ios/loop");
        assert_eq!(result.moved.len(), 1);
        assert_eq!(result.moved[0].to, "me/my-skills/ios/loop");
        assert_eq!(
            fs::read_to_string(dest.join("SKILL.md")).unwrap(),
            "---\nname: loop\n---\n## My note\n"
        );
        assert_eq!(
            fs::read_to_string(dest.join("rules/mine.md")).unwrap(),
            "mine"
        );
        assert!(!dest.join("debug.log").exists(), "git ignores it");
        // The trial clone is only read.
        assert_eq!(fx.status(&fx.trial), trial_before);
        assert!(from.join("debug.log").exists());

        let sources = skill_sources::read(&fx.mine).unwrap();
        assert_eq!(
            sources.skills,
            [SourceEntry {
                path: "ios/loop".into(),
                source: SkillSource {
                    url: fx.author.to_string_lossy().to_string(),
                    branch: Some("main".into()),
                    commit: author_head,
                    path: "skills/loop".into(),
                },
            }]
        );
        assert_eq!(
            fx.status(&fx.mine),
            "?? .skill-sources.json\n?? ios/loop/SKILL.md\n?? ios/loop/rules/mine.md"
        );

        // The record moved, with its tag, preset and deployments.
        let record = fx.store.get_skill_by_id(&id).unwrap().unwrap();
        assert_eq!(Path::new(&record.central_path), dest);
        assert_eq!(
            record.source_ref.as_deref(),
            Some("https://github.com/me/my-skills.git")
        );
        assert_eq!(record.source_subpath.as_deref(), Some("ios/loop"));
        assert_eq!(fx.store.get_tags_map().unwrap()[&id], ["ios"]);
        assert_eq!(fx.store.get_scenarios_for_skill(&id).unwrap(), ["p1"]);
        assert_eq!(fs::read_link(&in_project).unwrap(), dest);
        assert_eq!(fs::read_link(&global).unwrap(), dest);
        assert_eq!(fx.store.get_targets_for_skill(&id).unwrap().len(), 1);

        // The trial folder is a new skill, marked as moved, and cannot move again.
        let trial = fx.record_at(&from).unwrap();
        assert_ne!(trial.id, id);
        assert!(
            fx.store
                .get_scenarios_for_skill(&trial.id)
                .unwrap()
                .is_empty()
        );
        let library = fx.store.get_all_skills().unwrap();
        let moved = moved_skills(&library);
        assert_eq!(
            moved.get(&trial.id).map(String::as_str),
            Some("me/my-skills/ios/loop")
        );
        assert_eq!(moved.len(), 1);
        let preview =
            preview_move_to_repo_internal(&fx.store, std::slice::from_ref(&trial.id)).unwrap();
        assert_eq!(
            refusal(&preview, &trial.id),
            Some(MoveRefusal::AlreadyMoved {
                to: "me/my-skills/ios/loop".into()
            })
        );
        assert!(fx.move_to(&[trial.id], "ios").is_err());
    }

    #[test]
    fn more_skills_go_into_an_existing_folder_and_the_sources_file_keeps_its_entries() {
        let fx = Fx::new();
        let first = fx.id_of(&fx.loop_dir());
        fx.move_to(&[first], "android").unwrap();
        let second = fx.id_of(&fx.trial.join("skills/define"));
        fx.move_to(&[second], "android").unwrap();
        let paths: Vec<String> = skill_sources::read(&fx.mine)
            .unwrap()
            .skills
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert_eq!(paths, ["android/define", "android/loop"]);
    }

    #[test]
    fn several_skills_move_at_once() {
        let fx = Fx::new();
        let ids = vec![
            fx.id_of(&fx.loop_dir()),
            fx.id_of(&fx.trial.join("skills/define")),
        ];
        let result = fx.move_to(&ids, "").unwrap();
        let to: Vec<&str> = result.moved.iter().map(|m| m.to.as_str()).collect();
        assert_eq!(to, ["me/my-skills/loop", "me/my-skills/define"]);
        assert_eq!(skill_sources::read(&fx.mine).unwrap().skills.len(), 2);
    }

    #[test]
    fn preview_lists_why_a_skill_cannot_move_and_where_it_can_go() {
        let fx = Fx::new();
        // A second clone of the author with the same skills, and one without a remote.
        let skills = central_repo::skills_dir();
        run(
            &skills,
            &["clone", "-q", fx.author.to_str().unwrap(), "fork"],
        );
        let bare = skills.join("bare");
        fs::create_dir_all(&bare).unwrap();
        run(&bare, &["init", "-q", "-b", "main"]);
        write_skill(&bare.join("solo"), "solo");
        run(&bare, &["add", "-A"]);
        run(&bare, &["commit", "-qm", "solo"]);
        let empty = skills.join("empty");
        fs::create_dir_all(&empty).unwrap();
        run(&empty, &["init", "-q", "-b", "main"]);
        write_skill(&empty.join("fresh"), "fresh");
        repo_library::sync_repo_skills_unlocked(&fx.store).unwrap();

        let looped = fx.id_of(&fx.loop_dir());
        let solo = fx.id_of(&bare.join("solo"));
        let fresh = fx.id_of(&empty.join("fresh"));
        let mine = fx.id_of(&fx.mine.join("android/review-android"));
        let preview = preview_move_to_repo_internal(
            &fx.store,
            &[looped.clone(), solo.clone(), fresh.clone(), mine.clone()],
        )
        .unwrap();
        assert_eq!(
            refusal(&preview, &looped),
            Some(MoveRefusal::SameName {
                path: skills
                    .join("fork/skills/loop")
                    .to_string_lossy()
                    .to_string()
            })
        );
        assert_eq!(
            refusal(&preview, &solo),
            Some(MoveRefusal::NoRemote {
                repo: "bare".into()
            })
        );
        assert_eq!(
            refusal(&preview, &fresh),
            Some(MoveRefusal::NoCommit {
                repo: "empty".into()
            })
        );
        assert_eq!(refusal(&preview, &mine), None);
        // Not into the clone it is in.
        let repos: Vec<&str> = preview.targets.iter().map(|t| t.repo.as_str()).collect();
        assert_eq!(repos, ["bare", "demo", "empty", "fork"]);
    }

    #[test]
    fn targets_offer_the_folders_that_hold_skills_but_not_the_source_clone() {
        let fx = Fx::new();
        let define = fx.id_of(&fx.trial.join("skills/define"));
        let preview = preview_move_to_repo_internal(&fx.store, &[define]).unwrap();
        assert_eq!(
            preview.targets,
            [MoveTarget {
                repo: "me/my-skills".into(),
                folders: vec!["android".into()],
            }]
        );
    }

    #[test]
    fn targets_leave_out_folders_the_scan_would_not_reach() {
        let fx = Fx::new();
        // Now the clone keeps skills in `skills/`; `android/` keeps its record
        // but is left out of the scan.
        write_skill(&fx.mine.join("skills/ios/x"), "x");
        run(&fx.mine, &["add", "-A"]);
        run(&fx.mine, &["commit", "-qm", "x"]);
        repo_library::sync_repo_skills_unlocked(&fx.store).unwrap();
        assert!(
            fx.record_at(&fx.mine.join("android/review-android"))
                .is_some()
        );
        let define = fx.id_of(&fx.trial.join("skills/define"));
        let preview = preview_move_to_repo_internal(&fx.store, &[define]).unwrap();
        assert_eq!(preview.targets[0].folders, ["skills/ios"]);
    }

    #[test]
    fn a_skill_whose_skill_md_git_does_not_see_is_not_copied() {
        let fx = Fx::new();
        let id = fx.id_of(&fx.loop_dir());
        fs::remove_file(fx.loop_dir().join("SKILL.md")).unwrap();
        fs::write(fx.loop_dir().join("notes.md"), "n").unwrap();
        let err = fx.move_to(std::slice::from_ref(&id), "ios").unwrap_err();
        assert!(err.to_string().contains("SKILL.md"), "{err}");
        assert!(!fx.mine.join("ios").exists());
    }

    /// After a move the trial copy is not deployed from the trial clone, so it
    /// does not clash with the user's copy in a preset (as the library agrees).
    #[test]
    fn a_moved_trial_skill_takes_no_folder_in_a_preset() {
        let fx = Fx::new();
        let moving = fx.id_of(&fx.loop_dir());
        fx.move_to(std::slice::from_ref(&moving), "ios").unwrap();
        // The record moves with the skill; the trial clone's folder gets one
        // of its own, marked as moved.
        let copy = fx.id_of(&fx.mine.join("ios/loop"));
        let trial = fx.id_of(&fx.loop_dir());
        assert_ne!(copy, trial);
        assert!(moved_skills(&fx.store.get_all_skills().unwrap()).contains_key(&trial));
        fx.store
            .insert_scenario(&crate::core::skill_store::ScenarioRecord {
                id: "p".into(),
                name: "P".into(),
                description: None,
                icon: None,
                sort_order: 0,
                created_at: 1,
                updated_at: 1,
            })
            .unwrap();
        crate::commands::presets::set_preset_skills_internal(&fx.store, "p", &[copy, trial], true)
            .expect("only the user's copy deploys to loop/");
    }

    /// A note goes with the skill into the user's repository, and its file
    /// names the new place; the trial folder's new record has none.
    #[test]
    fn a_note_follows_the_skill_into_my_repo() {
        let fx = Fx::new();
        let moving = fx.id_of(&fx.loop_dir());
        crate::commands::skills::set_skill_note_internal(&fx.store, &moving, "loops").unwrap();

        fx.move_to(std::slice::from_ref(&moving), "ios").unwrap();

        let copy_dir = fx.mine.join("ios/loop");
        let copy = fx.id_of(&copy_dir);
        assert_eq!(copy, moving);
        assert_eq!(fx.store.get_note(&copy).unwrap().unwrap().body, "loops");
        assert_eq!(fx.store.get_note(&fx.id_of(&fx.loop_dir())).unwrap(), None);
        let place = copy_dir
            .strip_prefix(central_repo::skills_dir())
            .unwrap()
            .to_string_lossy()
            .to_string();
        let file = central_repo::skills_dir().join(format!(".skills-manager/notes/{copy}.md"));
        assert!(
            fs::read_to_string(file)
                .unwrap()
                .contains(&format!("skill: {place}\n")),
            "{place}"
        );
    }

    #[test]
    fn only_git_repo_skills_are_marked_as_moved() {
        let fx = Fx::new();
        let id = fx.id_of(&fx.loop_dir());
        fx.move_to(std::slice::from_ref(&id), "ios").unwrap();
        // The same skill installed from the author's repository, not cloned.
        let mut installed = fx.record_at(&fx.loop_dir()).unwrap();
        installed.id = "installed".into();
        installed.source_type = "git".into();
        installed.central_path = central_repo::skills_dir()
            .join("loop-installed")
            .to_string_lossy()
            .to_string();
        let library = vec![installed];
        assert!(moved_skills(&library).is_empty());
    }

    #[test]
    fn a_local_skill_is_not_a_repo_skill() {
        let fx = Fx::new();
        let dir = central_repo::skills_dir().join("plain");
        write_skill(&dir, "plain");
        let mut record = fx.record_at(&fx.loop_dir()).unwrap();
        record.id = "local".into();
        record.name = "plain".into();
        record.source_type = "local".into();
        record.central_path = dir.to_string_lossy().to_string();
        fx.store.insert_skill(&record).unwrap();
        let preview = preview_move_to_repo_internal(&fx.store, &["local".into()]).unwrap();
        assert_eq!(refusal(&preview, "local"), Some(MoveRefusal::NotRepoSkill));
    }

    #[test]
    fn folder_check_reports_problems_and_taken_names() {
        let fx = Fx::new();
        let id = fx.id_of(&fx.loop_dir());
        let check = |folder: &str| {
            check_move_folder_internal(&fx.store, std::slice::from_ref(&id), "me/my-skills", folder)
                .unwrap()
        };
        assert_eq!(
            check("ios"),
            MoveFolderCheck {
                problem: None,
                taken: Vec::new()
            }
        );
        assert_eq!(
            check("skills").problem,
            Some(FolderProblem::WouldHideOthers {
                dir: "skills".into()
            })
        );
        fs::create_dir_all(fx.mine.join("ios/loop")).unwrap();
        assert_eq!(check("ios").taken, ["loop"]);
        let err = fx.move_to(std::slice::from_ref(&id), "ios").unwrap_err();
        assert!(err.to_string().contains("already holds loop"), "{err}");
        let err = fx.move_to(std::slice::from_ref(&id), "skills").unwrap_err();
        assert!(err.to_string().contains("leave out"), "{err}");
        assert!(check_move_folder_internal(&fx.store, &[id], "demo", "").is_err());
        assert!(!fx.mine.join(skill_sources::SOURCES_FILE).exists());
    }

    #[test]
    fn a_broken_sources_file_stops_the_move_before_anything_is_copied() {
        let fx = Fx::new();
        let id = fx.id_of(&fx.loop_dir());
        fs::write(fx.mine.join(skill_sources::SOURCES_FILE), "{ broken").unwrap();
        let err = fx.move_to(std::slice::from_ref(&id), "ios").unwrap_err();
        assert!(
            err.to_string().contains("not a valid sources file"),
            "{err}"
        );
        assert!(!fx.mine.join("ios").exists());
        assert_eq!(
            fs::read_to_string(fx.mine.join(skill_sources::SOURCES_FILE)).unwrap(),
            "{ broken"
        );
        assert_eq!(fx.record_at(&fx.loop_dir()).unwrap().id, id);
    }

    #[test]
    fn a_failure_after_the_scan_puts_everything_back() {
        let fx = Fx::new();
        let from = fx.loop_dir();
        let id = fx.id_of(&from);
        let (in_project, global) = fx.deploy(&from);
        let mut existing = skill_sources::SourcesFile::default();
        existing.put(SourceEntry {
            path: "android/review-android".into(),
            source: SkillSource {
                url: "https://example.com/x".into(),
                branch: None,
                commit: "c".into(),
                path: "review".into(),
            },
        });
        skill_sources::write(&fx.mine, &existing).unwrap();
        let sources_before = fs::read(fx.mine.join(skill_sources::SOURCES_FILE)).unwrap();
        let count = fx.store.get_all_skills().unwrap().len();

        FAIL_AFTER_SCAN.with(|fail| fail.set(true));
        let err = fx
            .move_to(std::slice::from_ref(&id), "ios/new")
            .unwrap_err();
        assert!(err.to_string().contains("injected"), "{err}");

        assert!(!fx.mine.join("ios").exists(), "the made folders go too");
        assert_eq!(
            fs::read(fx.mine.join(skill_sources::SOURCES_FILE)).unwrap(),
            sources_before
        );
        assert_eq!(fx.record_at(&from).unwrap().id, id);
        assert_eq!(fx.store.get_all_skills().unwrap().len(), count);
        assert_eq!(fs::read_link(&in_project).unwrap(), from);
        assert_eq!(fs::read_link(&global).unwrap(), from);
        assert_eq!(fx.store.get_scenarios_for_skill(&id).unwrap(), ["p1"]);
        assert_eq!(fx.status(&fx.mine), "?? .skill-sources.json");
    }

    #[test]
    fn a_failure_without_a_sources_file_leaves_none() {
        let fx = Fx::new();
        let id = fx.id_of(&fx.loop_dir());
        FAIL_AFTER_SCAN.with(|fail| fail.set(true));
        fx.move_to(std::slice::from_ref(&id), "ios").unwrap_err();
        assert_eq!(fx.status(&fx.mine), "");
    }
}

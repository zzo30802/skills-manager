//! "Add to Git Repo": move a skill that exists only in a project into one of
//! the user's clones in the library, and leave a link where it was (GNU Stow's
//! `--adopt`). The app never commits; the new folder shows as uncommitted.
//!
//! Also "Replace with link", for a project folder of its own named like a Git
//! repo skill: the folder goes to the Trash and a link to the skill takes its
//! place.

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::State;

use crate::commands::projects::{
    ProjectDeployState, agent_skill_configs, apply_project_deploy, ensure_safe_skill_relative_path,
    ensure_workspace_path_exists, find_best_center_match, get_project_record,
    is_unlinked_copy_of_repo_skill, map_to_group_key, plan_project_deploy, read_workspace_skills,
};
use crate::core::audit_log::AuditDraft;
use crate::core::error::AppError;
use crate::core::project_scanner::ProjectSkillInfo;
use crate::core::repo_lock::RepoLock;
use crate::core::skill_store::{ProjectRecord, SkillRecord, SkillStore};
use crate::core::{
    central_repo, content_hash, repo_library, repo_status, sync_engine, sync_metadata,
};

/// Why a project skill cannot be added to any repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum AddToRepoRefusal {
    /// A copy in the project is already a library skill (or a copy of one).
    InLibrary { path: String },
    /// A copy is a link, not a folder of its own.
    NotAFolder { path: String },
    /// The copies for different agents hold different content.
    CopiesDiffer { paths: Vec<String> },
    /// A copy holds a `.git`: it would land as a repository inside the clone.
    HasGit { path: String },
    /// A library skill already deploys under this name.
    SameName { path: String },
}

/// One clone the skill can go into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AddToRepoTarget {
    /// Relative to the skills directory.
    pub repo: String,
    /// Where in the clone it can go, relative to the clone (`""` for the
    /// clone itself), the default first. More than one only when the clone's
    /// skills sit in several folders.
    pub folders: Vec<String>,
    /// The folders that already hold something of this name.
    pub taken: Vec<String>,
    /// The clone itself is one skill, so it cannot hold another.
    pub whole_repo_skill: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AddToRepoPreview {
    /// The folder name, which the skill keeps in the clone.
    pub name: String,
    /// The agents with a copy in the project.
    pub agents: Vec<String>,
    pub refusal: Option<AddToRepoRefusal>,
    /// Copies the project's own git tracks: it would commit a link to a path
    /// on this computer instead.
    pub tracked_by_project: Vec<String>,
    pub targets: Vec<AddToRepoTarget>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AddToRepoResult {
    pub skill_id: String,
    pub central_path: String,
    /// Moved-aside originals that could not be deleted after the links were
    /// in place.
    pub leftovers: Vec<String>,
}

/// The copies of the skill at `relative_path` in the project, one per agent
/// folder that has it.
fn copies_of(
    store: &SkillStore,
    project: &ProjectRecord,
    relative_path: &str,
) -> Result<Vec<ProjectSkillInfo>, AppError> {
    let key = relative_path.to_lowercase();
    let copies: Vec<ProjectSkillInfo> = read_workspace_skills(project, &agent_skill_configs(store))
        .into_iter()
        .filter(|skill| skill.relative_path.to_lowercase() == key)
        .collect();
    if copies.is_empty() {
        return Err(AppError::not_found("Skill not found in workspace"));
    }
    Ok(copies)
}

fn has_git(dir: &Path) -> bool {
    walkdir::WalkDir::new(dir)
        .into_iter()
        .flatten()
        .any(|entry| entry.file_name() == ".git")
}

fn refusal_for(
    copies: &[ProjectSkillInfo],
    name: &str,
    library: &[SkillRecord],
) -> Result<Option<AddToRepoRefusal>, AppError> {
    for copy in copies {
        let path = Path::new(&copy.path);
        if std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Ok(Some(AddToRepoRefusal::NotAFolder {
                path: copy.path.clone(),
            }));
        }
        if find_best_center_match(copy, library).is_some() {
            return Ok(Some(AddToRepoRefusal::InLibrary {
                path: copy.path.clone(),
            }));
        }
        if has_git(path) {
            return Ok(Some(AddToRepoRefusal::HasGit {
                path: copy.path.clone(),
            }));
        }
    }
    let mut hashes = Vec::new();
    for copy in copies {
        hashes.push(content_hash::hash_directory(Path::new(&copy.path)).map_err(AppError::io)?);
    }
    if hashes.iter().any(|hash| hash != &hashes[0]) {
        return Ok(Some(AddToRepoRefusal::CopiesDiffer {
            paths: copies.iter().map(|copy| copy.path.clone()).collect(),
        }));
    }
    if let Some(other) = library.iter().find(|record| {
        sync_engine::target_dir_name(Path::new(&record.central_path), &record.name)
            .eq_ignore_ascii_case(name)
    }) {
        return Ok(Some(AddToRepoRefusal::SameName {
            path: other.central_path.clone(),
        }));
    }
    Ok(None)
}

/// Where a new skill goes in the clone at `root`: the folder its skills are
/// in when they share one, a choice of their folders and the clone itself
/// when they do not, the clone itself when it has none. `None` when the clone
/// is one skill.
pub(crate) fn folders_in(root: &Path, library: &[SkillRecord]) -> Option<Vec<String>> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for record in library {
        let Ok(rel) = Path::new(&record.central_path).strip_prefix(root) else {
            continue;
        };
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect();
        if parts.is_empty() {
            return None;
        }
        let folder = parts[..parts.len() - 1].join("/");
        match counts.iter_mut().find(|(f, _)| *f == folder) {
            Some((_, n)) => *n += 1,
            None => counts.push((folder, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut folders: Vec<String> = counts.into_iter().map(|(folder, _)| folder).collect();
    if folders.len() != 1 && !folders.iter().any(String::is_empty) {
        folders.push(String::new());
    }
    Some(folders)
}

pub(crate) fn join_folder(root: &Path, folder: &str) -> PathBuf {
    folder
        .split('/')
        .filter(|part| !part.is_empty())
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

fn targets_for(name: &str, library: &[SkillRecord]) -> Vec<AddToRepoTarget> {
    let skills_dir = central_repo::skills_dir();
    repo_library::list_repos()
        .into_iter()
        .filter(|repo| !repo.missing)
        .map(|repo| {
            let root = skills_dir.join(&repo.rel_path);
            let folders = folders_in(&root, library);
            let taken = folders
                .iter()
                .flatten()
                .filter(|folder| {
                    std::fs::symlink_metadata(join_folder(&root, folder).join(name)).is_ok()
                })
                .cloned()
                .collect();
            AddToRepoTarget {
                repo: repo.rel_path,
                whole_repo_skill: folders.is_none(),
                folders: folders.unwrap_or_default(),
                taken,
            }
        })
        .collect()
}

fn name_of(copies: &[ProjectSkillInfo]) -> String {
    copies[0].dir_name.clone()
}

fn agents_of(copies: &[ProjectSkillInfo]) -> Vec<String> {
    let mut agents: Vec<String> = copies.iter().map(|copy| copy.agent.clone()).collect();
    agents.sort();
    agents.dedup();
    agents
}

pub fn preview_add_to_repo_internal(
    store: &SkillStore,
    project_id: &str,
    skill_relative_path: &str,
) -> Result<AddToRepoPreview, AppError> {
    ensure_safe_skill_relative_path(skill_relative_path)?;
    let project = get_project_record(store, project_id)?;
    ensure_workspace_path_exists(&project)?;
    let copies = copies_of(store, &project, skill_relative_path)?;
    let library = store.get_all_skills().map_err(AppError::db)?;
    let name = name_of(&copies);
    Ok(AddToRepoPreview {
        refusal: refusal_for(&copies, &name, &library)?,
        agents: agents_of(&copies),
        tracked_by_project: copies
            .iter()
            .filter(|copy| repo_status::tracked_by_git(Path::new(&copy.path)))
            .map(|copy| copy.path.clone())
            .collect(),
        targets: targets_for(&name, &library),
        name,
    })
}

fn describe(refusal: &AddToRepoRefusal) -> String {
    match refusal {
        AddToRepoRefusal::InLibrary { path } => format!("{path} is already in the library"),
        AddToRepoRefusal::NotAFolder { path } => format!("{path} is a link, not a folder"),
        AddToRepoRefusal::CopiesDiffer { paths } => {
            format!("The copies differ: {}", paths.join(", "))
        }
        AddToRepoRefusal::HasGit { path } => format!("{path} holds a .git"),
        AddToRepoRefusal::SameName { path } => {
            format!("The library already has a skill of this name: {path}")
        }
    }
}

/// What has been done so far, to undo in reverse when a later step fails.
#[derive(Default)]
struct Undo {
    dest: Option<PathBuf>,
    reignore: bool,
    recorded: Option<String>,
    /// (where a copy was, where it was moved aside)
    moved: Vec<(PathBuf, PathBuf)>,
    /// Links made where a copy was, and deployments to more agents.
    linked: Vec<PathBuf>,
}

impl Undo {
    fn run(self, store: &SkillStore) {
        let dest = self.dest.clone();
        let is_ours = |path: &Path| -> bool {
            let Some(dest) = dest.as_deref() else {
                return false;
            };
            match std::fs::symlink_metadata(path) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    std::fs::read_link(path).ok().as_deref() == Some(dest)
                }
                _ => false,
            }
        };
        for link in self.linked.iter().rev() {
            if is_ours(link) {
                if let Err(err) = std::fs::remove_file(link) {
                    log::warn!("add to repo: cannot remove {}: {err}", link.display());
                }
            }
        }
        for (original, aside) in self.moved.iter().rev() {
            if std::fs::symlink_metadata(original).is_err() {
                if let Err(err) = std::fs::rename(aside, original) {
                    log::error!(
                        "add to repo: cannot move {} back to {}: {err}",
                        aside.display(),
                        original.display()
                    );
                }
            }
        }
        if let Some(dest) = &self.dest {
            if let Err(err) = std::fs::remove_dir_all(dest) {
                log::warn!("add to repo: cannot remove {}: {err}", dest.display());
            }
            if self.reignore {
                if let Err(err) = repo_library::ignore_skill_dir_unlocked(dest) {
                    log::warn!("add to repo: cannot ignore {} again: {err}", dest.display());
                }
            }
        }
        if let Some(id) = &self.recorded {
            if let Err(err) = store.delete_skill(id) {
                log::warn!("add to repo: cannot remove the record {id}: {err}");
            }
            if let Err(err) = sync_metadata::write_all_from_db_unlocked(store) {
                log::warn!("add to repo: cannot rewrite the metadata: {err}");
            }
        }
    }
}

/// Where to move the copy at `original` aside to: next to the agent's
/// skills folder, so nothing reads it as a skill meanwhile.
fn aside_path(original: &Path, name: &str) -> Result<PathBuf, AppError> {
    let parent = original
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| AppError::invalid_input("The skills folder has no parent"))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    Ok(parent.join(format!(
        ".{name}.adding-to-repo-{}-{stamp}",
        std::process::id()
    )))
}

#[cfg(test)]
thread_local! {
    /// Make the add fail once its links are in place, to test the undo.
    static FAIL_AFTER_LINKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn add_project_skill_to_repo_internal(
    store: &SkillStore,
    project_id: &str,
    skill_relative_path: &str,
    repo: &str,
    folder: &str,
    agents: &[String],
) -> Result<AddToRepoResult, AppError> {
    ensure_safe_skill_relative_path(skill_relative_path)?;
    let project = get_project_record(store, project_id)?;
    ensure_workspace_path_exists(&project)?;
    // Checked again under the lock: the preview the user saw may be stale.
    let _lock = RepoLock::acquire_foreground("add project skill to repo").map_err(AppError::io)?;
    let copies = copies_of(store, &project, skill_relative_path)?;
    let library = store.get_all_skills().map_err(AppError::db)?;
    let name = name_of(&copies);
    if let Some(refusal) = refusal_for(&copies, &name, &library)? {
        return Err(AppError::invalid_input(describe(&refusal)));
    }
    let target = targets_for(&name, &library)
        .into_iter()
        .find(|target| target.repo == repo)
        .ok_or_else(|| AppError::not_found(format!("No clone {repo} in the library")))?;
    if target.whole_repo_skill {
        return Err(AppError::invalid_input(format!(
            "{repo} is one skill and cannot hold another"
        )));
    }
    if !target.folders.iter().any(|f| f == folder) {
        return Err(AppError::invalid_input(format!(
            "\"{folder}\" is not a folder of {repo} that holds skills"
        )));
    }
    let root = central_repo::skills_dir().join(repo);
    let dest = join_folder(&root, folder).join(&name);
    if std::fs::symlink_metadata(&dest).is_ok() {
        return Err(AppError::invalid_input(format!(
            "{} already exists",
            dest.display()
        )));
    }
    let held: Vec<String> = agents_of(&copies);
    let mut extra: Vec<String> = Vec::new();
    for agent in agents {
        let key = map_to_group_key(store, &project, agent.clone());
        if !held.contains(&key) && !extra.contains(&key) {
            extra.push(key);
        }
    }

    let mut undo = Undo::default();
    match move_in(store, project_id, &copies, &name, &dest, &extra, &mut undo) {
        Ok(result) => Ok(result),
        Err(err) => {
            undo.run(store);
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn move_in(
    store: &SkillStore,
    project_id: &str,
    copies: &[ProjectSkillInfo],
    name: &str,
    dest: &Path,
    extra: &[String],
    undo: &mut Undo,
) -> Result<AddToRepoResult, AppError> {
    let source = Path::new(&copies[0].path);
    let hash = content_hash::hash_directory(source).map_err(AppError::io)?;
    let parent = dest
        .parent()
        .ok_or_else(|| AppError::invalid_input("No folder to add the skill to"))?;
    // A hidden name the scan skips until the copy is complete and checked.
    let staged = parent.join(format!(".{name}.staged-{}", std::process::id()));
    let copied = central_repo::copy_dir_recursive(source, &staged)
        .and_then(|()| content_hash::hash_directory(&staged));
    match copied {
        Ok(copy_hash) if copy_hash == hash => {}
        Ok(_) => {
            let _ = std::fs::remove_dir_all(&staged);
            return Err(AppError::io(
                "The copy in the clone does not match the original",
            ));
        }
        Err(err) => {
            let _ = std::fs::remove_dir_all(&staged);
            return Err(AppError::io(err));
        }
    }
    if let Err(err) = std::fs::rename(&staged, dest) {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(AppError::io(err));
    }
    undo.dest = Some(dest.to_path_buf());

    let library_root = central_repo::skills_dir();
    if let Some(rel) = repo_library::rel_string(dest, &library_root) {
        undo.reignore = repo_library::unignore_unlocked(&rel).map_err(AppError::io)?;
    }
    repo_library::sync_repo_skills_unlocked(store).map_err(AppError::io)?;
    let record = store
        .get_all_skills()
        .map_err(AppError::db)?
        .into_iter()
        .find(|record| Path::new(&record.central_path) == dest)
        .ok_or_else(|| AppError::io("The skill was not recorded after the scan"))?;
    undo.recorded = Some(record.id.clone());

    let plan = if extra.is_empty() {
        Vec::new()
    } else {
        plan_project_deploy(store, project_id, std::slice::from_ref(&record.id), extra)?
    };
    if let Some(blocked) = plan
        .iter()
        .find(|target| target.state != ProjectDeployState::Create)
    {
        return Err(AppError::invalid_input(format!(
            "Something is already at {} for {}",
            blocked.path, blocked.agent
        )));
    }

    for copy in copies {
        let original = PathBuf::from(&copy.path);
        let aside = aside_path(&original, name)?;
        std::fs::rename(&original, &aside)?;
        undo.moved.push((original.clone(), aside));
        crate::core::file_watcher::mute_self_writes(&original);
        #[cfg(unix)]
        std::os::unix::fs::symlink(dest, &original)?;
        undo.linked.push(original);
    }
    undo.linked
        .extend(plan.iter().map(|target| PathBuf::from(&target.path)));
    apply_project_deploy(store, &plan)?;
    #[cfg(test)]
    if FAIL_AFTER_LINKS.with(|fail| fail.replace(false)) {
        return Err(AppError::io("injected failure"));
    }

    let mut leftovers = Vec::new();
    for (_, aside) in std::mem::take(&mut undo.moved) {
        if let Err(err) = std::fs::remove_dir_all(&aside) {
            log::warn!("add to repo: cannot remove {}: {err}", aside.display());
            leftovers.push(aside.to_string_lossy().to_string());
        }
    }
    store.log_audit(
        AuditDraft::new("import")
            .skill(record.id.clone(), record.name.clone())
            .detail(format!(
                "added to a git repository from project copy {}",
                copies[0].path
            ))
            .ok(),
    );
    Ok(AddToRepoResult {
        skill_id: record.id,
        central_path: record.central_path,
        leftovers,
    })
}

#[cfg(test)]
thread_local! {
    /// Where tests send what would go to the Trash, so a run never fills the
    /// user's real one.
    static TEST_TRASH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Move `path` to the Trash, where Finder's "Put Back" returns it.
fn move_to_trash(path: &Path) -> Result<(), AppError> {
    #[cfg(test)]
    {
        let trash = TEST_TRASH
            .with(|dir| dir.borrow().clone())
            .ok_or_else(|| AppError::io("no test trash set"))?;
        std::fs::rename(path, trash.join(path.file_name().unwrap_or_default()))?;
        Ok(())
    }
    #[cfg(all(not(test), target_os = "macos"))]
    {
        trash::delete(path).map_err(|err| {
            AppError::io(format!(
                "Cannot move {} to the Trash: {err}",
                path.display()
            ))
        })
    }
    #[cfg(all(not(test), not(target_os = "macos")))]
    {
        Err(AppError::invalid_input(format!(
            "Cannot move {} to the Trash on this system",
            path.display()
        )))
    }
}

/// Replace the project's own folder for `agent`, named like a Git repo skill,
/// with a link to that skill. The folder goes to the Trash first, so nothing
/// is lost if the user picked the wrong one. Returns the link.
pub fn replace_copy_with_link_internal(
    store: &SkillStore,
    project_id: &str,
    skill_relative_path: &str,
    agent: &str,
) -> Result<String, AppError> {
    ensure_safe_skill_relative_path(skill_relative_path)?;
    let project = get_project_record(store, project_id)?;
    ensure_workspace_path_exists(&project)?;
    let _lock =
        RepoLock::acquire_foreground("replace project copy with link").map_err(AppError::io)?;
    let copy = copies_of(store, &project, skill_relative_path)?
        .into_iter()
        .find(|copy| copy.agent == agent)
        .ok_or_else(|| AppError::not_found(format!("No copy for agent {agent}")))?;
    let library = store.get_all_skills().map_err(AppError::db)?;
    let skill = find_best_center_match(&copy, &library)
        .filter(|skill| is_unlinked_copy_of_repo_skill(&copy, skill))
        .ok_or_else(|| {
            AppError::invalid_input(format!(
                "{} is not a folder named like a Git repo skill",
                copy.path
            ))
        })?;
    let central = PathBuf::from(&skill.central_path);
    if !central.is_dir() {
        return Err(AppError::not_found(format!(
            "{} is missing",
            central.display()
        )));
    }
    let original = PathBuf::from(&copy.path);
    let link = original
        .parent()
        .ok_or_else(|| AppError::invalid_input("The skill folder has no parent"))?
        .join(sync_engine::target_dir_name(&central, &skill.name));

    crate::core::file_watcher::mute_self_writes(&original);
    move_to_trash(&original)?;
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&central, &link);
    #[cfg(not(unix))]
    let linked: std::io::Result<()> = Err(std::io::Error::other("links need a Unix system"));
    if let Err(err) = linked {
        return Err(AppError::io(format!(
            "{} is in the Trash, but the link could not be made: {err}. Put it back from the Trash.",
            original.display()
        )));
    }
    store.log_audit(
        AuditDraft::new("deploy")
            .skill(skill.id.clone(), skill.name.clone())
            .detail(format!(
                "replaced the project's own folder {} with a link; the folder is in the Trash",
                original.display()
            ))
            .ok(),
    );
    Ok(link.to_string_lossy().to_string())
}

#[tauri::command]
pub async fn replace_project_copy_with_link(
    store: State<'_, Arc<SkillStore>>,
    project_id: String,
    skill_relative_path: String,
    agent: String,
) -> Result<String, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        replace_copy_with_link_internal(&store, &project_id, &skill_relative_path, &agent)
    })
    .await?
}

#[tauri::command]
pub async fn preview_add_to_repo(
    store: State<'_, Arc<SkillStore>>,
    project_id: String,
    skill_relative_path: String,
) -> Result<AddToRepoPreview, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        preview_add_to_repo_internal(&store, &project_id, &skill_relative_path)
    })
    .await?
}

#[tauri::command]
pub async fn add_project_skill_to_repo(
    store: State<'_, Arc<SkillStore>>,
    project_id: String,
    skill_relative_path: String,
    repo: String,
    folder: String,
    agents: Vec<String>,
) -> Result<AddToRepoResult, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        add_project_skill_to_repo_internal(
            &store,
            &project_id,
            &skill_relative_path,
            &repo,
            &folder,
            &agents,
        )
    })
    .await?
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::commands::projects::add_project_internal;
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

    fn write_skill(dir: &Path, body: &str) {
        fs::create_dir_all(dir).unwrap();
        let name = dir.file_name().unwrap().to_string_lossy();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: d\n---\n{body}\n"),
        )
        .unwrap();
    }

    struct Fx {
        _guard: std::sync::MutexGuard<'static, ()>,
        tmp: TempDir,
        store: SkillStore,
        project_id: String,
        project: PathBuf,
    }

    impl Drop for Fx {
        fn drop(&mut self) {
            central_repo::set_test_base_dir_override(None);
        }
    }

    impl Fx {
        /// A library, and a project where Claude Code and Cursor count as
        /// installed.
        fn new() -> Self {
            let guard = central_repo::test_base_dir_lock();
            let tmp = tempdir().unwrap();
            central_repo::set_test_base_dir_override(Some(tmp.path().join("center")));
            fs::create_dir_all(central_repo::skills_dir()).unwrap();
            let store = SkillStore::new(&tmp.path().join("skills.db")).unwrap();
            let overrides: serde_json::Map<String, serde_json::Value> = ["claude_code", "cursor"]
                .iter()
                .map(|key| {
                    let dir = tmp.path().join("global").join(key);
                    (key.to_string(), dir.to_string_lossy().to_string().into())
                })
                .collect();
            store
                .set_setting(
                    "custom_tool_paths",
                    &serde_json::Value::Object(overrides).to_string(),
                )
                .unwrap();
            let project = tmp.path().join("app");
            fs::create_dir_all(&project).unwrap();
            let project_id = add_project_internal(&store, project.to_string_lossy().to_string())
                .unwrap()
                .id;
            let project = dunce::canonicalize(&project).unwrap();
            Fx {
                _guard: guard,
                tmp,
                store,
                project_id,
                project,
            }
        }

        /// A clone in the library with `skills` committed, and scanned.
        fn clone(&self, name: &str, skills: &[&str]) -> PathBuf {
            let root = central_repo::skills_dir().join(name);
            run(
                &central_repo::skills_dir(),
                &["init", "-q", "-b", "main", name],
            );
            for skill in skills {
                write_skill(&join_folder(&root, skill), skill);
            }
            fs::write(root.join("README.md"), "r").unwrap();
            run(&root, &["add", "-A"]);
            run(&root, &["commit", "-q", "-m", "init"]);
            repo_library::sync_repo_skills_unlocked(&self.store).unwrap();
            root
        }

        /// A skill written in the project for `agent_dir` (`.claude/skills`).
        fn project_skill(&self, agent_dir: &str, name: &str, body: &str) -> PathBuf {
            let dir = self.project.join(agent_dir).join(name);
            write_skill(&dir, body);
            fs::write(dir.join("notes.md"), "notes").unwrap();
            dir
        }

        fn preview(&self, name: &str) -> AddToRepoPreview {
            preview_add_to_repo_internal(&self.store, &self.project_id, name).unwrap()
        }

        fn add(
            &self,
            name: &str,
            repo: &str,
            folder: &str,
            agents: &[&str],
        ) -> Result<AddToRepoResult, AppError> {
            let agents: Vec<String> = agents.iter().map(|a| a.to_string()).collect();
            add_project_skill_to_repo_internal(
                &self.store,
                &self.project_id,
                name,
                repo,
                folder,
                &agents,
            )
        }

        fn record_at(&self, path: &Path) -> Option<SkillRecord> {
            self.store
                .get_all_skills()
                .unwrap()
                .into_iter()
                .find(|record| Path::new(&record.central_path) == path)
        }

        /// Moved-aside and staged folders still on disk, anywhere.
        fn leftovers(&self) -> Vec<PathBuf> {
            walkdir::WalkDir::new(self.tmp.path())
                .into_iter()
                .flatten()
                .map(|entry| entry.into_path())
                .filter(|path| {
                    let name = path.file_name().unwrap().to_string_lossy();
                    name.contains(".adding-to-repo-") || name.contains(".staged-")
                })
                .collect()
        }
    }

    fn is_link_to(path: &Path, target: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
            && fs::read_link(path).unwrap() == target
    }

    fn target<'a>(preview: &'a AddToRepoPreview, repo: &str) -> &'a AddToRepoTarget {
        preview.targets.iter().find(|t| t.repo == repo).unwrap()
    }

    #[test]
    fn a_project_skill_moves_into_the_clone_and_a_link_takes_its_place() {
        let fx = Fx::new();
        let ios = fx.clone("ios", &["review", "swiftui"]);
        let original = fx.project_skill(".claude/skills", "ios-testing", "mine");
        let before = content_hash::hash_directory(&original).unwrap();

        let preview = fx.preview("ios-testing");
        assert_eq!(preview.refusal, None);
        assert_eq!(preview.agents, vec!["claude_code".to_string()]);
        assert!(preview.tracked_by_project.is_empty());
        assert_eq!(
            target(&preview, "ios"),
            &AddToRepoTarget {
                repo: "ios".to_string(),
                folders: vec![String::new()],
                taken: vec![],
                whole_repo_skill: false,
            }
        );

        let result = fx.add("ios-testing", "ios", "", &["claude_code"]).unwrap();
        let dest = ios.join("ios-testing");
        assert_eq!(result.central_path, dest.to_string_lossy());
        assert!(result.leftovers.is_empty());
        assert_eq!(content_hash::hash_directory(&dest).unwrap(), before);
        assert!(is_link_to(&original, &dest));
        let record = fx.record_at(&dest).unwrap();
        assert_eq!(record.id, result.skill_id);
        assert_eq!(record.source_type, repo_library::SOURCE_TYPE_REPO);
        assert_eq!(fx.leftovers(), Vec::<PathBuf>::new());
        // Not committed: the user does that.
        assert!(run(&ios, &["status", "--porcelain"]).contains("ios-testing/"));
        assert_eq!(run(&ios, &["rev-list", "--count", "HEAD"]), "1");
        // The project now reads it as the library skill.
        let again = fx.preview("ios-testing");
        assert!(
            matches!(again.refusal, Some(AddToRepoRefusal::NotAFolder { .. })),
            "{again:?}"
        );
    }

    #[test]
    fn other_agents_ticked_get_a_link_too() {
        let fx = Fx::new();
        let ios = fx.clone("ios", &["review"]);
        fx.project_skill(".claude/skills", "ios-testing", "mine");
        fx.add("ios-testing", "ios", "", &["claude_code", "cursor"])
            .unwrap();
        let dest = ios.join("ios-testing");
        assert!(is_link_to(
            &fx.project.join(".claude/skills/ios-testing"),
            &dest
        ));
        assert!(is_link_to(
            &fx.project.join(".cursor/skills/ios-testing"),
            &dest
        ));
    }

    #[test]
    fn the_skill_goes_where_the_clone_keeps_its_skills() {
        let fx = Fx::new();
        fx.clone("flat", &["a", "b"]);
        fx.clone("nested", &["skills/a", "skills/b"]);
        fx.clone("split", &["ios/a", "ios/b", "android/c"]);
        fx.clone("mixed", &["ios/a", "b"]);
        fx.clone("single", &[""]);
        run(
            &central_repo::skills_dir(),
            &["init", "-q", "-b", "main", "empty"],
        );
        repo_library::sync_repo_skills_unlocked(&fx.store).unwrap();
        fx.project_skill(".claude/skills", "ios-testing", "mine");

        let preview = fx.preview("ios-testing");
        let folders = |repo: &str| target(&preview, repo).folders.clone();
        assert_eq!(folders("flat"), vec![""]);
        assert_eq!(folders("nested"), vec!["skills"]);
        assert_eq!(folders("split"), vec!["ios", "android", ""]);
        assert_eq!(folders("mixed"), vec!["", "ios"]);
        assert_eq!(folders("empty"), vec![""]);
        assert!(target(&preview, "single").whole_repo_skill);
        assert!(!target(&preview, "split").whole_repo_skill);

        let err = fx
            .add("ios-testing", "split", "elsewhere", &["claude_code"])
            .unwrap_err();
        assert!(err.message.contains("not a folder"), "{err}");
        let err = fx
            .add("ios-testing", "single", "", &["claude_code"])
            .unwrap_err();
        assert!(err.message.contains("one skill"), "{err}");
        fx.add("ios-testing", "split", "ios", &["claude_code"])
            .unwrap();
        assert!(
            central_repo::skills_dir()
                .join("split/ios/ios-testing/SKILL.md")
                .is_file()
        );
    }

    #[test]
    fn a_name_the_library_already_deploys_is_refused() {
        let fx = Fx::new();
        fx.clone("android", &["review"]);
        fx.clone("ios", &["review"]);
        fx.clone("web", &["forms"]);
        let original = fx.project_skill(".claude/skills", "Review", "mine");
        let preview = fx.preview("Review");
        assert!(
            matches!(&preview.refusal, Some(AddToRepoRefusal::SameName { path }) if path.ends_with("/review")),
            "{preview:?}"
        );
        let err = fx.add("Review", "web", "", &["claude_code"]).unwrap_err();
        assert!(err.message.contains("already has a skill"), "{err}");
        assert!(fs::symlink_metadata(&original).unwrap().is_dir());
        assert!(!central_repo::skills_dir().join("web/Review").exists());
    }

    #[test]
    fn a_name_only_one_library_skill_has_reads_as_that_skill() {
        let fx = Fx::new();
        fx.clone("android", &["review"]);
        fx.clone("web", &["forms"]);
        fx.project_skill(".claude/skills", "Review", "mine");
        assert!(matches!(
            fx.preview("Review").refusal,
            Some(AddToRepoRefusal::InLibrary { .. })
        ));
    }

    #[test]
    fn a_folder_already_in_the_clone_is_taken_even_without_a_record() {
        let fx = Fx::new();
        let ios = fx.clone("ios", &["review"]);
        fs::create_dir_all(ios.join("ios-testing")).unwrap();
        fs::write(ios.join("ios-testing/old.txt"), "not a skill").unwrap();
        fx.project_skill(".claude/skills", "ios-testing", "mine");
        assert_eq!(target(&fx.preview("ios-testing"), "ios").taken, vec![""]);
        let err = fx
            .add("ios-testing", "ios", "", &["claude_code"])
            .unwrap_err();
        assert!(err.message.contains("already exists"), "{err}");
        assert_eq!(
            fs::read_to_string(ios.join("ios-testing/old.txt")).unwrap(),
            "not a skill"
        );
    }

    #[test]
    fn copies_for_two_agents_must_match() {
        let fx = Fx::new();
        let ios = fx.clone("ios", &["review"]);
        let claude = fx.project_skill(".claude/skills", "ios-testing", "mine");
        let cursor = fx.project_skill(".cursor/skills", "ios-testing", "changed");
        let preview = fx.preview("ios-testing");
        assert!(
            matches!(&preview.refusal, Some(AddToRepoRefusal::CopiesDiffer { paths }) if paths.len() == 2),
            "{preview:?}"
        );
        assert!(fx.add("ios-testing", "ios", "", &["claude_code"]).is_err());

        fx.project_skill(".cursor/skills", "ios-testing", "mine");
        let preview = fx.preview("ios-testing");
        assert_eq!(preview.refusal, None);
        assert_eq!(
            preview.agents,
            vec!["claude_code".to_string(), "cursor".to_string()]
        );
        fx.add("ios-testing", "ios", "", &["claude_code"]).unwrap();
        let dest = ios.join("ios-testing");
        assert!(is_link_to(&claude, &dest));
        assert!(is_link_to(&cursor, &dest), "every copy becomes a link");
    }

    #[test]
    fn a_skill_holding_a_git_folder_is_refused() {
        let fx = Fx::new();
        fx.clone("ios", &["review"]);
        let original = fx.project_skill(".claude/skills", "ios-testing", "mine");
        fs::create_dir_all(original.join("vendor/.git")).unwrap();
        assert!(matches!(
            fx.preview("ios-testing").refusal,
            Some(AddToRepoRefusal::HasGit { .. })
        ));
    }

    #[test]
    fn a_copy_of_a_library_skill_is_refused() {
        let fx = Fx::new();
        let ios = fx.clone("ios", &["review"]);
        let copy = fx.project.join(".claude/skills/review");
        crate::core::central_repo::copy_dir_recursive(&ios.join("review"), &copy).unwrap();
        assert!(matches!(
            fx.preview("review").refusal,
            Some(AddToRepoRefusal::InLibrary { .. })
        ));
    }

    #[test]
    fn a_skill_that_is_a_link_is_refused() {
        let fx = Fx::new();
        fx.clone("ios", &["review"]);
        let elsewhere = fx.tmp.path().join("elsewhere/ios-testing");
        write_skill(&elsewhere, "mine");
        fs::create_dir_all(fx.project.join(".claude/skills")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, fx.project.join(".claude/skills/ios-testing"))
            .unwrap();
        assert!(matches!(
            fx.preview("ios-testing").refusal,
            Some(AddToRepoRefusal::NotAFolder { .. })
        ));
    }

    #[test]
    fn a_clone_gone_from_disk_is_not_offered() {
        let fx = Fx::new();
        fx.clone("ios", &["review"]);
        let web = fx.clone("web", &["forms"]);
        fs::remove_dir_all(&web).unwrap();
        fx.project_skill(".claude/skills", "ios-testing", "mine");
        let repos: Vec<String> = fx
            .preview("ios-testing")
            .targets
            .into_iter()
            .map(|t| t.repo)
            .collect();
        assert_eq!(repos, vec!["ios"]);
    }

    #[test]
    fn something_in_the_way_for_another_agent_stops_the_add() {
        let fx = Fx::new();
        let ios = fx.clone("ios", &["review"]);
        let original = fx.project_skill(".claude/skills", "ios-testing", "mine");
        fs::create_dir_all(fx.project.join(".cursor/skills")).unwrap();
        fs::write(fx.project.join(".cursor/skills/ios-testing"), "a file").unwrap();
        let err = fx
            .add("ios-testing", "ios", "", &["claude_code", "cursor"])
            .unwrap_err();
        assert!(err.message.contains("already at"), "{err}");
        assert!(fs::symlink_metadata(&original).unwrap().is_dir());
        assert_eq!(
            fs::read_to_string(fx.project.join(".cursor/skills/ios-testing")).unwrap(),
            "a file"
        );
        assert!(!ios.join("ios-testing").exists());
        assert!(fx.record_at(&ios.join("ios-testing")).is_none());
    }

    #[test]
    fn a_disabled_skill_stays_disabled() {
        let fx = Fx::new();
        let ios = fx.clone("ios", &["review"]);
        let original = fx.project_skill(".claude/skills-disabled", "ios-testing", "mine");
        fx.add("ios-testing", "ios", "", &["claude_code"]).unwrap();
        assert!(is_link_to(&original, &ios.join("ios-testing")));
        assert!(fs::symlink_metadata(fx.project.join(".claude/skills/ios-testing")).is_err());
        assert_eq!(fx.leftovers(), Vec::<PathBuf>::new());
    }

    #[test]
    fn adding_where_a_removed_skill_was_restores_it_to_the_library() {
        let fx = Fx::new();
        let ios = fx.clone("ios", &["review"]);
        repo_library::ignore_skill_dir_unlocked(&ios.join("ios-testing")).unwrap();
        fx.project_skill(".claude/skills", "ios-testing", "mine");
        fx.add("ios-testing", "ios", "", &["claude_code"]).unwrap();
        assert!(repo_library::list_ignored().is_empty());
        assert!(fx.record_at(&ios.join("ios-testing")).is_some());
    }

    #[test]
    fn a_failure_puts_everything_back() {
        let fx = Fx::new();
        let ios = fx.clone("ios", &["review"]);
        repo_library::ignore_skill_dir_unlocked(&ios.join("ios-testing")).unwrap();
        let original = fx.project_skill(".claude/skills", "ios-testing", "mine");
        let before = content_hash::hash_directory(&original).unwrap();
        let records = fx.store.get_all_skills().unwrap().len();

        FAIL_AFTER_LINKS.with(|fail| fail.set(true));
        let err = fx
            .add("ios-testing", "ios", "", &["claude_code", "cursor"])
            .unwrap_err();
        assert!(err.message.contains("injected"), "{err}");

        assert!(
            fs::symlink_metadata(&original).unwrap().is_dir(),
            "a folder again"
        );
        assert_eq!(content_hash::hash_directory(&original).unwrap(), before);
        assert!(fs::symlink_metadata(fx.project.join(".cursor/skills/ios-testing")).is_err());
        assert!(!ios.join("ios-testing").exists());
        assert_eq!(fx.store.get_all_skills().unwrap().len(), records);
        assert_eq!(repo_library::list_ignored().len(), 1, "removed again");
        assert_eq!(fx.leftovers(), Vec::<PathBuf>::new());
        assert!(run(&ios, &["status", "--porcelain"]).is_empty());
        let metadata = fs::read_dir(sync_metadata::metadata_dir().join("skills"))
            .unwrap()
            .flatten()
            .filter(|e| {
                fs::read_to_string(e.path())
                    .unwrap()
                    .contains("ios-testing")
            })
            .count();
        assert_eq!(metadata, 0);
    }

    #[test]
    fn copies_the_projects_git_tracks_are_named() {
        let fx = Fx::new();
        fx.clone("ios", &["review"]);
        run(&fx.project, &["init", "-q", "-b", "main"]);
        let original = fx.project_skill(".claude/skills", "ios-testing", "mine");
        assert!(fx.preview("ios-testing").tracked_by_project.is_empty());
        run(&fx.project, &["add", "-A"]);
        run(&fx.project, &["commit", "-q", "-m", "skill"]);
        assert_eq!(
            fx.preview("ios-testing").tracked_by_project,
            vec![original.to_string_lossy().to_string()]
        );
        let _ = &fx.tmp;
    }

    fn statuses(fx: &Fx) -> Vec<(String, String, String)> {
        let mut out: Vec<(String, String, String)> =
            crate::commands::projects::get_project_skills_internal(
                &fx.store,
                fx.project_id.clone(),
            )
            .unwrap()
            .into_iter()
            .map(|s| (s.dir_name, s.agent, s.sync_status))
            .collect();
        out.sort();
        out
    }

    fn not_linked_count(fx: &Fx) -> usize {
        crate::commands::projects::get_projects_internal(&fx.store)
            .unwrap()
            .into_iter()
            .find(|p| p.id == fx.project_id)
            .unwrap()
            .sync_health
            .not_linked
    }

    /// `.claude/skills/review` linked to the clone's `review`, and a folder
    /// of its own at `.cursor/skills/review`.
    fn linked_and_own(fx: &Fx) -> (PathBuf, PathBuf) {
        let ios = fx.clone("ios", &["review"]);
        fs::create_dir_all(fx.project.join(".claude/skills")).unwrap();
        std::os::unix::fs::symlink(ios.join("review"), fx.project.join(".claude/skills/review"))
            .unwrap();
        let own = fx.project_skill(".cursor/skills", "review", "something else");
        (ios.join("review"), own)
    }

    fn with_trash(fx: &Fx) -> PathBuf {
        let trash = fx.tmp.path().join("Trash");
        fs::create_dir_all(&trash).unwrap();
        TEST_TRASH.with(|dir| *dir.borrow_mut() = Some(trash.clone()));
        trash
    }

    #[test]
    fn a_folder_of_its_own_named_like_a_repo_skill_reads_as_not_linked() {
        let fx = Fx::new();
        linked_and_own(&fx);
        assert_eq!(
            statuses(&fx),
            vec![
                ("review".into(), "claude_code".into(), "in_sync".into()),
                ("review".into(), "cursor".into(), "not_linked".into()),
            ]
        );
        assert_eq!(not_linked_count(&fx), 1);
    }

    #[test]
    fn an_identical_folder_of_its_own_is_not_linked_either() {
        let fx = Fx::new();
        let ios = fx.clone("ios", &["review"]);
        crate::core::central_repo::copy_dir_recursive(
            &ios.join("review"),
            &fx.project.join(".claude/skills/review"),
        )
        .unwrap();
        assert_eq!(
            statuses(&fx),
            vec![("review".into(), "claude_code".into(), "not_linked".into())]
        );
    }

    #[test]
    fn copies_of_skills_outside_a_repo_and_differently_named_copies_keep_their_status() {
        let fx = Fx::new();
        let ios = fx.clone("ios", &["review"]);
        // Same content as the repo skill, under another name: matched by hash.
        crate::core::central_repo::copy_dir_recursive(
            &ios.join("review"),
            &fx.project.join(".claude/skills/my-review"),
        )
        .unwrap();
        // A library skill that is not in a clone, and a copy of it.
        let local = central_repo::skills_dir().join("local");
        write_skill(&local, "local");
        let mut record = fx.record_at(&ios.join("review")).unwrap();
        record.id = "local-id".into();
        record.name = "local".into();
        record.central_path = local.to_string_lossy().to_string();
        record.source_type = "local".into();
        record.content_hash = None;
        fx.store.upsert_skill(&record).unwrap();
        fx.project_skill(".claude/skills", "local", "edited");
        let found = statuses(&fx);
        assert!(
            found.iter().all(|(_, _, status)| status != "not_linked"),
            "{found:?}"
        );
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(not_linked_count(&fx), 0);
    }

    #[test]
    fn replace_with_link_sends_the_folder_to_the_trash_and_links_the_repo_skill() {
        let fx = Fx::new();
        let (central, own) = linked_and_own(&fx);
        let trash = with_trash(&fx);
        let link =
            replace_copy_with_link_internal(&fx.store, &fx.project_id, "review", "cursor").unwrap();
        assert_eq!(link, own.to_string_lossy());
        assert!(is_link_to(&own, &central));
        let trashed = trash.join("review");
        assert!(
            fs::read_to_string(trashed.join("SKILL.md"))
                .unwrap()
                .contains("something else")
        );
        assert!(trashed.join("notes.md").is_file());
        assert_eq!(
            statuses(&fx),
            vec![
                ("review".into(), "claude_code".into(), "in_sync".into()),
                ("review".into(), "cursor".into(), "in_sync".into()),
            ]
        );
        // Now a link: nothing left to replace.
        let err = replace_copy_with_link_internal(&fx.store, &fx.project_id, "review", "cursor")
            .unwrap_err();
        assert!(err.message.contains("not a folder named like"), "{err}");
        // The Claude Code link was never touched.
        assert!(is_link_to(
            &fx.project.join(".claude/skills/review"),
            &central
        ));
    }

    #[test]
    fn replace_with_link_keeps_a_disabled_skill_disabled() {
        let fx = Fx::new();
        let ios = fx.clone("ios", &["review"]);
        let own = fx.project_skill(".claude/skills-disabled", "review", "mine");
        with_trash(&fx);
        replace_copy_with_link_internal(&fx.store, &fx.project_id, "review", "claude_code")
            .unwrap();
        assert!(is_link_to(&own, &ios.join("review")));
        assert!(fs::symlink_metadata(fx.project.join(".claude/skills/review")).is_err());
    }

    #[test]
    fn replace_with_link_refuses_what_is_not_a_folder_named_like_a_repo_skill() {
        let fx = Fx::new();
        fx.clone("ios", &["review"]);
        let trash = with_trash(&fx);
        let only = fx.project_skill(".claude/skills", "ios-testing", "mine");
        let err = replace_copy_with_link_internal(
            &fx.store,
            &fx.project_id,
            "ios-testing",
            "claude_code",
        )
        .unwrap_err();
        assert!(err.message.contains("not a folder named like"), "{err}");
        assert!(fs::symlink_metadata(&only).unwrap().is_dir());
        let err =
            replace_copy_with_link_internal(&fx.store, &fx.project_id, "ios-testing", "cursor")
                .unwrap_err();
        assert!(err.message.contains("No copy"), "{err}");
        assert_eq!(fs::read_dir(&trash).unwrap().count(), 0);
    }
}

use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tauri::State;
use walkdir::WalkDir;

use crate::commands::repo_move;
use crate::core::{
    audit_log::AuditDraft,
    central_repo,
    error::AppError,
    file_manager, git_fetcher,
    install_cancel::InstallCancelRegistry,
    installer, path_guard, repo_clone, repo_library,
    repo_lock::RepoLock,
    repo_skill_diff, repo_update, scanner, scenario_service, skill_compare,
    skill_metadata::{self, is_valid_skill_dir},
    skill_store::{SkillNote, SkillRecord, SkillStore, SkillTargetRecord},
    sync_engine, sync_metadata,
    timing::should_log_first_or_slow,
    well_known,
};

#[derive(Debug, Serialize)]
pub struct UpdateSkillResult {
    pub skill: ManagedSkillDto,
    /// Whether the skill's file content actually changed.
    /// False when a monorepo commit didn't touch this skill's subdirectory.
    pub content_changed: bool,
    /// What the update would remove, when it declined because of it (#256).
    /// Non-empty means **nothing was changed**: show these and call again with
    /// `approved_removals` set to `removal_approval` if the user accepts.
    ///
    /// Empty on every ordinary update, including approved ones.
    pub pending_removals: Vec<PendingRemoval>,
    /// Identifies exactly what `pending_removals` describes. Passing it back
    /// approves *that* list against *that* revision and nothing else — if the
    /// remote moves on, or the skill writes another file while the dialog is
    /// open, the approval no longer matches and the user is asked again.
    pub removal_approval: Option<String>,
}

/// Stands in for a revision when binding a re-import's approval: there is no
/// remote to move on, but the removal set still has to be bound.
const REIMPORT_APPROVAL_DOMAIN: &str = "reimport";

/// Result of re-importing a local skill from its source path.
#[derive(Debug, Serialize)]
pub struct ReimportSkillResult {
    pub skill: ManagedSkillDto,
    /// Non-empty means **nothing was changed** — see [`UpdateSkillResult`].
    pub pending_removals: Vec<PendingRemoval>,
    /// Approves exactly `pending_removals` — see [`UpdateSkillResult`].
    pub removal_approval: Option<String>,
}

/// Where a path about to be removed lives.
#[derive(Debug, Clone, Serialize)]
pub struct PendingRemoval {
    /// [`LIBRARY_LOCATION`], or the key of the agent whose deployed copy holds
    /// it. The user needs to know which directory to go and rescue.
    pub location: String,
    pub path: String,
}

/// `PendingRemoval::location` for the central library, as opposed to an agent's
/// deployed copy.
pub const LIBRARY_LOCATION: &str = "library";

enum UpdateOutcome {
    Applied {
        content_changed: bool,
    },
    /// Declined, having changed nothing.
    Held {
        pending: Vec<PendingRemoval>,
        approval: String,
    },
}

/// Everything a replacement would take away — from the library and from every
/// copy-mode deployment of this skill.
///
/// `staged` is the tree about to be installed, or `None` when the library keeps
/// what it already has. Even then the deployments are torn down and rebuilt from
/// it, which loses files just as effectively, so they are always checked.
///
/// Compared against the *staged* tree rather than the source it came from: the
/// installer drops `.git` and every symlink, so anything else would report a
/// path as surviving that the swap goes on to remove.
pub(crate) fn pending_removals_for(
    store: &SkillStore,
    skill: &SkillRecord,
    staged: Option<&Path>,
) -> Result<Vec<PendingRemoval>, AppError> {
    let library = Path::new(&skill.central_path);
    let mut pending = Vec::new();

    if let Some(staged) = staged {
        for path in crate::core::removals::removed_paths(library, staged).map_err(AppError::io)? {
            pending.push(PendingRemoval {
                location: LIBRARY_LOCATION.to_string(),
                path,
            });
        }
    }

    let effective_new = staged.unwrap_or(library);
    for target in store
        .get_targets_for_skill(&skill.id)
        .map_err(AppError::db)?
    {
        if target.mode != "copy" {
            continue;
        }
        for path in
            crate::core::removals::removed_paths(Path::new(&target.target_path), effective_new)
                .map_err(AppError::io)?
        {
            pending.push(PendingRemoval {
                location: target.tool.clone(),
                path,
            });
        }
    }
    Ok(pending)
}

/// A stable name for one exact set of removals at one exact revision.
fn removal_approval_token(revision: &str, pending: &[PendingRemoval]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(revision.as_bytes());
    let mut rows: Vec<String> = pending
        .iter()
        .map(|p| format!("{}\u{0}{}", p.location, p.path))
        .collect();
    rows.sort();
    for row in rows {
        hasher.update(row.as_bytes());
        hasher.update([0]);
    }
    hex::encode(hasher.finalize())
}

/// Removes a staged directory unless the swap claimed it.
struct StagedPathGuard<'a> {
    path: &'a Path,
    armed: std::cell::Cell<bool>,
}

impl<'a> StagedPathGuard<'a> {
    fn new(path: &'a Path, armed: bool) -> Self {
        Self {
            path,
            armed: std::cell::Cell::new(armed),
        }
    }

    /// The swap has taken ownership of it; there is nothing left to clean.
    fn release(&self) {
        self.armed.set(false);
    }
}

impl Drop for StagedPathGuard<'_> {
    fn drop(&mut self) {
        if self.armed.get() {
            // Declining an update must leave nothing behind — a stray
            // `.name.staged-<uuid>` inside the library is picked up by the
            // metadata rebuild scan as a skill of its own.
            let _ = remove_path_if_exists(self.path);
        }
    }
}

#[derive(Debug, Serialize)]
pub struct BatchUpdateSkillsResult {
    pub refreshed: usize,
    pub unchanged: usize,
    pub failed: Vec<String>,
    /// Skills left alone because updating would have removed files the new
    /// version does not have. Named so the user can go and look, rather than
    /// wondering why the badge did not clear.
    pub held_back: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct BatchDeleteSkillsResult {
    pub deleted: usize,
    /// Ids that were not deleted.
    pub failed: Vec<String>,
    /// Why each of `failed` was not deleted, in the same order.
    pub errors: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct InstallLocalResult {
    pub skill_id: String,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct ManagedSkillDto {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub source_type: String,
    pub source_ref: Option<String>,
    pub source_ref_resolved: Option<String>,
    pub source_subpath: Option<String>,
    pub source_branch: Option<String>,
    pub source_revision: Option<String>,
    pub remote_revision: Option<String>,
    pub update_status: String,
    pub last_checked_at: Option<i64>,
    pub last_check_error: Option<String>,
    pub central_path: String,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub status: String,
    pub targets: Vec<TargetDto>,
    pub preset_ids: Vec<String>,
    pub tags: Vec<String>,
    /// For a Git repo skill moved into another clone: the copy, relative to
    /// the skills directory.
    pub moved_to: Option<String>,
    /// For a Git repo skill: the folders it sits in inside its clone, less a
    /// standard folder (`ios` for `skills/ios/review`); empty at the top.
    pub repo_folder: Option<String>,
    /// The user's own note on the skill.
    pub note: Option<String>,
    pub note_updated_at: Option<i64>,
    /// The skill's files changed after the note was written.
    pub note_stale: bool,
}

#[derive(Debug, Serialize)]
pub struct TargetDto {
    pub id: String,
    pub skill_id: String,
    pub tool: String,
    pub target_path: String,
    pub mode: String,
    pub status: String,
    pub synced_at: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct SkillDocumentDto {
    pub skill_id: String,
    pub filename: String,
    pub content: String,
    pub central_path: String,
}

#[derive(Debug, Serialize)]
pub struct SourceSkillDocumentDto {
    pub skill_id: String,
    pub filename: String,
    pub content: String,
    pub source_label: String,
    pub revision: String,
}

/// One file in a skill's central copy, from the same enumeration as the
/// content hash and the source diff.
#[derive(Debug, Serialize, PartialEq)]
pub struct SkillFileDto {
    pub relative_path: String,
    pub size: u64,
    pub executable: bool,
}

#[derive(Debug, Serialize)]
pub struct SkillFileContentDto {
    pub relative_path: String,
    /// "text" | "binary" | "too_large"
    pub content_kind: String,
    /// Present only when `content_kind == "text"`.
    pub text: Option<String>,
}

/// Whole-directory diff between the central copy (`original`) and the source
/// (`updated`), covering the same file scope that drives the update badge so
/// the diff can never come back empty while the badge says "update available".
#[derive(Debug, Serialize)]
pub struct SkillSourceDiffDto {
    pub skill_id: String,
    pub source_label: String,
    pub revision: String,
    pub entries: Vec<SkillSourceDiffEntryDto>,
    /// More files differ than `entries` lists ([`MAX_DIFF_ENTRIES`]); the
    /// scan stopped there, so the total is unknown.
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct SkillSourceDiffEntryDto {
    pub relative_path: String,
    /// "added" | "removed" | "modified"
    pub status: String,
    /// "text" | "binary" | "too_large" | "permission_only" | "omitted"
    /// ("omitted": text past the preview's [`MAX_DIFF_TEXT_BYTES`] budget)
    pub content_kind: String,
    /// Present only when `content_kind == "text"`.
    pub original_text: Option<String>,
    pub updated_text: Option<String>,
    pub executable_before: bool,
    pub executable_after: bool,
}

/// Changed files of one side of a Git project skill's changes.
#[derive(Debug, Serialize)]
pub struct RepoSkillDiffListDto {
    pub entries: Vec<SkillSourceDiffEntryDto>,
    /// More files changed than `entries` lists.
    pub truncated: bool,
    /// Why the changes could not be read; `entries` means nothing then.
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RepoSkillAuthorDiffDto {
    /// The branch's upstream, such as `origin/main`.
    pub upstream: String,
    /// When the clone was last fetched, in milliseconds.
    pub fetched_at: Option<i64>,
    #[serde(flatten)]
    pub list: RepoSkillDiffListDto,
}

#[derive(Debug, Serialize)]
pub struct RepoSkillChangesDto {
    /// The changes not committed (`git diff HEAD` and untracked files); in
    /// someone else's clone, since the author's original (the last commit
    /// shared with the upstream), the user's commits included.
    pub mine: RepoSkillDiffListDto,
    /// The clone is someone else's (see [`repo_library::is_others`]).
    pub others: bool,
    /// What the upstream changed since the commit it shares with the branch;
    /// `None` when the branch tracks nothing.
    pub author: Option<RepoSkillAuthorDiffDto>,
    /// For a skill moved in from a trial clone: its author's side.
    pub source: Option<RepoSkillSourceDto>,
}

#[derive(Debug, Serialize)]
pub struct RepoSkillSourceDto {
    /// The author's repository.
    pub url: String,
    /// When it was last fetched, in milliseconds.
    pub fetched_at: Option<i64>,
    pub change: crate::core::source_tracking::SourceChange,
    pub tracked: bool,
    /// The author's version when it was taken → the author's latest; `None`
    /// before the author's repository is fetched.
    pub author: Option<RepoSkillDiffListDto>,
    /// The author's latest → mine; `None` before the author's repository is
    /// fetched, or when the author deleted the skill.
    pub compare: Option<RepoSkillDiffListDto>,
}

#[derive(Debug, Clone)]
pub struct InstallSourceMetadata {
    pub source_type: String,
    pub source_ref: Option<String>,
    pub source_ref_resolved: Option<String>,
    pub source_subpath: Option<String>,
    pub source_branch: Option<String>,
    pub source_revision: Option<String>,
    pub remote_revision: Option<String>,
    pub update_status: String,
}

#[derive(Debug, Clone)]
pub struct GitSkillSource {
    pub clone_url: String,
    pub branch: Option<String>,
    pub subpath: Option<String>,
    pub locator_skill_id: Option<String>,
}

#[derive(Debug, serde::Serialize)]
pub struct GitSkillPreview {
    /// Path relative to the resolved scan root, using `/` separators. Stable key.
    pub rel_path: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, serde::Serialize)]
pub struct GitPreviewResult {
    pub temp_dir: String,
    pub skills: Vec<GitSkillPreview>,
    /// Skill folders outside the standard folders of a source that has skills
    /// in them, relative to the scan root: not offered, listed so that leaving
    /// them out is never silent (§5.9).
    pub skipped: Vec<String>,
    /// The folder a clone of the whole repository would get by default; `None`
    /// when the source cannot be cloned (a website skill).
    pub clone_folder: Option<String>,
    /// The URL points into part of the repository, so `skills` lists only that
    /// part: a clone takes all of it.
    pub scoped: bool,
    /// Where a clone goes: the library folder.
    pub library_dir: String,
}

/// A repository cloned into the library.
#[derive(Debug, serde::Serialize)]
pub struct CloneRepoResult {
    /// The clone's folder, relative to the library.
    pub rel_path: String,
    /// Skills the library found in it.
    pub skills: usize,
}

#[derive(Debug, serde::Deserialize)]
pub struct SkillInstallItem {
    pub rel_path: String,
    pub name: String,
}

struct CancelRegistrationGuard {
    registry: Arc<InstallCancelRegistry>,
    key: String,
}

impl CancelRegistrationGuard {
    fn new(registry: Arc<InstallCancelRegistry>, key: String) -> Self {
        Self { registry, key }
    }
}

impl Drop for CancelRegistrationGuard {
    fn drop(&mut self) {
        self.registry.remove(&self.key);
    }
}

static GET_MANAGED_SKILLS_FIRST_CALL: AtomicBool = AtomicBool::new(true);

#[tauri::command]
pub async fn get_managed_skills(
    store: State<'_, Arc<SkillStore>>,
) -> Result<Vec<ManagedSkillDto>, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let start = Instant::now();
        let skills = store.get_all_skills().map_err(AppError::db)?;
        let all_targets = store.get_all_targets().map_err(AppError::db)?;
        let tags_map = store.get_tags_map().map_err(AppError::db)?;
        let moved = repo_move::moved_skills(&skills);
        let count = skills.len();
        let dtos: Vec<ManagedSkillDto> = skills
            .into_iter()
            .map(|skill| managed_skill_to_dto(&store, skill, &all_targets, &tags_map, &moved))
            .collect();
        let elapsed_ms = start.elapsed().as_millis();
        if should_log_first_or_slow(&GET_MANAGED_SKILLS_FIRST_CALL, elapsed_ms, 100) {
            log::info!("get_managed_skills: {count} skills in {elapsed_ms} ms");
        }
        Ok(dtos)
    })
    .await?
}

#[tauri::command]
pub async fn get_skills_for_preset(
    preset_id: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<Vec<ManagedSkillDto>, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let skills = store
            .get_skills_for_scenario(&preset_id)
            .map_err(AppError::db)?;
        let all_targets = store.get_all_targets().map_err(AppError::db)?;
        let tags_map = store.get_tags_map().map_err(AppError::db)?;
        let moved = repo_move::moved_skills(&skills);

        Ok(skills
            .into_iter()
            .map(|skill| managed_skill_to_dto(&store, skill, &all_targets, &tags_map, &moved))
            .collect())
    })
    .await?
}

#[tauri::command]
pub async fn get_skill_document(
    skill_id: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<SkillDocumentDto, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let skill = store
            .get_skill_by_id(&skill_id)
            .map_err(AppError::db)?
            .ok_or_else(|| AppError::not_found("Skill not found"))?;

        let (filename, content) = read_skill_document_from_dir(Path::new(&skill.central_path))?;

        Ok(SkillDocumentDto {
            skill_id,
            filename,
            content,
            central_path: skill.central_path,
        })
    })
    .await?
}

#[tauri::command]
pub async fn get_source_skill_document(
    skill_id: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<SourceSkillDocumentDto, AppError> {
    let store = store.inner().clone();
    let proxy_url = store.proxy_url();
    tauri::async_runtime::spawn_blocking(move || {
        let skill = store
            .get_skill_by_id(&skill_id)
            .map_err(AppError::db)?
            .ok_or_else(|| AppError::not_found("Skill not found"))?;

        if matches!(skill.source_type.as_str(), "local" | "import") {
            let source_path = skill.source_ref.as_ref().ok_or_else(|| {
                AppError::not_found("Local skill is missing its original source path")
            })?;
            let source_dir = PathBuf::from(source_path);
            if !source_dir.exists() {
                return Err(AppError::not_found("Original source path no longer exists"));
            }
            let (filename, content) = read_skill_document_from_dir(&source_dir)?;
            return Ok(SourceSkillDocumentDto {
                skill_id,
                filename,
                content,
                source_label: source_label_for_skill(&skill),
                revision: "workspace".to_string(),
            });
        }

        if !matches!(skill.source_type.as_str(), "git" | "skillssh") {
            return Err(AppError::invalid_input(
                "Skill does not support source diff preview",
            ));
        }

        let git_source = git_source_from_skill(&skill)?;
        git_fetcher::validate_git_url(&git_source.clone_url).map_err(AppError::git)?;
        let remote_revision = git_fetcher::resolve_remote_revision(
            &git_source.clone_url,
            git_source.branch.as_deref(),
            proxy_url.as_deref(),
        )
        .map_err(AppError::git)?;

        let temp_dir = git_fetcher::clone_repo_ref_scoped(
            &git_source.clone_url,
            git_source.branch.as_deref(),
            git_source.subpath.as_deref(),
            None,
            proxy_url.as_deref(),
            None,
        )
        .map_err(AppError::classify_git_error)?;

        let result = (|| -> Result<SourceSkillDocumentDto, AppError> {
            git_fetcher::checkout_revision(&temp_dir, &remote_revision).map_err(AppError::git)?;
            let skill_dir = resolve_skill_dir(
                &temp_dir,
                git_source.subpath.as_deref(),
                git_source.locator_skill_id.as_deref(),
            )?;
            let (filename, content) = read_skill_document_from_dir(&skill_dir)?;

            Ok(SourceSkillDocumentDto {
                skill_id,
                filename,
                content,
                source_label: source_label_for_skill(&skill),
                revision: remote_revision,
            })
        })();

        git_fetcher::cleanup_temp(&temp_dir);
        result
    })
    .await?
}

fn skill_central_dir(store: &SkillStore, skill_id: &str) -> Result<PathBuf, AppError> {
    let skill = store
        .get_skill_by_id(skill_id)
        .map_err(AppError::db)?
        .ok_or_else(|| AppError::not_found("Skill not found"))?;
    Ok(PathBuf::from(skill.central_path))
}

fn list_skill_files_in(dir: &Path) -> Vec<SkillFileDto> {
    crate::core::content_hash::list_content_files(dir)
        .into_iter()
        .map(|entry| SkillFileDto {
            size: std::fs::metadata(&entry.path).map(|m| m.len()).unwrap_or(0),
            executable: entry.is_executable(),
            relative_path: entry.relative_path,
        })
        .collect()
}

/// Reads only a file the content enumeration returned, looked up by exact
/// `relative_path`. The requested string is never joined onto the directory,
/// so `../`, absolute paths and symlinks out of the skill (the walk does not
/// follow them) cannot be reached.
fn read_skill_file_in(dir: &Path, relative_path: &str) -> Result<SkillFileContentDto, AppError> {
    let entry = crate::core::content_hash::list_content_files(dir)
        .into_iter()
        .find(|entry| entry.relative_path == relative_path)
        .ok_or_else(|| AppError::not_found(format!("File not found in skill: {relative_path}")))?;
    // Judge the size before reading, so a large model or archive in the skill
    // is not pulled into memory just to be reported as too large.
    let too_large = std::fs::metadata(&entry.path)
        .map(|m| m.len() > MAX_DIFF_FILE_BYTES as u64)
        .unwrap_or(false);
    let (kind, text) = if too_large {
        ("too_large", None)
    } else {
        // A read failure (permissions, a file removed since the walk) is an
        // error, not "binary": classify_diff_bytes treats None as binary for
        // the diff, where it means a side without the file.
        let bytes = std::fs::read(&entry.path)
            .map_err(|e| AppError::io(format!("Failed to read {relative_path}: {e}")))?;
        classify_diff_bytes(Some(bytes))
    };
    Ok(SkillFileContentDto {
        relative_path: entry.relative_path,
        content_kind: kind.into(),
        text,
    })
}

#[tauri::command]
pub async fn list_skill_files(
    skill_id: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<Vec<SkillFileDto>, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let dir = skill_central_dir(&store, &skill_id)?;
        Ok(list_skill_files_in(&dir))
    })
    .await?
}

#[tauri::command]
pub async fn read_skill_file(
    skill_id: String,
    relative_path: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<SkillFileContentDto, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let dir = skill_central_dir(&store, &skill_id)?;
        read_skill_file_in(&dir, &relative_path)
    })
    .await?
}

/// Shows the skill's central copy in the file manager. The path comes from
/// the id, never from the frontend (same reasoning as `reveal_project_folder`).
#[tauri::command]
pub async fn reveal_skill_folder(
    skill_id: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let path = skill_central_dir(&store, &skill_id)?;
        if !path.is_dir() {
            return Err(AppError::invalid_input(format!(
                "Folder does not exist: {}",
                path.display()
            )));
        }
        // explorer.exe exits non-zero even when it succeeds, so the platform
        // branch is judged by `exit_is_failure` rather than checked here.
        let status = file_manager::reveal_item(&path).map_err(AppError::io)?;
        if file_manager::exit_is_failure(status.success()) {
            return Err(AppError::io(format!(
                "File manager exited with status: {status}"
            )));
        }
        Ok(())
    })
    .await?
}

/// Files larger than this are flagged but not sent to the frontend — the
/// line diff is O(n²), so previewing a huge file would hang the UI.
pub(crate) const MAX_DIFF_FILE_BYTES: usize = 256 * 1024;

/// Classify a file's bytes for diffing: oversized and binary files get a
/// summary row instead of a text body.
fn classify_diff_bytes(bytes: Option<Vec<u8>>) -> (&'static str, Option<String>) {
    match bytes {
        Some(b) if b.len() > MAX_DIFF_FILE_BYTES => ("too_large", None),
        Some(b) if b.contains(&0) => ("binary", None),
        Some(b) => match String::from_utf8(b) {
            Ok(text) => ("text", Some(text)),
            Err(_) => ("binary", None),
        },
        None => ("binary", None),
    }
}

/// The source diff is a preview, so it is bounded however many files differ
/// (#658: 5,000+ changed files took the window to 13 GB). At most this many
/// entries are listed; the scan stops at the next difference.
const MAX_DIFF_ENTRIES: usize = 200;

/// Text sent across all entries, both sides together. Entries past it are
/// listed without their text (`"omitted"`).
const MAX_DIFF_TEXT_BYTES: usize = 2 * 1024 * 1024;

/// One side of a file pair: read only when small enough to preview, so a
/// large model or archive in the skill is never pulled into memory.
enum DiffSide {
    Bytes(Vec<u8>),
    TooLarge(u64),
    Unreadable,
}

fn read_diff_side(path: &Path) -> DiffSide {
    use std::io::Read;
    let len = match std::fs::metadata(path) {
        Ok(m) if m.len() > MAX_DIFF_FILE_BYTES as u64 => return DiffSide::TooLarge(m.len()),
        Ok(m) => m.len(),
        Err(_) => return DiffSide::Unreadable,
    };
    // Read no more than the limit even if the file grew since the stat.
    let mut bytes = Vec::with_capacity(len as usize);
    let read = std::fs::File::open(path)
        .and_then(|f| f.take(MAX_DIFF_FILE_BYTES as u64 + 1).read_to_end(&mut bytes));
    match read {
        Ok(_) if bytes.len() > MAX_DIFF_FILE_BYTES => DiffSide::TooLarge(bytes.len() as u64),
        Ok(_) => DiffSide::Bytes(bytes),
        Err(_) => DiffSide::Unreadable,
    }
}

fn classify_diff_side(side: DiffSide) -> (&'static str, Option<String>) {
    match side {
        DiffSide::Bytes(bytes) => classify_diff_bytes(Some(bytes)),
        DiffSide::TooLarge(_) => ("too_large", None),
        DiffSide::Unreadable => ("binary", None),
    }
}

/// Compare two files too large to preview a block at a time.
fn same_large_file(a: &Path, b: &Path) -> bool {
    use std::io::Read;
    fn fill(file: &mut std::fs::File, buf: &mut [u8]) -> Option<usize> {
        let mut filled = 0;
        while filled < buf.len() {
            match file.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(_) => return None,
            }
        }
        Some(filled)
    }
    let (Ok(mut fa), Ok(mut fb)) = (std::fs::File::open(a), std::fs::File::open(b)) else {
        return false;
    };
    let mut ba = vec![0u8; 64 * 1024];
    let mut bb = vec![0u8; 64 * 1024];
    loop {
        match (fill(&mut fa, &mut ba), fill(&mut fb, &mut bb)) {
            (Some(na), Some(nb)) if na == nb && ba[..na] == bb[..nb] => {
                if na == 0 {
                    return true;
                }
            }
            _ => return false,
        }
    }
}

struct SourceDiffEntries {
    entries: Vec<SkillSourceDiffEntryDto>,
    truncated: bool,
}

/// Diff the whole content scope of two skill directories. `original_dir` is
/// the central copy (old), `updated_dir` is the source (new). Uses the same
/// file enumeration as the hash so it reports exactly what flips the badge,
/// within the preview's limits ([`MAX_DIFF_ENTRIES`], [`MAX_DIFF_TEXT_BYTES`]).
fn build_source_diff_entries(original_dir: &Path, updated_dir: &Path) -> SourceDiffEntries {
    use crate::core::content_hash::{self, ContentEntry};
    use std::collections::BTreeMap;

    let index = |dir: &Path| -> BTreeMap<String, ContentEntry> {
        content_hash::list_content_files(dir)
            .into_iter()
            .map(|e| (e.relative_path.clone(), e))
            .collect()
    };
    let original = index(original_dir);
    let updated = index(updated_dir);

    let mut keys: Vec<&String> = original.keys().chain(updated.keys()).collect();
    keys.sort();
    keys.dedup();

    let mut entries = Vec::new();
    let mut text_bytes = 0usize;
    let mut truncated = false;
    for key in keys {
        let entry = match (original.get(key), updated.get(key)) {
            (None, Some(u)) => {
                let (kind, text) = classify_diff_side(read_diff_side(&u.path));
                SkillSourceDiffEntryDto {
                    relative_path: key.clone(),
                    status: "added".into(),
                    content_kind: kind.into(),
                    original_text: None,
                    updated_text: text,
                    executable_before: false,
                    executable_after: u.is_executable(),
                }
            }
            (Some(o), None) => {
                let (kind, text) = classify_diff_side(read_diff_side(&o.path));
                SkillSourceDiffEntryDto {
                    relative_path: key.clone(),
                    status: "removed".into(),
                    content_kind: kind.into(),
                    original_text: text,
                    updated_text: None,
                    executable_before: o.is_executable(),
                    executable_after: false,
                }
            }
            (Some(o), Some(u)) => {
                let o_side = read_diff_side(&o.path);
                let u_side = read_diff_side(&u.path);
                let exec_before = o.is_executable();
                let exec_after = u.is_executable();
                let bytes_equal = match (&o_side, &u_side) {
                    (DiffSide::Bytes(a), DiffSide::Bytes(b)) => a == b,
                    (DiffSide::TooLarge(a), DiffSide::TooLarge(b)) => {
                        a == b && same_large_file(&o.path, &u.path)
                    }
                    _ => false,
                };

                if bytes_equal {
                    if exec_before == exec_after {
                        continue; // unchanged — must match the hash's verdict
                    }
                    SkillSourceDiffEntryDto {
                        relative_path: key.clone(),
                        status: "modified".into(),
                        content_kind: "permission_only".into(),
                        original_text: None,
                        updated_text: None,
                        executable_before: exec_before,
                        executable_after: exec_after,
                    }
                } else {
                    let (o_kind, o_text) = classify_diff_side(o_side);
                    let (u_kind, u_text) = classify_diff_side(u_side);
                    let (kind, original_text, updated_text) =
                        if o_kind == "text" && u_kind == "text" {
                            ("text", o_text, u_text)
                        } else if o_kind == "too_large" || u_kind == "too_large" {
                            ("too_large", None, None)
                        } else {
                            ("binary", None, None)
                        };
                    SkillSourceDiffEntryDto {
                        relative_path: key.clone(),
                        status: "modified".into(),
                        content_kind: kind.into(),
                        original_text,
                        updated_text,
                        executable_before: exec_before,
                        executable_after: exec_after,
                    }
                }
            }
            (None, None) => continue,
        };

        if entries.len() == MAX_DIFF_ENTRIES {
            truncated = true;
            break;
        }
        let mut entry = entry;
        fit_text_budget(&mut entry, &mut text_bytes);
        entries.push(entry);
    }

    SourceDiffEntries { entries, truncated }
}

/// Keep `entry`'s text if it fits in what is left of [`MAX_DIFF_TEXT_BYTES`]
/// after `text_bytes`; otherwise list it without its text (`"omitted"`).
fn fit_text_budget(entry: &mut SkillSourceDiffEntryDto, text_bytes: &mut usize) {
    if entry.content_kind != "text" {
        return;
    }
    let size = entry.original_text.as_ref().map_or(0, String::len)
        + entry.updated_text.as_ref().map_or(0, String::len);
    if *text_bytes + size > MAX_DIFF_TEXT_BYTES {
        entry.content_kind = "omitted".into();
        entry.original_text = None;
        entry.updated_text = None;
    } else {
        *text_bytes += size;
    }
}

/// The changes git found in a skill as diff entries, within the preview's
/// text budget.
pub(crate) fn repo_diff_entries(changes: repo_skill_diff::Changes) -> RepoSkillDiffListDto {
    use repo_skill_diff::{ChangeKind, Content};

    let side = |content: Content| match content {
        Content::Bytes(bytes) => classify_diff_bytes(Some(bytes)),
        Content::TooLarge => ("too_large", None),
        Content::Absent => ("binary", None),
    };
    let mut text_bytes = 0usize;
    let entries = changes
        .files
        .into_iter()
        .map(|change| {
            let same_bytes = matches!(
                (&change.before, &change.after),
                (Content::Bytes(a), Content::Bytes(b)) if a == b
            );
            let (status, content_kind, original_text, updated_text) = match change.kind {
                ChangeKind::Added => {
                    let (kind, text) = side(change.after);
                    ("added", kind, None, text)
                }
                ChangeKind::Removed => {
                    let (kind, text) = side(change.before);
                    ("removed", kind, text, None)
                }
                ChangeKind::Modified if same_bytes => ("modified", "permission_only", None, None),
                ChangeKind::Modified => {
                    let (o_kind, o_text) = side(change.before);
                    let (u_kind, u_text) = side(change.after);
                    if o_kind == "text" && u_kind == "text" {
                        ("modified", "text", o_text, u_text)
                    } else if o_kind == "too_large" || u_kind == "too_large" {
                        ("modified", "too_large", None, None)
                    } else {
                        ("modified", "binary", None, None)
                    }
                }
            };
            let mut entry = SkillSourceDiffEntryDto {
                relative_path: change.path,
                status: status.into(),
                content_kind: content_kind.into(),
                original_text,
                updated_text,
                executable_before: change.exec_before,
                executable_after: change.exec_after,
            };
            fit_text_budget(&mut entry, &mut text_bytes);
            entry
        })
        .collect();
    RepoSkillDiffListDto {
        entries,
        truncated: changes.truncated,
        error: None,
    }
}

fn repo_diff_list(changes: Result<repo_skill_diff::Changes, String>) -> RepoSkillDiffListDto {
    match changes {
        Ok(changes) => repo_diff_entries(changes),
        Err(error) => RepoSkillDiffListDto {
            entries: Vec::new(),
            truncated: false,
            error: Some(error),
        },
    }
}

const REPO_DIFF_LIMITS: repo_skill_diff::Limits = repo_skill_diff::Limits {
    max_files: MAX_DIFF_ENTRIES,
    max_file_bytes: MAX_DIFF_FILE_BYTES as u64,
};

/// The clone holding the Git project skill `skill_id`, and the skill's folder.
fn repo_skill_dirs(store: &SkillStore, skill_id: &str) -> Result<(PathBuf, PathBuf), AppError> {
    let skill = store
        .get_skill_by_id(skill_id)
        .map_err(AppError::db)?
        .ok_or_else(|| AppError::not_found("Skill not found"))?;
    if skill.source_type != repo_library::SOURCE_TYPE_REPO {
        return Err(AppError::invalid_input("Not a Git project skill"));
    }
    let skill_dir = PathBuf::from(&skill.central_path);
    if !skill_dir.is_dir() {
        return Err(AppError::not_found("The skill's folder is not on disk"));
    }
    let root = repo_library::enclosing_repo_root(&skill_dir, &central_repo::skills_dir())
        .ok_or_else(|| AppError::not_found("The skill is not in a Git project"))?;
    Ok((root, skill_dir))
}

/// The versions a Git project skill can be compared with: its author's, for
/// a skill moved in, else the remote's; `None` when it has neither.
#[tauri::command]
pub async fn get_skill_compare_versions(
    skill_id: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<Option<skill_compare::Versions>, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (root, skill_dir) = repo_skill_dirs(&store, &skill_id)?;
        Ok(skill_compare::versions(&root, &skill_dir))
    })
    .await?
}

#[derive(Debug, Serialize)]
pub struct SkillCompareDto {
    /// The skill is not in that version.
    pub missing: bool,
    /// That version → the files on disk.
    #[serde(flatten)]
    pub list: RepoSkillDiffListDto,
}

/// A Git project skill on disk against the version `sha` of the other side.
/// Read-only.
#[tauri::command]
pub async fn get_skill_compare_at(
    skill_id: String,
    sha: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<SkillCompareDto, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (root, skill_dir) = repo_skill_dirs(&store, &skill_id)?;
        let compared = skill_compare::compare_at(&root, &skill_dir, &sha, REPO_DIFF_LIMITS);
        Ok(match compared {
            Ok(compared) => SkillCompareDto {
                missing: compared.missing,
                list: repo_diff_entries(compared.changes),
            },
            Err(err) => SkillCompareDto {
                missing: false,
                list: repo_diff_list(Err(format!("{err:#}"))),
            },
        })
    })
    .await?
}

/// What changed in a Git project skill: the changes not committed, what the
/// remote changed since the commit the branch shares with it, and for a skill
/// moved in, what its author changed since and how it differs from the
/// author's latest, as of the last fetch. Read-only.
#[tauri::command]
pub async fn get_repo_skill_changes(
    skill_id: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<RepoSkillChangesDto, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || repo_skill_changes(&store, &skill_id)).await?
}

fn repo_skill_changes(store: &SkillStore, skill_id: &str) -> Result<RepoSkillChangesDto, AppError> {
    let (root, skill_dir) = repo_skill_dirs(store, skill_id)?;
    let library = central_repo::skills_dir();
    let limits = REPO_DIFF_LIMITS;
    let rel = root
        .strip_prefix(&library)
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let others = repo_library::is_others_repo(store, &rel);
    let mine = if others {
        repo_skill_diff::Mine::SinceUpstream
    } else {
        repo_skill_diff::Mine::SinceHead
    };
    let changes = repo_skill_diff::skill_changes(&root, &skill_dir, mine, limits);
    let source = crate::core::source_tracking::skill_source_diff(store, &root, &skill_dir, limits)
        .map(|diff| RepoSkillSourceDto {
            url: diff.url,
            fetched_at: diff.fetched_at,
            change: diff.change,
            tracked: diff.tracked,
            author: diff.author.map(repo_diff_list),
            compare: diff.compare.map(repo_diff_list),
        });
    let fetched_at = crate::core::repo_fetch::read_state(store)
        .remove(&rel)
        .and_then(|fetch| fetch.succeeded_at);
    Ok(RepoSkillChangesDto {
        mine: repo_diff_list(changes.mine),
        others,
        author: changes.remote.map(|remote| RepoSkillAuthorDiffDto {
            upstream: remote.upstream,
            fetched_at,
            list: repo_diff_list(remote.changes),
        }),
        source,
    })
}

#[tauri::command]
pub async fn get_skill_source_diff(
    skill_id: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<SkillSourceDiffDto, AppError> {
    let store = store.inner().clone();
    let proxy_url = store.proxy_url();
    tauri::async_runtime::spawn_blocking(move || {
        let skill = store
            .get_skill_by_id(&skill_id)
            .map_err(AppError::db)?
            .ok_or_else(|| AppError::not_found("Skill not found"))?;

        let central_dir = PathBuf::from(&skill.central_path);
        let source_label = source_label_for_skill(&skill);

        if matches!(skill.source_type.as_str(), "local" | "import") {
            let source_path = skill.source_ref.as_ref().ok_or_else(|| {
                AppError::not_found("Local skill is missing its original source path")
            })?;
            let source_dir = PathBuf::from(source_path);
            if !source_dir.exists() {
                return Err(AppError::not_found("Original source path no longer exists"));
            }
            let diff = build_source_diff_entries(&central_dir, &source_dir);
            return Ok(SkillSourceDiffDto {
                skill_id,
                source_label,
                revision: "workspace".to_string(),
                entries: diff.entries,
                truncated: diff.truncated,
            });
        }

        if !matches!(skill.source_type.as_str(), "git" | "skillssh") {
            return Err(AppError::invalid_input(
                "Skill does not support source diff preview",
            ));
        }

        let git_source = git_source_from_skill(&skill)?;
        git_fetcher::validate_git_url(&git_source.clone_url).map_err(AppError::git)?;
        let remote_revision = git_fetcher::resolve_remote_revision(
            &git_source.clone_url,
            git_source.branch.as_deref(),
            proxy_url.as_deref(),
        )
        .map_err(AppError::git)?;

        let temp_dir = git_fetcher::clone_repo_ref_scoped(
            &git_source.clone_url,
            git_source.branch.as_deref(),
            git_source.subpath.as_deref(),
            None,
            proxy_url.as_deref(),
            None,
        )
        .map_err(AppError::classify_git_error)?;

        let result = (|| -> Result<SkillSourceDiffDto, AppError> {
            git_fetcher::checkout_revision(&temp_dir, &remote_revision).map_err(AppError::git)?;
            let skill_dir = resolve_skill_dir(
                &temp_dir,
                git_source.subpath.as_deref(),
                git_source.locator_skill_id.as_deref(),
            )?;
            let diff = build_source_diff_entries(&central_dir, &skill_dir);
            Ok(SkillSourceDiffDto {
                skill_id,
                source_label,
                revision: remote_revision,
                entries: diff.entries,
                truncated: diff.truncated,
            })
        })();

        git_fetcher::cleanup_temp(&temp_dir);
        result
    })
    .await?
}

fn read_skill_document_from_dir(dir: &Path) -> Result<(String, String), AppError> {
    let candidates = [
        "SKILL.md",
        "skill.md",
        "CLAUDE.md",
        "claude.md",
        "README.md",
        "readme.md",
    ];

    for name in &candidates {
        let path = dir.join(name);
        if path.exists() {
            let content = std::fs::read_to_string(&path)?;
            return Ok((name.to_string(), content));
        }
    }

    for e in WalkDir::new(dir).max_depth(4).into_iter().flatten() {
        let fname = e.file_name().to_string_lossy();
        if candidates.contains(&fname.as_ref()) {
            let content = std::fs::read_to_string(e.path())?;
            return Ok((fname.to_string(), content));
        }
    }

    Err(AppError::not_found("No documentation file found"))
}

fn source_label_for_skill(skill: &SkillRecord) -> String {
    match skill.source_type.as_str() {
        "skillssh" => "skills.sh".to_string(),
        "git" => "Git".to_string(),
        "local" => "Local".to_string(),
        "import" => "Imported".to_string(),
        other => other.to_string(),
    }
}

/// The clones in the library, including ones last seen but now missing.
#[tauri::command]
pub async fn list_library_repos() -> Result<Vec<repo_library::LibraryRepo>, AppError> {
    tauri::async_runtime::spawn_blocking(|| Ok(repo_library::list_repos())).await?
}

/// For each Git project skill that names other skills of its clone as
/// `/name`, their ids: a hint at what has to be deployed with it.
#[tauri::command]
pub async fn get_skill_calls(
    store: State<'_, Arc<SkillStore>>,
) -> Result<std::collections::BTreeMap<String, Vec<String>>, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::core::skill_calls::direct_calls(&store).map_err(AppError::db)
    })
    .await?
}

/// Git status of every clone in the library, without fetching.
#[tauri::command]
pub async fn list_library_repo_status(
    store: State<'_, Arc<SkillStore>>,
) -> Result<Vec<crate::core::repo_status::RepoStatus>, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || Ok(crate::core::repo_status::list_status(&store)))
        .await?
}

/// Fetch the clones in the library, then the authors' repositories of the
/// skills moved out of them (after, so a new cache is seeded from a clone
/// just fetched), and whether any was tried. Without `force`, one tried in
/// the last ten minutes is not fetched again. A failed fetch is part of the
/// status, not an error here. With 「自動套用更新」 on, the clones that can
/// be are then fast-forwarded.
#[tauri::command]
pub async fn fetch_library_repos(
    force: bool,
    store: State<'_, Arc<SkillStore>>,
) -> Result<repo_update::FetchReport, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        repo_update::fetch_and_update(&store, force).map_err(AppError::io)
    })
    .await?
}

/// Fast-forward a library clone to its upstream as of the last fetch (the
/// 「更新」 button of the Git Repo page).
#[tauri::command]
pub async fn update_library_repo(
    rel_path: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || repo_update::update_repo(&store, &rel_path))
        .await?
}

/// Remove a clone in the library: its folder goes to the Trash, its skills'
/// records and links go. Returns how many records were cleared.
#[tauri::command]
pub async fn remove_library_repo(
    rel_path: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<usize, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || repo_library::remove_repo(&store, &rel_path))
        .await?
}

/// Forget a missing clone: its skills' records and links go with it.
/// Returns how many records were cleared.
#[tauri::command]
pub async fn forget_library_repo(
    rel_path: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<usize, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || repo_library::forget_repo(&store, &rel_path))
        .await?
}

/// Git project skills hidden because the checked-out branch of their clone
/// does not have them, with the branches and tags that do.
#[tauri::command]
pub async fn list_hidden_repo_skills(
    store: State<'_, Arc<SkillStore>>,
) -> Result<Vec<repo_library::HiddenRepoSkill>, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        repo_library::list_hidden(&store).map_err(AppError::db)
    })
    .await?
}

/// Reconnect a missing clone to the folder in the library it moved to.
#[tauri::command]
pub async fn relink_library_repo(
    from_rel_path: String,
    to_rel_path: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<repo_library::RelinkReport, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        repo_library::relink_repo(&store, &from_rel_path, &to_rel_path)
    })
    .await?
}

/// Look for skills that appeared in, or changed inside, the clones in the
/// library, and record them.
#[tauri::command]
pub async fn rescan_library_repos(
    store: State<'_, Arc<SkillStore>>,
) -> Result<crate::core::repo_library::RepoSyncReport, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::core::repo_library::sync_repo_skills(&store).map_err(AppError::db)
    })
    .await?
}

const SKILL_NOT_FOUND: &str = "Skill not found";
/// Why a Git project skill is not deleted: its folder is in the user's clone.
pub const REPO_SKILL_IN_CLONE: &str =
    "This skill is in a Git repository: delete its folder there, and the app follows";

#[tauri::command]
pub async fn delete_managed_skill(
    skill_id: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let result = delete_managed_skills_by_ids(&store, std::slice::from_ref(&skill_id))?;
        if result.deleted == 0 {
            // Say why: a refusal (outside the library, inside a clone) is not
            // "not found".
            return Err(match result.errors.into_iter().next() {
                Some(reason) if reason != SKILL_NOT_FOUND => AppError::invalid_input(reason),
                _ => AppError::not_found(SKILL_NOT_FOUND),
            });
        }
        Ok(())
    })
    .await?
}

#[tauri::command]
pub async fn delete_managed_skills(
    skill_ids: Vec<String>,
    store: State<'_, Arc<SkillStore>>,
) -> Result<BatchDeleteSkillsResult, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || delete_managed_skills_by_ids(&store, &skill_ids))
        .await?
}

/// Why `delete_managed_skills_by_ids` would leave this skill alone, if it
/// would: a preview (the CLI's dry run) refuses exactly what the delete does.
pub fn delete_refusal(skill: &SkillRecord) -> Result<(), AppError> {
    let dir = library_dir(&skill.central_path)?;
    if skill.source_type == repo_library::SOURCE_TYPE_REPO {
        // A Git project skill's folder is the user's, in their clone, and the
        // app never deletes it; while it is there the next scan would record
        // it again, so it is deleted in the repository. Only the record of
        // one whose folder is gone (off the checked-out branch, or deleted)
        // is removed, with its deployments.
        if dir.is_dir() {
            return Err(AppError::invalid_input(REPO_SKILL_IN_CLONE));
        }
        Ok(())
    } else {
        repo_library::ensure_path_not_in_repo(&dir, "delete")
    }
}

pub fn delete_managed_skills_by_ids(
    store: &SkillStore,
    skill_ids: &[String],
) -> Result<BatchDeleteSkillsResult, AppError> {
    sync_metadata::with_repo_lock("delete skills", || {
        let mut deleted = 0;
        let mut failed = Vec::new();
        let mut errors = Vec::new();

        for skill_id in skill_ids {
            let Some(skill) = store.get_skill_by_id(skill_id)? else {
                store.log_audit(
                    AuditDraft::new("remove")
                        .skill(skill_id.clone(), "")
                        .fail("not found"),
                );
                failed.push(skill_id.clone());
                errors.push(SKILL_NOT_FOUND.to_string());
                continue;
            };

            // Checked before anything is removed, deployments included.
            if let Err(error) = delete_refusal(&skill) {
                store.log_audit(
                    AuditDraft::new("remove")
                        .skill(skill_id.clone(), skill.name.clone())
                        .fail(error.to_string()),
                );
                failed.push(skill_id.clone());
                errors.push(error.to_string());
                continue;
            }

            let targets = store.get_targets_for_skill(skill_id)?;
            for target in &targets {
                sync_engine::remove_recorded_target_or_warn(
                    &PathBuf::from(&target.target_path),
                    &target.mode,
                );
            }

            // A Git project skill got here only with its folder gone: just
            // its record goes.
            let unrecord_only = skill.source_type == repo_library::SOURCE_TYPE_REPO;
            let central = PathBuf::from(&skill.central_path);
            if !unrecord_only && central.exists() {
                std::fs::remove_dir_all(&central).ok();
            }

            store.delete_skill(skill_id)?;
            let draft = AuditDraft::new("remove").skill(skill_id.clone(), skill.name.clone());
            let draft = if unrecord_only {
                draft.detail("record only; its folder is gone from the git repository")
            } else {
                draft
            };
            store.log_audit(draft.ok());
            deleted += 1;
        }

        if deleted > 0 {
            sync_metadata::write_all_from_db_unlocked(store)?;
        }

        Ok(BatchDeleteSkillsResult {
            deleted,
            failed,
            errors,
        })
    })
    .map_err(AppError::db)
}

/// Append an audit log entry summarising an install attempt.
/// `source_label` is short text identifying the source (e.g. "local", "git", "skillssh").
fn log_install_outcome(
    store: &SkillStore,
    source_label: &str,
    outcome: Result<&(String, String), &AppError>,
) {
    let draft = AuditDraft::new("install").detail(source_label);
    let draft = match outcome {
        Ok((id, name)) => draft.skill(id.clone(), name.clone()).ok(),
        Err(e) => draft.fail(e.to_string()),
    };
    store.log_audit(draft);
}

fn log_update_outcome(
    store: &SkillStore,
    skill_id: &str,
    source_label: &str,
    outcome: Result<&UpdateSkillResult, &AppError>,
) {
    let mut draft = AuditDraft::new("update").detail(source_label);
    match outcome {
        Ok(result) if !result.pending_removals.is_empty() => {
            // Held back, not applied. Recording it as a successful "unchanged"
            // would make the audit trail disagree with what actually happened.
            draft = draft
                .skill(result.skill.id.clone(), result.skill.name.clone())
                .detail(format!(
                    "{source_label}; held back — would remove {} path(s)",
                    result.pending_removals.len()
                ))
                .ok();
        }
        Ok(result) => {
            draft = draft
                .skill(result.skill.id.clone(), result.skill.name.clone())
                .detail(if result.content_changed {
                    format!("{source_label}; content changed")
                } else {
                    format!("{source_label}; unchanged")
                })
                .ok();
        }
        Err(e) => {
            let name = store
                .get_skill_by_id(skill_id)
                .ok()
                .flatten()
                .map(|s| s.name)
                .unwrap_or_default();
            draft = draft.skill(skill_id.to_string(), name).fail(e.to_string());
        }
    }
    store.log_audit(draft);
}

fn log_reimport_outcome(
    store: &SkillStore,
    skill_id: &str,
    outcome: Result<&ReimportSkillResult, &AppError>,
) {
    let mut draft = AuditDraft::new("update").detail("local");
    match outcome {
        Ok(result) if !result.pending_removals.is_empty() => {
            draft = draft
                .skill(result.skill.id.clone(), result.skill.name.clone())
                .detail(format!(
                    "local; held back — would remove {} path(s)",
                    result.pending_removals.len()
                ))
                .ok();
        }
        Ok(result) => {
            draft = draft
                .skill(result.skill.id.clone(), result.skill.name.clone())
                .ok();
        }
        Err(e) => {
            let name = store
                .get_skill_by_id(skill_id)
                .ok()
                .flatten()
                .map(|s| s.name)
                .unwrap_or_default();
            draft = draft.skill(skill_id.to_string(), name).fail(e.to_string());
        }
    }
    store.log_audit(draft);
}

#[tauri::command]
pub async fn install_local(
    source_path: String,
    name: Option<String>,
    store: State<'_, Arc<SkillStore>>,
) -> Result<InstallLocalResult, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let outcome = (|| -> Result<(String, String), AppError> {
            let path = PathBuf::from(&source_path);
            let metadata = InstallSourceMetadata {
                source_type: "local".to_string(),
                source_ref: Some(source_path.clone()),
                source_ref_resolved: None,
                source_subpath: None,
                source_branch: None,
                source_revision: None,
                remote_revision: None,
                update_status: "local_only".to_string(),
            };
            let _lock =
                RepoLock::acquire_foreground("install local skill").map_err(AppError::db)?;
            let result =
                installer::install_from_local(&path, name.as_deref()).map_err(AppError::io)?;
            let skill_name = result.name.clone();
            // Install only adds the skill to the central library; preset
            // membership is an explicit action (see issue #213).
            let skill_id = store_installed_skill_unlocked(&store, &result, &metadata, None)?;
            Ok((skill_id, skill_name))
        })();
        log_install_outcome(&store, "local", outcome.as_ref());
        outcome.map(|(skill_id, name)| InstallLocalResult { skill_id, name })
    })
    .await?
}

/// Install a skill a website publishes itself (skills.sh `/site/<domain>/<skill>`).
/// It is a snapshot: there is no repository to check for updates against.
fn install_site_skill(
    store: &SkillStore,
    site_url: &str,
    name: Option<&str>,
    proxy_url: Option<&str>,
    emit_progress: &dyn Fn(&str),
    cancel: &AtomicBool,
) -> Result<(String, String), AppError> {
    emit_progress("cloning");
    let downloaded =
        well_known::download_site_skill(site_url, proxy_url).map_err(AppError::network)?;
    let result = (|| -> Result<(String, String), AppError> {
        emit_progress("installing");
        let _lock = RepoLock::acquire_foreground("install website skill").map_err(AppError::db)?;
        // Checked once the lock is held, right before anything is written: the
        // download is not interruptible and the lock can take a while, and a
        // cancel during either must still leave the library untouched.
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(AppError::cancelled("Installation cancelled by user"));
        }
        let (skill_id, result) = install_site_skill_dir(
            store,
            site_url,
            &downloaded.skill_dir,
            name,
            &downloaded.resolved_url,
            downloaded.revision.clone(),
            None,
        )?;
        Ok((skill_id, result.name))
    })();
    well_known::cleanup_temp(&downloaded.temp_dir);
    result
}

/// Put a downloaded website skill into the library; the caller holds the repo
/// lock. Every entry point records the canonical skills.sh URL, so reinstalling
/// from the market, a pasted link or the CLI lands on the same record and
/// directory instead of adding a `-2` copy.
pub fn install_site_skill_dir(
    store: &SkillStore,
    site_url: &str,
    skill_dir: &Path,
    name: Option<&str>,
    resolved_url: &str,
    revision: Option<String>,
    active_scenario_id: Option<&str>,
) -> Result<(String, installer::InstallResult), AppError> {
    let site = well_known::parse_site_ref(site_url)
        .map_err(|error| AppError::invalid_input(error.to_string()))?;
    let source_ref = site.canonical_url();
    let base_name = match name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(custom) => skill_metadata::sanitize_skill_name(custom)
            .ok_or_else(|| AppError::invalid_input(format!("Invalid skill name: '{custom}'")))?,
        None => site.skill_name,
    };
    let (install_name, destination) =
        resolve_install_target(store, "well-known", &source_ref, &base_name)?;
    let result = installer::install_skill_dir_to_destination(skill_dir, &install_name, &destination)
        .map_err(AppError::io)?;
    let metadata = InstallSourceMetadata {
        source_type: "well-known".to_string(),
        source_ref: Some(source_ref),
        source_ref_resolved: Some(resolved_url.to_string()),
        source_subpath: None,
        source_branch: None,
        source_revision: revision.clone(),
        remote_revision: revision,
        update_status: "local_only".to_string(),
    };
    let skill_id = store_installed_skill_unlocked(store, &result, &metadata, active_scenario_id)?;
    Ok((skill_id, result))
}

#[tauri::command]
pub async fn install_git(
    repo_url: String,
    name: Option<String>,
    store: State<'_, Arc<SkillStore>>,
    cancel_registry: State<'_, Arc<InstallCancelRegistry>>,
    app_handle: tauri::AppHandle,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    let proxy_url = store.proxy_url();
    let registry = cancel_registry.inner().clone();
    let cancel_key = repo_url.clone();
    let cancel = registry.register(&cancel_key);
    let _cancel_guard = CancelRegistrationGuard::new(registry.clone(), cancel_key);

    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Emitter;
        let emit_progress = |phase: &str| {
            app_handle
                .emit(
                    "install-progress",
                    serde_json::json!({
                        "skill_id": repo_url,
                        "phase": phase,
                    }),
                )
                .ok();
        };

        if well_known::is_site_ref(&repo_url) {
            let outcome = install_site_skill(
                &store,
                &repo_url,
                name.as_deref(),
                proxy_url.as_deref(),
                &emit_progress,
                &cancel,
            );
            log_install_outcome(&store, "well-known", outcome.as_ref());
            outcome?;
            emit_progress("done");
            return Ok(());
        }

        let outcome = (|| -> Result<(String, String), AppError> {
            git_fetcher::validate_git_url(&repo_url).map_err(AppError::git)?;
            emit_progress("cloning");
            let parsed = git_fetcher::parse_git_source_resolved(&repo_url, proxy_url.as_deref());
            let app_for_progress = app_handle.clone();
            let url_for_progress = repo_url.clone();
            let progress_cb: git_fetcher::ProgressCallback = Box::new(move |msg: &str| {
                app_for_progress
                    .emit(
                        "install-progress",
                        serde_json::json!({
                            "skill_id": url_for_progress,
                            "phase": "cloning",
                            "detail": msg,
                        }),
                    )
                    .ok();
            });
            let temp_dir = git_fetcher::clone_repo_ref_scoped(
                &parsed.clone_url,
                parsed.branch.as_deref(),
                parsed.subpath.as_deref(),
                Some(&cancel),
                proxy_url.as_deref(),
                Some(progress_cb),
            )
            .map_err(AppError::classify_git_error)?;

            emit_progress("installing");
            let install_result = (|| -> Result<(String, String), AppError> {
                let _lock =
                    RepoLock::acquire_foreground("install git skill").map_err(AppError::db)?;
                let skill_dir = resolve_skill_dir(&temp_dir, parsed.subpath.as_deref(), None)?;
                let revision = git_fetcher::get_head_revision(&temp_dir).map_err(AppError::git)?;
                let result = installer::install_from_git_dir(&skill_dir, name.as_deref())
                    .map_err(AppError::io)?;
                let metadata = InstallSourceMetadata {
                    source_type: "git".to_string(),
                    source_ref: Some(parsed.original_url.clone()),
                    source_ref_resolved: Some(parsed.clone_url.clone()),
                    source_subpath: git_fetcher::relative_subpath(&temp_dir, &skill_dir),
                    source_branch: parsed.branch.clone(),
                    source_revision: Some(revision.clone()),
                    remote_revision: Some(revision),
                    update_status: "up_to_date".to_string(),
                };
                let skill_name = result.name.clone();
                let skill_id = store_installed_skill_unlocked(&store, &result, &metadata, None)?;
                Ok((skill_id, skill_name))
            })();

            git_fetcher::cleanup_temp(&temp_dir);
            install_result
        })();

        log_install_outcome(&store, "git", outcome.as_ref());
        outcome?;

        emit_progress("done");
        Ok(())
    })
    .await?
}

#[tauri::command]
pub async fn install_from_skillssh(
    source: String,
    skill_id: String,
    store: State<'_, Arc<SkillStore>>,
    cancel_registry: State<'_, Arc<InstallCancelRegistry>>,
    app_handle: tauri::AppHandle,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    let proxy_url = store.proxy_url();
    let registry = cancel_registry.inner().clone();
    let cancel_key_owned = format!("{}/{}", source, skill_id);
    let cancel = registry.register(&cancel_key_owned);
    let _cancel_guard = CancelRegistrationGuard::new(registry.clone(), cancel_key_owned);

    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Emitter;
        let skill_key = format!("{}/{}", source, skill_id);
        let emit_progress = |phase: &str| {
            app_handle
                .emit(
                    "install-progress",
                    serde_json::json!({
                        "skill_id": skill_key,
                        "phase": phase,
                    }),
                )
                .ok();
        };

        // skills.sh also lists skills that websites publish themselves; their
        // source is the site's domain, not a GitHub `owner/repo`.
        if !source.contains('/') {
            let site_url = format!("https://skills.sh/site/{source}/{skill_id}");
            let outcome = install_site_skill(
                &store,
                &site_url,
                None,
                proxy_url.as_deref(),
                &emit_progress,
                &cancel,
            );
            log_install_outcome(&store, "well-known", outcome.as_ref());
            outcome?;
            emit_progress("done");
            return Ok(());
        }

        let outcome = (|| -> Result<(String, String), AppError> {
            emit_progress("cloning");
            let repo_url = format!("https://github.com/{}.git", source);
            let app_for_progress = app_handle.clone();
            let skill_key_for_progress = skill_key.clone();
            let progress_cb: git_fetcher::ProgressCallback = Box::new(move |msg: &str| {
                app_for_progress
                    .emit(
                        "install-progress",
                        serde_json::json!({
                            "skill_id": skill_key_for_progress,
                            "phase": "cloning",
                            "detail": msg,
                        }),
                    )
                    .ok();
            });
            let temp_dir = git_fetcher::clone_repo_ref_with_progress(
                &repo_url,
                None,
                Some(&cancel),
                proxy_url.as_deref(),
                Some(progress_cb),
            )
            .map_err(AppError::classify_git_error)?;

            emit_progress("installing");
            let install_result = (|| -> Result<(String, String), AppError> {
                let _lock =
                    RepoLock::acquire_foreground("install skillssh skill").map_err(AppError::db)?;
                let skill_dir = resolve_skill_dir(&temp_dir, None, Some(&skill_id))?;
                let revision = git_fetcher::get_head_revision(&temp_dir).map_err(AppError::git)?;
                let source_ref = format!("{}/{}", source, skill_id);
                let (install_name, destination) =
                    resolve_skillssh_install_target(&store, &source_ref, &skill_id)?;
                let result = installer::install_skill_dir_to_destination(
                    &skill_dir,
                    &install_name,
                    &destination,
                )
                .map_err(AppError::io)?;
                let metadata = InstallSourceMetadata {
                    source_type: "skillssh".to_string(),
                    source_ref: Some(source_ref),
                    source_ref_resolved: Some(repo_url.clone()),
                    source_subpath: git_fetcher::relative_subpath(&temp_dir, &skill_dir),
                    source_branch: None,
                    source_revision: Some(revision.clone()),
                    remote_revision: Some(revision),
                    update_status: "up_to_date".to_string(),
                };
                let skill_name = result.name.clone();
                let new_id = store_installed_skill_unlocked(&store, &result, &metadata, None)?;
                Ok((new_id, skill_name))
            })();

            git_fetcher::cleanup_temp(&temp_dir);
            install_result
        })();

        log_install_outcome(&store, "skillssh", outcome.as_ref());
        outcome?;

        emit_progress("done");
        Ok(())
    })
    .await?
}

/// Clone a git repo and return a preview list of skills found, without installing.
/// The caller must follow up with `confirm_git_install` using the returned `temp_dir`.
#[tauri::command]
pub async fn preview_git_install(
    repo_url: String,
    store: State<'_, Arc<SkillStore>>,
    cancel_registry: State<'_, Arc<InstallCancelRegistry>>,
    app_handle: tauri::AppHandle,
) -> Result<GitPreviewResult, AppError> {
    let store = store.inner().clone();
    let proxy_url = store.get_setting("proxy_url").ok().flatten();
    let registry = cancel_registry.inner().clone();
    let cancel_key = repo_url.clone();
    let cancel = registry.register(&cancel_key);
    let _cancel_guard = CancelRegistrationGuard::new(registry.clone(), cancel_key);

    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Emitter;
        if well_known::is_site_ref(&repo_url) {
            app_handle
                .emit(
                    "install-progress",
                    serde_json::json!({
                        "skill_id": repo_url,
                        "phase": "cloning",
                    }),
                )
                .ok();
            let downloaded = well_known::download_site_skill(&repo_url, proxy_url.as_deref())
                .map_err(AppError::network)?;
            let result = (|| -> Result<GitPreviewResult, AppError> {
                if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(AppError::cancelled("Installation cancelled by user"));
                }
                let preview = git_preview_result(&downloaded.temp_dir, &downloaded.skill_dir, None);
                if preview.skills.is_empty() {
                    return Err(AppError::not_found("Downloaded source contains no skills"));
                }
                Ok(preview)
            })();
            if result.is_err() {
                well_known::cleanup_temp(&downloaded.temp_dir);
            }
            return result;
        }
        app_handle
            .emit(
                "install-progress",
                serde_json::json!({
                    "skill_id": repo_url,
                    "phase": "cloning",
                }),
            )
            .ok();

        let parsed = git_fetcher::parse_git_source_resolved(&repo_url, proxy_url.as_deref());
        let app_for_progress = app_handle.clone();
        let url_for_progress = repo_url.clone();
        let progress_cb: git_fetcher::ProgressCallback = Box::new(move |msg: &str| {
            app_for_progress
                .emit(
                    "install-progress",
                    serde_json::json!({
                        "skill_id": url_for_progress,
                        "phase": "cloning",
                        "detail": msg,
                    }),
                )
                .ok();
        });
        let temp_dir = git_fetcher::clone_repo_ref_scoped(
            &parsed.clone_url,
            parsed.branch.as_deref(),
            parsed.subpath.as_deref(),
            Some(&cancel),
            proxy_url.as_deref(),
            Some(progress_cb),
        )
        .map_err(AppError::classify_git_error)?;

        let build_preview = || -> Result<GitPreviewResult, AppError> {
            let skill_dir = resolve_skill_dir(&temp_dir, parsed.subpath.as_deref(), None)?;
            Ok(git_preview_result(&temp_dir, &skill_dir, Some(&parsed)))
        };

        build_preview().inspect_err(|_e| {
            git_fetcher::cleanup_temp(&temp_dir);
        })
    })
    .await?
}

/// The skills offered from `skill_dir`, checked out in `temp_dir`. A git
/// `source` can also be cloned whole; a website skill (`None`) cannot.
fn git_preview_result(
    temp_dir: &Path,
    skill_dir: &Path,
    source: Option<&git_fetcher::ParsedGitSource>,
) -> GitPreviewResult {
    let (dirs, skipped) = git_skill_dirs(skill_dir);
    let skills = dirs
        .iter()
        .map(|dir| {
            let meta = skill_metadata::parse_skill_md(dir);
            let rel_path = skill_rel_key(skill_dir, dir);
            let basename = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| rel_path.clone());
            let name = meta
                .name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(basename);
            GitSkillPreview {
                rel_path,
                name,
                description: meta.description,
            }
        })
        .collect();
    GitPreviewResult {
        temp_dir: temp_dir.to_string_lossy().to_string(),
        skills,
        skipped,
        clone_folder: source.map(|source| repo_clone::default_folder(&source.clone_url)),
        scoped: source
            .is_some_and(|source| source.subpath.as_deref().is_some_and(|s| !s.is_empty())),
        library_dir: central_repo::skills_dir().to_string_lossy().to_string(),
    }
}

/// Install selected skills from a previously cloned temp directory.
#[tauri::command]
pub async fn confirm_git_install(
    repo_url: String,
    temp_dir: String,
    items: Vec<SkillInstallItem>,
    store: State<'_, Arc<SkillStore>>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    let proxy_url = store.proxy_url();
    tauri::async_runtime::spawn_blocking(move || {
        if well_known::is_site_ref(&repo_url) {
            let temp_path = validate_clone_temp_path(&temp_dir)?;
            let result: Result<(), AppError> = (|| {
                if items.is_empty() {
                    return Ok(());
                }
                let skill_dir = well_known::skill_dir_from_temp(&temp_path)
                    .map_err(|error| AppError::invalid_input(error.to_string()))?;
                let all_dirs = collect_git_skill_dirs(&skill_dir);
                let _lock = RepoLock::acquire_foreground("confirm website skill install")
                    .map_err(AppError::db)?;
                for dir in &all_dirs {
                    let rel_key = skill_rel_key(&skill_dir, dir);
                    let item = match items.iter().find(|item| item.rel_path == rel_key) {
                        Some(item) => item,
                        None => continue,
                    };
                    install_site_skill_dir(
                        &store,
                        &repo_url,
                        dir,
                        Some(item.name.as_str()),
                        &repo_url,
                        None,
                        None,
                    )?;
                }
                Ok(())
            })();
            well_known::cleanup_temp(&temp_path);
            return result;
        }
        let temp_path = validate_clone_temp_path(&temp_dir)?;

        let result: Result<(), AppError> = (|| {
            if items.is_empty() {
                return Ok(());
            }

            let parsed = git_fetcher::parse_git_source_resolved(&repo_url, proxy_url.as_deref());
            let skill_dir = resolve_skill_dir(&temp_path, parsed.subpath.as_deref(), None)?;
            let all_dirs = collect_git_skill_dirs(&skill_dir);
            let revision = git_fetcher::get_head_revision(&temp_path).map_err(AppError::git)?;
            let _lock =
                RepoLock::acquire_foreground("confirm git install").map_err(AppError::db)?;

            for dir in &all_dirs {
                let rel_key = skill_rel_key(&skill_dir, dir);
                let item = match items.iter().find(|i| i.rel_path == rel_key) {
                    Some(i) => i,
                    None => continue,
                };
                let custom_name = item.name.trim();
                let install_name = if custom_name.is_empty() {
                    None
                } else {
                    Some(custom_name)
                };
                let result =
                    installer::install_from_git_dir(dir, install_name).map_err(AppError::io)?;
                let subpath = git_fetcher::relative_subpath(&temp_path, dir);
                let metadata = InstallSourceMetadata {
                    source_type: "git".to_string(),
                    source_ref: Some(repo_url.clone()),
                    source_ref_resolved: Some(parsed.clone_url.clone()),
                    source_subpath: subpath,
                    source_branch: parsed.branch.clone(),
                    source_revision: Some(revision.clone()),
                    remote_revision: Some(revision.clone()),
                    update_status: "up_to_date".to_string(),
                };
                store_installed_skill_unlocked(&store, &result, &metadata, None)?;
            }
            Ok(())
        })();

        // Always clean up temp directory, regardless of success or failure.
        git_fetcher::cleanup_temp(&temp_path);
        result
    })
    .await?
}

/// Clean up temp directory from a cancelled preview session.
#[tauri::command]
pub async fn cancel_git_preview(temp_dir: String) -> Result<(), AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        if let Ok(temp_path) = validate_clone_temp_path(&temp_dir) {
            git_fetcher::cleanup_temp(&temp_path);
        }
        Ok(())
    })
    .await?
}

/// Clone all of `repo_url` into the library folder `folder`, keeping its git
/// history, and record its skills. Cancel it with `cancel_install(repo_url)`.
#[tauri::command]
pub async fn clone_git_repo(
    repo_url: String,
    folder: String,
    store: State<'_, Arc<SkillStore>>,
    cancel_registry: State<'_, Arc<InstallCancelRegistry>>,
    app_handle: tauri::AppHandle,
) -> Result<CloneRepoResult, AppError> {
    let store = store.inner().clone();
    let registry = cancel_registry.inner().clone();
    let cancel = registry.register(&repo_url);
    let _cancel_guard = CancelRegistrationGuard::new(registry.clone(), repo_url.clone());

    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Emitter;
        let url = repo_url.clone();
        let emit = move |detail: Option<&str>| {
            app_handle
                .emit(
                    "install-progress",
                    serde_json::json!({
                        "skill_id": repo_url,
                        "phase": "cloning",
                        "detail": detail,
                    }),
                )
                .ok();
        };
        emit(None);
        clone_repo_internal(
            &store,
            &url,
            &folder,
            Some(&cancel),
            Some(Box::new(move |msg: &str| emit(Some(msg)))),
        )
    })
    .await?
}

/// [`clone_git_repo`] without the app: refuses a website skill and a folder
/// name the library cannot take, clones on the branch the URL names (the rest
/// of a `/tree/…` path is ignored: the whole repository is cloned), then scans
/// the library so the clone's skills are recorded at once.
pub fn clone_repo_internal(
    store: &SkillStore,
    repo_url: &str,
    folder: &str,
    cancel: Option<&Arc<AtomicBool>>,
    on_progress: Option<git_fetcher::ProgressCallback>,
) -> Result<CloneRepoResult, AppError> {
    if well_known::is_site_ref(repo_url) {
        return Err(AppError::invalid_input(
            "A website skill has no repository to clone",
        ));
    }
    if let Some(problem) = repo_clone::folder_problem(folder) {
        return Err(AppError::invalid_input(problem));
    }
    let proxy_url = store.proxy_url();
    let parsed = git_fetcher::parse_git_source_resolved(repo_url, proxy_url.as_deref());
    clone_resolved_repo(
        store,
        &parsed.clone_url,
        parsed.branch.as_deref(),
        folder,
        proxy_url.as_deref(),
        cancel,
        on_progress,
    )
}

/// The clone itself, from a URL git can use as it is.
fn clone_resolved_repo(
    store: &SkillStore,
    clone_url: &str,
    branch: Option<&str>,
    folder: &str,
    proxy_url: Option<&str>,
    cancel: Option<&Arc<AtomicBool>>,
    on_progress: Option<git_fetcher::ProgressCallback>,
) -> Result<CloneRepoResult, AppError> {
    repo_clone::clone_into_library(clone_url, branch, folder, proxy_url, cancel, on_progress)
        .map_err(AppError::classify_git_error)?;
    store.log_audit(
        AuditDraft::new("clone")
            .detail(format!(
                "git repository {folder} cloned from {}",
                repo_library::strip_url_credentials(clone_url)
            ))
            .ok(),
    );
    repo_library::sync_repo_skills(store).map_err(AppError::db)?;
    let root = central_repo::skills_dir().join(folder);
    let skills = store
        .get_all_skills()
        .map_err(AppError::db)?
        .iter()
        .filter(|skill| {
            skill.source_type == repo_library::SOURCE_TYPE_REPO
                && Path::new(&skill.central_path).starts_with(&root)
        })
        .count();
    Ok(CloneRepoResult {
        rel_path: folder.to_string(),
        skills,
    })
}

#[tauri::command]
pub async fn check_skill_update(
    skill_id: String,
    force: Option<bool>,
    store: State<'_, Arc<SkillStore>>,
) -> Result<ManagedSkillDto, AppError> {
    let store = store.inner().clone();
    let proxy_url = store.proxy_url();
    tauri::async_runtime::spawn_blocking(move || {
        let force = force.unwrap_or(false);
        // Resolve first, take the lock second. Holding it across `ls-remote`
        // meant one check of a slow remote could occupy the repository for the
        // whole round-trip and fail every concurrent operation (#315).
        let prefetched = prefetch_skill_remote(&store, &skill_id, force, proxy_url.as_deref());
        let _lock = RepoLock::acquire_foreground("check skill update").map_err(AppError::db)?;
        check_skill_update_internal_with_remote(&store, &skill_id, force, prefetched)
    })
    .await?
}

#[tauri::command]
pub async fn check_all_skill_updates(
    force: Option<bool>,
    store: State<'_, Arc<SkillStore>>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    let proxy_url = store.proxy_url();
    tauri::async_runtime::spawn_blocking(move || {
        let force_check = force.unwrap_or(false);
        let skills = store.get_all_skills().map_err(AppError::db)?;

        // ── Phase A: resolve every distinct remote once, concurrently ──
        // Collect the git-backed skills that still need a network check keyed by
        // (clone_url, branch). Skills installed from subdirectories of the same
        // monorepo collapse to a single `ls-remote`, and each remote is queried
        // off the central-repo lock so a slow remote (e.g. vercel/ai's ref
        // advertisement runs ~30s) never starves a concurrent check into a 20s
        // lock-timeout "busy" failure — the reason "检查全部" both crawled and
        // popped failures. Each remote also carries its subpath skills' installed
        // directories, so the monorepo siblings share one subtree fetch (#561).
        let mut remotes: HashMap<RemoteKey, HashSet<(String, String)>> = HashMap::new();
        for skill in &skills {
            if !matches!(skill.source_type.as_str(), "git" | "skillssh") {
                continue;
            }
            match should_skip_update_check(&store, skill, force_check) {
                Ok(true) => continue,
                Ok(false) => {}
                // A transient skip-decision error (e.g. a settings read) must not
                // abort the whole batch: fall through so Phase B still checks this
                // skill and collects any real failure per-skill, as before.
                Err(err) => log::warn!(
                    "check all: skip-decision for {} failed, checking anyway: {}",
                    skill.id,
                    err.message
                ),
            }
            if let Ok(source) = git_source_from_skill(skill) {
                let installed = installed_subtree(skill, &source);
                remotes
                    .entry(RemoteKey::from(source))
                    .or_default()
                    .extend(installed);
            }
        }
        let remote_revisions = if remotes.is_empty() {
            HashMap::new()
        } else {
            resolve_remotes_concurrent(remotes, proxy_url.clone())
        };

        // ── Phase B: apply the resolved revisions + local-source checks ──
        // Phase A already did every network read, so this loop only computes and
        // writes each skill's status columns. Re-take the central-repo lock per
        // skill around that write — the same guard the pre-concurrent code used so
        // a concurrent manual install/update can't race the `update_status` write
        // — but now the lock is never held across a slow `ls-remote`, because the
        // network happened off the lock in Phase A, and the apply step itself
        // can't reach the network. A skill whose source moved (or whose TTL
        // expired) between the two phases has no usable prefetch and is simply
        // left for the next round. Lock contention is still reported per skill
        // so the caller knows the check didn't complete for it.
        let mut failed = Vec::new();
        for skill in &skills {
            let prefetched = if matches!(skill.source_type.as_str(), "git" | "skillssh") {
                git_source_from_skill(skill)
                    .ok()
                    .and_then(|source| remote_revisions.get(&RemoteKey::from(source)).cloned())
            } else {
                None
            };
            let _lock = match RepoLock::acquire("check skill update") {
                Ok(lock) => lock,
                Err(err) => {
                    failed.push(format!("{}: {}", skill.id, err));
                    continue;
                }
            };
            if let Err(err) =
                check_skill_update_internal_with_remote(&store, &skill.id, force_check, prefetched)
            {
                // Surface the real per-skill reason so a batch that "just fails"
                // is diagnosable from the logs, not only the aggregated toast.
                log::warn!("check all: {} failed: {}", skill.id, err.message);
                failed.push(format!("{}: {}", skill.id, err));
            }
        }

        if failed.is_empty() {
            Ok(())
        } else {
            Err(AppError::internal(format!(
                "Failed to check {} skill(s): {}",
                failed.len(),
                failed.join("; ")
            )))
        }
    })
    .await?
}

/// A distinct remote to resolve once during a batch check. Several skills can
/// share one — e.g. many skills installed from subdirectories of a single
/// monorepo — so keying by (clone_url, branch) collapses the redundant network
/// queries the per-skill loop used to make.
#[derive(Clone, PartialEq, Eq, Hash)]
struct RemoteKey {
    clone_url: String,
    branch: Option<String>,
}

impl From<GitSkillSource> for RemoteKey {
    fn from(source: GitSkillSource) -> Self {
        RemoteKey {
            clone_url: source.clone_url,
            branch: source.branch,
        }
    }
}

impl RemoteKey {
    /// Whether `source` still points at this remote. Subpath is deliberately
    /// ignored: two subdirectories of one repo share a head revision.
    fn matches(&self, source: &GitSkillSource) -> bool {
        self.clone_url == source.clone_url && self.branch == source.branch
    }
}

/// A remote revision resolved off the central-repo lock, tagged with the remote
/// it was resolved for. The tag is what makes it safe to apply later: a
/// reinstall keeps a skill's row and repoints its source
/// (`update_skill_after_reinstall`), so the applying side re-derives the key
/// from the freshly read record and drops a prefetch that no longer matches.
#[derive(Clone)]
pub struct PrefetchedRemote {
    key: RemoteKey,
    result: Result<String, String>,
    /// The `(source_revision, subpath)` pairs whose directory is the same tree
    /// at the resolved revision — see [`git_fetcher::unchanged_subtrees`].
    unchanged: HashSet<(String, String)>,
    /// Why those directories could not be compared. A resolved head alone
    /// does not establish whether an installed subtree changed.
    comparison_error: Option<String>,
}

/// The directory a subpath skill was installed from, as `(revision, subpath)`.
/// `None` for a skill installed from the repository root, which keeps comparing
/// the whole repository's head.
fn installed_subtree(skill: &SkillRecord, source: &GitSkillSource) -> Option<(String, String)> {
    let subpath = source.subpath.as_deref().filter(|s| !s.is_empty())?;
    Some((skill.source_revision.clone()?, subpath.to_string()))
}

/// Resolve `key`'s head, then which of `installed` it leaves unchanged.
fn resolve_remote(
    key: RemoteKey,
    installed: &HashSet<(String, String)>,
    proxy_url: Option<&str>,
) -> PrefetchedRemote {
    let resolve = || {
        git_fetcher::resolve_remote_revision(&key.clone_url, key.branch.as_deref(), proxy_url)
            .map_err(|err| err.to_string())
    };
    let result = resolve();
    let (unchanged, comparison_error) = match &result {
        Ok(head) => {
            match git_fetcher::unchanged_subtrees(&key.clone_url, head, installed, proxy_url) {
                Ok(unchanged) => (unchanged, None),
                Err(err) => (HashSet::new(), Some(err.to_string())),
            }
        }
        Err(_) => (HashSet::new(), None),
    };
    PrefetchedRemote {
        key,
        result,
        unchanged,
        comparison_error,
    }
}

/// Resolve one skill's remote revision *before* the caller takes the
/// central-repo lock. Every lock-holding update-check path goes through this:
/// holding the lock across a slow `ls-remote` is what made an unrelated
/// foreground operation fail with a 20s "repository is busy" (#315).
///
/// Returns `None` when there is nothing to resolve — a local skill, one still
/// inside its check TTL, or an unparseable source — in which case the check
/// itself does no network either.
pub fn prefetch_skill_remote(
    store: &SkillStore,
    skill_id: &str,
    force: bool,
    proxy_url: Option<&str>,
) -> Option<PrefetchedRemote> {
    let skill = store.get_skill_by_id(skill_id).ok().flatten()?;
    if !matches!(skill.source_type.as_str(), "git" | "skillssh") {
        return None;
    }
    if should_skip_update_check(store, &skill, force).unwrap_or(false) {
        return None;
    }
    let source = git_source_from_skill(&skill).ok()?;
    let installed = installed_subtree(&skill, &source).into_iter().collect();
    Some(resolve_remote(
        RemoteKey::from(source),
        &installed,
        proxy_url,
    ))
}

/// Upper bound on concurrent `ls-remote` queries during a batch check. Collapses
/// the wall-clock cost of a large library from "sum of every remote" to "slowest
/// single remote" without opening an unbounded number of git subprocesses.
const MAX_CHECK_CONCURRENCY: usize = 8;

/// Resolve each remote's head revision concurrently, without the central-repo
/// lock — these are read-only remote reads. A failed resolution is stored as
/// `Err(message)` so Phase B can mark just that remote's skills as errored
/// without aborting the batch.
fn resolve_remotes_concurrent(
    remotes: HashMap<RemoteKey, HashSet<(String, String)>>,
    proxy_url: Option<String>,
) -> HashMap<RemoteKey, PrefetchedRemote> {
    resolve_concurrent(remotes.keys().cloned().collect(), |key| {
        resolve_remote(key.clone(), &remotes[key], proxy_url.as_deref())
    })
}

/// Run `resolve` over every remote concurrently (bounded by
/// `MAX_CHECK_CONCURRENCY`) with work-stealing, and collect each result. Factored
/// out of [`resolve_remotes_concurrent`] so the concurrency contract is testable
/// with an injected resolver instead of live network: every remote is resolved
/// exactly once, a per-remote failure is stored as `Err` rather than aborting the
/// batch, and — since this function never touches `RepoLock` — resolution always
/// runs off the central-repo lock.
fn resolve_concurrent<T, F>(remotes: Vec<RemoteKey>, resolve: F) -> HashMap<RemoteKey, T>
where
    T: Send,
    F: Fn(&RemoteKey) -> T + Sync,
{
    use std::sync::atomic::{AtomicUsize, Ordering};

    let next = AtomicUsize::new(0);
    let results: Mutex<HashMap<RemoteKey, T>> = Mutex::new(HashMap::with_capacity(remotes.len()));
    let worker_count = MAX_CHECK_CONCURRENCY.min(remotes.len().max(1));

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| loop {
                let idx = next.fetch_add(1, Ordering::Relaxed);
                let Some(key) = remotes.get(idx) else { break };

                let resolved = resolve(key);
                if let Ok(mut map) = results.lock() {
                    map.insert(key.clone(), resolved);
                }
            });
        }
    });

    results.into_inner().unwrap_or_default()
}

/// Update one skill.
///
/// `approved_removals` carries back `removal_approval` from a call that
/// declined. The first call from the UI passes `None`; if it comes back with
/// `pending_removals`, the user is shown exactly what would disappear and only
/// then is it called again with that token.
#[tauri::command]
pub async fn update_skill(
    skill_id: String,
    approved_removals: Option<String>,
    store: State<'_, Arc<SkillStore>>,
    cancel_registry: State<'_, Arc<InstallCancelRegistry>>,
) -> Result<UpdateSkillResult, AppError> {
    let store = store.inner().clone();
    let proxy_url = store.proxy_url();
    let registry = cancel_registry.inner().clone();
    let cancel_key = format!("update:{}", skill_id);
    let cancel = registry.register(&cancel_key);
    let _cancel_guard = CancelRegistrationGuard::new(registry.clone(), cancel_key);

    tauri::async_runtime::spawn_blocking(move || {
        let outcome =
            update_git_skill_internal(
                &store,
                &skill_id,
                proxy_url.as_deref(),
                Some(&cancel),
                approved_removals.as_deref(),
            );
        log_update_outcome(&store, &skill_id, "git", outcome.as_ref());
        outcome
    })
    .await?
}

#[tauri::command]
pub async fn reimport_local_skill(
    skill_id: String,
    approved_removals: Option<String>,
    store: State<'_, Arc<SkillStore>>,
) -> Result<ReimportSkillResult, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let outcome =
            reimport_local_skill_internal(&store, &skill_id, approved_removals.as_deref());
        log_reimport_outcome(&store, &skill_id, outcome.as_ref());
        outcome
    })
    .await?
}

#[tauri::command]
pub async fn batch_update_skills(
    skill_ids: Vec<String>,
    store: State<'_, Arc<SkillStore>>,
) -> Result<BatchUpdateSkillsResult, AppError> {
    let store = store.inner().clone();
    let proxy_url = store.proxy_url();
    tauri::async_runtime::spawn_blocking(move || {
        let mut refreshed = 0usize;
        let mut unchanged = 0usize;
        let mut failed = Vec::new();
        let mut held_back = Vec::new();

        for skill_id in skill_ids {
            let skill = match store.get_skill_by_id(&skill_id).map_err(AppError::db)? {
                Some(skill) => skill,
                None => {
                    failed.push(format!("{skill_id}: Skill not found"));
                    continue;
                }
            };

            match skill.source_type.as_str() {
                "git" | "skillssh" => {
                    let outcome =
                        update_git_skill_internal(&store, &skill_id, proxy_url.as_deref(), None, None);
                    log_update_outcome(&store, &skill_id, "git", outcome.as_ref());
                    match outcome {
                        Ok(result) if !result.pending_removals.is_empty() => {
                            // Held back rather than applied: it would have taken
                            // away files the new version does not have, and a
                            // batch has nobody to ask.
                            held_back.push(skill.name.clone());
                        }
                        Ok(result) => {
                            if result.content_changed {
                                refreshed += 1;
                            } else {
                                unchanged += 1;
                            }
                        }
                        Err(err) => failed.push(format!("{}: {}", skill.name, err.message)),
                    }
                }
                "local" | "import" => {
                    let outcome = reimport_local_skill_internal(&store, &skill_id, None);
                    log_reimport_outcome(&store, &skill_id, outcome.as_ref());
                    match outcome {
                        Ok(result) if !result.pending_removals.is_empty() => {
                            held_back.push(skill.name.clone());
                        }
                        Ok(_) => refreshed += 1,
                        Err(err) => failed.push(format!("{}: {}", skill.name, err.message)),
                    }
                }
                _ => failed.push(format!("{}: Source type cannot be refreshed", skill.name)),
            }
        }

        Ok(BatchUpdateSkillsResult {
            refreshed,
            unchanged,
            failed,
            held_back,
        })
    })
    .await?
}

#[tauri::command]
/// Re-point a local skill at a different source directory.
///
/// `approved_removals` behaves as on the update paths: choosing a new source is
/// not a statement about discarding what the library has accumulated, so a
/// replacement that would take files away stops and reports them first.
pub async fn relink_local_skill_source(
    skill_id: String,
    source_path: String,
    approved_removals: Option<String>,
    store: State<'_, Arc<SkillStore>>,
) -> Result<ReimportSkillResult, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let skill = store
            .get_skill_by_id(&skill_id)
            .map_err(AppError::db)?
            .ok_or_else(|| AppError::not_found("Skill not found"))?;

        repo_library::ensure_skill_not_in_repo(&skill, "relink")?;
        if !matches!(skill.source_type.as_str(), "local" | "import") {
            return Err(AppError::invalid_input(
                "Only local skills can relink source paths",
            ));
        }

        let path = PathBuf::from(&source_path);
        if !path.exists() {
            return Err(AppError::not_found("Selected source path does not exist"));
        }
        if !is_valid_skill_dir(&path) {
            return Err(AppError::invalid_input(
                "Selected source path is not a valid skill directory",
            ));
        }

        store
            .update_skill_update_status(&skill_id, "updating")
            .map_err(AppError::db)?;

        let result = (|| -> Result<(Vec<PendingRemoval>, Option<String>), AppError> {
            let _lock = RepoLock::acquire_foreground("relink local skill").map_err(AppError::db)?;
            let staged_path = staged_path_for(&skill.central_path)?;
            let install_result = installer::install_from_local_to_destination(
                &path,
                Some(&skill.name),
                &staged_path,
            )
            .inspect_err(|_| {
                let _ = remove_path_if_exists(&staged_path);
            })
            .map_err(AppError::io)?;
            let staged_guard = StagedPathGuard::new(&staged_path, true);

            // Picking a new source says which source to follow. It does not say
            // to discard whatever has accumulated in the library since — same
            // replacement, same guard.
            let pending = pending_removals_for(&store, &skill, Some(&staged_path))?;
            let approval = removal_approval_token(&source_path, &pending);
            if !pending.is_empty() && approved_removals.as_deref() != Some(approval.as_str()) {
                // Put back exactly what was there. Hardcoding a status loses
                // `source_missing` — the only state relink is reachable from —
                // so declining would hide the Relink and Detach buttons on the
                // next refresh, and `check_state` would also clear the recorded
                // error and check time that nothing here has re-established.
                store
                    .update_skill_update_status(&skill.id, &skill.update_status)
                    .map_err(AppError::db)?;
                return Ok((pending, Some(approval)));
            }

            swap_skill_directory(&staged_path, Path::new(&skill.central_path))?;
            staged_guard.release();
            store
                .update_skill_after_reinstall(
                    &skill.id,
                    &skill.name,
                    install_result.description.as_deref(),
                    &skill.source_type,
                    Some(&source_path),
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(&install_result.content_hash),
                    "local_only",
                )
                .map_err(AppError::db)?;
            resync_copy_targets(&store, &skill.id)?;
            sync_metadata::write_all_from_db_unlocked(&store).map_err(AppError::db)?;
            Ok((Vec::new(), None))
        })();

        match result {
            Ok((pending_removals, removal_approval)) => Ok(ReimportSkillResult {
                skill: managed_skill_by_id(&store, &skill_id)?,
                pending_removals,
                removal_approval,
            }),
            Err(e) => {
                let _ = store.update_skill_check_state(&skill_id, None, "error", Some(&e.message));
                Err(e)
            }
        }
    })
    .await?
}

#[tauri::command]
pub async fn detach_local_skill_source(
    skill_id: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<ManagedSkillDto, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let skill = store
            .get_skill_by_id(&skill_id)
            .map_err(AppError::db)?
            .ok_or_else(|| AppError::not_found("Skill not found"))?;

        if !matches!(skill.source_type.as_str(), "local" | "import") {
            return Err(AppError::invalid_input(
                "Only local skills can detach source paths",
            ));
        }

        {
            let _lock = RepoLock::acquire_foreground("detach local skill").map_err(AppError::db)?;
            store
                .update_skill_after_reinstall(
                    &skill.id,
                    &skill.name,
                    skill.description.as_deref(),
                    &skill.source_type,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    skill.content_hash.as_deref(),
                    "local_only",
                )
                .map_err(AppError::db)?;
            sync_metadata::write_all_from_db_unlocked(&store).map_err(AppError::db)?;
        }

        managed_skill_by_id(&store, &skill_id)
    })
    .await?
}

fn managed_skill_to_dto(
    store: &SkillStore,
    skill: SkillRecord,
    all_targets: &[SkillTargetRecord],
    tags_map: &std::collections::HashMap<String, Vec<String>>,
    moved: &std::collections::HashMap<String, String>,
) -> ManagedSkillDto {
    let targets = all_targets
        .iter()
        .filter(|target| target.skill_id == skill.id)
        .map(|target| TargetDto {
            id: target.id.clone(),
            skill_id: target.skill_id.clone(),
            tool: target.tool.clone(),
            target_path: target.target_path.clone(),
            mode: target.mode.clone(),
            status: target.status.clone(),
            synced_at: target.synced_at,
        })
        .collect();

    let preset_ids = store.get_scenarios_for_skill(&skill.id).unwrap_or_default();
    let tags = tags_map.get(&skill.id).cloned().unwrap_or_default();

    // Prefer description from SKILL.md so the list view reflects edits made
    // directly on disk (file watcher emits a change event; this read serves
    // the fresh value). Keep `name` on the DB value to avoid drift with
    // sync target directory names.
    let description = skill_metadata::parse_skill_md(Path::new(&skill.central_path))
        .description
        .filter(|s| !s.trim().is_empty())
        .or(skill.description);

    let note = store.get_note(&skill.id).unwrap_or_else(|err| {
        log::warn!("cannot read the note of {}: {err:#}", skill.id);
        None
    });
    let note_stale = note
        .as_ref()
        .is_some_and(|note| note.is_stale(skill.content_hash.as_deref()));

    let moved_to = moved.get(&skill.id).cloned();
    let repo_folder = (skill.source_type == repo_library::SOURCE_TYPE_REPO)
        .then(|| repo_library::skill_folder(skill.source_subpath.as_deref().unwrap_or("")));
    ManagedSkillDto {
        moved_to,
        repo_folder,
        note_updated_at: note.as_ref().map(|note| note.updated_at),
        note: note.map(|note| note.body),
        note_stale,
        id: skill.id,
        name: skill.name,
        description,
        source_type: skill.source_type,
        source_ref: skill.source_ref,
        source_ref_resolved: skill.source_ref_resolved,
        source_subpath: skill.source_subpath,
        source_branch: skill.source_branch,
        source_revision: skill.source_revision,
        remote_revision: skill.remote_revision,
        update_status: skill.update_status,
        last_checked_at: skill.last_checked_at,
        last_check_error: skill.last_check_error,
        central_path: skill.central_path,
        enabled: skill.enabled,
        created_at: skill.created_at,
        updated_at: skill.updated_at,
        status: skill.status,
        targets,
        preset_ids,
        tags,
    }
}

pub fn managed_skill_by_id(
    store: &SkillStore,
    skill_id: &str,
) -> Result<ManagedSkillDto, AppError> {
    let skill = store
        .get_skill_by_id(skill_id)
        .map_err(AppError::db)?
        .ok_or_else(|| AppError::not_found("Skill not found"))?;
    let all_targets = store.get_all_targets().map_err(AppError::db)?;
    let tags_map = store.get_tags_map().map_err(AppError::db)?;
    let moved = repo_move::moved_skills(std::slice::from_ref(&skill));
    Ok(managed_skill_to_dto(
        store,
        skill,
        &all_targets,
        &tags_map,
        &moved,
    ))
}

/// Update an installed git-sourced skill.
///
/// `approved_removals` carries back the token from a previous call that
/// declined, approving exactly the list it reported at exactly that revision.
/// Without it — or with a stale one — an update that would take away files the
/// new version does not have stops and reports them instead, having changed
/// nothing. See [`crate::core::removals`].
///
/// Unattended callers pass `None` and simply do not update: nobody is there to
/// be asked, and applying anyway is what #256 was.
pub fn update_git_skill_internal(
    store: &SkillStore,
    skill_id: &str,
    proxy_url: Option<&str>,
    cancel: Option<&Arc<AtomicBool>>,
    approved_removals: Option<&str>,
) -> Result<UpdateSkillResult, AppError> {
    let skill = store
        .get_skill_by_id(skill_id)
        .map_err(AppError::db)?
        .ok_or_else(|| AppError::not_found("Skill not found"))?;

    repo_library::ensure_skill_not_in_repo(&skill, "update")?;
    if !matches!(skill.source_type.as_str(), "git" | "skillssh") {
        return Err(AppError::invalid_input(
            "Only git-based skills can be updated",
        ));
    }

    let git_source = git_source_from_skill(&skill)?;
    git_fetcher::validate_git_url(&git_source.clone_url).map_err(AppError::git)?;
    let remote_revision = git_fetcher::resolve_remote_revision(
        &git_source.clone_url,
        git_source.branch.as_deref(),
        proxy_url,
    )
    .map_err(|e| {
        let message = e.to_string();
        let _ = store.update_skill_check_state(
            skill_id,
            skill.remote_revision.as_deref(),
            "error",
            Some(&message),
        );
        AppError::git(message)
    })?;

    store
        .update_skill_update_status(skill_id, "updating")
        .map_err(AppError::db)?;

    let temp_dir = git_fetcher::clone_repo_ref_scoped(
        &git_source.clone_url,
        git_source.branch.as_deref(),
        git_source.subpath.as_deref(),
        cancel,
        proxy_url,
        None,
    )
    .map_err(AppError::classify_git_error)?;
    let update_result = (|| -> Result<UpdateOutcome, AppError> {
        git_fetcher::checkout_revision(&temp_dir, &remote_revision).map_err(AppError::git)?;
        let skill_dir = resolve_skill_dir(
            &temp_dir,
            git_source.subpath.as_deref(),
            git_source.locator_skill_id.as_deref(),
        )?;

        let new_hash =
            crate::core::content_hash::hash_directory(&skill_dir).map_err(AppError::io)?;
        let content_changed = skill.content_hash.as_deref() != Some(new_hash.as_str());
        let source_subpath = git_fetcher::relative_subpath(&temp_dir, &skill_dir);
        let _lock = RepoLock::acquire_foreground("update installed skill").map_err(AppError::db)?;

        // Stage first, then compare. The tree that lands in the library is the
        // installer's output, not the raw checkout — it drops `.git` and every
        // symlink — so comparing against the checkout would report a path as
        // surviving that the swap then removes.
        let staged_path = staged_path_for(&skill.central_path)?;
        let install_result = if content_changed {
            Some(
                installer::install_skill_dir_to_destination(&skill_dir, &skill.name, &staged_path)
                    .inspect_err(|_| {
                        let _ = remove_path_if_exists(&staged_path);
                    })
                    .map_err(AppError::io)?,
            )
        } else {
            None
        };
        let staged_guard = StagedPathGuard::new(&staged_path, install_result.is_some());

        let pending = pending_removals_for(store, &skill, install_result.is_some().then_some(staged_path.as_path()))?;

        // A confirmation answers one exact question: this revision, this list
        // as shown. It closes the window while the dialog is open — a push, or
        // a file that changes the list, re-asks. Note a directory the new
        // version drops is one entry, so a file created *inside* it afterwards
        // does not change the list; approving `outputs/` approves the subtree. It cannot close the window
        // between this scan and the removal itself: the repo lock holds off
        // Skills Manager, not the agent processes writing into these very
        // directories. Narrowing that further needs the directories frozen
        // before the scan, not another scan.
        let approval = removal_approval_token(&remote_revision, &pending);
        if !pending.is_empty() && approved_removals != Some(approval.as_str()) {
            // Declining is not a failure: nothing was touched and the update is
            // still waiting. Clear the `updating` marker here, inside the lock,
            // rather than after releasing it — doing it later lets a concurrent
            // update overwrite the state, and swallowing the error would leave
            // the skill showing "updating" forever.
            store
                .update_skill_check_state(
                    &skill.id,
                    Some(&remote_revision),
                    "update_available",
                    None,
                )
                .map_err(AppError::db)?;
            return Ok(UpdateOutcome::Held { pending, approval });
        }

        if let Some(install_result) = install_result {
            swap_skill_directory(&staged_path, Path::new(&skill.central_path))?;
            // Only now is it the library's. Releasing before the swap left the
            // staged directory behind whenever its first rename failed.
            staged_guard.release();

            store
                .update_skill_source_metadata(
                    &skill.id,
                    Some(&git_source.clone_url),
                    source_subpath.as_deref(),
                    git_source.branch.as_deref(),
                    Some(&remote_revision),
                )
                .map_err(AppError::db)?;
            store
                .update_skill_after_install(
                    &skill.id,
                    &skill.name,
                    install_result.description.as_deref(),
                    Some(&remote_revision),
                    Some(&remote_revision),
                    Some(&install_result.content_hash),
                    "up_to_date",
                )
                .map_err(AppError::db)?;
            resync_copy_targets(store, &skill.id)?;
            sync_metadata::write_all_from_db_unlocked(store).map_err(AppError::db)?;
        } else {
            store
                .update_skill_source_metadata(
                    &skill.id,
                    Some(&git_source.clone_url),
                    source_subpath.as_deref(),
                    git_source.branch.as_deref(),
                    Some(&remote_revision),
                )
                .map_err(AppError::db)?;
            store
                .update_skill_check_state(&skill.id, Some(&remote_revision), "up_to_date", None)
                .map_err(AppError::db)?;
            resync_copy_targets(store, &skill.id)?;
            sync_metadata::write_all_from_db_unlocked(store).map_err(AppError::db)?;
        }
        Ok(UpdateOutcome::Applied { content_changed })
    })();
    git_fetcher::cleanup_temp(&temp_dir);

    match update_result {
        Ok(outcome) => {
            let (content_changed, pending_removals, removal_approval) = match outcome {
                UpdateOutcome::Applied { content_changed } => (content_changed, Vec::new(), None),
                UpdateOutcome::Held { pending, approval } => (false, pending, Some(approval)),
            };
            let skill = managed_skill_by_id(store, skill_id)?;
            Ok(UpdateSkillResult {
                skill,
                content_changed,
                pending_removals,
                removal_approval,
            })
        }
        Err(e) => {
            let _ = store.update_skill_check_state(
                skill_id,
                Some(&remote_revision),
                "error",
                Some(&e.message),
            );
            Err(e)
        }
    }
}

#[derive(Debug, Serialize)]
pub struct SetSourceResult {
    pub skill_id: String,
    pub name: String,
    /// Source type before the change (`local`, `import`, `git`, `skillssh`).
    pub previous_source_type: String,
    pub previous_source_ref: Option<String>,
    pub clone_url: String,
    pub subpath: Option<String>,
    pub branch: Option<String>,
    pub revision: String,
    /// Whether the new source's content differs from the hash recorded for the
    /// library copy. False means the re-point is metadata-only — no file is
    /// rewritten. Compared against the recorded hash, not a fresh hash of the
    /// central directory, so hand-edits made after install do not count as a
    /// difference (and are left in place, since no file work runs).
    pub content_changed: bool,
    pub dry_run: bool,
}

/// Resolve the skill directory inside a fresh checkout, strictly.
///
/// Unlike [`resolve_skill_dir`], an explicit subpath that does not land on a
/// valid skill directory inside `repo_dir` is an error rather than a silent
/// fallback to repo-wide discovery. Re-pointing establishes a *new* source of
/// truth for an already-installed skill, so guessing is worse than failing: a
/// typo would otherwise install some unrelated directory — or the whole repo —
/// over the existing central copy.
fn resolve_repoint_skill_dir(repo_dir: &Path, subpath: Option<&str>) -> Result<PathBuf, AppError> {
    let Some(subpath) = subpath else {
        return if is_valid_skill_dir(repo_dir) {
            Ok(repo_dir.to_path_buf())
        } else {
            Err(AppError::invalid_input(
                "Repository root is not a skill directory (no SKILL.md); pass --subpath",
            ))
        };
    };

    // `Path::join` returns the argument verbatim when it is absolute, and `..`
    // segments climb out, so the candidate must be checked before it is used.
    // `is_path_safe` canonicalizes both sides, which also catches symlinks that
    // point outside the checkout.
    let candidate = repo_dir.join(subpath);
    if !path_guard::is_path_safe(repo_dir, &candidate) {
        return Err(AppError::invalid_input(format!(
            "Subpath '{subpath}' resolves outside the repository"
        )));
    }
    if !candidate.is_dir() {
        return Err(AppError::not_found(format!(
            "Subpath '{subpath}' does not exist in the repository"
        )));
    }
    if !is_valid_skill_dir(&candidate) {
        return Err(AppError::invalid_input(format!(
            "Subpath '{subpath}' is not a skill directory (no SKILL.md)"
        )));
    }
    Ok(candidate)
}

/// Re-point an installed skill at a git source **in place**.
///
/// The skill row is updated by id, so the skill id, tags, preset membership and
/// deployment targets all survive. This is the only safe way to convert a
/// `local` skill to a `git` one: `install` reuses a central directory only when
/// the content hash matches exactly (see `installer::unique_skill_dest`) and
/// otherwise silently allocates `<name>-2`, while `remove` + `install` drops the
/// id and everything keyed to it.
///
/// When the new source's content differs from the current central copy the
/// command refuses unless `force` is set. Re-pointing is not an update: the
/// remote is not yet known to be the authoritative copy, so overwriting local
/// content that may exist nowhere else has to be a deliberate choice.
#[allow(clippy::too_many_arguments)]
pub fn set_git_source_internal(
    store: &SkillStore,
    skill_id: &str,
    git_url: &str,
    subpath: Option<&str>,
    branch: Option<&str>,
    proxy_url: Option<&str>,
    force: bool,
    dry_run: bool,
) -> Result<SetSourceResult, AppError> {
    let skill = store
        .get_skill_by_id(skill_id)
        .map_err(AppError::db)?
        .ok_or_else(|| AppError::not_found("Skill not found"))?;

    // Before anything reaches the network: a Git project skill never takes
    // another source, which would replace its files.
    repo_library::ensure_skill_not_in_repo(&skill, "set the source of")?;

    // Validate before parsing: resolving a GitHub tree URL runs `ls-remote`, so
    // an unvalidated URL would reach the network first. `install` validates its
    // raw input the same way.
    git_fetcher::validate_git_url(git_url).map_err(AppError::git)?;
    let parsed = git_fetcher::parse_git_source_resolved(git_url, proxy_url);

    // An explicit flag wins over whatever the URL encodes. `--subpath ""` is the
    // caller saying "the skill is at the repo root", which is distinct from
    // omitting the flag and letting the URL decide.
    let branch = branch.map(str::to_string).or_else(|| parsed.branch.clone());
    let subpath = match subpath {
        Some("") => None,
        Some(value) => Some(value.to_string()),
        None => parsed.subpath.clone(),
    };

    let remote_revision =
        git_fetcher::resolve_remote_revision(&parsed.clone_url, branch.as_deref(), proxy_url)
            .map_err(|e| AppError::git(e.to_string()))?;

    let temp_dir = git_fetcher::clone_repo_ref_scoped(
        &parsed.clone_url,
        branch.as_deref(),
        subpath.as_deref(),
        None,
        proxy_url,
        None,
    )
    .map_err(AppError::classify_git_error)?;

    // Nothing before this point has written to the store, so a failure during
    // the network phase leaves no state to unwind — in particular the skill is
    // never left stuck in `updating`.
    let marked_updating = std::cell::Cell::new(false);
    let source_committed = std::cell::Cell::new(false);
    let outcome = (|| -> Result<(String, bool), AppError> {
        git_fetcher::checkout_revision(&temp_dir, &remote_revision).map_err(AppError::git)?;
        let skill_dir = resolve_repoint_skill_dir(&temp_dir, subpath.as_deref())?;
        let resolved_subpath = git_fetcher::relative_subpath(&temp_dir, &skill_dir);

        let new_hash =
            crate::core::content_hash::hash_directory(&skill_dir).map_err(AppError::io)?;
        let content_changed = skill.content_hash.as_deref() != Some(new_hash.as_str());

        // Report before refusing: inspecting a skill whose content differs is
        // exactly what --dry-run is for, so it must not need --force to run.
        if dry_run {
            return Ok((resolved_subpath.unwrap_or_default(), content_changed));
        }
        if content_changed && !force {
            return Err(AppError::invalid_input(
                "New source content differs from the current library copy; \
                 re-run with --dry-run to inspect, or --force to overwrite",
            ));
        }

        let _lock = RepoLock::acquire_foreground("set skill source").map_err(AppError::db)?;

        // The clone happened outside the lock, so the skill may have been
        // removed or re-pointed meanwhile. Re-read and refuse to apply a
        // decision made against a stale snapshot.
        let current = store
            .get_skill_by_id(skill_id)
            .map_err(AppError::db)?
            .ok_or_else(|| AppError::not_found("Skill was removed while fetching the source"))?;
        if current.central_path != skill.central_path
            || current.content_hash != skill.content_hash
            || current.source_type != skill.source_type
            || current.source_ref != skill.source_ref
        {
            return Err(AppError::invalid_input(
                "Skill changed while fetching the source; re-run the command",
            ));
        }

        store
            .update_skill_update_status(skill_id, "updating")
            .map_err(AppError::db)?;
        marked_updating.set(true);

        // Identical content needs no file work — swapping would rewrite the
        // central copy for a metadata-only change, and `installer` does not
        // copy exactly the set of files `content_hash` covers, so the rewrite
        // could alter files while still reporting `content_changed: false`.
        let description = if content_changed {
            let staged_path = staged_path_for(&skill.central_path)?;
            let install_result =
                installer::install_skill_dir_to_destination(&skill_dir, &skill.name, &staged_path)
                    .inspect_err(|_| {
                        let _ = std::fs::remove_dir_all(&staged_path);
                    })
                    .map_err(AppError::io)?;
            swap_skill_directory(&staged_path, Path::new(&skill.central_path))?;
            install_result.description
        } else {
            skill.description.clone()
        };

        store
            .update_skill_after_reinstall(
                &skill.id,
                &skill.name,
                description.as_deref(),
                "git",
                Some(&parsed.original_url),
                Some(&parsed.clone_url),
                resolved_subpath.as_deref(),
                branch.as_deref(),
                Some(&remote_revision),
                Some(&remote_revision),
                Some(&new_hash),
                "up_to_date",
            )
            .map_err(AppError::db)?;
        source_committed.set(true);
        resync_copy_targets(store, &skill.id)?;
        sync_metadata::write_all_from_db_unlocked(store).map_err(AppError::db)?;
        Ok((resolved_subpath.unwrap_or_default(), content_changed))
    })();

    git_fetcher::cleanup_temp(&temp_dir);

    match outcome {
        Ok((resolved_subpath, content_changed)) => Ok(SetSourceResult {
            skill_id: skill.id,
            name: skill.name,
            previous_source_type: skill.source_type,
            previous_source_ref: skill.source_ref,
            clone_url: parsed.clone_url,
            subpath: (!resolved_subpath.is_empty()).then_some(resolved_subpath),
            branch,
            revision: remote_revision,
            content_changed,
            dry_run,
        }),
        Err(e) => {
            // Only clear `updating` if this call actually set it. A refusal
            // (bad subpath, content differs without --force) touched nothing,
            // so marking the skill as errored would be a lie.
            //
            // `update_skill_check_state` always writes the revision column, so
            // it has to be given the one that matches whichever source the row
            // now describes: the new source's revision once the re-point
            // committed, otherwise the revision the old source already had.
            // Passing the newly resolved revision unconditionally would file a
            // commit from the new repo under a skill still pointing at the old
            // one; passing None would blank a revision that is still valid.
            if marked_updating.get() {
                let revision = if source_committed.get() {
                    Some(remote_revision.as_str())
                } else {
                    skill.remote_revision.as_deref()
                };
                let _ = store.update_skill_check_state(
                    skill_id,
                    revision,
                    "error",
                    Some(&e.message),
                );
            }
            Err(e)
        }
    }
}

/// Re-import a local skill from its recorded source path.
///
/// `approved_removals` mirrors the git path: without it — or with one that no
/// longer matches the recomputed list — a re-import that would take away files
/// the source does not have stops and reports them.
pub fn reimport_local_skill_internal(
    store: &SkillStore,
    skill_id: &str,
    approved_removals: Option<&str>,
) -> Result<ReimportSkillResult, AppError> {
    let skill = store
        .get_skill_by_id(skill_id)
        .map_err(AppError::db)?
        .ok_or_else(|| AppError::not_found("Skill not found"))?;

    repo_library::ensure_skill_not_in_repo(&skill, "reimport")?;
    if !matches!(skill.source_type.as_str(), "local" | "import") {
        return Err(AppError::invalid_input(
            "Only local skills can be reimported",
        ));
    }

    let source_path = skill
        .source_ref
        .clone()
        .ok_or_else(|| AppError::not_found("Local skill is missing its original source path"))?;
    let path = PathBuf::from(&source_path);
    if !path.exists() {
        store
            .update_skill_check_state(
                &skill.id,
                None,
                "source_missing",
                Some("Original source path no longer exists"),
            )
            .map_err(AppError::db)?;
        return Err(AppError::not_found("Original source path no longer exists"));
    }

    store
        .update_skill_update_status(skill_id, "updating")
        .map_err(AppError::db)?;

    let result = (|| -> Result<(Vec<PendingRemoval>, Option<String>), AppError> {
        let _lock = RepoLock::acquire_foreground("reimport local skill").map_err(AppError::db)?;
        let staged_path = staged_path_for(&skill.central_path)?;
        let install_result =
            installer::install_from_local_to_destination(&path, Some(&skill.name), &staged_path)
                .inspect_err(|_| {
                    let _ = remove_path_if_exists(&staged_path);
                })
                .map_err(AppError::io)?;
        let staged_guard = StagedPathGuard::new(&staged_path, true);

        // Same replacement, same guard. Re-importing is explicit about the
        // *source*, not about discarding whatever has accumulated in the
        // library since — and for a local skill the "update" button runs this,
        // so leaving it uncovered would guard one path and not its twin.
        let pending = pending_removals_for(store, &skill, Some(&staged_path))?;
        // Bound to the set itself, not to a constant. A constant would match on
        // the approving call no matter what the recomputed list said, so a file
        // written while the dialog was open would be deleted having never been
        // shown — which is the whole failure this is here to prevent.
        let approval = removal_approval_token(REIMPORT_APPROVAL_DOMAIN, &pending);
        if !pending.is_empty() && approved_removals != Some(approval.as_str()) {
            // Restore the status this started from rather than asserting one:
            // declining changed nothing, so nothing about the skill's state
            // should read differently afterwards.
            store
                .update_skill_update_status(&skill.id, &skill.update_status)
                .map_err(AppError::db)?;
            return Ok((pending, Some(approval)));
        }

        swap_skill_directory(&staged_path, Path::new(&skill.central_path))?;
        // Only now is it the library's; before this the guard still owns it.
        staged_guard.release();
        store
            .update_skill_after_install(
                &skill.id,
                &skill.name,
                install_result.description.as_deref(),
                None,
                None,
                Some(&install_result.content_hash),
                "local_only",
            )
            .map_err(AppError::db)?;
        resync_copy_targets(store, &skill.id)?;
        sync_metadata::write_all_from_db_unlocked(store).map_err(AppError::db)?;
        Ok((Vec::new(), None))
    })();

    match result {
        Ok((pending_removals, removal_approval)) => Ok(ReimportSkillResult {
            skill: managed_skill_by_id(store, skill_id)?,
            pending_removals,
            removal_approval,
        }),
        Err(e) => {
            let _ = store.update_skill_check_state(skill_id, None, "error", Some(&e.message));
            Err(e)
        }
    }
}

/// The active preset an installed skill joins, if any: not one where another
/// member already deploys to its agent folder.
fn joinable_preset<'a>(
    store: &SkillStore,
    active_scenario_id: Option<&'a str>,
    record: &SkillRecord,
) -> Result<Option<&'a str>, AppError> {
    match active_scenario_id {
        Some(id) if super::presets::may_join_preset(store, id, record)? => Ok(Some(id)),
        Some(id) => {
            log::info!(
                "Not adding {} to preset {id}: another member deploys to its folder",
                record.central_path
            );
            Ok(None)
        }
        None => Ok(None),
    }
}

pub fn store_installed_skill_unlocked(
    store: &SkillStore,
    result: &installer::InstallResult,
    metadata: &InstallSourceMetadata,
    active_scenario_id: Option<&str>,
) -> Result<String, AppError> {
    let now = chrono::Utc::now().timestamp_millis();
    let central_path = result.central_path.to_string_lossy().to_string();

    if let Some(existing) = store
        .get_skill_by_central_path(&central_path)
        .map_err(AppError::db)?
    {
        store
            .update_skill_after_reinstall(
                &existing.id,
                &result.name,
                result.description.as_deref(),
                &metadata.source_type,
                metadata.source_ref.as_deref(),
                metadata.source_ref_resolved.as_deref(),
                metadata.source_subpath.as_deref(),
                metadata.source_branch.as_deref(),
                metadata.source_revision.as_deref(),
                metadata.remote_revision.as_deref(),
                Some(&result.content_hash),
                &metadata.update_status,
            )
            .map_err(AppError::db)?;
        let active_scenario_id = joinable_preset(store, active_scenario_id, &existing)?;
        if let Some(scenario_id) = active_scenario_id {
            store
                .add_skill_to_scenario(scenario_id, &existing.id)
                .map_err(AppError::db)?;
        }
        sync_metadata::write_all_from_db_unlocked(store).map_err(AppError::db)?;

        if let Some(scenario_id) = active_scenario_id {
            if let Err(e) =
                super::presets::sync_skill_to_active_preset(store, scenario_id, &existing.id)
            {
                log::warn!("Failed to sync reinstalled skill to preset: {e}");
            }
        }

        return Ok(existing.id);
    }

    let id = uuid::Uuid::new_v4().to_string();

    let record = SkillRecord {
        id: id.clone(),
        name: result.name.clone(),
        description: result.description.clone(),
        source_type: metadata.source_type.clone(),
        source_ref: metadata.source_ref.clone(),
        source_ref_resolved: metadata.source_ref_resolved.clone(),
        source_subpath: metadata.source_subpath.clone(),
        source_branch: metadata.source_branch.clone(),
        source_revision: metadata.source_revision.clone(),
        remote_revision: metadata.remote_revision.clone(),
        central_path,
        content_hash: Some(result.content_hash.clone()),
        enabled: true,
        created_at: now,
        updated_at: now,
        status: "ok".to_string(),
        update_status: metadata.update_status.clone(),
        last_checked_at: Some(now),
        last_check_error: None,
    };

    store.insert_skill(&record).map_err(AppError::db)?;
    let active_scenario_id = joinable_preset(store, active_scenario_id, &record)?;
    if let Some(scenario_id) = active_scenario_id {
        store
            .add_skill_to_scenario(scenario_id, &id)
            .map_err(AppError::db)?;
    }
    sync_metadata::write_all_from_db_unlocked(store).map_err(AppError::db)?;

    if let Some(scenario_id) = active_scenario_id {
        if let Err(e) = super::presets::sync_skill_to_active_preset(store, scenario_id, &id) {
            log::warn!("Failed to sync newly installed skill to preset: {e}");
        }
    }

    Ok(id)
}

/// Check one skill end to end: resolve its remote, then write the status.
///
/// The caller must **not** hold the central-repo lock — the resolution here is
/// a network call. Paths that need the lock take it around
/// [`check_skill_update_internal_with_remote`] only, after prefetching.
pub fn check_skill_update_internal(
    store: &SkillStore,
    skill_id: &str,
    force: bool,
    proxy_url: Option<&str>,
) -> Result<ManagedSkillDto, AppError> {
    let prefetched = prefetch_skill_remote(store, skill_id, force, proxy_url);
    check_skill_update_internal_with_remote(store, skill_id, force, prefetched)
}

/// Write one skill's update status from an already-resolved remote revision.
///
/// This never touches the network — [`prefetch_skill_remote`] does that off the
/// central-repo lock, and callers hold the lock only for this write. A git
/// skill whose `prefetched` is missing or points at a remote the skill no
/// longer uses is left untouched for the next round.
pub fn check_skill_update_internal_with_remote(
    store: &SkillStore,
    skill_id: &str,
    force: bool,
    prefetched: Option<PrefetchedRemote>,
) -> Result<ManagedSkillDto, AppError> {
    let skill = store
        .get_skill_by_id(skill_id)
        .map_err(AppError::db)?
        .ok_or_else(|| AppError::not_found("Skill not found"))?;

    if should_skip_update_check(store, &skill, force)? {
        return managed_skill_by_id(store, skill_id);
    }

    match skill.source_type.as_str() {
        "git" | "skillssh" => {
            let git_source = git_source_from_skill(&skill)?;
            let metadata_updated = skill.source_ref_resolved.as_deref()
                != Some(git_source.clone_url.as_str())
                || skill.source_subpath.as_deref() != git_source.subpath.as_deref()
                || skill.source_branch.as_deref() != git_source.branch.as_deref();
            if metadata_updated {
                store
                    .update_skill_source_metadata(
                        &skill.id,
                        Some(&git_source.clone_url),
                        git_source.subpath.as_deref(),
                        git_source.branch.as_deref(),
                        skill.source_revision.as_deref(),
                    )
                    .map_err(AppError::db)?;
            }

            // Apply the revision resolved off the lock — but only if the skill
            // still points at the remote it was resolved for. A reinstall keeps
            // the row and repoints its source, so a stale prefetch would record
            // a status computed against the wrong remote.
            //
            // When nothing usable was prefetched, skip the skill instead of
            // resolving here: every caller of this function holds the
            // central-repo lock, and a network call under that lock is the
            // 20s "busy" failure the off-lock split exists to remove (#315).
            // The next round picks the skill up.
            let Some(PrefetchedRemote {
                result: remote_result,
                unchanged,
                comparison_error,
                ..
            }) = prefetched.filter(|prefetched| prefetched.key.matches(&git_source))
            else {
                log::debug!(
                    "check update: no usable prefetched remote for {}, skipping this round",
                    skill.id
                );
                return managed_skill_by_id(store, skill_id);
            };
            match remote_result {
                Ok(remote_revision) => {
                    // The repo moved, and the comparison that answers for this
                    // skill's directory failed (#582). That
                    // says nothing about the skill, so it is not an update:
                    // record a failed check, as for a head that could not be
                    // resolved, and let the next round ask again.
                    if let Some(message) = comparison_error.filter(|_| {
                        skill.source_revision.as_deref() != Some(remote_revision.as_str())
                            && installed_subtree(&skill, &git_source).is_some()
                    }) {
                        store
                            .update_skill_check_state(
                                &skill.id,
                                Some(&remote_revision),
                                "error",
                                Some(&message),
                            )
                            .map_err(AppError::db)?;
                        return Err(AppError::git(message));
                    }
                    let update_status = match skill.source_revision.as_deref() {
                        Some(current) if current == remote_revision => "up_to_date",
                        // The repo moved but this skill's directory did not
                        // (#561). Record the new head as its source, as an
                        // update that changed nothing would, so the next
                        // check compares from there without fetching again.
                        Some(_)
                            if installed_subtree(&skill, &git_source)
                                .is_some_and(|installed| unchanged.contains(&installed)) =>
                        {
                            store
                                .update_skill_source_revision(&skill.id, &remote_revision)
                                .map_err(AppError::db)?;
                            "up_to_date"
                        }
                        Some(_) => "update_available",
                        None => "unknown",
                    };
                    store
                        .update_skill_check_state(
                            &skill.id,
                            Some(&remote_revision),
                            update_status,
                            None,
                        )
                        .map_err(AppError::db)?;
                }
                Err(message) => {
                    store
                        .update_skill_check_state(
                            &skill.id,
                            skill.remote_revision.as_deref(),
                            "error",
                            Some(&message),
                        )
                        .map_err(AppError::db)?;
                    return Err(AppError::git(message));
                }
            }
        }
        "local" | "import" => {
            let (status, error): (&str, Option<String>) = match skill.source_ref.as_deref() {
                Some(path) => {
                    let source_path = Path::new(path);
                    if !source_path.exists() {
                        (
                            "source_missing",
                            Some("Original source path no longer exists".to_string()),
                        )
                    } else {
                        match installer::hash_local_source(source_path) {
                            Ok(live_hash) => local_source_status(&skill, source_path, &live_hash),
                            Err(err) => ("error", Some(err.to_string())),
                        }
                    }
                }
                None => ("local_only", None),
            };
            store
                .update_skill_check_state(&skill.id, None, status, error.as_deref())
                .map_err(AppError::db)?;
        }
        // A website snapshot has no revision to compare against; it stays
        // `local_only` rather than turning `unknown` on every check.
        "well-known" => {}
        // Versioned by the user in their clone: the app never updates it, so
        // there is nothing to check. Never `update_available`, which is what
        // the auto-updater acts on.
        repo_library::SOURCE_TYPE_REPO => {
            store
                .update_skill_check_state(&skill.id, None, "local_only", None)
                .map_err(AppError::db)?;
        }
        _ => {
            store
                .update_skill_check_state(&skill.id, None, "unknown", None)
                .map_err(AppError::db)?;
        }
    }

    managed_skill_by_id(store, skill_id)
}

/// Classify a `local`/`import` skill against its freshly hashed source.
fn local_source_status(
    skill: &SkillRecord,
    source: &Path,
    live_hash: &str,
) -> (&'static str, Option<String>) {
    match skill.content_hash.as_deref() {
        None => ("local_only", None),
        Some(stored) if stored == live_hash => ("up_to_date", None),
        // The byte hashes disagree. Before offering an update, rule out the one
        // difference that is not one — see [`differs_only_by_line_endings`].
        Some(_) if differs_only_by_line_endings(source, Path::new(&skill.central_path)) => {
            ("up_to_date", None)
        }
        Some(_) => ("update_available", None),
    }
}

/// True when the original source and the library copy hold the same content in
/// two line-ending encodings, and nothing else.
///
/// A `local`/`import` skill is checked by hashing the user's own source path,
/// which is theirs to keep however they like — commonly a git working tree.
/// Git for Windows defaults to `core.autocrlf=true`, so on a Windows + macOS
/// pair the same checkout is CRLF on one machine and LF on the other while the
/// library copy (our own byte copy, or a copy synced from the other machine)
/// keeps the other encoding. Byte hashes then disagree forever and the skill
/// sits at "update available"; re-importing rewrites the library in the local
/// encoding, the other machine sees *its* copy drift, and the two devices push
/// the same skill back and forth. Nothing changed, so nothing should be offered.
///
/// Deliberately compares the two live trees rather than the stored hash: the
/// stored hash answers "what did we install?", and the question here is "do
/// these two directories differ right now?". Any failure to read either side
/// answers `false`, leaving the byte-hash verdict standing — this may only ever
/// suppress a false update, never assert sameness it could not establish.
fn differs_only_by_line_endings(source: &Path, central: &Path) -> bool {
    let (Ok(source_hash), Ok(central_hash)) = (
        installer::hash_local_source_eol_insensitive(source),
        crate::core::content_hash::hash_directory_eol_insensitive(central),
    ) else {
        return false;
    };
    source_hash == central_hash
}

fn should_skip_update_check(
    store: &SkillStore,
    skill: &SkillRecord,
    force: bool,
) -> Result<bool, AppError> {
    if force {
        return Ok(false);
    }

    let ttl_minutes = store
        .get_setting("update_check_ttl_minutes")
        .map_err(AppError::db)?
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(60);
    let ttl_ms = ttl_minutes * 60 * 1000;
    let stable_status = !matches!(
        skill.update_status.as_str(),
        "unknown" | "checking" | "updating" | "error"
    );

    Ok(stable_status
        && skill
            .last_checked_at
            .map(|checked| chrono::Utc::now().timestamp_millis() - checked < ttl_ms)
            .unwrap_or(false))
}

pub fn git_source_from_skill(skill: &SkillRecord) -> Result<GitSkillSource, AppError> {
    if let Some(resolved) = &skill.source_ref_resolved {
        return Ok(GitSkillSource {
            clone_url: resolved.clone(),
            branch: skill.source_branch.clone(),
            subpath: skill.source_subpath.clone(),
            locator_skill_id: skill_ssh_id(skill),
        });
    }

    match skill.source_type.as_str() {
        "git" => {
            let source_ref = skill
                .source_ref
                .as_ref()
                .ok_or_else(|| AppError::invalid_input("Git skill is missing its source URL"))?;
            let parsed = git_fetcher::parse_git_source(source_ref);
            Ok(GitSkillSource {
                clone_url: parsed.clone_url,
                // Prefer the branch resolved at install time — it survives
                // slash-branch tree URLs that the sync parse can't disambiguate.
                branch: skill.source_branch.clone().or(parsed.branch),
                subpath: skill.source_subpath.clone().or(parsed.subpath),
                locator_skill_id: None,
            })
        }
        "skillssh" => {
            let source_ref = skill.source_ref.as_ref().ok_or_else(|| {
                AppError::invalid_input("skills.sh skill is missing its source reference")
            })?;
            let (repo_source, fallback_skill_id) = source_ref
                .rsplit_once('/')
                .ok_or_else(|| AppError::invalid_input("Invalid skills.sh source reference"))?;
            Ok(GitSkillSource {
                clone_url: format!("https://github.com/{}.git", repo_source),
                branch: skill.source_branch.clone(),
                subpath: skill.source_subpath.clone(),
                locator_skill_id: Some(fallback_skill_id.to_string()),
            })
        }
        _ => Err(AppError::invalid_input(
            "Skill does not support git-based updates",
        )),
    }
}

fn skill_ssh_id(skill: &SkillRecord) -> Option<String> {
    if skill.source_type != "skillssh" {
        return None;
    }

    skill.source_ref.as_deref().and_then(|source_ref| {
        source_ref
            .rsplit_once('/')
            .map(|(_, skill_id)| skill_id.to_string())
    })
}

/// Return the list of individual skill directories to install from a resolved repo dir.
/// If `skill_dir` is itself a valid skill, returns `[skill_dir]`.
/// Otherwise recursively walks for skill dirs (e.g. `category/<skill>` layouts).
/// Returns an empty Vec when nothing is found — callers must handle that.
pub fn collect_git_skill_dirs(skill_dir: &Path) -> Vec<PathBuf> {
    git_skill_dirs(skill_dir).0
}

/// The skill folders a checkout at `skill_dir` offers, and the ones it leaves
/// out, relative to `skill_dir`. Like a clone in the library (§5.9), a
/// checkout with skills in its standard folders (`skills/`, `.agents/skills`
/// …) offers only those: a draft elsewhere in the repository is not a second
/// copy of a skill.
pub fn git_skill_dirs(skill_dir: &Path) -> (Vec<PathBuf>, Vec<String>) {
    if is_valid_skill_dir(skill_dir) {
        return (vec![skill_dir.to_path_buf()], Vec::new());
    }
    let mut all = scanner::collect_skill_dirs(skill_dir);
    all.sort();
    let mut standard = repo_library::skills_in_standard_dirs(skill_dir);
    if standard.is_empty() {
        return (all, Vec::new());
    }
    // A link into part of another standard folder lists a skill twice.
    standard.sort();
    standard.dedup();
    // The full scan may reach a standard folder through a link to it
    // (`.claude/skills` → `.agents/skills`): compare where folders really are.
    let real = |dir: &Path| dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let offered: HashSet<PathBuf> = standard.iter().map(|dir| real(dir)).collect();
    let skipped = all
        .iter()
        .filter(|dir| !offered.contains(&real(dir)))
        .map(|dir| skill_rel_key(skill_dir, dir))
        .collect();
    (standard, skipped)
}

/// Stable identifier for a discovered skill within a preview/confirm cycle.
/// Uses forward slashes regardless of platform so the frontend sees consistent keys.
pub fn skill_rel_key(skill_dir: &Path, dir: &Path) -> String {
    let rel = dir.strip_prefix(skill_dir).unwrap_or(dir);
    if rel.as_os_str().is_empty() {
        dir.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    } else {
        rel.to_string_lossy().replace('\\', "/")
    }
}

/// Validate and canonicalize a temp directory path used by the git preview/install flow.
/// Returns the canonicalized path if it passes security checks.
pub fn validate_clone_temp_path(temp_dir: &str) -> Result<PathBuf, AppError> {
    let raw_path = PathBuf::from(temp_dir);
    if !raw_path.exists() {
        return Err(AppError::invalid_input(
            "Clone session expired, please try again",
        ));
    }
    // Canonicalize to resolve symlinks and `..` segments before checking prefix.
    let temp_path = raw_path
        .canonicalize()
        .map_err(|_| AppError::invalid_input("Invalid temp directory"))?;

    // Preview confirmation must operate on an isolated checkout, never the repo cache.
    let expected_prefix = std::env::temp_dir()
        .canonicalize()
        .unwrap_or_else(|_| std::env::temp_dir());
    if temp_path.starts_with(&expected_prefix) {
        let dir_name_str = temp_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if dir_name_str.starts_with(git_fetcher::CLONE_TEMP_PREFIX)
            || dir_name_str.starts_with(well_known::TEMP_DIR_PREFIX)
        {
            return Ok(temp_path);
        }
    }

    Err(AppError::invalid_input("Invalid temp directory"))
}

/// Resolve which directory of a fresh checkout holds the skill.
///
/// Both inputs are attacker-reachable. `subpath` comes from the path segment of
/// a `…/tree/<branch>/<path>` URL the user pasted, and `skill_id` from the part
/// after `@` in a skills.sh shorthand, which `parse_skillssh_shorthand` does not
/// constrain to a single path segment. `Path::join` returns an absolute argument
/// verbatim and `..` segments climb out of the checkout, so both are checked for
/// containment: without that, `install` copies the resolved directory into the
/// library — which for a git-backed library can then be pushed to the user's
/// backup remote.
///
/// A subpath that stays inside the checkout but does not exist is a different
/// case: it is only recoverable when a skills.sh locator can find the skill by
/// id, which is how a skill that moved upstream is picked up again (#278).
/// Without a locator, falling through to repo-wide discovery would install or
/// update whatever that discovery happens to return — in a repository that
/// groups its skills, the entire `skills/` container.
pub fn resolve_skill_dir(
    repo_dir: &Path,
    subpath: Option<&str>,
    skill_id: Option<&str>,
) -> Result<PathBuf, AppError> {
    if let Some(subpath) = subpath {
        let candidate = repo_dir.join(subpath);
        if !path_guard::is_path_safe(repo_dir, &candidate) {
            return Err(AppError::invalid_input(format!(
                "Path '{subpath}' resolves outside the repository"
            )));
        }
        // With a locator to fall back on, the stored path is only taken when it
        // still holds a skill. An upstream reorganization can leave the path
        // occupied by a container or an unrelated directory, and copying that
        // over the installed skill is the same mistake as guessing — let the
        // locator look the skill up at its new home instead.
        let usable = if skill_id.is_some() {
            is_valid_skill_dir(&candidate)
        } else {
            candidate.is_dir()
        };
        if usable {
            return Ok(candidate);
        }
        if skill_id.is_none() {
            return Err(AppError::not_found(format!(
                "Path '{subpath}' does not exist in the repository"
            )));
        }
    }

    // `find_skill_dir` joins the locator id onto the checkout in several places
    // before falling back to a recursive search, so its answer is checked too.
    let resolved = git_fetcher::find_skill_dir(repo_dir, skill_id).map_err(AppError::git)?;
    if !path_guard::is_path_safe(repo_dir, &resolved) {
        return Err(AppError::invalid_input(
            "Resolved skill directory is outside the repository",
        ));
    }
    Ok(resolved)
}

pub fn resolve_skillssh_install_target(
    store: &SkillStore,
    source_ref: &str,
    skill_id: &str,
) -> Result<(String, PathBuf), AppError> {
    resolve_install_target(store, "skillssh", source_ref, skill_id)
}

/// A reinstall keeps the directory its record already owns; a new skill takes
/// the first name that is neither another record's (even with identical
/// content) nor an existing folder, which installing would replace.
fn resolve_install_target(
    store: &SkillStore,
    source_type: &str,
    source_ref: &str,
    skill_id: &str,
) -> Result<(String, PathBuf), AppError> {
    if skill_id.trim().is_empty() {
        return Err(AppError::invalid_input("Skill id is empty"));
    }
    // Judged as given: trimming first would rewrite `demo ` into `demo`.
    let base_name = skill_id;
    // The id comes from a skills.sh listing or a CLI argument and becomes a
    // directory name under the library: anything but one plain path segment
    // could land the install elsewhere (#422).
    if !skill_metadata::is_portable_dir_name(base_name) {
        return Err(AppError::invalid_input(format!(
            "Invalid skill id: '{skill_id}'"
        )));
    }

    if let Some(existing) = store
        .get_skill_by_source_ref(source_type, source_ref)
        .map_err(AppError::db)?
    {
        // The installer replaces this directory wholesale.
        let central_path = library_dir(&existing.central_path)?;
        return Ok((existing.name, central_path));
    }

    let mut attempt = 1;
    loop {
        let candidate_name = if attempt == 1 {
            base_name.to_string()
        } else {
            format!("{base_name}-{attempt}")
        };
        let candidate_path = central_repo::skills_dir().join(&candidate_name);
        let candidate_path_str = candidate_path.to_string_lossy().to_string();
        let occupied = candidate_path.exists()
            || store
                .get_skill_by_central_path(&candidate_path_str)
                .map_err(AppError::db)?
                .is_some();

        if !occupied {
            return Ok((candidate_name, candidate_path));
        }

        attempt += 1;
    }
}

/// `path` lies below `root` (not equal to it) by plain components, so no
/// `..` can walk it back out.
fn is_strictly_inside(path: &Path, root: &Path) -> bool {
    use std::path::Component;
    match path.strip_prefix(root) {
        Ok(rest) => {
            rest.components().next().is_some()
                && rest.components().all(|c| matches!(c, Component::Normal(_)))
        }
        Err(_) => false,
    }
}

/// The library directory a record names, for an operation about to replace
/// or delete it. A record that points outside the library (possible before
/// skill ids were checked, #422) is refused, never followed.
pub(crate) fn library_dir(central_path: &str) -> Result<PathBuf, AppError> {
    let path = PathBuf::from(central_path);
    if is_strictly_inside(&path, &central_repo::skills_dir()) {
        Ok(path)
    } else {
        Err(AppError::invalid_input(format!(
            "This skill is recorded outside the library ({central_path}); Skills Manager will not modify that folder"
        )))
    }
}

/// Where a replacement is built before it is swapped in: next to the
/// library directory being replaced, which must lie inside the library.
pub fn staged_path_for(central_path: &str) -> Result<PathBuf, AppError> {
    let path = library_dir(central_path)?;
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "skill".to_string());
    Ok(path.with_file_name(format!(".{file_name}.staged-{}", uuid::Uuid::new_v4())))
}

pub fn swap_skill_directory(staged_path: &Path, current_path: &Path) -> Result<(), AppError> {
    if let Err(err) = repo_library::ensure_path_not_in_repo(current_path, "replace") {
        let _ = remove_path_if_exists(staged_path);
        return Err(err);
    }
    let backup_path = current_path.with_file_name(format!(
        ".{}.backup-{}",
        current_path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "skill".to_string()),
        uuid::Uuid::new_v4()
    ));

    if current_path.exists() {
        std::fs::rename(current_path, &backup_path)?;
    }

    if let Err(err) = std::fs::rename(staged_path, current_path) {
        if backup_path.exists() {
            let _ = std::fs::rename(&backup_path, current_path);
        }
        let _ = remove_path_if_exists(staged_path);
        return Err(err.into());
    }

    remove_path_if_exists(&backup_path)?;
    Ok(())
}

pub fn resync_copy_targets(store: &SkillStore, skill_id: &str) -> Result<(), AppError> {
    let skill = store
        .get_skill_by_id(skill_id)
        .map_err(AppError::db)?
        .ok_or_else(|| AppError::not_found("Skill not found"))?;
    let source = PathBuf::from(&skill.central_path);
    let targets = store
        .get_targets_for_skill(skill_id)
        .map_err(AppError::db)?;

    for target in targets {
        if target.mode != "copy" {
            continue;
        }
        // An update that changed no content leaves the copies alone.
        if scenario_service::recorded_target_is_current(
            Some(&target),
            &source,
            Path::new(&target.target_path),
            sync_engine::SyncMode::Copy,
            skill.content_hash.as_deref(),
        ) {
            continue;
        }

        // Recorded: this walks existing rows, so each path is one we wrote.
        // The row's mode is filtered to "copy" above, and sync_engine still
        // refuses if what is on disk no longer matches that record.
        sync_engine::sync_skill(
            &source,
            Path::new(&target.target_path),
            sync_engine::SyncMode::Copy,
            sync_engine::ReplacePolicy::Recorded {
                mode: target.mode.as_str(),
            },
        )
        .map_err(AppError::io)?;

        let updated_target = SkillTargetRecord {
            synced_at: Some(chrono::Utc::now().timestamp_millis()),
            status: "ok".to_string(),
            last_error: None,
            // Refresh the hash so the startup freshness check (#153)
            // sees this resync as up-to-date instead of stale.
            source_hash: skill.content_hash.clone(),
            ..target
        };
        store.insert_target(&updated_target).map_err(AppError::db)?;
    }

    Ok(())
}

#[tauri::command]
pub async fn get_all_tags(store: State<'_, Arc<SkillStore>>) -> Result<Vec<String>, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || store.get_all_tags().map_err(AppError::db)).await?
}

#[tauri::command]
pub async fn set_skill_tags(
    skill_id: String,
    tags: Vec<String>,
    store: State<'_, Arc<SkillStore>>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || set_skill_tags_internal(&store, &skill_id, &tags))
        .await?
}

/// Shared implementation for GUI and CLI tag writes. Keeping the DB row and
/// its backup metadata under one repo lock prevents another process from
/// reindexing the half-written state between those two operations.
pub fn set_skill_tags_internal(
    store: &SkillStore,
    skill_id: &str,
    tags: &[String],
) -> Result<(), AppError> {
    let mut normalized = Vec::new();
    for tag in tags {
        let tag = tag.trim();
        if !tag.is_empty() && !normalized.iter().any(|existing| existing == tag) {
            normalized.push(tag.to_string());
        }
    }

    sync_metadata::with_repo_lock("set skill tags", || {
        store.set_tags_for_skill(skill_id, &normalized)?;
        sync_metadata::ensure_skill_metadata_unlocked(store, skill_id)
    })
    .map_err(AppError::db)
}

#[tauri::command]
pub async fn set_skill_note(
    skill_id: String,
    body: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || set_skill_note_internal(&store, &skill_id, &body))
        .await?
}

/// Save the user's note on a skill, marked as written for the skill's current
/// content; a blank one deletes it. The row and its file change under one
/// repo lock, like tags.
pub fn set_skill_note_internal(
    store: &SkillStore,
    skill_id: &str,
    body: &str,
) -> Result<(), AppError> {
    sync_metadata::with_repo_lock("set skill note", || {
        let skill = store
            .get_skill_by_id(skill_id)?
            .ok_or_else(|| anyhow::anyhow!("{SKILL_NOT_FOUND}: {skill_id}"))?;
        store.set_note(
            skill_id,
            &SkillNote {
                body: body.to_string(),
                written_for: skill.content_hash,
                updated_at: chrono::Utc::now().timestamp_millis(),
            },
        )?;
        sync_metadata::write_note_unlocked(store, skill_id)
    })
    .map_err(AppError::db)
}

#[tauri::command]
pub async fn confirm_skill_note(
    skill_id: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || confirm_skill_note_internal(&store, &skill_id))
        .await?
}

/// 「仍然正確」: the note still holds for the skill as it is now. The text
/// and its edit time stay.
pub fn confirm_skill_note_internal(store: &SkillStore, skill_id: &str) -> Result<(), AppError> {
    sync_metadata::with_repo_lock("confirm skill note", || {
        let skill = store
            .get_skill_by_id(skill_id)?
            .ok_or_else(|| anyhow::anyhow!("{SKILL_NOT_FOUND}: {skill_id}"))?;
        let note = store
            .get_note(skill_id)?
            .ok_or_else(|| anyhow::anyhow!("no note on {}", skill.name))?;
        store.set_note(
            skill_id,
            &SkillNote {
                written_for: skill.content_hash,
                ..note
            },
        )?;
        sync_metadata::write_note_unlocked(store, skill_id)
    })
    .map_err(AppError::db)
}

/// Globally rename a tag across all skills (used by the tag filter bar). If the
/// new name already exists, the tags are merged.
#[tauri::command]
pub async fn rename_tag(
    old_name: String,
    new_name: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        rename_tag_internal(&store, &old_name, &new_name).map(|_| ())
    })
    .await?
}

pub fn rename_tag_internal(
    store: &SkillStore,
    old_name: &str,
    new_name: &str,
) -> Result<Vec<String>, AppError> {
    let old_name = old_name.trim();
    let new_name = new_name.trim();
    if old_name.is_empty() || new_name.is_empty() {
        return Err(AppError::invalid_input("Tag name cannot be empty"));
    }
    if new_name == old_name {
        return Ok(Vec::new());
    }
    sync_metadata::with_repo_lock("rename tag", || {
        let affected = store.rename_tag(old_name, new_name)?;
        for skill_id in &affected {
            sync_metadata::ensure_skill_metadata_unlocked(store, skill_id)?;
        }
        Ok(affected)
    })
    .map_err(AppError::db)
}

/// Globally delete a tag from all skills (used by the tag filter bar).
#[tauri::command]
pub async fn delete_tag(name: String, store: State<'_, Arc<SkillStore>>) -> Result<(), AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || delete_tag_internal(&store, &name).map(|_| ()))
        .await?
}

pub fn delete_tag_internal(store: &SkillStore, name: &str) -> Result<Vec<String>, AppError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AppError::invalid_input("Tag name cannot be empty"));
    }
    sync_metadata::with_repo_lock("delete tag", || {
        let affected = store.delete_tag(name)?;
        for skill_id in &affected {
            sync_metadata::ensure_skill_metadata_unlocked(store, skill_id)?;
        }
        Ok(affected)
    })
    .map_err(AppError::db)
}

#[tauri::command]
pub async fn cancel_install(
    key: String,
    cancel_registry: State<'_, Arc<InstallCancelRegistry>>,
) -> Result<bool, AppError> {
    Ok(cancel_registry.cancel(&key))
}

#[derive(Debug, Serialize)]
pub struct BatchImportResult {
    pub imported: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

#[tauri::command]
pub async fn batch_import_folder(
    folder_path: String,
    store: State<'_, Arc<SkillStore>>,
    app_handle: tauri::AppHandle,
) -> Result<BatchImportResult, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        use tauri::Emitter;

        let root = PathBuf::from(&folder_path);
        if !root.is_dir() {
            return Err(AppError::invalid_input("Selected path is not a directory"));
        }

        // Collect valid skill subdirectories (depth=1)
        let mut skill_dirs: Vec<PathBuf> = Vec::new();
        let entries = std::fs::read_dir(&root)?;
        for entry in entries.flatten() {
            let path = entry.path();
            if is_valid_skill_dir(&path) {
                skill_dirs.push(path);
            }
        }

        if skill_dirs.is_empty() {
            return Ok(BatchImportResult {
                imported: 0,
                skipped: 0,
                errors: vec![],
            });
        }

        let total = skill_dirs.len();
        let mut imported = 0usize;
        let mut skipped = 0usize;
        let mut errors = Vec::new();

        for (i, dir) in skill_dirs.iter().enumerate() {
            let name = skill_metadata::infer_skill_name(dir);

            app_handle
                .emit(
                    "batch-import-progress",
                    serde_json::json!({
                        "current": i + 1,
                        "total": total,
                        "name": &name,
                    }),
                )
                .ok();

            // Check if already imported by prospective central path
            let prospective_central = central_repo::skills_dir().join(&name);
            let central_str = prospective_central.to_string_lossy().to_string();
            if let Ok(Some(_)) = store.get_skill_by_central_path(&central_str) {
                skipped += 1;
                continue;
            }

            let install_result = (|| -> Result<String, AppError> {
                let _lock =
                    RepoLock::acquire_foreground("batch import skill").map_err(AppError::db)?;
                let result =
                    installer::install_from_local(dir, Some(&name)).map_err(AppError::io)?;
                let metadata = InstallSourceMetadata {
                    source_type: "local".to_string(),
                    source_ref: Some(dir.to_string_lossy().to_string()),
                    source_ref_resolved: None,
                    source_subpath: None,
                    source_branch: None,
                    source_revision: None,
                    remote_revision: None,
                    update_status: "local_only".to_string(),
                };
                store_installed_skill_unlocked(&store, &result, &metadata, None)
            })();

            match install_result {
                Ok(_) => imported += 1,
                Err(e) => errors.push(format!("{}: {}", name, e)),
            }
        }

        Ok(BatchImportResult {
            imported,
            skipped,
            errors,
        })
    })
    .await?
}

fn remove_path_if_exists(path: &Path) -> Result<(), AppError> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::{tempdir, TempDir};

    struct TestRepo {
        _lock: std::sync::MutexGuard<'static, ()>,
        _tmp: TempDir,
        store: SkillStore,
    }

    impl Drop for TestRepo {
        fn drop(&mut self) {
            central_repo::set_test_base_dir_override(None);
        }
    }

    fn test_repo() -> TestRepo {
        let lock = central_repo::test_base_dir_lock();
        let tmp = tempdir().unwrap();
        let base = tmp.path().join("repo");
        central_repo::set_test_base_dir_override(Some(base.clone()));
        fs::create_dir_all(central_repo::skills_dir()).unwrap();
        let store = SkillStore::new(&base.join("test.db")).unwrap();
        TestRepo {
            _lock: lock,
            _tmp: tmp,
            store,
        }
    }

    fn write_skill_dir(name: &str) -> PathBuf {
        let dir = central_repo::skills_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
        dir
    }

    fn sample_skill(id: &str, name: &str, central_path: &Path) -> SkillRecord {
        SkillRecord {
            id: id.to_string(),
            name: name.to_string(),
            description: None,
            source_type: "import".to_string(),
            source_ref: Some(central_path.to_string_lossy().to_string()),
            source_ref_resolved: None,
            source_subpath: None,
            source_branch: None,
            source_revision: None,
            remote_revision: None,
            central_path: central_path.to_string_lossy().to_string(),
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

    /// A note is saved with its file, marked for the skill's content then;
    /// once the content changes it shows as out of date until confirmed or
    /// rewritten, and a blank one deletes both.
    #[test]
    fn a_note_is_out_of_date_once_its_skill_changes() {
        let repo = test_repo();
        let dir = write_skill_dir("demo");
        let mut skill = sample_skill("s1", "demo", &dir);
        skill.content_hash = Some("v1".to_string());
        repo.store.insert_skill(&skill).unwrap();
        let file = central_repo::skills_dir().join(".skills-manager/notes/s1.md");

        set_skill_note_internal(&repo.store, "s1", "Use it for X").unwrap();
        let dto = managed_skill_by_id(&repo.store, "s1").unwrap();
        assert_eq!(dto.note.as_deref(), Some("Use it for X"));
        assert!(dto.note_updated_at.is_some());
        assert!(!dto.note_stale);
        assert!(
            fs::read_to_string(&file)
                .unwrap()
                .ends_with("---\nUse it for X")
        );

        skill.content_hash = Some("v2".to_string());
        repo.store.upsert_skill(&skill).unwrap();
        assert!(managed_skill_by_id(&repo.store, "s1").unwrap().note_stale);

        let written_at = repo.store.get_note("s1").unwrap().unwrap().updated_at;
        confirm_skill_note_internal(&repo.store, "s1").unwrap();
        let dto = managed_skill_by_id(&repo.store, "s1").unwrap();
        assert!(!dto.note_stale);
        assert_eq!(dto.note.as_deref(), Some("Use it for X"));
        assert_eq!(dto.note_updated_at, Some(written_at));
        assert!(
            fs::read_to_string(&file)
                .unwrap()
                .contains("written_for: v2\n")
        );

        skill.content_hash = Some("v3".to_string());
        repo.store.upsert_skill(&skill).unwrap();
        set_skill_note_internal(&repo.store, "s1", "Use it for Y").unwrap();
        assert!(!managed_skill_by_id(&repo.store, "s1").unwrap().note_stale);

        set_skill_note_internal(&repo.store, "s1", " \n ").unwrap();
        let dto = managed_skill_by_id(&repo.store, "s1").unwrap();
        assert_eq!(dto.note, None);
        assert!(!file.exists());
    }

    /// Confirming needs a note; a skill not in the library is an error.
    #[test]
    fn a_note_needs_its_skill() {
        let repo = test_repo();
        let dir = write_skill_dir("demo");
        repo.store
            .insert_skill(&sample_skill("s1", "demo", &dir))
            .unwrap();
        assert!(confirm_skill_note_internal(&repo.store, "s1").is_err());
        assert!(set_skill_note_internal(&repo.store, "nope", "x").is_err());
        assert!(
            !central_repo::skills_dir()
                .join(".skills-manager/notes/nope.md")
                .exists()
        );
    }

    /// An install joins the active preset unless a member already deploys to
    /// its agent folder: then it stays out, and the library shows it off.
    #[test]
    fn an_install_does_not_join_the_active_preset_where_its_folder_is_taken() {
        let repo = test_repo();
        let held = central_repo::skills_dir().join("someone/demo");
        fs::create_dir_all(&held).unwrap();
        repo.store
            .insert_skill(&sample_skill("held", "demo", &held))
            .unwrap();
        repo.store
            .insert_scenario(&crate::core::skill_store::ScenarioRecord {
                id: "p".to_string(),
                name: "P".to_string(),
                description: None,
                icon: None,
                sort_order: 0,
                created_at: 1,
                updated_at: 1,
            })
            .unwrap();
        repo.store.add_skill_to_scenario("p", "held").unwrap();
        let metadata = InstallSourceMetadata {
            source_type: "local".to_string(),
            source_ref: None,
            source_ref_resolved: None,
            source_subpath: None,
            source_branch: None,
            source_revision: None,
            remote_revision: None,
            update_status: "local_only".to_string(),
        };
        let install = |name: &str| {
            let result = installer::InstallResult {
                name: name.to_string(),
                description: None,
                central_path: write_skill_dir(name),
                content_hash: "h".to_string(),
            };
            store_installed_skill_unlocked(&repo.store, &result, &metadata, Some("p")).unwrap()
        };

        let blocked = install("demo");
        let joined = install("fresh");
        let members = repo.store.get_skill_ids_for_scenario("p").unwrap();
        assert!(
            !members.contains(&blocked),
            "demo/ is taken by someone/demo"
        );
        assert!(members.contains(&joined));
        assert!(
            repo.store
                .get_targets_for_skill(&blocked)
                .unwrap()
                .is_empty()
        );

        // Reinstalling keeps each where it was: a member in, the blocked out.
        install("demo");
        assert!(
            !repo
                .store
                .get_skill_ids_for_scenario("p")
                .unwrap()
                .contains(&blocked)
        );
        install("fresh");
        assert!(
            repo.store
                .get_skill_ids_for_scenario("p")
                .unwrap()
                .contains(&joined)
        );
    }

    #[test]
    fn batch_delete_removes_skills_targets_and_stale_metadata_once() {
        let repo = test_repo();
        let skill_one_dir = write_skill_dir("skill-one");
        let skill_two_dir = write_skill_dir("skill-two");
        repo.store
            .insert_skill(&sample_skill("skill-1", "skill-one", &skill_one_dir))
            .unwrap();
        repo.store
            .insert_skill(&sample_skill("skill-2", "skill-two", &skill_two_dir))
            .unwrap();

        let target_dir = repo._tmp.path().join("target-skill-one");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("SKILL.md"), "# target").unwrap();
        // A real directory pairs with a copy record; a symlink record over a
        // real directory is the #435 data-loss shape and now preserves it
        // (see deleting_a_skill_preserves_user_content_...).
        repo.store
            .insert_target(&SkillTargetRecord {
                id: "target-1".to_string(),
                skill_id: "skill-1".to_string(),
                tool: "cursor".to_string(),
                target_path: target_dir.to_string_lossy().to_string(),
                mode: "copy".to_string(),
                status: "ok".to_string(),
                synced_at: Some(1),
                last_error: None,
                source_hash: None,
            })
            .unwrap();

        sync_metadata::write_all_from_db_unlocked(&repo.store).unwrap();
        assert!(sync_metadata::metadata_dir()
            .join("skills/skill-1.json")
            .exists());
        assert!(sync_metadata::metadata_dir()
            .join("skills/skill-2.json")
            .exists());

        let result = delete_managed_skills_by_ids(
            &repo.store,
            &["skill-1".to_string(), "missing-skill".to_string()],
        )
        .unwrap();

        assert_eq!(result.deleted, 1);
        assert_eq!(result.failed, vec!["missing-skill".to_string()]);
        assert!(repo.store.get_skill_by_id("skill-1").unwrap().is_none());
        assert!(repo.store.get_skill_by_id("skill-2").unwrap().is_some());
        assert!(!skill_one_dir.exists());
        assert!(skill_two_dir.exists());
        assert!(!target_dir.exists());
        assert!(!sync_metadata::metadata_dir()
            .join("skills/skill-1.json")
            .exists());
        assert!(sync_metadata::metadata_dir()
            .join("skills/skill-2.json")
            .exists());
    }

    /// The whole point of the preflight: it must see the user's file in the
    /// library *and* the one in an agent's deployed copy, and say which is
    /// which — a bare filename does not tell anyone where to go and rescue it.
    #[test]
    fn the_preflight_covers_the_library_and_every_deployed_copy() {
        let repo = test_repo();
        let central = write_skill_dir("ppt-master");
        fs::create_dir_all(central.join("templates")).unwrap();
        fs::write(central.join("templates/mine.pptx"), "user work").unwrap();
        repo.store
            .insert_skill(&sample_skill("skill-1", "ppt-master", &central))
            .unwrap();

        // A copy-mode deployment the user has also written into.
        let target_dir = repo._tmp.path().join("agent/ppt-master");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("SKILL.md"), "x").unwrap();
        fs::write(target_dir.join("notes.md"), "notes in the agent copy").unwrap();
        repo.store
            .insert_target(&SkillTargetRecord {
                id: "t1".to_string(),
                skill_id: "skill-1".to_string(),
                tool: "claude_code".to_string(),
                target_path: target_dir.to_string_lossy().to_string(),
                mode: "copy".to_string(),
                status: "ok".to_string(),
                synced_at: Some(1),
                last_error: None,
                source_hash: None,
            })
            .unwrap();

        // The new version carries only SKILL.md.
        let staged = repo._tmp.path().join("staged");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("SKILL.md"), "v2").unwrap();

        let skill = repo.store.get_skill_by_id("skill-1").unwrap().unwrap();
        let pending = pending_removals_for(&repo.store, &skill, Some(&staged)).unwrap();

        let found: Vec<(String, String)> = pending
            .iter()
            .map(|p| (p.location.clone(), p.path.replace('\\', "/")))
            .collect();
        assert!(
            found.contains(&(LIBRARY_LOCATION.to_string(), "templates/".to_string())),
            "the library's own directory must be reported: {found:?}"
        );
        assert!(
            found.contains(&("claude_code".to_string(), "notes.md".to_string())),
            "the agent copy is torn down and rebuilt too: {found:?}"
        );
    }

    /// With no content change nothing is swapped, so the library keeps what it
    /// has — but the deployments are still rebuilt from it, which is its own way
    /// to lose a file.
    #[test]
    fn a_metadata_only_update_still_checks_the_deployed_copies() {
        let repo = test_repo();
        let central = write_skill_dir("stable");
        repo.store
            .insert_skill(&sample_skill("skill-1", "stable", &central))
            .unwrap();

        let target_dir = repo._tmp.path().join("agent/stable");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("SKILL.md"), "x").unwrap();
        fs::write(target_dir.join("mine.txt"), "only in the agent copy").unwrap();
        repo.store
            .insert_target(&SkillTargetRecord {
                id: "t1".to_string(),
                skill_id: "skill-1".to_string(),
                tool: "cursor".to_string(),
                target_path: target_dir.to_string_lossy().to_string(),
                mode: "copy".to_string(),
                status: "ok".to_string(),
                synced_at: Some(1),
                last_error: None,
                source_hash: None,
            })
            .unwrap();

        let skill = repo.store.get_skill_by_id("skill-1").unwrap().unwrap();
        // `None` staged: the library is unchanged, and is itself the baseline.
        let pending = pending_removals_for(&repo.store, &skill, None).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].location, "cursor");
        assert_eq!(pending[0].path, "mine.txt");
    }

    /// Symlink-mode deployments are not copied over, so they are not at risk and
    /// must not generate noise.
    #[test]
    fn symlink_deployments_are_not_reported() {
        let repo = test_repo();
        let central = write_skill_dir("linked");
        repo.store
            .insert_skill(&sample_skill("skill-1", "linked", &central))
            .unwrap();

        let target_dir = repo._tmp.path().join("agent/linked");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("whatever.md"), "x").unwrap();
        repo.store
            .insert_target(&SkillTargetRecord {
                id: "t1".to_string(),
                skill_id: "skill-1".to_string(),
                tool: "grok".to_string(),
                target_path: target_dir.to_string_lossy().to_string(),
                mode: "symlink".to_string(),
                status: "ok".to_string(),
                synced_at: Some(1),
                last_error: None,
                source_hash: None,
            })
            .unwrap();

        let skill = repo.store.get_skill_by_id("skill-1").unwrap().unwrap();
        assert!(pending_removals_for(&repo.store, &skill, None)
            .unwrap()
            .is_empty());
    }

    /// An approval answers one exact question: this revision, this list.
    #[test]
    fn an_approval_does_not_carry_to_a_different_revision_or_list() {
        let a = vec![PendingRemoval {
            location: LIBRARY_LOCATION.to_string(),
            path: "templates/mine.pptx".to_string(),
        }];
        let mut b = a.clone();
        b.push(PendingRemoval {
            location: LIBRARY_LOCATION.to_string(),
            path: "templates/another.pptx".to_string(),
        });

        assert_eq!(
            removal_approval_token("rev1", &a),
            removal_approval_token("rev1", &a),
            "the same question must produce the same token"
        );
        assert_ne!(
            removal_approval_token("rev1", &a),
            removal_approval_token("rev2", &a),
            "upstream moved on"
        );
        assert_ne!(
            removal_approval_token("rev1", &a),
            removal_approval_token("rev1", &b),
            "the skill wrote another file while the dialog was open"
        );
    }

    /// Drives the real `reimport_local_skill_internal`, because the bug this
    /// guards against was in the wiring, not the hash: the approval was compared
    /// against a constant, so the recomputed list was never consulted. A test
    /// that only calls the token function twice passes either way.
    #[test]
    fn a_stale_reimport_approval_does_not_authorize_a_grown_list() {
        let repo = test_repo();
        let source = repo._tmp.path().join("source");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("SKILL.md"), "---\nname: gen\n---\n").unwrap();

        let central = write_skill_dir("gen");
        fs::write(central.join("mine.txt"), "user work").unwrap();
        let mut record = sample_skill("skill-1", "gen", &central);
        record.source_ref = Some(source.to_string_lossy().to_string());
        repo.store.insert_skill(&record).unwrap();

        // First attempt: held, with a token for the list the user is shown.
        let first = reimport_local_skill_internal(&repo.store, "skill-1", None).unwrap();
        assert_eq!(first.pending_removals.len(), 1);
        let shown = first.removal_approval.clone().unwrap();
        assert!(central.join("mine.txt").is_file(), "nothing may be touched");

        // The skill writes another file while the dialog is open.
        fs::write(central.join("appeared-later.txt"), "also mine").unwrap();

        // The old approval must not cover it.
        let second =
            reimport_local_skill_internal(&repo.store, "skill-1", Some(&shown)).unwrap();
        assert_eq!(
            second.pending_removals.len(),
            2,
            "the grown list must be shown again, not silently applied"
        );
        assert!(central.join("appeared-later.txt").is_file());
        assert!(central.join("mine.txt").is_file());

        // Approving the list actually shown does go through.
        let approved = second.removal_approval.clone().unwrap();
        let third =
            reimport_local_skill_internal(&repo.store, "skill-1", Some(&approved)).unwrap();
        assert!(third.pending_removals.is_empty());
        assert!(!central.join("mine.txt").exists(), "the approved removal applies");
    }

    fn write_skill_at(root: &Path, rel: &str) -> PathBuf {
        let dir = root.join(rel);
        fs::create_dir_all(&dir).unwrap();
        let basename = dir.file_name().unwrap().to_string_lossy().to_string();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {basename}\n---\n"),
        )
        .unwrap();
        dir
    }

    #[test]
    fn collect_git_skill_dirs_finds_nested_categories() {
        // Mirrors mattpocock/skills layout: skills/<category>/<skill>/SKILL.md.
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        write_skill_at(root, "in-progress/foo");
        write_skill_at(root, "in-progress/bar");
        write_skill_at(root, "stable/baz");

        let dirs = collect_git_skill_dirs(root);
        let keys: Vec<String> = dirs.iter().map(|d| skill_rel_key(root, d)).collect();
        assert_eq!(dirs.len(), 3, "should find skills two levels deep");
        assert!(keys.contains(&"in-progress/foo".to_string()));
        assert!(keys.contains(&"in-progress/bar".to_string()));
        assert!(keys.contains(&"stable/baz".to_string()));
    }

    #[test]
    fn collect_git_skill_dirs_returns_self_when_root_is_skill() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("SKILL.md"), "---\nname: x\n---").unwrap();
        let dirs = collect_git_skill_dirs(root);
        assert_eq!(dirs, vec![root.to_path_buf()]);
    }

    #[test]
    fn collect_git_skill_dirs_returns_empty_when_no_skills() {
        // Previously this case returned [skill_dir] as a bogus fallback,
        // which then surfaced a non-skill category dir as installable.
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("empty-category")).unwrap();
        let dirs = collect_git_skill_dirs(root);
        assert!(dirs.is_empty(), "no fallback to scan root when empty");
    }

    #[test]
    fn git_skill_dirs_offers_only_the_standard_folders_and_lists_the_rest() {
        // Like skillevol: the skills live in `.agents/skills`, `.claude/skills`
        // links to them, a draft copy sits under `specs/`, and a skill has a
        // SKILL.md of its own in `eval/`.
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        write_skill_at(root, ".agents/skills/a");
        write_skill_at(root, ".agents/skills/b");
        write_skill_at(root, ".agents/skills/a/eval/case-1");
        write_skill_at(root, "specs/draft/a");
        fs::create_dir_all(root.join(".claude")).unwrap();
        std::os::unix::fs::symlink("../.agents/skills", root.join(".claude/skills")).unwrap();

        let (dirs, skipped) = git_skill_dirs(root);
        let keys: Vec<String> = dirs.iter().map(|d| skill_rel_key(root, d)).collect();
        assert_eq!(keys, vec![".agents/skills/a", ".agents/skills/b"]);
        assert_eq!(skipped, vec!["specs/draft/a"]);
        assert_eq!(collect_git_skill_dirs(root), dirs);
    }

    #[test]
    fn git_skill_dirs_offers_a_skill_two_standard_folders_reach_once() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        write_skill_at(root, ".agents/skills/group/a");
        std::os::unix::fs::symlink(".agents/skills/group", root.join("skills")).unwrap();

        let (dirs, skipped) = git_skill_dirs(root);
        let keys: Vec<String> = dirs.iter().map(|d| skill_rel_key(root, d)).collect();
        assert_eq!(keys, vec![".agents/skills/group/a"]);
        assert!(skipped.is_empty(), "{skipped:?}");
    }

    #[test]
    fn git_skill_dirs_without_standard_folders_offers_every_skill() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        write_skill_at(root, "in-progress/foo");
        write_skill_at(root, "stable/baz");

        let (dirs, skipped) = git_skill_dirs(root);
        assert_eq!(dirs.len(), 2);
        assert!(skipped.is_empty());
    }

    #[test]
    fn skill_rel_key_uses_forward_slashes() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("repo");
        let nested = root.join("a").join("b");
        let key = skill_rel_key(&root, &nested);
        assert_eq!(key, "a/b");
    }

    #[test]
    fn skill_rel_key_disambiguates_same_basename_across_categories() {
        // Two skills with the same dir basename in different categories must
        // produce distinct rel keys — that's the point of using rel paths.
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let a_foo = write_skill_at(root, "category-a/foo");
        let b_foo = write_skill_at(root, "category-b/foo");

        let dirs = collect_git_skill_dirs(root);
        assert_eq!(dirs.len(), 2);

        let k_a = skill_rel_key(root, &a_foo);
        let k_b = skill_rel_key(root, &b_foo);
        assert_ne!(k_a, k_b);
        assert_eq!(k_a, "category-a/foo");
        assert_eq!(k_b, "category-b/foo");
    }

    // ── RemoteKey dedup (batch check_all fan-out) ──

    fn source(clone_url: &str, branch: Option<&str>, subpath: Option<&str>) -> GitSkillSource {
        GitSkillSource {
            clone_url: clone_url.to_string(),
            branch: branch.map(str::to_string),
            subpath: subpath.map(str::to_string),
            locator_skill_id: None,
        }
    }

    /// The whole point of keying Phase A by `RemoteKey`: skills installed from
    /// different subdirectories of the same monorepo (same clone_url + branch)
    /// must collapse to one network query, while a different branch stays
    /// distinct. This is what turns 4 `mattpocock/skills` skills into 1
    /// `ls-remote` instead of 4.
    #[test]
    fn remote_key_dedups_by_url_and_branch_ignoring_subpath() {
        let mut per_remote: HashMap<RemoteKey, usize> = HashMap::new();
        let skills = [
            source("https://github.com/mattpocock/skills.git", None, Some("a")),
            source("https://github.com/mattpocock/skills.git", None, Some("b")),
            source("https://github.com/mattpocock/skills.git", None, None),
            source("https://github.com/vercel/ai.git", None, None),
            // Same repo, different branch → must NOT collapse with the None-branch group.
            source(
                "https://github.com/mattpocock/skills.git",
                Some("next"),
                None,
            ),
        ];
        for s in skills {
            *per_remote.entry(RemoteKey::from(s)).or_insert(0) += 1;
        }

        assert_eq!(per_remote.len(), 3, "distinct remotes to query");
        assert_eq!(
            per_remote[&RemoteKey {
                clone_url: "https://github.com/mattpocock/skills.git".to_string(),
                branch: None,
            }],
            3,
            "three subpaths of one repo/branch share a single query"
        );
        assert_eq!(
            per_remote[&RemoteKey {
                clone_url: "https://github.com/mattpocock/skills.git".to_string(),
                branch: Some("next".to_string()),
            }],
            1,
            "a different branch is a separate remote"
        );
    }

    fn remote(url: &str, branch: Option<&str>) -> RemoteKey {
        RemoteKey {
            clone_url: url.to_string(),
            branch: branch.map(|b| b.to_string()),
        }
    }

    /// Work-stealing must cover every remote exactly once and collect each
    /// resolver result under its own key — this exercises the real concurrent
    /// loop, not just `RemoteKey`'s hashing.
    #[test]
    fn resolve_concurrent_resolves_every_remote_exactly_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let remotes: Vec<RemoteKey> = (0..20)
            .map(|i| remote(&format!("https://example.test/r{i}"), None))
            .collect();
        let calls = AtomicUsize::new(0);

        let out = resolve_concurrent(remotes.clone(), |key| {
            calls.fetch_add(1, Ordering::Relaxed);
            Ok::<_, String>(format!("rev:{}", key.clone_url))
        });

        assert_eq!(
            calls.load(Ordering::Relaxed),
            remotes.len(),
            "each remote resolved exactly once"
        );
        assert_eq!(out.len(), remotes.len());
        for key in &remotes {
            assert!(matches!(out.get(key), Some(Ok(v)) if *v == format!("rev:{}", key.clone_url)));
        }
    }

    /// A single remote failing must be stored as `Err` for that key alone and
    /// never abort the batch (the "检查全部 both crawled and popped failures" fix
    /// depends on this isolation).
    #[test]
    fn resolve_concurrent_isolates_per_remote_failures() {
        let ok = remote("https://example.test/ok", None);
        let bad = remote("https://example.test/bad", Some("main"));

        let out = resolve_concurrent(vec![ok.clone(), bad.clone()], |key| {
            if key.clone_url.ends_with("/bad") {
                Err("boom".to_string())
            } else {
                Ok("rev".to_string())
            }
        });

        assert!(matches!(out.get(&ok), Some(Ok(v)) if v == "rev"));
        assert!(matches!(out.get(&bad), Some(Err(e)) if e == "boom"));
    }

    /// The resolutions must genuinely overlap: with several remotes and a
    /// resolver that lingers, more than one worker is inside `resolve` at once.
    /// Because `resolve_concurrent` holds no `RepoLock`, this is also the proof
    /// that the network step runs off the central-repo lock.
    #[test]
    fn resolve_concurrent_runs_remotes_in_parallel() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let remotes: Vec<RemoteKey> = (0..8).map(|i| remote(&format!("r{i}"), None)).collect();
        let in_flight = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);

        let out = resolve_concurrent(remotes, |_key| {
            let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(20));
            in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok::<_, String>("rev".to_string())
        });

        assert_eq!(out.len(), 8);
        assert!(
            peak.load(Ordering::SeqCst) >= 2,
            "expected concurrent resolution, peak in-flight was {}",
            peak.load(Ordering::SeqCst)
        );
    }

    // ── Applying a prefetched remote under the lock ──

    /// A git-backed skill pinned at `old-rev` on `remote_url`.
    fn insert_git_skill(store: &SkillStore, id: &str, remote_url: &str) {
        let dir = write_skill_dir(id);
        let mut skill = sample_skill(id, id, &dir);
        skill.source_type = "git".to_string();
        skill.source_ref = Some(remote_url.to_string());
        skill.source_ref_resolved = Some(remote_url.to_string());
        skill.source_revision = Some("old-rev".to_string());
        skill.update_status = "unknown".to_string();
        store.insert_skill(&skill).unwrap();
    }

    fn prefetch(url: &str, revision: &str) -> Option<PrefetchedRemote> {
        Some(PrefetchedRemote {
            key: remote(url, None),
            result: Ok(revision.to_string()),
            unchanged: HashSet::new(),
            comparison_error: None,
        })
    }

    /// The happy path: a prefetch resolved for the skill's own remote is applied.
    #[test]
    fn matching_prefetched_remote_is_applied() {
        let repo = test_repo();
        insert_git_skill(&repo.store, "skill-1", "https://example.test/a.git");

        let dto = check_skill_update_internal_with_remote(
            &repo.store,
            "skill-1",
            false,
            prefetch("https://example.test/a.git", "new-rev"),
        )
        .unwrap();

        assert_eq!(dto.update_status, "update_available");
        let stored = repo.store.get_skill_by_id("skill-1").unwrap().unwrap();
        assert_eq!(stored.remote_revision.as_deref(), Some("new-rev"));
    }

    /// A reinstall between the off-lock resolve and this write keeps the skill's
    /// row but repoints its source. The revision resolved for the *old* remote
    /// must not be recorded against the new one — it would show a fabricated
    /// "up to date"/"update available" for a source it was never read from.
    #[test]
    fn prefetched_remote_for_a_different_source_is_discarded() {
        let repo = test_repo();
        insert_git_skill(&repo.store, "skill-1", "https://example.test/new.git");

        let dto = check_skill_update_internal_with_remote(
            &repo.store,
            "skill-1",
            false,
            prefetch("https://example.test/old.git", "rev-of-old-remote"),
        )
        .unwrap();

        assert_eq!(
            dto.update_status, "unknown",
            "status left for the next round"
        );
        let stored = repo.store.get_skill_by_id("skill-1").unwrap().unwrap();
        assert_eq!(
            stored.remote_revision, None,
            "no revision from a stale remote"
        );
        assert_eq!(stored.last_checked_at, None, "the check did not complete");
    }

    /// Insert a `local` skill whose library copy is `central_body` and whose
    /// original source path holds `source_body`, with the stored hash recorded
    /// from the library copy exactly as an install would leave it.
    fn insert_local_skill(repo: &TestRepo, id: &str, central_body: &str, source_body: &str) {
        let central = central_repo::skills_dir().join(id);
        fs::create_dir_all(&central).unwrap();
        fs::write(central.join("SKILL.md"), central_body).unwrap();

        let source = repo._tmp.path().join(format!("{id}-source"));
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("SKILL.md"), source_body).unwrap();

        let mut skill = sample_skill(id, id, &central);
        skill.source_type = "local".to_string();
        skill.source_ref = Some(source.to_string_lossy().to_string());
        skill.content_hash = Some(crate::core::content_hash::hash_directory(&central).unwrap());
        skill.update_status = "unknown".to_string();
        repo.store.insert_skill(&skill).unwrap();
    }

    /// Drives the real check, because the wiring is where this can go wrong:
    /// the tiebreaker can be correct and still never be consulted. A Windows
    /// checkout of the same skill is CRLF while the library copy synced from a
    /// Mac is LF — byte hashes disagree, but there is no update to offer, and
    /// offering one starts a re-import ping-pong between the two machines.
    #[test]
    fn a_local_source_that_differs_only_in_line_endings_is_up_to_date() {
        let repo = test_repo();
        insert_local_skill(
            &repo,
            "skill-1",
            "---\nname: skill-1\n---\nbody\n",
            "---\r\nname: skill-1\r\n---\r\nbody\r\n",
        );

        let dto =
            check_skill_update_internal_with_remote(&repo.store, "skill-1", true, None).unwrap();

        assert_eq!(dto.update_status, "up_to_date");
    }

    /// #502: `npm install` in a local skill's source is not an update.
    #[test]
    fn a_local_source_with_only_installed_dependencies_is_up_to_date() {
        let repo = test_repo();
        let body = "---\nname: skill-1\n---\nbody\n";
        insert_local_skill(&repo, "skill-1", body, body);
        let deps = repo._tmp.path().join("skill-1-source/node_modules/pkg");
        fs::create_dir_all(&deps).unwrap();
        fs::write(deps.join("index.js"), "module.exports = 1;\n").unwrap();

        let dto =
            check_skill_update_internal_with_remote(&repo.store, "skill-1", true, None).unwrap();

        assert_eq!(dto.update_status, "up_to_date");
    }

    /// A vanished library copy still has an update to offer. This is a
    /// regression guard on the end-to-end path, not proof of the empty-tree
    /// guard itself — a non-empty source cannot collide with an empty library,
    /// so what pins that collision is
    /// `content_hash::tests::an_empty_or_missing_directory_has_no_tiebreaker_hash`.
    #[test]
    fn a_missing_library_copy_is_not_up_to_date() {
        let repo = test_repo();
        insert_local_skill(
            &repo,
            "skill-1",
            "---\nname: skill-1\n---\nbody\n",
            "---\r\nname: skill-1\r\n---\r\nbody\r\n",
        );
        fs::remove_dir_all(central_repo::skills_dir().join("skill-1")).unwrap();

        let dto =
            check_skill_update_internal_with_remote(&repo.store, "skill-1", true, None).unwrap();

        assert_eq!(dto.update_status, "update_available");
    }

    /// The other half of the same wiring: the tiebreaker must not swallow a
    /// real edit. Without this, "always up to date" would pass the test above.
    #[test]
    fn a_local_source_with_a_real_edit_still_reports_an_update() {
        let repo = test_repo();
        insert_local_skill(
            &repo,
            "skill-1",
            "---\nname: skill-1\n---\nbody\n",
            "---\r\nname: skill-1\r\n---\r\nbody, rewritten\r\n",
        );

        let dto =
            check_skill_update_internal_with_remote(&repo.store, "skill-1", true, None).unwrap();

        assert_eq!(dto.update_status, "update_available");
    }

    /// A remote that failed to resolve off the lock still has to land as an
    /// `error` status here, not be swallowed as "nothing to apply" — the batch
    /// check counts that error and the card shows the reason.
    #[test]
    fn failed_prefetch_for_the_current_source_records_the_error() {
        let repo = test_repo();
        insert_git_skill(&repo.store, "skill-1", "https://example.test/a.git");

        let err = check_skill_update_internal_with_remote(
            &repo.store,
            "skill-1",
            false,
            Some(PrefetchedRemote {
                key: remote("https://example.test/a.git", None),
                result: Err("could not read from remote".to_string()),
                unchanged: HashSet::new(),
                comparison_error: None,
            }),
        )
        .unwrap_err();

        assert!(err.message.contains("could not read from remote"));
        let stored = repo.store.get_skill_by_id("skill-1").unwrap().unwrap();
        assert_eq!(stored.update_status, "error");
        assert_eq!(
            stored.last_check_error.as_deref(),
            Some("could not read from remote")
        );
    }

    /// A head that resolved, followed by a failed subtree comparison (#582).
    fn prefetch_comparison_error(url: &str, revision: &str, reason: &str) -> Option<PrefetchedRemote> {
        Some(PrefetchedRemote {
            comparison_error: Some(reason.to_string()),
            ..prefetch(url, revision).unwrap()
        })
    }

    /// The repo moved, but whether a subpath skill's directory moved with it
    /// was never established: the comparison failed. That
    /// is a failed check, like a head that could not be resolved — not an
    /// update, which the badge, the notification and auto-update would act on.
    /// The installed revision stays, so the next round compares again.
    #[test]
    fn a_failed_subtree_comparison_records_a_failed_check() {
        let repo = test_repo();
        let url = "https://example.test/a.git";
        insert_monorepo_skill(&repo.store, "a", url, Some("skills/a"), "old-rev");
        let reason = "fatal: unable to access: SSL_connect: SSL_ERROR_SYSCALL";

        let err = check_skill_update_internal_with_remote(
            &repo.store,
            "a",
            false,
            prefetch_comparison_error(url, "new-rev", reason),
        )
        .unwrap_err();

        assert_eq!(err.message, reason);
        let stored = repo.store.get_skill_by_id("a").unwrap().unwrap();
        assert_eq!(stored.update_status, "error");
        assert_eq!(stored.last_check_error.as_deref(), Some(reason));
        assert_eq!(stored.source_revision.as_deref(), Some("old-rev"));
        assert_eq!(stored.remote_revision.as_deref(), Some("new-rev"));
    }

    /// The comparison only ever answers for a subpath skill whose revision is
    /// behind the head. A skill installed from the repository root still sees
    /// the moved head as its update, and a subpath skill already at the head
    /// is up to date, whatever became of the comparison.
    #[test]
    fn a_failed_comparison_leaves_skills_it_does_not_answer_for() {
        let repo = test_repo();
        let url = "https://example.test/a.git";
        insert_monorepo_skill(&repo.store, "root", url, None, "old-rev");
        insert_monorepo_skill(&repo.store, "current", url, Some("skills/b"), "new-rev");
        let check = |id: &str| {
            check_skill_update_internal_with_remote(
                &repo.store,
                id,
                false,
                prefetch_comparison_error(url, "new-rev", "remote unreachable"),
            )
            .unwrap()
        };

        assert_eq!(check("root").update_status, "update_available");
        assert_eq!(check("current").update_status, "up_to_date");
    }

    /// Callers hold the central-repo lock across this write, so a git skill with
    /// nothing prefetched must be skipped rather than resolved inline — that
    /// inline call is the lock-held network round-trip behind the 20s "busy"
    /// failures (#315).
    #[test]
    fn missing_prefetch_never_resolves_under_the_lock() {
        let repo = test_repo();
        insert_git_skill(&repo.store, "skill-1", "https://example.test/a.git");

        let dto =
            check_skill_update_internal_with_remote(&repo.store, "skill-1", false, None).unwrap();

        assert_eq!(dto.update_status, "unknown");
        let stored = repo.store.get_skill_by_id("skill-1").unwrap().unwrap();
        assert_eq!(stored.last_checked_at, None, "no network, no write");
    }

    #[test]
    fn in_someone_elses_clone_my_changes_count_my_commits_too() {
        let repo = test_repo();
        let tmp = tempdir().unwrap();
        let work = tmp.path().join("work");
        fs::create_dir_all(work.join("review")).unwrap();
        fs::write(work.join("review/SKILL.md"), "---\nname: review\n---\nv1\n").unwrap();
        git_in(tmp.path(), &["init", "-q", "-b", "main", "work"]);
        git_in(&work, &["add", "-A"]);
        git_in(&work, &["commit", "-q", "-m", "v1"]);
        git_in(
            tmp.path(),
            &["clone", "-q", "--bare", "work", "upstream.git"],
        );
        let clone = central_repo::skills_dir().join("theirs");
        let upstream = tmp.path().join("upstream.git");
        git_in(
            tmp.path(),
            &[
                "clone",
                "-q",
                upstream.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        git_in(
            &clone,
            &[
                "remote",
                "set-url",
                "origin",
                "https://github.com/them/theirs.git",
            ],
        );
        repo_library::sync_repo_skills_unlocked(&repo.store).unwrap();
        fs::write(
            clone.join("review/SKILL.md"),
            "---\nname: review\n---\nmine\n",
        )
        .unwrap();
        git_in(&clone, &["commit", "-q", "-am", "my change"]);
        let id = repo
            .store
            .get_all_skills()
            .unwrap()
            .into_iter()
            .find(|skill| Path::new(&skill.central_path) == clone.join("review"))
            .unwrap()
            .id;

        // Without my accounts it counts as mine: only what is not committed.
        let changes = repo_skill_changes(&repo.store, &id).unwrap();
        assert!(!changes.others);
        assert!(changes.mine.entries.is_empty());

        repo.store
            .set_setting(repo_library::MY_GIT_ACCOUNTS_KEY, "me")
            .unwrap();
        let changes = repo_skill_changes(&repo.store, &id).unwrap();
        assert!(changes.others);
        let paths: Vec<&str> = changes
            .mine
            .entries
            .iter()
            .map(|e| e.relative_path.as_str())
            .collect();
        assert_eq!(paths, vec!["SKILL.md"]);
    }

    // ── Subpath skills of one monorepo (#561) ──

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=t@t", "-c", "user.name=t"])
            .args(args)
            .output()
            .expect("git must be runnable");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// `file://` wants forward slashes and, on Windows, a slash before the drive.
    fn file_url(path: &Path) -> String {
        let raw = path.display().to_string().replace('\\', "/");
        if raw.starts_with('/') {
            format!("file://{raw}")
        } else {
            format!("file:///{raw}")
        }
    }

    /// A repository holding a root skill and two sibling skills, `skills/a` and
    /// `skills/b`, served over `file://`. Returns its path, URL and first commit.
    fn monorepo(repo: &TestRepo) -> (PathBuf, String, String) {
        let dir = repo._tmp.path().join("monorepo");
        write_skill(&dir, "root");
        write_skill(&dir.join("skills/a"), "a");
        write_skill(&dir.join("skills/b"), "b");
        git_in(&dir, &["init", "-q"]);
        git_in(&dir, &["add", "-A"]);
        git_in(&dir, &["commit", "-qm", "init"]);
        // The blobless fetch is served by this repo, so the switch belongs here.
        git_in(&dir, &["config", "uploadpack.allowFilter", "true"]);
        let first = git_in(&dir, &["rev-parse", "HEAD"]);
        let url = file_url(&dir);
        (dir, url, first)
    }

    fn commit_file(dir: &Path, rel: &str, body: &str) -> String {
        fs::write(dir.join(rel), body).unwrap();
        git_in(dir, &["add", rel]);
        git_in(dir, &["commit", "-qm", rel]);
        git_in(dir, &["rev-parse", "HEAD"])
    }

    fn insert_monorepo_skill(
        store: &SkillStore,
        id: &str,
        url: &str,
        subpath: Option<&str>,
        revision: &str,
    ) {
        insert_git_skill(store, id, url);
        store
            .update_skill_source_metadata(id, Some(url), subpath, None, Some(revision))
            .unwrap();
    }

    /// The reported bug, end to end through the real check: a commit that only
    /// touches `skills/a` is an update for `a` and nothing else in that repo —
    /// except a skill installed from the repository root, which still sees
    /// every commit, exactly as before.
    #[test]
    fn a_monorepo_commit_flags_only_the_skill_it_touches() {
        let repo = test_repo();
        let (dir, url, first) = monorepo(&repo);
        insert_monorepo_skill(&repo.store, "a", &url, Some("skills/a"), &first);
        insert_monorepo_skill(&repo.store, "b", &url, Some("skills/b"), &first);
        insert_monorepo_skill(&repo.store, "root", &url, None, &first);

        let head = commit_file(&dir, "skills/a/SKILL.md", "---\nname: a\n---\nchanged\n");

        let check = |id: &str| check_skill_update_internal(&repo.store, id, true, None).unwrap();
        assert_eq!(check("a").update_status, "update_available");
        assert_eq!(check("b").update_status, "up_to_date");
        assert_eq!(check("root").update_status, "update_available");

        // `b`'s directory is the same tree at the new head, so that head is now
        // what it was installed from: the next check needs no fetch.
        let b = repo.store.get_skill_by_id("b").unwrap().unwrap();
        assert_eq!(b.source_revision.as_deref(), Some(head.as_str()));
        assert_eq!(b.remote_revision.as_deref(), Some(head.as_str()));
        let a = repo.store.get_skill_by_id("a").unwrap().unwrap();
        assert_eq!(a.source_revision.as_deref(), Some(first.as_str()));

        // A `.gitattributes` above the directory changes the bytes an update
        // writes into it — here every line ending — while its tree stays put.
        commit_file(&dir, ".gitattributes", "skills/b/** text eol=crlf\n");
        assert_eq!(check("b").update_status, "update_available");
        let b = repo.store.get_skill_by_id("b").unwrap().unwrap();
        assert_eq!(b.source_revision.as_deref(), Some(head.as_str()));
    }

    /// An installed revision the server no longer has cannot be compared.
    /// A successful head lookup does not establish an update for that subtree.
    #[test]
    fn an_unfetchable_installed_revision_records_a_failed_check() {
        let repo = test_repo();
        let (dir, url, _) = monorepo(&repo);
        let gone = "0123456789abcdef0123456789abcdef01234567";
        insert_monorepo_skill(&repo.store, "b", &url, Some("skills/b"), gone);
        commit_file(&dir, "skills/a/SKILL.md", "---\nname: a\n---\nchanged\n");

        let err = check_skill_update_internal(&repo.store, "b", true, None).unwrap_err();

        let b = repo.store.get_skill_by_id("b").unwrap().unwrap();
        assert_eq!(b.update_status, "error");
        assert_eq!(b.last_check_error.as_deref(), Some(err.message.as_str()));
        assert_eq!(b.source_revision.as_deref(), Some(gone));
    }

    /// "Check all" resolves each remote once. Its siblings — here installed at
    /// different revisions — are answered from that one resolution.
    #[test]
    fn one_resolution_answers_every_sibling_of_a_remote() {
        let repo = test_repo();
        let (dir, url, first) = monorepo(&repo);
        let second = commit_file(&dir, "SKILL.md", "---\nname: root\n---\nroot only\n");
        commit_file(&dir, "skills/a/SKILL.md", "---\nname: a\n---\nchanged\n");

        let key = remote(&url, None);
        let installed: HashSet<(String, String)> = [
            (first.clone(), "skills/a".to_string()),
            (second.clone(), "skills/b".to_string()),
        ]
        .into_iter()
        .collect();
        let out = resolve_remotes_concurrent(HashMap::from([(key.clone(), installed)]), None);

        assert_eq!(
            out[&key].unchanged,
            HashSet::from([(second, "skills/b".to_string())])
        );
    }

    fn write_skill(dir: &Path, name: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: d\n---\nbody\n"),
        )
        .unwrap();
    }

    #[test]
    fn repoint_accepts_a_valid_subpath() {
        let tmp = tempdir().unwrap();
        let repo = tmp.path();
        write_skill(&repo.join("note-manager"), "note-manager");

        let resolved = resolve_repoint_skill_dir(repo, Some("note-manager")).unwrap();
        assert_eq!(resolved, repo.join("note-manager"));
    }

    #[test]
    fn repoint_accepts_repo_root_when_it_is_a_skill() {
        let tmp = tempdir().unwrap();
        write_skill(tmp.path(), "root-skill");

        let resolved = resolve_repoint_skill_dir(tmp.path(), None).unwrap();
        assert_eq!(resolved, tmp.path());
    }

    #[test]
    fn repoint_rejects_repo_root_without_skill_md() {
        let tmp = tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("some-dir")).unwrap();

        let err = resolve_repoint_skill_dir(tmp.path(), None).unwrap_err();
        assert!(
            err.message.contains("not a skill directory"),
            "{}",
            err.message
        );
    }

    #[test]
    fn repoint_rejects_missing_subpath_instead_of_falling_back() {
        let tmp = tempdir().unwrap();
        let repo = tmp.path();
        // A real skill exists elsewhere: the lenient resolver would discover it.
        write_skill(&repo.join("other"), "other");

        let err = resolve_repoint_skill_dir(repo, Some("typo")).unwrap_err();
        assert!(err.message.contains("does not exist"), "{}", err.message);
    }

    #[test]
    fn repoint_rejects_subpath_that_is_not_a_skill_dir() {
        let tmp = tempdir().unwrap();
        let repo = tmp.path();
        fs::create_dir_all(repo.join("docs")).unwrap();

        let err = resolve_repoint_skill_dir(repo, Some("docs")).unwrap_err();
        assert!(
            err.message.contains("not a skill directory"),
            "{}",
            err.message
        );
    }

    #[test]
    fn repoint_rejects_absolute_subpath() {
        let tmp = tempdir().unwrap();
        let outside = tmp.path().join("outside");
        write_skill(&outside, "outside");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        // `Path::join` returns an absolute argument verbatim, so without the
        // guard this would install a directory from outside the checkout.
        let err = resolve_repoint_skill_dir(&repo, Some(outside.to_str().unwrap())).unwrap_err();
        assert!(
            err.message.contains("outside the repository"),
            "{}",
            err.message
        );
    }

    #[test]
    fn repoint_rejects_parent_traversal_subpath() {
        let tmp = tempdir().unwrap();
        write_skill(&tmp.path().join("outside"), "outside");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let err = resolve_repoint_skill_dir(&repo, Some("../outside")).unwrap_err();
        assert!(
            err.message.contains("outside the repository"),
            "{}",
            err.message
        );
    }

    #[cfg(unix)]
    #[test]
    fn repoint_rejects_symlink_escaping_the_checkout() {
        let tmp = tempdir().unwrap();
        let outside = tmp.path().join("outside");
        write_skill(&outside, "outside");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("link")).unwrap();

        let err = resolve_repoint_skill_dir(&repo, Some("link")).unwrap_err();
        assert!(
            err.message.contains("outside the repository"),
            "{}",
            err.message
        );
    }

    // ── resolve_skill_dir: install / update / preview resolution ───────────
    //
    // Both inputs reach this from a URL the user pasted. The cases below are
    // the ones that let a crafted or merely wrong URL resolve to something the
    // caller did not ask for.

    #[test]
    fn resolve_accepts_a_subpath_inside_the_checkout() {
        let tmp = tempdir().unwrap();
        write_skill(&tmp.path().join("skills").join("pdf"), "pdf");

        let resolved = resolve_skill_dir(tmp.path(), Some("skills/pdf"), None).unwrap();
        assert_eq!(resolved, tmp.path().join("skills").join("pdf"));
    }

    #[test]
    fn resolve_still_returns_a_container_for_enumeration() {
        // preview/confirm install walk a container to list the skills inside
        // it, so an existing non-skill directory must keep resolving.
        let tmp = tempdir().unwrap();
        write_skill(&tmp.path().join("skills").join("pdf"), "pdf");
        write_skill(&tmp.path().join("skills").join("docx"), "docx");

        let resolved = resolve_skill_dir(tmp.path(), Some("skills"), None).unwrap();
        assert_eq!(resolved, tmp.path().join("skills"));
        // What preview/confirm actually do with that container.
        assert_eq!(collect_git_skill_dirs(&resolved).len(), 2);
    }

    #[test]
    fn resolve_rejects_parent_traversal_with_and_without_a_locator() {
        let tmp = tempdir().unwrap();
        write_skill(&tmp.path().join("outside"), "outside");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        // A locator must not soften the traversal check: the escaping path is
        // refused either way, never quietly ignored in favour of discovery.
        for locator in [None, Some("outside")] {
            let err = resolve_skill_dir(&repo, Some("../outside"), locator).unwrap_err();
            assert!(
                err.message.contains("outside the repository"),
                "locator {locator:?}: {}",
                err.message
            );
        }
    }

    #[test]
    fn resolve_rejects_absolute_subpath() {
        let tmp = tempdir().unwrap();
        let outside = tmp.path().join("outside");
        write_skill(&outside, "outside");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let err =
            resolve_skill_dir(&repo, Some(outside.to_str().unwrap()), None).unwrap_err();
        assert!(
            err.message.contains("outside the repository"),
            "{}",
            err.message
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_rejects_subpath_symlinked_out_of_the_checkout() {
        let tmp = tempdir().unwrap();
        let outside = tmp.path().join("outside");
        write_skill(&outside, "outside");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("link")).unwrap();

        let err = resolve_skill_dir(&repo, Some("link"), None).unwrap_err();
        assert!(
            err.message.contains("outside the repository"),
            "{}",
            err.message
        );
    }

    #[test]
    fn resolve_rejects_a_locator_that_escapes_the_checkout() {
        // `owner/repo@../../x` survives parse_skillssh_shorthand, which only
        // checks the owner/repo half, so the locator itself can climb out.
        let tmp = tempdir().unwrap();
        write_skill(&tmp.path().join("outside"), "outside");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();

        let err = resolve_skill_dir(&repo, None, Some("../outside")).unwrap_err();
        assert!(
            err.message.contains("outside the repository"),
            "{}",
            err.message
        );
    }

    #[test]
    fn resolve_refuses_a_missing_subpath_instead_of_discovering_the_container() {
        // The measured bug: a tree URL naming a directory that does not exist
        // installed the whole `skills/` container as one skill.
        let tmp = tempdir().unwrap();
        write_skill(&tmp.path().join("skills").join("pdf"), "pdf");

        let err = resolve_skill_dir(tmp.path(), Some("artifacts-builder"), None).unwrap_err();
        assert!(err.message.contains("does not exist"), "{}", err.message);
    }

    #[test]
    fn resolve_lets_a_locator_recover_a_skill_that_moved_upstream() {
        // #278's recovery path: the stored subpath is stale because upstream
        // reorganized, and the locator finds the skill at its new home.
        let tmp = tempdir().unwrap();
        write_skill(&tmp.path().join("skills").join("db"), "db");

        let resolved = resolve_skill_dir(tmp.path(), Some("db"), Some("db")).unwrap();
        assert_eq!(resolved, tmp.path().join("skills").join("db"));
    }

    #[test]
    fn resolve_lets_a_locator_override_a_path_that_is_no_longer_the_skill() {
        // The harder half of a reorganization: the stored path still exists,
        // but upstream turned it into a container and moved the skill. Taking
        // the path would copy the container over the installed skill.
        let tmp = tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("db")).unwrap();
        write_skill(&tmp.path().join("db").join("nested"), "nested");
        write_skill(&tmp.path().join("skills").join("db"), "db");

        let resolved = resolve_skill_dir(tmp.path(), Some("db"), Some("db")).unwrap();
        assert_eq!(resolved, tmp.path().join("skills").join("db"));
    }

    #[test]
    fn resolve_errors_when_the_locator_finds_nothing() {
        // Still #278: no match must not fall through to a container or root.
        let tmp = tempdir().unwrap();
        write_skill(&tmp.path().join("skills").join("db"), "db");

        let err = resolve_skill_dir(tmp.path(), Some("gone"), Some("nope-not-here")).unwrap_err();
        assert!(err.message.contains("not found"), "{}", err.message);
    }

    /// #435: removing a library skill used to delete whatever sat at each
    /// recorded target. A real directory that replaced our symlink is the
    /// user's local fork — it must survive the removal.
    #[test]
    fn deleting_a_skill_preserves_user_content_that_replaced_a_recorded_link() {
        let repo = test_repo();
        let dir = write_skill_dir("my-skill");
        repo.store
            .insert_skill(&sample_skill("s1", "my-skill", &dir))
            .unwrap();

        let agent_tmp = tempdir().unwrap();
        let target = agent_tmp.path().join("my-skill");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("mine.txt"), "DO_NOT_OVERWRITE").unwrap();
        repo.store
            .insert_target(&SkillTargetRecord {
                id: "t1".to_string(),
                skill_id: "s1".to_string(),
                tool: "test_agent".to_string(),
                target_path: target.to_string_lossy().to_string(),
                mode: "symlink".to_string(),
                status: "ok".to_string(),
                synced_at: Some(1),
                last_error: None,
                source_hash: None,
            })
            .unwrap();

        let result = delete_managed_skills_by_ids(&repo.store, &["s1".to_string()]).unwrap();

        assert_eq!(result.deleted, 1);
        assert!(result.failed.is_empty());
        assert_eq!(
            fs::read_to_string(target.join("mine.txt")).unwrap(),
            "DO_NOT_OVERWRITE",
            "the user's local fork must survive the skill removal"
        );
        assert!(repo.store.get_targets_for_skill("s1").unwrap().is_empty());
    }

    fn site_skill_source(body: &str) -> TempDir {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("SKILL.md"), body).unwrap();
        dir
    }

    /// Reinstalling a website skill, however its URL is spelled, updates the
    /// record and directory it already has. A same-named skill from another
    /// site gets its own, even with identical content.
    #[test]
    fn a_site_skill_reinstall_keeps_its_record_and_another_site_gets_its_own() {
        let repo = test_repo();
        let feishu = "https://skills.sh/site/open.feishu.cn/lark-im";
        let v1 = site_skill_source("---\nname: lark-im\n---\nv1\n");
        let (id, installed) =
            install_site_skill_dir(&repo.store, feishu, v1.path(), None, "r", None, None).unwrap();

        let v2 = site_skill_source("---\nname: lark-im\n---\nv2\n");
        let respelled = "https://www.skills.sh/site/open.feishu.cn/lark-im";
        let (again, _) =
            install_site_skill_dir(&repo.store, respelled, v2.path(), None, "r", None, None).unwrap();
        assert_eq!(again, id);
        assert!(fs::read_to_string(installed.central_path.join("SKILL.md")).unwrap().ends_with("v2\n"));
        assert!(!central_repo::skills_dir().join("lark-im-2").exists());

        let larksuite = "https://skills.sh/site/open.larksuite.com/lark-im";
        let (other, other_result) =
            install_site_skill_dir(&repo.store, larksuite, v2.path(), None, "r", None, None).unwrap();
        assert_ne!(other, id);
        assert_eq!(other_result.name, "lark-im-2");
        let original = repo.store.get_skill_by_id(&id).unwrap().unwrap();
        assert_eq!(original.source_ref.as_deref(), Some(feishu));
    }

    /// A skills.sh id becomes a directory name in the library, so only one
    /// plain path segment is accepted (#422), checked before any record is
    /// looked up; ordinary names still install under their own name.
    #[test]
    fn a_skillssh_id_must_be_one_path_segment() {
        let repo = test_repo();
        for bad in [
            "../escape", "../../escape", "a/b", "a\\b", "..", ".", "/abs", "  ../x  ",
            "C:x", "a:b", "a\u{1}b", "a|b", "a*b", "CON", "nul.txt", "trailing.",
            "demo ", " demo", "demo\n", "\tdemo", "COM¹", "lpt³.txt",
        ] {
            let result = resolve_skillssh_install_target(&repo.store, &format!("o/r/{bad}"), bad);
            assert!(result.is_err(), "{bad:?} must be rejected, got {result:?}");
        }
        // A record for the same source does not let a bad id through.
        let inside = write_skill_dir("evil");
        let mut record = sample_skill("s-evil", "evil", &inside);
        record.source_type = "skillssh".to_string();
        record.source_ref = Some("o/r/../evil".to_string());
        repo.store.insert_skill(&record).unwrap();
        assert!(resolve_skillssh_install_target(&repo.store, "o/r/../evil", "../evil").is_err());

        for good in ["frontend-design", "my_skill", "v1.2", "技能", "a b", "x@y", "(beta)"] {
            let (name, path) =
                resolve_skillssh_install_target(&repo.store, &format!("o/r/{good}"), good).unwrap();
            assert_eq!(name, good);
            assert_eq!(path, central_repo::skills_dir().join(good));
        }
    }

    /// A record written before ids were checked can point outside the library;
    /// reinstalling it would replace that directory wholesale, so it is refused
    /// and the directory is left alone (#422).
    #[test]
    fn a_reinstall_recorded_outside_the_library_is_refused() {
        let repo = test_repo();
        // The shape an unchecked id left behind: lexically under the library.
        let outside = central_repo::skills_dir().join("../outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "mine").unwrap();
        let mut record = sample_skill("s-out", "escape", &outside);
        record.source_type = "skillssh".to_string();
        record.source_ref = Some("o/r/escape".to_string());
        repo.store.insert_skill(&record).unwrap();

        let result = resolve_skillssh_install_target(&repo.store, "o/r/escape", "escape");
        assert!(result.is_err(), "got {result:?}");
        assert_eq!(fs::read_to_string(outside.join("keep.txt")).unwrap(), "mine");

        let inside = write_skill_dir("fine");
        let mut ok = sample_skill("s-in", "fine", &inside);
        ok.source_type = "skillssh".to_string();
        ok.source_ref = Some("o/r/fine".to_string());
        repo.store.insert_skill(&ok).unwrap();
        let (name, path) = resolve_skillssh_install_target(&repo.store, "o/r/fine", "fine").unwrap();
        assert_eq!((name.as_str(), path), ("fine", inside));
    }

    /// Every replace-in-place (update, set-source, relink, reimport) stages
    /// next to the directory it replaces through `staged_path_for`, which
    /// refuses a directory outside the library (#422).
    #[test]
    fn staging_is_refused_outside_the_library() {
        let repo = test_repo();
        let outside = repo._tmp.path().join("outside");
        assert!(staged_path_for(&outside.to_string_lossy()).is_err());
        let lib = central_repo::skills_dir();
        assert!(staged_path_for(&lib.join("../outside").to_string_lossy()).is_err());
        assert!(staged_path_for(&lib.to_string_lossy()).is_err());
        let staged = staged_path_for(&lib.join("cat/fine").to_string_lossy()).unwrap();
        assert_eq!(staged.parent(), Some(lib.join("cat").as_path()));
    }

    /// A local reimport of a record that points outside the library fails
    /// without creating anything next to, or touching, that directory.
    #[test]
    fn a_reimport_recorded_outside_the_library_leaves_it_alone() {
        let repo = test_repo();
        let outside = central_repo::skills_dir().join("../outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("SKILL.md"), "---\nname: escape\n---\nmine\n").unwrap();
        let source = repo._tmp.path().join("source");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("SKILL.md"), "---\nname: escape\n---\nnew\n").unwrap();
        let mut record = sample_skill("s-out", "escape", &outside);
        record.source_type = "local".to_string();
        record.source_ref = Some(source.to_string_lossy().to_string());
        repo.store.insert_skill(&record).unwrap();

        assert!(reimport_local_skill_internal(&repo.store, "s-out", None).is_err());
        assert!(fs::read_to_string(outside.join("SKILL.md")).unwrap().ends_with("mine\n"));
        let parent = central_repo::skills_dir().parent().unwrap().to_path_buf();
        let siblings: Vec<_> = fs::read_dir(parent).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(
            siblings.iter().all(|n| !n.to_string_lossy().contains("staged")),
            "staging created next to the outside directory: {siblings:?}"
        );
    }

    /// Deleting a record that points outside the library fails and removes
    /// nothing: not the directory, not its deployments, not the record.
    #[test]
    fn deleting_a_skill_recorded_outside_the_library_removes_nothing() {
        let repo = test_repo();
        let outside = central_repo::skills_dir().join("../outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "mine").unwrap();
        repo.store.insert_skill(&sample_skill("s-out", "escape", &outside)).unwrap();
        let deployed = repo._tmp.path().join("agent/escape");
        fs::create_dir_all(&deployed).unwrap();
        fs::write(deployed.join("SKILL.md"), "copy").unwrap();
        repo.store
            .insert_target(&SkillTargetRecord {
                id: "t-out".to_string(),
                skill_id: "s-out".to_string(),
                tool: "cursor".to_string(),
                target_path: deployed.to_string_lossy().to_string(),
                mode: "copy".to_string(),
                status: "ok".to_string(),
                synced_at: Some(1),
                last_error: None,
                source_hash: None,
            })
            .unwrap();

        let result = delete_managed_skills_by_ids(&repo.store, &["s-out".to_string()]).unwrap();
        assert_eq!(result.deleted, 0);
        assert_eq!(result.failed, vec!["s-out".to_string()]);
        assert_eq!(fs::read_to_string(outside.join("keep.txt")).unwrap(), "mine");
        assert!(deployed.join("SKILL.md").exists(), "its deployment is left alone too");
        assert!(repo.store.get_skill_by_id("s-out").unwrap().is_some());
    }

    /// A folder already in the library that no record owns is not ours to
    /// replace: a new website skill with the same name goes next to it.
    #[test]
    fn a_new_site_skill_never_replaces_an_unrecorded_folder() {
        let repo = test_repo();
        let stray = central_repo::skills_dir().join("lark-doc");
        fs::create_dir_all(&stray).unwrap();
        fs::write(stray.join("notes.md"), "mine").unwrap();

        let source = site_skill_source("---\nname: lark-doc\n---\n");
        let (_, installed) = install_site_skill_dir(
            &repo.store,
            "https://skills.sh/site/open.feishu.cn/lark-doc",
            source.path(),
            None,
            "r",
            None,
            None,
        )
        .unwrap();
        assert_eq!(installed.name, "lark-doc-2");
        assert_eq!(fs::read_to_string(stray.join("notes.md")).unwrap(), "mine");
    }

    fn diff_dirs() -> (TempDir, PathBuf, PathBuf) {
        let tmp = tempdir().unwrap();
        let (old, new) = (tmp.path().join("old"), tmp.path().join("new"));
        fs::create_dir_all(&old).unwrap();
        fs::create_dir_all(&new).unwrap();
        fs::write(old.join("SKILL.md"), "# Demo\n").unwrap();
        fs::write(new.join("SKILL.md"), "# Demo\n").unwrap();
        (tmp, old, new)
    }

    /// #658: thousands of changed files list only the first
    /// MAX_DIFF_ENTRIES and say there are more.
    #[test]
    fn source_diff_lists_at_most_max_entries_and_flags_the_rest() {
        let (_tmp, old, new) = diff_dirs();
        for i in 0..MAX_DIFF_ENTRIES + 50 {
            fs::write(new.join(format!("f{i:04}.txt")), "x\n").unwrap();
        }
        let diff = build_source_diff_entries(&old, &new);
        assert_eq!(diff.entries.len(), MAX_DIFF_ENTRIES);
        assert!(diff.truncated);
        assert_eq!(diff.entries[0].relative_path, "f0000.txt");

        let (_tmp, old, new) = diff_dirs();
        for i in 0..3 {
            fs::write(new.join(format!("f{i}.txt")), "x\n").unwrap();
        }
        let diff = build_source_diff_entries(&old, &new);
        assert_eq!(diff.entries.len(), 3);
        assert!(!diff.truncated);
    }

    /// Text across entries stays within MAX_DIFF_TEXT_BYTES; the files past it
    /// are still listed, without their text.
    #[test]
    fn source_diff_text_stays_within_the_budget() {
        let (_tmp, old, new) = diff_dirs();
        let body = "line\n".repeat(MAX_DIFF_FILE_BYTES / 5 - 1);
        let files = MAX_DIFF_TEXT_BYTES / body.len() + 5;
        for i in 0..files {
            fs::write(new.join(format!("f{i:02}.md")), &body).unwrap();
        }
        let diff = build_source_diff_entries(&old, &new);
        assert_eq!(diff.entries.len(), files);
        let sent: usize = diff
            .entries
            .iter()
            .map(|e| e.updated_text.as_ref().map_or(0, String::len))
            .sum();
        assert!(sent <= MAX_DIFF_TEXT_BYTES, "sent {sent} bytes");
        assert_eq!(diff.entries[0].content_kind, "text");
        let omitted = diff.entries.iter().filter(|e| e.content_kind == "omitted").count();
        assert!(omitted >= 5, "only {omitted} omitted");
        assert!(diff.entries.iter().filter(|e| e.content_kind == "omitted").all(|e| e.updated_text.is_none()));
    }

    /// Files too large to preview are compared by content without being read
    /// whole: an identical pair is unchanged, a same-sized different pair is
    /// reported as too large.
    #[test]
    fn source_diff_compares_large_files_by_content() {
        let (_tmp, old, new) = diff_dirs();
        let big = "a".repeat(MAX_DIFF_FILE_BYTES + 100_000);
        fs::write(old.join("same.bin"), &big).unwrap();
        fs::write(new.join("same.bin"), &big).unwrap();
        let mut changed = big.clone();
        changed.replace_range(MAX_DIFF_FILE_BYTES + 50_000..MAX_DIFF_FILE_BYTES + 50_001, "b");
        fs::write(old.join("changed.bin"), &big).unwrap();
        fs::write(new.join("changed.bin"), &changed).unwrap();

        let diff = build_source_diff_entries(&old, &new);
        let paths: Vec<_> = diff.entries.iter().map(|e| (e.relative_path.as_str(), e.content_kind.as_str())).collect();
        assert_eq!(paths, [("changed.bin", "too_large")]);
    }

    fn git_change(
        path: &str,
        kind: repo_skill_diff::ChangeKind,
        before: repo_skill_diff::Content,
        after: repo_skill_diff::Content,
    ) -> repo_skill_diff::FileChange {
        repo_skill_diff::FileChange {
            path: path.to_string(),
            kind,
            before,
            after,
            exec_before: false,
            exec_after: false,
        }
    }

    /// Git's changes read as the same entries the source diff shows.
    #[test]
    fn repo_changes_read_as_diff_entries() {
        use repo_skill_diff::{ChangeKind, Changes, Content};
        let text = |s: &str| Content::Bytes(s.as_bytes().to_vec());
        let mut exec = git_change(
            "run.sh",
            ChangeKind::Modified,
            text("echo\n"),
            text("echo\n"),
        );
        exec.exec_after = true;
        let list = repo_diff_entries(Changes {
            files: vec![
                git_change("SKILL.md", ChangeKind::Modified, text("v1\n"), text("v2\n")),
                git_change("new.md", ChangeKind::Added, Content::Absent, text("new\n")),
                git_change(
                    "old.md",
                    ChangeKind::Removed,
                    text("old\n"),
                    Content::Absent,
                ),
                git_change(
                    "big.md",
                    ChangeKind::Modified,
                    text("a\n"),
                    Content::TooLarge,
                ),
                git_change(
                    "logo.bin",
                    ChangeKind::Modified,
                    Content::Bytes(vec![0, 1]),
                    Content::Bytes(vec![0, 2]),
                ),
                exec,
            ],
            truncated: true,
        });
        let rows: Vec<_> = list
            .entries
            .iter()
            .map(|e| {
                (
                    e.relative_path.as_str(),
                    e.status.as_str(),
                    e.content_kind.as_str(),
                    e.original_text.as_deref(),
                    e.updated_text.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("SKILL.md", "modified", "text", Some("v1\n"), Some("v2\n")),
                ("new.md", "added", "text", None, Some("new\n")),
                ("old.md", "removed", "text", Some("old\n"), None),
                ("big.md", "modified", "too_large", None, None),
                ("logo.bin", "modified", "binary", None, None),
                ("run.sh", "modified", "permission_only", None, None),
            ]
        );
        assert!(list.entries[5].executable_after);
        assert!(list.truncated);
        assert!(list.error.is_none());
    }

    #[test]
    fn repo_changes_keep_their_text_within_the_budget() {
        use repo_skill_diff::{ChangeKind, Changes, Content};
        let body = "x".repeat(MAX_DIFF_FILE_BYTES);
        let files = MAX_DIFF_TEXT_BYTES / body.len() + 3;
        let list = repo_diff_entries(Changes {
            files: (0..files)
                .map(|i| {
                    git_change(
                        &format!("f{i:02}.md"),
                        ChangeKind::Added,
                        Content::Absent,
                        Content::Bytes(body.as_bytes().to_vec()),
                    )
                })
                .collect(),
            truncated: false,
        });
        let sent: usize = list
            .entries
            .iter()
            .map(|e| e.updated_text.as_ref().map_or(0, String::len))
            .sum();
        assert!(sent <= MAX_DIFF_TEXT_BYTES);
        assert_eq!(list.entries[0].content_kind, "text");
        assert_eq!(list.entries[files - 1].content_kind, "omitted");
    }

    #[test]
    fn repo_changes_that_could_not_be_read_say_why() {
        let list = repo_diff_list(Err("not a git repository".to_string()));
        assert!(list.entries.is_empty());
        assert_eq!(list.error.as_deref(), Some("not a git repository"));
    }

    fn skill_files_fixture() -> (TempDir, PathBuf) {
        let tmp = tempdir().unwrap();
        let skill = tmp.path().join("skill");
        fs::create_dir_all(skill.join("references")).unwrap();
        fs::write(skill.join("SKILL.md"), "# Demo\n").unwrap();
        fs::write(skill.join("references/notes.md"), "notes").unwrap();
        fs::write(skill.join("logo.bin"), [0u8, 1, 2, 3]).unwrap();
        fs::write(skill.join("big.txt"), "a".repeat(MAX_DIFF_FILE_BYTES + 1)).unwrap();
        // A sibling outside the skill that a traversal would reach.
        fs::write(tmp.path().join("secret.txt"), "outside").unwrap();
        (tmp, skill)
    }

    #[test]
    fn list_skill_files_returns_content_scope_with_sizes() {
        let (_tmp, skill) = skill_files_fixture();
        fs::create_dir_all(skill.join(".git")).unwrap();
        fs::write(skill.join(".git/HEAD"), "ref").unwrap();

        let files = list_skill_files_in(&skill);
        let paths: Vec<&str> = files.iter().map(|f| f.relative_path.as_str()).collect();
        assert_eq!(
            paths,
            ["SKILL.md", "big.txt", "logo.bin", "references/notes.md"]
        );
        let notes = files
            .iter()
            .find(|f| f.relative_path == "references/notes.md")
            .unwrap();
        assert_eq!(notes.size, 5);
        assert!(!notes.executable);
    }

    #[cfg(unix)]
    #[test]
    fn list_skill_files_marks_executables() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, skill) = skill_files_fixture();
        let script = skill.join("run.sh");
        fs::write(&script, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let files = list_skill_files_in(&skill);
        assert!(
            files
                .iter()
                .find(|f| f.relative_path == "run.sh")
                .unwrap()
                .executable
        );
        assert!(
            !files
                .iter()
                .find(|f| f.relative_path == "SKILL.md")
                .unwrap()
                .executable
        );
    }

    #[test]
    fn read_skill_file_classifies_text_binary_and_too_large() {
        let (_tmp, skill) = skill_files_fixture();

        let text = read_skill_file_in(&skill, "references/notes.md").unwrap();
        assert_eq!(text.content_kind, "text");
        assert_eq!(text.text.as_deref(), Some("notes"));

        let binary = read_skill_file_in(&skill, "logo.bin").unwrap();
        assert_eq!(binary.content_kind, "binary");
        assert!(binary.text.is_none());

        let big = read_skill_file_in(&skill, "big.txt").unwrap();
        assert_eq!(big.content_kind, "too_large");
        assert!(big.text.is_none());
    }

    /// An unreadable file pins both rules: a large one is judged from its size
    /// without being read (reading it would fail), and a small one reports the
    /// read failure instead of passing for binary.
    #[cfg(unix)]
    #[test]
    fn read_skill_file_judges_size_unread_and_reports_read_failures() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, skill) = skill_files_fixture();
        let small = skill.join("locked.md");
        fs::write(&small, "locked").unwrap();
        for name in ["big.txt", "locked.md"] {
            fs::set_permissions(skill.join(name), fs::Permissions::from_mode(0o000)).unwrap();
        }
        // Root reads through 0o000, so there is nothing to pin.
        if fs::read(&small).is_ok() {
            return;
        }

        let big = read_skill_file_in(&skill, "big.txt").unwrap();
        assert_eq!(big.content_kind, "too_large");
        assert!(read_skill_file_in(&skill, "locked.md").is_err());
    }

    #[test]
    fn read_skill_file_only_reads_listed_paths() {
        let (tmp, skill) = skill_files_fixture();
        let outside = tmp.path().join("secret.txt");
        let absolute = outside.to_string_lossy().into_owned();
        for path in [
            "../secret.txt",
            "references/../../secret.txt",
            absolute.as_str(),
            "./SKILL.md",
            "references",
            "missing.md",
        ] {
            assert!(
                read_skill_file_in(&skill, path).is_err(),
                "{path} must not be readable"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn read_skill_file_does_not_follow_symlinks_out_of_the_skill() {
        let (tmp, skill) = skill_files_fixture();
        std::os::unix::fs::symlink(tmp.path().join("secret.txt"), skill.join("link.txt")).unwrap();

        assert!(list_skill_files_in(&skill)
            .iter()
            .all(|f| f.relative_path != "link.txt"));
        assert!(read_skill_file_in(&skill, "link.txt").is_err());
    }

    // ── Git project (`repo`) skills: never replaced or deleted ──

    /// A clone in the library holding one skill, recorded as `source_type`.
    fn skill_in_clone(repo: &TestRepo, source_type: &str) -> (PathBuf, PathBuf, SkillRecord) {
        let clone = central_repo::skills_dir().join("skills-ios");
        fs::create_dir_all(&clone).unwrap();
        git2::Repository::init(&clone).unwrap();
        let dir = clone.join("swiftui-review");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            "---\nname: swiftui-review\n---\nmine\n",
        )
        .unwrap();
        let mut record = sample_skill("repo-skill", "swiftui-review", &dir);
        record.source_type = source_type.to_string();
        record.source_ref = Some("https://example.invalid/me/skills-ios.git".to_string());
        record.source_subpath = Some("swiftui-review".to_string());
        repo.store.insert_skill(&record).unwrap();
        (clone, dir, record)
    }

    #[test]
    fn a_git_repo_skill_lists_the_folder_it_sits_in() {
        let repo = test_repo();
        let dir = central_repo::skills_dir().join("mine/skills/ios/review");
        fs::create_dir_all(&dir).unwrap();
        let mut record = sample_skill("in-repo", "review", &dir);
        record.source_type = repo_library::SOURCE_TYPE_REPO.to_string();
        record.source_subpath = Some("skills/ios/review".to_string());
        repo.store.insert_skill(&record).unwrap();
        let copy = central_repo::skills_dir().join("review-copy");
        fs::create_dir_all(&copy).unwrap();
        let mut other = sample_skill("copied", "review-copy", &copy);
        other.source_subpath = Some("skills/ios/review".to_string());
        repo.store.insert_skill(&other).unwrap();

        let listed = |id: &str| managed_skill_by_id(&repo.store, id).unwrap().repo_folder;
        assert_eq!(listed("in-repo").as_deref(), Some("ios"));
        assert_eq!(listed("copied"), None);
    }

    fn assert_untouched(clone: &Path, dir: &Path) {
        assert_eq!(
            fs::read_to_string(dir.join("SKILL.md")).unwrap(),
            "---\nname: swiftui-review\n---\nmine\n"
        );
        assert!(clone.join(".git").is_dir());
    }

    #[test]
    fn repo_skills_refuse_update_reimport_and_set_source_without_touching_files() {
        let repo = test_repo();
        let (clone, dir, record) = skill_in_clone(&repo, repo_library::SOURCE_TYPE_REPO);

        let update = update_git_skill_internal(&repo.store, &record.id, None, None, None);
        assert!(update.unwrap_err().message.contains("Git project skill"));
        let reimport = reimport_local_skill_internal(&repo.store, &record.id, None);
        assert!(reimport.unwrap_err().message.contains("Git project skill"));
        // `force` must not get past it either. The URL is unreachable, so an
        // error about the network would mean the guard came too late.
        let set_source = set_git_source_internal(
            &repo.store,
            &record.id,
            "https://example.invalid/other/repo.git",
            None,
            None,
            None,
            true,
            false,
        );
        assert!(set_source
            .unwrap_err()
            .message
            .contains("Git project skill"));

        assert_untouched(&clone, &dir);
        let after = repo.store.get_skill_by_id(&record.id).unwrap().unwrap();
        assert_eq!(after.source_type, repo_library::SOURCE_TYPE_REPO);
        assert_eq!(after.source_ref, record.source_ref);
    }

    #[test]
    fn repo_skill_update_check_reports_local_only_so_auto_update_never_runs() {
        let repo = test_repo();
        let (_clone, _dir, record) = skill_in_clone(&repo, repo_library::SOURCE_TYPE_REPO);
        repo.store
            .update_skill_check_state(&record.id, None, "unknown", None)
            .unwrap();

        let dto =
            check_skill_update_internal_with_remote(&repo.store, &record.id, true, None).unwrap();
        assert_eq!(dto.update_status, "local_only");
    }

    #[test]
    fn any_skill_inside_a_clone_is_protected_whatever_its_recorded_type() {
        let repo = test_repo();
        // Recorded as `git` (not converted by the scan): the type check would
        // let an update through, the location guard must not.
        let (clone, dir, record) = skill_in_clone(&repo, "git");

        let update = update_git_skill_internal(&repo.store, &record.id, None, None, None);
        assert!(update
            .unwrap_err()
            .message
            .contains("inside the git repository"));

        let result =
            delete_managed_skills_by_ids(&repo.store, std::slice::from_ref(&record.id)).unwrap();
        assert_eq!(result.deleted, 0);
        assert_eq!(result.failed, vec![record.id.clone()]);
        // The refusal says why, rather than reading as "not found".
        assert!(result.errors[0].contains("inside the git repository"));
        assert!(repo.store.get_skill_by_id(&record.id).unwrap().is_some());

        assert_untouched(&clone, &dir);
    }

    #[test]
    fn swap_and_installer_refuse_folders_inside_a_clone() {
        let repo = test_repo();
        let (clone, dir, _record) = skill_in_clone(&repo, repo_library::SOURCE_TYPE_REPO);

        let staged = central_repo::skills_dir().join(".staged-test");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("SKILL.md"), "replacement").unwrap();
        assert!(swap_skill_directory(&staged, &dir).is_err());
        assert!(!staged.exists(), "the staged copy is cleaned up");
        // The clone's root is the worst case: replacing it would drop `.git`.
        let staged_root = central_repo::skills_dir().join(".staged-root");
        fs::create_dir_all(&staged_root).unwrap();
        assert!(swap_skill_directory(&staged_root, &clone).is_err());

        let source = repo._tmp.path().join("elsewhere");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("SKILL.md"), "replacement").unwrap();
        assert!(installer::install_skill_dir_to_destination(&source, "x", &dir).is_err());
        assert!(installer::install_skill_dir_to_destination(&source, "x", &clone).is_err());

        assert_untouched(&clone, &dir);
    }

    #[test]
    fn a_repo_skill_is_deleted_in_its_repository_and_only_a_gone_one_loses_its_record() {
        let repo = test_repo();
        let (clone, dir, record) = skill_in_clone(&repo, repo_library::SOURCE_TYPE_REPO);
        sync_metadata::write_all_from_db_unlocked(&repo.store).unwrap();
        let link = repo
            ._tmp
            .path()
            .join("project/.claude/skills/swiftui-review");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        repo.store
            .insert_target(&SkillTargetRecord {
                id: "t1".to_string(),
                skill_id: record.id.clone(),
                tool: "claude_code".to_string(),
                target_path: link.to_string_lossy().to_string(),
                mode: "symlink".to_string(),
                status: "ok".to_string(),
                synced_at: Some(1),
                last_error: None,
                source_hash: None,
            })
            .unwrap();

        // Its folder is in the clone: nothing changes, and the reason says
        // where to delete it.
        let result =
            delete_managed_skills_by_ids(&repo.store, std::slice::from_ref(&record.id)).unwrap();
        assert_eq!(result.deleted, 0);
        assert_eq!(result.failed, vec![record.id.clone()]);
        assert_eq!(result.errors, vec![REPO_SKILL_IN_CLONE.to_string()]);
        assert_untouched(&clone, &dir);
        assert!(link.symlink_metadata().is_ok(), "still deployed");
        assert!(repo.store.get_skill_by_id(&record.id).unwrap().is_some());

        // Deleted in the repository: the record and its deployment go.
        fs::remove_dir_all(&dir).unwrap();
        let result =
            delete_managed_skills_by_ids(&repo.store, std::slice::from_ref(&record.id)).unwrap();
        assert_eq!(result.deleted, 1);
        assert!(result.failed.is_empty());
        assert!(
            link.symlink_metadata().is_err(),
            "the deployment link is gone"
        );
        assert!(repo.store.get_skill_by_id(&record.id).unwrap().is_none());
        assert!(clone.join(".git").is_dir());
    }

    // ── Clone a whole repository from Git install ──

    /// A bare repository with two skills under `skills/`, outside the library.
    fn bare_remote_with_two_skills(tmp: &Path) -> PathBuf {
        let work = tmp.join("work");
        for name in ["review", "plan"] {
            let dir = work.join("skills").join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
        }
        git_in(&work, &["init", "-q", "-b", "main"]);
        git_in(&work, &["add", "."]);
        git_in(&work, &["commit", "-q", "-m", "skills"]);
        let remote = tmp.join("remote.git");
        git_in(tmp, &["clone", "-q", "--bare", "work", "remote.git"]);
        remote
    }

    #[test]
    fn a_cloned_repo_is_on_the_git_repo_page_with_its_skills_recorded() {
        let repo = test_repo();
        let remote = bare_remote_with_two_skills(repo._tmp.path());

        let result = clone_resolved_repo(
            &repo.store,
            &file_url(&remote),
            None,
            "Tools",
            None,
            None,
            None,
        )
        .unwrap();

        assert_eq!(result.rel_path, "Tools");
        assert_eq!(result.skills, 2);
        let repos: Vec<String> = repo_library::list_repos()
            .into_iter()
            .map(|r| r.rel_path)
            .collect();
        assert_eq!(repos, vec!["Tools"]);
        let mut names: Vec<String> = repo
            .store
            .get_all_skills()
            .unwrap()
            .into_iter()
            .filter(|s| s.source_type == repo_library::SOURCE_TYPE_REPO)
            .map(|s| s.name)
            .collect();
        names.sort();
        assert_eq!(names, vec!["plan", "review"]);

        let second = clone_resolved_repo(
            &repo.store,
            &file_url(&remote),
            None,
            "Tools-2",
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(second.skills, 2, "only the skills of this clone");
    }

    #[test]
    fn a_clone_into_a_taken_folder_is_refused_and_keeps_what_is_there() {
        let repo = test_repo();
        let remote = bare_remote_with_two_skills(repo._tmp.path());
        write_skill_dir("Tools");

        let err = clone_resolved_repo(
            &repo.store,
            &file_url(&remote),
            None,
            "Tools",
            None,
            None,
            None,
        )
        .unwrap_err();

        assert!(
            err.message.contains("already has a folder named Tools"),
            "{}",
            err.message
        );
        assert!(central_repo::skills_dir().join("Tools/SKILL.md").is_file());
        assert!(!central_repo::skills_dir().join("Tools/.git").exists());
    }

    #[test]
    fn a_preview_offers_to_clone_a_git_repo_but_not_a_website_skill() {
        let repo = test_repo();
        let checkout = repo._tmp.path().join("checkout");
        for name in ["review", "plan"] {
            let dir = checkout.join("skills").join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
        }
        let library = central_repo::skills_dir().to_string_lossy().to_string();

        let whole = git_fetcher::parse_git_source("https://github.com/Dimillian/Skills");
        let preview = git_preview_result(&checkout, &checkout, Some(&whole));
        assert_eq!(preview.skills.len(), 2);
        assert_eq!(preview.clone_folder.as_deref(), Some("Skills"));
        assert!(!preview.scoped);
        assert_eq!(preview.library_dir, library);

        let part = git_fetcher::parse_git_source(
            "https://github.com/Dimillian/Skills/tree/main/skills/plan",
        );
        assert_eq!(part.subpath.as_deref(), Some("skills/plan"));
        let preview = git_preview_result(&checkout, &checkout.join("skills/plan"), Some(&part));
        assert_eq!(preview.clone_folder.as_deref(), Some("Skills"));
        assert!(preview.scoped, "the list holds only part of the repo");

        let site = git_preview_result(&checkout, &checkout, None);
        assert_eq!(site.skills.len(), 2);
        assert_eq!(site.clone_folder, None);
        assert!(!site.scoped);
    }

    #[test]
    fn a_website_skill_or_a_bad_folder_name_is_refused_before_any_clone() {
        let repo = test_repo();
        let remote = bare_remote_with_two_skills(repo._tmp.path());

        let site = clone_repo_internal(
            &repo.store,
            "https://skills.sh/site/example.com/review",
            "review",
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(site.kind, crate::core::error::ErrorKind::InvalidInput);
        assert!(site.message.contains("website"), "{}", site.message);
        let bad = clone_repo_internal(
            &repo.store,
            &remote.to_string_lossy(),
            ".hidden",
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(
            bad.kind,
            crate::core::error::ErrorKind::InvalidInput,
            "{}",
            bad.message
        );
        assert_eq!(fs::read_dir(central_repo::skills_dir()).unwrap().count(), 0);
        assert!(repo.store.get_all_skills().unwrap().is_empty());
    }
}

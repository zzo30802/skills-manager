//! Pushing and pulling a clone of the library (§7.1 step 6), each after the
//! user looked at what would go where.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::State;

use crate::core::audit_log::AuditDraft;
use crate::core::error::AppError;
use crate::core::repo_lock::RepoLock;
use crate::core::repo_sync::{self, PullPreview, PushPreview};
use crate::core::skill_store::SkillStore;
use crate::core::{central_repo, repo_commit, repo_library};

/// The clone at `rel_path` in the library, on disk, and whether it is
/// being tried out.
fn clone_root(rel_path: &str) -> Result<(PathBuf, bool), AppError> {
    let repo = repo_library::list_repos()
        .into_iter()
        .find(|repo| repo.rel_path == rel_path && !repo.missing)
        .ok_or_else(|| {
            AppError::not_found(format!("'{rel_path}' is not a repository in the library"))
        })?;
    Ok((central_repo::skills_dir().join(&repo.rel_path), repo.trial))
}

/// `(rel_path, name)` of the skills recorded in the clone at `root`.
fn named_skills(store: &SkillStore, root: &Path) -> Result<Vec<(String, String)>, AppError> {
    let records = store.get_all_skills().map_err(AppError::db)?;
    let names: HashMap<&str, &str> = records
        .iter()
        .map(|r| (r.id.as_str(), r.name.as_str()))
        .collect();
    Ok(repo_commit::skills_in(&records, root)
        .into_iter()
        .map(|(rel, id)| {
            let name = names
                .get(id.as_str())
                .map_or(rel.clone(), |n| n.to_string());
            (rel, name)
        })
        .collect())
}

fn failed(err: anyhow::Error) -> AppError {
    AppError::invalid_input(format!("{err:#}"))
}

/// Where a clone's branch would be pushed and which commits would go.
#[tauri::command]
pub async fn preview_repo_push(rel_path: String) -> Result<PushPreview, AppError> {
    tauri::async_runtime::spawn_blocking(move || {
        let (root, trial) = clone_root(&rel_path)?;
        repo_sync::push_preview(&root, &rel_path, trial).map_err(failed)
    })
    .await?
}

/// Push a clone's branch as previewed, if nothing was committed since
/// (`head`). Never forced.
#[tauri::command]
pub async fn push_repo(
    rel_path: String,
    head: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<PushPreview, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (root, trial) = clone_root(&rel_path)?;
        let proxy = store.proxy_url();
        let pushed =
            repo_sync::push(&root, &rel_path, trial, &head, proxy.as_deref()).map_err(failed)?;
        store.log_audit(
            AuditDraft::new("push")
                .detail(format!(
                    "pushed {} commits of {rel_path} to {} {}",
                    pushed.commits.total, pushed.url, pushed.branch
                ))
                .ok(),
        );
        Ok(pushed)
    })
    .await?
}

/// What pulling a clone's upstream, as of the last fetch, would bring.
#[tauri::command]
pub async fn preview_repo_pull(
    rel_path: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<PullPreview, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (root, _) = clone_root(&rel_path)?;
        let skills = named_skills(&store, &root)?;
        repo_sync::pull_preview(&root, &rel_path, &skills).map_err(failed)
    })
    .await?
}

/// Fast-forward a clone to `target`, as previewed, then look at its skills
/// again. Never merges.
#[tauri::command]
pub async fn pull_repo(
    rel_path: String,
    head: String,
    target: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<PullPreview, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (root, _) = clone_root(&rel_path)?;
        let _lock =
            RepoLock::acquire_foreground("pull a library repository").map_err(AppError::io)?;
        let skills = named_skills(&store, &root)?;
        let pulled = repo_sync::pull(&root, &rel_path, &skills, &head, &target).map_err(failed)?;
        store.log_audit(
            AuditDraft::new("pull")
                .detail(format!(
                    "fast-forwarded {rel_path} by {} commits to {}",
                    pulled.commits.total, pulled.target
                ))
                .ok(),
        );
        repo_library::sync_repo_skills_unlocked(&store).map_err(AppError::db)?;
        Ok(pulled)
    })
    .await?
}

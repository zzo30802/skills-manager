//! Following the authors of moved skills (§7.1 step 5): what changed, and
//! the reminders the user has dismissed. Nothing here writes to a repo.

use std::sync::Arc;
use tauri::State;

use crate::core::error::AppError;
use crate::core::skill_store::SkillStore;
use crate::core::source_tracking::{self, RepoSourceUpdates, SeenChange};

/// What the authors of the skills moved into each clone did since, as of the
/// last fetch.
#[tauri::command]
pub async fn list_source_updates(
    store: State<'_, Arc<SkillStore>>,
) -> Result<Vec<RepoSourceUpdates>, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || Ok(source_tracking::list_updates(&store))).await?
}

/// Stop reminding of these changes and new skills until the author changes
/// them again.
#[tauri::command]
pub async fn mark_source_updates_seen(
    changes: Vec<SeenChange>,
    new_skills: Vec<String>,
    store: State<'_, Arc<SkillStore>>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        source_tracking::mark_seen(&store, &changes, &new_skills).map_err(AppError::db)
    })
    .await?
}

/// Follow a moved skill's author again, or no longer.
#[tauri::command]
pub async fn set_source_tracked(
    key: String,
    tracked: bool,
    store: State<'_, Arc<SkillStore>>,
) -> Result<(), AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        source_tracking::set_tracked(&store, &key, tracked).map_err(AppError::db)
    })
    .await?
}

//! Committing in a clone of the library (§7.1 step 6): what is not
//! committed, by skill, and a commit of the files the user picks after a
//! local check for secrets. Nothing is pushed.

use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use tauri::State;

use crate::commands::skills::{MAX_DIFF_FILE_BYTES, SkillSourceDiffEntryDto, repo_diff_entries};
use crate::core::audit_log::AuditDraft;
use crate::core::error::AppError;
use crate::core::repo_commit::{self, CommitBlock, CommitOutcome};
use crate::core::repo_lock::RepoLock;
use crate::core::skill_store::SkillStore;
use crate::core::{central_repo, repo_library, repo_skill_diff, repo_status};

/// At most this many changed files are listed; more and the user is sent
/// to a terminal.
const MAX_COMMIT_FILES: usize = 500;

/// The changed files of one skill, or of none.
#[derive(Debug, Serialize)]
pub struct CommitGroupDto {
    /// `None` for files in no skill, such as `.skill-sources.json`.
    pub skill_id: Option<String>,
    pub name: Option<String>,
    /// The skill's folder, relative to the clone.
    pub path: Option<String>,
    /// Paths relative to the clone.
    pub entries: Vec<SkillSourceDiffEntryDto>,
}

#[derive(Debug, Serialize)]
pub struct CommitPreviewDto {
    pub repo: String,
    pub branch: Option<String>,
    pub trial: bool,
    /// Why nothing can be committed now; `groups` is empty then.
    pub block: Option<CommitBlock>,
    /// By skill name; files in no skill last.
    pub groups: Vec<CommitGroupDto>,
}

/// The clone at `rel_path` in the library, on disk.
fn clone_root(rel_path: &str) -> Result<(PathBuf, repo_library::LibraryRepo), AppError> {
    let repo = repo_library::list_repos()
        .into_iter()
        .find(|repo| repo.rel_path == rel_path && !repo.missing)
        .ok_or_else(|| {
            AppError::not_found(format!("'{rel_path}' is not a repository in the library"))
        })?;
    Ok((central_repo::skills_dir().join(&repo.rel_path), repo))
}

fn preview(store: &SkillStore, rel_path: &str) -> Result<CommitPreviewDto, AppError> {
    let (root, repo) = clone_root(rel_path)?;
    let status = repo_status::read_status(&root, rel_path);
    let mut dto = CommitPreviewDto {
        repo: repo.rel_path.clone(),
        branch: status.branch.clone(),
        trial: repo.trial,
        block: repo_commit::block_of(&status),
        groups: Vec::new(),
    };
    if dto.block.is_some() {
        return Ok(dto);
    }
    let limits = repo_skill_diff::Limits {
        max_files: MAX_COMMIT_FILES,
        max_file_bytes: MAX_DIFF_FILE_BYTES as u64,
    };
    let changes = match repo_skill_diff::uncommitted(&root, limits) {
        Ok(changes) => changes,
        Err(err) => {
            dto.block = Some(CommitBlock::Unreadable {
                error: format!("{err:#}"),
            });
            return Ok(dto);
        }
    };
    if changes.truncated {
        dto.block = Some(CommitBlock::TooMany {
            max: MAX_COMMIT_FILES,
        });
        return Ok(dto);
    }
    if changes.files.is_empty() {
        dto.block = Some(CommitBlock::Nothing);
        return Ok(dto);
    }
    let records = store.get_all_skills().map_err(AppError::db)?;
    let names: HashMap<&str, &str> = records
        .iter()
        .map(|r| (r.id.as_str(), r.name.as_str()))
        .collect();
    let skills = repo_commit::skills_in(&records, &root);
    let mut by_skill: Vec<CommitGroupDto> = Vec::new();
    for entry in repo_diff_entries(changes).entries {
        let skill = repo_commit::skill_of(&entry.relative_path, &skills);
        let id = skill.map(|(_, id)| id.clone());
        match by_skill.iter_mut().find(|g| g.skill_id == id) {
            Some(group) => group.entries.push(entry),
            None => by_skill.push(CommitGroupDto {
                name: id
                    .as_deref()
                    .and_then(|id| names.get(id))
                    .map(|name| name.to_string()),
                path: skill.map(|(rel, _)| rel.clone()),
                skill_id: id,
                entries: vec![entry],
            }),
        }
    }
    by_skill.sort_by(|a, b| {
        (a.skill_id.is_none(), &a.name, &a.path).cmp(&(b.skill_id.is_none(), &b.name, &b.path))
    });
    dto.groups = by_skill;
    Ok(dto)
}

/// What is not committed in a clone, by skill, and whether it can be
/// committed now. Read-only.
#[tauri::command]
pub async fn preview_repo_commit(
    rel_path: String,
    store: State<'_, Arc<SkillStore>>,
) -> Result<CommitPreviewDto, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || preview(&store, &rel_path)).await?
}

/// Commit the picked files of a clone (paths relative to it) with
/// `message`, unless the check finds what looks like a secret in them that
/// is not in `allowed` (ids of hits the user said are not secrets).
#[tauri::command]
pub async fn commit_repo_changes(
    rel_path: String,
    paths: Vec<String>,
    message: String,
    allowed: Vec<String>,
    store: State<'_, Arc<SkillStore>>,
) -> Result<CommitOutcome, AppError> {
    let store = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let (root, _) = clone_root(&rel_path)?;
        let _lock =
            RepoLock::acquire_foreground("commit in a library repository").map_err(AppError::io)?;
        let allowed: BTreeSet<String> = allowed.into_iter().collect();
        let outcome = repo_commit::commit(&root, &rel_path, &paths, &message, &allowed)
            .map_err(|err| AppError::invalid_input(format!("{err:#}")))?;
        if let CommitOutcome::Committed { commit, files } = &outcome {
            store.log_audit(
                AuditDraft::new("commit")
                    .detail(format!("committed {files} files in {rel_path} as {commit}"))
                    .ok(),
            );
        }
        Ok(outcome)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use tempfile::tempdir;

    fn run(dir: &Path, args: &[&str]) {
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
    }

    fn write_skill(dir: &Path, name: &str, body: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: d\n---\n{body}"),
        )
        .unwrap();
    }

    fn paths(group: &CommitGroupDto) -> Vec<&str> {
        group
            .entries
            .iter()
            .map(|e| e.relative_path.as_str())
            .collect()
    }

    #[test]
    fn the_changes_are_listed_by_skill_with_files_in_none_last() {
        let _guard = central_repo::test_base_dir_lock();
        let tmp = tempdir().unwrap();
        central_repo::set_test_base_dir_override(Some(tmp.path().join("center")));
        let skills = central_repo::skills_dir();
        let mine = skills.join("my-skills");
        fs::create_dir_all(&mine).unwrap();
        run(&mine, &["init", "-q", "-b", "main"]);
        write_skill(&mine.join("ios/swift-review"), "swift-review", "v1\n");
        write_skill(
            &mine.join("android/review-android"),
            "review-android",
            "v1\n",
        );
        run(&mine, &["add", "-A"]);
        run(&mine, &["commit", "-qm", "init"]);
        let store = SkillStore::new(&tmp.path().join("skills.db")).unwrap();
        repo_library::sync_repo_skills_unlocked(&store).unwrap();

        let clean = preview(&store, "my-skills").unwrap();
        assert_eq!(clean.block, Some(CommitBlock::Nothing));
        assert!(clean.groups.is_empty());

        write_skill(&mine.join("ios/swift-review"), "swift-review", "v2\n");
        fs::write(mine.join("ios/swift-review/notes.md"), "n\n").unwrap();
        write_skill(
            &mine.join("android/review-android"),
            "review-android",
            "v2\n",
        );
        fs::write(mine.join(".skill-sources.json"), "{}\n").unwrap();
        repo_library::set_trial("my-skills", true).unwrap();

        let dto = preview(&store, "my-skills").unwrap();
        assert_eq!(dto.block, None);
        assert_eq!(dto.branch.as_deref(), Some("main"));
        assert!(dto.trial);
        let groups: Vec<(Option<&str>, Option<&str>, Vec<&str>)> = dto
            .groups
            .iter()
            .map(|g| (g.name.as_deref(), g.path.as_deref(), paths(g)))
            .collect();
        assert_eq!(
            groups,
            vec![
                (
                    Some("review-android"),
                    Some("android/review-android"),
                    vec!["android/review-android/SKILL.md"]
                ),
                (
                    Some("swift-review"),
                    Some("ios/swift-review"),
                    vec!["ios/swift-review/SKILL.md", "ios/swift-review/notes.md"]
                ),
                (None, None, vec![".skill-sources.json"]),
            ]
        );
        assert!(dto.groups[0].skill_id.is_some());
        assert_eq!(dto.groups[2].skill_id, None);

        run(&mine, &["checkout", "-q", "--detach"]);
        let detached = preview(&store, "my-skills").unwrap();
        assert_eq!(detached.block, Some(CommitBlock::Detached));
        assert!(detached.groups.is_empty());

        let err = preview(&store, "nowhere").unwrap_err();
        assert!(err.message.contains("not a repository"), "{err}");
        central_repo::set_test_base_dir_override(None);
    }
}

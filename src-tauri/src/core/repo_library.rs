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

use super::audit_log::AuditDraft;
use super::central_repo;
use super::content_hash;
use super::error::AppError;
use super::removals;
use super::repo_lock::RepoLock;
use super::skill_metadata;
use super::skill_store::{SkillRecord, SkillStore};
use super::sync_engine;
use super::sync_metadata;
use super::trash_bin;

/// Source type of a skill that lives inside a clone in the library.
pub const SOURCE_TYPE_REPO: &str = "repo";

/// `skills.status` of a Git project skill whose folder is not on disk while
/// its clone is: the checked-out branch does not have it (or it was renamed
/// or moved inside the clone). The record, its presets and tags are kept; the
/// status returns to `ok` when the folder does.
pub const STATUS_MISSING: &str = "missing";
/// `skills.status` of a Git project skill whose whole clone is gone from the
/// library (deleted, renamed, moved, or on a drive that is not attached). Kept
/// like [`STATUS_MISSING`], but the user has to relink or forget the clone.
pub const STATUS_REPO_MISSING: &str = "repo_missing";
const STATUS_OK: &str = "ok";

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
    /// The first commit on HEAD's first-parent line: the repository's
    /// identity, the same in every clone of it and after a move or rename.
    /// `None` before the first commit or when the repository cannot be read.
    pub root_commit: Option<String>,
    /// Skill folders outside the standard folders of a clone that has skills
    /// in them (see [`STANDARD_SKILL_DIRS`]), relative to `root`: not
    /// recorded, listed so that leaving them out is never silent.
    pub skipped: Vec<String>,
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
    /// Git project skills whose folder went missing (clone still there) /
    /// whose clone went missing / that came back. Status lives in the database
    /// only, so these need no metadata write.
    pub missing: usize,
    pub repo_missing: usize,
    pub restored: usize,
    /// Records dropped because no branch or tag of their clone has the skill
    /// any more.
    pub cleared: usize,
}

impl RepoSyncReport {
    /// Whether a record changed in a way the sync metadata must reflect.
    fn records_changed(&self) -> bool {
        self.added + self.converted + self.updated + self.cleared > 0
    }

    pub fn changed(&self) -> bool {
        self.records_changed() || self.missing + self.repo_missing + self.restored > 0
    }
}

/// Where a repository keeps the skills it publishes, relative to its root:
/// the locations the Vercel skills CLI searches (vercel-labs/skills
/// `docs/creating-skills.md`, 2026-11-10). The project skill folders of the
/// built-in agents are added to these in [`standard_skill_dirs`].
const STANDARD_SKILL_DIRS: &[&str] = &[
    "skills",
    "skills/.curated",
    "skills/.experimental",
    "skills/.system",
    ".aider-desk/skills",
    ".agents/skills",
    "data/skills",
    ".autohand/skills",
    ".augment/skills",
    ".bob/skills",
    ".claude/skills",
    ".codeartsdoer/skills",
    ".codebuddy/skills",
    ".codemaker/skills",
    ".codestudio/skills",
    ".commandcode/skills",
    ".continue/skills",
    ".cortex/skills",
    ".crush/skills",
    ".devin/skills",
    "agent/skills",
    ".forge/skills",
    ".goose/skills",
    ".grok/skills",
    ".hermes/skills",
    ".inferencesh/skills",
    ".jazz/skills",
    ".junie/skills",
    ".iflow/skills",
    ".kimchi/skills",
    ".kiro/skills",
    ".kode/skills",
    ".lingma/skills",
    ".mcpjam/skills",
    ".minimax/skills",
    ".vibe/skills",
    ".moxby/skills",
    ".mux/skills",
    ".openhands/skills",
    ".ona/skills",
    ".posit/assistant/skills",
    ".qoder/skills",
    ".qwen/skills",
    ".reasonix/skills",
    ".rovodev/skills",
    ".roo/skills",
    ".tabnine/agent/skills",
    ".terramind/skills",
    ".tinycloud/skills",
    ".trae/skills",
    ".windsurf/skills",
    ".zcode/skills",
    ".zencoder/skills",
    ".neovate/skills",
    ".pochi/skills",
    ".adal/skills",
];

/// How many levels below a standard folder a skill can be:
/// `<name>`, `<category>/<name>` and `<category>/<category>/<name>`.
const STANDARD_DEPTH: usize = 3;

fn standard_skill_dirs() -> Vec<String> {
    let mut dirs: Vec<String> = STANDARD_SKILL_DIRS.iter().map(|d| d.to_string()).collect();
    for adapter in super::tool_adapters::default_tool_adapters() {
        let dir = adapter
            .project_relative_skills_dir()
            .trim_matches('/')
            .to_string();
        if !dir.is_empty() && !dir.split('/').any(|part| part == "..") && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// The folders a Git project skill sits in inside its clone, for grouping
/// the library: the parent of `subpath` (the skill's path in the clone), less
/// a standard folder it starts with, so `skills/ios/review` is in `ios`.
/// Empty for a skill directly in the clone's root or in a standard folder,
/// and for a clone that is itself the skill.
pub fn skill_folder(subpath: &str) -> String {
    let parts: Vec<&str> = subpath.split('/').filter(|part| !part.is_empty()).collect();
    let Some((_, parents)) = parts.split_last() else {
        return String::new();
    };
    // The longest one: `skills/.curated` rather than `skills`.
    let standard = standard_skill_dirs()
        .iter()
        .map(|dir| dir.split('/').collect::<Vec<_>>())
        .filter(|dir| parents.starts_with(dir))
        .map(|dir| dir.len())
        .max()
        .unwrap_or(0);
    parents[standard..].join("/")
}

/// The skill folders in the standard folders of the clone at `root`. A
/// standard folder that is a link counts once, by where it points, and only
/// when that is inside the clone. A link into part of another standard
/// folder can list a skill twice; [`scan_library`] keeps it once.
pub(crate) fn skills_in_standard_dirs(root: &Path) -> Vec<PathBuf> {
    let Ok(real_root) = root.canonicalize() else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    let mut found = Vec::new();
    for rel in standard_skill_dirs() {
        let Ok(real) = root.join(&rel).canonicalize() else {
            continue;
        };
        let Ok(inside) = real.strip_prefix(&real_root) else {
            continue;
        };
        if !real.is_dir() || !seen.insert(real.clone()) {
            continue;
        }
        // Walk the folder by its path in the clone, so the skills keep paths
        // under the library root like every other library path.
        let dir = root.join(inside);
        let mut walk = WalkDir::new(&dir)
            .min_depth(1)
            .max_depth(STANDARD_DEPTH)
            .into_iter()
            .filter_entry(|entry| !is_hidden(entry.file_name()) && !is_repo_root(entry.path()));
        while let Some(entry) = walk.next() {
            let Ok(entry) = entry else {
                continue;
            };
            if entry.file_type().is_dir() && skill_metadata::is_valid_skill_dir(entry.path()) {
                walk.skip_current_dir();
                found.push(entry.path().to_path_buf());
            }
        }
    }
    found
}

/// Why [`scan_library`] would not find a new skill folder put in `folder` of
/// the clone at `root`, or would leave the clone's other skills out once it
/// is there.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum FolderProblem {
    /// Not a plain relative path: an empty part, `.`, `..` or a backslash.
    Invalid,
    /// The clone keeps its skills in the standard folders `dirs`, and
    /// `folder` is in none of them.
    OutsideStandard { dirs: Vec<String> },
    /// `folder` is in the standard folder `dir` while the clone's skills are
    /// elsewhere: the scan would look only there from then on.
    WouldHideOthers { dir: String },
    /// A hidden folder, which the scan does not walk.
    Hidden,
    /// Deeper than the scan looks.
    TooDeep,
    /// Inside a skill or another repository.
    InsideSkill { path: String },
}

/// See [`FolderProblem`]. `folder` is relative to `root`, `/`-separated, `""`
/// for the clone itself; `has_skills` says whether the clone holds skills.
pub fn folder_problem(
    library_root: &Path,
    root: &Path,
    folder: &str,
    has_skills: bool,
) -> Option<FolderProblem> {
    let parts: Vec<&str> = if folder.is_empty() {
        Vec::new()
    } else {
        folder.split('/').collect()
    };
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == ".." || p.contains(['\\', '\0']))
    {
        return Some(FolderProblem::Invalid);
    }
    let hidden = |parts: &[&str]| parts.iter().any(|p| p.starts_with('.'));
    let standard = skills_in_standard_dirs(root);
    // The longest standard folder `folder` is in: `skills/.curated` over
    // `skills`.
    let in_standard = standard_skill_dirs()
        .into_iter()
        .filter(|dir| {
            let d: Vec<&str> = dir.split('/').collect();
            parts.len() >= d.len() && parts[..d.len()] == d[..]
        })
        .max_by_key(|dir| dir.split('/').count());
    match in_standard {
        None if !standard.is_empty() => {
            let dirs = standard_skill_dirs()
                .into_iter()
                .filter(|dir| standard.iter().any(|s| s.starts_with(root.join(dir))))
                .collect();
            return Some(FolderProblem::OutsideStandard { dirs });
        }
        None => {
            if hidden(&parts) {
                return Some(FolderProblem::Hidden);
            }
            let depth = rel_string(root, library_root)
                .map(|rel| rel.split('/').count())
                .unwrap_or(0);
            if depth + parts.len() + 1 > MAX_DEPTH {
                return Some(FolderProblem::TooDeep);
            }
        }
        Some(dir) => {
            if standard.is_empty() && has_skills {
                return Some(FolderProblem::WouldHideOthers { dir });
            }
            let below = &parts[dir.split('/').count()..];
            if hidden(below) {
                return Some(FolderProblem::Hidden);
            }
            if below.len() + 1 > STANDARD_DEPTH {
                return Some(FolderProblem::TooDeep);
            }
        }
    }
    for i in 1..=parts.len() {
        let dir = parts[..i]
            .iter()
            .fold(root.to_path_buf(), |path, part| path.join(part));
        if skill_metadata::is_valid_skill_dir(&dir) || is_repo_root(&dir) {
            return Some(FolderProblem::InsideSkill {
                path: parts[..i].join("/"),
            });
        }
    }
    None
}

/// Hidden entries are never walked: `.git`, the app's `.skills-manager`, the
/// `.<name>.staged-*` / `.<name>.backup-*` folders of an in-flight swap, and a
/// repository's own tool folders such as `.claude/skills`, which configure
/// work on that repository rather than hold library skills, unless it is one
/// of the standard folders of [`skills_in_standard_dirs`].
fn is_hidden(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

/// `.git` is a directory in a normal clone and a file in a worktree or a
/// submodule; both mark a repository root.
pub fn is_repo_root(dir: &Path) -> bool {
    dir.join(".git").symlink_metadata().is_ok()
}

pub(crate) fn rel_string(path: &Path, base: &Path) -> Option<String> {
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

/// The status of a Git project skill whose folder `dir` is not on disk:
/// [`STATUS_MISSING`] while a clone still encloses it, [`STATUS_REPO_MISSING`]
/// once none does.
pub fn absent_status(dir: &Path) -> &'static str {
    if enclosing_repo_root(dir, &central_repo::skills_dir()).is_some() {
        STATUS_MISSING
    } else {
        STATUS_REPO_MISSING
    }
}

/// The `sync_mode` setting as it applies to the library skill at
/// `central_path`. A Git project skill is always deployed as a link, whatever
/// the setting, so an edit made through a deployment lands in its clone; a
/// copy would keep it away from git. Agent-specific rules applied after this
/// (Antigravity) still decide where a link cannot work.
pub fn sync_setting_for<'a>(central_path: &Path, configured: Option<&'a str>) -> Option<&'a str> {
    if is_inside_repo(central_path) {
        Some("symlink")
    } else {
        configured
    }
}

/// What [`link_repo_copies`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CopyConversion {
    pub converted: usize,
    /// Copies left as they are because they hold content the clone does not
    /// (edited in place), or could not be swapped.
    pub kept: Vec<String>,
}

/// Replace the real folder `copy` with a link to `central`. The copy is set
/// aside first and put back if the link cannot be made.
fn swap_copy_for_link(copy: &Path, central: &Path) -> bool {
    let Some(name) = copy.file_name() else {
        return false;
    };
    let aside = copy.with_file_name(format!(
        ".{}.backup-{}",
        name.to_string_lossy(),
        uuid::Uuid::new_v4()
    ));
    if let Err(err) = std::fs::rename(copy, &aside) {
        log::warn!("copy to link: cannot set {} aside: {err}", copy.display());
        return false;
    }
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(central, copy);
    #[cfg(not(unix))]
    let linked: std::io::Result<()> = Err(std::io::Error::other("links are made on unix only"));
    if let Err(err) = linked {
        log::warn!("copy to link: cannot link {}: {err}", copy.display());
        if let Err(err) = std::fs::rename(&aside, copy) {
            log::error!(
                "copy to link: the copy of {} is left at {}: {err}",
                copy.display(),
                aside.display()
            );
        }
        return false;
    }
    if let Err(err) = std::fs::remove_dir_all(&aside) {
        log::warn!("copy to link: cannot remove {}: {err}", aside.display());
    }
    true
}

/// Turn the copies of Git project skills that the app deployed to agents
/// (recorded in `copy` mode, from before such skills were always linked)
/// into links, so an edit made there reaches the clone. Only a copy holding
/// exactly the clone's content is replaced; one with anything of its own is
/// kept and reported, never overwritten. Project folders are left alone:
/// their deployments are not recorded.
pub fn link_repo_copies(store: &SkillStore) -> Result<CopyConversion> {
    let _lock = RepoLock::acquire_foreground("link Git project skill copies")?;
    let mut out = CopyConversion::default();
    for skill in store.get_all_skills()? {
        let central = PathBuf::from(&skill.central_path);
        if skill.source_type != SOURCE_TYPE_REPO || !central.is_dir() {
            continue;
        }
        for mut target in store.get_targets_for_skill(&skill.id)? {
            if target.mode != "copy" || target.status != "ok" {
                continue;
            }
            let copy = PathBuf::from(&target.target_path);
            if !std::fs::symlink_metadata(&copy).is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            let same_content = matches!(
                (content_hash::hash_directory(&copy), content_hash::hash_directory(&central)),
                (Ok(a), Ok(b)) if a == b
            ) && removals::removed_paths(&copy, &central)
                .is_ok_and(|extra| extra.is_empty());
            if !same_content || !swap_copy_for_link(&copy, &central) {
                out.kept.push(target.target_path.clone());
                continue;
            }
            target.mode = "symlink".to_string();
            target.source_hash = skill.content_hash.clone();
            target.synced_at = Some(chrono::Utc::now().timestamp_millis());
            store.insert_target(&target)?;
            out.converted += 1;
        }
    }
    Ok(out)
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

/// "Update the library from this copy" (a project's or an agent's) on a
/// skill that lives in a clone. Changes to a Git project skill are made in
/// the clone and committed there; a copy is never written over it. A source
/// that already resolves to the clone's folder (a link deployment) is the
/// same files, so it is allowed and the import changes nothing.
pub fn ensure_import_into_repo_allowed(
    source: &Path,
    central_path: &Path,
    name: &str,
) -> Result<(), AppError> {
    if !is_inside_repo(central_path) {
        return Ok(());
    }
    let same = matches!(
        (source.canonicalize(), central_path.canonicalize()),
        (Ok(a), Ok(b)) if a == b
    );
    if same {
        return Ok(());
    }
    Err(import_into_repo_refusal(name, central_path))
}

/// The refusal for an update-center import whose library skill is in a clone.
pub fn import_into_repo_refusal(name: &str, central_path: &Path) -> AppError {
    AppError::invalid_input(format!(
        "Not updating \"{name}\" in the library: it is a Git project skill in {}. \
         Make the change in that folder and commit it there; deploy the skill as a link \
         to edit it in place from a project.",
        central_path.display()
    ))
}

/// The clones in the library, relative to it. Empty when there are none.
pub fn nested_clones(library_root: &Path) -> Vec<String> {
    scan_library(library_root)
        .repos
        .into_iter()
        .map(|repo| repo.rel_path)
        .collect()
}

/// The backup feature versions the whole library as one repository. With
/// clones inside, it would record each as a bare gitlink (their files are
/// not backed up), and a restore or reclone rewrites the working tree under
/// them. Every backup operation that writes is refused while a clone is
/// there; reading the status stays possible.
pub fn ensure_no_nested_clones(library_root: &Path) -> Result<()> {
    let clones = nested_clones(library_root);
    if clones.is_empty() {
        return Ok(());
    }
    anyhow::bail!(
        "Backup is turned off while the library holds git repositories ({}). They are \
         versioned on their own; backing the library up as one repository would not include \
         their files, and restoring it could overwrite them.",
        clones.join(", ")
    )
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

/// See [`RepoInfo::root_commit`].
fn root_commit(repo: &git2::Repository) -> Option<String> {
    let mut walk = repo.revwalk().ok()?;
    walk.push_head().ok()?;
    walk.simplify_first_parent().ok()?;
    let mut last = None;
    for oid in walk {
        last = Some(oid.ok()?);
    }
    last.map(|oid| oid.to_string())
}

fn read_repo_info(root: &Path, library_root: &Path) -> RepoInfo {
    let rel_path = rel_string(root, library_root).unwrap_or_default();
    let Ok(repo) = git2::Repository::open(root) else {
        return RepoInfo {
            root: root.to_path_buf(),
            rel_path,
            origin_url: None,
            branch: None,
            root_commit: None,
            skipped: Vec::new(),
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
        root_commit: root_commit(&repo),
        skipped: Vec::new(),
    }
}

/// Find every clone below `library_root` and the skill directories inside
/// them. Read-only. A skill directory's own subfolders are its content, so a
/// nested `SKILL.md` never becomes a second skill. Folders outside any clone
/// are not reported.
///
/// A clone with skills in its standard folders (`skills/`, `.agents/skills`
/// and the like) has only those: the rest, such as drafts and examples, is
/// listed in [`RepoInfo::skipped`]. Any other clone has every skill folder
/// found walking it, hidden folders aside.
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
    for index in 0..scan.repos.len() {
        let root = scan.repos[index].root.clone();
        if skill_metadata::is_valid_skill_dir(&root) {
            continue;
        }
        let standard = skills_in_standard_dirs(&root);
        if standard.is_empty() {
            continue;
        }
        let mut skipped = Vec::new();
        scan.skills.retain(|skill| {
            if skill.repo != index || standard.contains(&skill.dir) {
                return true;
            }
            skipped.extend(skill.subpath.clone());
            false
        });
        for dir in standard {
            if !scan.skills.iter().any(|skill| skill.dir == dir) {
                scan.skills.push(RepoSkillDir {
                    subpath: rel_string(&dir, &root),
                    dir,
                    repo: index,
                });
            }
        }
        skipped.sort();
        scan.repos[index].skipped = skipped;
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
    let mut scan = scan_library(&library_root);
    let mut report = RepoSyncReport {
        repos: scan.repos.len(),
        ..Default::default()
    };
    let now = chrono::Utc::now().timestamp_millis();

    for found in &scan.skills {
        let repo = &scan.repos[found.repo];
        let central_path = found.dir.to_string_lossy().to_string();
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

    // Folders that went away or came back while the app was running; the
    // reindex at launch does the same from the metadata. One that no branch
    // or tag of its clone holds any more was deleted for good: its record
    // goes. A clone that is gone altogether is never cleared here.
    for mut record in store.get_all_skills()? {
        if record.source_type != SOURCE_TYPE_REPO {
            continue;
        }
        let dir = Path::new(&record.central_path);
        let status = if dir.is_dir() {
            STATUS_OK
        } else {
            absent_status(dir)
        };
        if status == STATUS_MISSING {
            if let Some(root) = enclosing_repo_root(dir, &library_root) {
                let subpath = rel_string(dir, &root);
                match skill_on_any_ref(&root, subpath.as_deref()) {
                    Ok(true) => {}
                    Ok(false) => {
                        let why = format!(
                            "no branch or tag of {} has it any more; record cleared",
                            root.display()
                        );
                        clear_skill_record_unlocked(store, &record, why)?;
                        report.cleared += 1;
                        continue;
                    }
                    Err(err) => log::warn!(
                        "repo scan: cannot read the branches of {}: {err}; keeping {}",
                        root.display(),
                        record.central_path
                    ),
                }
            }
        }
        if record.status == status {
            continue;
        }
        record.status = status.to_string();
        store.upsert_skill(&record)?;
        match status {
            STATUS_OK => report.restored += 1,
            STATUS_MISSING => report.missing += 1,
            _ => report.repo_missing += 1,
        }
    }

    // A skipped folder that already has a record keeps it, shown as before:
    // only folders the app never recorded are listed as left out.
    for repo in &mut scan.repos {
        let root = repo.root.clone();
        let mut kept = Vec::new();
        for subpath in std::mem::take(&mut repo.skipped) {
            let dir = root.join(&subpath);
            let recorded = store
                .get_skill_by_central_path(&dir.to_string_lossy())?
                .is_some();
            if !recorded {
                kept.push(subpath);
            }
        }
        repo.skipped = kept;
    }
    remember_repos(&scan.repos)?;

    if report.records_changed() {
        sync_metadata::write_all_from_db_unlocked(store)?;
    }
    Ok(report)
}

/// A name in a clone whose commit holds a skill.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SkillRef {
    /// `head` (a detached HEAD), `branch`, `remote` or `tag`.
    pub kind: &'static str,
    /// Short name: `dev`, `origin/feature`, `v1.0`; empty for `head`.
    pub name: String,
}

/// The names in the clone at `root` whose commit holds the skill at `subpath`
/// (`None`: the clone's root): a detached HEAD, local branches,
/// remote-tracking branches and tags. A stash does not count. With
/// `first_only`, stops at the first. An error means the answer is unknown.
fn refs_holding_skill(
    root: &Path,
    subpath: Option<&str>,
    first_only: bool,
) -> Result<Vec<SkillRef>, git2::Error> {
    let repo = git2::Repository::open(root)?;
    let markers: Vec<PathBuf> = ["SKILL.md", "skill.md"]
        .iter()
        .map(|marker| match subpath {
            Some(sub) => Path::new(sub).join(marker),
            None => PathBuf::from(marker),
        })
        .collect();
    let holds = |commit: git2::Commit| -> Result<bool, git2::Error> {
        let tree = commit.tree()?;
        for marker in &markers {
            match tree.get_path(marker) {
                Ok(_) => return Ok(true),
                Err(err) if err.code() == git2::ErrorCode::NotFound => {}
                Err(err) => return Err(err),
            }
        }
        Ok(false)
    };
    let mut found = Vec::new();

    // HEAD may be detached on a commit no name points to. On a branch, the
    // branch itself is listed below.
    match repo.head() {
        Ok(head) => {
            if holds(head.peel_to_commit()?)? {
                if first_only {
                    return Ok(vec![SkillRef {
                        kind: "head",
                        name: String::new(),
                    }]);
                }
                if repo.head_detached()? {
                    found.push(SkillRef {
                        kind: "head",
                        name: String::new(),
                    });
                }
            }
        }
        Err(err) if err.code() == git2::ErrorCode::UnbornBranch => {}
        Err(err) => return Err(err),
    }
    let mut seen = std::collections::HashSet::new();
    for reference in repo.references()? {
        let reference = reference?;
        let Some(name) = reference.name() else {
            continue;
        };
        seen.insert(name.to_string());
        // `origin/HEAD` names a branch that is listed on its own.
        if reference.kind() == Some(git2::ReferenceType::Symbolic) {
            continue;
        }
        let kind = [
            ("refs/heads/", "branch"),
            ("refs/remotes/", "remote"),
            ("refs/tags/", "tag"),
        ]
        .iter()
        .find_map(|(prefix, kind)| {
            name.strip_prefix(prefix)
                .map(|short| (*kind, short.to_string()))
        });
        let Some((kind, short)) = kind else {
            continue;
        };
        let commit = match reference.peel_to_commit() {
            Ok(commit) => commit,
            // A tag on a tree or a blob names no commit.
            Err(err) if err.code() == git2::ErrorCode::Peel => continue,
            Err(err) => return Err(err),
        };
        if holds(commit)? {
            found.push(SkillRef { kind, name: short });
            if first_only {
                return Ok(found);
            }
        }
    }
    if !found.is_empty() {
        return Ok(found);
    }
    // libgit2 skips a loose ref it cannot parse instead of failing, so a
    // damaged branch would read as a deleted one. Every ref file must have
    // come back, or the answer is unknown. (A worktree keeps most refs in
    // the main repository's directory, which this check does not reach.)
    let refs_dir = repo.path().join("refs");
    for entry in WalkDir::new(&refs_dir)
        .into_iter()
        .filter_map(|entry| entry.ok())
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let Some(rel) = rel_string(entry.path(), &refs_dir) else {
            continue;
        };
        let name = format!("refs/{rel}");
        if !seen.contains(&name) {
            return Err(git2::Error::from_str(&format!(
                "cannot read the ref {name}"
            )));
        }
    }
    Ok(found)
}

/// Whether any name in the clone still holds the skill; see
/// [`refs_holding_skill`].
fn skill_on_any_ref(root: &Path, subpath: Option<&str>) -> Result<bool, git2::Error> {
    Ok(!refs_holding_skill(root, subpath, true)?.is_empty())
}

/// A Git project skill hidden because the checked-out branch does not have
/// it, with the names that do.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct HiddenRepoSkill {
    pub id: String,
    pub name: String,
    /// The clone, relative to the skills directory.
    pub repo: String,
    /// The skill's folder, relative to the clone.
    pub path: String,
    pub refs: Vec<SkillRef>,
    /// Why the names could not be read, when they could not.
    pub error: Option<String>,
}

/// Every Git project skill whose folder is off the checked-out branch of a
/// clone that is still in the library. Read-only.
pub fn list_hidden(store: &SkillStore) -> Result<Vec<HiddenRepoSkill>> {
    let library = central_repo::skills_dir();
    let mut out = Vec::new();
    for record in store.get_all_skills()? {
        if record.source_type != SOURCE_TYPE_REPO || record.status != STATUS_MISSING {
            continue;
        }
        let dir = Path::new(&record.central_path);
        let Some(root) = enclosing_repo_root(dir, &library) else {
            continue;
        };
        let path = rel_string(dir, &root).unwrap_or_default();
        let (refs, error) = match refs_holding_skill(&root, Some(&path), false) {
            Ok(refs) => (refs, None),
            Err(err) => (Vec::new(), Some(err.message().to_string())),
        };
        out.push(HiddenRepoSkill {
            id: record.id,
            name: record.name,
            repo: rel_string(&root, &library).unwrap_or_default(),
            path,
            refs,
            error,
        });
    }
    out.sort_by(|a, b| (&a.repo, &a.path).cmp(&(&b.repo, &b.path)));
    Ok(out)
}

/// Where a skill can be deployed as a link: its recorded agent targets and
/// the folder of its deploy name in every registered project.
pub(crate) fn deployment_link_paths(
    store: &SkillStore,
    record: &SkillRecord,
) -> Result<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = store
        .get_targets_for_skill(&record.id)?
        .into_iter()
        .map(|target| PathBuf::from(target.target_path))
        .collect();
    let deploy_name = sync_engine::target_dir_name(Path::new(&record.central_path), &record.name);
    for root in crate::commands::projects::all_project_skill_roots(store)? {
        paths.push(root.join(&deploy_name));
    }
    Ok(paths)
}

fn is_link_to(link: &Path, target: &Path) -> bool {
    std::fs::symlink_metadata(link).is_ok_and(|meta| meta.file_type().is_symlink())
        && std::fs::read_link(link).ok().as_deref() == Some(target)
}

/// Remove `link` if it is a symbolic link to `central`, a library skill folder
/// that no longer exists: a deployment of that skill, which can only dangle.
/// Anything else at `link`, a link elsewhere or a real folder, is left alone.
fn remove_dangling_link_to(link: &Path, central: &Path) -> bool {
    if central.exists() || !is_link_to(link, central) {
        return false;
    }
    match std::fs::remove_file(link) {
        Ok(()) => true,
        Err(err) => {
            log::warn!(
                "repo scan: cannot remove the link {}: {err}",
                link.display()
            );
            false
        }
    }
}

/// Point `link`, a symbolic link to `from`, at `to` instead, in one rename so
/// the link is never absent. Anything else at `link` is left alone.
pub(crate) fn repoint_link(link: &Path, from: &Path, to: &Path) -> bool {
    if !is_link_to(link, from) {
        return false;
    }
    let Some(name) = link.file_name() else {
        return false;
    };
    let staged = link.with_file_name(format!(
        ".{}.relink-{}",
        name.to_string_lossy(),
        uuid::Uuid::new_v4()
    ));
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(to, &staged);
    #[cfg(not(unix))]
    let made: std::io::Result<()> = Err(std::io::Error::other("links are relinked on unix only"));
    let done = made.and_then(|()| std::fs::rename(&staged, link));
    if let Err(err) = done {
        let _ = std::fs::remove_file(&staged);
        log::warn!(
            "relink: cannot point {} at {}: {err}",
            link.display(),
            to.display()
        );
        return false;
    }
    true
}

/// Drop a Git project skill's record, with its presets and tags (cascaded),
/// and remove the links that deployed it to agents and projects, now dangling.
/// Copies, real folders and links elsewhere are kept. The caller holds the
/// repo lock and writes the metadata.
pub(crate) fn clear_skill_record_unlocked(
    store: &SkillStore,
    record: &SkillRecord,
    why: String,
) -> Result<()> {
    let central = Path::new(&record.central_path);
    for link in deployment_link_paths(store, record)? {
        remove_dangling_link_to(&link, central);
    }
    store.delete_skill(&record.id)?;
    store.log_audit(
        AuditDraft::new("remove")
            .skill(record.id.clone(), record.name.clone())
            .detail(why)
            .ok(),
    );
    Ok(())
}

/// The record of a Git project skill whose folder is missing, rebuilt from its
/// metadata during the reindex, with the [`absent_status`] of its folder.
/// `previous` is its database row, when there is one, so name, description
/// and hash stay as they were last seen.
pub fn missing_record(
    meta: &sync_metadata::SkillMetaFile,
    dir: &Path,
    previous: Option<&SkillRecord>,
    now: i64,
) -> SkillRecord {
    let fallback_name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown-skill".to_string());
    SkillRecord {
        id: meta.skill_id.clone(),
        name: previous.map(|p| p.name.clone()).unwrap_or(fallback_name),
        description: previous.and_then(|p| p.description.clone()),
        source_type: SOURCE_TYPE_REPO.to_string(),
        source_ref: meta.source.ref_.clone(),
        source_ref_resolved: None,
        source_subpath: meta.source.subpath.clone(),
        source_branch: meta.source.branch.clone(),
        source_revision: None,
        remote_revision: None,
        central_path: dir.to_string_lossy().to_string(),
        content_hash: previous.and_then(|p| p.content_hash.clone()),
        enabled: meta.enabled,
        created_at: previous.map(|p| p.created_at).unwrap_or(now),
        updated_at: previous.map(|p| p.updated_at).unwrap_or(now),
        status: absent_status(dir).to_string(),
        update_status: "local_only".to_string(),
        last_checked_at: previous.and_then(|p| p.last_checked_at),
        last_check_error: None,
    }
}

// ── Known clones ──
//
// The scan only sees clones that are on disk. To show one that disappeared
// (moved, renamed, deleted) as missing rather than silently dropping it, the
// clones seen so far are remembered in the sync metadata directory.

const KNOWN_REPOS_FILE: &str = "repos.json";
const KNOWN_REPOS_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct KnownRepo {
    rel_path: String,
    origin_url: Option<String>,
    branch: Option<String>,
    /// See [`RepoInfo::root_commit`]; checks that a relinked folder is the
    /// same repository. Absent (read as `None`) in files written before it
    /// was recorded.
    root_commit: Option<String>,
    /// See [`RepoInfo::skipped`], as of the last scan.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skipped: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct KnownReposFile {
    schema_version: u32,
    repos: Vec<KnownRepo>,
}

fn known_repos_path() -> PathBuf {
    sync_metadata::metadata_dir().join(KNOWN_REPOS_FILE)
}

fn read_known_repos() -> KnownReposFile {
    let path = known_repos_path();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return KnownReposFile::default();
    };
    // Unreadable costs only the "missing" entries until the next scan.
    serde_json::from_str(&raw).unwrap_or_else(|err| {
        log::warn!("repo scan: ignoring corrupt {}: {err}", path.display());
        KnownReposFile::default()
    })
}

fn write_known_repos(file: &KnownReposFile) -> Result<()> {
    std::fs::create_dir_all(sync_metadata::metadata_dir())?;
    sync_metadata::atomic_write_json(&known_repos_path(), file)
}

/// Add or refresh the clones the scan found; keep the ones it did not, which
/// [`list_repos`] reports as missing. Writes only on a change.
fn remember_repos(found: &[RepoInfo]) -> Result<()> {
    let current = read_known_repos();
    let mut repos = current.repos.clone();
    for info in found {
        let entry = KnownRepo {
            rel_path: info.rel_path.clone(),
            origin_url: info.origin_url.clone(),
            branch: info.branch.clone(),
            root_commit: info.root_commit.clone(),
            skipped: info.skipped.clone(),
        };
        let key = sync_metadata::path_key(&info.rel_path);
        match repos
            .iter_mut()
            .find(|r| sync_metadata::path_key(&r.rel_path) == key)
        {
            Some(known) => *known = entry,
            None => repos.push(entry),
        }
    }
    repos.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    let next = KnownReposFile {
        schema_version: KNOWN_REPOS_SCHEMA_VERSION,
        repos,
    };
    if next == current {
        return Ok(());
    }
    write_known_repos(&next)
}

/// A clone in the library, as last seen.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LibraryRepo {
    /// Relative to the skills directory.
    pub rel_path: String,
    /// Absolute: the skills of this clone are the ones whose folder is in it.
    pub root: String,
    pub origin_url: Option<String>,
    pub branch: Option<String>,
    /// Not on disk (any more): moved, renamed or deleted.
    pub missing: bool,
    /// For a missing clone: the clones on disk that are the same repository
    /// (see [`same_repository`]), where it can be relinked.
    pub relink_candidates: Vec<String>,
    /// Skill folders left out of the library, relative to the clone: see
    /// [`RepoInfo::skipped`]. Folders with a record are not listed.
    pub skipped: Vec<String>,
}

/// Whether two clones are the same repository: by first commit when both
/// have one, else by remote when both have one, else unknown.
fn same_repository(a: &KnownRepo, b: &KnownRepo) -> Option<bool> {
    match (&a.root_commit, &b.root_commit) {
        (Some(x), Some(y)) => Some(x == y),
        _ => match (&a.origin_url, &b.origin_url) {
            (Some(x), Some(y)) => Some(x == y),
            _ => None,
        },
    }
}

/// Every clone seen in the library, on disk or not. Read-only: call after a
/// scan for current branch and remote.
pub fn list_repos() -> Vec<LibraryRepo> {
    let root = central_repo::skills_dir();
    let known = read_known_repos().repos;
    let present: Vec<&KnownRepo> = known
        .iter()
        .filter(|r| is_repo_root(&root.join(&r.rel_path)))
        .collect();
    known
        .iter()
        .map(|r| {
            let missing = !present.iter().any(|p| p.rel_path == r.rel_path);
            let relink_candidates = if missing {
                present
                    .iter()
                    .filter(|p| same_repository(r, p) == Some(true))
                    .map(|p| p.rel_path.clone())
                    .collect()
            } else {
                Vec::new()
            };
            LibraryRepo {
                rel_path: r.rel_path.clone(),
                root: root.join(&r.rel_path).to_string_lossy().to_string(),
                origin_url: r.origin_url.clone(),
                branch: r.branch.clone(),
                missing,
                relink_candidates,
                skipped: r.skipped.clone(),
            }
        })
        .collect()
}

/// The setting that lists the user's own accounts, separated by commas or
/// spaces: a clone whose remote belongs to none of them is someone else's.
pub const MY_GIT_ACCOUNTS_KEY: &str = "my_git_accounts";

/// The user's own accounts (and organizations), lowercase, from
/// [`MY_GIT_ACCOUNTS_KEY`]. Empty when not set.
pub fn my_accounts(store: &SkillStore) -> Vec<String> {
    let raw = store
        .get_setting(MY_GIT_ACCOUNTS_KEY)
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut accounts: Vec<String> = Vec::new();
    for account in raw.split(|c: char| c == ',' || c.is_whitespace()) {
        let account = account.trim().trim_start_matches('@').to_lowercase();
        if !account.is_empty() && !accounts.contains(&account) {
            accounts.push(account);
        }
    }
    accounts
}

/// The account or organization a remote URL belongs to, lowercase: the first
/// part of its path, as in `git@github.com:owner/repo.git`,
/// `ssh://git@host:22/owner/repo` or `https://user:token@host/owner/repo`.
/// `None` for a local path or `file://` URL.
pub fn remote_owner(url: &str) -> Option<String> {
    let url = url.trim();
    let path = if let Some((scheme, rest)) = url.split_once("://") {
        if scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        let (_authority, path) = rest.split_once('/')?;
        path
    } else {
        // scp-like `[user@]host:path`; a local path has no colon before its
        // first slash.
        let (host, path) = url.split_once(':')?;
        if host.is_empty() || host.contains('/') {
            return None;
        }
        path
    };
    path.split('/')
        .map(|part| part.trim_start_matches('~'))
        .find(|part| !part.is_empty())
        .map(str::to_lowercase)
}

/// Whether a clone with remote `origin_url` is someone else's repository for
/// a user whose own accounts are `accounts`. Without accounts set, without a
/// remote, or with a remote that names no account, it is the user's.
pub fn is_others(origin_url: Option<&str>, accounts: &[String]) -> bool {
    if accounts.is_empty() {
        return false;
    }
    origin_url
        .and_then(remote_owner)
        .is_some_and(|owner| !accounts.contains(&owner))
}

/// [`is_others`] for the clone at `rel_path`, by its remote as last scanned.
pub fn is_others_repo(store: &SkillStore, rel_path: &str) -> bool {
    let key = sync_metadata::path_key(rel_path);
    let origin = read_known_repos()
        .repos
        .into_iter()
        .find(|r| sync_metadata::path_key(&r.rel_path) == key)
        .and_then(|r| r.origin_url);
    is_others(origin.as_deref(), &my_accounts(store))
}

/// A known clone that is no longer on disk, by its relative path.
fn known_missing_repo(rel_path: &str) -> Result<KnownRepo, AppError> {
    let key = sync_metadata::path_key(rel_path);
    let known = read_known_repos()
        .repos
        .into_iter()
        .find(|r| sync_metadata::path_key(&r.rel_path) == key)
        .ok_or_else(|| AppError::not_found(format!("'{rel_path}' is not a known repository")))?;
    if is_repo_root(&central_repo::skills_dir().join(&known.rel_path)) {
        return Err(AppError::invalid_input(format!(
            "'{}' is still in the library",
            known.rel_path
        )));
    }
    Ok(known)
}

/// The Git project skill records inside the clone at `repo_root`, on disk or not.
fn records_under(store: &SkillStore, repo_root: &Path) -> Result<Vec<SkillRecord>> {
    Ok(store
        .get_all_skills()?
        .into_iter()
        .filter(|r| {
            r.source_type == SOURCE_TYPE_REPO && Path::new(&r.central_path).starts_with(repo_root)
        })
        .collect())
}

/// Re-read the content hash of the skills in a clone whose files git just
/// changed, so a note written for the old content shows as out of date now
/// rather than at the next launch. A skill that cannot be read keeps its hash.
pub(crate) fn refresh_hashes_under(store: &SkillStore, repo_root: &Path) -> Result<()> {
    for mut record in records_under(store, repo_root)? {
        let dir = Path::new(&record.central_path);
        if !dir.is_dir() {
            continue;
        }
        match content_hash::hash_directory(dir) {
            Ok(hash) if record.content_hash.as_deref() != Some(hash.as_str()) => {
                record.content_hash = Some(hash);
                record.updated_at = chrono::Utc::now().timestamp_millis();
                store.upsert_skill(&record)?;
            }
            Ok(_) => {}
            Err(err) => log::warn!("cannot hash {}: {err:#}", record.central_path),
        }
    }
    Ok(())
}

fn drop_known_repo(rel_path: &str) -> Result<()> {
    let mut file = read_known_repos();
    let key = sync_metadata::path_key(rel_path);
    file.repos
        .retain(|r| sync_metadata::path_key(&r.rel_path) != key);
    file.schema_version = KNOWN_REPOS_SCHEMA_VERSION;
    write_known_repos(&file)
}

/// Forget a clone that is gone for good: drop it from the list, clear the
/// records of its skills (presets and tags with them) and the links that
/// deployed them. Refused while it is still on disk. Returns how many records were cleared.
pub fn forget_repo(store: &SkillStore, rel_path: &str) -> Result<usize, AppError> {
    let _lock = RepoLock::acquire_foreground("forget library repository").map_err(AppError::io)?;
    let known = known_missing_repo(rel_path)?;
    let repo_root = central_repo::skills_dir().join(&known.rel_path);
    let records = records_under(store, &repo_root).map_err(AppError::db)?;
    for record in &records {
        let why = format!("its git repository {} was forgotten", known.rel_path);
        clear_skill_record_unlocked(store, record, why).map_err(AppError::db)?;
    }
    drop_known_repo(&known.rel_path).map_err(AppError::io)?;
    if !records.is_empty() {
        sync_metadata::write_all_from_db_unlocked(store).map_err(AppError::io)?;
    }
    Ok(records.len())
}

/// Remove a clone that is in the library: its folder goes to the Trash
/// (uncommitted changes and local commits with it, so Finder's "Put Back"
/// returns them), then the records of its skills (presets and tags with them)
/// and the links that deployed them go, as with [`forget_repo`]. Refused for
/// anything but a clone on disk; nothing changes when the Trash fails.
/// Returns how many records were cleared.
pub fn remove_repo(store: &SkillStore, rel_path: &str) -> Result<usize, AppError> {
    let _lock = RepoLock::acquire_foreground("remove library repository").map_err(AppError::io)?;
    if !list_repos()
        .iter()
        .any(|repo| repo.rel_path == rel_path && !repo.missing)
    {
        return Err(AppError::not_found(format!(
            "No git repository {rel_path} in the library"
        )));
    }
    let repo_root = central_repo::skills_dir().join(rel_path);
    let records = records_under(store, &repo_root).map_err(AppError::db)?;
    trash_bin::move_to_trash(&repo_root)?;
    for record in &records {
        let why = format!("its git repository {rel_path} was removed");
        clear_skill_record_unlocked(store, record, why).map_err(AppError::db)?;
    }
    drop_known_repo(rel_path).map_err(AppError::io)?;
    if !records.is_empty() {
        sync_metadata::write_all_from_db_unlocked(store).map_err(AppError::io)?;
    }
    store.log_audit(
        AuditDraft::new("remove")
            .detail(format!(
                "git repository {rel_path} moved to the Trash ({} skills)",
                records.len()
            ))
            .ok(),
    );
    Ok(records.len())
}

/// What [`relink_repo`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RelinkReport {
    /// Records moved to the new location.
    pub moved: usize,
    /// Records the scan had already made at the new location, folded into
    /// the moved ones.
    pub merged: usize,
}

/// Fold `dup`, a record the scan made for the same skill at its new location,
/// into `record`: tags and presets are combined, `dup`'s note is kept when
/// `record` has none, agent deployments `record`
/// lacks are taken over, then `dup` goes. No file is touched.
fn merge_duplicate(store: &SkillStore, record: &SkillRecord, dup: &SkillRecord) -> Result<()> {
    let mut tags = store.get_tags_map()?;
    let mut merged = tags.remove(&record.id).unwrap_or_default();
    for tag in tags.remove(&dup.id).unwrap_or_default() {
        if !merged.contains(&tag) {
            merged.push(tag);
        }
    }
    store.set_tags_for_skill(&record.id, &merged)?;
    if store.get_note(&record.id)?.is_none() {
        if let Some(note) = store.get_note(&dup.id)? {
            store.set_note(&record.id, &note)?;
        }
    }
    let presets = store.get_scenarios_for_skill(&record.id)?;
    for preset in store.get_scenarios_for_skill(&dup.id)? {
        if !presets.contains(&preset) {
            store.add_skill_to_scenario(&preset, &record.id)?;
        }
    }
    let tools: Vec<String> = store
        .get_targets_for_skill(&record.id)?
        .into_iter()
        .map(|t| t.tool)
        .collect();
    for mut target in store.get_targets_for_skill(&dup.id)? {
        if tools.contains(&target.tool) {
            continue;
        }
        target.id = uuid::Uuid::new_v4().to_string();
        target.skill_id = record.id.clone();
        store.insert_target(&target)?;
    }
    store.delete_skill(&dup.id)?;
    Ok(())
}

/// Reconnect a clone that is gone from where it was (`from_rel`, renamed or
/// moved) to the folder in the library it now lives in (`to_rel`). Refused
/// unless `to_rel` is the same repository (see [`same_repository`]). Every
/// record of its skills moves to the new location under its id, keeping
/// presets and tags; the links the app deployed are pointed there; the
/// removed-skills list follows. A record the scan already made at the new
/// location is folded in. Then a scan settles the statuses.
pub fn relink_repo(
    store: &SkillStore,
    from_rel: &str,
    to_rel: &str,
) -> Result<RelinkReport, AppError> {
    let _lock = RepoLock::acquire_foreground("relink library repository").map_err(AppError::io)?;
    let library = central_repo::skills_dir();
    let old = known_missing_repo(from_rel)?;
    let new_root = library.join(to_rel);
    if !is_repo_root(&new_root) {
        return Err(AppError::invalid_input(format!(
            "'{to_rel}' is not a git repository in the library"
        )));
    }
    let info = read_repo_info(&new_root, &library);
    let new = KnownRepo {
        rel_path: info.rel_path.clone(),
        origin_url: info.origin_url.clone(),
        branch: info.branch.clone(),
        root_commit: info.root_commit.clone(),
        skipped: Vec::new(),
    };
    match same_repository(&old, &new) {
        Some(true) => {}
        Some(false) => {
            return Err(AppError::invalid_input(format!(
                "'{}' is a different repository from '{}': their first commits or remotes differ",
                new.rel_path, old.rel_path
            )));
        }
        None => {
            return Err(AppError::invalid_input(format!(
                "Cannot tell whether '{}' is the same repository as '{}': there is no commit \
                 or remote to compare",
                new.rel_path, old.rel_path
            )));
        }
    }

    let old_root = library.join(&old.rel_path);
    let mut report = RelinkReport::default();
    for mut record in records_under(store, &old_root).map_err(AppError::db)? {
        let old_central = PathBuf::from(&record.central_path);
        let Ok(inside) = old_central.strip_prefix(&old_root) else {
            continue;
        };
        let new_central = new_root.join(inside);
        let new_central_str = new_central.to_string_lossy().to_string();
        if let Some(dup) = store
            .get_skill_by_central_path(&new_central_str)
            .map_err(AppError::db)?
        {
            if dup.id != record.id {
                merge_duplicate(store, &record, &dup).map_err(AppError::db)?;
                report.merged += 1;
            }
        }
        for link in deployment_link_paths(store, &record).map_err(AppError::db)? {
            repoint_link(&link, &old_central, &new_central);
        }
        record.central_path = new_central_str;
        record.source_ref = info.origin_url.clone();
        record.source_branch = info.branch.clone();
        record.status = if new_central.is_dir() {
            STATUS_OK.to_string()
        } else {
            absent_status(&new_central).to_string()
        };
        store.upsert_skill(&record).map_err(AppError::db)?;
        report.moved += 1;
    }
    drop_known_repo(&old.rel_path).map_err(AppError::io)?;
    remember_repos(std::slice::from_ref(&info)).map_err(AppError::io)?;
    sync_metadata::write_all_from_db_unlocked(store).map_err(AppError::io)?;
    store.log_audit(
        AuditDraft::new("relink")
            .detail(format!(
                "git repository {} relinked to {} ({} skills)",
                old.rel_path, new.rel_path, report.moved
            ))
            .ok(),
    );
    sync_repo_skills_unlocked(store).map_err(AppError::db)?;
    Ok(report)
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
    fn folder_problem_follows_what_the_scan_finds() {
        let tmp = tempdir().unwrap();
        let library = tmp.path().join("skills");
        let plain = library.join("me/plain");
        fs::create_dir_all(plain.join(".git")).unwrap();
        write_skill(&plain.join("android/review"), "review");
        let check =
            |root: &Path, folder: &str, has: bool| folder_problem(&library, root, folder, has);

        assert_eq!(check(&plain, "android", true), None);
        assert_eq!(check(&plain, "ios", true), None, "a new folder");
        assert_eq!(check(&plain, "", true), None);
        for bad in ["/ios", "ios/", "a//b", "..", "a/../b", ".", "a\\b"] {
            assert_eq!(
                check(&plain, bad, true),
                Some(FolderProblem::Invalid),
                "{bad}"
            );
        }
        assert_eq!(check(&plain, ".hidden", true), Some(FolderProblem::Hidden));
        // me/plain/a/b/c/name is 6 deep below the library; one more is not walked.
        assert_eq!(check(&plain, "a/b/c", true), None);
        assert_eq!(check(&plain, "a/b/c/d", true), Some(FolderProblem::TooDeep));
        assert_eq!(
            check(&plain, "android/review", true),
            Some(FolderProblem::InsideSkill {
                path: "android/review".into()
            })
        );
        fs::create_dir_all(plain.join("vendor/.git")).unwrap();
        assert_eq!(
            check(&plain, "vendor/x", true),
            Some(FolderProblem::InsideSkill {
                path: "vendor".into()
            })
        );
        assert_eq!(
            check(&plain, "skills", true),
            Some(FolderProblem::WouldHideOthers {
                dir: "skills".into()
            })
        );

        let empty = library.join("empty");
        fs::create_dir_all(empty.join(".git")).unwrap();
        assert_eq!(check(&empty, "skills", false), None, "nothing to hide yet");
        assert_eq!(check(&empty, ".claude/skills", false), None);

        let standard = library.join("std");
        fs::create_dir_all(standard.join(".git")).unwrap();
        write_skill(&standard.join("skills/ios/loop"), "loop");
        assert_eq!(check(&standard, "skills/ios", true), None);
        assert_eq!(check(&standard, "skills/a/b", true), None, "3 levels");
        assert_eq!(
            check(&standard, "skills/a/b/c", true),
            Some(FolderProblem::TooDeep)
        );
        assert_eq!(
            check(&standard, "skills/.x", true),
            Some(FolderProblem::Hidden)
        );
        assert_eq!(
            check(&standard, "skills/.curated", true),
            None,
            "a standard folder may be hidden"
        );
        assert_eq!(
            check(&standard, "ios", true),
            Some(FolderProblem::OutsideStandard {
                dirs: vec!["skills".into()]
            })
        );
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
        // Other hidden folders are skipped.
        write_skill(&ios.join(".github/repo-tool"), "repo-tool");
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
        // Without skills in standard folders nothing is left out.
        assert!(scan.repos.iter().all(|r| r.skipped.is_empty()));
    }

    fn scanned(scan: &LibraryScan, repo: &str) -> Vec<String> {
        let mut found: Vec<String> = scan
            .skills
            .iter()
            .filter(|s| scan.repos[s.repo].rel_path == repo)
            .map(|s| s.subpath.clone().unwrap_or_default())
            .collect();
        found.sort();
        found
    }

    #[test]
    fn a_clone_with_skills_in_standard_folders_has_only_those() {
        let _lib = Library::new();
        let root = central_repo::skills_dir();
        // Laid out like Waterball-Software-Academy/skillevol.
        let repo = clone_at("skillevol", None);
        let agents = repo.join(".agents/skills");
        write_skill(&agents.join("skillevol-loop"), "skillevol-loop");
        write_skill(&agents.join("define-evals"), "define-evals");
        // An eval fixture inside a skill is its content.
        write_skill(
            &agents.join("define-evals/eval/dev/case/before/.agents/skills/demo"),
            "demo",
        );
        // Category folders, down to three levels.
        write_skill(&agents.join("form/sop"), "sop");
        write_skill(&agents.join("form/deep/subsop"), "subsop");
        write_skill(&agents.join("a/b/c/too-deep"), "too-deep");
        // `.claude/skills` links to the same folder: counted once.
        fs::create_dir_all(repo.join(".claude")).unwrap();
        std::os::unix::fs::symlink("../.agents/skills", repo.join(".claude/skills")).unwrap();
        // The author's draft outside the standard folders.
        write_skill(
            &repo.join("specs/criteria/skillevol-loop"),
            "skillevol-loop",
        );
        // A second standard folder, from an agent the app knows.
        write_skill(&repo.join(".cursor/skills/cursor-only"), "cursor-only");

        let scan = scan_library(&root);
        assert_eq!(
            scanned(&scan, "skillevol"),
            vec![
                ".agents/skills/define-evals",
                ".agents/skills/form/deep/subsop",
                ".agents/skills/form/sop",
                ".agents/skills/skillevol-loop",
                ".cursor/skills/cursor-only",
            ]
        );
        let info = scan
            .repos
            .iter()
            .find(|r| r.rel_path == "skillevol")
            .unwrap();
        assert_eq!(info.skipped, vec!["specs/criteria/skillevol-loop"]);
    }

    #[test]
    fn standard_folders_under_skills_count_and_the_rest_is_skipped() {
        let _lib = Library::new();
        let root = central_repo::skills_dir();
        let repo = clone_at("catalog", None);
        write_skill(&repo.join("skills/frontend/design"), "design");
        write_skill(&repo.join("skills/.curated/pdf"), "pdf");
        write_skill(&repo.join("template/template-skill"), "template-skill");
        // A link into part of another standard folder adds nothing twice.
        fs::create_dir_all(repo.join(".claude")).unwrap();
        std::os::unix::fs::symlink("../skills/frontend", repo.join(".claude/skills")).unwrap();

        let scan = scan_library(&root);
        assert_eq!(
            scanned(&scan, "catalog"),
            vec!["skills/.curated/pdf", "skills/frontend/design"]
        );
        let info = scan.repos.iter().find(|r| r.rel_path == "catalog").unwrap();
        assert_eq!(info.skipped, vec!["template/template-skill"]);
    }

    #[test]
    fn a_standard_folder_linked_outside_the_clone_does_not_count() {
        let lib = Library::new();
        let root = central_repo::skills_dir();
        let outside = lib.base.join("elsewhere");
        write_skill(&outside.join("foreign"), "foreign");
        let repo = clone_at("mine", None);
        write_skill(&repo.join("ios/ios-testing"), "ios-testing");
        fs::create_dir_all(repo.join(".claude")).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join(".claude/skills")).unwrap();

        let scan = scan_library(&root);
        assert_eq!(scanned(&scan, "mine"), vec!["ios/ios-testing"]);
        assert!(scan.repos[0].skipped.is_empty());
    }

    #[test]
    fn a_clone_whose_root_is_the_skill_stays_one_skill() {
        let _lib = Library::new();
        let root = central_repo::skills_dir();
        let repo = clone_at("single", None);
        write_skill(&repo, "single");
        write_skill(&repo.join(".agents/skills/helper"), "helper");

        let scan = scan_library(&root);
        assert_eq!(scanned(&scan, "single"), vec![""]);
        assert!(scan.repos[0].skipped.is_empty());
    }

    #[test]
    fn adding_a_standard_folder_keeps_recorded_skills_and_lists_new_ones() {
        let mut lib = Library::new();
        let repo = clone_at("mine", None);
        let testing = repo.join("ios/ios-testing");
        write_skill(&testing, "ios-testing");
        sync_repo_skills_unlocked(&lib.store).unwrap();
        let before = lib.skill_at(&testing).unwrap();

        // Later the clone gets a standard folder and more skills.
        let helper = repo.join(".claude/skills/helper");
        write_skill(&helper, "helper");
        let fresh = repo.join("ios/ios-new");
        write_skill(&fresh, "ios-new");
        sync_repo_skills_unlocked(&lib.store).unwrap();

        // The recorded skill is untouched; the new one outside is not added
        // but listed.
        let after = lib.skill_at(&testing).unwrap();
        assert_eq!(
            (
                &after.id,
                &after.status,
                &after.source_subpath,
                after.updated_at
            ),
            (
                &before.id,
                &before.status,
                &before.source_subpath,
                before.updated_at
            )
        );
        assert!(lib.skill_at(&helper).is_some());
        assert!(lib.skill_at(&fresh).is_none());
        let listed = list_repos();
        assert_eq!(listed[0].skipped, vec!["ios/ios-new"]);

        lib.relaunch();
        assert_eq!(
            lib.skill_at(&testing).map(|r| r.status),
            Some("ok".to_string())
        );
        assert_eq!(list_repos()[0].skipped, vec!["ios/ios-new"]);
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

    fn preset_with(lib: &Library, skill_id: &str) {
        lib.store
            .insert_scenario(&crate::core::skill_store::ScenarioRecord {
                id: "p1".to_string(),
                name: "iOS".to_string(),
                description: None,
                icon: None,
                sort_order: 0,
                created_at: 1,
                updated_at: 1,
            })
            .unwrap();
        lib.store.add_skill_to_scenario("p1", skill_id).unwrap();
    }

    /// A recorded, tagged repo skill in a preset, with metadata written. It is
    /// committed, so moving its folder away stands for checking out a branch
    /// without it: HEAD still has it.
    fn recorded_repo_skill(lib: &Library) -> (PathBuf, PathBuf, String) {
        let ios = clone_at("skills-ios", None);
        let skill = ios.join("swiftui-review");
        write_skill(&skill, "swiftui-review");
        commit_all(&ios, "add swiftui-review");
        sync_repo_skills_unlocked(&lib.store).unwrap();
        let id = lib.skill_at(&skill).unwrap().id;
        lib.store
            .set_tags_for_skill(&id, &["ios".to_string()])
            .unwrap();
        preset_with(lib, &id);
        sync_metadata::write_all_from_db_unlocked(&lib.store).unwrap();
        (ios, skill, id)
    }

    #[test]
    fn a_missing_repo_skill_keeps_its_record_presets_and_tags_across_launches() {
        let mut lib = Library::new();
        let (ios, skill, id) = recorded_repo_skill(&lib);

        // As if a branch without the skill were checked out.
        let aside = ios.join(".aside");
        fs::rename(&skill, &aside).unwrap();
        lib.relaunch();
        let record = lib.store.get_skill_by_id(&id).unwrap().unwrap();
        assert_eq!(record.status, STATUS_MISSING);
        assert_eq!(record.name, "swiftui-review");
        assert_eq!(
            lib.store.get_tags_map().unwrap().remove(&id),
            Some(vec!["ios".to_string()])
        );
        assert_eq!(
            lib.store.get_skill_ids_for_scenario("p1").unwrap(),
            vec![id.clone()]
        );
        // A second launch while still missing changes nothing.
        lib.relaunch();
        assert_eq!(
            lib.store.get_skill_ids_for_scenario("p1").unwrap(),
            vec![id.clone()]
        );

        // Back on the branch that has it.
        fs::rename(&aside, &skill).unwrap();
        lib.relaunch();
        let record = lib.store.get_skill_by_id(&id).unwrap().unwrap();
        assert_eq!(record.status, STATUS_OK);
        assert_eq!(
            lib.store.get_skill_ids_for_scenario("p1").unwrap(),
            vec![id]
        );
    }

    #[test]
    fn a_rescan_marks_missing_and_restored_while_the_app_runs() {
        let lib = Library::new();
        let (ios, skill, id) = recorded_repo_skill(&lib);
        let aside = ios.join(".aside");

        fs::rename(&skill, &aside).unwrap();
        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(report.missing, 1);
        assert_eq!(
            lib.store.get_skill_by_id(&id).unwrap().unwrap().status,
            STATUS_MISSING
        );

        fs::rename(&aside, &skill).unwrap();
        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(report.restored, 1);
        assert_eq!(report.added, 0, "the same record comes back, not a new one");
        assert_eq!(
            lib.store.get_skill_by_id(&id).unwrap().unwrap().status,
            STATUS_OK
        );
    }

    #[test]
    fn a_cleared_missing_repo_skill_comes_back_when_its_folder_does() {
        let lib = Library::new();
        let (ios, skill, id) = recorded_repo_skill(&lib);
        let aside = ios.join(".aside");
        fs::rename(&skill, &aside).unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();

        let result = crate::commands::skills::delete_managed_skills_by_ids(
            &lib.store,
            std::slice::from_ref(&id),
        )
        .unwrap();
        assert_eq!(result.deleted, 1);
        assert!(lib.store.get_skill_by_id(&id).unwrap().is_none());

        // Nothing remembers the removal: the folder back is a skill again.
        fs::rename(&aside, &skill).unwrap();
        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(report.added, 1);
        assert!(lib.skill_at(&skill).is_some());
    }

    #[test]
    fn an_old_removed_list_no_longer_hides_a_skill() {
        let lib = Library::new();
        let ios = clone_at("skills-ios", None);
        let skill = ios.join("swiftui-review");
        write_skill(&skill, "swiftui-review");
        // The file an earlier version kept, in its own format.
        fs::create_dir_all(sync_metadata::metadata_dir()).unwrap();
        fs::write(
            sync_metadata::metadata_dir().join("repo-ignored.json"),
            r#"{"schema_version":1,"paths":["skills-ios/swiftui-review"]}"#,
        )
        .unwrap();

        sync_repo_skills_unlocked(&lib.store).unwrap();
        assert!(lib.skill_at(&skill).is_some());
    }

    #[test]
    fn known_repos_report_a_clone_that_disappeared_until_forgotten() {
        let lib = Library::new();
        let ios = clone_at("skills-ios", Some("https://github.com/me/skills-ios.git"));
        sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(
            list_repos(),
            vec![LibraryRepo {
                rel_path: "skills-ios".to_string(),
                origin_url: Some("https://github.com/me/skills-ios.git".to_string()),
                root: ios.to_string_lossy().to_string(),
                branch: Some("main".to_string()),
                missing: false,
                relink_candidates: Vec::new(),
                skipped: Vec::new(),
            }]
        );
        assert!(
            forget_repo(&lib.store, "skills-ios").is_err(),
            "still on disk"
        );

        fs::rename(&ios, central_repo::skills_dir().join("ios-renamed")).unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();
        let repos = list_repos();
        assert_eq!(repos.len(), 2);
        assert!(repos.iter().any(|r| r.rel_path == "skills-ios"
            && r.missing
            && r.relink_candidates == vec!["ios-renamed".to_string()]));
        assert!(
            repos
                .iter()
                .any(|r| r.rel_path == "ios-renamed" && !r.missing)
        );

        assert_eq!(forget_repo(&lib.store, "skills-ios").unwrap(), 0);
        assert_eq!(list_repos().len(), 1);
    }

    #[test]
    fn a_skill_gone_with_its_whole_clone_is_repo_missing_not_missing() {
        let mut lib = Library::new();
        let (ios, skill, id) = recorded_repo_skill(&lib);
        let status = |lib: &Library| lib.store.get_skill_by_id(&id).unwrap().unwrap().status;

        // Not on the checked-out branch: the clone is still there.
        let aside = ios.join(".aside");
        fs::rename(&skill, &aside).unwrap();
        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!((report.missing, report.repo_missing), (1, 0));
        assert_eq!(status(&lib), STATUS_MISSING);
        fs::rename(&aside, &skill).unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();

        // The whole clone moved out of the library.
        let away = lib.base.join("elsewhere");
        fs::rename(&ios, &away).unwrap();
        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!((report.missing, report.repo_missing), (0, 1));
        assert_eq!(status(&lib), STATUS_REPO_MISSING);

        // The reindex at launch rebuilds the record with the same status, and
        // keeps its presets and tags.
        lib.store = SkillStore::new(&lib.base.join("test.db")).unwrap();
        sync_metadata::reindex_from_metadata_unlocked(&lib.store).unwrap();
        assert_eq!(status(&lib), STATUS_REPO_MISSING);
        assert_eq!(
            lib.store.get_tags_map().unwrap().remove(&id),
            Some(vec!["ios".to_string()])
        );
        assert_eq!(
            lib.store.get_skill_ids_for_scenario("p1").unwrap(),
            vec![id.clone()]
        );

        fs::rename(&away, &ios).unwrap();
        lib.relaunch();
        assert_eq!(status(&lib), STATUS_OK);
    }

    fn commit(root: &Path, file: &str) -> git2::Oid {
        let repo = git2::Repository::open(root).unwrap();
        fs::write(root.join(file), file).unwrap();
        let mut index = repo.index().unwrap();
        index.add_path(Path::new(file)).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let parent = repo.head().ok().and_then(|h| h.peel_to_commit().ok());
        let parents: Vec<&git2::Commit> = parent.iter().collect();
        repo.commit(Some("HEAD"), &sig, &sig, file, &tree, &parents)
            .unwrap()
    }

    fn known_root(rel_path: &str) -> Option<String> {
        read_known_repos()
            .repos
            .into_iter()
            .find(|r| r.rel_path == rel_path)
            .unwrap()
            .root_commit
    }

    #[test]
    fn a_repo_is_identified_by_its_first_commit_in_every_clone() {
        let lib = Library::new();
        let ios = clone_at("skills-ios", None);
        let first = commit(&ios, "a.txt");
        commit(&ios, "b.txt");
        // Another clone of it (its origin is the first one's path).
        let copy = central_repo::skills_dir().join("ios-copy");
        git2::Repository::clone(&ios.to_string_lossy(), &copy).unwrap();
        commit(&copy, "c.txt");
        // A repository with no commits yet has no identity.
        clone_at("empty", None);

        sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(known_root("skills-ios"), Some(first.to_string()));
        assert_eq!(known_root("ios-copy"), Some(first.to_string()));
        assert_eq!(known_root("empty"), None);

        // Kept when the clone is moved: it is still the same repository.
        fs::rename(&ios, central_repo::skills_dir().join("ios-renamed")).unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(known_root("skills-ios"), Some(first.to_string()));
        assert_eq!(known_root("ios-renamed"), Some(first.to_string()));
    }

    /// Commit the clone's whole working tree (additions and removals) on
    /// HEAD, as `git add -A && git commit` would.
    fn commit_all(root: &Path, message: &str) -> git2::Oid {
        let repo = git2::Repository::open(root).unwrap();
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .unwrap();
        index.update_all(["*"].iter(), None).unwrap();
        index.write().unwrap();
        let tree = repo.find_tree(index.write_tree().unwrap()).unwrap();
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let parent = repo.head().ok().and_then(|h| h.peel_to_commit().ok());
        let parents: Vec<&git2::Commit> = parent.iter().collect();
        repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &parents)
            .unwrap()
    }

    fn switch_to(root: &Path, branch: &str) {
        git2::Repository::open(root)
            .unwrap()
            .set_head(&format!("refs/heads/{branch}"))
            .unwrap();
    }

    fn branch_here(root: &Path, branch: &str) {
        let repo = git2::Repository::open(root).unwrap();
        let head = repo.head().unwrap().peel_to_commit().unwrap();
        repo.branch(branch, &head, false).unwrap();
    }

    fn delete_branch(root: &Path, branch: &str) {
        git2::Repository::open(root)
            .unwrap()
            .find_branch(branch, git2::BranchType::Local)
            .unwrap()
            .delete()
            .unwrap();
    }

    /// `skills-ios` on `main` (one commit, no skill), with `new-skill`
    /// committed on `dev` only and recorded, tagged and in a preset. Back on
    /// `main`, whose working tree has no `new-skill`.
    fn skill_only_on_dev(lib: &Library) -> (PathBuf, PathBuf, String) {
        let ios = clone_at("skills-ios", None);
        fs::write(ios.join("README.md"), "ios").unwrap();
        commit_all(&ios, "base");
        branch_here(&ios, "dev");
        switch_to(&ios, "dev");
        let skill = ios.join("new-skill");
        write_skill(&skill, "new-skill");
        commit_all(&ios, "add new-skill");
        sync_repo_skills_unlocked(&lib.store).unwrap();
        let id = lib.skill_at(&skill).unwrap().id;
        lib.store
            .set_tags_for_skill(&id, &["ios".to_string()])
            .unwrap();
        preset_with(lib, &id);
        sync_metadata::write_all_from_db_unlocked(&lib.store).unwrap();
        switch_to(&ios, "main");
        fs::remove_dir_all(&skill).unwrap();
        (ios, skill, id)
    }

    fn still_recorded(lib: &Library, id: &str) -> bool {
        lib.store.get_skill_by_id(id).unwrap().is_some()
    }

    #[test]
    fn a_skill_on_another_branch_is_kept_and_cleared_once_no_branch_has_it() {
        let mut lib = Library::new();
        let (ios, skill, id) = skill_only_on_dev(&lib);

        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!((report.missing, report.cleared), (1, 0));
        assert_eq!(
            lib.store.get_skill_by_id(&id).unwrap().unwrap().status,
            STATUS_MISSING
        );

        // Back on dev: the same record, presets and tags.
        switch_to(&ios, "dev");
        write_skill(&skill, "new-skill");
        sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(
            lib.store.get_skill_by_id(&id).unwrap().unwrap().status,
            STATUS_OK
        );
        assert_eq!(
            lib.store.get_skill_ids_for_scenario("p1").unwrap(),
            vec![id.clone()]
        );

        // Dropped: back to main, dev deleted.
        switch_to(&ios, "main");
        fs::remove_dir_all(&skill).unwrap();
        delete_branch(&ios, "dev");
        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(report.cleared, 1);
        assert!(!still_recorded(&lib, &id));
        assert!(
            lib.store
                .get_skill_ids_for_scenario("p1")
                .unwrap()
                .is_empty()
        );
        assert!(lib.store.get_tags_map().unwrap().remove(&id).is_none());

        // Gone from the metadata too, so a relaunch does not bring it back.
        assert!(
            !sync_metadata::metadata_dir()
                .join("skills")
                .join(format!("{id}.json"))
                .exists()
        );
        lib.relaunch();
        assert!(!still_recorded(&lib, &id));
    }

    #[test]
    fn a_skill_carried_onto_a_newer_branch_is_kept_when_the_old_one_goes() {
        let lib = Library::new();
        let (ios, _skill, id) = skill_only_on_dev(&lib);
        switch_to(&ios, "dev");
        branch_here(&ios, "dev-v2");
        switch_to(&ios, "main");
        delete_branch(&ios, "dev");
        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(report.cleared, 0);
        assert!(still_recorded(&lib, &id));
    }

    #[test]
    fn a_remote_branch_or_a_tag_that_has_the_skill_keeps_it() {
        let lib = Library::new();
        let (ios, _skill, id) = skill_only_on_dev(&lib);
        let repo = git2::Repository::open(&ios).unwrap();
        let dev = repo
            .find_branch("dev", git2::BranchType::Local)
            .unwrap()
            .get()
            .peel_to_commit()
            .unwrap();
        delete_branch(&ios, "dev");

        // Each kind of name on its own keeps the record.
        let sig = git2::Signature::now("t", "t@example.com").unwrap();
        let kinds: [(&str, Box<dyn Fn()>); 3] = [
            (
                "refs/remotes/origin/feature",
                Box::new(|| {
                    repo.reference("refs/remotes/origin/feature", dev.id(), false, "test")
                        .unwrap();
                }),
            ),
            (
                "refs/tags/v1.0",
                Box::new(|| {
                    repo.tag("v1.0", dev.as_object(), &sig, "release", false)
                        .unwrap();
                }),
            ),
            (
                "refs/tags/light",
                Box::new(|| {
                    repo.tag_lightweight("light", dev.as_object(), false)
                        .unwrap();
                }),
            ),
        ];
        for (name, create) in &kinds {
            create();
            let report = sync_repo_skills_unlocked(&lib.store).unwrap();
            assert_eq!(report.cleared, 0, "kept while only {name} has it");
            assert!(still_recorded(&lib, &id));
            repo.find_reference(name).unwrap().delete().unwrap();
        }
        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(report.cleared, 1, "no name has it any more");
        assert!(!still_recorded(&lib, &id));
    }

    #[test]
    fn a_detached_head_that_has_the_skill_keeps_it() {
        let lib = Library::new();
        let (ios, _skill, id) = skill_only_on_dev(&lib);
        let repo = git2::Repository::open(&ios).unwrap();
        let dev = repo
            .find_branch("dev", git2::BranchType::Local)
            .unwrap()
            .get()
            .peel_to_commit()
            .unwrap()
            .id();
        // HEAD on dev's commit with no name, then main checked out with the
        // folder away: only the detached state had it, so check while there.
        repo.set_head_detached(dev).unwrap();
        delete_branch(&ios, "dev");
        assert_eq!(sync_repo_skills_unlocked(&lib.store).unwrap().cleared, 0);
        assert!(still_recorded(&lib, &id));
    }

    #[test]
    fn a_skill_never_committed_is_cleared_and_one_deleted_but_not_committed_is_kept() {
        let lib = Library::new();
        let ios = clone_at("skills-ios", None);
        let kept = ios.join("committed");
        write_skill(&kept, "committed");
        commit_all(&ios, "add committed");
        let draft = ios.join("draft");
        write_skill(&draft, "draft");
        sync_repo_skills_unlocked(&lib.store).unwrap();
        let kept_id = lib.skill_at(&kept).unwrap().id;
        let draft_id = lib.skill_at(&draft).unwrap().id;

        fs::remove_dir_all(&kept).unwrap();
        fs::remove_dir_all(&draft).unwrap();
        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!((report.missing, report.cleared), (1, 1));
        assert!(still_recorded(&lib, &kept_id), "HEAD still has it");
        assert!(!still_recorded(&lib, &draft_id));

        // Once the deletion is committed, nothing has it.
        commit_all(&ios, "remove committed");
        assert_eq!(sync_repo_skills_unlocked(&lib.store).unwrap().cleared, 1);
        assert!(!still_recorded(&lib, &kept_id));
    }

    #[test]
    fn an_unreadable_clone_or_a_vanished_clone_never_clears_a_record() {
        let lib = Library::new();
        let (ios, _skill, id) = skill_only_on_dev(&lib);
        // A ref git cannot read: the answer is unknown.
        let dev_ref = ios.join(".git/refs/heads/dev");
        assert!(dev_ref.is_file(), "a loose ref");
        fs::write(&dev_ref, "not a commit id\n").unwrap();
        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(report.cleared, 0);
        assert!(still_recorded(&lib, &id));

        // The whole clone gone: never cleared by the scan.
        fs::rename(&ios, lib.base.join("elsewhere")).unwrap();
        let report = sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(report.cleared, 0);
        assert_eq!(
            lib.store.get_skill_by_id(&id).unwrap().unwrap().status,
            STATUS_REPO_MISSING
        );
    }

    #[cfg(unix)]
    #[test]
    fn clearing_removes_only_the_links_that_deployed_the_skill() {
        use std::os::unix::fs::symlink;
        let lib = Library::new();
        let (ios, skill, id) = skill_only_on_dev(&lib);
        let elsewhere = lib.base.join("outside");

        // An agent deployment the app recorded: a link to the skill.
        let agent_link = elsewhere.join("agent/new-skill");
        fs::create_dir_all(agent_link.parent().unwrap()).unwrap();
        symlink(&skill, &agent_link).unwrap();
        lib.store
            .insert_target(&crate::core::skill_store::SkillTargetRecord {
                id: "t1".to_string(),
                skill_id: id.clone(),
                tool: "claude_code".to_string(),
                target_path: agent_link.to_string_lossy().to_string(),
                mode: "symlink".to_string(),
                status: "ok".to_string(),
                synced_at: None,
                last_error: None,
                source_hash: None,
            })
            .unwrap();
        // Projects: a deployment link (enabled and disabled), the user's own
        // folder of the same name, and a link of theirs pointing elsewhere.
        let project = |name: &str| {
            let path = elsewhere.join(name);
            lib.store
                .insert_project(&crate::core::skill_store::ProjectRecord {
                    id: name.to_string(),
                    name: name.to_string(),
                    path: path.to_string_lossy().to_string(),
                    workspace_type: "project".to_string(),
                    linked_agent_key: None,
                    linked_agent_name: None,
                    disabled_path: None,
                    sort_order: 0,
                    created_at: 1,
                    updated_at: 1,
                })
                .unwrap();
            path
        };
        let deployed = project("deployed").join(".claude/skills/new-skill");
        let disabled = elsewhere.join("deployed/.claude/skills-disabled/new-skill");
        let own = project("own").join(".claude/skills/new-skill");
        let foreign = project("foreign").join(".claude/skills/new-skill");
        for link in [&deployed, &disabled, &foreign] {
            fs::create_dir_all(link.parent().unwrap()).unwrap();
        }
        symlink(&skill, &deployed).unwrap();
        symlink(&skill, &disabled).unwrap();
        write_skill(&own, "new-skill");
        let other = elsewhere.join("other-skill");
        write_skill(&other, "other-skill");
        symlink(&other, &foreign).unwrap();

        delete_branch(&ios, "dev");
        assert_eq!(sync_repo_skills_unlocked(&lib.store).unwrap().cleared, 1);

        for gone in [&agent_link, &deployed, &disabled] {
            assert!(
                fs::symlink_metadata(gone).is_err(),
                "{} removed",
                gone.display()
            );
        }
        assert!(own.join("SKILL.md").is_file(), "the user's folder stays");
        assert_eq!(
            fs::read_link(&foreign).unwrap(),
            other,
            "a link elsewhere stays"
        );
    }

    fn agent_target(lib: &Library, skill_id: &str, link: &Path) {
        lib.store
            .insert_target(&crate::core::skill_store::SkillTargetRecord {
                id: uuid::Uuid::new_v4().to_string(),
                skill_id: skill_id.to_string(),
                tool: "claude_code".to_string(),
                target_path: link.to_string_lossy().to_string(),
                mode: "symlink".to_string(),
                status: "ok".to_string(),
                synced_at: None,
                last_error: None,
                source_hash: None,
            })
            .unwrap();
    }

    /// A registered project at `lib.base/<name>`; returns its Claude Code
    /// skills folder.
    fn project_skills(lib: &Library, name: &str) -> PathBuf {
        let path = lib.base.join(name);
        lib.store
            .insert_project(&crate::core::skill_store::ProjectRecord {
                id: name.to_string(),
                name: name.to_string(),
                path: path.to_string_lossy().to_string(),
                workspace_type: "project".to_string(),
                linked_agent_key: None,
                linked_agent_name: None,
                disabled_path: None,
                sort_order: 0,
                created_at: 1,
                updated_at: 1,
            })
            .unwrap();
        let skills = path.join(".claude/skills");
        fs::create_dir_all(&skills).unwrap();
        skills
    }

    /// Folding a duplicate in keeps the original's own note.
    #[test]
    fn a_merged_duplicate_does_not_replace_a_note() {
        let lib = Library::new();
        let (_, _, id) = recorded_repo_skill(&lib);
        let mut dup = lib.store.get_skill_by_id(&id).unwrap().unwrap();
        dup.id = "dup".to_string();
        dup.central_path = format!("{}-copy", dup.central_path);
        lib.store.insert_skill(&dup).unwrap();
        let note = |body: &str| crate::core::skill_store::SkillNote {
            body: body.to_string(),
            written_for: None,
            updated_at: 1,
        };
        lib.store.set_note(&id, &note("mine")).unwrap();
        lib.store.set_note("dup", &note("theirs")).unwrap();
        let record = lib.store.get_skill_by_id(&id).unwrap().unwrap();

        merge_duplicate(&lib.store, &record, &dup).unwrap();

        assert_eq!(lib.store.get_note(&id).unwrap(), Some(note("mine")));
    }

    #[cfg(unix)]
    #[test]
    fn relinking_a_renamed_clone_keeps_ids_presets_tags_and_links() {
        use std::os::unix::fs::symlink;
        let mut lib = Library::new();
        let (ios, skill, id) = recorded_repo_skill(&lib);
        // Deployed as links to an agent and to a project.
        let agent_link = lib.base.join("agent/swiftui-review");
        fs::create_dir_all(agent_link.parent().unwrap()).unwrap();
        symlink(&skill, &agent_link).unwrap();
        agent_target(&lib, &id, &agent_link);
        let project_link = project_skills(&lib, "app").join("swiftui-review");
        symlink(&skill, &project_link).unwrap();

        // Renamed: the scan records the skill again at the new path.
        let renamed = central_repo::skills_dir().join("ios-renamed");
        fs::rename(&ios, &renamed).unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();
        let new_skill = renamed.join("swiftui-review");
        let dup = lib.skill_at(&new_skill).unwrap();
        assert_ne!(dup.id, id);
        lib.store
            .set_tags_for_skill(&dup.id, &["later".to_string()])
            .unwrap();
        let later_note = crate::core::skill_store::SkillNote {
            body: "written after the rename".to_string(),
            written_for: None,
            updated_at: 5,
        };
        lib.store.set_note(&dup.id, &later_note).unwrap();
        let listed = list_repos();
        let old = listed.iter().find(|r| r.rel_path == "skills-ios").unwrap();
        assert!(old.missing);
        assert_eq!(old.relink_candidates, vec!["ios-renamed".to_string()]);

        let report = relink_repo(&lib.store, "skills-ios", "ios-renamed").unwrap();
        assert_eq!(
            report,
            RelinkReport {
                moved: 1,
                merged: 1
            }
        );

        let record = lib.skill_at(&new_skill).unwrap();
        assert_eq!(record.id, id, "the original record, not the scan's");
        assert_eq!(record.status, STATUS_OK);
        assert!(lib.store.get_skill_by_id(&dup.id).unwrap().is_none());
        assert_eq!(
            lib.store.get_tags_map().unwrap().remove(&id),
            Some(vec!["ios".to_string(), "later".to_string()])
        );
        assert_eq!(lib.store.get_note(&id).unwrap(), Some(later_note));
        assert_eq!(
            lib.store.get_skill_ids_for_scenario("p1").unwrap(),
            vec![id.clone()]
        );
        assert_eq!(fs::read_link(&agent_link).unwrap(), new_skill);
        assert_eq!(fs::read_link(&project_link).unwrap(), new_skill);
        assert!(list_repos().iter().all(|r| r.rel_path != "skills-ios"));

        lib.relaunch();
        let record = lib.skill_at(&new_skill).unwrap();
        assert_eq!(
            (record.id.as_str(), record.status.as_str()),
            (id.as_str(), STATUS_OK)
        );
    }

    #[test]
    fn a_skill_is_in_the_folders_between_its_clone_and_it_less_a_standard_folder() {
        for (subpath, folder) in [
            ("skillevol/skillevol-cli", "skillevol"),
            ("skills/ios/review", "ios"),
            ("skills/.curated/ios/review", "ios"),
            (".agents/skills/helper", ""),
            (".claude/skills/team/helper", "team"),
            (
                "ios-simulator-skill/skills/ios-simulator-skill",
                "ios-simulator-skill/skills",
            ),
            ("skillsets/x/review", "skillsets/x"),
            ("review", ""),
            ("", ""),
        ] {
            assert_eq!(skill_folder(subpath), folder, "{subpath}");
        }
    }

    #[test]
    fn the_owner_of_a_remote_is_the_first_part_of_its_path() {
        for (url, owner) in [
            (
                "git@github.com:zzo30802/general-skills.git",
                Some("zzo30802"),
            ),
            (
                "https://github.com/Waterball-Software-Academy/skillevol",
                Some("waterball-software-academy"),
            ),
            ("https://user:token@github.com/Me/repo.git", Some("me")),
            ("ssh://git@host.test:2222/team/repo.git", Some("team")),
            ("ssh://host.test/~alice/repo", Some("alice")),
            ("http://host.test//double/repo", Some("double")),
            ("file:///Users/me/repo", None),
            ("/Users/me/repo", None),
            ("/Users/me/a:b/repo", None),
            ("../repo", None),
            ("https://host.test", None),
        ] {
            assert_eq!(remote_owner(url).as_deref(), owner, "{url}");
        }
    }

    #[test]
    fn a_clone_is_someone_elses_when_its_remote_names_none_of_my_accounts() {
        let mine = vec!["zzo30802".to_string(), "my-org".to_string()];
        assert!(!is_others(
            Some("git@github.com:ZZO30802/general-skills.git"),
            &mine
        ));
        assert!(!is_others(Some("https://github.com/my-org/skills"), &mine));
        assert!(is_others(
            Some("https://github.com/Waterball-Software-Academy/skillevol"),
            &mine
        ));
        // No remote, or one without an account: mine.
        assert!(!is_others(None, &mine));
        assert!(!is_others(Some("/Users/me/repo"), &mine));
        // Accounts not set: every clone is treated as mine, as before.
        assert!(!is_others(Some("https://github.com/someone/else"), &[]));
    }

    #[test]
    fn my_accounts_come_from_the_setting_in_any_separator_and_case() {
        let lib = Library::new();
        assert!(my_accounts(&lib.store).is_empty());
        lib.store
            .set_setting(MY_GIT_ACCOUNTS_KEY, " ZZO30802, @my-org  my-org\nthird,, ")
            .unwrap();
        assert_eq!(my_accounts(&lib.store), vec!["zzo30802", "my-org", "third"]);
    }

    #[test]
    fn whether_a_clone_is_someone_elses_follows_its_scanned_remote() {
        let lib = Library::new();
        let mine = clone_at("mine", Some("git@github.com:me/mine.git"));
        commit(&mine, "x.txt");
        let theirs = clone_at("theirs", Some("https://github.com/them/theirs.git"));
        commit(&theirs, "x.txt");
        sync_repo_skills_unlocked(&lib.store).unwrap();
        assert!(!is_others_repo(&lib.store, "theirs"), "no accounts set");

        lib.store.set_setting(MY_GIT_ACCOUNTS_KEY, "me").unwrap();
        assert!(!is_others_repo(&lib.store, "mine"));
        assert!(is_others_repo(&lib.store, "theirs"));
        assert!(!is_others_repo(&lib.store, "nowhere"));
    }

    #[test]
    fn relinking_is_refused_unless_it_is_the_same_repository_and_really_moved() {
        let lib = Library::new();
        let (ios, skill, id) = recorded_repo_skill(&lib);
        let err = relink_repo(&lib.store, "skills-ios", "skills-ios").unwrap_err();
        assert!(err.message.contains("still in the library"), "{err}");

        fs::rename(&ios, lib.base.join("away")).unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();
        let other = clone_at("other", None);
        commit(&other, "x.txt");
        fs::create_dir_all(central_repo::skills_dir().join("plain")).unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();

        let err = relink_repo(&lib.store, "skills-ios", "other").unwrap_err();
        assert!(err.message.contains("different repository"), "{err}");
        let err = relink_repo(&lib.store, "skills-ios", "plain").unwrap_err();
        assert!(err.message.contains("not a git repository"), "{err}");
        let record = lib.store.get_skill_by_id(&id).unwrap().unwrap();
        assert_eq!(record.central_path, skill.to_string_lossy());
        assert_eq!(record.status, STATUS_REPO_MISSING);
    }

    #[test]
    fn relinking_is_refused_when_nothing_tells_the_repositories_apart() {
        let lib = Library::new();
        // No commit and no remote: no identity to compare.
        let bare = clone_at("scratch", None);
        write_skill(&bare.join("draft"), "draft");
        sync_repo_skills_unlocked(&lib.store).unwrap();
        fs::rename(&bare, central_repo::skills_dir().join("scratch-2")).unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();
        let err = relink_repo(&lib.store, "scratch", "scratch-2").unwrap_err();
        assert!(err.message.contains("Cannot tell"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn forgetting_a_vanished_clone_clears_its_records_and_links() {
        use std::os::unix::fs::symlink;
        let mut lib = Library::new();
        let (ios, skill, id) = recorded_repo_skill(&lib);
        let project_link = project_skills(&lib, "app").join("swiftui-review");
        symlink(&skill, &project_link).unwrap();

        fs::rename(&ios, lib.base.join("away")).unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(forget_repo(&lib.store, "skills-ios").unwrap(), 1);

        assert!(lib.store.get_skill_by_id(&id).unwrap().is_none());
        assert!(
            lib.store
                .get_skill_ids_for_scenario("p1")
                .unwrap()
                .is_empty()
        );
        assert!(
            fs::symlink_metadata(&project_link).is_err(),
            "dangling link removed"
        );
        assert!(list_repos().is_empty());
        lib.relaunch();
        assert!(lib.store.get_skill_by_id(&id).unwrap().is_none());
    }

    fn test_trash(lib: &Library) -> PathBuf {
        let trash = lib.base.join("Trash");
        fs::create_dir_all(&trash).unwrap();
        trash_bin::use_test_trash(Some(trash.clone()));
        trash
    }

    #[test]
    fn removing_a_clone_sends_it_to_the_trash_and_clears_its_records_and_links() {
        use std::os::unix::fs::symlink;
        let mut lib = Library::new();
        let trash = test_trash(&lib);
        let (ios, skill, id) = recorded_repo_skill(&lib);
        let project_link = project_skills(&lib, "app").join("swiftui-review");
        symlink(&skill, &project_link).unwrap();
        // Changes of mine go to the Trash with it.
        fs::write(skill.join("notes.md"), "mine\n").unwrap();
        let other = clone_at("other", None);
        write_skill(&other.join("keep"), "keep");
        commit_all(&other, "add keep");
        sync_repo_skills_unlocked(&lib.store).unwrap();

        assert_eq!(remove_repo(&lib.store, "skills-ios").unwrap(), 1);

        assert!(!ios.exists());
        assert_eq!(
            fs::read_to_string(trash.join("skills-ios/swiftui-review/notes.md")).unwrap(),
            "mine\n"
        );
        assert!(trash.join("skills-ios/.git").is_dir());
        assert!(lib.store.get_skill_by_id(&id).unwrap().is_none());
        assert!(
            lib.store
                .get_skill_ids_for_scenario("p1")
                .unwrap()
                .is_empty()
        );
        assert!(
            fs::symlink_metadata(&project_link).is_err(),
            "the link to it is gone"
        );
        let repos: Vec<String> = list_repos().into_iter().map(|r| r.rel_path).collect();
        assert_eq!(repos, vec!["other"], "not listed, not even as missing");
        assert!(lib.skill_at(&other.join("keep")).is_some());
        lib.relaunch();
        assert!(lib.store.get_skill_by_id(&id).unwrap().is_none());
    }

    #[test]
    fn only_a_clone_on_disk_in_the_library_can_be_removed() {
        let lib = Library::new();
        let trash = test_trash(&lib);
        let (ios, _skill, id) = recorded_repo_skill(&lib);
        let outside = lib.base.join("outside");
        fs::create_dir_all(outside.join(".git")).unwrap();

        for rel in ["nope", "../outside", "skills-ios/swiftui-review", ""] {
            let err = remove_repo(&lib.store, rel).unwrap_err();
            assert_eq!(err.kind, crate::core::error::ErrorKind::NotFound, "{rel:?}");
        }
        fs::rename(&ios, lib.base.join("away")).unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();
        let err = remove_repo(&lib.store, "skills-ios").unwrap_err();
        assert_eq!(
            err.kind,
            crate::core::error::ErrorKind::NotFound,
            "missing: forget it, {}",
            err.message
        );

        assert_eq!(fs::read_dir(&trash).unwrap().count(), 0);
        assert!(outside.join(".git").is_dir());
        assert!(lib.store.get_skill_by_id(&id).unwrap().is_some());
    }

    #[test]
    fn a_clone_the_trash_refuses_stays_with_its_records() {
        let lib = Library::new();
        trash_bin::use_test_trash(None);
        let (ios, skill, id) = recorded_repo_skill(&lib);

        assert!(remove_repo(&lib.store, "skills-ios").is_err());

        assert!(skill.join("SKILL.md").is_file());
        assert!(lib.store.get_skill_by_id(&id).unwrap().is_some());
        assert_eq!(
            list_repos()
                .into_iter()
                .map(|r| r.rel_path)
                .collect::<Vec<_>>(),
            vec!["skills-ios"]
        );
        assert!(ios.join(".git").is_dir());
    }

    #[test]
    fn hidden_skills_are_listed_with_the_branches_and_tags_that_have_them() {
        let lib = Library::new();
        let (ios, _skill, id) = skill_only_on_dev(&lib);
        let repo = git2::Repository::open(&ios).unwrap();
        let dev = repo
            .find_branch("dev", git2::BranchType::Local)
            .unwrap()
            .get()
            .peel_to_commit()
            .unwrap();
        repo.reference("refs/remotes/origin/feature", dev.id(), false, "test")
            .unwrap();
        repo.reference_symbolic(
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/feature",
            false,
            "test",
        )
        .unwrap();
        repo.tag_lightweight("v1.0", dev.as_object(), false)
            .unwrap();
        // A skill that is on disk is not listed.
        let shown = ios.join("shown");
        write_skill(&shown, "shown");
        commit_all(&ios, "add shown");
        sync_repo_skills_unlocked(&lib.store).unwrap();

        let hidden = list_hidden(&lib.store).unwrap();
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[0].id, id);
        assert_eq!(
            (hidden[0].repo.as_str(), hidden[0].path.as_str()),
            ("skills-ios", "new-skill")
        );
        assert_eq!(hidden[0].error, None);
        let mut refs: Vec<(&str, &str)> = hidden[0]
            .refs
            .iter()
            .map(|r| (r.kind, r.name.as_str()))
            .collect();
        refs.sort();
        assert_eq!(
            refs,
            vec![
                ("branch", "dev"),
                ("remote", "origin/feature"),
                ("tag", "v1.0")
            ],
            "origin/HEAD is not listed twice"
        );

        // A detached HEAD that has it is named as such.
        repo.set_head_detached(dev.id()).unwrap();
        for name in [
            "refs/heads/dev",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/feature",
            "refs/tags/v1.0",
        ] {
            repo.find_reference(name).unwrap().delete().unwrap();
        }
        let hidden = list_hidden(&lib.store).unwrap();
        assert_eq!(
            hidden[0].refs,
            vec![SkillRef {
                kind: "head",
                name: String::new()
            }]
        );
    }

    #[test]
    fn a_hidden_skill_on_the_checked_out_branch_is_named_by_the_branch_only() {
        let lib = Library::new();
        // Deleted from disk, not yet committed: main still has it.
        let (_ios, skill, _id) = recorded_repo_skill(&lib);
        fs::remove_dir_all(&skill).unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();
        let hidden = list_hidden(&lib.store).unwrap();
        assert_eq!(
            hidden[0].refs,
            vec![SkillRef {
                kind: "branch",
                name: "main".to_string()
            }]
        );
    }

    #[test]
    fn a_hidden_skill_whose_branches_cannot_be_read_says_so() {
        let lib = Library::new();
        let (ios, _skill, _id) = skill_only_on_dev(&lib);
        fs::write(ios.join(".git/refs/heads/dev"), "not a commit id\n").unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();
        let hidden = list_hidden(&lib.store).unwrap();
        assert!(hidden[0].refs.is_empty());
        assert!(
            hidden[0]
                .error
                .as_deref()
                .unwrap()
                .contains("refs/heads/dev"),
            "{hidden:?}"
        );
    }

    #[test]
    fn a_known_repos_file_from_before_the_identity_still_reads() {
        let _lib = Library::new();
        fs::create_dir_all(sync_metadata::metadata_dir()).unwrap();
        fs::write(
            known_repos_path(),
            r#"{"schema_version":1,"repos":[{"rel_path":"skills-ios","origin_url":null,"branch":"main"}]}"#,
        )
        .unwrap();
        let repos = list_repos();
        assert_eq!(repos.len(), 1);
        assert_eq!(repos[0].rel_path, "skills-ios");
        assert_eq!(known_root("skills-ios"), None);
    }
}

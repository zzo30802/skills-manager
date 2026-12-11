//! Following the authors of the skills moved into the user's own repos: what
//! the author changed in a skill since the copy was taken, and which skills
//! the author added next to it. Only reminds; nothing in the user's repos is
//! changed.
//!
//! The author's repository is kept in a bare repository of the app's own
//! (`cache/sources`), seeded from the trial clone when there still is one, so
//! following keeps working after the trial clone is removed. It is fetched at
//! the times the clones are (`repo_fetch`) and is never checked out.
//!
//! What the user has looked at, and the skills no longer followed, are kept
//! in the app's settings, not in the repos.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::central_repo;
use super::git_command::git_command;
use super::repo_fetch::{self, FetchRecord};
use super::repo_library;
use super::repo_skill_diff;
use super::repo_status::{git, git_in};
use super::skill_calls;
use super::skill_metadata;
use super::skill_sources::{self, SourceEntry, SourcesFile, url_key};
use super::skill_store::SkillStore;

const FETCH_STATE_SETTING: &str = "source_fetch_state";
const TRACKING_SETTING: &str = "source_tracking";
/// The remote's HEAD, for skills taken on no branch.
const HEAD_REF: &str = "refs/source-head";
const MARKERS: &[&str] = &["SKILL.md", "skill.md"];
/// Instruction files larger than this are not read for calls.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

pub fn cache_root() -> PathBuf {
    central_repo::cache_dir().join("sources")
}

/// The cache of the author's repository with [`url_key`] `key`.
fn cache_path(key: &str) -> PathBuf {
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    let hash = format!("{:x}", hasher.finalize());
    cache_root().join(format!("{}.git", &hash[..16]))
}

fn is_cache(path: &Path) -> bool {
    path.join("HEAD").is_file() && path.join("objects").is_dir()
}

// ---------------------------------------------------------------------------
// Fetching

/// By the author's repository's [`url_key`].
pub type SourceFetchState = BTreeMap<String, FetchRecord>;

pub fn read_fetch_state(store: &SkillStore) -> SourceFetchState {
    store
        .get_setting(FETCH_STATE_SETTING)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// The sources files of the clones on disk that have one, by the clone's
/// path relative to the skills directory.
fn library_sources(library: &Path) -> Vec<(String, PathBuf, Result<SourcesFile>)> {
    repo_library::list_repos()
        .into_iter()
        .filter(|repo| !repo.missing)
        .filter_map(|repo| {
            let root = library.join(&repo.rel_path);
            skill_sources::sources_path(&root).exists().then(|| {
                let file = skill_sources::read(&root);
                (repo.rel_path, root, file)
            })
        })
        .collect()
}

/// An author's repository to keep a cache of.
struct Author {
    url: String,
    /// Some skill was taken on no branch: the remote's HEAD is fetched too.
    needs_head: bool,
}

fn authors(library: &Path) -> BTreeMap<String, Author> {
    let mut out: BTreeMap<String, Author> = BTreeMap::new();
    for (_, _, file) in library_sources(library) {
        let Ok(file) = file else {
            continue;
        };
        for entry in file.skills {
            let author = out.entry(url_key(&entry.source.url)).or_insert(Author {
                url: entry.source.url.clone(),
                needs_head: false,
            });
            author.needs_head |= entry.source.branch.is_none();
        }
    }
    out
}

/// The remotes of the clone at `root`: (name, URL).
fn remotes_of(root: &Path) -> Vec<(String, String)> {
    let Ok(out) = git(root, &["config", "--get-regexp", r"^remote\..*\.url$"]) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out)
        .lines()
        .filter_map(|line| {
            let (key, url) = line.split_once(' ')?;
            let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
            Some((name.to_string(), url.to_string()))
        })
        .collect()
}

/// Copy what a clone in the library has fetched of the author's repository
/// `key` into the cache at `cache`. Only reads the clone. Whether one did.
fn seed_from_library(cache: &Path, key: &str, timeout: Duration) -> bool {
    let library = central_repo::skills_dir();
    for repo in repo_library::list_repos() {
        if repo.missing {
            continue;
        }
        let root = library.join(&repo.rel_path);
        for (name, url) in remotes_of(&root) {
            if url_key(&url) != key {
                continue;
            }
            let mut cmd = repo_fetch::git_for_fetch(cache, None);
            cmd.args([
                "fetch",
                "--quiet",
                "--no-write-fetch-head",
                "--no-recurse-submodules",
                "--",
            ])
            .arg(&root)
            .arg(format!("+refs/remotes/{name}/*:refs/remotes/origin/*"))
            // The commit the clone is on, which a skill taken from a branch
            // tracking nothing was recorded at.
            .arg("+HEAD:refs/seed-head");
            match repo_fetch::run_fetch(cmd, timeout) {
                Ok(()) => return true,
                Err(err) => log::warn!("source cache: cannot seed from {}: {err:#}", repo.rel_path),
            }
        }
    }
    false
}

fn fetch_cache(
    cache: &Path,
    needs_head: bool,
    proxy: Option<&str>,
    timeout: Duration,
) -> Result<()> {
    let mut cmd = repo_fetch::git_for_fetch(cache, proxy);
    cmd.args([
        "fetch",
        "--quiet",
        "--no-write-fetch-head",
        "--no-recurse-submodules",
        "--prune",
        "--",
        "origin",
        "+refs/heads/*:refs/remotes/origin/*",
    ]);
    if needs_head {
        cmd.arg(format!("+HEAD:{HEAD_REF}"));
    }
    repo_fetch::run_fetch(cmd, timeout)
}

/// A new cache for `author`: seeded from a clone in the library when one has
/// the repository, then fetched. Kept when either worked; the error is the
/// fetch's.
fn create_cache(
    key: &str,
    author: &Author,
    cache: &Path,
    proxy: Option<&str>,
    timeout: Duration,
) -> Result<()> {
    std::fs::create_dir_all(cache_root())?;
    let tmp = cache_root().join(format!(".tmp-{}", uuid::Uuid::new_v4()));
    let out = git_command()
        .args(["init", "--bare", "--quiet", "--template="])
        .arg(&tmp)
        .stdin(Stdio::null())
        .output()
        .context("Failed to run git")?;
    if !out.status.success() {
        let _ = std::fs::remove_dir_all(&tmp);
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let made = (|| -> Result<()> {
        git(&tmp, &["config", "remote.origin.url", &author.url])?;
        let seeded = seed_from_library(&tmp, key, timeout);
        let fetched = fetch_cache(&tmp, author.needs_head, proxy, timeout);
        if !seeded && fetched.is_err() {
            return fetched;
        }
        std::fs::rename(&tmp, cache)?;
        fetched
    })();
    if tmp.exists() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    made
}

fn fetch_author(key: &str, author: &Author, proxy: Option<&str>, timeout: Duration) -> Result<()> {
    let cache = cache_path(key);
    if !is_cache(&cache) {
        return create_cache(key, author, &cache, proxy, timeout);
    }
    let url = git(&cache, &["config", "--get", "remote.origin.url"]).unwrap_or_default();
    if String::from_utf8_lossy(&url).trim() != author.url {
        git(&cache, &["config", "remote.origin.url", &author.url])?;
    }
    fetch_cache(&cache, author.needs_head, proxy, timeout)
}

static FETCHING: Mutex<()> = Mutex::new(());

/// Fetch the authors' repositories of the skills recorded in the clones'
/// sources files, at the same time, as [`repo_fetch::fetch_all`] does the
/// clones. Returns whether any was tried.
pub fn fetch_sources(store: &SkillStore, force: bool) -> Result<bool> {
    fetch_sources_within(store, force, repo_fetch::FETCH_TIMEOUT)
}

fn fetch_sources_within(store: &SkillStore, force: bool, timeout: Duration) -> Result<bool> {
    let _running = FETCHING.lock().unwrap_or_else(|e| e.into_inner());
    let authors = authors(&central_repo::skills_dir());
    let proxy = store.proxy_url();
    let before = read_fetch_state(store);
    let now = chrono::Utc::now().timestamp_millis();

    let results: Vec<(String, Result<()>)> = std::thread::scope(|scope| {
        let running: Vec<_> = authors
            .iter()
            .filter(|(key, _)| force || repo_fetch::is_due(before.get(*key), now))
            .map(|(key, author)| {
                let proxy = proxy.as_deref();
                (
                    key.clone(),
                    scope.spawn(move || fetch_author(key, author, proxy, timeout)),
                )
            })
            .collect();
        running
            .into_iter()
            .map(|(key, thread)| {
                let result = thread
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("git fetch stopped unexpectedly")));
                (key, result)
            })
            .collect()
    });

    let mut state: SourceFetchState = before
        .iter()
        .filter(|(key, _)| authors.contains_key(*key))
        .map(|(key, record)| (key.clone(), record.clone()))
        .collect();
    let tried = !results.is_empty();
    let done = chrono::Utc::now().timestamp_millis();
    for (key, result) in results {
        let last_success = before.get(&key).and_then(|record| record.succeeded_at);
        let (succeeded_at, error) = match result {
            Ok(()) => (Some(done), None),
            Err(err) => (last_success, Some(format!("{err:#}"))),
        };
        state.insert(
            key,
            FetchRecord {
                attempted_at: done,
                succeeded_at,
                error,
            },
        );
    }
    if state != before {
        store.set_setting(FETCH_STATE_SETTING, &serde_json::to_string(&state)?)?;
    }
    Ok(tried)
}

// ---------------------------------------------------------------------------
// What the user has looked at

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct TrackingState {
    /// Tracked skill key → the fingerprint of the change last looked at.
    #[serde(default)]
    seen_changes: BTreeMap<String, String>,
    /// New skill keys looked at.
    #[serde(default)]
    seen_new: BTreeSet<String>,
    /// Tracked skill keys no longer followed.
    #[serde(default)]
    untracked: BTreeSet<String>,
}

static STATE_WRITE: Mutex<()> = Mutex::new(());

fn read_tracking(store: &SkillStore) -> TrackingState {
    store
        .get_setting(TRACKING_SETTING)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn update_tracking(store: &SkillStore, change: impl FnOnce(&mut TrackingState)) -> Result<()> {
    let _writing = STATE_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = read_tracking(store);
    change(&mut state);
    store.set_setting(TRACKING_SETTING, &serde_json::to_string(&state)?)
}

/// A change the user has looked at: a tracked skill's key and the
/// fingerprint the report gave it.
#[derive(Debug, Clone, Deserialize)]
pub struct SeenChange {
    pub key: String,
    pub fingerprint: String,
}

/// Stop reminding of these changes and new skills until the author changes
/// them again.
pub fn mark_seen(store: &SkillStore, changes: &[SeenChange], new_skills: &[String]) -> Result<()> {
    update_tracking(store, |state| {
        for change in changes {
            state
                .seen_changes
                .insert(change.key.clone(), change.fingerprint.clone());
        }
        state.seen_new.extend(new_skills.iter().cloned());
    })
}

/// Follow the skill with `key` again, or no longer.
pub fn set_tracked(store: &SkillStore, key: &str, tracked: bool) -> Result<()> {
    update_tracking(store, |state| {
        if tracked {
            state.untracked.remove(key);
        } else {
            state.untracked.insert(key.to_string());
        }
    })
}

// ---------------------------------------------------------------------------
// Reading the cache

/// `rev` as a commit, when the cache has it.
fn commit_of(cache: &Path, rev: &str) -> Option<String> {
    let out = git(
        cache,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{rev}^{{commit}}"),
        ],
    )
    .ok()?;
    let sha = String::from_utf8_lossy(&out).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

/// `rev:path`, `/`-separated; `""` for the root.
fn at(rev: &str, path: &str) -> String {
    format!("{rev}:{path}")
}

fn join(parent: &str, child: &str) -> String {
    if parent.is_empty() {
        child.to_string()
    } else {
        format!("{parent}/{child}")
    }
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

/// One object of `cat-file --batch-check`: type, size.
type Checked = Option<(String, u64)>;

/// Run `cat-file --batch` or `--batch-check` for `specs`.
fn cat_file(cache: &Path, mode: &str, specs: &[String]) -> Result<Vec<u8>> {
    let mut child = git_in(cache)
        .args(["cat-file", mode])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("Failed to run git")?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let input: String = specs.iter().map(|spec| format!("{spec}\n")).collect();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let out = child.wait_with_output().context("Failed to run git")?;
    let _ = writer.join();
    if !out.status.success() {
        bail!("git cat-file failed ({})", out.status);
    }
    Ok(out.stdout)
}

/// The header of an object in `cat-file` output; `None` for one missing.
fn parse_header(line: &[u8]) -> Checked {
    let line = String::from_utf8_lossy(line);
    let parts: Vec<&str> = line.split(' ').collect();
    match parts[..] {
        [sha, kind, size] if sha.chars().all(|c| c.is_ascii_hexdigit()) => {
            Some((kind.to_string(), size.parse().ok()?))
        }
        _ => None,
    }
}

/// Type and size of each of `specs`. A spec with a newline cannot be asked.
fn batch_check(cache: &Path, specs: &[String]) -> Result<Vec<Checked>> {
    let asked: Vec<String> = specs
        .iter()
        .filter(|s| !s.contains('\n'))
        .cloned()
        .collect();
    let out = cat_file(cache, "--batch-check", &asked)?;
    let mut lines = out.split(|b| *b == b'\n');
    Ok(specs
        .iter()
        .map(|spec| {
            if spec.contains('\n') {
                return None;
            }
            parse_header(lines.next().unwrap_or_default())
        })
        .collect())
}

/// The contents of each of `specs` that is a blob.
fn batch_read(cache: &Path, specs: &[String]) -> Result<Vec<Option<Vec<u8>>>> {
    let asked: Vec<String> = specs
        .iter()
        .filter(|s| !s.contains('\n'))
        .cloned()
        .collect();
    let out = cat_file(cache, "--batch", &asked)?;
    let mut rest = &out[..];
    let mut read = Vec::new();
    for spec in specs {
        if spec.contains('\n') {
            read.push(None);
            continue;
        }
        let end = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
        let header = parse_header(&rest[..end]);
        rest = rest.get(end + 1..).unwrap_or_default();
        match header {
            Some((kind, size)) => {
                let size = size as usize;
                let body = rest.get(..size).unwrap_or(rest).to_vec();
                rest = rest.get(size + 1..).unwrap_or_default();
                read.push((kind == "blob").then_some(body));
            }
            None => read.push(None),
        }
    }
    Ok(read)
}

/// The tree of the skill at `path` in `rev`, when there is a skill there.
fn skill_tree(cache: &Path, rev: &str, path: &str) -> Result<Option<String>> {
    let specs: Vec<String> = MARKERS
        .iter()
        .map(|marker| at(rev, &join(path, marker)))
        .collect();
    let found = batch_check(cache, &specs)?;
    if !found
        .iter()
        .any(|object| object.as_ref().is_some_and(|(kind, _)| kind == "blob"))
    {
        return Ok(None);
    }
    let tree = git(cache, &["rev-parse", "--verify", "--quiet", &at(rev, path)])?;
    Ok(Some(String::from_utf8_lossy(&tree).trim().to_string()))
}

/// The skills directly inside `parent` in `rev`: folder name → its marker.
fn skills_in(cache: &Path, rev: &str, parent: &str) -> Result<BTreeMap<String, String>> {
    let Ok(out) = git(cache, &["ls-tree", "-z", &at(rev, parent)]) else {
        // No such folder there.
        return Ok(BTreeMap::new());
    };
    let folders: Vec<String> = out
        .split(|b| *b == 0)
        .filter_map(|record| {
            let record = String::from_utf8_lossy(record);
            let (meta, name) = record.split_once('\t')?;
            meta.contains(" tree ").then(|| name.to_string())
        })
        .collect();
    let specs: Vec<(String, String)> = folders
        .iter()
        .flat_map(|folder| {
            MARKERS
                .iter()
                .map(move |marker| (folder.clone(), join(&join(parent, folder), marker)))
        })
        .collect();
    let asked: Vec<String> = specs.iter().map(|(_, path)| at(rev, path)).collect();
    let mut skills = BTreeMap::new();
    for ((folder, marker), found) in specs.into_iter().zip(batch_check(cache, &asked)?) {
        if found.is_some_and(|(kind, _)| kind == "blob") {
            skills.entry(folder).or_insert(marker);
        }
    }
    Ok(skills)
}

/// The files changed in `path` between `from` and `to`.
fn changed_files(cache: &Path, from: &str, to: &str, path: &str) -> Result<usize> {
    let mut args = vec![
        "diff".to_string(),
        "--name-only".to_string(),
        "-z".to_string(),
        "--no-renames".to_string(),
        "--no-ext-diff".to_string(),
        from.to_string(),
        to.to_string(),
        "--".to_string(),
    ];
    if !path.is_empty() {
        args.push(format!(":(top,literal){path}"));
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = git(cache, &args)?;
    Ok(out.split(|b| *b == 0).filter(|p| !p.is_empty()).count())
}

/// Where the skill at `path` moved to between `from` and `to`: the folder
/// git sees its `SKILL.md` renamed into, else the one most of its other
/// files were renamed into, else a skill new next to it with the same name.
fn renamed_to(cache: &Path, from: &str, to: &str, path: &str) -> Result<Option<String>> {
    let out = git(
        cache,
        &[
            "diff",
            "-z",
            "--name-status",
            "-M",
            "--diff-filter=R",
            "--no-ext-diff",
            from,
            to,
        ],
    )?;
    let prefix = format!("{path}/");
    let mut folders: BTreeMap<String, usize> = BTreeMap::new();
    let mut fields = out.split(|b| *b == 0).filter(|f| !f.is_empty());
    while let (Some(_status), Some(old), Some(new)) = (fields.next(), fields.next(), fields.next())
    {
        let (old, new) = (String::from_utf8_lossy(old), String::from_utf8_lossy(new));
        let Some(rel) = old.strip_prefix(&prefix) else {
            continue;
        };
        let Some(folder) = new.strip_suffix(rel).and_then(|f| f.strip_suffix('/')) else {
            continue;
        };
        if folder == path {
            continue;
        }
        if MARKERS.contains(&rel) {
            return Ok(Some(folder.to_string()));
        }
        *folders.entry(folder.to_string()).or_default() += 1;
    }
    let mut by_count: Vec<(String, usize)> = folders.into_iter().collect();
    by_count.sort_by_key(|a| std::cmp::Reverse(a.1));
    for (folder, _) in by_count {
        if skill_tree(cache, to, &folder)?.is_some() {
            return Ok(Some(folder));
        }
    }

    // By name, among the skills new next to it.
    let parent = parent_of(path);
    let folder = path.rsplit('/').next().unwrap_or(path);
    let before = skills_in(cache, from, parent)?;
    let Some(marker) = before.get(folder) else {
        return Ok(None);
    };
    let after = skills_in(cache, to, parent)?;
    let added: Vec<(&String, &String)> = after
        .iter()
        .filter(|(f, _)| !before.contains_key(*f))
        .collect();
    if added.is_empty() {
        return Ok(None);
    }
    let mut specs = vec![at(from, marker)];
    specs.extend(added.iter().map(|(_, m)| at(to, m)));
    let bodies = batch_read(cache, &specs)?;
    let name = |i: usize, folder: &str| skill_name(bodies[i].as_deref(), folder).to_lowercase();
    let old_name = name(0, folder);
    Ok(added
        .iter()
        .enumerate()
        .find(|(i, (f, _))| name(i + 1, f) == old_name)
        .map(|(_, (f, _))| join(parent, f)))
}

// ---------------------------------------------------------------------------
// The report

/// What the author did to a skill since the copy was taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceChange {
    Unchanged,
    Changed {
        files: usize,
    },
    /// Moved to another folder; `to` is in the author's repository.
    Renamed {
        to: String,
    },
    Removed,
    /// The author's repository has not been fetched yet.
    NotFetched,
    /// The commit the copy was taken from is not in the author's repository
    /// (history rewritten, or never fetched).
    MissingSource,
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrackedSkill {
    /// The copy's folder in the user's repo.
    pub path: String,
    /// `{repo}/{path}`: what "no longer follow" is kept by.
    pub key: String,
    pub skill_id: Option<String>,
    /// The skill's folder in the author's repository when it was taken.
    pub author_path: String,
    pub change: SourceChange,
    /// What "looked at" records for this change; `None` when there is
    /// nothing to look at.
    pub fingerprint: Option<String>,
    pub seen: bool,
    pub tracked: bool,
}

/// A skill the author added next to the ones taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewSkill {
    /// In the author's repository.
    pub path: String,
    pub name: String,
    /// The copies (paths in the user's repo) whose author's latest version
    /// names it as `/name`.
    pub called_by: Vec<String>,
    /// What "looked at" records.
    pub key: String,
    pub seen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthorUpdates {
    pub url: String,
    pub branch: Option<String>,
    /// The author's latest commit, as of the last fetch.
    pub latest: Option<String>,
    pub fetched_at: Option<i64>,
    pub fetch_error: Option<String>,
    pub skills: Vec<TrackedSkill>,
    pub new_skills: Vec<NewSkill>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoSourceUpdates {
    /// The user's repo, relative to the skills directory.
    pub repo: String,
    /// The sources file cannot be read.
    pub error: Option<String>,
    pub authors: Vec<AuthorUpdates>,
}

/// The change to the skill at `path` from `source` to `latest`, and its
/// fingerprint.
fn change_of(
    cache: &Path,
    source: &str,
    latest: &str,
    path: &str,
) -> (SourceChange, Option<String>) {
    let read = || -> Result<(SourceChange, Option<String>)> {
        if commit_of(cache, source).is_none() {
            return Ok((SourceChange::MissingSource, None));
        }
        let files = changed_files(cache, source, latest, path)?;
        if files == 0 {
            return Ok((SourceChange::Unchanged, None));
        }
        if let Some(tree) = skill_tree(cache, latest, path)? {
            return Ok((
                SourceChange::Changed { files },
                Some(format!("changed:{tree}")),
            ));
        }
        if !path.is_empty() {
            if let Some(to) = renamed_to(cache, source, latest, path)? {
                if let Some(tree) = skill_tree(cache, latest, &to)? {
                    let fingerprint = format!("renamed:{to}:{tree}");
                    return Ok((SourceChange::Renamed { to }, Some(fingerprint)));
                }
            }
        }
        Ok((SourceChange::Removed, Some("removed".to_string())))
    };
    read().unwrap_or_else(|err| {
        (
            SourceChange::Error {
                message: format!("{err:#}"),
            },
            None,
        )
    })
}

/// The lowercased names that the instruction files of the skill at `path`
/// in `rev` call, as `/name`.
fn calls_in(cache: &Path, rev: &str, path: &str) -> Result<HashSet<String>> {
    let out = git(
        cache,
        &["ls-tree", "-r", "-z", "--name-only", &at(rev, path)],
    )?;
    let files: Vec<String> = out
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect();
    // A skill inside the skill is content of its own.
    let nested: Vec<String> = files
        .iter()
        .filter_map(|file| {
            let (dir, name) = file.rsplit_once('/')?;
            MARKERS.contains(&name).then(|| format!("{dir}/"))
        })
        .collect();
    let read: Vec<String> = files
        .into_iter()
        .filter(|file| skill_calls::is_instruction_path(file))
        .filter(|file| !nested.iter().any(|dir| file.starts_with(dir)))
        .map(|file| at(rev, &join(path, &file)))
        .collect();
    let small: Vec<String> = read
        .iter()
        .zip(batch_check(cache, &read)?)
        .filter(|(_, found)| {
            found
                .as_ref()
                .is_some_and(|(_, size)| *size <= MAX_FILE_BYTES)
        })
        .map(|(spec, _)| spec.clone())
        .collect();
    let mut names = HashSet::new();
    for body in batch_read(cache, &small)?.into_iter().flatten() {
        names.extend(skill_calls::called_names(&String::from_utf8_lossy(&body)));
    }
    Ok(names)
}

/// The `name` in a `SKILL.md`, else the folder's name.
fn skill_name(body: Option<&[u8]>, folder: &str) -> String {
    body.and_then(|body| skill_metadata::parse_frontmatter(&String::from_utf8_lossy(body)).name)
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| folder.to_string())
}

struct Group<'a> {
    repo: &'a str,
    key: &'a str,
    url: &'a str,
    branch: Option<&'a str>,
    entries: Vec<&'a SourceEntry>,
}

fn new_skill_key(repo: &str, author: &str, path: &str) -> String {
    format!("{repo}:{author}:{path}")
}

fn author_updates(
    group: Group<'_>,
    library: &Path,
    tracking: &TrackingState,
    fetches: &SourceFetchState,
    taken: &HashSet<(String, String)>,
    ids: &HashMap<PathBuf, String>,
) -> AuthorUpdates {
    let fetch = fetches.get(group.key);
    let cache = cache_path(group.key);
    let latest = is_cache(&cache)
        .then(|| {
            let latest_ref = match group.branch {
                Some(branch) => format!("refs/remotes/origin/{branch}"),
                None => HEAD_REF.to_string(),
            };
            commit_of(&cache, &latest_ref)
        })
        .flatten();

    let mut skills = Vec::new();
    // Taken from the author → where it is now, for the tracked ones.
    let mut now_at: Vec<(&SourceEntry, String)> = Vec::new();
    for entry in &group.entries {
        let key = format!("{}/{}", group.repo, entry.path);
        let tracked = !tracking.untracked.contains(&key);
        let (change, fingerprint) = match &latest {
            Some(latest) => change_of(&cache, &entry.source.commit, latest, &entry.source.path),
            None => (SourceChange::NotFetched, None),
        };
        if tracked {
            match &change {
                SourceChange::Unchanged | SourceChange::Changed { .. } => {
                    now_at.push((entry, entry.source.path.clone()));
                }
                SourceChange::Renamed { to } => now_at.push((entry, to.clone())),
                _ => {}
            }
        }
        let seen = fingerprint
            .as_ref()
            .is_some_and(|f| tracking.seen_changes.get(&key) == Some(f));
        skills.push(TrackedSkill {
            path: entry.path.clone(),
            skill_id: ids
                .get(&library.join(group.repo).join(&entry.path))
                .cloned(),
            key,
            author_path: entry.source.path.clone(),
            change,
            fingerprint,
            seen,
            tracked,
        });
    }

    let new_skills = match &latest {
        Some(latest) => new_skills(&group, &cache, latest, &now_at, tracking, taken)
            .unwrap_or_else(|err| {
                log::warn!("source tracking: new skills of {}: {err:#}", group.url);
                Vec::new()
            }),
        None => Vec::new(),
    };

    AuthorUpdates {
        url: group.url.to_string(),
        branch: group.branch.map(str::to_string),
        latest,
        fetched_at: fetch.and_then(|f| f.succeeded_at),
        fetch_error: fetch.and_then(|f| f.error.clone()),
        skills,
        new_skills,
    }
}

/// The skills the author added in the folders the tracked skills were taken
/// from: not there when any of them was taken, not taken into any repo, and
/// not where a taken skill was renamed to.
fn new_skills(
    group: &Group<'_>,
    cache: &Path,
    latest: &str,
    now_at: &[(&SourceEntry, String)],
    tracking: &TrackingState,
    taken: &HashSet<(String, String)>,
) -> Result<Vec<NewSkill>> {
    let mut parents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (entry, _) in now_at {
        if !entry.source.path.is_empty() {
            parents
                .entry(parent_of(&entry.source.path))
                .or_default()
                .push(&entry.source.commit);
        }
    }
    let renamed: HashSet<&str> = now_at.iter().map(|(_, at)| at.as_str()).collect();

    let mut found: Vec<(String, String)> = Vec::new();
    for (parent, commits) in parents {
        let mut before: HashSet<String> = HashSet::new();
        for commit in commits {
            before.extend(skills_in(cache, commit, parent)?.into_keys());
        }
        for (folder, marker) in skills_in(cache, latest, parent)? {
            let path = join(parent, &folder);
            let is_taken = taken.contains(&(group.key.to_string(), path.clone()));
            if !before.contains(&folder) && !is_taken && !renamed.contains(path.as_str()) {
                found.push((path, marker));
            }
        }
    }
    if found.is_empty() {
        return Ok(Vec::new());
    }

    let mut calls: HashMap<String, Vec<String>> = HashMap::new();
    for (entry, at_path) in now_at {
        for name in calls_in(cache, latest, at_path)? {
            calls.entry(name).or_default().push(entry.path.clone());
        }
    }
    let markers: Vec<String> = found.iter().map(|(_, m)| at(latest, m)).collect();
    let bodies = batch_read(cache, &markers)?;
    Ok(found
        .into_iter()
        .zip(bodies)
        .map(|((path, _), body)| {
            let folder = path.rsplit('/').next().unwrap_or(&path).to_string();
            let name = skill_name(body.as_deref(), &folder);
            let mut called_by: Vec<String> = [folder.to_lowercase(), name.to_lowercase()]
                .iter()
                .flat_map(|n| calls.get(n).cloned().unwrap_or_default())
                .collect();
            called_by.sort();
            called_by.dedup();
            let key = new_skill_key(group.repo, group.key, &path);
            NewSkill {
                seen: tracking.seen_new.contains(&key),
                path,
                name,
                called_by,
                key,
            }
        })
        .collect())
}

/// For every clone with a sources file: what the authors of its skills did
/// since they were taken. Read-only, from the caches as last fetched.
pub fn list_updates(store: &SkillStore) -> Vec<RepoSourceUpdates> {
    let library = central_repo::skills_dir();
    let sources = library_sources(&library);
    let tracking = read_tracking(store);
    let fetches = read_fetch_state(store);
    let roots: Vec<PathBuf> = sources.iter().map(|(_, root, _)| root.clone()).collect();
    let taken: HashSet<(String, String)> = skill_sources::moved_map(&library, &roots)
        .into_keys()
        .collect();
    let ids: HashMap<PathBuf, String> = store
        .get_all_skills()
        .unwrap_or_default()
        .into_iter()
        .map(|skill| (PathBuf::from(skill.central_path), skill.id))
        .collect();

    sources
        .iter()
        .map(|(repo, root, file)| {
            let file = match file {
                Ok(file) => file,
                Err(err) => {
                    return RepoSourceUpdates {
                        repo: repo.clone(),
                        error: Some(format!("{err:#}")),
                        authors: Vec::new(),
                    };
                }
            };
            // By author and branch, in the order first recorded.
            let mut groups: Vec<Group<'_>> = Vec::new();
            let keys: Vec<String> = file.skills.iter().map(|e| url_key(&e.source.url)).collect();
            for (entry, key) in file.skills.iter().zip(&keys) {
                // A copy the user deleted from the repo is not followed.
                if !skill_metadata::is_valid_skill_dir(&root.join(&entry.path)) {
                    continue;
                }
                let branch = entry.source.branch.as_deref();
                match groups
                    .iter_mut()
                    .find(|g| g.key == key && g.branch == branch)
                {
                    Some(group) => group.entries.push(entry),
                    None => groups.push(Group {
                        repo,
                        key,
                        url: &entry.source.url,
                        branch,
                        entries: vec![entry],
                    }),
                }
            }
            let authors = groups
                .into_iter()
                .map(|group| author_updates(group, &library, &tracking, &fetches, &taken, &ids))
                .collect();
            RepoSourceUpdates {
                repo: repo.clone(),
                error: None,
                authors,
            }
        })
        .collect()
}

/// A moved skill against its author's repository, for its detail.
#[derive(Debug)]
pub struct SourceDiff {
    pub url: String,
    pub fetched_at: Option<i64>,
    pub change: SourceChange,
    pub tracked: bool,
    /// The author's version when it was taken → the author's latest. `None`
    /// before the author's repository is fetched.
    pub author: Option<Result<repo_skill_diff::Changes, String>>,
    /// The author's latest → my files. `None` before the author's repository
    /// is fetched, or when the author deleted the skill.
    pub compare: Option<Result<repo_skill_diff::Changes, String>>,
}

/// The skill at `skill_dir` in the clone at `root` against its author's
/// repository, as last fetched; `None` when it was not moved in.
pub fn skill_source_diff(
    store: &SkillStore,
    root: &Path,
    skill_dir: &Path,
    limits: repo_skill_diff::Limits,
) -> Option<SourceDiff> {
    let rel = repo_library::rel_string(skill_dir, root)?;
    let file = match skill_sources::read(root) {
        Ok(file) => file,
        Err(err) => {
            log::warn!("source tracking: {err:#}");
            return None;
        }
    };
    let entry = file.skills.into_iter().find(|entry| entry.path == rel)?;
    let key = url_key(&entry.source.url);
    let fetch = read_fetch_state(store).remove(&key);
    let repo = repo_library::rel_string(root, &central_repo::skills_dir()).unwrap_or_default();
    let tracked = !read_tracking(store)
        .untracked
        .contains(&format!("{repo}/{rel}"));
    let cache = cache_path(&key);
    let latest = is_cache(&cache)
        .then(|| {
            let latest_ref = match &entry.source.branch {
                Some(branch) => format!("refs/remotes/origin/{branch}"),
                None => HEAD_REF.to_string(),
            };
            commit_of(&cache, &latest_ref)
        })
        .flatten();
    let source = &entry.source;
    let (change, author, compare) = match &latest {
        None => (SourceChange::NotFetched, None, None),
        Some(latest) => {
            let (change, _) = change_of(&cache, &source.commit, latest, &source.path);
            let from = at(&source.commit, &source.path);
            let read = |to: String| {
                repo_skill_diff::tree_changes(&cache, &from, &to, limits)
                    .map_err(|err| format!("{err:#}"))
            };
            let now_at = match &change {
                SourceChange::Renamed { to } => Some(to.clone()),
                SourceChange::Removed => None,
                _ => Some(source.path.clone()),
            };
            let author = match &change {
                SourceChange::MissingSource => Err(
                    "The commit the copy was taken from is not in the author's repository"
                        .to_string(),
                ),
                SourceChange::Error { message } => Err(message.clone()),
                SourceChange::Removed => repo_skill_diff::empty_tree(&cache)
                    .map_err(|err| format!("{err:#}"))
                    .and_then(read),
                _ => read(at(latest, now_at.as_deref().unwrap_or_default())),
            };
            let compare = now_at.map(|path| {
                repo_skill_diff::tree_against_files(&cache, &at(latest, &path), root, &rel, limits)
                    .map_err(|err| format!("{err:#}"))
            });
            (change, Some(author), compare)
        }
    };
    Some(SourceDiff {
        url: entry.source.url,
        fetched_at: fetch.and_then(|f| f.succeeded_at),
        change,
        tracked,
        author,
        compare,
    })
}

/// Where the author's versions of a skill moved in are read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorVersions {
    /// The author's repository.
    pub url: String,
    /// The app's copy of it.
    pub cache: PathBuf,
    /// The author's latest commit, as last fetched; `None` before the first
    /// fetch.
    pub latest: Option<String>,
    /// The commit the copy was taken from.
    pub taken: String,
    /// Where the skill is in the author's repository: where it was taken
    /// from, then where the author moved it to, if they did.
    pub paths: Vec<String>,
}

/// The author's side of the skill at `skill_dir` in the clone at `root`;
/// `None` when it was not moved in.
pub fn author_versions(root: &Path, skill_dir: &Path) -> Option<AuthorVersions> {
    let rel = repo_library::rel_string(skill_dir, root)?;
    let file = match skill_sources::read(root) {
        Ok(file) => file,
        Err(err) => {
            log::warn!("source tracking: {err:#}");
            return None;
        }
    };
    let source = file
        .skills
        .into_iter()
        .find(|entry| entry.path == rel)?
        .source;
    let cache = cache_path(&url_key(&source.url));
    let latest = is_cache(&cache)
        .then(|| {
            let latest_ref = match &source.branch {
                Some(branch) => format!("refs/remotes/origin/{branch}"),
                None => HEAD_REF.to_string(),
            };
            commit_of(&cache, &latest_ref)
        })
        .flatten();
    let mut paths = vec![source.path.clone()];
    if let Some(latest) = &latest {
        if let (SourceChange::Renamed { to }, _) =
            change_of(&cache, &source.commit, latest, &source.path)
        {
            paths.push(to);
        }
    }
    Some(AuthorVersions {
        url: source.url,
        cache,
        latest,
        taken: source.commit,
        paths,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::core::skill_sources::SkillSource;
    use std::fs;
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
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "git {args:?}: {err}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn skill_md(name: &str, body: &str) -> String {
        format!("---\nname: {name}\n---\n\n{body}\n")
    }

    struct Env {
        _lock: MutexGuard<'static, ()>,
        tmp: TempDir,
        store: SkillStore,
    }

    impl Drop for Env {
        fn drop(&mut self) {
            central_repo::set_test_base_dir_override(None);
        }
    }

    impl Env {
        /// An author's repository with the skills `a`, `b` and `c` in
        /// `skills/`, its trial clone `trial` and the user's repo `mine` in
        /// the library.
        fn new() -> Self {
            let lock = central_repo::test_base_dir_lock();
            let tmp = tempdir().unwrap();
            central_repo::set_test_base_dir_override(Some(tmp.path().join("base")));
            let library = central_repo::skills_dir();
            fs::create_dir_all(&library).unwrap();
            let store = SkillStore::new(&tmp.path().join("test.db")).unwrap();
            let env = Env {
                _lock: lock,
                tmp,
                store,
            };
            run(
                env.tmp.path(),
                &["init", "-q", "--bare", "-b", "main", "author.git"],
            );
            run(env.tmp.path(), &["clone", "-q", "author.git", "work"]);
            run(&env.work(), &["checkout", "-q", "-B", "main"]);
            env.author(&[
                ("skills/a/SKILL.md", Some(&skill_md("a", "Does a."))),
                ("skills/b/SKILL.md", Some(&skill_md("b", "Does b."))),
                ("skills/c/SKILL.md", Some(&skill_md("c", "Does c."))),
                ("skills/d/SKILL.md", Some(&skill_md("d", "Not taken."))),
            ]);
            run(
                &library,
                &["clone", "-q", env.remote().to_str().unwrap(), "trial"],
            );
            run(&library, &["init", "-q", "-b", "main", "mine"]);
            fs::write(library.join("mine/README.md"), "mine").unwrap();
            run(&library.join("mine"), &["add", "-A"]);
            run(&library.join("mine"), &["commit", "-q", "-m", "init"]);
            env
        }

        fn remote(&self) -> PathBuf {
            self.tmp.path().join("author.git")
        }

        fn work(&self) -> PathBuf {
            self.tmp.path().join("work")
        }

        fn mine(&self) -> PathBuf {
            central_repo::skills_dir().join("mine")
        }

        /// The author writes (or with `None` deletes) files and pushes.
        fn author(&self, files: &[(&str, Option<&str>)]) {
            let work = self.work();
            for (path, body) in files {
                let path = work.join(path);
                match body {
                    Some(body) => {
                        fs::create_dir_all(path.parent().unwrap()).unwrap();
                        fs::write(path, body).unwrap();
                    }
                    None => fs::remove_file(path).unwrap(),
                }
            }
            run(&work, &["add", "-A"]);
            run(&work, &["commit", "-q", "-m", "author"]);
            run(&work, &["push", "-q", "origin", "main"]);
        }

        fn author_mv(&self, from: &str, to: &str) {
            run(&self.work(), &["mv", from, to]);
            run(&self.work(), &["commit", "-q", "-m", "mv"]);
            run(&self.work(), &["push", "-q", "origin", "main"]);
        }

        /// Move the author's skill `name` into `mine/ios/<name>` as of the
        /// author's last commit.
        fn take(&self, name: &str) {
            let commit = run(&self.work(), &["rev-parse", "HEAD"]);
            let from = self.work().join("skills").join(name);
            let to = self.mine().join("ios").join(name);
            fs::create_dir_all(&to).unwrap();
            for file in fs::read_dir(&from).unwrap().flatten() {
                fs::copy(file.path(), to.join(file.file_name())).unwrap();
            }
            let mut file = skill_sources::read(&self.mine()).unwrap();
            file.put(SourceEntry {
                path: format!("ios/{name}"),
                source: SkillSource {
                    url: self.remote().to_string_lossy().into_owned(),
                    branch: Some("main".to_string()),
                    commit,
                    path: format!("skills/{name}"),
                },
            });
            skill_sources::write(&self.mine(), &file).unwrap();
            repo_library::sync_repo_skills_unlocked(&self.store).unwrap();
        }

        fn fetch(&self) -> bool {
            fetch_sources(&self.store, true).unwrap()
        }

        fn report(&self) -> AuthorUpdates {
            let repos = list_updates(&self.store);
            let mine = repos.into_iter().find(|r| r.repo == "mine").unwrap();
            assert_eq!(mine.error, None);
            assert_eq!(mine.authors.len(), 1);
            mine.authors.into_iter().next().unwrap()
        }

        fn change(&self, name: &str) -> SourceChange {
            self.skill(name).change
        }

        fn skill(&self, name: &str) -> TrackedSkill {
            let path = format!("ios/{name}");
            self.report()
                .skills
                .into_iter()
                .find(|s| s.path == path)
                .unwrap()
        }

        fn new_skills(&self) -> Vec<(String, Vec<String>)> {
            self.report()
                .new_skills
                .into_iter()
                .map(|s| (s.path, s.called_by))
                .collect()
        }
    }

    /// Everything git tracks of `dir`'s state: refs, HEAD, index, status.
    fn snapshot(dir: &Path) -> String {
        let git_dir = dir.join(".git");
        let mut names: Vec<String> = walkdir::WalkDir::new(&git_dir)
            .into_iter()
            .flatten()
            .filter(|e| e.file_type().is_file())
            .map(|e| {
                e.path()
                    .strip_prefix(&git_dir)
                    .unwrap()
                    .display()
                    .to_string()
            })
            .collect();
        names.sort();
        format!(
            "{}\n{}\n{}",
            run(dir, &["for-each-ref"]),
            run(dir, &["status", "--porcelain", "--branch"]),
            names.join("\n")
        )
    }

    #[test]
    fn the_cache_is_seeded_from_the_trial_clone_and_leaves_it_as_it_was() {
        let env = Env::new();
        env.take("a");
        env.author(&[("skills/a/SKILL.md", Some(&skill_md("a", "Does more.")))]);
        let trial = central_repo::skills_dir().join("trial");
        run(&trial, &["fetch", "-q"]);
        let before = snapshot(&trial);
        // Only the trial clone has the author's update now.
        fs::rename(env.remote(), env.tmp.path().join("away")).unwrap();

        assert!(env.fetch());
        let report = env.report();
        assert!(report.fetch_error.is_some(), "the author's remote is gone");
        assert_eq!(report.fetched_at, None);
        assert_eq!(env.change("a"), SourceChange::Changed { files: 1 });
        assert_eq!(snapshot(&trial), before);
        assert!(
            cache_root().starts_with(central_repo::cache_dir()),
            "outside the library"
        );
    }

    #[test]
    fn without_a_trial_clone_the_cache_is_fetched_from_the_author() {
        let env = Env::new();
        env.take("a");
        fs::remove_dir_all(central_repo::skills_dir().join("trial")).unwrap();
        repo_library::sync_repo_skills_unlocked(&env.store).unwrap();
        assert_eq!(env.change("a"), SourceChange::NotFetched);

        env.fetch();
        assert_eq!(env.change("a"), SourceChange::Unchanged);
        let report = env.report();
        assert_eq!(report.fetch_error, None);
        assert!(report.fetched_at.is_some());

        env.author(&[("skills/a/new.md", Some("new"))]);
        assert_eq!(env.change("a"), SourceChange::Unchanged, "not fetched yet");
        env.fetch();
        assert_eq!(env.change("a"), SourceChange::Changed { files: 1 });
    }

    #[test]
    fn a_failed_first_fetch_without_a_seed_leaves_no_cache() {
        let env = Env::new();
        env.take("a");
        fs::remove_dir_all(central_repo::skills_dir().join("trial")).unwrap();
        fs::rename(env.remote(), env.tmp.path().join("away")).unwrap();
        env.fetch();
        assert!(env.report().fetch_error.is_some());
        assert_eq!(env.change("a"), SourceChange::NotFetched);
        let left: Vec<_> = fs::read_dir(cache_root()).unwrap().flatten().collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn changes_are_told_apart_by_kind() {
        let env = Env::new();
        for name in ["a", "b", "c", "d"] {
            env.take(name);
        }
        env.author(&[
            ("skills/a/SKILL.md", Some(&skill_md("a", "Does more."))),
            ("skills/a/extra.md", Some("extra")),
            ("skills/c/SKILL.md", None),
        ]);
        env.author_mv("skills/b", "skills/b2");
        env.fetch();
        assert_eq!(env.change("a"), SourceChange::Changed { files: 2 });
        assert_eq!(
            env.change("b"),
            SourceChange::Renamed {
                to: "skills/b2".to_string()
            }
        );
        assert_eq!(env.change("c"), SourceChange::Removed);
        assert_eq!(env.change("d"), SourceChange::Unchanged);
        assert_eq!(env.skill("d").fingerprint, None);
        assert_eq!(env.new_skills(), Vec::new(), "b2 is b, renamed");
    }

    #[test]
    fn a_source_commit_the_author_no_longer_has_is_reported() {
        let env = Env::new();
        env.take("a");
        let mut file = skill_sources::read(&env.mine()).unwrap();
        file.skills[0].source.commit = "1".repeat(40);
        skill_sources::write(&env.mine(), &file).unwrap();
        env.fetch();
        assert_eq!(env.change("a"), SourceChange::MissingSource);
    }

    #[test]
    fn new_skills_next_to_the_taken_ones_are_listed_with_who_calls_them() {
        let env = Env::new();
        env.take("a");
        env.take("b");
        env.author(&[
            (
                "skills/helper/SKILL.md",
                Some(&skill_md("helper", "Helps.")),
            ),
            ("skills/other/SKILL.md", Some(&skill_md("other", "Other."))),
            (
                "skills/named/SKILL.md",
                Some(&skill_md("by-name", "Named.")),
            ),
            (
                "skills/a/rules/use.md",
                Some("Then run /helper and /by-name."),
            ),
            // Not instructions: a test case naming `other`.
            ("skills/b/evals/case.md", Some("/other")),
            // Not next to a taken skill.
            ("tools/far/SKILL.md", Some(&skill_md("far", "Far."))),
        ]);
        env.fetch();
        assert_eq!(
            env.new_skills(),
            vec![
                ("skills/helper".to_string(), vec!["ios/a".to_string()]),
                ("skills/named".to_string(), vec!["ios/a".to_string()]),
                ("skills/other".to_string(), vec![]),
            ],
            "d was there when a and b were taken"
        );
        let named = env.report().new_skills.remove(1);
        assert_eq!(named.name, "by-name");
    }

    #[test]
    fn a_new_skill_named_without_a_slash_is_called_too() {
        let env = Env::new();
        env.take("a");
        env.author(&[
            (
                "skills/form-sub/SKILL.md",
                Some(&skill_md("form-sub", "Forms.")),
            ),
            (
                "skills/a/rules/delegate.md",
                Some("交給 `form-sub`；不是 https://x.test/form-sub。"),
            ),
        ]);
        env.fetch();
        assert_eq!(
            env.new_skills(),
            vec![("skills/form-sub".to_string(), vec!["ios/a".to_string()])]
        );
    }

    #[test]
    fn a_new_skill_taken_into_another_repo_is_not_new() {
        let env = Env::new();
        env.take("a");
        env.author(&[("skills/e/SKILL.md", Some(&skill_md("e", "E.")))]);
        env.fetch();
        assert_eq!(env.new_skills().len(), 1);

        let library = central_repo::skills_dir();
        run(&library, &["init", "-q", "-b", "main", "other"]);
        let commit = run(&env.work(), &["rev-parse", "HEAD"]);
        fs::create_dir_all(library.join("other/e")).unwrap();
        fs::write(library.join("other/e/SKILL.md"), skill_md("e", "E.")).unwrap();
        let mut file = SourcesFile::default();
        file.put(SourceEntry {
            path: "e".to_string(),
            source: SkillSource {
                url: format!("file://{}", env.remote().display()),
                branch: Some("main".to_string()),
                commit,
                path: "skills/e".to_string(),
            },
        });
        skill_sources::write(&library.join("other"), &file).unwrap();
        repo_library::sync_repo_skills_unlocked(&env.store).unwrap();
        assert_eq!(env.new_skills(), Vec::new());
    }

    #[test]
    fn seen_lasts_until_the_author_changes_the_skill_again() {
        let env = Env::new();
        env.take("a");
        env.take("b");
        env.author(&[
            ("skills/a/SKILL.md", Some(&skill_md("a", "Does more."))),
            ("skills/e/SKILL.md", Some(&skill_md("e", "E."))),
        ]);
        env.fetch();
        let a = env.skill("a");
        assert!(!a.seen);
        let new = env.report().new_skills.remove(0);
        assert!(!new.seen);
        mark_seen(
            &env.store,
            &[SeenChange {
                key: a.key.clone(),
                fingerprint: a.fingerprint.clone().unwrap(),
            }],
            &[new.key.clone()],
        )
        .unwrap();
        assert!(env.skill("a").seen);
        assert!(env.report().new_skills[0].seen);
        assert!(!env.skill("b").seen, "nothing to see");

        // Elsewhere in the author's repository.
        env.author(&[("skills/b/notes.md", Some("notes"))]);
        env.fetch();
        assert!(env.skill("a").seen);
        assert!(!env.skill("b").seen);

        env.author(&[("skills/a/SKILL.md", Some(&skill_md("a", "Does even more.")))]);
        env.fetch();
        assert!(!env.skill("a").seen);
        assert_eq!(env.change("a"), SourceChange::Changed { files: 1 });
    }

    #[test]
    fn a_skill_no_longer_followed_is_kept_apart_until_followed_again() {
        let env = Env::new();
        env.take("a");
        env.author(&[
            ("skills/a/SKILL.md", Some(&skill_md("a", "Calls /e."))),
            ("skills/e/SKILL.md", Some(&skill_md("e", "E."))),
        ]);
        env.fetch();
        let key = env.skill("a").key;
        assert_eq!(key, "mine/ios/a");
        assert_eq!(env.new_skills().len(), 1);

        set_tracked(&env.store, &key, false).unwrap();
        let a = env.skill("a");
        assert!(!a.tracked);
        assert_eq!(a.change, SourceChange::Changed { files: 1 }, "still shown");
        assert_eq!(env.new_skills(), Vec::new(), "nothing taken is followed");

        set_tracked(&env.store, &key, true).unwrap();
        assert!(env.skill("a").tracked);
        assert_eq!(env.new_skills().len(), 1);
    }

    #[test]
    fn a_copy_deleted_from_my_repo_is_not_followed() {
        let env = Env::new();
        env.take("a");
        env.take("b");
        fs::remove_dir_all(env.mine().join("ios/b")).unwrap();
        env.fetch();
        let paths: Vec<String> = env.report().skills.into_iter().map(|s| s.path).collect();
        assert_eq!(paths, vec!["ios/a".to_string()]);
    }

    #[test]
    fn an_unreadable_sources_file_is_an_error_for_its_repo() {
        let env = Env::new();
        env.take("a");
        fs::write(skill_sources::sources_path(&env.mine()), "{").unwrap();
        let repos = list_updates(&env.store);
        let mine = repos.into_iter().find(|r| r.repo == "mine").unwrap();
        assert!(mine.error.is_some());
        assert!(mine.authors.is_empty());
    }

    #[test]
    fn an_unforced_fetch_waits_ten_minutes() {
        let env = Env::new();
        env.take("a");
        assert!(env.fetch());
        assert!(!fetch_sources(&env.store, false).unwrap());
        let mut state = read_fetch_state(&env.store);
        for record in state.values_mut() {
            record.attempted_at -= 11 * 60_000;
        }
        env.store
            .set_setting(FETCH_STATE_SETTING, &serde_json::to_string(&state).unwrap())
            .unwrap();
        assert!(fetch_sources(&env.store, false).unwrap());
    }

    #[test]
    fn the_skill_id_of_the_copy_is_given() {
        let env = Env::new();
        env.take("a");
        let path = env.mine().join("ios/a");
        let id = env
            .store
            .get_skill_by_central_path(&path.to_string_lossy())
            .unwrap()
            .unwrap()
            .id;
        assert_eq!(env.skill("a").skill_id, Some(id));
    }

    #[test]
    fn a_skill_taken_on_no_branch_follows_the_authors_head() {
        let env = Env::new();
        env.take("a");
        let mut file = skill_sources::read(&env.mine()).unwrap();
        file.skills[0].source.branch = None;
        skill_sources::write(&env.mine(), &file).unwrap();
        env.author(&[("skills/a/SKILL.md", Some(&skill_md("a", "Does more.")))]);
        env.fetch();
        let report = env.report();
        assert_eq!(report.branch, None);
        assert_eq!(report.fetch_error, None);
        assert_eq!(env.change("a"), SourceChange::Changed { files: 1 });
    }

    #[test]
    fn a_skill_inside_a_taken_skill_does_not_call_for_it() {
        let env = Env::new();
        env.take("a");
        env.author(&[
            ("skills/e/SKILL.md", Some(&skill_md("e", "E."))),
            (
                "skills/a/inner/SKILL.md",
                Some(&skill_md("inner", "Use /e.")),
            ),
        ]);
        env.fetch();
        assert_eq!(env.new_skills(), vec![("skills/e".to_string(), vec![])]);
    }

    const LIMITS: repo_skill_diff::Limits = repo_skill_diff::Limits {
        max_files: 100,
        max_file_bytes: 1024 * 1024,
    };

    impl Env {
        fn diff(&self, name: &str) -> Option<SourceDiff> {
            skill_source_diff(
                &self.store,
                &self.mine(),
                &self.mine().join("ios").join(name),
                LIMITS,
            )
        }
    }

    /// Path and kind of each change, as `A path`, `D path` or `M path`.
    fn listed(changes: &Option<Result<repo_skill_diff::Changes, String>>) -> Vec<String> {
        let changes = changes.as_ref().expect("read").as_ref().expect("no error");
        changes
            .files
            .iter()
            .map(|f| {
                let kind = match f.kind {
                    repo_skill_diff::ChangeKind::Added => "A",
                    repo_skill_diff::ChangeKind::Removed => "D",
                    repo_skill_diff::ChangeKind::Modified => "M",
                };
                format!("{kind} {}", f.path)
            })
            .collect()
    }

    #[test]
    fn the_detail_shows_what_the_author_changed_and_how_mine_differs_from_the_latest() {
        use std::os::unix::fs::PermissionsExt;
        let env = Env::new();
        env.author(&[
            ("skills/a/run.sh", Some("echo")),
            ("skills/a/same.md", Some("same")),
        ]);
        std::os::unix::fs::symlink("same.md", env.work().join("skills/a/link.md")).unwrap();
        env.author(&[]);
        env.take("a");
        let mine = env.mine().join("ios/a");
        fs::remove_file(mine.join("link.md")).unwrap();
        std::os::unix::fs::symlink("same.md", mine.join("link.md")).unwrap();
        fs::write(mine.join("SKILL.md"), skill_md("a", "My way.")).unwrap();
        fs::write(mine.join("mine.md"), "mine").unwrap();
        fs::set_permissions(mine.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        env.author(&[
            ("skills/a/SKILL.md", Some(&skill_md("a", "Does more."))),
            ("skills/a/extra.md", Some("extra")),
        ]);
        env.fetch();

        let diff = env.diff("a").unwrap();
        assert_eq!(diff.change, SourceChange::Changed { files: 2 });
        assert!(diff.tracked);
        assert_eq!(listed(&diff.author), vec!["M SKILL.md", "A extra.md"]);
        assert_eq!(
            listed(&diff.compare),
            vec!["M SKILL.md", "D extra.md", "A mine.md", "M run.sh"],
            "same.md and the link are the same"
        );
    }

    #[test]
    fn a_renamed_skill_is_compared_where_the_author_moved_it() {
        let env = Env::new();
        env.take("b");
        env.author_mv("skills/b", "skills/b2");
        env.author(&[(
            "skills/b2/SKILL.md",
            Some(&skill_md("b", "Moved and changed.")),
        )]);
        env.fetch();
        let diff = env.diff("b").unwrap();
        assert_eq!(
            diff.change,
            SourceChange::Renamed {
                to: "skills/b2".to_string()
            }
        );
        assert_eq!(listed(&diff.author), vec!["M SKILL.md"]);
        assert_eq!(listed(&diff.compare), vec!["M SKILL.md"]);
    }

    #[test]
    fn a_skill_the_author_deleted_shows_every_file_gone_and_nothing_to_compare() {
        let env = Env::new();
        env.take("c");
        env.author(&[("skills/c/SKILL.md", None)]);
        env.fetch();
        let diff = env.diff("c").unwrap();
        assert_eq!(diff.change, SourceChange::Removed);
        assert_eq!(listed(&diff.author), vec!["D SKILL.md"]);
        assert!(diff.compare.is_none());
    }

    #[test]
    fn the_detail_waits_for_the_first_fetch_and_is_none_for_a_skill_not_moved_in() {
        let env = Env::new();
        env.take("a");
        let diff = env.diff("a").unwrap();
        assert_eq!(diff.change, SourceChange::NotFetched);
        assert!(diff.author.is_none());
        assert!(diff.compare.is_none());

        fs::create_dir_all(env.mine().join("ios/own")).unwrap();
        fs::write(
            env.mine().join("ios/own/SKILL.md"),
            skill_md("own", "Mine."),
        )
        .unwrap();
        assert!(env.diff("own").is_none());

        set_tracked(&env.store, "mine/ios/a", false).unwrap();
        assert!(!env.diff("a").unwrap().tracked);
    }

    mod compare {
        use super::*;
        use crate::core::skill_compare::{self, Side};

        fn subjects(env: &Env, name: &str) -> Vec<(String, bool)> {
            let versions =
                skill_compare::versions(&env.mine(), &env.mine().join("ios").join(name)).unwrap();
            assert_eq!(versions.error, None);
            versions
                .versions
                .into_iter()
                .map(|v| (v.subject, v.start))
                .collect()
        }

        fn at(env: &Env, name: &str, sha: &str) -> (Vec<String>, bool) {
            let compared = skill_compare::compare_at(
                &env.mine(),
                &env.mine().join("ios").join(name),
                sha,
                LIMITS,
            )
            .unwrap();
            let changes = Some(Ok(compared.changes));
            (listed(&changes), compared.missing)
        }

        #[test]
        fn a_moved_skill_lists_its_authors_versions_with_the_one_taken() {
            let env = Env::new();
            env.take("a");
            let not_yet = skill_compare::versions(&env.mine(), &env.mine().join("ios/a")).unwrap();
            assert_eq!(not_yet.side, Side::Author);
            assert!(not_yet.not_fetched);
            assert!(not_yet.versions.is_empty());

            env.author(&[("skills/b/SKILL.md", Some(&skill_md("b", "Not a.")))]);
            env.author(&[("skills/a/SKILL.md", Some(&skill_md("a", "Newer.")))]);
            env.fetch();
            let versions = skill_compare::versions(&env.mine(), &env.mine().join("ios/a")).unwrap();
            assert_eq!(versions.side, Side::Author);
            assert_eq!(versions.label, env.remote().to_string_lossy());
            assert!(!versions.not_fetched);
            assert_eq!(versions.total, 2);
            assert_eq!(
                subjects(&env, "a"),
                vec![("author".to_string(), false), ("author".to_string(), true)]
            );

            let [latest, taken] = [0, 1].map(|i| versions.versions[i].sha.clone());
            assert_eq!(
                at(&env, "a", &latest),
                (vec!["M SKILL.md".to_string()], false)
            );
            assert_eq!(at(&env, "a", &taken), (Vec::new(), false));
        }

        #[test]
        fn a_renamed_skill_is_followed_into_its_new_folder() {
            let env = Env::new();
            env.take("b");
            let taken = run(&env.work(), &["rev-parse", "HEAD"]);
            env.author_mv("skills/b", "skills/b2");
            env.author(&[(
                "skills/b2/SKILL.md",
                Some(&skill_md("b", "Moved and changed.")),
            )]);
            env.fetch();
            let subjects: Vec<String> = subjects(&env, "b").into_iter().map(|s| s.0).collect();
            assert_eq!(subjects, vec!["author", "mv", "author"]);
            let latest = run(&env.work(), &["rev-parse", "HEAD"]);
            assert_eq!(
                at(&env, "b", &latest),
                (vec!["M SKILL.md".to_string()], false)
            );
            assert_eq!(at(&env, "b", &taken), (Vec::new(), false));
        }

        #[test]
        fn a_version_from_before_the_author_wrote_the_skill_has_it_missing() {
            let env = Env::new();
            let first = run(&env.work(), &["rev-list", "--max-parents=0", "HEAD"]);
            env.author(&[("skills/e/SKILL.md", Some(&skill_md("e", "New.")))]);
            env.take("e");
            env.fetch();
            let (files, missing) = at(&env, "e", &first);
            assert!(missing);
            assert_eq!(files, vec!["A SKILL.md"]);
        }

        #[test]
        fn a_skill_the_author_copied_before_deleting_is_read_from_where_it_was_taken_while_there() {
            let env = Env::new();
            env.take("b");
            env.author(&[(
                "skills/b2/SKILL.md",
                Some(&skill_md("b", "Moved and changed.")),
            )]);
            let copied = run(&env.work(), &["rev-parse", "HEAD"]);
            env.author(&[("skills/b/SKILL.md", None)]);
            env.fetch();
            assert_eq!(
                env.change("b"),
                SourceChange::Renamed {
                    to: "skills/b2".to_string()
                }
            );
            assert_eq!(at(&env, "b", &copied), (Vec::new(), false));
            let latest = run(&env.work(), &["rev-parse", "HEAD"]);
            assert_eq!(
                at(&env, "b", &latest),
                (vec!["M SKILL.md".to_string()], false)
            );
        }

        #[test]
        fn a_version_taken_that_the_author_rewrote_away_is_not_marked() {
            let env = Env::new();
            env.take("a");
            env.fetch();
            run(&env.work(), &["commit", "--amend", "-q", "-m", "rewritten"]);
            run(&env.work(), &["push", "-q", "-f", "origin", "main"]);
            env.fetch();
            assert_eq!(subjects(&env, "a"), vec![("rewritten".to_string(), false)]);
        }

        #[test]
        fn a_skill_of_my_own_in_a_repo_tracking_nothing_has_no_versions() {
            let env = Env::new();
            fs::create_dir_all(env.mine().join("ios/own")).unwrap();
            fs::write(
                env.mine().join("ios/own/SKILL.md"),
                skill_md("own", "Mine."),
            )
            .unwrap();
            assert_eq!(
                skill_compare::versions(&env.mine(), &env.mine().join("ios/own")),
                None
            );
        }
    }

    #[test]
    fn the_detail_says_when_the_source_commit_is_gone_but_still_compares() {
        let env = Env::new();
        env.take("a");
        let mut file = skill_sources::read(&env.mine()).unwrap();
        file.skills[0].source.commit = "1".repeat(40);
        skill_sources::write(&env.mine(), &file).unwrap();
        fs::write(env.mine().join("ios/a/mine.md"), "mine").unwrap();
        env.fetch();
        let diff = env.diff("a").unwrap();
        assert_eq!(diff.change, SourceChange::MissingSource);
        assert!(matches!(diff.author, Some(Err(_))));
        assert_eq!(listed(&diff.compare), vec!["A mine.md"]);
    }

    #[test]
    fn a_skill_moved_with_a_new_skill_md_is_found_by_its_other_files() {
        let env = Env::new();
        env.author(&[(
            "skills/b/notes.md",
            Some("Long notes that stay the same.\n"),
        )]);
        env.take("b");
        env.author_mv("skills/b", "skills/renamed");
        env.author(&[(
            "skills/renamed/SKILL.md",
            Some(&skill_md("renamed", "Rewritten from scratch.")),
        )]);
        env.fetch();
        assert_eq!(
            env.change("b"),
            SourceChange::Renamed {
                to: "skills/renamed".to_string()
            }
        );
        assert_eq!(env.new_skills(), Vec::new());
    }

    #[test]
    fn a_skill_the_author_split_follows_its_skill_md() {
        let env = Env::new();
        env.author(&[
            ("skills/b/one.md", Some("Reference one, long enough.\n")),
            ("skills/b/two.md", Some("Reference two, long enough.\n")),
        ]);
        env.take("b");
        let work = env.work();
        fs::create_dir_all(work.join("skills/core")).unwrap();
        fs::create_dir_all(work.join("skills/refs")).unwrap();
        run(&work, &["mv", "skills/b/SKILL.md", "skills/core/SKILL.md"]);
        run(&work, &["mv", "skills/b/one.md", "skills/refs/one.md"]);
        run(&work, &["mv", "skills/b/two.md", "skills/refs/two.md"]);
        env.author(&[(
            "skills/refs/SKILL.md",
            Some(&skill_md("refs", "References.")),
        )]);
        env.fetch();
        assert_eq!(
            env.change("b"),
            SourceChange::Renamed {
                to: "skills/core".to_string()
            }
        );
    }
}

//! What changed in a Git project skill, read from git: the changes not
//! committed in the clone, and what the remote changed since the commit the
//! branch shares with it. Read-only: nothing in the clone is written.

use std::path::Path;

use anyhow::{Context, Result};

use super::repo_status::git;

/// One side of a changed file.
#[derive(Debug, PartialEq, Eq)]
pub enum Content {
    Bytes(Vec<u8>),
    /// Larger than the limit; not read.
    TooLarge,
    /// No file on this side, or it could not be read.
    Absent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Removed,
    Modified,
}

#[derive(Debug)]
pub struct FileChange {
    /// Relative to the skill, `/`-separated.
    pub path: String,
    pub kind: ChangeKind,
    pub before: Content,
    pub after: Content,
    pub exec_before: bool,
    pub exec_after: bool,
}

#[derive(Debug, Default)]
pub struct Changes {
    /// Sorted by path.
    pub files: Vec<FileChange>,
    /// More files changed than `files` lists.
    pub truncated: bool,
}

#[derive(Debug)]
pub struct RemoteChanges {
    /// The branch's upstream, such as `origin/main`.
    pub upstream: String,
    pub changes: Result<Changes, String>,
}

#[derive(Debug)]
pub struct SkillChanges {
    /// Changes not committed, untracked files included and ignored ones not,
    /// as `git diff HEAD` and `git status` count them. With
    /// [`Mine::SinceUpstream`], the commits not on the upstream count too.
    pub mine: Result<Changes, String>,
    /// What the upstream changed since the commit it shares with this branch
    /// (`git diff HEAD...@{upstream}`), as of the last fetch. `None` when the
    /// branch tracks nothing.
    pub remote: Option<RemoteChanges>,
}

/// What "my changes" are measured from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mine {
    /// The last commit: the changes not committed.
    SinceHead,
    /// The last commit the branch shares with its upstream (the author's
    /// original, for a clone being tried out), so the user's own commits
    /// count too. The last commit when the branch tracks nothing.
    SinceUpstream,
}

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_files: usize,
    pub max_file_bytes: u64,
}

/// A change as `git diff --raw` reports it.
struct RawChange {
    old_mode: u32,
    new_mode: u32,
    old_sha: String,
    new_sha: String,
    status: u8,
    path: String,
}

/// Parse `git diff --raw -z --no-abbrev`.
fn parse_raw(out: &[u8]) -> Vec<RawChange> {
    let mut fields = out.split(|b| *b == 0);
    let mut changes = Vec::new();
    while let Some(meta) = fields.next() {
        let meta = String::from_utf8_lossy(meta);
        let Some(meta) = meta.strip_prefix(':') else {
            continue;
        };
        let Some(path) = fields.next() else {
            break;
        };
        let parts: Vec<&str> = meta.split(' ').collect();
        let [old_mode, new_mode, old_sha, new_sha, status, ..] = parts[..] else {
            continue;
        };
        changes.push(RawChange {
            old_mode: u32::from_str_radix(old_mode, 8).unwrap_or(0),
            new_mode: u32::from_str_radix(new_mode, 8).unwrap_or(0),
            old_sha: old_sha.to_string(),
            new_sha: new_sha.to_string(),
            status: status.as_bytes().first().copied().unwrap_or(b'M'),
            path: String::from_utf8_lossy(path).into_owned(),
        });
    }
    changes
}

fn is_executable_mode(mode: u32) -> bool {
    mode == 0o100755
}

/// The blob `sha`, unless it is larger than `max`.
fn blob(root: &Path, sha: &str, max: u64) -> Content {
    let size = git(root, &["cat-file", "-s", sha])
        .ok()
        .and_then(|out| String::from_utf8_lossy(&out).trim().parse::<u64>().ok());
    match size {
        Some(size) if size > max => Content::TooLarge,
        Some(_) => git(root, &["cat-file", "blob", sha]).map_or(Content::Absent, Content::Bytes),
        None => Content::Absent,
    }
}

/// The file at `path` in the working tree, unless it is larger than `max`.
fn work_file(path: &Path, max: u64) -> Content {
    match std::fs::metadata(path) {
        Ok(meta) if meta.len() > max => Content::TooLarge,
        Ok(_) => std::fs::read(path).map_or(Content::Absent, Content::Bytes),
        Err(_) => Content::Absent,
    }
}

#[cfg(unix)]
fn work_file_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn work_file_executable(_path: &Path) -> bool {
    false
}

fn kind_of(status: u8) -> ChangeKind {
    match status {
        b'A' => ChangeKind::Added,
        b'D' => ChangeKind::Removed,
        _ => ChangeKind::Modified,
    }
}

/// The skill at `sub` (relative to the clone, `""` for the clone itself) as a
/// git pathspec that matches it literally.
fn pathspec(sub: &str) -> Vec<String> {
    if sub.is_empty() {
        Vec::new()
    } else {
        vec![format!(":(top,literal){sub}")]
    }
}

/// `path` (relative to the clone) relative to the skill at `sub`.
fn in_skill(path: &str, sub: &str) -> Option<String> {
    if sub.is_empty() {
        return Some(path.to_string());
    }
    path.strip_prefix(sub)?.strip_prefix('/').map(str::to_string)
}

fn run_diff(root: &Path, range: &str, sub: &str) -> Result<Vec<RawChange>> {
    let mut args = vec![
        "diff".to_string(),
        "--raw".to_string(),
        "-z".to_string(),
        "--no-renames".to_string(),
        "--no-abbrev".to_string(),
        "--no-ext-diff".to_string(),
        range.to_string(),
        "--".to_string(),
    ];
    args.extend(pathspec(sub));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(parse_raw(&git(root, &args)?))
}

fn bounded(mut files: Vec<FileChange>, limits: Limits) -> Changes {
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let truncated = files.len() > limits.max_files;
    files.truncate(limits.max_files);
    Changes { files, truncated }
}

fn read_mine(root: &Path, base: &str, sub: &str, limits: Limits) -> Result<Changes> {
    let mut files = Vec::new();
    for change in run_diff(root, base, sub)? {
        let Some(path) = in_skill(&change.path, sub) else {
            continue;
        };
        let before = if change.old_mode == 0 {
            Content::Absent
        } else {
            blob(root, &change.old_sha, limits.max_file_bytes)
        };
        // The working tree's side has no blob yet: read the file itself.
        let after = if change.new_mode == 0 {
            Content::Absent
        } else {
            work_file(&root.join(&change.path), limits.max_file_bytes)
        };
        files.push(FileChange {
            path,
            kind: kind_of(change.status),
            before,
            after,
            exec_before: is_executable_mode(change.old_mode),
            exec_after: is_executable_mode(change.new_mode),
        });
    }

    let mut args = vec![
        "ls-files".to_string(),
        "-z".to_string(),
        "--others".to_string(),
        "--exclude-standard".to_string(),
        "--".to_string(),
    ];
    args.extend(pathspec(sub));
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    for path in git(root, &args)?.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let path = String::from_utf8_lossy(path).into_owned();
        let Some(rel) = in_skill(&path, sub) else {
            continue;
        };
        let file = root.join(&path);
        files.push(FileChange {
            path: rel,
            kind: ChangeKind::Added,
            before: Content::Absent,
            after: work_file(&file, limits.max_file_bytes),
            exec_before: false,
            exec_after: work_file_executable(&file),
        });
    }
    Ok(bounded(files, limits))
}

fn read_remote(root: &Path, upstream: &str, sub: &str, limits: Limits) -> Result<Changes> {
    let mut files = Vec::new();
    for change in run_diff(root, &format!("HEAD...{upstream}"), sub)? {
        let Some(path) = in_skill(&change.path, sub) else {
            continue;
        };
        let side = |mode: u32, sha: &str| {
            if mode == 0 {
                Content::Absent
            } else {
                blob(root, sha, limits.max_file_bytes)
            }
        };
        files.push(FileChange {
            path,
            kind: kind_of(change.status),
            before: side(change.old_mode, &change.old_sha),
            after: side(change.new_mode, &change.new_sha),
            exec_before: is_executable_mode(change.old_mode),
            exec_after: is_executable_mode(change.new_mode),
        });
    }
    Ok(bounded(files, limits))
}

/// The branch's upstream (`origin/main`), when it tracks one.
pub(super) fn upstream_of(root: &Path) -> Option<String> {
    let out = git(
        root,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{upstream}"],
    )
    .ok()?;
    let upstream = String::from_utf8_lossy(&out).trim().to_string();
    (!upstream.is_empty()).then_some(upstream)
}

/// The commit `mine` is measured from.
fn mine_base(root: &Path, upstream: Option<&str>, mine: Mine) -> Result<String> {
    match (mine, upstream) {
        (Mine::SinceUpstream, Some(upstream)) => {
            let out = git(root, &["merge-base", "HEAD", upstream])
                .with_context(|| format!("no commit in common with {upstream}"))?;
            Ok(String::from_utf8_lossy(&out).trim().to_string())
        }
        _ => Ok("HEAD".to_string()),
    }
}

/// Every change not committed in the clone at `root`, with paths relative
/// to it; every file, in a clone without a commit.
pub fn uncommitted(root: &Path, limits: Limits) -> Result<Changes> {
    let base = if git(root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).is_ok() {
        "HEAD".to_string()
    } else {
        empty_tree(root)?
    };
    read_mine(root, &base, "", limits)
}

/// The changes to the skill at `skill_dir` in the clone at `root`.
pub fn skill_changes(root: &Path, skill_dir: &Path, mine: Mine, limits: Limits) -> SkillChanges {
    let sub = skill_dir
        .strip_prefix(root)
        .map(|rel| rel.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    let upstream = upstream_of(root);
    let mine = mine_base(root, upstream.as_deref(), mine)
        .and_then(|base| read_mine(root, &base, &sub, limits))
        .map_err(|err| format!("{err:#}"));
    let remote = upstream.map(|upstream| RemoteChanges {
        changes: read_remote(root, &upstream, &sub, limits).map_err(|err| format!("{err:#}")),
        upstream,
    });
    SkillChanges { mine, remote }
}

/// What changed from the tree `from` to the tree `to` (each `rev:path`) of
/// the repository at `root`, with paths relative to the trees.
pub fn tree_changes(root: &Path, from: &str, to: &str, limits: Limits) -> Result<Changes> {
    let out = git(
        root,
        &[
            "diff",
            "--raw",
            "-z",
            "--no-renames",
            "--no-abbrev",
            "--no-ext-diff",
            from,
            to,
        ],
    )?;
    let side = |mode: u32, sha: &str| {
        if mode == 0 {
            Content::Absent
        } else {
            blob(root, sha, limits.max_file_bytes)
        }
    };
    let files = parse_raw(&out)
        .into_iter()
        .map(|change| FileChange {
            kind: kind_of(change.status),
            before: side(change.old_mode, &change.old_sha),
            after: side(change.new_mode, &change.new_sha),
            exec_before: is_executable_mode(change.old_mode),
            exec_after: is_executable_mode(change.new_mode),
            path: change.path,
        })
        .collect();
    Ok(bounded(files, limits))
}

/// The tree with no files, as `root` names it.
pub fn empty_tree(root: &Path) -> Result<String> {
    let out = git(root, &["hash-object", "-t", "tree", "/dev/null"])?;
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

/// git's id and mode of a file on disk, as it would be committed.
fn disk_object(root: &Path, file: &Path) -> Result<(u32, String)> {
    let meta = std::fs::symlink_metadata(file)?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(file)?;
        let mut child = super::repo_status::git_in(root)
            .args(["hash-object", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        {
            use std::io::Write;
            let mut stdin = child.stdin.take().expect("piped");
            stdin.write_all(target.to_string_lossy().as_bytes())?;
        }
        let out = child.wait_with_output()?;
        anyhow::ensure!(out.status.success(), "git hash-object failed");
        return Ok((
            0o120000,
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        ));
    }
    let mode = if work_file_executable(file) {
        0o100755
    } else {
        0o100644
    };
    let path = file.to_string_lossy();
    let out = git(root, &["hash-object", "--no-filters", "--", &path])?;
    Ok((mode, String::from_utf8_lossy(&out).trim().to_string()))
}

/// The tree `tree` (`rev:path`) of the repository at `root` against the
/// files git sees in the skill at `sub` of the clone at `clone`: `before` is
/// the tree's side, `after` the files on disk.
pub fn tree_against_files(
    root: &Path,
    tree: &str,
    clone: &Path,
    sub: &str,
    limits: Limits,
) -> Result<Changes> {
    let listed = git(root, &["ls-tree", "-r", "-z", tree])?;
    let mut theirs: std::collections::BTreeMap<String, (u32, String)> = listed
        .split(|b| *b == 0)
        .filter_map(|record| {
            let record = String::from_utf8_lossy(record);
            let (meta, path) = record.split_once('\t')?;
            let mut parts = meta.split(' ');
            let mode = u32::from_str_radix(parts.next()?, 8).ok()?;
            let sha = parts.nth(1)?.to_string();
            Some((path.to_string(), (mode, sha)))
        })
        .collect();
    let dir = if sub.is_empty() {
        clone.to_path_buf()
    } else {
        clone.join(sub)
    };
    let mut files = Vec::new();
    for rel in super::skill_sources::skill_files(clone, sub)? {
        let file = dir.join(&rel);
        let (mode, sha) = disk_object(root, &file)?;
        let mine = if mode == 0o120000 {
            std::fs::read_link(&file).map_or(Content::Absent, |t| {
                Content::Bytes(t.to_string_lossy().into_owned().into_bytes())
            })
        } else {
            work_file(&file, limits.max_file_bytes)
        };
        match theirs.remove(&rel) {
            Some((their_mode, their_sha)) if their_mode == mode && their_sha == sha => {}
            Some((their_mode, their_sha)) => files.push(FileChange {
                path: rel,
                kind: ChangeKind::Modified,
                before: blob(root, &their_sha, limits.max_file_bytes),
                after: mine,
                exec_before: is_executable_mode(their_mode),
                exec_after: is_executable_mode(mode),
            }),
            None => files.push(FileChange {
                path: rel,
                kind: ChangeKind::Added,
                before: Content::Absent,
                after: mine,
                exec_before: false,
                exec_after: is_executable_mode(mode),
            }),
        }
    }
    for (path, (mode, sha)) in theirs {
        files.push(FileChange {
            path,
            kind: ChangeKind::Removed,
            before: blob(root, &sha, limits.max_file_bytes),
            after: Content::Absent,
            exec_before: is_executable_mode(mode),
            exec_after: false,
        });
    }
    Ok(bounded(files, limits))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use tempfile::{TempDir, tempdir};

    const LIMITS: Limits = Limits {
        max_files: 100,
        max_file_bytes: 1024,
    };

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

    fn write(dir: &Path, file: &str, body: &str) {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn commit_all(dir: &Path) {
        run(dir, &["add", "-A"]);
        run(dir, &["commit", "-q", "-m", "c"]);
    }

    /// A bare remote and a clone of it on `main` holding the skill
    /// `skills/loop` and another skill, pushed.
    fn cloned() -> (TempDir, PathBuf) {
        let tmp = tempdir().unwrap();
        run(
            tmp.path(),
            &["init", "-q", "--bare", "-b", "main", "remote.git"],
        );
        run(tmp.path(), &["clone", "-q", "remote.git", "clone"]);
        let clone = tmp.path().join("clone");
        run(&clone, &["checkout", "-q", "-B", "main"]);
        write(&clone, "skills/loop/SKILL.md", "loop v1\n");
        write(&clone, "skills/loop/rules/a.md", "rule a\n");
        write(&clone, "skills/loop/old.md", "old\n");
        write(&clone, "skills/loop/run.sh", "echo\n");
        write(&clone, "skills/other/SKILL.md", "other\n");
        commit_all(&clone);
        run(&clone, &["push", "-q", "-u", "origin", "main"]);
        (tmp, clone)
    }

    /// The author pushes from another clone; this one fetches.
    fn author_pushes(tmp: &TempDir, clone: &Path, change: impl FnOnce(&Path)) {
        let other = tmp.path().join("author");
        if !other.exists() {
            run(tmp.path(), &["clone", "-q", "remote.git", "author"]);
        }
        change(&other);
        commit_all(&other);
        run(&other, &["push", "-q", "origin", "main"]);
        run(clone, &["fetch", "-q"]);
    }

    fn summary(changes: &Changes) -> Vec<(String, ChangeKind)> {
        changes
            .files
            .iter()
            .map(|f| (f.path.clone(), f.kind))
            .collect()
    }

    fn file<'a>(changes: &'a Changes, path: &str) -> &'a FileChange {
        changes.files.iter().find(|f| f.path == path).unwrap()
    }

    fn bytes(text: &str) -> Content {
        Content::Bytes(text.as_bytes().to_vec())
    }

    #[test]
    fn my_changes_are_what_git_counts_inside_the_skill() {
        let (_tmp, clone) = cloned();
        let skill = clone.join("skills/loop");
        write(&clone, "skills/loop/SKILL.md", "loop mine\n");
        fs::remove_file(skill.join("old.md")).unwrap();
        write(&clone, "skills/loop/rules/new.md", "new rule\n");
        // Listed by path, new files among the others.
        write(&clone, "skills/loop/AGENTS.md", "agents\n");
        // Staged counts too.
        write(&clone, "skills/loop/rules/a.md", "rule a staged\n");
        run(&clone, &["add", "skills/loop/rules/a.md"]);
        // Ignored files and other skills do not.
        write(&clone, ".gitignore", "*.log\n");
        write(&clone, "skills/loop/debug.log", "noise\n");
        write(&clone, "skills/other/SKILL.md", "other mine\n");

        let changes = skill_changes(&clone, &skill, Mine::SinceHead, LIMITS)
            .mine
            .unwrap();
        assert_eq!(
            summary(&changes),
            vec![
                ("AGENTS.md".to_string(), ChangeKind::Added),
                ("SKILL.md".to_string(), ChangeKind::Modified),
                ("old.md".to_string(), ChangeKind::Removed),
                ("rules/a.md".to_string(), ChangeKind::Modified),
                ("rules/new.md".to_string(), ChangeKind::Added),
            ]
        );
        assert!(!changes.truncated);
        let skill_md = file(&changes, "SKILL.md");
        assert_eq!(skill_md.before, bytes("loop v1\n"));
        assert_eq!(skill_md.after, bytes("loop mine\n"));
        assert_eq!(file(&changes, "old.md").before, bytes("old\n"));
        assert_eq!(file(&changes, "old.md").after, Content::Absent);
        assert_eq!(file(&changes, "rules/new.md").before, Content::Absent);
        assert_eq!(file(&changes, "rules/new.md").after, bytes("new rule\n"));
        // Nothing in the clone was written.
        assert_eq!(
            fs::read_to_string(skill.join("SKILL.md")).unwrap(),
            "loop mine\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_made_executable_is_a_change() {
        use std::os::unix::fs::PermissionsExt;
        let (_tmp, clone) = cloned();
        let skill = clone.join("skills/loop");
        fs::set_permissions(skill.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        write(&clone, "skills/loop/new.sh", "echo\n");
        fs::set_permissions(skill.join("new.sh"), fs::Permissions::from_mode(0o755)).unwrap();

        let changes = skill_changes(&clone, &skill, Mine::SinceHead, LIMITS)
            .mine
            .unwrap();
        let run_sh = file(&changes, "run.sh");
        assert!(!run_sh.exec_before && run_sh.exec_after);
        assert!(file(&changes, "new.sh").exec_after);
    }

    #[test]
    fn an_untouched_skill_has_no_changes_of_mine() {
        let (_tmp, clone) = cloned();
        write(&clone, "skills/other/SKILL.md", "other mine\n");
        let changes = skill_changes(&clone, &clone.join("skills/loop"), Mine::SinceHead, LIMITS)
            .mine
            .unwrap();
        assert!(changes.files.is_empty());
    }

    #[test]
    fn the_authors_changes_leave_out_mine() {
        let (tmp, clone) = cloned();
        let skill = clone.join("skills/loop");
        author_pushes(&tmp, &clone, |author| {
            write(author, "skills/loop/SKILL.md", "loop v2\n");
            write(author, "skills/loop/rules/b.md", "rule b\n");
            write(author, "skills/other/SKILL.md", "other v2\n");
        });
        // Mine, committed or not, are not the author's.
        write(&clone, "skills/loop/rules/a.md", "rule a mine\n");
        commit_all(&clone);
        write(&clone, "skills/loop/old.md", "old mine\n");

        let remote = skill_changes(&clone, &skill, Mine::SinceHead, LIMITS)
            .remote
            .unwrap();
        assert_eq!(remote.upstream, "origin/main");
        let changes = remote.changes.unwrap();
        assert_eq!(
            summary(&changes),
            vec![
                ("SKILL.md".to_string(), ChangeKind::Modified),
                ("rules/b.md".to_string(), ChangeKind::Added),
            ]
        );
        let skill_md = file(&changes, "SKILL.md");
        assert_eq!(skill_md.before, bytes("loop v1\n"));
        assert_eq!(skill_md.after, bytes("loop v2\n"));
        // The clone's files are untouched.
        assert_eq!(
            fs::read_to_string(skill.join("SKILL.md")).unwrap(),
            "loop v1\n"
        );
    }

    #[test]
    fn an_author_change_not_fetched_is_not_known() {
        let (tmp, clone) = cloned();
        let other = tmp.path().join("author");
        run(tmp.path(), &["clone", "-q", "remote.git", "author"]);
        write(&other, "skills/loop/SKILL.md", "loop v2\n");
        commit_all(&other);
        run(&other, &["push", "-q", "origin", "main"]);

        let remote = skill_changes(&clone, &clone.join("skills/loop"), Mine::SinceHead, LIMITS)
            .remote
            .unwrap();
        assert!(remote.changes.unwrap().files.is_empty());
    }

    #[test]
    fn a_branch_tracking_nothing_has_no_author_changes() {
        let tmp = tempdir().unwrap();
        let clone = tmp.path().join("mine");
        run(tmp.path(), &["init", "-q", "-b", "main", "mine"]);
        write(&clone, "skill/SKILL.md", "v1\n");
        commit_all(&clone);
        write(&clone, "skill/SKILL.md", "v2\n");

        let changes = skill_changes(&clone, &clone.join("skill"), Mine::SinceHead, LIMITS);
        assert!(changes.remote.is_none());
        assert_eq!(changes.mine.unwrap().files.len(), 1);
    }

    #[test]
    fn in_a_trial_clone_my_commits_count_from_the_authors_original() {
        let (tmp, clone) = cloned();
        let skill = clone.join("skills/loop");
        author_pushes(&tmp, &clone, |author| {
            write(author, "skills/loop/SKILL.md", "loop v2\n");
        });
        write(&clone, "skills/loop/rules/a.md", "rule a mine\n");
        fs::remove_file(skill.join("run.sh")).unwrap();
        commit_all(&clone);
        write(&clone, "skills/loop/old.md", "old mine\n");
        write(&clone, "skills/loop/new.md", "new\n");

        let since_head = skill_changes(&clone, &skill, Mine::SinceHead, LIMITS)
            .mine
            .unwrap();
        assert_eq!(
            summary(&since_head),
            vec![
                ("new.md".to_string(), ChangeKind::Added),
                ("old.md".to_string(), ChangeKind::Modified),
            ]
        );

        let changes = skill_changes(&clone, &skill, Mine::SinceUpstream, LIMITS);
        let mine = changes.mine.unwrap();
        // The author's newer SKILL.md is not mine.
        assert_eq!(
            summary(&mine),
            vec![
                ("new.md".to_string(), ChangeKind::Added),
                ("old.md".to_string(), ChangeKind::Modified),
                ("rules/a.md".to_string(), ChangeKind::Modified),
                ("run.sh".to_string(), ChangeKind::Removed),
            ]
        );
        let rule = file(&mine, "rules/a.md");
        assert_eq!(rule.before, bytes("rule a\n"));
        assert_eq!(rule.after, bytes("rule a mine\n"));
        assert_eq!(file(&mine, "old.md").before, bytes("old\n"));
        // The author's side is the same either way.
        let remote = changes.remote.unwrap().changes.unwrap();
        assert_eq!(
            summary(&remote),
            vec![("SKILL.md".to_string(), ChangeKind::Modified)]
        );
    }

    #[test]
    fn a_trial_clone_tracking_nothing_counts_from_the_last_commit() {
        let tmp = tempdir().unwrap();
        let clone = tmp.path().join("mine");
        run(tmp.path(), &["init", "-q", "-b", "main", "mine"]);
        write(&clone, "skill/SKILL.md", "v1\n");
        commit_all(&clone);
        write(&clone, "skill/SKILL.md", "v2\n");
        commit_all(&clone);
        write(&clone, "skill/x.md", "x\n");

        let mine = skill_changes(&clone, &clone.join("skill"), Mine::SinceUpstream, LIMITS)
            .mine
            .unwrap();
        assert_eq!(
            summary(&mine),
            vec![("x.md".to_string(), ChangeKind::Added)]
        );
    }

    #[test]
    fn a_trial_clone_sharing_no_commit_with_its_upstream_says_so() {
        let (tmp, clone) = cloned();
        // The author rewrote the whole history.
        let other = tmp.path().join("rewritten");
        run(tmp.path(), &["init", "-q", "-b", "main", "rewritten"]);
        write(&other, "skills/loop/SKILL.md", "loop new\n");
        commit_all(&other);
        run(
            &other,
            &[
                "push",
                "-q",
                "-f",
                tmp.path().join("remote.git").to_str().unwrap(),
                "main",
            ],
        );
        run(&clone, &["fetch", "-q"]);

        let err = skill_changes(
            &clone,
            &clone.join("skills/loop"),
            Mine::SinceUpstream,
            LIMITS,
        )
        .mine
        .unwrap_err();
        assert!(
            err.contains("no commit in common with origin/main"),
            "{err}"
        );
    }

    #[test]
    fn a_clone_that_is_the_skill_counts_all_its_files() {
        let tmp = tempdir().unwrap();
        let clone = tmp.path().join("single");
        run(tmp.path(), &["init", "-q", "-b", "main", "single"]);
        write(&clone, "SKILL.md", "v1\n");
        commit_all(&clone);
        write(&clone, "SKILL.md", "v2\n");
        write(&clone, "notes/x.md", "x\n");

        let changes = skill_changes(&clone, &clone, Mine::SinceHead, LIMITS)
            .mine
            .unwrap();
        assert_eq!(
            summary(&changes),
            vec![
                ("SKILL.md".to_string(), ChangeKind::Modified),
                ("notes/x.md".to_string(), ChangeKind::Added),
            ]
        );
    }

    #[test]
    fn a_skill_whose_name_starts_another_does_not_take_its_changes() {
        let (_tmp, clone) = cloned();
        write(&clone, "skills/loop-extra/SKILL.md", "extra\n");
        let changes = skill_changes(&clone, &clone.join("skills/loop"), Mine::SinceHead, LIMITS)
            .mine
            .unwrap();
        assert!(changes.files.is_empty());
    }

    #[test]
    fn many_and_large_files_stay_within_the_limits() {
        let (_tmp, clone) = cloned();
        write(&clone, "skills/loop/SKILL.md", &"x".repeat(2048));
        write(&clone, "skills/loop/rules/a.md", "rule a mine\n");
        write(&clone, "skills/loop/z.md", "z\n");
        let limits = Limits {
            max_files: 2,
            max_file_bytes: 1024,
        };

        let changes = skill_changes(&clone, &clone.join("skills/loop"), Mine::SinceHead, limits)
            .mine
            .unwrap();
        assert!(changes.truncated);
        assert_eq!(
            summary(&changes),
            vec![
                ("SKILL.md".to_string(), ChangeKind::Modified),
                ("rules/a.md".to_string(), ChangeKind::Modified),
            ]
        );
        assert_eq!(file(&changes, "SKILL.md").after, Content::TooLarge);
        assert_eq!(file(&changes, "SKILL.md").before, bytes("loop v1\n"));
    }

    #[test]
    fn a_large_committed_file_is_not_read() {
        let (_tmp, clone) = cloned();
        write(&clone, "skills/loop/SKILL.md", &"x".repeat(2048));
        commit_all(&clone);
        write(&clone, "skills/loop/SKILL.md", "small again\n");

        let changes = skill_changes(&clone, &clone.join("skills/loop"), Mine::SinceHead, LIMITS)
            .mine
            .unwrap();
        let skill_md = file(&changes, "SKILL.md");
        assert_eq!(skill_md.before, Content::TooLarge);
        assert_eq!(skill_md.after, bytes("small again\n"));
    }

    #[test]
    fn a_clone_without_commits_reports_why() {
        let tmp = tempdir().unwrap();
        let clone = tmp.path().join("empty");
        run(tmp.path(), &["init", "-q", "-b", "main", "empty"]);
        write(&clone, "skill/SKILL.md", "v1\n");
        assert!(
            skill_changes(&clone, &clone.join("skill"), Mine::SinceHead, LIMITS)
                .mine
                .is_err()
        );
    }
}

//! Committing in a clone of the library (§7.1 step 6): only the files the
//! user picked, after a local check of what they add for things that look
//! like secrets. Nothing leaves the machine; pushing is separate.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::OnceLock;

use anyhow::{Context, Result};
use regex::Regex;
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::repo_skill_diff::{self, Changes, Content, Limits};
use super::repo_status::{self, RepoStatus, change_is_in, git_in};
use super::skill_store::SkillRecord;

/// Why nothing can be committed in a clone right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum CommitBlock {
    /// git could not read the clone.
    Unreadable { error: String },
    /// No branch is checked out.
    Detached,
    /// A merge, rebase or the like is in progress.
    Operation { name: String },
    /// Conflicts are not resolved.
    Conflicts { count: usize },
    /// More files changed than the app lists.
    TooMany { max: usize },
    /// Nothing to commit.
    Nothing,
}

/// What keeps the clone with this status from being committed in.
pub fn block_of(status: &RepoStatus) -> Option<CommitBlock> {
    if let Some(error) = &status.error {
        return Some(CommitBlock::Unreadable {
            error: error.clone(),
        });
    }
    if let Some(name) = status.operation {
        return Some(CommitBlock::Operation {
            name: name.to_string(),
        });
    }
    if status.conflicts > 0 {
        return Some(CommitBlock::Conflicts {
            count: status.conflicts,
        });
    }
    if status.branch.is_none() && status.has_commits {
        return Some(CommitBlock::Detached);
    }
    None
}

/// Something in an added line that looks like a secret, or a file the
/// check could not read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecretHit {
    /// Names this hit for "it is not a secret": the same file, line, kind and
    /// text give the same id.
    pub id: String,
    /// Relative to the clone.
    pub path: String,
    /// 1-based; 0 for a whole file that could not be read.
    pub line: usize,
    /// `private_key`, `aws_access_key`, `github_token`, `anthropic_key`,
    /// `openai_key`, `slack_token`, `google_api_key`, `assignment`, or
    /// `binary` / `too_large` for a file not checked.
    pub kind: &'static str,
    /// The text with most of it hidden.
    pub masked: String,
}

fn patterns() -> &'static [(&'static str, Regex)] {
    static CELL: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    CELL.get_or_init(|| {
        [
            ("private_key", r"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----"),
            ("aws_access_key", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
            (
                "github_token",
                r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,})",
            ),
            ("anthropic_key", r"\bsk-ant-[A-Za-z0-9_\-]{20,}"),
            ("openai_key", r"\bsk-[A-Za-z0-9_\-]{20,}"),
            ("slack_token", r"\bxox[abprs]-[A-Za-z0-9\-]{10,}"),
            ("google_api_key", r"\bAIza[0-9A-Za-z_\-]{35}"),
            (
                "assignment",
                r#"(?i)\b(?:api[_-]?key|secret|password|passwd|token|access[_-]?key|client[_-]?secret)\b["']?\s*[:=]\s*["']([^"'\s]{8,})["']"#,
            ),
        ]
        .into_iter()
        .map(|(kind, pattern)| (kind, Regex::new(pattern).expect("secret pattern")))
        .collect()
    })
}

/// A value that only stands in for one, such as `${TOKEN}` or `<your-key>`.
fn is_placeholder(value: &str) -> bool {
    value.starts_with('$')
        || value.starts_with('<')
        || value.starts_with('{')
        || value
            .chars()
            .all(|c| matches!(c, 'x' | 'X' | '*' | '.' | '-' | '_'))
}

fn mask(text: &str) -> String {
    if text.starts_with("-----BEGIN") {
        return text.to_string();
    }
    let shown: String = text.chars().take(4).collect();
    format!("{shown}{}", "•".repeat(8))
}

fn hit_id(path: &str, line: usize, kind: &str, text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    let short: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
    format!("{path}:{line}:{kind}:{short}")
}

/// What looks like a secret in `text`'s lines that `before` does not have.
fn scan_text(path: &str, before: Option<&str>, text: &str, hits: &mut Vec<SecretHit>) {
    let mut old: HashMap<&str, usize> = HashMap::new();
    for line in before.unwrap_or("").lines() {
        *old.entry(line).or_default() += 1;
    }
    for (index, line) in text.lines().enumerate() {
        if let Some(count) = old.get_mut(line).filter(|count| **count > 0) {
            *count -= 1;
            continue;
        }
        let mut taken: Vec<(usize, usize)> = Vec::new();
        for (kind, regex) in patterns() {
            for found in regex.captures_iter(line) {
                let whole = found.get(0).expect("match");
                if taken
                    .iter()
                    .any(|(s, e)| whole.start() < *e && *s < whole.end())
                {
                    continue;
                }
                let secret = found.get(1).unwrap_or(whole).as_str();
                if *kind == "assignment" && is_placeholder(secret) {
                    continue;
                }
                taken.push((whole.start(), whole.end()));
                hits.push(SecretHit {
                    id: hit_id(path, index + 1, kind, secret),
                    path: path.to_string(),
                    line: index + 1,
                    kind,
                    masked: mask(secret),
                });
            }
        }
    }
}

/// Text, unless it is binary.
fn as_text(bytes: &[u8]) -> Option<&str> {
    if bytes.contains(&0) {
        return None;
    }
    std::str::from_utf8(bytes).ok()
}

/// What looks like a secret in what the changes to `paths` add. A file that
/// cannot be read as text counts too: it was not checked.
pub fn find_secrets(changes: &Changes, paths: &BTreeSet<String>) -> Vec<SecretHit> {
    let mut hits = Vec::new();
    for file in changes.files.iter().filter(|f| paths.contains(&f.path)) {
        let not_checked = |kind| SecretHit {
            id: hit_id(&file.path, 0, kind, ""),
            path: file.path.clone(),
            line: 0,
            kind,
            masked: String::new(),
        };
        let after = match &file.after {
            Content::Absent => continue,
            Content::TooLarge => {
                hits.push(not_checked("too_large"));
                continue;
            }
            Content::Bytes(bytes) => bytes,
        };
        let Some(text) = as_text(after) else {
            hits.push(not_checked("binary"));
            continue;
        };
        let before = match &file.before {
            Content::Bytes(bytes) => as_text(bytes),
            _ => None,
        };
        scan_text(&file.path, before, text, &mut hits);
    }
    hits
}

/// Largest file the check reads.
const SCAN_MAX_FILE_BYTES: u64 = 1024 * 1024;

/// The changes the check reads: every file, each up to the scan limit.
fn changes_to_check(root: &Path) -> Result<Changes> {
    repo_skill_diff::uncommitted(
        root,
        Limits {
            max_files: usize::MAX,
            max_file_bytes: SCAN_MAX_FILE_BYTES,
        },
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum CommitOutcome {
    Committed {
        commit: String,
        files: usize,
    },
    /// Nothing was committed: these need a look first.
    Blocked {
        hits: Vec<SecretHit>,
    },
}

/// Run git in the clone, with pathspecs taken literally.
fn run(root: &Path, args: &[&str], paths: &[String]) -> Result<Vec<u8>> {
    let output = git_in(root)
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_EDITOR", "true")
        .args(args)
        .arg("--")
        .args(paths)
        .stdin(std::process::Stdio::null())
        .output()
        .context("Failed to run git")?;
    if !output.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(output.stdout)
}

/// Commit the changes to `paths` (relative to the clone at `root`) and
/// nothing else, with the user's git identity, unless the check finds
/// something in them not in `allowed`. Other changes, staged or not, stay as
/// they were. When git refuses, its own message comes back and the picked
/// files are unstaged again.
pub fn commit(
    root: &Path,
    rel_path: &str,
    paths: &[String],
    message: &str,
    allowed: &BTreeSet<String>,
) -> Result<CommitOutcome> {
    let message = message.trim();
    if message.is_empty() {
        anyhow::bail!("A commit message is required");
    }
    if paths.is_empty() {
        anyhow::bail!("No files were picked");
    }
    let status = repo_status::read_status(root, rel_path);
    if let Some(block) = block_of(&status) {
        anyhow::bail!("Cannot commit in {rel_path} now: {block:?}");
    }
    let changes = changes_to_check(root)?;
    let picked: BTreeSet<String> = paths.iter().cloned().collect();
    let changed: BTreeSet<&str> = changes.files.iter().map(|f| f.path.as_str()).collect();
    if let Some(path) = picked.iter().find(|p| !changed.contains(p.as_str())) {
        anyhow::bail!("{path} has no changes to commit");
    }
    let hits: Vec<SecretHit> = find_secrets(&changes, &picked)
        .into_iter()
        .filter(|hit| !allowed.contains(&hit.id))
        .collect();
    if !hits.is_empty() {
        return Ok(CommitOutcome::Blocked { hits });
    }

    let paths: Vec<String> = picked.into_iter().collect();
    run(root, &["add", "-A"], &paths)?;
    let committed = if status.has_commits {
        run(root, &["commit", "-q", "-m", message], &paths)
    } else {
        // `commit -- <paths>` needs a commit to start from; the picked files
        // are all that is staged in a clone without one... unless the user
        // staged more, which then goes in too: refuse instead.
        let staged = run(root, &["diff", "--cached", "--name-only", "-z"], &[])?;
        let staged: BTreeSet<String> = staged
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .collect();
        if staged.iter().any(|p| !paths.contains(p)) {
            Err(anyhow::anyhow!(
                "Other files are staged in {rel_path}; commit them or unstage them first"
            ))
        } else {
            run(root, &["commit", "-q", "-m", message], &[])
        }
    };
    if let Err(err) = committed {
        // Put the index back for the picked files; the files on disk stay.
        let _ = if status.has_commits {
            run(root, &["reset", "-q"], &paths)
        } else {
            run(root, &["rm", "-q", "--cached", "-r"], &paths)
        };
        return Err(err);
    }
    let commit = run(root, &["rev-parse", "--short", "HEAD"], &[])
        .map(|out| String::from_utf8_lossy(&out).trim().to_string())
        .unwrap_or_default();
    Ok(CommitOutcome::Committed {
        commit,
        files: paths.len(),
    })
}

/// The skill (its path relative to the clone) each changed path belongs to:
/// the deepest one holding it; `None` for files in no skill.
pub fn skill_of<'a>(path: &str, skills: &'a [(String, String)]) -> Option<&'a (String, String)> {
    skills
        .iter()
        .filter(|(rel, _)| change_is_in(path, rel))
        .max_by_key(|(rel, _)| rel.len())
}

/// `(rel_path, id)` of the skills recorded inside the clone at `root`.
pub fn skills_in(skills: &[SkillRecord], root: &Path) -> Vec<(String, String)> {
    repo_status::skills_in(skills, root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use tempfile::{TempDir, tempdir};

    fn git_ok(dir: &Path, args: &[&str]) -> String {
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
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn write(dir: &Path, file: &str, body: &str) {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    /// A clone with a committed skill, its identity set in its own config.
    fn clone() -> (TempDir, PathBuf) {
        let tmp = tempdir().unwrap();
        git_ok(tmp.path(), &["init", "-q", "-b", "main", "clone"]);
        let clone = tmp.path().join("clone");
        git_ok(&clone, &["config", "user.name", "Me"]);
        git_ok(&clone, &["config", "user.email", "me@example.com"]);
        write(&clone, "loop/SKILL.md", "loop v1\n");
        write(&clone, "loop/rules/a.md", "rule a\n");
        write(&clone, "other/SKILL.md", "other\n");
        git_ok(&clone, &["add", "-A"]);
        git_ok(&clone, &["commit", "-q", "-m", "init"]);
        (tmp, clone)
    }

    fn set(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    fn kinds(hits: &[SecretHit]) -> Vec<(&str, usize, &str)> {
        hits.iter()
            .map(|h| (h.path.as_str(), h.line, h.kind))
            .collect()
    }

    fn committed_files(clone: &Path) -> Vec<String> {
        git_ok(clone, &["show", "--name-only", "--format=", "HEAD"])
            .lines()
            .map(str::to_string)
            .collect()
    }

    const TOKEN: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";

    #[test]
    fn only_added_lines_are_checked_and_each_secret_is_named() {
        let (_tmp, clone) = clone();
        write(
            &clone,
            "loop/SKILL.md",
            &format!(
                "loop v1\nuse {TOKEN}\nkey = \"sk-ant-api03-abcdefghijklmnopqrstuv\"\n\
                 aws AKIAABCDEFGHIJKLMNOP\n-----BEGIN OPENSSH PRIVATE KEY-----\n\
                 password: \"hunter2hunter2\"\napi_key = \"${{API_KEY}}\"\ntoken = \"xxxxxxxxxxxx\"\n"
            ),
        );
        let changes = changes_to_check(&clone).unwrap();
        let hits = find_secrets(&changes, &set(&["loop/SKILL.md"]));
        assert_eq!(
            kinds(&hits),
            vec![
                ("loop/SKILL.md", 2, "github_token"),
                ("loop/SKILL.md", 3, "anthropic_key"),
                ("loop/SKILL.md", 4, "aws_access_key"),
                ("loop/SKILL.md", 5, "private_key"),
                ("loop/SKILL.md", 6, "assignment"),
            ]
        );
        assert_eq!(hits[0].masked, "ghp_••••••••");
        assert_eq!(hits[4].masked, "hunt••••••••");
        assert!(!hits.iter().any(|h| h.masked.contains("hunter2hunter2")));
    }

    #[test]
    fn a_secret_already_committed_or_in_a_file_not_picked_is_not_named() {
        let (_tmp, clone) = clone();
        write(&clone, "loop/SKILL.md", &format!("loop v1\n{TOKEN}\n"));
        git_ok(&clone, &["commit", "-qam", "old secret"]);
        write(&clone, "loop/SKILL.md", &format!("loop v2\n{TOKEN}\n"));
        write(&clone, "other/SKILL.md", &format!("other {TOKEN}\n"));
        let changes = changes_to_check(&clone).unwrap();
        assert!(find_secrets(&changes, &set(&["loop/SKILL.md"])).is_empty());
        assert_eq!(
            kinds(&find_secrets(&changes, &set(&["other/SKILL.md"]))),
            vec![("other/SKILL.md", 1, "github_token")]
        );
    }

    #[test]
    fn a_file_that_cannot_be_read_as_text_is_named_as_not_checked() {
        let (_tmp, clone) = clone();
        fs::write(clone.join("loop/icon.png"), [0x89, b'P', b'N', b'G', 0, 1]).unwrap();
        write(
            &clone,
            "loop/big.md",
            &"a".repeat(SCAN_MAX_FILE_BYTES as usize + 1),
        );
        fs::remove_file(clone.join("loop/rules/a.md")).unwrap();
        let changes = changes_to_check(&clone).unwrap();
        let hits = find_secrets(
            &changes,
            &set(&["loop/icon.png", "loop/big.md", "loop/rules/a.md"]),
        );
        assert_eq!(
            kinds(&hits),
            vec![
                ("loop/big.md", 0, "too_large"),
                ("loop/icon.png", 0, "binary")
            ]
        );
    }

    #[test]
    fn only_the_picked_files_are_committed_and_the_rest_stays_as_it_was() {
        let (_tmp, clone) = clone();
        write(&clone, "loop/SKILL.md", "loop v2\n");
        write(&clone, "loop/rules/new.md", "new\n");
        fs::remove_file(clone.join("loop/rules/a.md")).unwrap();
        write(&clone, "other/SKILL.md", "other staged\n");
        git_ok(&clone, &["add", "other/SKILL.md"]);
        write(&clone, "notes.md", "untracked\n");

        let outcome = commit(
            &clone,
            "clone",
            &[
                "loop/SKILL.md".to_string(),
                "loop/rules/new.md".to_string(),
                "loop/rules/a.md".to_string(),
            ],
            "  tweak loop \n",
            &BTreeSet::new(),
        )
        .unwrap();
        let CommitOutcome::Committed { commit, files } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(files, 3);
        assert_eq!(
            git_ok(&clone, &["rev-parse", "--short", "HEAD"]).trim(),
            commit
        );
        let mut in_commit = committed_files(&clone);
        in_commit.sort();
        assert_eq!(
            in_commit,
            vec!["loop/SKILL.md", "loop/rules/a.md", "loop/rules/new.md"]
        );
        assert_eq!(
            git_ok(&clone, &["log", "-1", "--format=%s|%an"]).trim(),
            "tweak loop|Me"
        );
        // What was not picked is still there, the staged file still staged.
        assert_eq!(
            git_ok(&clone, &["status", "--porcelain"]),
            "M  other/SKILL.md\n?? notes.md\n"
        );
    }

    #[test]
    fn a_secret_blocks_the_commit_until_the_user_says_it_is_not_one() {
        let (_tmp, clone) = clone();
        write(&clone, "loop/SKILL.md", &format!("loop v1\n{TOKEN}\n"));
        let head = git_ok(&clone, &["rev-parse", "HEAD"]);
        let paths = ["loop/SKILL.md".to_string()];

        let outcome = commit(&clone, "clone", &paths, "m", &BTreeSet::new()).unwrap();
        let CommitOutcome::Blocked { hits } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(kinds(&hits), vec![("loop/SKILL.md", 2, "github_token")]);
        assert_eq!(git_ok(&clone, &["rev-parse", "HEAD"]), head);
        assert_eq!(
            git_ok(&clone, &["status", "--porcelain"]),
            " M loop/SKILL.md\n"
        );

        // An id for another text does not let it through.
        let other = BTreeSet::from([hit_id("loop/SKILL.md", 2, "github_token", "ghp_other")]);
        assert!(matches!(
            commit(&clone, "clone", &paths, "m", &other).unwrap(),
            CommitOutcome::Blocked { .. }
        ));
        let allowed = BTreeSet::from([hits[0].id.clone()]);
        assert!(matches!(
            commit(&clone, "clone", &paths, "m", &allowed).unwrap(),
            CommitOutcome::Committed { .. }
        ));
    }

    #[test]
    fn nothing_is_committed_without_a_message_or_files_or_with_files_not_changed() {
        let (_tmp, clone) = clone();
        write(&clone, "loop/SKILL.md", "loop v2\n");
        let paths = ["loop/SKILL.md".to_string()];
        let none = BTreeSet::new();
        let err = commit(&clone, "clone", &paths, "  \n", &none).unwrap_err();
        assert!(err.to_string().contains("message is required"), "{err}");
        let err = commit(&clone, "clone", &[], "m", &none).unwrap_err();
        assert!(err.to_string().contains("No files"), "{err}");
        let err = commit(&clone, "clone", &["other/SKILL.md".to_string()], "m", &none).unwrap_err();
        assert!(err.to_string().contains("has no changes"), "{err}");
        // A pathspec is taken literally, not as a pattern.
        let err = commit(&clone, "clone", &["loop/*".to_string()], "m", &none).unwrap_err();
        assert!(err.to_string().contains("has no changes"), "{err}");
        assert_eq!(git_ok(&clone, &["rev-list", "--count", "HEAD"]).trim(), "1");
    }

    #[test]
    fn a_detached_head_a_merge_or_a_conflict_blocks_the_commit() {
        let (_tmp, clone) = clone();
        git_ok(&clone, &["checkout", "-q", "--detach"]);
        write(&clone, "loop/SKILL.md", "loop v2\n");
        let paths = ["loop/SKILL.md".to_string()];
        let err = commit(&clone, "clone", &paths, "m", &BTreeSet::new()).unwrap_err();
        assert!(err.to_string().contains("Detached"), "{err}");

        git_ok(&clone, &["checkout", "-q", "main"]);
        git_ok(&clone, &["checkout", "-q", "-b", "side"]);
        git_ok(&clone, &["commit", "-qam", "side"]);
        git_ok(&clone, &["checkout", "-q", "main"]);
        write(&clone, "loop/SKILL.md", "loop main\n");
        git_ok(&clone, &["commit", "-qam", "main"]);
        let merge = Command::new("git")
            .arg("-C")
            .arg(&clone)
            .args(["merge", "-q", "side"])
            .output()
            .unwrap();
        assert!(!merge.status.success());
        let status = repo_status::read_status(&clone, "clone");
        assert_eq!(
            block_of(&status),
            Some(CommitBlock::Operation {
                name: "merge".to_string()
            })
        );
        let err = commit(&clone, "clone", &paths, "m", &BTreeSet::new()).unwrap_err();
        assert!(err.to_string().contains("merge"), "{err}");
    }

    #[test]
    fn when_git_refuses_its_message_comes_back_and_the_index_is_put_back() {
        let (_tmp, clone) = clone();
        // A hook that refuses every commit.
        let hook = clone.join(".git/hooks/pre-commit");
        fs::write(&hook, "#!/bin/sh\necho 'hook says no' >&2\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        }
        write(&clone, "loop/SKILL.md", "loop v2\n");
        write(&clone, "loop/new.md", "new\n");
        let paths = ["loop/SKILL.md".to_string(), "loop/new.md".to_string()];
        let err = commit(&clone, "clone", &paths, "m", &BTreeSet::new()).unwrap_err();
        assert!(err.to_string().contains("hook says no"), "{err}");
        assert_eq!(
            git_ok(&clone, &["status", "--porcelain"]),
            " M loop/SKILL.md\n?? loop/new.md\n"
        );
    }

    #[test]
    fn the_first_commit_of_a_clone_takes_only_the_picked_files() {
        let tmp = tempdir().unwrap();
        git_ok(tmp.path(), &["init", "-q", "-b", "main", "fresh"]);
        let clone = tmp.path().join("fresh");
        git_ok(&clone, &["config", "user.name", "Me"]);
        git_ok(&clone, &["config", "user.email", "me@example.com"]);
        write(&clone, "a/SKILL.md", "a\n");
        write(&clone, "b/SKILL.md", "b\n");
        let outcome = commit(
            &clone,
            "fresh",
            &["a/SKILL.md".to_string()],
            "first",
            &BTreeSet::new(),
        )
        .unwrap();
        assert!(
            matches!(outcome, CommitOutcome::Committed { .. }),
            "{outcome:?}"
        );
        assert_eq!(committed_files(&clone), vec!["a/SKILL.md"]);
        assert_eq!(git_ok(&clone, &["status", "--porcelain"]), "?? b/\n");
    }

    #[test]
    fn the_first_commit_is_refused_when_other_files_are_staged() {
        let tmp = tempdir().unwrap();
        git_ok(tmp.path(), &["init", "-q", "-b", "main", "fresh"]);
        let clone = tmp.path().join("fresh");
        write(&clone, "a/SKILL.md", "a\n");
        write(&clone, "b/SKILL.md", "b\n");
        git_ok(&clone, &["add", "b/SKILL.md"]);
        let err = commit(
            &clone,
            "fresh",
            &["a/SKILL.md".to_string()],
            "first",
            &BTreeSet::new(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("Other files are staged"), "{err}");
        // b stays staged; a is not left staged.
        assert_eq!(
            git_ok(&clone, &["status", "--porcelain"]),
            "A  b/SKILL.md\n?? a/\n"
        );
    }

    #[test]
    fn a_path_with_pattern_characters_is_only_that_file() {
        let (_tmp, clone) = clone();
        write(&clone, "loop/[ab].md", "brackets\n");
        write(&clone, "loop/a.md", "plain\n");
        let outcome = commit(
            &clone,
            "clone",
            &["loop/[ab].md".to_string()],
            "m",
            &BTreeSet::new(),
        )
        .unwrap();
        assert!(
            matches!(outcome, CommitOutcome::Committed { .. }),
            "{outcome:?}"
        );
        assert_eq!(committed_files(&clone), vec!["loop/[ab].md"]);
        assert_eq!(git_ok(&clone, &["status", "--porcelain"]), "?? loop/a.md\n");
    }

    #[test]
    fn a_conflict_alone_blocks_the_commit() {
        let mut status = RepoStatus::default();
        status.branch = Some("main".to_string());
        status.has_commits = true;
        assert_eq!(block_of(&status), None);
        status.conflicts = 2;
        assert_eq!(block_of(&status), Some(CommitBlock::Conflicts { count: 2 }));
    }

    #[test]
    fn each_file_belongs_to_the_deepest_skill_holding_it() {
        let skills = vec![
            ("group".to_string(), "g".to_string()),
            ("group/deep".to_string(), "d".to_string()),
            ("loop".to_string(), "l".to_string()),
        ];
        let id = |path: &str| skill_of(path, &skills).map(|(_, id)| id.as_str());
        assert_eq!(id("group/deep/SKILL.md"), Some("d"));
        assert_eq!(id("group/SKILL.md"), Some("g"));
        assert_eq!(id("loop-old/SKILL.md"), None);
        assert_eq!(id(".skill-sources.json"), None);
    }
}

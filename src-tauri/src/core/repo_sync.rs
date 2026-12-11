//! Pushing a clone's commits and pulling its upstream's (§7.1 step 6):
//! what would go where, and doing exactly that. A push is never forced; a
//! pull only fast-forwards, to the commit the user was shown, as of the last
//! fetch.

use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

use super::repo_fetch::{FETCH_TIMEOUT, git_for_fetch, run_remote};
use super::repo_library::strip_url_credentials;
use super::repo_status::{self, RepoStatus, git};

/// Most commits listed; `total` says how many there are.
const MAX_LISTED: usize = 50;

/// A commit, as listed for the user to look over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitLine {
    pub sha: String,
    pub subject: String,
    pub author: String,
    /// Seconds since the epoch.
    pub time: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitList {
    /// Newest first, at most [`MAX_LISTED`].
    pub commits: Vec<CommitLine>,
    pub total: usize,
}

fn text(root: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&git(root, args)?)
        .trim()
        .to_string())
}

fn try_text(root: &Path, args: &[&str]) -> Option<String> {
    text(root, args).ok().filter(|s| !s.is_empty())
}

/// The commits `range` (`git log` arguments) names.
fn commits(root: &Path, range: &[&str]) -> Result<CommitList> {
    let mut count_args = vec!["rev-list", "--count"];
    count_args.extend_from_slice(range);
    let total = text(root, &count_args)?
        .parse::<usize>()
        .context("Unexpected `git rev-list --count` output")?;
    let max = format!("--max-count={MAX_LISTED}");
    let mut args = vec!["log", "-z", "--format=%H%x1f%s%x1f%an%x1f%at", max.as_str()];
    args.extend_from_slice(range);
    let out = git(root, &args)?;
    let commits = out
        .split(|b| *b == 0)
        .filter(|record| !record.is_empty())
        .filter_map(|record| {
            let record = String::from_utf8_lossy(record);
            let mut fields = record.trim_start_matches('\n').split('\x1f');
            Some(CommitLine {
                sha: fields.next()?.to_string(),
                subject: fields.next()?.to_string(),
                author: fields.next()?.to_string(),
                time: fields.next()?.parse().unwrap_or(0),
            })
        })
        .collect();
    Ok(CommitList { commits, total })
}

/// The branch's upstream as a remote name and the branch there
/// (`refs/heads/main`), when it tracks one.
fn tracked(root: &Path, branch: &str) -> Option<(String, String)> {
    let out = try_text(
        root,
        &[
            "for-each-ref",
            "--format=%(upstream:remotename)%00%(upstream:remoteref)",
            &format!("refs/heads/{branch}"),
        ],
    )?;
    let (remote, merge) = out.split_once('\0')?;
    (!remote.is_empty() && merge.starts_with("refs/heads/"))
        .then(|| (remote.to_string(), merge.to_string()))
}

// ── Push ──

/// Why the clone's commits cannot be pushed now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PushBlock {
    Unreadable {
        error: String,
    },
    /// Marked as being tried out: its commits stay local.
    Trial,
    Detached,
    NoRemote,
    Operation {
        name: String,
    },
    /// The tracked branch was deleted on the remote.
    UpstreamGone {
        upstream: String,
    },
    /// The remote has commits this branch does not: a push would be refused.
    Diverged {
        behind: usize,
    },
    Nothing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushPreview {
    /// The remote's name (`origin`) and URL, credentials taken out.
    pub remote: String,
    pub url: String,
    /// The branch on the remote, such as `main`.
    pub branch: String,
    /// The remote has no such branch yet; the push creates it and the local
    /// branch then tracks it.
    pub new_branch: bool,
    /// The commit that would be pushed (full id).
    pub head: String,
    pub commits: CommitList,
    pub block: Option<PushBlock>,
}

fn push_block(status: &RepoStatus, trial: bool) -> Option<PushBlock> {
    if let Some(error) = &status.error {
        return Some(PushBlock::Unreadable {
            error: error.clone(),
        });
    }
    if trial {
        return Some(PushBlock::Trial);
    }
    if !status.has_remote {
        return Some(PushBlock::NoRemote);
    }
    if status.branch.is_none() {
        return Some(PushBlock::Detached);
    }
    if let Some(name) = status.operation {
        return Some(PushBlock::Operation {
            name: name.to_string(),
        });
    }
    if status.upstream_gone {
        return Some(PushBlock::UpstreamGone {
            upstream: status.upstream.clone().unwrap_or_default(),
        });
    }
    let behind = status.behind.unwrap_or(0);
    if behind > 0 && status.unpushed.unwrap_or(0) > 0 {
        return Some(PushBlock::Diverged { behind });
    }
    if status.unpushed.unwrap_or(0) == 0 {
        return Some(PushBlock::Nothing);
    }
    None
}

/// Where the clone's branch would be pushed and which commits would go.
pub fn push_preview(root: &Path, rel_path: &str, trial: bool) -> Result<PushPreview> {
    let status = repo_status::read_status(root, rel_path);
    let mut preview = PushPreview {
        remote: String::new(),
        url: String::new(),
        branch: String::new(),
        new_branch: false,
        head: String::new(),
        commits: CommitList {
            commits: Vec::new(),
            total: 0,
        },
        block: push_block(&status, trial),
    };
    let Some(branch) = status.branch.clone().filter(|_| status.error.is_none()) else {
        return Ok(preview);
    };
    let (remote, remote_ref, new_branch) = match tracked(root, &branch) {
        Some((remote, merge)) => (remote, merge, false),
        None => ("origin".to_string(), format!("refs/heads/{branch}"), true),
    };
    preview.url = try_text(root, &["remote", "get-url", "--push", "--", &remote])
        .map(|url| strip_url_credentials(&url))
        .unwrap_or_default();
    if preview.url.is_empty() && preview.block.is_none() {
        preview.block = Some(PushBlock::NoRemote);
    }
    preview.branch = remote_ref
        .strip_prefix("refs/heads/")
        .unwrap_or(&remote_ref)
        .to_string();
    preview.new_branch = new_branch;
    preview.head =
        try_text(root, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]).unwrap_or_default();
    if preview.block.is_none() {
        let not_remote = format!("--remotes={remote}");
        preview.commits = if new_branch {
            commits(root, &["HEAD", "--not", &not_remote])?
        } else {
            commits(root, &["@{upstream}..HEAD"])?
        };
    }
    preview.remote = remote;
    Ok(preview)
}

/// Push the clone's branch, as [`push_preview`] shows it, if `HEAD` is
/// still `expected_head`. Never forced: a remote that moved on refuses, and
/// git's reason comes back. A new branch is tracked afterwards.
pub fn push(
    root: &Path,
    rel_path: &str,
    trial: bool,
    expected_head: &str,
    proxy: Option<&str>,
) -> Result<PushPreview> {
    let preview = push_preview(root, rel_path, trial)?;
    if let Some(block) = &preview.block {
        anyhow::bail!("Cannot push {rel_path} now: {block:?}");
    }
    if preview.head != expected_head {
        anyhow::bail!("{rel_path} has new commits since you looked; look again before pushing");
    }
    let refspec = format!("{}:refs/heads/{}", preview.head, preview.branch);
    let mut cmd = git_for_fetch(root, proxy);
    cmd.args(["push", "--", &preview.remote, &refspec]);
    run_remote(cmd, FETCH_TIMEOUT, "push")?;
    if preview.new_branch {
        let branch = text(root, &["symbolic-ref", "--short", "HEAD"])?;
        git(
            root,
            &[
                "config",
                &format!("branch.{branch}.remote"),
                &preview.remote,
            ],
        )?;
        git(
            root,
            &[
                "config",
                &format!("branch.{branch}.merge"),
                &format!("refs/heads/{}", preview.branch),
            ],
        )?;
    }
    Ok(preview)
}

// ── Pull ──

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PullBlock {
    Unreadable {
        error: String,
    },
    Detached,
    NoUpstream,
    UpstreamGone {
        upstream: String,
    },
    Operation {
        name: String,
    },
    /// Changes not committed: commit them first.
    Uncommitted {
        count: usize,
    },
    /// Both sides have commits: only a merge could join them.
    Diverged {
        ahead: usize,
        behind: usize,
    },
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PulledKind {
    Changed,
    Added,
    Removed,
}

/// A skill a pull would change, add or remove.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PulledSkill {
    /// The recorded name; the folder's name for a new one.
    pub name: String,
    /// Relative to the clone.
    pub path: String,
    pub kind: PulledKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PullPreview {
    /// Such as `origin/main`.
    pub upstream: String,
    /// The upstream's commit as of the last fetch (full id), what the pull
    /// moves to.
    pub target: String,
    pub head: String,
    pub commits: CommitList,
    pub skills: Vec<PulledSkill>,
    /// Changed files in no skill.
    pub other_files: usize,
    pub block: Option<PullBlock>,
}

fn pull_block(status: &RepoStatus) -> Option<PullBlock> {
    if let Some(error) = &status.error {
        return Some(PullBlock::Unreadable {
            error: error.clone(),
        });
    }
    if status.branch.is_none() {
        return Some(PullBlock::Detached);
    }
    if let Some(name) = status.operation {
        return Some(PullBlock::Operation {
            name: name.to_string(),
        });
    }
    if status.upstream_gone {
        return Some(PullBlock::UpstreamGone {
            upstream: status.upstream.clone().unwrap_or_default(),
        });
    }
    if status.upstream.is_none() {
        return Some(PullBlock::NoUpstream);
    }
    let behind = status.behind.unwrap_or(0);
    if behind == 0 {
        return Some(PullBlock::Nothing);
    }
    let ahead = status.unpushed.unwrap_or(0);
    if ahead > 0 {
        return Some(PullBlock::Diverged { ahead, behind });
    }
    if status.uncommitted > 0 {
        return Some(PullBlock::Uncommitted {
            count: status.uncommitted,
        });
    }
    None
}

/// The skills (`(rel_path, name)` of those recorded in the clone) the files
/// changed from `head` to `target` belong to, new skills by their
/// `SKILL.md`, and how many changed files are in none.
fn pulled_skills(
    root: &Path,
    head: &str,
    target: &str,
    skills: &[(String, String)],
) -> Result<(Vec<PulledSkill>, usize)> {
    let out = git(
        root,
        &["diff", "--name-status", "--no-renames", "-z", head, target],
    )?;
    let mut fields = out.split(|b| *b == 0).filter(|f| !f.is_empty());
    let mut found: Vec<PulledSkill> = Vec::new();
    let mut other = 0;
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        let status = status.first().copied().unwrap_or(b'M');
        let path = String::from_utf8_lossy(path).into_owned();
        let is_skill_md = path == "SKILL.md" || path.ends_with("/SKILL.md");
        let folder = path
            .rsplit_once('/')
            .map_or(String::new(), |(dir, _)| dir.to_string());
        let (name, rel, kind) = match super::repo_commit::skill_of(&path, skills) {
            Some((rel, name)) => {
                let removed = status == b'D' && is_skill_md && folder == *rel;
                let kind = if removed {
                    PulledKind::Removed
                } else {
                    PulledKind::Changed
                };
                (name.clone(), rel.clone(), kind)
            }
            None if is_skill_md && status == b'A' => {
                let name = folder.rsplit('/').next().unwrap_or(&folder).to_string();
                (name, folder.clone(), PulledKind::Added)
            }
            None => {
                other += 1;
                continue;
            }
        };
        match found.iter_mut().find(|s| s.path == rel) {
            Some(skill) => {
                if kind != PulledKind::Changed {
                    skill.kind = kind;
                }
            }
            None => found.push(PulledSkill {
                name,
                path: rel,
                kind,
            }),
        }
    }
    // Files of a new skill other than its SKILL.md were counted as in none.
    let new_dirs: Vec<String> = found
        .iter()
        .filter(|s| s.kind == PulledKind::Added)
        .map(|s| s.path.clone())
        .collect();
    if !new_dirs.is_empty() {
        let out = git(
            root,
            &["diff", "--name-only", "--no-renames", "-z", head, target],
        )?;
        let in_new = out
            .split(|b| *b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            .filter(|p| {
                super::repo_commit::skill_of(p, skills).is_none()
                    && !(p == "SKILL.md" || p.ends_with("/SKILL.md"))
                    && new_dirs
                        .iter()
                        .any(|dir| dir.is_empty() || p.starts_with(&format!("{dir}/")))
            })
            .count();
        other -= in_new;
    }
    found.sort_by(|a, b| a.name.cmp(&b.name).then(a.path.cmp(&b.path)));
    Ok((found, other))
}

/// What pulling the upstream, as of the last fetch, would bring.
pub fn pull_preview(
    root: &Path,
    rel_path: &str,
    skills: &[(String, String)],
) -> Result<PullPreview> {
    let status = repo_status::read_status(root, rel_path);
    let mut preview = PullPreview {
        upstream: status.upstream.clone().unwrap_or_default(),
        target: String::new(),
        head: String::new(),
        commits: CommitList {
            commits: Vec::new(),
            total: 0,
        },
        skills: Vec::new(),
        other_files: 0,
        block: pull_block(&status),
    };
    if matches!(
        preview.block,
        Some(
            PullBlock::Unreadable { .. }
                | PullBlock::Detached
                | PullBlock::NoUpstream
                | PullBlock::UpstreamGone { .. }
                | PullBlock::Nothing
        )
    ) {
        return Ok(preview);
    }
    preview.head = text(root, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    preview.target = text(root, &["rev-parse", "--verify", "@{upstream}^{commit}"])?;
    preview.commits = commits(root, &["HEAD..@{upstream}"])?;
    let base = text(root, &["merge-base", "HEAD", "@{upstream}"])?;
    (preview.skills, preview.other_files) = pulled_skills(root, &base, &preview.target, skills)?;
    Ok(preview)
}

/// Fast-forward the clone to `target` if it is still what the upstream was
/// at and `HEAD` is still `expected_head`, nothing stands in the way, and
/// `target` comes after `HEAD`. Never merges.
pub fn pull(
    root: &Path,
    rel_path: &str,
    skills: &[(String, String)],
    expected_head: &str,
    target: &str,
) -> Result<PullPreview> {
    let preview = pull_preview(root, rel_path, skills)?;
    if let Some(block) = &preview.block {
        anyhow::bail!("Cannot pull {rel_path} now: {block:?}");
    }
    if preview.head != expected_head || preview.target != target {
        anyhow::bail!(
            "{rel_path} or its upstream changed since you looked; look again before pulling"
        );
    }
    let output = repo_status::git_in(root)
        .env("GIT_MERGE_AUTOEDIT", "no")
        .args(["merge", "--ff-only", "--no-edit", target])
        .stdin(std::process::Stdio::null())
        .output()
        .context("Failed to run git")?;
    if !output.status.success() {
        anyhow::bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(preview)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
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

    fn write(dir: &Path, file: &str, body: &str) {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn commit(dir: &Path, file: &str, body: &str, message: &str) {
        write(dir, file, body);
        run(dir, &["add", "-A"]);
        run(dir, &["commit", "-qm", message]);
    }

    /// A bare remote, my clone of it and another clone that pushes as the
    /// author would.
    struct Fx {
        tmp: TempDir,
        mine: PathBuf,
        other: PathBuf,
    }

    impl Fx {
        fn new() -> Self {
            let tmp = tempdir().unwrap();
            run(
                tmp.path(),
                &["init", "-q", "--bare", "-b", "main", "remote.git"],
            );
            run(tmp.path(), &["clone", "-q", "remote.git", "mine"]);
            let mine = tmp.path().join("mine");
            run(&mine, &["checkout", "-q", "-B", "main"]);
            run(&mine, &["config", "user.name", "Me"]);
            run(&mine, &["config", "user.email", "me@example.com"]);
            commit(&mine, "loop/SKILL.md", "loop v1\n", "init");
            commit(&mine, "review/SKILL.md", "review v1\n", "review");
            run(&mine, &["push", "-q", "-u", "origin", "main"]);
            run(tmp.path(), &["clone", "-q", "remote.git", "other"]);
            let other = tmp.path().join("other");
            Fx { tmp, mine, other }
        }

        fn remote_head(&self, branch: &str) -> String {
            run(
                &self.tmp.path().join("remote.git"),
                &["rev-parse", &format!("refs/heads/{branch}")],
            )
        }

        fn author_pushes(&self, file: &str, body: &str, message: &str) {
            run(&self.other, &["pull", "-q"]);
            commit(&self.other, file, body, message);
            run(&self.other, &["push", "-q", "origin", "main"]);
            run(&self.mine, &["fetch", "-q"]);
        }

        fn head(&self) -> String {
            run(&self.mine, &["rev-parse", "HEAD"])
        }
    }

    fn skills() -> Vec<(String, String)> {
        vec![
            ("loop".to_string(), "skillevol-loop".to_string()),
            ("review".to_string(), "swift-review".to_string()),
        ]
    }

    fn subjects(list: &CommitList) -> Vec<&str> {
        list.commits.iter().map(|c| c.subject.as_str()).collect()
    }

    #[test]
    fn a_push_shows_where_and_what_then_pushes_exactly_that() {
        let fx = Fx::new();
        commit(&fx.mine, "loop/SKILL.md", "loop v2\n", "tweak loop");
        commit(&fx.mine, "loop/notes.md", "n\n", "add notes");

        let preview = push_preview(&fx.mine, "mine", false).unwrap();
        assert_eq!(preview.block, None);
        assert_eq!(preview.remote, "origin");
        assert!(preview.url.ends_with("remote.git"), "{}", preview.url);
        assert_eq!(preview.branch, "main");
        assert!(!preview.new_branch);
        assert_eq!(subjects(&preview.commits), vec!["add notes", "tweak loop"]);
        assert_eq!(preview.commits.total, 2);
        assert_eq!(preview.commits.commits[0].author, "t");
        assert_eq!(preview.head, fx.head());

        push(&fx.mine, "mine", false, &preview.head, None).unwrap();
        assert_eq!(fx.remote_head("main"), fx.head());
        let after = push_preview(&fx.mine, "mine", false).unwrap();
        assert_eq!(after.block, Some(PushBlock::Nothing));
    }

    #[test]
    fn a_push_refuses_commits_made_after_the_preview() {
        let fx = Fx::new();
        commit(&fx.mine, "loop/SKILL.md", "loop v2\n", "shown");
        let preview = push_preview(&fx.mine, "mine", false).unwrap();
        commit(&fx.mine, "loop/SKILL.md", "loop v3\n", "not shown");
        let before = fx.remote_head("main");
        let err = push(&fx.mine, "mine", false, &preview.head, None).unwrap_err();
        assert!(err.to_string().contains("look again"), "{err}");
        assert_eq!(fx.remote_head("main"), before);
    }

    #[test]
    fn a_rejected_push_says_why_and_forces_nothing() {
        let fx = Fx::new();
        commit(&fx.mine, "loop/SKILL.md", "mine\n", "mine");
        // The author pushed in the meantime, not fetched yet: the app does
        // not know, so git refuses.
        run(&fx.other, &["pull", "-q"]);
        commit(&fx.other, "review/SKILL.md", "author\n", "author");
        run(&fx.other, &["push", "-q", "origin", "main"]);
        let authors = fx.remote_head("main");

        let preview = push_preview(&fx.mine, "mine", false).unwrap();
        assert_eq!(preview.block, None);
        let err = push(&fx.mine, "mine", false, &preview.head, None).unwrap_err();
        assert!(err.to_string().contains("rejected"), "{err}");
        assert_eq!(fx.remote_head("main"), authors);

        // Once fetched, the app says so before trying.
        run(&fx.mine, &["fetch", "-q"]);
        let preview = push_preview(&fx.mine, "mine", false).unwrap();
        assert_eq!(preview.block, Some(PushBlock::Diverged { behind: 1 }));
    }

    #[test]
    fn a_trial_or_detached_clone_is_not_pushed() {
        let fx = Fx::new();
        commit(&fx.mine, "loop/SKILL.md", "v2\n", "local");
        let preview = push_preview(&fx.mine, "mine", true).unwrap();
        assert_eq!(preview.block, Some(PushBlock::Trial));
        let err = push(&fx.mine, "mine", true, &fx.head(), None).unwrap_err();
        assert!(err.to_string().contains("Trial"), "{err}");

        run(&fx.mine, &["checkout", "-q", "--detach"]);
        let preview = push_preview(&fx.mine, "mine", false).unwrap();
        assert_eq!(preview.block, Some(PushBlock::Detached));
    }

    #[test]
    fn a_branch_tracking_nothing_is_pushed_as_a_new_branch_and_then_tracks_it() {
        let fx = Fx::new();
        run(&fx.mine, &["checkout", "-q", "-b", "try-x"]);
        commit(&fx.mine, "loop/SKILL.md", "try\n", "try x");
        let preview = push_preview(&fx.mine, "mine", false).unwrap();
        assert_eq!(preview.block, None);
        assert!(preview.new_branch);
        assert_eq!(preview.branch, "try-x");
        assert_eq!(subjects(&preview.commits), vec!["try x"]);

        push(&fx.mine, "mine", false, &preview.head, None).unwrap();
        assert_eq!(fx.remote_head("try-x"), fx.head());
        assert_eq!(
            run(&fx.mine, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
            "origin/try-x"
        );
    }

    #[test]
    fn a_branch_deleted_on_the_remote_is_neither_pushed_nor_pulled() {
        let fx = Fx::new();
        run(&fx.mine, &["checkout", "-q", "-b", "feat"]);
        run(&fx.mine, &["push", "-q", "-u", "origin", "feat"]);
        run(&fx.other, &["push", "-q", "origin", "--delete", "feat"]);
        run(&fx.mine, &["fetch", "-q", "--prune"]);
        commit(&fx.mine, "loop/SKILL.md", "v2\n", "local");
        let push = push_preview(&fx.mine, "mine", false).unwrap();
        assert_eq!(
            push.block,
            Some(PushBlock::UpstreamGone {
                upstream: "origin/feat".to_string()
            })
        );
        let pull = pull_preview(&fx.mine, "mine", &skills()).unwrap();
        assert_eq!(
            pull.block,
            Some(PullBlock::UpstreamGone {
                upstream: "origin/feat".to_string()
            })
        );
    }

    #[test]
    fn a_push_url_shows_no_credentials() {
        let fx = Fx::new();
        commit(&fx.mine, "loop/SKILL.md", "v2\n", "c");
        run(
            &fx.mine,
            &[
                "remote",
                "set-url",
                "--push",
                "origin",
                "https://me:ghp_secret@github.com/me/my-skills.git",
            ],
        );
        let preview = push_preview(&fx.mine, "mine", false).unwrap();
        assert_eq!(preview.url, "https://github.com/me/my-skills.git");
    }

    #[test]
    fn a_pull_lists_the_commits_and_skills_it_brings_then_fast_forwards() {
        let fx = Fx::new();
        fx.author_pushes("loop/SKILL.md", "loop v2\n", "loop v2");
        fx.author_pushes("loop/rules/a.md", "a\n", "loop rule");
        fx.author_pushes("fresh/SKILL.md", "fresh\n", "new skill");
        fx.author_pushes("fresh/guide.md", "g\n", "fresh guide");
        fx.author_pushes("README.md", "r\n", "readme");
        run(&fx.other, &["rm", "-q", "review/SKILL.md"]);
        run(&fx.other, &["commit", "-qm", "drop review"]);
        run(&fx.other, &["push", "-q", "origin", "main"]);
        run(&fx.mine, &["fetch", "-q"]);

        let preview = pull_preview(&fx.mine, "mine", &skills()).unwrap();
        assert_eq!(preview.block, None);
        assert_eq!(preview.upstream, "origin/main");
        assert_eq!(preview.commits.total, 6);
        assert_eq!(subjects(&preview.commits)[0], "drop review");
        let kinds: Vec<(&str, &str, PulledKind)> = preview
            .skills
            .iter()
            .map(|s| (s.name.as_str(), s.path.as_str(), s.kind))
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("fresh", "fresh", PulledKind::Added),
                ("skillevol-loop", "loop", PulledKind::Changed),
                ("swift-review", "review", PulledKind::Removed),
            ]
        );
        assert_eq!(preview.other_files, 1, "README.md");

        pull(&fx.mine, "mine", &skills(), &preview.head, &preview.target).unwrap();
        assert_eq!(fx.head(), preview.target);
        assert_eq!(
            fs::read_to_string(fx.mine.join("loop/SKILL.md")).unwrap(),
            "loop v2\n"
        );
    }

    #[test]
    fn a_pull_goes_only_as_far_as_what_was_shown() {
        let fx = Fx::new();
        fx.author_pushes("loop/SKILL.md", "loop v2\n", "shown");
        let preview = pull_preview(&fx.mine, "mine", &skills()).unwrap();
        fx.author_pushes("loop/SKILL.md", "loop v3\n", "not shown");
        let head = fx.head();
        let err = pull(&fx.mine, "mine", &skills(), &preview.head, &preview.target).unwrap_err();
        assert!(err.to_string().contains("look again"), "{err}");
        assert_eq!(fx.head(), head);
    }

    #[test]
    fn a_pull_waits_for_my_changes_and_never_merges() {
        let fx = Fx::new();
        fx.author_pushes("review/SKILL.md", "review v2\n", "author");
        write(&fx.mine, "loop/SKILL.md", "mine, not committed\n");
        let preview = pull_preview(&fx.mine, "mine", &skills()).unwrap();
        assert_eq!(preview.block, Some(PullBlock::Uncommitted { count: 1 }));
        // What it would bring is still shown.
        assert_eq!(preview.commits.total, 1);
        let err = pull(&fx.mine, "mine", &skills(), &preview.head, &preview.target).unwrap_err();
        assert!(err.to_string().contains("Uncommitted"), "{err}");

        run(&fx.mine, &["commit", "-qam", "mine"]);
        let preview = pull_preview(&fx.mine, "mine", &skills()).unwrap();
        assert_eq!(
            preview.block,
            Some(PullBlock::Diverged {
                ahead: 1,
                behind: 1
            })
        );
        let head = fx.head();
        assert!(pull(&fx.mine, "mine", &skills(), &preview.head, &preview.target).is_err());
        assert_eq!(fx.head(), head);
    }

    #[test]
    fn nothing_to_pull_or_no_upstream_says_so() {
        let fx = Fx::new();
        let preview = pull_preview(&fx.mine, "mine", &skills()).unwrap();
        assert_eq!(preview.block, Some(PullBlock::Nothing));
        run(&fx.mine, &["checkout", "-q", "-b", "local-only"]);
        let preview = pull_preview(&fx.mine, "mine", &skills()).unwrap();
        assert_eq!(preview.block, Some(PullBlock::NoUpstream));
    }
}

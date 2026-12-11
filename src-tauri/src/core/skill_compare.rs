//! Comparing a skill on disk with a version of it the user picks (§7.1
//! step 7): the author's, for a skill moved in from a trial clone, else the
//! remote's, for a skill in a clone whose branch tracks one. Read-only: what
//! to take from the other side is the user's to copy.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::Serialize;

use super::repo_library;
use super::repo_skill_diff::{self, Changes, Limits};
use super::repo_status::git;
use super::source_tracking;

/// Most versions listed; `total` says how many there are.
const MAX_VERSIONS: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// The author of a skill moved in, from the app's copy of their
    /// repository.
    Author,
    /// The remote the clone's branch tracks.
    Remote,
}

/// A commit that changed the skill on the other side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Version {
    pub sha: String,
    pub subject: String,
    pub author: String,
    /// Seconds since the epoch.
    pub time: i64,
    /// The version the user's copy started from: the one it was taken at,
    /// or the last one the branch shares with the remote.
    pub start: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Versions {
    pub side: Side,
    /// The author's repository, or the upstream (`origin/main`).
    pub label: String,
    /// Newest first, at most [`MAX_VERSIONS`], then the start version if it
    /// is older.
    pub versions: Vec<Version>,
    pub total: usize,
    /// The author's repository has not been fetched yet.
    pub not_fetched: bool,
    /// Why the versions could not be listed.
    pub error: Option<String>,
}

#[derive(Debug)]
pub struct Compared {
    /// The other side's version → the files on disk.
    pub changes: Changes,
    /// The skill is not in that version: every file shows as added.
    pub missing: bool,
}

struct Target {
    side: Side,
    label: String,
    /// The repository the versions are read from.
    repo: PathBuf,
    /// The newest version; `None` before the first fetch.
    tip: Option<String>,
    /// Where the skill is there, `/`-separated; `""` for the root.
    paths: Vec<String>,
    /// The commit the user's copy started from.
    start: Option<String>,
    /// The skill in the clone, relative to `root`.
    rel: String,
}

fn text(repo: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&git(repo, args)?)
        .trim()
        .to_string())
}

fn target(root: &Path, skill_dir: &Path) -> Option<Target> {
    // A skill can be the whole clone.
    let rel = if skill_dir == root {
        String::new()
    } else {
        repo_library::rel_string(skill_dir, root)?
    };
    if let Some(author) = source_tracking::author_versions(root, skill_dir) {
        return Some(Target {
            side: Side::Author,
            label: repo_library::strip_url_credentials(&author.url),
            repo: author.cache,
            tip: author.latest,
            paths: author.paths,
            start: Some(author.taken),
            rel,
        });
    }
    let upstream = repo_skill_diff::upstream_of(root)?;
    let tip = text(
        root,
        &["rev-parse", "--verify", &format!("{upstream}^{{commit}}")],
    )
    .ok()?;
    let start = text(root, &["merge-base", "HEAD", &tip]).ok();
    Some(Target {
        side: Side::Remote,
        label: upstream,
        repo: root.to_path_buf(),
        tip: Some(tip),
        paths: vec![rel.clone()],
        start,
        rel,
    })
}

/// `git log`/`rev-list` arguments limiting to the skill's paths, as named:
/// a folder called `a*` is not every folder starting with `a`. An empty path
/// is the whole repository, as git runs at its root.
fn pathspecs(paths: &[String]) -> Vec<String> {
    let mut specs = vec!["--".to_string()];
    specs.extend(paths.iter().map(|path| format!(":(literal){path}")));
    specs
}

fn log(repo: &Path, rev: &str, specs: &[String], max: usize) -> Result<Vec<Version>> {
    let max = format!("--max-count={max}");
    let mut args = vec![
        "log",
        "-z",
        "--format=%H%x1f%s%x1f%an%x1f%at",
        max.as_str(),
        rev,
    ];
    args.extend(specs.iter().map(String::as_str));
    let out = git(repo, &args)?;
    Ok(out
        .split(|b| *b == 0)
        .filter(|record| !record.is_empty())
        .filter_map(|record| {
            let record = String::from_utf8_lossy(record);
            let mut fields = record.trim_start_matches('\n').split('\x1f');
            Some(Version {
                sha: fields.next()?.to_string(),
                subject: fields.next()?.to_string(),
                author: fields.next()?.to_string(),
                time: fields.next()?.parse().unwrap_or(0),
                start: false,
            })
        })
        .collect())
}

fn is_ancestor(repo: &Path, commit: &str, of: &str) -> bool {
    git(repo, &["merge-base", "--is-ancestor", commit, of]).is_ok()
}

fn list(target: &Target, tip: &str) -> Result<(Vec<Version>, usize)> {
    let specs = pathspecs(&target.paths);
    let mut count_args = vec!["rev-list", "--count", tip];
    count_args.extend(specs.iter().map(String::as_str));
    let total = text(&target.repo, &count_args)?.parse::<usize>()?;
    let mut versions = log(&target.repo, tip, &specs, MAX_VERSIONS)?;
    // The version the copy started from is the last one that changed the
    // skill at or before the commit it started at.
    let start = target
        .start
        .as_deref()
        .filter(|start| is_ancestor(&target.repo, start, tip))
        .and_then(|start| log(&target.repo, start, &specs, 1).ok())
        .and_then(|found| found.into_iter().next());
    if let Some(mut start) = start {
        match versions.iter_mut().find(|v| v.sha == start.sha) {
            Some(listed) => listed.start = true,
            None => {
                start.start = true;
                versions.push(start);
            }
        }
    }
    Ok((versions, total))
}

/// The versions of the skill at `skill_dir` in the clone at `root` to
/// compare with; `None` when it was not moved in and the branch tracks
/// nothing.
pub fn versions(root: &Path, skill_dir: &Path) -> Option<Versions> {
    let target = target(root, skill_dir)?;
    let mut versions = Versions {
        side: target.side,
        label: target.label.clone(),
        versions: Vec::new(),
        total: 0,
        not_fetched: target.tip.is_none(),
        error: None,
    };
    if let Some(tip) = &target.tip {
        match list(&target, tip) {
            Ok((listed, total)) => {
                versions.versions = listed;
                versions.total = total;
            }
            Err(err) => versions.error = Some(format!("{err:#}")),
        }
    }
    Some(versions)
}

/// The version `sha` of the skill at `skill_dir` against the files on disk.
pub fn compare_at(root: &Path, skill_dir: &Path, sha: &str, limits: Limits) -> Result<Compared> {
    if sha.len() < 7 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("'{sha}' is not a commit id");
    }
    let Some(target) = target(root, skill_dir) else {
        bail!("The skill has no other side to compare with");
    };
    let Some(tip) = &target.tip else {
        bail!("The author's repository has not been fetched yet");
    };
    if !is_ancestor(&target.repo, sha, tip) {
        bail!("{sha} is not in the history of {}", target.label);
    }
    // Where it was taken from, while it is there; then where the author
    // moved it.
    let found = target.paths.iter().find(|path| {
        text(&target.repo, &["cat-file", "-t", &format!("{sha}:{path}")])
            .is_ok_and(|kind| kind == "tree")
    });
    let (tree, missing) = match found {
        Some(path) => (format!("{sha}:{path}"), false),
        None => (repo_skill_diff::empty_tree(&target.repo)?, true),
    };
    let changes =
        repo_skill_diff::tree_against_files(&target.repo, &tree, root, &target.rel, limits)?;
    Ok(Compared { changes, missing })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use tempfile::{TempDir, tempdir};

    const LIMITS: Limits = Limits {
        max_files: 100,
        max_file_bytes: 1024 * 1024,
    };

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

    /// A remote, a work clone pushing to it and the user's clone `clone`.
    struct Repos {
        tmp: TempDir,
    }

    impl Repos {
        fn new() -> Self {
            let tmp = tempdir().unwrap();
            run(
                tmp.path(),
                &["init", "-q", "--bare", "-b", "main", "remote.git"],
            );
            run(tmp.path(), &["clone", "-q", "remote.git", "work"]);
            let repos = Repos { tmp };
            run(&repos.work(), &["checkout", "-q", "-B", "main"]);
            repos
        }

        fn work(&self) -> PathBuf {
            self.tmp.path().join("work")
        }

        fn clone(&self) -> PathBuf {
            self.tmp.path().join("clone")
        }

        /// Write files in `dir` and commit them as `message`.
        fn commit(&self, dir: &Path, files: &[(&str, Option<&str>)], message: &str) -> String {
            for (path, body) in files {
                let path = dir.join(path);
                match body {
                    Some(body) => {
                        fs::create_dir_all(path.parent().unwrap()).unwrap();
                        fs::write(path, body).unwrap();
                    }
                    None => fs::remove_file(path).unwrap(),
                }
            }
            run(dir, &["add", "-A"]);
            run(dir, &["commit", "-q", "-m", message]);
            run(dir, &["rev-parse", "HEAD"])
        }

        fn push(&self) {
            run(&self.work(), &["push", "-q", "origin", "main"]);
        }

        fn take(&self) {
            run(self.tmp.path(), &["clone", "-q", "remote.git", "clone"]);
        }

        fn pull(&self) {
            run(&self.clone(), &["fetch", "-q"]);
        }

        fn subjects(&self, skill: &str) -> Vec<(String, bool)> {
            let versions = versions(&self.clone(), &self.clone().join(skill)).unwrap();
            assert_eq!(versions.error, None);
            versions
                .versions
                .into_iter()
                .map(|v| (v.subject, v.start))
                .collect()
        }
    }

    fn listed(compared: &Compared) -> Vec<String> {
        compared
            .changes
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
    fn the_remotes_versions_of_a_skill_are_listed_newest_first_with_where_mine_started() {
        let repos = Repos::new();
        let work = repos.work();
        repos.commit(&work, &[("a/SKILL.md", Some("one"))], "a one");
        repos.commit(&work, &[("b/SKILL.md", Some("b"))], "b only");
        repos.commit(&work, &[("a/SKILL.md", Some("two"))], "a two");
        repos.push();
        repos.take();
        repos.commit(&work, &[("a/SKILL.md", Some("three"))], "a three");
        repos.push();
        repos.pull();

        let versions = versions(&repos.clone(), &repos.clone().join("a")).unwrap();
        assert_eq!(versions.side, Side::Remote);
        assert_eq!(versions.label, "origin/main");
        assert_eq!(versions.total, 3);
        assert!(!versions.not_fetched);
        assert_eq!(
            repos.subjects("a"),
            vec![
                ("a three".to_string(), false),
                ("a two".to_string(), true),
                ("a one".to_string(), false),
            ]
        );
    }

    #[test]
    fn a_skill_in_a_clone_tracking_nothing_has_nothing_to_compare_with() {
        let repos = Repos::new();
        let work = repos.work();
        repos.commit(&work, &[("a/SKILL.md", Some("one"))], "a one");
        run(&work, &["checkout", "-q", "-b", "local"]);
        assert_eq!(versions(&work, &work.join("a")), None);
        let err = compare_at(&work, &work.join("a"), &"0".repeat(40), LIMITS).unwrap_err();
        assert!(err.to_string().contains("no other side"), "{err:#}");
    }

    #[test]
    fn a_picked_version_is_compared_with_the_files_on_disk() {
        let repos = Repos::new();
        let work = repos.work();
        let one = repos.commit(
            &work,
            &[("a/SKILL.md", Some("one")), ("a/old.md", Some("old"))],
            "a one",
        );
        let two = repos.commit(
            &work,
            &[("a/SKILL.md", Some("two")), ("a/old.md", None)],
            "a two",
        );
        repos.push();
        repos.take();
        let clone = repos.clone();
        fs::write(clone.join("a/mine.md"), "mine").unwrap();

        let at_two = compare_at(&clone, &clone.join("a"), &two, LIMITS).unwrap();
        assert!(!at_two.missing);
        assert_eq!(listed(&at_two), vec!["A mine.md"]);
        let at_one = compare_at(&clone, &clone.join("a"), &one, LIMITS).unwrap();
        assert_eq!(listed(&at_one), vec!["M SKILL.md", "A mine.md", "D old.md"]);
    }

    #[test]
    fn a_version_without_the_skill_shows_every_file_added() {
        let repos = Repos::new();
        let work = repos.work();
        let before = repos.commit(&work, &[("b/SKILL.md", Some("b"))], "b");
        repos.commit(&work, &[("a/SKILL.md", Some("one"))], "a one");
        repos.push();
        repos.take();
        let clone = repos.clone();
        let compared = compare_at(&clone, &clone.join("a"), &before, LIMITS).unwrap();
        assert!(compared.missing);
        assert_eq!(listed(&compared), vec!["A SKILL.md"]);
    }

    #[test]
    fn only_versions_in_the_remotes_history_are_compared() {
        let repos = Repos::new();
        let work = repos.work();
        repos.commit(&work, &[("a/SKILL.md", Some("one"))], "a one");
        repos.push();
        repos.take();
        let clone = repos.clone();
        let local = repos.commit(&clone, &[("a/SKILL.md", Some("mine"))], "mine");
        let err = compare_at(&clone, &clone.join("a"), &local, LIMITS).unwrap_err();
        assert!(
            err.to_string()
                .contains("not in the history of origin/main"),
            "{err:#}"
        );
        for bad in ["--output=x", "HEAD", "abc"] {
            let err = compare_at(&clone, &clone.join("a"), bad, LIMITS).unwrap_err();
            assert!(
                err.to_string().contains("is not a commit id"),
                "{bad}: {err:#}"
            );
        }
    }

    #[test]
    fn a_start_older_than_the_listed_versions_is_listed_last() {
        let repos = Repos::new();
        let work = repos.work();
        repos.commit(&work, &[("a/SKILL.md", Some("0"))], "a 0");
        repos.push();
        repos.take();
        for i in 1..=MAX_VERSIONS {
            let body = i.to_string();
            repos.commit(&work, &[("a/SKILL.md", Some(&body))], &format!("a {i}"));
        }
        repos.push();
        repos.pull();
        let versions = versions(&repos.clone(), &repos.clone().join("a")).unwrap();
        assert_eq!(versions.total, MAX_VERSIONS + 1);
        assert_eq!(versions.versions.len(), MAX_VERSIONS + 1);
        let last = versions.versions.last().unwrap();
        assert_eq!((last.subject.as_str(), last.start), ("a 0", true));
        assert!(versions.versions[..MAX_VERSIONS].iter().all(|v| !v.start));
    }

    #[test]
    fn a_skill_at_the_root_lists_every_commit() {
        let repos = Repos::new();
        let work = repos.work();
        repos.commit(&work, &[("SKILL.md", Some("one"))], "one");
        repos.commit(&work, &[("docs/x.md", Some("x"))], "docs");
        repos.push();
        repos.take();
        let clone = repos.clone();
        let versions = versions(&clone, &clone).unwrap();
        assert_eq!(versions.total, 2);
        assert_eq!(versions.versions[0].subject, "docs");
        assert!(versions.versions[0].start);
    }

    #[test]
    fn a_folder_named_like_a_pattern_lists_only_its_own_versions() {
        let repos = Repos::new();
        let work = repos.work();
        repos.commit(&work, &[("a*/SKILL.md", Some("star"))], "star");
        repos.commit(&work, &[("ab/SKILL.md", Some("ab"))], "ab");
        repos.push();
        repos.take();
        let subjects: Vec<String> = repos.subjects("a*").into_iter().map(|s| s.0).collect();
        assert_eq!(subjects, vec!["star"]);
    }

    #[test]
    fn a_version_where_the_skill_was_a_file_has_it_missing() {
        let repos = Repos::new();
        let work = repos.work();
        let file = repos.commit(&work, &[("a", Some("a file"))], "a file");
        fs::remove_file(work.join("a")).unwrap();
        repos.commit(&work, &[("a/SKILL.md", Some("one"))], "a one");
        repos.push();
        repos.take();
        let clone = repos.clone();
        let compared = compare_at(&clone, &clone.join("a"), &file, LIMITS).unwrap();
        assert!(compared.missing);
        assert_eq!(listed(&compared), vec!["A SKILL.md"]);
    }
}

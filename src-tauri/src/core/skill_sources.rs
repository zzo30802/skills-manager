//! Where the skills in a clone came from: `.skill-sources.json` at the root
//! of the clone a skill was moved into from a trial clone, kept in git with
//! the skills. Each entry names the skill's folder in the clone and the
//! author's repository, branch, commit and folder it was copied from, so the
//! author's later changes can be told apart from the user's own.
//!
//! Also what the move needs to read from the trial clone: that source, and
//! the files git sees in the skill.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::repo_library::strip_url_credentials;
use super::repo_status::git;

pub const SOURCES_FILE: &str = ".skill-sources.json";
const SCHEMA_VERSION: u32 = 1;

/// The author's side of a skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSource {
    /// The remote's URL, without credentials.
    pub url: String,
    /// The author's branch; `None` when the trial clone was on no branch.
    pub branch: Option<String>,
    /// The author's last commit the copy was taken from.
    pub commit: String,
    /// The skill's folder in the author's repository, `/`-separated; `""`
    /// when the repository is the skill.
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceEntry {
    /// The skill's folder in this clone, `/`-separated.
    pub path: String,
    pub source: SkillSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcesFile {
    pub schema_version: u32,
    pub skills: Vec<SourceEntry>,
}

impl Default for SourcesFile {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            skills: Vec::new(),
        }
    }
}

impl SourcesFile {
    /// Add `entry`, replacing one for the same folder.
    pub fn put(&mut self, entry: SourceEntry) {
        self.skills.retain(|e| e.path != entry.path);
        self.skills.push(entry);
        self.skills.sort_by(|a, b| a.path.cmp(&b.path));
    }
}

pub fn sources_path(root: &Path) -> PathBuf {
    root.join(SOURCES_FILE)
}

/// The sources file of the clone at `root`; empty when there is none. An
/// unreadable or unknown file is an error, never read as empty: writing over
/// it would lose the user's records.
pub fn read(root: &Path) -> Result<SourcesFile> {
    let path = sources_path(root);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SourcesFile::default());
        }
        Err(err) => return Err(err).with_context(|| format!("Cannot read {}", path.display())),
    };
    let file: SourcesFile = serde_json::from_str(&raw)
        .with_context(|| format!("{} is not a valid sources file", path.display()))?;
    if file.schema_version != SCHEMA_VERSION {
        bail!(
            "{} has version {}, which this app does not know",
            path.display(),
            file.schema_version
        );
    }
    Ok(file)
}

/// Write the sources file of the clone at `root`, two-space indented with a
/// final newline so that git shows each change as a few lines.
pub fn write(root: &Path, file: &SourcesFile) -> Result<()> {
    let path = sources_path(root);
    let mut bytes = serde_json::to_vec_pretty(file)?;
    bytes.push(b'\n');
    let tmp = root.join(format!("{SOURCES_FILE}.tmp-{}", uuid::Uuid::new_v4()));
    let written = (|| -> std::io::Result<()> {
        let mut out = std::fs::File::create(&tmp)?;
        out.write_all(&bytes)?;
        out.sync_all()?;
        std::fs::rename(&tmp, &path)
    })();
    if let Err(err) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("Cannot write {}", path.display()));
    }
    Ok(())
}

/// A remote URL reduced to host and path, so that the HTTPS and SSH forms of
/// one repository match: `https://github.com/a/b.git`, `git@github.com:a/b`
/// and `ssh://git@github.com/a/b/` all give `github.com/a/b`.
pub fn url_key(url: &str) -> String {
    let url = strip_url_credentials(url.trim());
    let rest = match url.find("://") {
        Some(i) => url[i + 3..].to_string(),
        None => match url.split_once(':') {
            // scp-style `user@host:path`; a Windows drive or a bare path has
            // no `@` before the colon.
            Some((host, path)) if host.contains('@') && !host.contains('/') => {
                format!("{}/{path}", host.rsplit('@').next().unwrap_or(host))
            }
            _ => url.to_string(),
        },
    };
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    rest.to_lowercase()
}

/// Where the skills recorded in the sources files of the clones at `roots`
/// went: author (`url_key`, folder) → the copy's path relative to
/// `library_root`. A clone whose file cannot be read is left out and logged.
pub fn moved_map(library_root: &Path, roots: &[PathBuf]) -> HashMap<(String, String), String> {
    let mut map = HashMap::new();
    for root in roots {
        let file = match read(root) {
            Ok(file) => file,
            Err(err) => {
                log::warn!("skill sources: {err:#}");
                continue;
            }
        };
        let Some(repo) = super::repo_library::rel_string(root, library_root) else {
            continue;
        };
        for entry in file.skills {
            map.insert(
                (url_key(&entry.source.url), entry.source.path.clone()),
                format!("{repo}/{}", entry.path),
            );
        }
    }
    map
}

/// Why the source of a trial clone cannot be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginProblem {
    NoRemote,
    NoCommit,
}

/// What the skill at `path` in the trial clone at `root` would be recorded
/// as coming from: the remote the branch tracks (else `origin`), its branch,
/// and the last commit the clone shares with it (else `HEAD`), so commits
/// the user made in the clone count as the user's changes.
pub fn origin_of(root: &Path, path: &str) -> Result<SkillSource, OriginProblem> {
    let text = |args: &[&str]| -> Option<String> {
        let out = git(root, args).ok()?;
        let s = String::from_utf8_lossy(&out).trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    let head = text(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .ok_or(OriginProblem::NoCommit)?;
    let branch_ref = text(&["symbolic-ref", "--quiet", "HEAD"]);
    let tracked = branch_ref.as_deref().and_then(|branch_ref| {
        let out = text(&[
            "for-each-ref",
            "--format=%(upstream:remotename)%00%(upstream:remoteref)",
            branch_ref,
        ])?;
        let (remote, merge) = out.split_once('\0')?;
        (!remote.is_empty() && !merge.is_empty()).then(|| {
            (
                remote.to_string(),
                merge
                    .strip_prefix("refs/heads/")
                    .unwrap_or(merge)
                    .to_string(),
            )
        })
    });
    let (remote, branch) = match &tracked {
        Some((remote, branch)) => (remote.clone(), Some(branch.clone())),
        None => (
            "origin".to_string(),
            branch_ref
                .as_deref()
                .and_then(|r| r.strip_prefix("refs/heads/"))
                .map(str::to_string),
        ),
    };
    let url = text(&["remote", "get-url", "--", &remote])
        .map(|url| strip_url_credentials(&url))
        .ok_or(OriginProblem::NoRemote)?;
    let commit = tracked
        .is_some()
        .then(|| text(&["merge-base", "HEAD", "@{upstream}"]))
        .flatten()
        .unwrap_or(head);
    Ok(SkillSource {
        url,
        branch,
        commit,
        path: path.to_string(),
    })
}

/// The files git sees in the skill at `sub` (relative to the clone at
/// `root`; `""` for the clone itself): tracked and untracked, not ignored,
/// as they are on disk. Relative to the skill, sorted. A tracked file that
/// was deleted is left out.
pub fn skill_files(root: &Path, sub: &str) -> Result<Vec<String>> {
    let mut args = vec![
        "ls-files".to_string(),
        "-z".to_string(),
        "--cached".to_string(),
        "--others".to_string(),
        "--exclude-standard".to_string(),
        "--".to_string(),
    ];
    if !sub.is_empty() {
        args.push(format!(":(top,literal){sub}"));
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = git(root, &args)?;
    let mut files: Vec<String> = out
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).to_string())
        .filter_map(|p| {
            if sub.is_empty() {
                Some(p)
            } else {
                p.strip_prefix(sub)?.strip_prefix('/').map(str::to_string)
            }
        })
        .filter(|rel| std::fs::symlink_metadata(root.join(sub).join(rel)).is_ok())
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

/// Copy `files` (relative to `from`) to `to`, links as links, then read the
/// copy back and compare it with the original, file by file.
pub fn copy_files(from: &Path, files: &[String], to: &Path) -> Result<()> {
    for rel in files {
        let source = from.join(rel);
        let target = to.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let meta = std::fs::symlink_metadata(&source)?;
        if meta.file_type().is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(&source)?, &target)?;
            #[cfg(not(unix))]
            bail!(
                "{} is a link; links are copied on unix only",
                source.display()
            );
        } else if meta.is_dir() {
            bail!(
                "{} is a git repository inside the skill (a submodule)",
                source.display()
            );
        } else {
            std::fs::copy(&source, &target)
                .with_context(|| format!("Cannot copy {}", source.display()))?;
        }
    }
    for rel in files {
        if !same_file(&from.join(rel), &to.join(rel))? {
            bail!("The copy of {rel} does not match the original");
        }
    }
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> Result<bool> {
    let (ma, mb) = (std::fs::symlink_metadata(a)?, std::fs::symlink_metadata(b)?);
    if ma.file_type().is_symlink() || mb.file_type().is_symlink() {
        return Ok(ma.file_type().is_symlink()
            && mb.file_type().is_symlink()
            && std::fs::read_link(a)? == std::fs::read_link(b)?);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if ma.permissions().mode() & 0o111 != mb.permissions().mode() & 0o111 {
            return Ok(false);
        }
    }
    Ok(std::fs::read(a)? == std::fs::read(b)?)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use tempfile::tempdir;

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

    fn put_file(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    /// An author repository with one commit, and a clone of it.
    fn author_and_clone(base: &Path) -> (PathBuf, PathBuf) {
        let author = base.join("author");
        fs::create_dir_all(&author).unwrap();
        run(&author, &["init", "-q", "-b", "main"]);
        put_file(
            &author.join("skills/loop/SKILL.md"),
            "---\nname: loop\n---\n",
        );
        run(&author, &["add", "."]);
        run(&author, &["commit", "-qm", "one"]);
        let clone = base.join("clone");
        run(
            base,
            &[
                "clone",
                "-q",
                author.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        (author, clone)
    }

    #[test]
    fn url_key_matches_the_forms_of_one_repository() {
        let key = "github.com/a/b";
        for url in [
            "https://github.com/a/b.git",
            "https://github.com/a/b",
            "https://github.com/A/B/",
            "https://user:token@github.com/a/b.git",
            "git@github.com:a/b.git",
            "ssh://git@github.com/a/b",
        ] {
            assert_eq!(url_key(url), key, "{url}");
        }
        assert_ne!(url_key("https://github.com/a/c"), key);
        assert_eq!(url_key("/Users/me/src/b.git"), "/users/me/src/b");
    }

    #[test]
    fn a_missing_file_reads_as_empty_and_a_broken_one_is_an_error() {
        let dir = tempdir().unwrap();
        assert_eq!(read(dir.path()).unwrap(), SourcesFile::default());
        fs::write(dir.path().join(SOURCES_FILE), "{ not json").unwrap();
        assert!(read(dir.path()).is_err());
        fs::write(
            dir.path().join(SOURCES_FILE),
            r#"{"schema_version": 2, "skills": []}"#,
        )
        .unwrap();
        assert!(read(dir.path()).is_err());
    }

    #[test]
    fn written_file_reads_back_sorted_with_one_entry_per_folder() {
        let dir = tempdir().unwrap();
        let source = |commit: &str| SkillSource {
            url: "https://github.com/a/b".into(),
            branch: Some("main".into()),
            commit: commit.into(),
            path: "skills/x".into(),
        };
        let mut file = SourcesFile::default();
        file.put(SourceEntry {
            path: "ios/x".into(),
            source: source("1"),
        });
        file.put(SourceEntry {
            path: "android/x".into(),
            source: source("2"),
        });
        file.put(SourceEntry {
            path: "ios/x".into(),
            source: source("3"),
        });
        write(dir.path(), &file).unwrap();
        let back = read(dir.path()).unwrap();
        let paths: Vec<&str> = back.skills.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["android/x", "ios/x"]);
        assert_eq!(back.skills[1].source.commit, "3");
        let raw = fs::read_to_string(dir.path().join(SOURCES_FILE)).unwrap();
        assert!(raw.ends_with("}\n"), "{raw}");
        assert!(raw.contains("\n  \"skills\""), "{raw}");
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, [SOURCES_FILE], "no temporary file left");
    }

    #[test]
    fn moved_map_points_the_author_folder_at_the_copy() {
        let base = tempdir().unwrap();
        let mine = base.path().join("me/my-skills");
        let mut file = SourcesFile::default();
        file.put(SourceEntry {
            path: "ios/loop".into(),
            source: SkillSource {
                url: "git@github.com:a/b.git".into(),
                branch: None,
                commit: "c".into(),
                path: "skills/loop".into(),
            },
        });
        fs::create_dir_all(&mine).unwrap();
        write(&mine, &file).unwrap();
        let broken = base.path().join("broken");
        fs::create_dir_all(&broken).unwrap();
        fs::write(broken.join(SOURCES_FILE), "nope").unwrap();
        let map = moved_map(base.path(), &[broken, mine]);
        assert_eq!(map.len(), 1);
        assert_eq!(
            map.get(&("github.com/a/b".to_string(), "skills/loop".to_string())),
            Some(&"me/my-skills/ios/loop".to_string())
        );
    }

    #[test]
    fn origin_is_the_tracked_remote_and_the_shared_commit() {
        let base = tempdir().unwrap();
        let (author, clone) = author_and_clone(base.path());
        let shared = run(&clone, &["rev-parse", "HEAD"]);
        // A commit of the user's own in the clone is not the author's.
        put_file(&clone.join("skills/loop/mine.md"), "mine");
        run(&clone, &["add", "."]);
        run(&clone, &["commit", "-qm", "mine"]);
        run(
            &clone,
            &[
                "remote",
                "set-url",
                "origin",
                "https://u:secret@example.com/a/b.git",
            ],
        );
        let source = origin_of(&clone, "skills/loop").unwrap();
        assert_eq!(source.url, "https://example.com/a/b.git");
        assert_eq!(source.branch.as_deref(), Some("main"));
        assert_eq!(source.commit, shared);
        assert_eq!(source.path, "skills/loop");
        drop(author);
    }

    #[test]
    fn origin_follows_the_remote_the_branch_tracks() {
        let base = tempdir().unwrap();
        let (author, clone) = author_and_clone(base.path());
        run(&clone, &["remote", "rename", "origin", "upstream"]);
        run(
            &clone,
            &["remote", "add", "origin", "https://example.com/fork.git"],
        );
        let source = origin_of(&clone, "skills/loop").unwrap();
        assert_eq!(source.url, author.to_string_lossy());
    }

    #[test]
    fn origin_without_upstream_uses_origin_and_head() {
        let base = tempdir().unwrap();
        let (_, clone) = author_and_clone(base.path());
        run(&clone, &["branch", "--unset-upstream"]);
        put_file(&clone.join("x.md"), "x");
        run(&clone, &["add", "."]);
        run(&clone, &["commit", "-qm", "x"]);
        let head = run(&clone, &["rev-parse", "HEAD"]);
        let source = origin_of(&clone, "").unwrap();
        assert_eq!(source.commit, head);
        assert_eq!(source.branch.as_deref(), Some("main"));
        assert_eq!(source.path, "");
    }

    #[test]
    fn origin_needs_a_remote_and_a_commit() {
        let base = tempdir().unwrap();
        let repo = base.path().join("r");
        fs::create_dir_all(&repo).unwrap();
        run(&repo, &["init", "-q", "-b", "main"]);
        assert_eq!(origin_of(&repo, ""), Err(OriginProblem::NoCommit));
        put_file(&repo.join("a"), "a");
        run(&repo, &["add", "."]);
        run(&repo, &["commit", "-qm", "a"]);
        assert_eq!(origin_of(&repo, ""), Err(OriginProblem::NoRemote));
    }

    #[test]
    fn skill_files_are_what_git_sees_in_the_skill() {
        let base = tempdir().unwrap();
        let (_, clone) = author_and_clone(base.path());
        let skill = clone.join("skills/loop");
        put_file(&skill.join("rules/new.md"), "untracked");
        put_file(&skill.join(".gitignore"), "*.log\n");
        put_file(&skill.join("debug.log"), "ignored");
        put_file(&clone.join("skills/loop-extra/SKILL.md"), "other skill");
        put_file(&clone.join("README.md"), "outside");
        assert_eq!(
            skill_files(&clone, "skills/loop").unwrap(),
            [".gitignore", "SKILL.md", "rules/new.md"]
        );
        fs::remove_file(skill.join("SKILL.md")).unwrap();
        assert_eq!(
            skill_files(&clone, "skills/loop").unwrap(),
            [".gitignore", "rules/new.md"],
            "a deleted file is not listed"
        );
        let all = skill_files(&clone, "").unwrap();
        assert!(all.contains(&"README.md".to_string()), "{all:?}");
        assert!(!all.iter().any(|p| p.starts_with(".git/")), "{all:?}");
    }

    #[test]
    fn copy_files_keeps_links_and_the_exec_bit() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempdir().unwrap();
        let from = base.path().join("from");
        put_file(&from.join("SKILL.md"), "skill");
        put_file(&from.join("bin/run.sh"), "#!/bin/sh\n");
        fs::set_permissions(from.join("bin/run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("SKILL.md", from.join("link.md")).unwrap();
        put_file(&from.join("left-out.md"), "not listed");
        let to = base.path().join("to");
        let files: Vec<String> = ["SKILL.md", "bin/run.sh", "link.md"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        copy_files(&from, &files, &to).unwrap();
        assert_eq!(fs::read_to_string(to.join("SKILL.md")).unwrap(), "skill");
        assert_eq!(
            fs::metadata(to.join("bin/run.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0o111
        );
        assert_eq!(
            fs::read_link(to.join("link.md")).unwrap(),
            Path::new("SKILL.md")
        );
        assert!(!to.join("left-out.md").exists());
    }

    #[test]
    fn same_file_tells_content_mode_and_link_apart() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempdir().unwrap();
        let (a, b) = (base.path().join("a"), base.path().join("b"));
        fs::write(&a, "x").unwrap();
        fs::write(&b, "x").unwrap();
        assert!(same_file(&a, &b).unwrap());
        fs::write(&b, "y").unwrap();
        assert!(!same_file(&a, &b).unwrap());
        fs::write(&b, "x").unwrap();
        fs::set_permissions(&b, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!same_file(&a, &b).unwrap());
        let (la, lb) = (base.path().join("la"), base.path().join("lb"));
        std::os::unix::fs::symlink("a", &la).unwrap();
        std::os::unix::fs::symlink("b", &lb).unwrap();
        assert!(!same_file(&la, &lb).unwrap());
        assert!(!same_file(&la, &a).unwrap());
        let lc = base.path().join("lc");
        std::os::unix::fs::symlink("a", &lc).unwrap();
        assert!(same_file(&la, &lc).unwrap());
    }

    #[test]
    fn copy_files_refuses_a_submodule() {
        let base = tempdir().unwrap();
        let from = base.path().join("from");
        fs::create_dir_all(from.join("sub")).unwrap();
        let err = copy_files(&from, &["sub".to_string()], &base.path().join("to")).unwrap_err();
        assert!(err.to_string().contains("submodule"), "{err}");
    }
}

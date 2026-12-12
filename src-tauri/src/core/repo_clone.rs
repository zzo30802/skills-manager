//! Clone a whole repository into the library, where the repo scan picks up
//! its skills and the Git Repo page shows it like any clone the user made.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::{Result, bail};

use super::central_repo;
use super::git_backup::redact_urls_in_text;
use super::git_command::git_command;
use super::git_fetcher::{self, ProgressCallback};
use super::repo_fetch;

/// Why `folder` cannot be the name of a clone in the library, if it cannot.
/// One plain folder at the top: a name starting with `.` is skipped by the
/// scan, and a path would put the clone inside another folder.
pub fn folder_problem(folder: &str) -> Option<&'static str> {
    if folder.trim().is_empty() {
        return Some("Name the folder for the clone");
    }
    if folder != folder.trim() {
        return Some("The folder name cannot start or end with a space");
    }
    if folder.contains(['/', '\\', '\0']) {
        return Some("The folder name cannot contain / or \\");
    }
    if folder.starts_with('.') {
        return Some("The folder name cannot start with a dot: the library skips such folders");
    }
    None
}

/// The folder a clone of `url` is named after by default: the repository's
/// own name (`Skills` for `https://github.com/Dimillian/Skills.git`).
pub fn default_folder(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let name = trimmed
        .rsplit(['/', ':'])
        .next()
        .unwrap_or_default()
        .trim_start_matches('.');
    if folder_problem(name).is_none() {
        name.to_string()
    } else {
        "repo".to_string()
    }
}

/// Clone all of `url` (on `branch`, else its default branch) into the folder
/// `folder` of the library, with its whole history. It is cloned next to it
/// first, under a name the scan skips, and only then named `folder`: a failed
/// or cancelled clone leaves nothing in the library.
pub fn clone_into_library(
    url: &str,
    branch: Option<&str>,
    folder: &str,
    proxy: Option<&str>,
    cancel: Option<&Arc<AtomicBool>>,
    on_progress: Option<ProgressCallback>,
) -> Result<()> {
    if let Some(problem) = folder_problem(folder) {
        bail!("{problem}");
    }
    let library = central_repo::skills_dir();
    std::fs::create_dir_all(&library)?;
    clone_by_way_of_staging(&library, folder, |staging| {
        run_clone(url, branch, staging, proxy, cancel, on_progress)
    })
}

/// Run `clone` into a hidden folder of `library` and name it `folder` once it
/// succeeds; remove the hidden folder when anything fails. A folder already
/// called `folder` is never touched, even one that appears during the clone.
fn clone_by_way_of_staging(
    library: &Path,
    folder: &str,
    clone: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let dest = library.join(folder);
    if dest.symlink_metadata().is_ok() {
        bail!("The library already has a folder named {folder}");
    }
    let staging = library.join(format!(".{folder}.cloning-{}", uuid::Uuid::new_v4()));

    let cloned = clone(&staging).and_then(|()| {
        // Another clone may have taken the name meanwhile.
        if dest.symlink_metadata().is_ok() {
            bail!("The library already has a folder named {folder}");
        }
        std::fs::rename(&staging, &dest)?;
        Ok(())
    });
    if cloned.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    cloned
}

fn run_clone(
    url: &str,
    branch: Option<&str>,
    into: &Path,
    proxy: Option<&str>,
    cancel: Option<&Arc<AtomicBool>>,
    on_progress: Option<ProgressCallback>,
) -> Result<()> {
    let mut cmd = git_command();
    if let Some(proxy) = proxy.filter(|p| !p.is_empty()) {
        cmd.arg("-c").arg(format!("http.proxy={proxy}"));
        cmd.arg("-c").arg(format!("https.proxy={proxy}"));
    }
    cmd.args(["clone", "--progress", "--no-recurse-submodules"]);
    if let Some(branch) = branch.filter(|b| !b.is_empty()) {
        cmd.arg("--branch").arg(branch);
    }
    cmd.arg("--").arg(url).arg(into);
    repo_fetch::never_prompt(&mut cmd);
    git_fetcher::run_git_watched(cmd, cancel, &on_progress)
        .map_err(|err| anyhow::anyhow!("{}", redact_urls_in_text(&err.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::MutexGuard;
    use tempfile::{TempDir, tempdir};

    fn run(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    struct Fixture {
        _lock: MutexGuard<'static, ()>,
        _tmp: TempDir,
        /// A bare repository with two commits on `main` and one on `dev`.
        remote: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            central_repo::set_test_base_dir_override(None);
        }
    }

    fn fixture() -> Fixture {
        let lock = central_repo::test_base_dir_lock();
        let tmp = tempdir().unwrap();
        central_repo::set_test_base_dir_override(Some(tmp.path().join("base")));
        let work = tmp.path().join("work");
        fs::create_dir_all(work.join("skills/review")).unwrap();
        run(&work, &["init", "-q", "-b", "main"]);
        fs::write(
            work.join("skills/review/SKILL.md"),
            "---\nname: review\n---\n",
        )
        .unwrap();
        run(&work, &["add", "."]);
        run(&work, &["commit", "-q", "-m", "one"]);
        fs::write(work.join("README.md"), "two\n").unwrap();
        run(&work, &["add", "."]);
        run(&work, &["commit", "-q", "-m", "two"]);
        run(&work, &["checkout", "-q", "-b", "dev"]);
        fs::write(work.join("dev.md"), "dev\n").unwrap();
        run(&work, &["add", "."]);
        run(&work, &["commit", "-q", "-m", "dev"]);
        run(&work, &["checkout", "-q", "main"]);
        let remote = tmp.path().join("remote.git");
        let out = Command::new("git")
            .args(["clone", "-q", "--bare"])
            .arg(&work)
            .arg(&remote)
            .output()
            .unwrap();
        assert!(out.status.success());
        Fixture {
            _lock: lock,
            _tmp: tmp,
            remote,
        }
    }

    fn url(fx: &Fixture) -> String {
        fx.remote.to_string_lossy().to_string()
    }

    fn library_entries() -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(central_repo::skills_dir())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_clone_lands_whole_in_its_folder_with_its_history() {
        let fx = fixture();
        clone_into_library(&url(&fx), None, "Skills", None, None, None).unwrap();

        let clone = central_repo::skills_dir().join("Skills");
        assert!(clone.join("skills/review/SKILL.md").is_file());
        let log = Command::new("git")
            .arg("-C")
            .arg(&clone)
            .args(["rev-list", "--count", "HEAD"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&log.stdout).trim(),
            "2",
            "not shallow"
        );
        assert_eq!(library_entries(), vec!["Skills"], "nothing left beside it");
    }

    #[test]
    fn a_clone_takes_the_branch_it_is_given() {
        let fx = fixture();
        clone_into_library(&url(&fx), Some("dev"), "Skills", None, None, None).unwrap();
        assert!(central_repo::skills_dir().join("Skills/dev.md").is_file());
    }

    #[test]
    fn a_taken_or_unusable_folder_is_refused_without_cloning() {
        let fx = fixture();
        fs::create_dir_all(central_repo::skills_dir().join("Skills")).unwrap();
        // A clone would fail on this URL, so the refusal comes before any.
        let absent = fx.remote.with_file_name("absent.git");
        let err = clone_into_library(&absent.to_string_lossy(), None, "Skills", None, None, None)
            .unwrap_err();
        assert!(err.to_string().contains("already has a folder"), "{err}");
        for bad in ["", " x", "a/b", "a\\b", ".hidden"] {
            assert!(
                clone_into_library(&url(&fx), None, bad, None, None, None).is_err(),
                "{bad:?}"
            );
        }
        assert_eq!(library_entries(), vec!["Skills"]);
        assert_eq!(
            fs::read_dir(central_repo::skills_dir().join("Skills"))
                .unwrap()
                .count(),
            0,
            "the folder already there is untouched"
        );
    }

    #[test]
    fn a_failed_clone_leaves_nothing_and_shows_no_credentials() {
        let _fx = fixture();
        let err = clone_into_library(
            "https://me:s3cret@127.0.0.1:9/none.git",
            None,
            "none",
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(!err.to_string().contains("s3cret"), "{err}");
        assert!(library_entries().is_empty(), "{:?}", library_entries());
    }

    #[test]
    fn a_cancelled_clone_leaves_nothing() {
        let fx = fixture();
        let cancel = Arc::new(AtomicBool::new(true));
        assert!(clone_into_library(&url(&fx), None, "Skills", None, Some(&cancel), None).is_err());
        assert!(library_entries().is_empty(), "{:?}", library_entries());
    }

    #[test]
    fn a_clone_cut_short_leaves_nothing() {
        let tmp = tempdir().unwrap();
        let err = clone_by_way_of_staging(tmp.path(), "Skills", |staging| {
            fs::create_dir_all(staging.join(".git")).unwrap();
            fs::write(staging.join("half.md"), "half").unwrap();
            bail!("git was killed")
        })
        .unwrap_err();
        assert!(err.to_string().contains("killed"), "{err}");
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_folder_taken_during_the_clone_is_kept_and_the_clone_dropped() {
        let tmp = tempdir().unwrap();
        let taken = tmp.path().join("Skills");
        let err = clone_by_way_of_staging(tmp.path(), "Skills", |staging| {
            fs::create_dir_all(staging.join(".git")).unwrap();
            fs::create_dir_all(&taken).unwrap();
            fs::write(taken.join("mine.md"), "mine").unwrap();
            Ok(())
        })
        .unwrap_err();
        assert!(err.to_string().contains("already has a folder"), "{err}");
        let entries: Vec<_> = fs::read_dir(tmp.path()).unwrap().collect();
        assert_eq!(entries.len(), 1, "only the folder that took the name");
        assert!(taken.join("mine.md").is_file());
        assert!(!taken.join(".git").exists());
    }

    #[test]
    fn the_default_folder_is_the_repository_name() {
        for (url, folder) in [
            ("https://github.com/Dimillian/Skills", "Skills"),
            ("https://github.com/Dimillian/Skills.git", "Skills"),
            ("https://github.com/Dimillian/Skills/", "Skills"),
            (
                "git@github.com:conorluddy/ios-simulator-skill.git",
                "ios-simulator-skill",
            ),
            ("https://example.com/x/.dotted", "dotted"),
            ("https://example.com/", "example.com"),
            ("", "repo"),
        ] {
            assert_eq!(default_folder(url), folder, "{url}");
        }
    }
}

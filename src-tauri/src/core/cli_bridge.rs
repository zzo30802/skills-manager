//! The copy of `skills-manager-cli` that earlier versions of the app kept in
//! `~/.skills-manager/bin`, for agents to drive the library through a skill
//! the Dashboard offered to install.
//!
//! That way of letting agents manage skills is gone from this fork: the skill
//! described the upstream app, not clones, the Git Repo page or notes. What is
//! left here clears the copy an earlier version published. The CLI itself
//! still ships inside the app bundle.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use super::central_repo;

const BRIDGE_BIN_NAME: &str = if cfg!(windows) {
    "skills-manager-cli.exe"
} else {
    "skills-manager-cli"
};

/// Where earlier versions put the copy: the home directory, not
/// `central_repo::base_dir()`, which the user can relocate.
pub fn bridge_dir() -> PathBuf {
    central_repo::home_base_dir().join("bin")
}

/// Whether `name` is one of the files the copy was made of in [`bridge_dir`]:
/// the binary, its version stamp, and the staged binary of a copy cut short.
pub(crate) fn is_bridge_file(name: &str) -> bool {
    name == BRIDGE_BIN_NAME || name == ".version" || name == format!(".{BRIDGE_BIN_NAME}.staged")
}

pub fn bridge_path() -> PathBuf {
    bridge_dir().join(BRIDGE_BIN_NAME)
}

/// Remove what an earlier version published. Best effort: a failure is
/// logged, and the app starts anyway.
pub fn remove_bridge() {
    let dir = bridge_dir();
    match remove_bridge_in(&dir) {
        Ok(0) => {}
        Ok(removed) => log::info!(
            "cli bridge: removed {removed} file(s) from {}",
            dir.display()
        ),
        Err(e) => log::warn!("cli bridge: could not clear {}: {e:#}", dir.display()),
    }
}

/// Delete the bridge's own files in `dir`, nothing else: another file, or a
/// link under one of those names, is not ours and stays. The folder goes only
/// when this emptied it. Returns the files removed.
fn remove_bridge_in(dir: &Path) -> Result<usize> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => {
            return Err(anyhow::Error::new(e).context(format!("cannot read {}", dir.display())));
        }
    };
    let mut removed = 0;
    for entry in entries {
        let entry = entry?;
        let ours =
            entry.file_name().to_str().is_some_and(is_bridge_file) && entry.file_type()?.is_file();
        if !ours {
            continue;
        }
        let path = entry.path();
        std::fs::remove_file(&path).with_context(|| format!("cannot remove {}", path.display()))?;
        removed += 1;
    }
    if removed > 0 && std::fs::read_dir(dir)?.next().is_none() {
        std::fs::remove_dir(dir).with_context(|| format!("cannot remove {}", dir.display()))?;
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn bridge_files(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(BRIDGE_BIN_NAME), b"bin").unwrap();
        std::fs::write(dir.join(".version"), b"1.45.0").unwrap();
        std::fs::write(dir.join(format!(".{BRIDGE_BIN_NAME}.staged")), b"half").unwrap();
    }

    #[test]
    fn the_copy_goes_and_takes_its_emptied_folder() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("bin");
        bridge_files(&dir);

        assert_eq!(remove_bridge_in(&dir).unwrap(), 3);
        assert!(!dir.exists());
    }

    #[test]
    fn files_that_are_not_the_copy_stay_and_keep_the_folder() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("bin");
        bridge_files(&dir);
        std::fs::write(dir.join("my-tool"), b"mine").unwrap();
        std::fs::create_dir_all(dir.join("skills-manager-cli.d")).unwrap();

        assert_eq!(remove_bridge_in(&dir).unwrap(), 3);
        assert_eq!(std::fs::read(dir.join("my-tool")).unwrap(), b"mine");
        assert!(dir.join("skills-manager-cli.d").is_dir());
        assert!(!dir.join(BRIDGE_BIN_NAME).exists());
    }

    /// A link under the binary's name was made by someone else: the app
    /// only ever copied a file there.
    #[cfg(unix)]
    #[test]
    fn a_link_under_the_binarys_name_stays() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        let elsewhere = tmp.path().join("my-build");
        std::fs::write(&elsewhere, b"mine").unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.join(BRIDGE_BIN_NAME)).unwrap();

        assert_eq!(remove_bridge_in(&dir).unwrap(), 0);
        assert!(std::fs::symlink_metadata(dir.join(BRIDGE_BIN_NAME)).is_ok());
    }

    #[test]
    fn nothing_to_clear_is_fine_and_an_empty_folder_is_left_alone() {
        let tmp = tempdir().unwrap();
        assert_eq!(remove_bridge_in(&tmp.path().join("bin")).unwrap(), 0);

        let empty = tmp.path().join("empty-bin");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(remove_bridge_in(&empty).unwrap(), 0);
        assert!(empty.is_dir());
    }

    /// The startup entry point clears the default home's `bin/`.
    #[test]
    fn startup_clears_the_default_homes_copy() {
        let _lock = central_repo::test_base_dir_lock();
        let tmp = tempdir().unwrap();
        central_repo::set_test_home_dir_override(Some(tmp.path().to_path_buf()));
        bridge_files(&bridge_dir());

        remove_bridge();
        let gone = !bridge_dir().exists();
        central_repo::set_test_home_dir_override(None);

        assert!(gone);
    }
}

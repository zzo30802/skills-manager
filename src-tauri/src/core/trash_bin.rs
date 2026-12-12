//! Send folders to the macOS Trash, where Finder's "Put Back" returns them.

use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

use super::error::AppError;

#[cfg(test)]
thread_local! {
    /// Where tests send what would go to the Trash, so a run never fills the
    /// user's real one.
    static TEST_TRASH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// In tests on this thread, send what would go to the Trash to `dir`
/// instead; `None` makes it fail, as the Trash can.
#[cfg(test)]
pub(crate) fn use_test_trash(dir: Option<PathBuf>) {
    TEST_TRASH.with(|trash| *trash.borrow_mut() = dir);
}

/// Move `path` to the Trash, where Finder's "Put Back" returns it.
pub(crate) fn move_to_trash(path: &Path) -> Result<(), AppError> {
    #[cfg(test)]
    {
        let trash = TEST_TRASH
            .with(|dir| dir.borrow().clone())
            .ok_or_else(|| AppError::io("no test trash set"))?;
        std::fs::rename(path, trash.join(path.file_name().unwrap_or_default()))?;
        Ok(())
    }
    #[cfg(all(not(test), target_os = "macos"))]
    {
        ::trash::delete(path).map_err(|err| {
            AppError::io(format!(
                "Cannot move {} to the Trash: {err}",
                path.display()
            ))
        })
    }
    #[cfg(all(not(test), not(target_os = "macos")))]
    {
        Err(AppError::invalid_input(format!(
            "Cannot move {} to the Trash on this system",
            path.display()
        )))
    }
}

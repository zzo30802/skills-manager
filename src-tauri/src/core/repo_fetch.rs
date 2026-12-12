//! Fetch the clones in the library, so their status knows what is new on the
//! remote. Only remote-tracking refs change: no branch, file or `FETCH_HEAD`.
//! Runs without the repo lock, since a slow remote must not block the app.

use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::central_repo;
use super::git_backup::redact_urls_in_text;
use super::repo_library;
use super::repo_status;
use super::skill_store::SkillStore;

/// An unforced fetch leaves a clone alone for this long after the last try.
const FETCH_INTERVAL_MS: i64 = 10 * 60 * 1000;
pub(super) const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
const STATE_SETTING: &str = "repo_fetch_state";

/// The last fetch of a clone.
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FetchRecord {
    pub attempted_at: i64,
    pub succeeded_at: Option<i64>,
    /// Why the last try failed; `None` when it succeeded.
    pub error: Option<String>,
}

/// By the clone's path relative to the skills directory.
pub type FetchState = BTreeMap<String, FetchRecord>;

pub fn read_state(store: &SkillStore) -> FetchState {
    store
        .get_setting(STATE_SETTING)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Nothing may ask for input: there is no terminal to answer in, and a fetch
/// the user did not start must not open a window.
pub(super) fn never_prompt(cmd: &mut Command) {
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        // Empty, not unset: unset falls back to `core.askPass` and SSH_ASKPASS.
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GCM_INTERACTIVE", "never")
        .stdin(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // A session of its own has no terminal for ssh to ask in, and is one
        // process group to stop on a timeout.
        // SAFETY: `setsid` is async-signal-safe and touches no memory.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
}

fn stop(child: &mut std::process::Child) {
    #[cfg(unix)]
    // SAFETY: the child leads its own process group (`setsid`) and has not
    // been waited for, so the id still names that group.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut buf);
        }
        let _ = tx.send(buf);
    });
    rx
}

/// The remote the checked-out branch tracks, else `origin`, else the first
/// one. `None` without a remote.
pub(super) fn remote_to_fetch(root: &Path) -> Result<Option<String>> {
    let out = repo_status::git(root, &["remote"])?;
    let remotes: Vec<String> = String::from_utf8_lossy(&out)
        .lines()
        .map(str::to_string)
        .collect();
    let tracked = repo_status::git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .and_then(|out| {
            let branch = String::from_utf8_lossy(&out).trim().to_string();
            repo_status::git(
                root,
                &["config", "--get", &format!("branch.{branch}.remote")],
            )
            .ok()
        })
        .map(|out| String::from_utf8_lossy(&out).trim().to_string());
    Ok(tracked
        .into_iter()
        .chain(["origin".to_string()])
        .find(|name| remotes.contains(name))
        .or_else(|| remotes.into_iter().next()))
}

/// Fetch the clone at `root`. `Ok(false)` when it has no remote.
fn fetch_repo(root: &Path, proxy: Option<&str>, timeout: Duration) -> Result<bool> {
    let Some(remote) = remote_to_fetch(root)? else {
        return Ok(false);
    };
    let mut cmd = git_for_fetch(root, proxy);
    cmd.args([
        "fetch",
        "--quiet",
        "--no-write-fetch-head",
        "--no-recurse-submodules",
        "--",
    ])
    .arg(&remote);
    run_fetch(cmd, timeout)?;
    Ok(true)
}

/// A git command in the repository at `root` for a fetch: through `proxy`,
/// and with no housekeeping that would write more than the fetch itself.
pub(super) fn git_for_fetch(root: &Path, proxy: Option<&str>) -> Command {
    let mut cmd = repo_status::git_in(root);
    if let Some(proxy) = proxy {
        cmd.arg("-c").arg(format!("http.proxy={proxy}"));
    }
    cmd.args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"]);
    cmd
}

/// Run the fetch `cmd` without asking for input, stopped after `timeout`.
/// The error is git's message, with any credentials in URLs taken out.
pub(super) fn run_fetch(cmd: Command, timeout: Duration) -> Result<()> {
    run_remote(cmd, timeout, "fetch")
}

/// Run `cmd`, the git command `what` that talks to a remote, as
/// [`run_fetch`] does.
pub(super) fn run_remote(mut cmd: Command, timeout: Duration, what: &str) -> Result<()> {
    cmd.stdout(Stdio::null()).stderr(Stdio::piped());
    never_prompt(&mut cmd);
    let mut child = cmd.spawn().context("Failed to run git")?;
    let stderr = drain(child.stderr.take());

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                stop(&mut child);
                anyhow::bail!("git {what} timed out after {}s", timeout.as_secs());
            }
            Err(err) => {
                stop(&mut child);
                return Err(err).context("Failed to wait for git");
            }
        }
    };
    if status.success() {
        return Ok(());
    }
    // A helper git left behind can hold the pipe open.
    let stderr = stderr
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_default();
    let message = redact_urls_in_text(String::from_utf8_lossy(&stderr).trim());
    if message.is_empty() {
        anyhow::bail!("git {what} failed ({status})");
    }
    anyhow::bail!("{message}")
}

pub(super) fn is_due(record: Option<&FetchRecord>, now: i64) -> bool {
    match record {
        None => true,
        // A clock set back must not stop fetching.
        Some(record) => !(0..FETCH_INTERVAL_MS).contains(&(now - record.attempted_at)),
    }
}

static FETCHING: Mutex<()> = Mutex::new(());

/// Fetch every clone in the library that is on disk and has a remote, at the
/// same time. Without `force`, one tried in the last ten minutes is left
/// alone. A failed fetch is recorded, keeping when one last succeeded.
/// Returns whether any clone was tried.
pub fn fetch_all(store: &SkillStore, force: bool) -> Result<bool> {
    fetch_all_within(store, force, FETCH_TIMEOUT)
}

fn fetch_all_within(store: &SkillStore, force: bool, timeout: Duration) -> Result<bool> {
    // One at a time; a second caller then finds the clones freshly fetched.
    let _running = FETCHING.lock().unwrap_or_else(|e| e.into_inner());
    let library = central_repo::skills_dir();
    let proxy = store.proxy_url();
    let repos: Vec<String> = repo_library::list_repos()
        .into_iter()
        .filter(|repo| !repo.missing)
        .map(|repo| repo.rel_path)
        .collect();
    let before = read_state(store);
    let now = chrono::Utc::now().timestamp_millis();

    let results: Vec<(String, Result<bool>)> = std::thread::scope(|scope| {
        let running: Vec<_> = repos
            .iter()
            .filter(|rel| force || is_due(before.get(*rel), now))
            .map(|rel| {
                let root = library.join(rel);
                let proxy = proxy.as_deref();
                (
                    rel.clone(),
                    scope.spawn(move || fetch_repo(&root, proxy, timeout)),
                )
            })
            .collect();
        running
            .into_iter()
            .map(|(rel, thread)| {
                let result = thread
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("git fetch stopped unexpectedly")));
                (rel, result)
            })
            .collect()
    });

    let mut state: FetchState = before
        .iter()
        .filter(|(rel, _)| repos.contains(rel))
        .map(|(rel, record)| (rel.clone(), record.clone()))
        .collect();
    let mut tried = false;
    let done = chrono::Utc::now().timestamp_millis();
    for (rel, result) in results {
        let last_success = before.get(&rel).and_then(|record| record.succeeded_at);
        let (succeeded_at, error) = match result {
            Ok(true) => (Some(done), None),
            Ok(false) => {
                state.remove(&rel);
                continue;
            }
            Err(err) => (last_success, Some(format!("{err:#}"))),
        };
        tried = true;
        state.insert(
            rel,
            FetchRecord {
                attempted_at: done,
                succeeded_at,
                error,
            },
        );
    }
    if state != before {
        store.set_setting(STATE_SETTING, &serde_json::to_string(&state)?)?;
    }
    Ok(tried)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::core::repo_lock::RepoLock;
    use std::fs;
    use std::path::PathBuf;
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
        fn new() -> Self {
            let lock = central_repo::test_base_dir_lock();
            let tmp = tempdir().unwrap();
            central_repo::set_test_base_dir_override(Some(tmp.path().join("base")));
            fs::create_dir_all(central_repo::skills_dir()).unwrap();
            let store = SkillStore::new(&tmp.path().join("test.db")).unwrap();
            Env {
                _lock: lock,
                tmp,
                store,
            }
        }

        /// A bare remote `<name>.git` with one commit, and its clone in the
        /// library.
        fn clone(&self, name: &str) -> PathBuf {
            let remote = self.remote(name);
            run(
                self.tmp.path(),
                &["init", "-q", "--bare", "-b", "main", &format!("{name}.git")],
            );
            let work = self.tmp.path().join(format!("{name}-work"));
            run(
                self.tmp.path(),
                &[
                    "clone",
                    "-q",
                    remote.to_str().unwrap(),
                    work.to_str().unwrap(),
                ],
            );
            run(&work, &["checkout", "-q", "-B", "main"]);
            self.push(name, "a.txt");
            let skills = central_repo::skills_dir();
            run(&skills, &["clone", "-q", remote.to_str().unwrap(), name]);
            self.scan();
            skills.join(name)
        }

        fn remote(&self, name: &str) -> PathBuf {
            self.tmp.path().join(format!("{name}.git"))
        }

        fn push(&self, name: &str, file: &str) {
            let work = self.tmp.path().join(format!("{name}-work"));
            fs::write(work.join(file), file).unwrap();
            run(&work, &["add", "-A"]);
            run(&work, &["commit", "-q", "-m", file]);
            run(&work, &["push", "-q", "origin", "main"]);
        }

        fn scan(&self) {
            repo_library::sync_repo_skills_unlocked(&self.store).unwrap();
        }

        fn status(&self, name: &str) -> repo_status::RepoStatus {
            repo_status::list_status(&self.store)
                .into_iter()
                .find(|s| s.rel_path == name)
                .unwrap()
        }

        /// As if the last fetch was tried `minutes` ago.
        fn age(&self, name: &str, minutes: i64) {
            let mut state = read_state(&self.store);
            state.get_mut(name).unwrap().attempted_at -= minutes * 60_000;
            let raw = serde_json::to_string(&state).unwrap();
            self.store.set_setting(STATE_SETTING, &raw).unwrap();
        }

        /// Make `clone` fetch over "ssh", run by the script `body`.
        fn over_ssh(&self, clone: &Path, body: &str) {
            use std::os::unix::fs::PermissionsExt;
            let script = self.tmp.path().join("ssh.sh");
            fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            run(
                clone,
                &["remote", "set-url", "origin", "ssh://example.invalid/r.git"],
            );
            run(
                clone,
                &["config", "core.sshCommand", script.to_str().unwrap()],
            );
        }
    }

    #[test]
    fn a_fetch_finds_new_commits_and_changes_no_branch_file_or_fetch_head() {
        let env = Env::new();
        let clone = env.clone("ios");
        env.push("ios", "new.txt");
        let head = run(&clone, &["rev-parse", "HEAD"]);
        fetch_all(&env.store, false).unwrap();

        let status = env.status("ios");
        assert_eq!(status.behind, Some(1));
        assert!(status.fetched_at.is_some());
        assert_eq!(status.fetch_error, None);
        assert_eq!(run(&clone, &["rev-parse", "HEAD"]), head);
        assert!(!clone.join("new.txt").exists());
        assert!(!clone.join(".git/FETCH_HEAD").exists());
    }

    #[test]
    fn an_unforced_fetch_waits_ten_minutes_and_a_forced_one_does_not() {
        let env = Env::new();
        env.clone("ios");
        fetch_all(&env.store, false).unwrap();
        env.push("ios", "1.txt");
        env.age("ios", 9);
        assert!(!fetch_all(&env.store, false).unwrap(), "none was due");
        assert_eq!(env.status("ios").behind, Some(0), "nine minutes");
        assert!(fetch_all(&env.store, true).unwrap());
        assert_eq!(env.status("ios").behind, Some(1), "forced");
        env.push("ios", "2.txt");
        env.age("ios", 11);
        fetch_all(&env.store, false).unwrap();
        assert_eq!(env.status("ios").behind, Some(2), "eleven minutes");
        env.push("ios", "3.txt");
        env.age("ios", -60);
        fetch_all(&env.store, false).unwrap();
        assert_eq!(env.status("ios").behind, Some(3), "the clock went back");
    }

    #[test]
    fn a_failed_fetch_keeps_the_last_success_and_spares_the_other_clones() {
        let env = Env::new();
        env.clone("ios");
        env.clone("android");
        fetch_all(&env.store, true).unwrap();
        let first = env.status("ios").fetched_at;
        fs::rename(env.remote("ios"), env.tmp.path().join("away")).unwrap();
        env.push("android", "new.txt");
        assert!(fetch_all(&env.store, true).unwrap(), "failing is trying");
        let status = env.status("ios");
        assert_eq!(status.fetched_at, first);
        assert!(status.fetch_error.is_some());
        assert_eq!(env.status("android").behind, Some(1));
        // Tried means tried: a failing remote is not asked again at once.
        assert!(!is_due(
            read_state(&env.store).get("ios"),
            chrono::Utc::now().timestamp_millis()
        ));

        fs::rename(env.tmp.path().join("away"), env.remote("ios")).unwrap();
        fetch_all(&env.store, true).unwrap();
        assert_eq!(env.status("ios").fetch_error, None);
    }

    #[test]
    fn credentials_in_a_remote_url_are_not_kept_in_the_error() {
        let env = Env::new();
        let clone = env.clone("ios");
        env.over_ssh(
            &clone,
            "echo \"cannot reach 'https://me:s3cret@example.invalid/r.git'\" >&2; exit 1",
        );
        fetch_all(&env.store, true).unwrap();
        let error = env.status("ios").fetch_error.unwrap();
        assert!(error.contains("example.invalid/r.git"), "{error}");
        assert!(!error.contains("s3cret"), "{error}");
    }

    #[test]
    fn a_clone_without_a_remote_is_not_fetched_or_recorded() {
        let env = Env::new();
        run(
            &central_repo::skills_dir(),
            &["init", "-q", "-b", "main", "local"],
        );
        env.scan();
        assert!(!fetch_all(&env.store, true).unwrap());
        assert!(read_state(&env.store).is_empty());
        assert_eq!(env.status("local").fetch_error, None);
    }

    #[test]
    fn the_record_of_a_clone_that_is_gone_is_dropped() {
        let env = Env::new();
        let clone = env.clone("ios");
        fetch_all(&env.store, true).unwrap();
        fs::remove_dir_all(clone).unwrap();
        fetch_all(&env.store, false).unwrap();
        assert!(read_state(&env.store).is_empty());
    }

    #[test]
    fn the_remote_the_branch_tracks_is_fetched_first_then_origin_then_any() {
        let env = Env::new();
        let clone = env.clone("ios");
        let other = env.clone("other");
        let url = run(&other, &["remote", "get-url", "origin"]);
        run(&clone, &["remote", "add", "a-fork", &url]);
        let remote = || remote_to_fetch(&clone).unwrap();
        assert_eq!(remote().as_deref(), Some("origin"));
        run(&clone, &["config", "branch.main.remote", "a-fork"]);
        assert_eq!(remote().as_deref(), Some("a-fork"));
        // Tracking a local branch.
        run(&clone, &["config", "branch.main.remote", "."]);
        assert_eq!(remote().as_deref(), Some("origin"));
        run(&clone, &["checkout", "-q", "--detach"]);
        assert_eq!(remote().as_deref(), Some("origin"));
        run(&clone, &["remote", "remove", "origin"]);
        assert_eq!(remote().as_deref(), Some("a-fork"));
    }

    #[test]
    fn a_fetch_does_not_wait_for_the_repo_lock() {
        let env = Env::new();
        env.clone("ios");
        env.push("ios", "new.txt");
        let _lock = RepoLock::acquire("test").unwrap();
        fetch_all(&env.store, true).unwrap();
        assert_eq!(env.status("ios").behind, Some(1));
    }

    #[test]
    fn a_fetch_never_asks_for_input() {
        let env = Env::new();
        let clone = env.clone("ios");
        let seen = env.tmp.path().join("seen");
        let body = format!(
            "{{ echo \"$GIT_TERMINAL_PROMPT|${{GIT_ASKPASS-unset}}|$SSH_ASKPASS_REQUIRE|$GCM_INTERACTIVE\"; \
             ps -o pgid= -p $$; }} > '{}'; exit 1",
            seen.display()
        );
        env.over_ssh(&clone, &body);
        fetch_all(&env.store, true).unwrap();
        let seen = fs::read_to_string(seen).unwrap();
        let mut lines = seen.lines();
        assert_eq!(lines.next(), Some("0||never|never"));
        // Not in this process's group, so with no terminal of its own.
        let group: i32 = lines.next().unwrap().trim().parse().unwrap();
        // SAFETY: reads this process's own group id.
        assert_ne!(group, unsafe { libc::getpgrp() });
    }

    #[test]
    fn a_hung_remote_times_out_and_leaves_no_process_behind() {
        let env = Env::new();
        let clone = env.clone("ios");
        let pid_file = env.tmp.path().join("pid");
        env.over_ssh(
            &clone,
            &format!("echo $$ > '{}'; sleep 60", pid_file.display()),
        );
        let start = Instant::now();
        fetch_all_within(&env.store, true, Duration::from_secs(2)).unwrap();
        assert!(start.elapsed() < Duration::from_secs(20));
        let error = env.status("ios").fetch_error.unwrap();
        assert!(error.contains("timed out"), "{error}");
        let pid: i32 = fs::read_to_string(pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let gone = (0..40).any(|_| {
            std::thread::sleep(Duration::from_millis(50));
            // SAFETY: signal 0 only checks whether the process exists.
            unsafe { libc::kill(pid, 0) == -1 }
        });
        assert!(gone, "the ssh process was stopped too");
    }
}

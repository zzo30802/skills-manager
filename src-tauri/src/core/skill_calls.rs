//! Which other skills of the same clone a skill calls, read from its files.
//!
//! The skill format has no way to declare that one skill needs another, so a
//! family of skills (an entry skill that delegates to the rest) can only be
//! told apart by what its files say. A skill calls another when one of its
//! Markdown files names it and that skill is in the same clone: as `/name`,
//! or, for a name with a hyphen, by the name alone however it is written
//! (`` `skill-name` ``, `skill-name::rules/a.md`, a path through its folder).
//!
//! This is a hint and never complete: a skill that picks whom to call while
//! it runs (`/<chosen-mutator>`) names nobody, and a file that only mentions
//! another skill reads as a call.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::Result;
use regex::Regex;
use walkdir::WalkDir;

use super::central_repo;
use super::repo_library::{self, SOURCE_TYPE_REPO};
use super::skill_metadata;
use super::skill_store::SkillStore;

/// Folders in a skill that hold test cases or samples rather than
/// instructions; their files name skills that are not called.
const NOT_INSTRUCTIONS: &[&str] = &["eval", "evals", "example", "examples", "test", "tests"];

/// How deep inside a skill its Markdown files are read.
const MAX_DEPTH: usize = 4;

/// Files larger than this are not read.
const MAX_FILE_BYTES: u64 = 1024 * 1024;

/// `/name` where the slash starts a word: not a path segment (`a/name`,
/// `./name`) or a URL.
static CALL: OnceLock<Regex> = OnceLock::new();

fn call_pattern() -> &'static Regex {
    CALL.get_or_init(|| Regex::new(r"(?:^|[^\w/.\-])/([A-Za-z0-9][A-Za-z0-9_\-]*)").unwrap())
}

/// A URL: it names a page, not a skill.
static URL: OnceLock<Regex> = OnceLock::new();

fn url_pattern() -> &'static Regex {
    URL.get_or_init(|| Regex::new(r"[A-Za-z][A-Za-z0-9+.\-]*://\S+").unwrap())
}

/// The Markdown files of the skill at `dir` that hold its instructions.
fn instruction_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut walk = WalkDir::new(dir).max_depth(MAX_DEPTH).into_iter();
    while let Some(entry) = walk.next() {
        let Ok(entry) = entry else {
            continue;
        };
        if entry.depth() == 0 {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if entry.file_type().is_dir() {
            let skipped = name.starts_with('.')
                || NOT_INSTRUCTIONS.contains(&name.as_str())
                // A skill inside a skill is content of its own.
                || skill_metadata::is_valid_skill_dir(entry.path());
            if skipped {
                walk.skip_current_dir();
            }
            continue;
        }
        let small = entry
            .metadata()
            .is_ok_and(|meta| meta.len() <= MAX_FILE_BYTES);
        if entry.file_type().is_file() && name.ends_with(".md") && small {
            files.push(entry.into_path());
        }
    }
    files
}

/// Whether the file at `rel` (relative to a skill, `/`-separated) is read
/// for calls, as [`instruction_files`] picks them on disk. A skill inside the
/// skill is left to the caller, who knows where they are.
pub(crate) fn is_instruction_path(rel: &str) -> bool {
    let parts: Vec<String> = rel.split('/').map(str::to_lowercase).collect();
    let Some((file, dirs)) = parts.split_last() else {
        return false;
    };
    parts.len() <= MAX_DEPTH
        && file.ends_with(".md")
        && !dirs
            .iter()
            .any(|dir| dir.starts_with('.') || NOT_INSTRUCTIONS.contains(&dir.as_str()))
}

/// The names `text` can call a skill by, lowercased: every `/name`, and
/// every whole word with a hyphen outside URLs, however it is quoted and
/// also as a part of a path. A word without a hyphen is too often plain
/// prose (`review the code`) to count without its slash.
pub(crate) fn called_names(text: &str) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = call_pattern()
        .captures_iter(text)
        .map(|caps| caps[1].to_lowercase())
        .collect();
    let prose = url_pattern().replace_all(text, " ");
    let words = prose.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'));
    for word in words {
        let word = word.trim_matches('-');
        if word.contains('-') {
            names.insert(word.to_lowercase());
        }
    }
    names
}

/// For every Git project skill on disk that calls another skill of its clone,
/// the ids of the skills it calls directly, sorted. Skills that call nobody
/// are left out. Read-only.
pub fn direct_calls(store: &SkillStore) -> Result<BTreeMap<String, Vec<String>>> {
    let library = central_repo::skills_dir();
    // Skills by clone, and within a clone by the names a call can use: the
    // skill's name and its folder's name.
    let mut clones: HashMap<PathBuf, HashMap<String, Vec<String>>> = HashMap::new();
    let mut skills = Vec::new();
    for record in store.get_all_skills()? {
        let dir = PathBuf::from(&record.central_path);
        if record.source_type != SOURCE_TYPE_REPO || !dir.is_dir() {
            continue;
        }
        let Some(root) = repo_library::enclosing_repo_root(&dir, &library) else {
            continue;
        };
        let names = clones.entry(root.clone()).or_default();
        let folder = dir
            .file_name()
            .map(|name| name.to_string_lossy().to_lowercase());
        for name in [Some(record.name.to_lowercase()), folder]
            .into_iter()
            .flatten()
        {
            let ids = names.entry(name).or_default();
            if !ids.contains(&record.id) {
                ids.push(record.id.clone());
            }
        }
        skills.push((record.id, dir, root));
    }

    let mut calls = BTreeMap::new();
    for (id, dir, root) in skills {
        let names = &clones[&root];
        let mut called: Vec<String> = Vec::new();
        for file in instruction_files(&dir) {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            for name in called_names(&text) {
                for other in names.get(&name).into_iter().flatten() {
                    if *other != id && !called.contains(other) {
                        called.push(other.clone());
                    }
                }
            }
        }
        if !called.is_empty() {
            called.sort();
            calls.insert(id, called);
        }
    }
    Ok(calls)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::repo_library::sync_repo_skills_unlocked;
    use crate::core::skill_store::SkillRecord;
    use std::fs;
    use tempfile::tempdir;

    struct Library {
        _lock: std::sync::MutexGuard<'static, ()>,
        _tmp: tempfile::TempDir,
        store: SkillStore,
    }

    impl Drop for Library {
        fn drop(&mut self) {
            central_repo::set_test_base_dir_override(None);
        }
    }

    impl Library {
        fn new() -> Self {
            let lock = central_repo::test_base_dir_lock();
            let tmp = tempdir().unwrap();
            let base = tmp.path().join("base");
            central_repo::set_test_base_dir_override(Some(base.clone()));
            fs::create_dir_all(central_repo::skills_dir()).unwrap();
            let store = SkillStore::new(&base.join("test.db")).unwrap();
            Library {
                _lock: lock,
                _tmp: tmp,
                store,
            }
        }

        fn clone_at(&self, rel: &str) -> PathBuf {
            let root = central_repo::skills_dir().join(rel);
            fs::create_dir_all(&root).unwrap();
            git2::Repository::init(&root).unwrap();
            root
        }

        fn id(&self, dir: &Path) -> String {
            self.store
                .get_skill_by_central_path(&dir.to_string_lossy())
                .unwrap()
                .unwrap()
                .id
        }

        fn calls(&self) -> BTreeMap<String, Vec<String>> {
            direct_calls(&self.store).unwrap()
        }
    }

    fn write_skill(dir: &Path, name: &str, body: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\n---\n\n{body}\n"),
        )
        .unwrap();
    }

    fn sorted(mut ids: Vec<String>) -> Vec<String> {
        ids.sort();
        ids
    }

    #[test]
    fn a_skill_calls_the_skills_of_its_clone_it_names_with_a_slash() {
        let lib = Library::new();
        let repo = lib.clone_at("family");
        let skills = repo.join(".agents/skills");
        let loop_dir = skills.join("family-loop");
        write_skill(
            &loop_dir,
            "family-loop",
            "1. delegate to SKILL `/family-define`\n2. MUST delegate to SKILL /family-run",
        );
        // Rules files count; they name skills chosen in a step.
        fs::create_dir_all(loop_dir.join("rules")).unwrap();
        fs::write(
            loop_dir.join("rules/choose.md"),
            "chosen mutator: /family-form\n",
        )
        .unwrap();
        // Test cases and samples do not.
        fs::create_dir_all(loop_dir.join("eval/dev/case")).unwrap();
        fs::write(loop_dir.join("eval/dev/case/prompt.md"), "/family-sample\n").unwrap();
        fs::create_dir_all(loop_dir.join("references/examples")).unwrap();
        fs::write(
            loop_dir.join("references/examples/good.md"),
            "/family-sample\n",
        )
        .unwrap();
        // Only Markdown is read.
        fs::create_dir_all(loop_dir.join("scripts")).unwrap();
        fs::write(loop_dir.join("scripts/run.sh"), "exec /family-sample\n").unwrap();
        // Nor do hidden folders.
        fs::create_dir_all(loop_dir.join(".notes")).unwrap();
        fs::write(loop_dir.join(".notes/todo.md"), "/family-sample\n").unwrap();
        // URLs are not calls; neither is the skill itself.
        fs::write(
            loop_dir.join("rules/links.md"),
            "see https://x.test/family-url and http://x.test/a/family-url, /family-loop\n",
        )
        .unwrap();
        let define = skills.join("family-define");
        write_skill(&define, "family-define", "run /family-run");
        let run = skills.join("family-run");
        write_skill(&run, "family-run", "");
        let form = skills.join("family-form");
        write_skill(&form, "family-form", "");
        write_skill(&skills.join("family-sample"), "family-sample", "");
        write_skill(&skills.join("family-url"), "family-url", "");
        // A skill of another clone with a name the loop uses is not its callee.
        let other = lib.clone_at("other");
        write_skill(&other.join("family-run"), "family-run", "");
        sync_repo_skills_unlocked(&lib.store).unwrap();

        let calls = lib.calls();
        assert_eq!(
            calls.get(&lib.id(&loop_dir)).cloned(),
            Some(sorted(vec![lib.id(&define), lib.id(&run), lib.id(&form)]))
        );
        assert_eq!(
            calls.get(&lib.id(&define)).cloned(),
            Some(vec![lib.id(&run)])
        );
        // Skills that call nobody are left out.
        assert!(!calls.contains_key(&lib.id(&run)));
        assert_eq!(calls.len(), 2);
    }

    #[test]
    fn a_name_with_a_hyphen_is_a_call_however_it_is_written() {
        let lib = Library::new();
        let repo = lib.clone_at("family");
        let caller = repo.join("family-loop");
        write_skill(
            &caller,
            "family-loop",
            "交給 `family-quoted`；改抽成 RuleFile（family-paren）。\n\
             見 `family-ref::rules/a.md`，再交給family-cjk。\n\
             讀 .agents/skills/family-path/rules/a.md。\n\
             Not a call: family-run-extra.\n\
             review the code, then /solo.",
        );
        let callees: Vec<PathBuf> = [
            "family-quoted",
            "family-paren",
            "family-ref",
            "family-cjk",
            "family-path",
            "solo",
        ]
        .iter()
        .map(|name| {
            let dir = repo.join(name);
            write_skill(&dir, name, "");
            dir
        })
        .collect();
        write_skill(&repo.join("family-run"), "family-run", "");
        // A word without a hyphen needs its slash.
        write_skill(&repo.join("review"), "review", "");
        sync_repo_skills_unlocked(&lib.store).unwrap();

        assert_eq!(
            lib.calls().get(&lib.id(&caller)).cloned(),
            Some(sorted(callees.iter().map(|dir| lib.id(dir)).collect()))
        );
    }

    #[test]
    fn called_names_keeps_slashed_words_and_hyphenated_words_outside_urls() {
        let names = called_names(
            "/Solo and `Two-Part`, a/plain, https://x.test/in-url ftp://h/also-url -edge- my_tool-x",
        );
        // `-edge-` is the word `edge`, without a hyphen of its own.
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            vec!["my_tool-x", "solo", "two-part"]
        );
    }

    #[test]
    fn a_skill_off_the_checked_out_branch_is_not_a_callee() {
        let lib = Library::new();
        let repo = lib.clone_at("mine");
        let caller = repo.join("caller");
        write_skill(&caller, "caller", "then /gone");
        let gone = repo.join("gone");
        write_skill(&gone, "gone", "");
        sync_repo_skills_unlocked(&lib.store).unwrap();
        assert_eq!(lib.calls().len(), 1);

        // The record stays while another branch may have the folder.
        fs::remove_dir_all(&gone).unwrap();
        assert!(lib.calls().is_empty());
    }

    #[test]
    fn a_call_can_use_the_folder_name_and_any_letter_case() {
        let lib = Library::new();
        let repo = lib.clone_at("mine");
        let caller = repo.join("caller");
        write_skill(&caller, "caller", "then /Review-Folder");
        let callee = repo.join("review-folder");
        write_skill(&callee, "Pretty Name", "");
        sync_repo_skills_unlocked(&lib.store).unwrap();

        assert_eq!(
            lib.calls().get(&lib.id(&caller)).cloned(),
            Some(vec![lib.id(&callee)])
        );
    }

    #[test]
    fn a_skill_nested_in_a_skill_and_other_sources_are_not_read() {
        let lib = Library::new();
        let repo = lib.clone_at("mine");
        let outer = repo.join("outer");
        write_skill(&outer, "outer", "");
        // A nested SKILL.md is the outer skill's content, not its words.
        write_skill(&outer.join("bundled/inner"), "inner", "/target");
        let target = repo.join("target");
        write_skill(&target, "target", "");
        // A skill of another source type is not read, even inside a clone.
        let installed = repo.join("installed");
        write_skill(&installed, "installed", "/target");
        lib.store
            .insert_skill(&SkillRecord {
                id: "installed".to_string(),
                name: "installed".to_string(),
                description: None,
                source_type: "git".to_string(),
                source_ref: None,
                source_ref_resolved: None,
                source_subpath: None,
                source_branch: None,
                source_revision: None,
                remote_revision: None,
                central_path: installed.to_string_lossy().to_string(),
                content_hash: None,
                enabled: true,
                created_at: 1,
                updated_at: 1,
                status: "ok".to_string(),
                update_status: "local_only".to_string(),
                last_checked_at: None,
                last_check_error: None,
            })
            .unwrap();
        sync_repo_skills_unlocked(&lib.store).unwrap();

        assert!(lib.calls().is_empty());
    }

    #[test]
    fn a_path_in_a_tree_is_read_as_the_files_on_disk_are() {
        let lib = Library::new();
        let dir = lib.clone_at("r").join("s");
        let paths = [
            "SKILL.md",
            "rules/a.md",
            "a/b/c/d.md",
            "a/b/c/d/e.md",
            "notes.txt",
            "Evals/case.md",
            "examples/x.md",
            ".hidden/x.md",
        ];
        for path in paths {
            let file = dir.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "x").unwrap();
        }
        let mut on_disk: Vec<String> = instruction_files(&dir)
            .into_iter()
            .map(|f| {
                f.strip_prefix(&dir)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        on_disk.sort();
        let mut in_tree: Vec<String> = paths
            .iter()
            .filter(|p| is_instruction_path(p))
            .map(|p| p.to_string())
            .collect();
        in_tree.sort();
        assert_eq!(in_tree, vec!["SKILL.md", "a/b/c/d.md", "rules/a.md"]);
        assert_eq!(in_tree, on_disk);
    }
}

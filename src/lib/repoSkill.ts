import type { ManagedSkill } from "./tauri";

/**
 * Git project skills: folders inside a git clone in the library (source type
 * `repo`). The user versions them in their clone; the app records, deploys
 * and removes them but never updates or deletes their files.
 */
export const REPO_SOURCE_TYPE = "repo";

export const isRepoSkill = (skill: Pick<ManagedSkill, "source_type">) =>
  skill.source_type === REPO_SOURCE_TYPE;

/**
 * Its folder is not on disk: `missing` when the checked-out branch does not
 * have it, `repo_missing` when its whole clone is gone from the library.
 */
export const isMissingSkill = (skill: Pick<ManagedSkill, "status">) =>
  skill.status === "missing" || skill.status === "repo_missing";

const lastSegment = (path: string) => path.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? path;

/**
 * The clone a Git project skill lives in, by folder name (`skills-ios`):
 * `central_path` with the skill's path inside the clone taken off.
 */
export function repoFolderName(
  skill: Pick<ManagedSkill, "central_path" | "source_subpath">
): string {
  const path = skill.central_path.replace(/[\\/]+$/, "");
  const subpath = skill.source_subpath?.replace(/^[\\/]+|[\\/]+$/g, "");
  if (!subpath) return lastSegment(path);
  const depth = subpath.split(/[\\/]/).filter(Boolean).length;
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1 - depth] ?? lastSegment(path);
}

/** The folder name a skill deploys under (`target_dir_name` in the backend). */
export const deployFolderName = (skill: Pick<ManagedSkill, "central_path">) =>
  lastSegment(skill.central_path);

/**
 * For each skill whose deploy folder name another skill shares, the other
 * skills: two of them cannot be deployed to the same agent folder.
 */
export function sameNamedSkills(skills: ManagedSkill[]): Map<string, ManagedSkill[]> {
  const byName = new Map<string, ManagedSkill[]>();
  for (const skill of skills) {
    const key = deployFolderName(skill).toLowerCase();
    byName.set(key, [...(byName.get(key) ?? []), skill]);
  }
  const out = new Map<string, ManagedSkill[]>();
  for (const group of byName.values()) {
    if (group.length < 2) continue;
    for (const skill of group) out.set(skill.id, group.filter((other) => other.id !== skill.id));
  }
  return out;
}

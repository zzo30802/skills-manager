import type { ManagedSkill } from "./tauri";

/**
 * Git project skills: folders inside a git clone in the library (source type
 * `repo`). The user versions them in their clone; the app records, deploys
 * and removes them but never updates or deletes their files.
 */
export const REPO_SOURCE_TYPE = "repo";

export const isRepoSkill = (skill: Pick<ManagedSkill, "source_type">) =>
  skill.source_type === REPO_SOURCE_TYPE;

/** Off the checked-out branch of its clone: hidden until that branch is back. */
export const isOffBranchSkill = (skill: Pick<ManagedSkill, "status">) => skill.status === "missing";

/** Its whole clone is gone from the library: shown, to relink or forget it. */
export const isRepoMissingSkill = (skill: Pick<ManagedSkill, "status">) =>
  skill.status === "repo_missing";

/**
 * Whether the app deletes it. A Git project skill is deleted in its clone
 * (the app follows); only the record of one whose clone is gone goes here.
 */
export const isDeletableInApp = (skill: Pick<ManagedSkill, "source_type" | "status">) =>
  !isRepoSkill(skill) || isRepoMissingSkill(skill);

/**
 * The skills the app shows: every one but those off the checked-out branch
 * of their clone, which the Git Repos page lists instead.
 */
export const shownSkills = <T extends Pick<ManagedSkill, "status">>(skills: T[]): T[] =>
  skills.filter((skill) => !isOffBranchSkill(skill));

/**
 * Where a Git project skill comes from: `skills-ios · main`. A detached HEAD
 * reads `detached`; a clone gone from the library has no branch to show.
 */
export function repoLabel(
  skill: Pick<ManagedSkill, "central_path" | "source_subpath" | "source_branch" | "status">,
  detached: string
): string {
  const repo = repoFolderName(skill);
  if (isRepoMissingSkill(skill)) return repo;
  return `${repo} · ${skill.source_branch ?? detached}`;
}

const lastSegment = (path: string) => path.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? path;

/**
 * The clone a Git project skill lives in, by folder name (`skills-ios`):
 * `central_path` with the skill's path inside the clone taken off.
 */
export function repoFolderName(
  skill: Pick<ManagedSkill, "central_path" | "source_subpath">
): string {
  return lastSegment(repoRootPath(skill));
}

/**
 * The clone a Git project skill lives in, by full path: `central_path` with
 * the skill's path inside the clone taken off.
 */
export function repoRootPath(skill: Pick<ManagedSkill, "central_path" | "source_subpath">): string {
  const path = skill.central_path.replace(/[\\/]+$/, "");
  const subpath = skill.source_subpath?.replace(/^[\\/]+|[\\/]+$/g, "");
  if (!subpath) return path;
  const depth = subpath.split(/[\\/]/).filter(Boolean).length;
  const parts = path.split(/[\\/]/);
  return parts.slice(0, Math.max(1, parts.length - depth)).join("/");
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

/**
 * Where a skill sits, to tell same-named ones apart: a Git project skill by
 * clone and path inside it (`superpowers/skills/tdd`), any other by its path.
 */
export function skillPlace(
  skill: Pick<ManagedSkill, "central_path" | "source_subpath" | "source_type">
): string {
  const subpath = skill.source_subpath?.replace(/^[\\/]+|[\\/]+$/g, "");
  if (!isRepoSkill(skill) || !subpath) return skill.central_path;
  return `${repoFolderName(skill)}/${subpath}`;
}

/** The members of `presetId` other than `skill` that share its agent folder. */
export const presetRivals = (
  skill: ManagedSkill,
  presetId: string,
  sameNamed: Map<string, ManagedSkill[]>
): ManagedSkill[] =>
  (sameNamed.get(skill.id) ?? []).filter((other) => other.preset_ids.includes(presetId));

import type { LibraryRepoStatus, ManagedSkill } from "./tauri";
import { isRepoSkill, repoRootPath } from "./repoSkill";

/**
 * The Git repo skills in the user's own clones (「我的」 on the Git Repo page).
 * Without accounts set every clone counts as the user's, which tells
 * nothing, so then none is marked.
 */
export function myRepoSkillIds(
  skills: ManagedSkill[],
  statuses: Pick<LibraryRepoStatus, "rel_path" | "others" | "missing">[],
  hasAccounts: boolean
): Set<string> {
  const ids = new Set<string>();
  if (!hasAccounts) return ids;
  for (const skill of skills) {
    if (!isRepoSkill(skill)) continue;
    const root = repoRootPath(skill);
    // The clone the skill is in: the deepest one its folder sits in.
    let clone: (typeof statuses)[number] | null = null;
    for (const status of statuses) {
      const inside = root === status.rel_path || root.endsWith(`/${status.rel_path}`);
      if (inside && (!clone || status.rel_path.length > clone.rel_path.length)) clone = status;
    }
    if (clone && !clone.others && !clone.missing) ids.add(skill.id);
  }
  return ids;
}

import type { RepoSourceUpdates, TrackedSkill } from "./tauri";

/** A followed skill whose author changed, renamed or removed it since it was last looked at. */
export const hasUnseenChange = (skill: TrackedSkill) =>
  skill.tracked && !skill.seen && skill.fingerprint !== null;

/** The ids of the skills whose author has an update not looked at yet. */
export function skillsWithAuthorUpdates(updates: RepoSourceUpdates[]): Set<string> {
  const ids = new Set<string>();
  for (const repo of updates)
    for (const author of repo.authors)
      for (const skill of author.skills)
        if (skill.skill_id && hasUnseenChange(skill)) ids.add(skill.skill_id);
  return ids;
}

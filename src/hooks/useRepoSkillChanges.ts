import { useEffect, useState } from "react";
import { getRepoSkillChanges, type RepoSkillChanges } from "../lib/tauri";
import { useOptionalApp } from "../context/AppContext";

/**
 * The changes git finds in the Git project skill `skillId`: not committed, and
 * the author's since the shared commit. Read again when `version` changes and
 * whenever the clones' status is refreshed (a window focus, a fetch). `null`
 * while reading, without a skill, or when the changes cannot be read at all.
 */
export function useRepoSkillChanges(skillId: string | null, version: string): RepoSkillChanges | null {
  const repoStatuses = useOptionalApp()?.repoStatuses;
  // The changes, with the skill they were read for so another skill's are not shown.
  const [read, setRead] = useState<{ id: string; changes: RepoSkillChanges | null } | null>(null);

  useEffect(() => {
    if (!skillId) return;
    let cancelled = false;
    getRepoSkillChanges(skillId)
      .then((changes) => {
        if (!cancelled) setRead({ id: skillId, changes });
      })
      .catch(() => {
        if (!cancelled) setRead({ id: skillId, changes: null });
      });
    return () => {
      cancelled = true;
    };
  }, [skillId, version, repoStatuses]);

  return skillId && read?.id === skillId ? read.changes : null;
}

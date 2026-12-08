import { useEffect, useState } from "react";
import { getSkillCalls, type ManagedSkill } from "../lib/tauri";
import { callClosure } from "../lib/skillCalls";

/**
 * The names of the skills `skillId` calls, directly or not, sorted; empty when
 * there is no skill, it calls nobody, or the calls cannot be read (only a hint).
 */
export function useSkillCalls(skillId: string | null, library: ManagedSkill[] | undefined): string[] {
  // The ids, with the skill they were read for so another skill's are not shown.
  const [called, setCalled] = useState<{ id: string; ids: string[] } | null>(null);

  useEffect(() => {
    if (!skillId) return;
    let cancelled = false;
    getSkillCalls()
      .then((calls) => {
        if (!cancelled) setCalled({ id: skillId, ids: callClosure(skillId, calls ?? {}) });
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [skillId]);

  if (!skillId || called?.id !== skillId) return [];
  return called.ids
    .map((id) => library?.find((other) => other.id === id)?.name ?? id)
    .sort((a, b) => a.localeCompare(b));
}

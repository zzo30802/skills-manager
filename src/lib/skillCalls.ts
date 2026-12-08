/**
 * Which skills a skill calls: for each Git project skill, the ids of the
 * skills of its clone its files name as `/name` (see the backend's
 * `skill_calls`). A hint, never complete.
 */
export type SkillCalls = Record<string, string[]>;

/** Every skill `id` calls, directly or through the skills it calls. */
export function callClosure(id: string, calls: SkillCalls): string[] {
  const seen = new Set<string>();
  const pending = [...(calls[id] ?? [])];
  while (pending.length > 0) {
    const next = pending.pop()!;
    if (next === id || seen.has(next)) continue;
    seen.add(next);
    pending.push(...(calls[next] ?? []));
  }
  return [...seen];
}

/**
 * The skills the selected ones call that are not selected and could be, in
 * the order first reached.
 */
export function uncheckedCallees(
  selected: Iterable<string>,
  calls: SkillCalls,
  canSelect: (id: string) => boolean
): string[] {
  const chosen = new Set(selected);
  const out: string[] = [];
  for (const id of chosen) {
    for (const callee of callClosure(id, calls)) {
      if (!chosen.has(callee) && !out.includes(callee) && canSelect(callee)) out.push(callee);
    }
  }
  return out;
}

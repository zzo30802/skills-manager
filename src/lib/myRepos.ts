import type { LibraryRepoStatus, ManagedSkill } from "./tauri";
import { isRepoSkill, repoRootPath } from "./repoSkill";
import type { SkillListRow } from "./skillRows";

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

/** A Source header whose skills are all in my clones. */
export function isMyRepoHeader(row: Extract<SkillListRow, { kind: "group" }>, mine: Set<string>): boolean {
  return row.skills.length > 0 && row.skills.every((skill) => mine.has(skill.id));
}

export interface RowSegment {
  /** One of my clones: drawn as one block. */
  mine: boolean;
  key: string;
  rows: SkillListRow[];
}

/**
 * Split the rows at each Source header, so one of my clones (its header,
 * folders and skills) can sit on one block. Next to each other, the rows
 * of other Sources stay in one segment.
 */
export function segmentMyRepos(rows: SkillListRow[], mine: Set<string>): RowSegment[] {
  const segments: RowSegment[] = [];
  for (const row of rows) {
    const starts = row.kind === "group" && row.depth === 0;
    const isMine = starts && isMyRepoHeader(row, mine);
    const last = segments[segments.length - 1];
    if (!last || (starts && (isMine || last.mine))) {
      segments.push({ mine: isMine, key: row.kind === "group" ? row.key : row.skill.id, rows: [row] });
    } else {
      last.rows.push(row);
    }
  }
  return segments;
}

import type { ManagedSkill } from "./tauri";
import type { SkillSourceGroup } from "./skillSource";

/**
 * One row of My Skills: a Source or folder header, or a skill. Both views
 * share the same row list so grouping and the ungrouped list render through
 * one path.
 */
export type SkillListRow =
  | {
      kind: "group";
      group: SkillSourceGroup;
      /** "" for the Source itself, else the folder inside it (`ios-simulator-skill/skills`). */
      path: string;
      /** The Source's label at the top; a folder's own name below it. */
      label: string | null;
      /** 0 for the Source, one more for each folder level below it. */
      depth: number;
      /** What `openBySource` records the header's open/closed choice under. */
      key: string;
      /** Every skill under the header, in list order. */
      skills: ManagedSkill[];
      expanded: boolean;
      /** False while a search forces every Source open: the header then has nothing to toggle. */
      collapsible: boolean;
    }
  | { kind: "skill"; skill: ManagedSkill };

interface BuildSkillRowsOptions {
  /** Null when grouping is off, in which case the filtered skills are the rows. */
  groups: SkillSourceGroup[] | null;
  /** The filtered skills, used only when grouping is off. */
  skills: ManagedSkill[];
  /** Explicit open/closed choice per header key; absent means "no choice made yet". */
  openBySource: Record<string, boolean>;
  /** A search forces every Source open, so a match can never hide inside one. */
  searching: boolean;
}

/** The key of a folder header: its Source's key and its path inside it. */
export const folderKey = (sourceKey: string, path: string) =>
  path ? `${sourceKey}::${path}` : sourceKey;

interface FolderNode {
  name: string;
  path: string;
  folders: Map<string, FolderNode>;
  /** The skills directly in this folder. */
  skills: ManagedSkill[];
}

const newNode = (name: string, path: string): FolderNode => ({
  name,
  path,
  folders: new Map(),
  skills: [],
});

/** A Git repo skill's folders inside its clone; every other skill is at the top. */
function folderTree(skills: ManagedSkill[]): FolderNode {
  const root = newNode("", "");
  for (const skill of skills) {
    let node = root;
    for (const part of (skill.repo_folder ?? "").split("/").filter(Boolean)) {
      const path = node.path ? `${node.path}/${part}` : part;
      let next = node.folders.get(part);
      if (!next) {
        next = newNode(part, path);
        node.folders.set(part, next);
      }
      node = next;
    }
    node.skills.push(skill);
  }
  return root;
}

/**
 * A folder holding nothing but one folder reads as one row with it
 * (`ios-simulator-skill/skills`): a header per level would stack headers
 * over a single group of skills.
 */
function compact(node: FolderNode): FolderNode {
  let current = node;
  while (current.skills.length === 0 && current.folders.size === 1) {
    const [only] = current.folders.values();
    current = { ...only, name: `${current.name}/${only.name}` };
  }
  return current;
}

/** Folders by name, as Finder lists them. */
const sortedFolders = (node: FolderNode) =>
  [...node.folders.values()]
    .map(compact)
    .sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: "base" }));

/** Every skill under `node`, folders first, as the rows list them. */
function skillsUnder(node: FolderNode): ManagedSkill[] {
  return [...sortedFolders(node).flatMap(skillsUnder), ...node.skills];
}

export function buildSkillRows({
  groups,
  skills,
  openBySource,
  searching,
}: BuildSkillRowsOptions): SkillListRow[] {
  if (!groups) return skills.map((skill) => ({ kind: "skill", skill }));

  const rows: SkillListRow[] = [];
  const visit = (
    group: SkillSourceGroup,
    node: FolderNode,
    depth: number,
    openByDefault: boolean
  ) => {
    const key = folderKey(group.key, node.path);
    const under = skillsUnder(node);
    const expanded = searching || (openBySource[key] ?? openByDefault);
    rows.push({
      kind: "group",
      group,
      path: node.path,
      label: depth === 0 ? group.label : node.name,
      depth,
      key,
      skills: under,
      expanded,
      collapsible: !searching,
    });
    if (!expanded) return;
    const folders = sortedFolders(node);
    // A folder that is all its parent holds starts open: opening the parent
    // is then enough to see its skills.
    const onlyFolder = folders.length === 1 && node.skills.length === 0;
    for (const folder of folders) {
      visit(group, folder, depth + 1, onlyFolder || skillsUnder(folder).length === 1);
    }
    for (const skill of node.skills) rows.push({ kind: "skill", skill });
  };

  for (const group of groups) {
    // Every source gets a header, including one that holds a single skill, so
    // the grouped view reads the same way whatever the group's size. A group of
    // one starts open, because collapsing it by default would hide the only
    // skill it holds without saving a row.
    visit(group, folderTree(group.skills), 0, group.skills.length === 1);
  }
  return rows;
}

/** Ids of the skills that actually have a row on screen. */
export function renderedSkillIds(rows: SkillListRow[]): string[] {
  return rows.flatMap((row) => (row.kind === "skill" ? [row.skill.id] : []));
}

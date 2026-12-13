import type { ManagedSkill } from "./tauri";

export type PickerStatus = "available" | "installed" | "conflict" | "unavailable";

export interface GlobalPickerContext {
  kind: "global";
  installedSkillIds: Set<string>;
}

export interface ProjectPickerContext {
  kind: "project";
  selectedAgents: string[];
  projectSkillDirNamesByAgent: Record<string, string[]>;
  projectCenterSkillIdsByAgent: Record<string, string[]>;
  dirNameMap: Record<string, string>;
  dirNameMapError: boolean;
}

export type PickerContext = GlobalPickerContext | ProjectPickerContext;

export function classifySkill(skill: ManagedSkill, ctx: PickerContext): PickerStatus {
  if (ctx.kind === "global") {
    return ctx.installedSkillIds.has(skill.id) ? "installed" : "available";
  }

  if (ctx.selectedAgents.length === 0) return "unavailable";

  const allInstalled = ctx.selectedAgents.every((agent) => {
    const installed = ctx.projectCenterSkillIdsByAgent[agent] ?? [];
    return installed.includes(skill.id);
  });
  if (allInstalled) return "installed";

  const dirName = ctx.dirNameMap[skill.id]?.toLowerCase();
  if (ctx.dirNameMapError && !dirName) return "conflict";

  const anyConflict = ctx.selectedAgents.some((agent) => {
    const installed = ctx.projectCenterSkillIdsByAgent[agent] ?? [];
    if (installed.includes(skill.id)) return false;
    if (!dirName) return false;
    const dirNames = ctx.projectSkillDirNamesByAgent[agent] ?? [];
    return dirNames.includes(dirName);
  });
  if (anyConflict) return "conflict";

  return "available";
}

/**
 * For a skill in "conflict": the library skill already deployed in the
 * project under the same folder name for one of the chosen agents, if that
 * is what is in the way (rather than a folder of the user's own).
 */
export function conflictHolder(
  skill: ManagedSkill,
  ctx: PickerContext,
  library: ManagedSkill[],
): ManagedSkill | undefined {
  if (ctx.kind !== "project") return undefined;
  const dirName = ctx.dirNameMap[skill.id]?.toLowerCase();
  if (!dirName) return undefined;
  return library.find(
    (other) =>
      other.id !== skill.id &&
      ctx.dirNameMap[other.id]?.toLowerCase() === dirName &&
      ctx.selectedAgents.some((agent) =>
        (ctx.projectCenterSkillIdsByAgent[agent] ?? []).includes(other.id),
      ),
  );
}

export function targetsToInstall(
  skill: ManagedSkill,
  ctx: ProjectPickerContext,
): string[] {
  return ctx.selectedAgents.filter((agent) => {
    const installed = ctx.projectCenterSkillIdsByAgent[agent] ?? [];
    return !installed.includes(skill.id);
  });
}

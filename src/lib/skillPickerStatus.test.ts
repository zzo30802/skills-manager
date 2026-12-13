import { describe, expect, it } from "vitest";
import { conflictHolder, type ProjectPickerContext } from "./skillPickerStatus";
import type { ManagedSkill } from "./tauri";

const skill = (id: string) => ({ id }) as ManagedSkill;

const ctx = (over: Partial<ProjectPickerContext> = {}): ProjectPickerContext => ({
  kind: "project",
  selectedAgents: ["claude_code"],
  projectSkillDirNamesByAgent: { claude_code: ["tdd"] },
  projectCenterSkillIdsByAgent: { claude_code: ["held"] },
  dirNameMap: { mine: "TDD", held: "Tdd", other: "review" },
  dirNameMapError: false,
  ...over,
});

describe("conflictHolder", () => {
  const library = [skill("mine"), skill("other"), skill("held")];

  it("is the library skill in the project under the same folder, ignoring case", () => {
    expect(conflictHolder(skill("mine"), ctx(), library)?.id).toBe("held");
  });

  it("is none when the folder is the user's own or deployed for another agent only", () => {
    expect(conflictHolder(skill("mine"), ctx({ projectCenterSkillIdsByAgent: {} }), library)).toBeUndefined();
    expect(
      conflictHolder(skill("mine"), ctx({ projectCenterSkillIdsByAgent: { codex: ["held"] } }), library)
    ).toBeUndefined();
    expect(conflictHolder(skill("other"), ctx(), library)).toBeUndefined();
  });

  it("is never the skill itself, and none outside a project", () => {
    expect(conflictHolder(skill("held"), ctx(), library)).toBeUndefined();
    expect(
      conflictHolder(skill("mine"), { kind: "global", installedSkillIds: new Set() }, library)
    ).toBeUndefined();
  });
});

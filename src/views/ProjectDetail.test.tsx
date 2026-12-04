// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ProjectDetail } from "./ProjectDetail";
import type { Project, ProjectSkill } from "../lib/tauri";

const view = vi.hoisted(() => ({ mode: "grid" }));
const calls = vi.hoisted(() => ({
  getProjectSkills: vi.fn(),
  getProjectAgentTargets: vi.fn(),
  previewAddToRepo: vi.fn(),
  addProjectSkillToRepo: vi.fn(),
  updateProjectSkillToCenter: vi.fn(),
}));

// Any other call the page makes resolves to nothing.
vi.mock("../lib/tauri", () =>
  new Proxy(calls as Record<string, unknown>, {
    has: () => true,
    get: (target, key) => {
      if (key === "then") return undefined;
      if (key in target) return target[key as string];
      return vi.fn().mockResolvedValue(null);
    },
  })
);
vi.mock("../hooks/useSkillViewMode", () => ({
  useSkillViewMode: () => [view.mode, vi.fn(), false, vi.fn()],
}));
vi.mock("../hooks/useRevealProjectFolder", () => ({
  useRevealProjectFolder: () => ({ label: "reveal", reveal: vi.fn() }),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("../components/AgentIcon", () => ({ AgentIcon: () => null }));
vi.mock("react-i18next", () => {
  const t = (key: string) => key;
  return { useTranslation: () => ({ t, i18n: { language: "en" } }) };
});
const toast = vi.hoisted(() => ({
  success: vi.fn(),
  error: vi.fn(),
  warning: vi.fn(),
  info: vi.fn(),
  dismiss: vi.fn(),
}));
vi.mock("sonner", () => ({ toast }));

const project = {
  id: "p1",
  name: "ios-my-app",
  path: "/work/ios-my-app",
  workspace_type: "project",
  linked_agent_name: null,
  supports_skill_toggle: true,
  sort_order: 0,
  skill_count: 2,
  sync_health: { in_sync: 0, project_newer: 1, center_newer: 0, diverged: 0, project_only: 1 },
  created_at: 0,
  updated_at: 0,
} as unknown as Project;

vi.mock("../context/AppContext", () => ({
  useApp: () =>
    new Proxy({} as Record<string, unknown>, {
      get: (_, key) => {
        if (key === "projects") return [project];
        if (["presets", "tools", "managedSkills", "repoStatuses"].includes(String(key))) return [];
        return vi.fn().mockResolvedValue(undefined);
      },
    }),
}));

const projectSkill = (name: string, sync_status: ProjectSkill["sync_status"]): ProjectSkill => ({
  name,
  dir_name: name,
  relative_path: name,
  description: null,
  path: `/work/ios-my-app/.claude/skills/${name}`,
  files: [],
  enabled: true,
  agent: "claude_code",
  agent_display_name: "Claude Code",
  tags: [],
  in_center: sync_status !== "project_only",
  sync_status,
  center_skill_id: sync_status === "project_only" ? null : `c-${name}`,
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  calls.getProjectSkills.mockResolvedValue([
    projectSkill("ios-testing", "project_only"),
    projectSkill("review", "project_newer"),
  ]);
  calls.getProjectAgentTargets.mockResolvedValue([
    { key: "claude_code", display_name: "Claude Code", enabled: true, installed: true, is_custom: false },
  ]);
  calls.previewAddToRepo.mockReturnValue(new Promise(() => {}));
  calls.updateProjectSkillToCenter.mockResolvedValue(undefined);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

async function render() {
  await act(async () =>
    root.render(
      <MemoryRouter initialEntries={["/project/p1"]}>
        <Routes>
          <Route path="/project/:id" element={<ProjectDetail />} />
        </Routes>
      </MemoryRouter>
    )
  );
}

/** The smallest element around `name`'s heading that holds its buttons. */
function cardOf(name: string) {
  const heading = [...container.querySelectorAll("h3")].find((h) => h.textContent === name);
  let card: HTMLElement | null = heading ?? null;
  while (card && card.querySelectorAll("button").length < 2) card = card.parentElement;
  if (!card) throw new Error(`no card for ${name}`);
  return card;
}
const titled = (card: HTMLElement, title: string) =>
  [...card.querySelectorAll("button")].filter((b) => b.title === title);

describe("ProjectDetail", () => {
  it.each(["grid", "list"])(
    "offers Add to Git Repo on a skill only in the project, with Update Center in its menu (%s)",
    async (mode) => {
      view.mode = mode;
      await render();
      const only = cardOf("ios-testing");
      expect(titled(only, "project.addToRepo.title")).toHaveLength(1);
      expect(titled(only, "project.updateCenter")).toHaveLength(0);
      const other = cardOf("review");
      expect(titled(other, "project.addToRepo.title")).toHaveLength(0);
      expect(titled(other, "project.updateCenter")).toHaveLength(1);

      await act(async () => titled(only, "mySkills.moreActions")[0].click());
      const item = [...only.querySelectorAll("button")].find((b) => b.textContent === "project.updateCenter");
      await act(async () => item!.click());
      expect(calls.updateProjectSkillToCenter).toHaveBeenCalledWith("p1", "ios-testing", "claude_code");

      const add = titled(cardOf("ios-testing"), "project.addToRepo.title")[0];
      await act(async () => add.click());
      expect(container.querySelector("[role=dialog]")).not.toBeNull();
      expect(calls.previewAddToRepo).toHaveBeenCalledWith("p1", "ios-testing");
    }
  );

  it("closes the dialog and reloads the skills once the skill is in a repo", async () => {
    view.mode = "grid";
    calls.previewAddToRepo.mockResolvedValue({
      name: "ios-testing",
      agents: ["claude_code"],
      refusal: null,
      tracked_by_project: [],
      targets: [{ repo: "skills-ios", folders: [""], taken: [], whole_repo_skill: false }],
    });
    calls.addProjectSkillToRepo.mockResolvedValue({
      skill_id: "s1",
      central_path: "/lib/skills-ios/ios-testing",
      leftovers: ["/work/ios-my-app/.claude/.ios-testing.adding-to-repo-1"],
    });
    await render();
    await act(async () => titled(cardOf("ios-testing"), "project.addToRepo.title")[0].click());
    const loads = calls.getProjectSkills.mock.calls.length;
    const add = [...container.querySelectorAll("[role=dialog] button")].find(
      (b) => b.textContent === "project.addToRepo.add"
    );
    await act(async () => (add as HTMLButtonElement).click());
    expect(calls.addProjectSkillToRepo).toHaveBeenCalledWith("p1", "ios-testing", "skills-ios", "", ["claude_code"]);
    expect(container.querySelector("[role=dialog]")).toBeNull();
    expect(toast.success).toHaveBeenCalledWith("project.addToRepo.success");
    expect(toast.warning).toHaveBeenCalledWith("project.addToRepo.leftovers");
    expect(calls.getProjectSkills.mock.calls.length).toBeGreaterThan(loads);
  });
});

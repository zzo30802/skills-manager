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
  getProjectSkillDocument: vi.fn(),
  getSkillDocument: vi.fn(),
  previewAddToRepo: vi.fn(),
  addProjectSkillToRepo: vi.fn(),
  replaceProjectCopyWithLink: vi.fn(),
  updateProjectSkillToCenter: vi.fn(),
  getSkillCalls: vi.fn(),
}));
const library = vi.hoisted(() => ({
  skills: [] as { id: string; name: string; central_path: string; source_type: string }[],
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
        if (key === "managedSkills") return library.skills;
        if (["presets", "tools", "repoStatuses"].includes(String(key))) return [];
        return vi.fn().mockResolvedValue(undefined);
      },
    }),
}));

const projectSkill = (
  name: string,
  sync_status: ProjectSkill["sync_status"],
  agent: "claude_code" | "cursor" = "claude_code"
): ProjectSkill => ({
  name,
  dir_name: name,
  relative_path: name,
  description: null,
  path: `/work/ios-my-app/${agent === "cursor" ? ".cursor" : ".claude"}/skills/${name}`,
  files: [],
  enabled: true,
  agent,
  agent_display_name: agent === "cursor" ? "Cursor" : "Claude Code",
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
  calls.getSkillDocument.mockResolvedValue({ skill_name: "", filename: "SKILL.md", content: "center" });
  calls.previewAddToRepo.mockReturnValue(new Promise(() => {}));
  calls.updateProjectSkillToCenter.mockResolvedValue(undefined);
  calls.getSkillCalls.mockResolvedValue({});
  library.skills = [
    { id: "c-ios-testing", name: "ios-testing", central_path: "/lib/skills/skills-ios/ios-testing", source_type: "repo" },
  ];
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

  it.each(["grid", "list"])(
    "offers to replace a folder named like a repo skill with a link, warning it is deleted (%s)",
    async (mode) => {
      view.mode = mode;
      calls.getProjectSkills.mockResolvedValue([
        projectSkill("ios-testing", "in_sync"),
        projectSkill("ios-testing", "not_linked", "cursor"),
      ]);
      calls.replaceProjectCopyWithLink.mockResolvedValue("/work/ios-my-app/.cursor/skills/ios-testing");
      await render();
      const card = cardOf("ios-testing");
      expect(card.textContent).toContain("project.syncStatus.notLinked");
      expect(titled(card, "project.updateCenter")).toHaveLength(0);
      expect(titled(card, "project.updateProject")).toHaveLength(0);
      expect(titled(card, "project.resetFromCenter")).toHaveLength(0);
      expect(titled(card, "project.addToRepo.title")).toHaveLength(0);

      await act(async () => titled(card, "project.replaceWithLink.title")[0].click());
      expect(container.textContent).toContain("project.replaceWithLink.warning");
      // Only the folder that goes: the Claude Code link stays.
      expect(container.textContent).toContain("/work/ios-my-app/.cursor/skills/ios-testing");
      expect(container.textContent).not.toContain("/work/ios-my-app/.claude/skills/ios-testing");
      const loads = calls.getProjectSkills.mock.calls.length;
      const confirm = [...container.querySelectorAll("button")].filter(
        (b) => b.textContent === "project.replaceWithLink.title"
      );
      await act(async () => confirm[confirm.length - 1].click());
      expect(calls.replaceProjectCopyWithLink).toHaveBeenCalledTimes(1);
      expect(calls.replaceProjectCopyWithLink).toHaveBeenCalledWith("p1", "ios-testing", "cursor");
      expect(toast.success).toHaveBeenCalledWith("project.replaceWithLink.success");
      expect(calls.getProjectSkills.mock.calls.length).toBeGreaterThan(loads);
    }
  );

  it("says why a replacement failed and reloads what is there", async () => {
    calls.getProjectSkills.mockResolvedValue([projectSkill("ios-testing", "not_linked", "cursor")]);
    calls.replaceProjectCopyWithLink.mockRejectedValue(new Error("in the Trash, but the link could not be made"));
    await render();
    await act(async () => titled(cardOf("ios-testing"), "project.replaceWithLink.title")[0].click());
    const loads = calls.getProjectSkills.mock.calls.length;
    const confirm = [...container.querySelectorAll("button")].filter(
      (b) => b.textContent === "project.replaceWithLink.title"
    );
    await act(async () => confirm[confirm.length - 1].click());
    expect(toast.error).toHaveBeenCalled();
    expect(toast.success).not.toHaveBeenCalled();
    expect(calls.getProjectSkills.mock.calls.length).toBeGreaterThan(loads);
  });

  it("opens the folder of its own, not the link, in the detail", async () => {
    calls.getProjectSkills.mockResolvedValue([
      projectSkill("ios-testing", "in_sync"),
      projectSkill("ios-testing", "not_linked", "cursor"),
    ]);
    calls.getProjectSkillDocument.mockResolvedValue({ skill_name: "ios-testing", filename: "SKILL.md", content: "x" });
    await render();
    const heading = [...container.querySelectorAll("h3")].find((h) => h.textContent === "ios-testing")!;
    await act(async () => heading.click());
    expect(calls.getProjectSkillDocument).toHaveBeenCalledWith("p1", "ios-testing", "cursor");
  });

  it("lists the skills a deployed Git project skill calls in its detail", async () => {
    calls.getProjectSkills.mockResolvedValue([projectSkill("ios-testing", "in_sync")]);
    calls.getProjectSkillDocument.mockResolvedValue({ skill_name: "ios-testing", filename: "SKILL.md", content: "x" });
    calls.getSkillCalls.mockResolvedValue({ "c-ios-testing": ["c-run"], "c-run": ["c-judge"] });
    library.skills.push(
      { id: "c-run", name: "run-eval", central_path: "/lib/skills/skills-ios/run-eval", source_type: "repo" },
      { id: "c-judge", name: "eval-judge", central_path: "/lib/skills/skills-ios/eval-judge", source_type: "repo" }
    );
    await render();
    const heading = [...container.querySelectorAll("h3")].find((h) => h.textContent === "ios-testing")!;
    await act(async () => heading.click());
    expect(document.body.querySelector("[data-testid=skill-calls]")?.textContent).toBe("eval-judge, run-eval");
  });

  it("has no calls in the detail of a skill only in the project", async () => {
    calls.getProjectSkills.mockResolvedValue([projectSkill("ios-testing", "project_only")]);
    calls.getProjectSkillDocument.mockResolvedValue({ skill_name: "ios-testing", filename: "SKILL.md", content: "x" });
    calls.getSkillCalls.mockResolvedValue({ "c-ios-testing": ["c-ios-testing"] });
    await render();
    const heading = [...container.querySelectorAll("h3")].find((h) => h.textContent === "ios-testing")!;
    await act(async () => heading.click());
    expect(document.body.querySelector("[data-testid=skill-calls]")).toBeNull();
    expect(calls.getSkillCalls).not.toHaveBeenCalled();
  });

  it.each(["diff", "center"])("shows an empty repo SKILL.md as a document, not as unreadable (%s)", async (tab) => {
    calls.getProjectSkills.mockResolvedValue([projectSkill("ios-testing", "not_linked", "cursor")]);
    calls.getProjectSkillDocument.mockResolvedValue({ skill_name: "ios-testing", filename: "SKILL.md", content: "dfdsfsdfsd" });
    calls.getSkillDocument.mockResolvedValue({ skill_name: "ios-testing", filename: "SKILL.md", content: "" });
    await render();
    const heading = [...container.querySelectorAll("h3")].find((h) => h.textContent === "ios-testing")!;
    await act(async () => heading.click());
    // The detail sheet is portaled to the body.
    const tabButton = [...document.body.querySelectorAll("button")].find(
      (b) => b.textContent === (tab === "diff" ? "mySkills.docTabs.diff" : "project.docTabs.center")
    )!;
    await act(async () => tabButton.click());
    expect(document.body.textContent).not.toContain("mySkills.sourceDiffUnavailable");
    if (tab === "diff") {
      expect(document.body.textContent).toContain("dfdsfsdfsd");
      // Each side says which file it is.
      expect(document.body.querySelector("[data-testid=diff-original-label]")?.textContent).toBe(
        "mySkills.docTabs.local · /work/ios-my-app/.cursor/skills/ios-testing/SKILL.md"
      );
      expect(document.body.querySelector("[data-testid=diff-updated-label]")?.textContent).toBe(
        "project.docTabs.center · /lib/skills/skills-ios/ios-testing/SKILL.md"
      );
    }
  });
});

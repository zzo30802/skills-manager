// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { WorkspaceView } from "./WorkspaceView";
import { CODING_WORKSPACE_CONFIG } from "./workspaceConfigs";
import type { ProjectSkill, ToolInfo } from "../lib/tauri";

const calls = vi.hoisted(() => ({
  getGlobalLocalSkills: vi.fn(),
  getGlobalLocalSkillDocument: vi.fn(),
  getSkillDocument: vi.fn(),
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
  useSkillViewMode: () => ["grid", vi.fn(), false, vi.fn()],
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("../components/AgentIcon", () => ({ AgentIcon: () => null }));
vi.mock("react-i18next", () => {
  const t = (key: string) => key;
  return { useTranslation: () => ({ t, i18n: { language: "en" } }) };
});
vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn(), warning: vi.fn(), info: vi.fn(), dismiss: vi.fn() },
}));

const tool: ToolInfo = {
  key: "claude_code",
  display_name: "Claude Code",
  installed: true,
  skills_dir: "/agent/.claude/skills",
  enabled: true,
  is_custom: false,
  has_path_override: false,
  project_relative_skills_dir: ".claude/skills",
  has_project_path_override: false,
  category: "coding",
  icon: null,
};

vi.mock("../context/AppContext", () => ({
  useApp: () =>
    new Proxy({} as Record<string, unknown>, {
      get: (_, key) => {
        if (key === "tools") return [tool];
        if (key === "managedSkills") return [{ id: "c-ios-testing", central_path: "/lib/skills/skills-ios/ios-testing", targets: [], tags: [] }];
        if (["presets", "projects", "repoStatuses"].includes(String(key))) return [];
        if (["activePreset", "viewedPreset"].includes(String(key))) return null;
        return vi.fn().mockResolvedValue(undefined);
      },
    }),
}));

const local: ProjectSkill = {
  name: "ios-testing",
  dir_name: "ios-testing",
  relative_path: "ios-testing",
  description: null,
  path: "/agent/.claude/skills/ios-testing",
  files: [],
  enabled: true,
  agent: "claude_code",
  agent_display_name: "Claude Code",
  tags: [],
  in_center: true,
  sync_status: "diverged",
  center_skill_id: "c-ios-testing",
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  calls.getGlobalLocalSkills.mockResolvedValue([local]);
  calls.getGlobalLocalSkillDocument.mockResolvedValue({ skill_name: "ios-testing", filename: "SKILL.md", content: "dfdsfsdfsd" });
  calls.getSkillDocument.mockResolvedValue({ skill_name: "ios-testing", filename: "skill.md", content: "" });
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
      <MemoryRouter initialEntries={["/global-workspace/claude_code"]}>
        <Routes>
          <Route path="/global-workspace/:agentKey" element={<WorkspaceView config={CODING_WORKSPACE_CONFIG} />} />
        </Routes>
      </MemoryRouter>
    )
  );
}

const button = (text: string) =>
  [...document.body.querySelectorAll("button")].find((b) => b.textContent === text);

describe("WorkspaceView", () => {
  it.each(["diff", "center"])("shows an empty library SKILL.md as a document, not as unreadable (%s)", async (tab) => {
    await render();
    const card = [...container.querySelectorAll("h3")].find((h) => h.textContent === "ios-testing");
    if (!card) throw new Error(`no card in: ${container.textContent}`);
    await act(async () => card.click());
    const tabButton = button(tab === "diff" ? "mySkills.docTabs.diff" : "project.docTabs.center");
    if (!tabButton) throw new Error(`no tab in: ${document.body.textContent}`);
    await act(async () => tabButton.click());
    expect(document.body.textContent).not.toContain("mySkills.sourceDiffUnavailable");
    if (tab === "diff") {
      expect(document.body.textContent).toContain("dfdsfsdfsd");
      expect(document.body.querySelector("[data-testid=diff-original-label]")?.textContent).toBe(
        "mySkills.docTabs.local · /agent/.claude/skills/ios-testing/SKILL.md"
      );
      expect(document.body.querySelector("[data-testid=diff-updated-label]")?.textContent).toBe(
        "project.docTabs.center · /lib/skills/skills-ios/ios-testing/skill.md"
      );
    }
  });
});

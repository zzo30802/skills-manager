// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AddSkillsSheet } from "./AddSkillsSheet";
import type { ManagedSkill } from "../lib/tauri";

const api = vi.hoisted(() => ({
  getSkillCalls: vi.fn(),
  slugifySkillNames: vi.fn(),
}));
vi.mock("../lib/tauri", () =>
  new Proxy(api as Record<string, unknown>, {
    has: () => true,
    get: (target, key) => {
      if (key === "then") return undefined;
      if (key in target) return target[key as string];
      return vi.fn().mockResolvedValue(null);
    },
  })
);
// Keys come back with their values, so a test can see what a label says.
vi.mock("react-i18next", () => {
  const t = (key: string, values?: Record<string, unknown>) => (values ? `${key}${JSON.stringify(values)}` : key);
  return { useTranslation: () => ({ t, i18n: { language: "en" } }) };
});
vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }));
vi.mock("./AgentIcon", () => ({ AgentIcon: () => null }));

const repoSkill = (id: string, name: string): ManagedSkill => ({
  id,
  name,
  description: null,
  source_type: "repo",
  source_ref: null,
  source_ref_resolved: null,
  source_subpath: `.agents/skills/${name}`,
  source_branch: "main",
  source_revision: null,
  remote_revision: null,
  update_status: "local_only",
  last_checked_at: null,
  last_check_error: null,
  central_path: `/lib/skills/skillevol-demo/.agents/skills/${name}`,
  enabled: true,
  created_at: 0,
  updated_at: 0,
  status: "ok",
  targets: [],
  preset_ids: [],
  tags: [],
});

const skills = [
  repoSkill("loop", "skillevol-loop"),
  repoSkill("define", "skillevol-define-evals"),
  repoSkill("run", "skillevol-run-eval"),
  repoSkill("other", "unrelated"),
];

let container: HTMLDivElement;
let root: Root;

async function render(installed: string[] = [], library = skills) {
  await act(async () =>
    root.render(
      <AddSkillsSheet
        open
        onClose={() => {}}
        target={{
          kind: "global",
          agentKey: "claude_code",
          agentDisplayName: "Claude Code",
          installedSkillIds: new Set(installed),
        }}
        managedSkills={library}
        onInstalled={() => {}}
      />
    )
  );
}

// The name inside a row; a click on it bubbles to the row.
async function clickRow(name: string) {
  const label = [...document.body.querySelectorAll<HTMLElement>("*")].find(
    (el) => el.children.length === 0 && el.textContent === name
  );
  if (!label) throw new Error(`no row for ${name} in: ${document.body.textContent}`);
  await act(async () => label.click());
}

const notice = () => document.body.querySelector("[data-testid=calls-missing]");

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  api.getSkillCalls.mockResolvedValue({ loop: ["define", "run"], define: ["run"] });
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("AddSkillsSheet", () => {
  it("names the skills a selected one calls and selects them on request", async () => {
    await render();
    expect(notice()).toBeNull();

    await clickRow("skillevol-loop");
    expect(notice()?.textContent).toContain(
      'addFromLibrary.callsMissing{"names":"skillevol-define-evals, skillevol-run-eval"}'
    );

    const selectThem = [...(notice()?.querySelectorAll("button") ?? [])].find(
      (b) => b.textContent === "addFromLibrary.selectCallees"
    );
    await act(async () => selectThem?.click());
    expect(notice()).toBeNull();
    expect(document.body.textContent).toContain('addFromLibrary.selectedCount{"count":3}');
  });

  it("leaves out callees already installed", async () => {
    await render(["run"]);
    await clickRow("skillevol-loop");
    expect(notice()?.textContent).toContain('addFromLibrary.callsMissing{"names":"skillevol-define-evals"}');
  });

  it("works as before when the calls cannot be read", async () => {
    api.getSkillCalls.mockRejectedValue(new Error("no"));
    await render();
    await clickRow("skillevol-loop");
    expect(notice()).toBeNull();
    expect(document.body.textContent).toContain('addFromLibrary.selectedCount{"count":1}');
  });

  it("names the library skill that already holds a conflicting folder in the project", async () => {
    const inClone = (id: string, clone: string): ManagedSkill => ({
      ...repoSkill(id, "tdd"),
      central_path: `/lib/skills/${clone}/.agents/skills/tdd`,
    });
    const library = [inClone("a", "clone-a"), inClone("b", "clone-b"), repoSkill("other", "other")];
    api.slugifySkillNames.mockImplementation(async (names: string[]) => names);
    await act(async () =>
      root.render(
        <AddSkillsSheet
          open
          onClose={() => {}}
          target={{
            kind: "project",
            projectId: "p",
            projectName: "P",
            exportTargets: [
              { key: "claude_code", display_name: "Claude Code", enabled: true, installed: true, is_custom: false },
            ],
            projectSkillDirNamesByAgent: { claude_code: ["tdd", "mine"] },
            projectCenterSkillIdsByAgent: { claude_code: ["a"] },
            initialSelectedAgents: ["claude_code"],
            onPersistLastUsed: () => {},
          }}
          managedSkills={library}
          onInstalled={() => {}}
        />
      )
    );
    const titles = [...document.body.querySelectorAll<HTMLElement>("[title]")].map((el) => el.title);
    expect(titles).toContain(
      `addFromLibrary.tooltip.conflictWith${JSON.stringify({ other: "clone-a/.agents/skills/tdd" })}`
    );
    expect(titles).not.toContain("addFromLibrary.tooltip.conflict");
  });

  it("does not offer a trial copy moved into the user's repo", async () => {
    const moved = { ...repoSkill("moved", "skillevol-moved"), moved_to: "my-skills/ios/skillevol-moved" };
    await render([], [...skills, moved]);
    expect(document.body.textContent).toContain("skillevol-loop");
    expect(document.body.textContent).not.toContain("skillevol-moved");
  });
});

// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AddToRepoDialog } from "./AddToRepoDialog";
import type { AddToRepoPreview, ProjectAgentTarget } from "../lib/tauri";

const api = vi.hoisted(() => ({
  previewAddToRepo: vi.fn(),
  addProjectSkillToRepo: vi.fn(),
}));
const toast = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn() }));

vi.mock("react-i18next", () => {
  const t = (key: string, values?: Record<string, unknown>) => (values ? `${key}${JSON.stringify(values)}` : key);
  return { useTranslation: () => ({ t }) };
});
vi.mock("sonner", () => ({ toast }));
vi.mock("../lib/tauri", () => api);
vi.mock("./AgentIcon", () => ({ AgentIcon: () => null }));

const agent = (key: string, over: Partial<ProjectAgentTarget> = {}): ProjectAgentTarget => ({
  key,
  display_name: key,
  enabled: true,
  installed: true,
  is_custom: false,
  ...over,
});
const AGENTS = [agent("claude_code"), agent("cursor"), agent("codex", { installed: false })];

const preview = (over: Partial<AddToRepoPreview> = {}): AddToRepoPreview => ({
  name: "ios-testing",
  agents: ["claude_code"],
  refusal: null,
  tracked_by_project: [],
  targets: [
    { repo: "skills-ios", folders: [""], taken: [], whole_repo_skill: false },
    { repo: "skills-split", folders: ["ios", "android", ""], taken: ["android"], whole_repo_skill: false },
    { repo: "one-skill", folders: [], taken: [], whole_repo_skill: true },
  ],
  ...over,
});

let container: HTMLDivElement;
let root: Root;
const onClose = vi.fn();
const onAdded = vi.fn();

async function render() {
  await act(async () =>
    root.render(
      <AddToRepoDialog
        projectId="p1"
        skillRelativePath="ios-testing"
        agents={AGENTS}
        onClose={onClose}
        onAdded={onAdded}
      />
    )
  );
}

const buttonWith = (text: string) => {
  const found = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes(text));
  if (!found) throw new Error(`no button with "${text}" in: ${container.textContent}`);
  return found;
};
const selects = () => [...container.querySelectorAll("select")];
const destination = () => container.querySelector("[data-testid=add-to-repo-destination]")?.textContent;

async function choose(select: HTMLSelectElement, value: string) {
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")!.set!;
    setter.call(select, value);
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("AddToRepoDialog", () => {
  it("offers the clones that can hold a skill, and the folder only when there is a choice", async () => {
    api.previewAddToRepo.mockResolvedValue(preview());
    await render();
    expect(api.previewAddToRepo).toHaveBeenCalledWith("p1", "ios-testing");
    const [repo] = selects();
    expect([...repo.options].map((o) => o.value)).toEqual(["skills-ios", "skills-split"]);
    expect(selects()).toHaveLength(1);
    expect(destination()).toBe("skills-ios/ios-testing");

    await choose(repo, "skills-split");
    const folder = selects()[1];
    expect([...folder.options].map((o) => o.textContent)).toEqual(["ios", "android", "project.addToRepo.root"]);
    expect(destination()).toBe("skills-split/ios/ios-testing");
    expect(buttonWith("project.addToRepo.add").disabled).toBe(false);

    await choose(folder, "android");
    expect(container.textContent).toContain("project.addToRepo.taken");
    expect(buttonWith("project.addToRepo.add").disabled).toBe(true);
  });

  it("adds with the agents holding a copy plus the ones ticked", async () => {
    api.previewAddToRepo.mockResolvedValue(preview());
    const result = { skill_id: "s1", central_path: "/lib/skills-ios/ios-testing", leftovers: [] };
    api.addProjectSkillToRepo.mockResolvedValue(result);
    await render();

    const rows = [...container.querySelectorAll("button[aria-pressed]")];
    expect(rows.map((b) => b.textContent)).toEqual(["claude_code", "cursor"]);
    const held = buttonWith("claude_code");
    expect(held.getAttribute("aria-pressed")).toBe("true");
    expect(held.disabled).toBe(true);
    await act(async () => buttonWith("cursor").click());

    await act(async () => buttonWith("project.addToRepo.add").click());
    expect(api.addProjectSkillToRepo).toHaveBeenCalledWith(
      "p1",
      "ios-testing",
      "skills-ios",
      "",
      ["claude_code", "cursor"]
    );
    expect(onAdded).toHaveBeenCalledWith(result, "skills-ios");
  });

  it("names the reason a skill cannot be added and does not offer to add it", async () => {
    api.previewAddToRepo.mockResolvedValue(
      preview({ refusal: { code: "copies_differ", paths: ["/a", "/b"] } })
    );
    await render();
    expect(container.textContent).toContain("project.addToRepo.refusal.copies_differ");
    expect(selects()).toHaveLength(0);
    expect(buttonWith("project.addToRepo.add").disabled).toBe(true);
  });

  it("warns when the project's git tracks the copy", async () => {
    api.previewAddToRepo.mockResolvedValue(preview({ tracked_by_project: ["/p/.claude/skills/ios-testing"] }));
    await render();
    expect(container.querySelector("[data-testid=add-to-repo-tracked]")).not.toBeNull();
  });

  it("says so when no clone can take it", async () => {
    api.previewAddToRepo.mockResolvedValue(
      preview({ targets: [{ repo: "one-skill", folders: [], taken: [], whole_repo_skill: true }] })
    );
    await render();
    expect(container.textContent).toContain("project.addToRepo.noRepos");
    expect(buttonWith("project.addToRepo.add").disabled).toBe(true);
  });

  it("stays open and shows the error when the add fails", async () => {
    api.previewAddToRepo.mockResolvedValue(preview());
    api.addProjectSkillToRepo.mockRejectedValue(new Error("boom"));
    await render();
    await act(async () => buttonWith("project.addToRepo.add").click());
    expect(toast.error).toHaveBeenCalled();
    expect(onAdded).not.toHaveBeenCalled();
    expect(buttonWith("project.addToRepo.add").disabled).toBe(false);
  });
});

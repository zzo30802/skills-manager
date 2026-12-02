// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { GitProjectsSection } from "./GitProjectsSection";
import type { HiddenRepoSkill, LibraryRepo, ManagedSkill } from "../lib/tauri";

const api = vi.hoisted(() => ({
  listLibraryRepos: vi.fn(),
  listHiddenRepoSkills: vi.fn(),
  listIgnoredRepoSkills: vi.fn(),
  rescanLibraryRepos: vi.fn(),
  relinkLibraryRepo: vi.fn(),
  forgetLibraryRepo: vi.fn(),
  deleteManagedSkill: vi.fn(),
  unignoreRepoSkill: vi.fn(),
}));
const app = vi.hoisted(() => ({
  managedSkills: [] as ManagedSkill[],
  refreshManagedSkills: vi.fn().mockResolvedValue(undefined),
}));

// Keys come back with their values, so a test can see what a label says.
vi.mock("react-i18next", () => ({
  useTranslation: () => ({
    t: (key: string, values?: Record<string, unknown>) => (values ? `${key}${JSON.stringify(values)}` : key),
  }),
}));
vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn() } }));
vi.mock("../context/AppContext", () => ({ useApp: () => app }));
vi.mock("../lib/tauri", () => api);

const LIB = "/lib/skills";

const repo = (rel_path: string, over: Partial<LibraryRepo> = {}): LibraryRepo => ({
  rel_path,
  root: `${LIB}/${rel_path}`,
  origin_url: null,
  branch: "main",
  missing: false,
  relink_candidates: [],
  ...over,
});

const hiddenSkill: HiddenRepoSkill = {
  id: "s-new",
  name: "new-skill",
  repo: "skills-ios",
  path: "new-skill",
  refs: [
    { kind: "branch", name: "dev" },
    { kind: "remote", name: "origin/feature" },
    { kind: "tag", name: "v1.0" },
  ],
  error: null,
};

let container: HTMLDivElement;
let root: Root;

async function render() {
  await act(async () => root.render(<GitProjectsSection />));
}

const buttonWith = (text: string) => {
  const found = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes(text));
  if (!found) throw new Error(`no button with "${text}" in: ${container.textContent}`);
  return found;
};

async function click(button: HTMLElement) {
  await act(async () => button.click());
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  app.managedSkills = [];
  api.listLibraryRepos.mockResolvedValue([repo("skills-ios")]);
  api.listHiddenRepoSkills.mockResolvedValue([]);
  api.listIgnoredRepoSkills.mockResolvedValue([]);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("GitProjectsSection", () => {
  it("lists the skills off the current branch with the branches and tags that have them", async () => {
    api.listHiddenRepoSkills.mockResolvedValue([hiddenSkill]);
    await render();
    const toggle = buttonWith('settings.repos.hidden{"count":1}');
    expect(container.textContent).not.toContain("new-skill");

    await click(toggle);
    expect(container.textContent).toContain("new-skill");
    expect(container.textContent).toContain("dev");
    expect(container.textContent).toContain("origin/feature");
    expect(container.textContent).toContain('settings.repos.refTag{"name":"v1.0"}');
  });

  it("says when a hidden skill's branches cannot be read", async () => {
    api.listHiddenRepoSkills.mockResolvedValue([{ ...hiddenSkill, refs: [], error: "cannot read the ref refs/heads/dev" }]);
    await render();
    await click(buttonWith("settings.repos.hidden"));
    expect(container.textContent).toContain(
      'settings.repos.refsUnknown{"error":"cannot read the ref refs/heads/dev"}'
    );
  });

  it("removes a hidden skill's record only after the user confirms", async () => {
    api.listHiddenRepoSkills.mockResolvedValue([hiddenSkill]);
    api.deleteManagedSkill.mockResolvedValue(undefined);
    await render();
    await click(buttonWith("settings.repos.hidden"));
    await click(buttonWith("settings.repos.removeHidden"));
    expect(api.deleteManagedSkill).not.toHaveBeenCalled();
    expect(container.textContent).toContain("settings.repos.removeHiddenConfirm");

    // The dialog's confirm button is the last one with the label.
    const confirms = [...container.querySelectorAll("button")].filter((b) =>
      b.textContent?.includes("settings.repos.removeHidden")
    );
    await click(confirms[confirms.length - 1]);
    expect(api.deleteManagedSkill).toHaveBeenCalledWith("s-new");
  });

  it("offers each clone of the same repository to relink a missing one to", async () => {
    api.listLibraryRepos.mockResolvedValue([
      repo("skills-ios", { missing: true, relink_candidates: ["ios-renamed"] }),
      repo("ios-renamed"),
    ]);
    api.relinkLibraryRepo.mockResolvedValue({ moved: 2, merged: 2 });
    await render();
    await click(buttonWith('settings.repos.relinkTo{"path":"ios-renamed"}'));
    expect(api.relinkLibraryRepo).toHaveBeenCalledWith("skills-ios", "ios-renamed");
  });

  it("says where to look when no clone of a missing repository is in the library", async () => {
    api.listLibraryRepos.mockResolvedValue([repo("skills-ios", { missing: true })]);
    await render();
    expect(container.textContent).toContain("settings.repos.noCandidates");
    expect(container.textContent).not.toContain("settings.repos.relinkTo");
  });

  it("forgets a missing repository only after confirming how many records go", async () => {
    api.listLibraryRepos.mockResolvedValue([repo("skills-ios", { missing: true })]);
    api.forgetLibraryRepo.mockResolvedValue(2);
    app.managedSkills = [
      { id: "a", central_path: `${LIB}/skills-ios/review` },
      { id: "b", central_path: `${LIB}/skills-ios/group/deep` },
      { id: "c", central_path: `${LIB}/skills-ios-old/review` },
      { id: "d", central_path: `${LIB}/other/review` },
    ] as ManagedSkill[];
    await render();
    await click(buttonWith("settings.repos.forget"));
    expect(api.forgetLibraryRepo).not.toHaveBeenCalled();
    expect(container.textContent).toContain('settings.repos.forgetConfirm{"count":2}');

    const confirms = [...container.querySelectorAll("button")].filter(
      (b) => b.textContent === "settings.repos.forget"
    );
    await click(confirms[confirms.length - 1]);
    expect(api.forgetLibraryRepo).toHaveBeenCalledWith("skills-ios");
  });
});

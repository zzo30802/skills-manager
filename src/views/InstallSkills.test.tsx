// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { InstallSkills } from "./InstallSkills";
import type { GitPreviewResult, ManagedSkill } from "../lib/tauri";

const app = vi.hoisted(() => ({
  managedSkills: [] as ManagedSkill[],
  refreshPresets: vi.fn(),
  refreshManagedSkills: vi.fn(),
  openSkillDetailById: vi.fn(),
}));

// Any other call the page makes resolves to nothing.
const tauri = vi.hoisted(() => ({
  fetchLeaderboard: vi.fn(),
  previewGitInstall: vi.fn(),
  confirmGitInstall: vi.fn(),
  cancelGitPreview: vi.fn(),
  cancelInstall: vi.fn(),
  cloneGitRepo: vi.fn(),
}));
vi.mock("../lib/tauri", () =>
  new Proxy(tauri, {
    get: (target, key) =>
      key === "then"
        ? undefined
        : key in target
          ? target[key as keyof typeof target]
          : vi.fn().mockResolvedValue(null),
  })
);
const toast = vi.hoisted(() => ({
  success: vi.fn(),
  error: vi.fn(),
  info: vi.fn(),
  loading: vi.fn(() => "toast"),
  dismiss: vi.fn(),
}));
vi.mock("sonner", () => ({ toast }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn().mockResolvedValue(() => {}) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));
// Keys come back with their values, so a test can see what a label says.
vi.mock("react-i18next", () => {
  const t = (key: string, values?: Record<string, unknown>) =>
    values ? `${key}${JSON.stringify(values)}` : key;
  return { useTranslation: () => ({ t, i18n: { language: "en" } }) };
});
vi.mock("../context/AppContext", () => ({ useApp: () => app }));

const URL = "https://github.com/Dimillian/Skills";

const preview = (over: Partial<GitPreviewResult> = {}): GitPreviewResult => ({
  temp_dir: "/tmp/preview",
  skills: [
    { rel_path: "skills/review", name: "review", description: "Reviews code" },
    { rel_path: "skills/plan", name: "plan", description: null },
  ],
  skipped: [],
  clone_folder: "Skills",
  scoped: false,
  library_dir: "/home/me/.skills-manager/skills",
  ...over,
});

const copied = (name: string, over: Partial<ManagedSkill> = {}): ManagedSkill =>
  ({
    id: name,
    name,
    source_type: "git",
    source_ref: URL,
    source_ref_resolved: `${URL}.git`,
    central_path: `/home/me/.skills-manager/skills/${name}`,
    targets: [],
    tags: [],
    ...over,
  }) as unknown as ManagedSkill;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  for (const mock of Object.values(tauri)) mock.mockReset().mockResolvedValue(undefined);
  for (const mock of Object.values(toast)) mock.mockClear();
  tauri.fetchLeaderboard.mockResolvedValue([]);
  tauri.previewGitInstall.mockResolvedValue(preview());
  tauri.cloneGitRepo.mockResolvedValue({ rel_path: "Skills", skills: 2 });
  app.managedSkills = [];
  app.refreshPresets.mockResolvedValue(undefined);
  app.refreshManagedSkills.mockResolvedValue(undefined);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const buttonWith = (text: string) => {
  const found = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes(text));
  if (!found) throw new Error(`no button with "${text}" in: ${container.textContent}`);
  return found;
};

const hasButton = (text: string) =>
  [...container.querySelectorAll("button")].some((b) => b.textContent?.includes(text));

async function click(button: HTMLElement) {
  await act(async () => button.click());
}

async function type(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  await act(async () => {
    setter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

/** Open the Git tab, enter `url` and preview it. */
async function openPreview(url = URL) {
  await act(async () =>
    root.render(
      <MemoryRouter initialEntries={["/install?tab=git"]}>
        <InstallSkills />
      </MemoryRouter>
    )
  );
  const input = container.querySelector<HTMLInputElement>(
    'input[placeholder="install.repoUrlPlaceholder"]'
  )!;
  await type(input, url);
  await click(buttonWith("install.installClone"));
}

const folderInput = () => container.querySelector<HTMLInputElement>("#git-clone-folder");

describe("Git install: clone the whole repo", () => {
  it("clones into the folder named after the repo, with the list read-only", async () => {
    await openPreview();
    await click(buttonWith("install.gitPreview.modeClone"));

    expect(folderInput()!.value).toBe("Skills");
    expect(container.textContent).toContain("/home/me/.skills-manager/skills/Skills");
    expect(container.textContent).toContain("install.gitPreview.cloneList");
    expect(container.querySelectorAll('input[type="checkbox"]')).toHaveLength(0);
    expect(container.textContent).toContain("review");

    await click(buttonWith("install.gitPreview.cloneConfirm"));

    expect(tauri.cloneGitRepo).toHaveBeenCalledWith(URL, "Skills");
    expect(tauri.confirmGitInstall).not.toHaveBeenCalled();
    expect(tauri.cancelGitPreview).toHaveBeenCalledWith("/tmp/preview");
    expect(toast.success).toHaveBeenCalledWith(
      'install.gitPreview.cloned{"folder":"Skills"}',
      { id: "toast" }
    );
    expect(app.refreshManagedSkills).toHaveBeenCalled();
    expect(folderInput()).toBeNull();
  });

  it("clones into the folder the user names, and not without one", async () => {
    await openPreview();
    await click(buttonWith("install.gitPreview.modeClone"));

    await type(folderInput()!, "  ");
    expect(buttonWith("install.gitPreview.cloneConfirm").disabled).toBe(true);
    await type(folderInput()!, " Tools ");
    expect(container.textContent).toContain("/home/me/.skills-manager/skills/Tools");
    await click(buttonWith("install.gitPreview.cloneConfirm"));

    expect(tauri.cloneGitRepo).toHaveBeenCalledWith(URL, "Tools");
  });

  it("keeps the dialog and shows the error when the clone fails", async () => {
    tauri.cloneGitRepo.mockRejectedValue({ kind: "git", message: "The library already has a folder named Skills" });
    await openPreview();
    await click(buttonWith("install.gitPreview.modeClone"));
    await click(buttonWith("install.gitPreview.cloneConfirm"));

    expect(toast.error).toHaveBeenCalledWith("The library already has a folder named Skills", { id: "toast" });
    expect(toast.success).not.toHaveBeenCalled();
    expect(tauri.cancelGitPreview).not.toHaveBeenCalled();
    expect(folderInput()!.value).toBe("Skills");
  });

  it("cancels a clone that is running", async () => {
    let fail: (error: unknown) => void = () => {};
    tauri.cloneGitRepo.mockReturnValue(new Promise((_, reject) => (fail = reject)));
    await openPreview();
    await click(buttonWith("install.gitPreview.modeClone"));
    await click(buttonWith("install.gitPreview.cloneConfirm"));

    await click(buttonWith("common.cancel"));
    expect(tauri.cancelInstall).toHaveBeenCalledWith(URL);
    expect(tauri.cancelGitPreview).not.toHaveBeenCalled();

    await act(async () => fail({ kind: "cancelled", message: "Installation cancelled" }));
    expect(toast.info).toHaveBeenCalledWith("install.toast.cancelled", { id: "toast" });
    expect(folderInput()!.value).toBe("Skills");
  });

  it("copies the selected skills when copy is chosen, as before", async () => {
    await openPreview();

    expect(container.querySelectorAll('input[type="checkbox"]')).toHaveLength(2);
    await click(buttonWith("install.gitPreview.confirm"));

    expect(tauri.confirmGitInstall).toHaveBeenCalledWith(URL, "/tmp/preview", [
      { rel_path: "skills/review", name: "review" },
      { rel_path: "skills/plan", name: "plan" },
    ]);
    expect(tauri.cloneGitRepo).not.toHaveBeenCalled();
  });

  it("starts each preview on copy", async () => {
    await openPreview();
    await click(buttonWith("install.gitPreview.modeClone"));
    await click(buttonWith("common.cancel"));
    expect(tauri.cancelGitPreview).toHaveBeenCalledWith("/tmp/preview");

    await click(buttonWith("install.installClone"));

    expect(folderInput()).toBeNull();
    expect(container.querySelectorAll('input[type="checkbox"]')).toHaveLength(2);
  });

  it("offers no clone for a source that is not a repo", async () => {
    tauri.previewGitInstall.mockResolvedValue(preview({ clone_folder: null }));
    await openPreview("https://skills.sh/site/example.com/review");

    expect(hasButton("install.gitPreview.confirm")).toBe(true);
    expect(hasButton("install.gitPreview.modeClone")).toBe(false);
  });

  it("says the clone holds more when the URL points into part of the repo", async () => {
    tauri.previewGitInstall.mockResolvedValue(preview({ scoped: true }));
    await openPreview(`${URL}/tree/main/skills/review`);
    await click(buttonWith("install.gitPreview.modeClone"));

    expect(container.textContent).toContain("install.gitPreview.cloneListScoped");
  });

  it("warns about the copies already installed from the same repo", async () => {
    app.managedSkills = [
      copied("review"),
      copied("elsewhere", { source_ref: "https://github.com/someone/else", source_ref_resolved: "https://github.com/someone/else.git" }),
      copied("from-clone", { source_type: "repo" }),
    ];
    await openPreview(`${URL}/tree/main/skills`);
    await click(buttonWith("install.gitPreview.modeClone"));

    expect(container.textContent).toContain('install.gitPreview.cloneDuplicates{"names":"review"}');
  });

  it("says nothing about copies when none came from the repo", async () => {
    app.managedSkills = [copied("other", { source_ref: "https://github.com/someone/else", source_ref_resolved: "https://github.com/someone/else.git" })];
    await openPreview();
    await click(buttonWith("install.gitPreview.modeClone"));

    expect(container.textContent).not.toContain("install.gitPreview.cloneDuplicates");
  });
});

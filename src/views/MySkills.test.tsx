// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MySkills } from "./MySkills";
import type { LibraryRepoStatus, ManagedSkill, RepoSourceUpdates, TrackedSkill } from "../lib/tauri";

const view = vi.hoisted(() => ({ mode: "grid", grouped: false }));
const app = vi.hoisted(() => ({
  managedSkills: [] as ManagedSkill[],
  repoStatuses: [] as Partial<LibraryRepoStatus>[],
  sourceUpdates: [] as RepoSourceUpdates[],
  viewedPreset: null as { id: string; name: string } | null,
}));

// Any call the page makes on load resolves to nothing. The calls a test looks
// at are kept here.
const tauri = vi.hoisted(() => ({
  deleteManagedSkills: vi.fn(),
  addSkillToPreset: vi.fn(),
  removeSkillFromPreset: vi.fn(),
  getPresetSkillOrder: vi.fn(),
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
vi.mock("../hooks/useSkillViewMode", () => ({
  useSkillViewMode: () => [view.mode, vi.fn(), view.grouped, vi.fn()],
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("react-i18next", () => {
  const t = (key: string) => key;
  return { useTranslation: () => ({ t, i18n: { language: "en" } }) };
});
vi.mock("sonner", () => ({ toast: { success: vi.fn(), error: vi.fn(), info: vi.fn(), dismiss: vi.fn() } }));
vi.mock("../context/AppContext", () => ({
  useApp: () =>
    new Proxy(app as Record<string, unknown>, {
      get: (target, key) => {
        if (key in target) return target[key as string];
        if (["presets", "tools", "projects"].includes(String(key))) return [];
        if (["activePreset", "detailSkillId"].includes(String(key))) return null;
        return vi.fn().mockResolvedValue(undefined);
      },
    }),
}));

const skill = (id: string): ManagedSkill =>
  ({
    id,
    name: id,
    description: null,
    source_type: "repo",
    source_ref: null,
    source_subpath: id,
    source_branch: "main",
    central_path: `/lib/skills/ios/${id}`,
    status: "ok",
    update_status: "local_only",
    targets: [],
    tags: [],
    preset_ids: [],
    enabled_tools: [],
    created_at: 0,
    updated_at: 0,
  }) as unknown as ManagedSkill;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  for (const mock of Object.values(tauri)) mock.mockReset().mockResolvedValue(undefined);
  tauri.getPresetSkillOrder.mockResolvedValue([]);
  view.grouped = false;
  app.viewedPreset = null;
  app.managedSkills = [skill("edited"), skill("clean")];
  app.repoStatuses = [{ rel_path: "ios", changed_skill_ids: ["edited"] }];
  app.sourceUpdates = [];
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
      <MemoryRouter initialEntries={["/my-skills"]}>
        <Routes>
          <Route path="/my-skills" element={<MySkills />} />
          <Route path="/git-repos" element={<p>git repos page</p>} />
        </Routes>
      </MemoryRouter>
    )
  );
}

const markers = () =>
  [...container.querySelectorAll("button")].filter((b) => b.textContent === "mySkills.repo.uncommitted");

describe("MySkills", () => {
  it.each(["grid", "list"])("marks the skills with changes not committed, in the %s view, and opens Git Repos", async (mode) => {
    view.mode = mode;
    await render();
    expect(container.textContent).toContain("edited");
    expect(markers()).toHaveLength(1);
    // The nearest element around the marker that names a skill is its card.
    let card: HTMLElement | null = markers()[0];
    while (card && !/edited|clean/.test(card.textContent ?? "")) card = card.parentElement;
    expect(card?.textContent).toContain("edited");
    expect(card?.textContent).not.toContain("clean");
    await act(async () => markers()[0].click());
    expect(container.textContent).toContain("git repos page");
  });

  it.each(["grid", "list"])("marks the moved skills the author updated since last seen, in the %s view", async (mode) => {
    view.mode = mode;
    app.managedSkills = [skill("updated"), skill("seen"), skill("unfollowed"), skill("same")];
    app.repoStatuses = [];
    const tracked = (id: string, over: Partial<TrackedSkill>): TrackedSkill => ({
      path: `ios/${id}`,
      key: `mine/ios/${id}`,
      skill_id: id,
      author_path: `skills/${id}`,
      change: { kind: "changed", files: 1 },
      fingerprint: `changed:${id}`,
      seen: false,
      tracked: true,
      ...over,
    });
    app.sourceUpdates = [
      {
        repo: "mine",
        error: null,
        authors: [
          {
            url: "https://github.com/someone/ios-skills.git",
            branch: "main",
            latest: "abc",
            fetched_at: 1,
            fetch_error: null,
            skills: [
              tracked("updated", {}),
              tracked("seen", { seen: true }),
              tracked("unfollowed", { tracked: false }),
              tracked("same", { change: { kind: "unchanged" }, fingerprint: null }),
            ],
            new_skills: [],
          },
        ],
      },
    ];
    await render();
    const pills = () =>
      [...container.querySelectorAll("button")].filter((b) => b.textContent === "mySkills.repo.authorUpdate");
    expect(pills()).toHaveLength(1);
    let card: HTMLElement | null = pills()[0];
    while (card && !/updated|seen|unfollowed|same/.test(card.textContent?.replace("mySkills.repo.authorUpdate", "") ?? ""))
      card = card.parentElement;
    expect(card?.textContent).toContain("updated");
    expect(card?.textContent).not.toContain("unfollowed");
    await act(async () => pills()[0].click());
    expect(container.textContent).toContain("git repos page");
  });

  it("marks a trial copy as moved instead of as a same-name clash, and offers no second move", async () => {
    view.mode = "grid";
    const trial = { ...skill("loop"), central_path: "/lib/skills/demo/loop", moved_to: "me/mine/ios/loop" };
    const copy = { ...skill("loop"), id: "copy", central_path: "/lib/skills/me/mine/ios/loop" };
    app.managedSkills = [trial, copy];
    app.repoStatuses = [];
    await render();
    expect(container.textContent).toContain("mySkills.moveToRepo.movedBadge");
    expect(container.textContent).not.toContain("mySkills.repo.sameName");

    // The moved copy has nothing left to offer: no second move, and a Git
    // repo skill is deleted in its clone.
    const menus = [...container.querySelectorAll<HTMLButtonElement>("button[aria-label='mySkills.moreActions']")];
    expect(menus).toHaveLength(1);
    let card: HTMLElement | null = menus[0];
    while (card && !card.classList.contains("app-panel")) card = card.parentElement;
    expect(card?.textContent).not.toContain("mySkills.moveToRepo.movedBadge");
    await act(async () => menus[0].click());
    expect([...document.body.querySelectorAll("button")].map((b) => b.textContent)).toContain(
      "mySkills.moveToRepo.action"
    );
  });

  it("still marks two skills of one name that were not moved", async () => {
    view.mode = "grid";
    app.managedSkills = [
      { ...skill("loop"), central_path: "/lib/skills/demo/loop" },
      { ...skill("loop"), id: "copy", central_path: "/lib/skills/me/mine/ios/loop" },
    ];
    app.repoStatuses = [];
    await render();
    expect(container.textContent).toContain("mySkills.repo.sameName");
  });

  it("offers no delete for a Git repo skill in its clone, only clearing one whose clone is gone", async () => {
    view.mode = "grid";
    app.managedSkills = [
      skill("kept"),
      { ...skill("gone"), status: "repo_missing" },
      { ...skill("own"), source_type: "local", central_path: "/lib/skills/own" },
    ];
    app.repoStatuses = [];
    await render();
    const menu = (name: string) =>
      [...container.querySelectorAll<HTMLElement>(".app-panel")]
        .find((el) => el.textContent?.includes(name))!
        .querySelector<HTMLButtonElement>("button[aria-label='mySkills.moreActions']")!;
    const items = async (name: string) => {
      await act(async () => menu(name).click());
      const found = [...document.body.querySelectorAll("button")].map((b) => b.textContent);
      await act(async () => menu(name).click());
      return found;
    };
    const kept = await items("kept");
    expect(kept).not.toContain("common.delete");
    expect(kept).not.toContain("mySkills.repo.removeRecord");
    expect(await items("gone")).toContain("mySkills.repo.removeRecord");
    expect(await items("own")).toContain("common.delete");
  });

  it("leaves Git repo skills in their clone out of a batch delete, and says so", async () => {
    view.mode = "grid";
    app.managedSkills = [
      skill("kept"),
      { ...skill("own"), source_type: "local", central_path: "/lib/skills/own" },
    ];
    app.repoStatuses = [];
    await render();
    const selectMode = [...container.querySelectorAll("button")].find((b) => b.textContent === "mySkills.selectMode")!;
    await act(async () => selectMode.click());
    const card = (name: string) =>
      [...container.querySelectorAll<HTMLElement>(".app-panel")].find((el) => el.textContent?.includes(name))!;
    // The selection toolbar's "more" menu, next to the selected count.
    const more = () =>
      [...container.querySelectorAll("span")]
        .find((el) => el.textContent === "mySkills.selectedCount")
        ?.parentElement?.querySelector<HTMLButtonElement>("button[aria-label='mySkills.moreActions']") ?? null;
    const button = (text: string) =>
      [...document.body.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === text);

    // Only a skill to leave out: nothing to delete.
    await act(async () => card("kept").click());
    const menuItems = async () => {
      const toggle = more();
      if (!toggle) return [];
      await act(async () => toggle.click());
      const found = [...document.body.querySelectorAll("button")].map((b) => b.textContent);
      await act(async () => toggle.click());
      return found;
    };
    expect(await menuItems()).not.toContain("mySkills.deleteSelected");

    await act(async () => card("own").click());
    await act(async () => more()!.click());
    await act(async () => button("mySkills.deleteSelected")!.click());
    const message = [...document.body.querySelectorAll("p")].find((p) =>
      p.textContent?.includes("mySkills.repo.batchSkip")
    );
    expect(message).toBeDefined();

    tauri.deleteManagedSkills.mockResolvedValue({ deleted: 1, failed: [], errors: [] });
    const confirm = [...message!.parentElement!.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent === "common.delete"
    )!;
    await act(async () => confirm.click());
    expect(tauri.deleteManagedSkills).toHaveBeenCalledWith(["own"]);
  });

  it.each(["grid", "list"])("lists a repo's folders under it when grouped by source, in the %s view", async (mode) => {
    view.mode = mode;
    view.grouped = true;
    const inSkillevol = (id: string): ManagedSkill => ({
      ...skill(id),
      central_path: `/lib/skills/general/skillevol/${id}`,
      source_subpath: `skillevol/${id}`,
      repo_folder: "skillevol",
    });
    app.managedSkills = [inSkillevol("cli"), inSkillevol("evals")];
    app.repoStatuses = [];
    await render();
    const headers = () =>
      [...container.querySelectorAll<HTMLElement>("[data-testid='source-header']")].map((el) => ({
        text: el.textContent,
        indent: el.style.paddingLeft,
      }));
    expect(headers()).toEqual([{ text: "general2", indent: "" }]);

    const general = container.querySelector<HTMLButtonElement>("[data-testid='source-header'] button")!;
    await act(async () => general.click());
    expect(headers()).toEqual([
      { text: "general2", indent: "" },
      { text: "skillevol2", indent: "16px" },
    ]);
    expect(container.textContent).toContain("cli");
    expect(container.textContent).toContain("evals");
  });

  describe("the switch on a source header", () => {
    const inSkillevol = (id: string, on: boolean): ManagedSkill => ({
      ...skill(id),
      central_path: `/lib/skills/general/skillevol/${id}`,
      source_subpath: `skillevol/${id}`,
      repo_folder: "skillevol",
      preset_ids: on ? ["p1"] : [],
    });
    const switches = () =>
      [...container.querySelectorAll<HTMLButtonElement>("[data-testid='source-header'] [role='switch']")];

    beforeEach(() => {
      view.mode = "list";
      view.grouped = true;
      app.repoStatuses = [];
      app.viewedPreset = { id: "p1", name: "Work" };
    });

    it("shows a mix as half on, and turns on only the ones still off", async () => {
      app.managedSkills = [inSkillevol("cli", true), inSkillevol("evals", false)];
      await render();
      expect(switches().map((s) => s.getAttribute("aria-checked"))).toEqual(["mixed"]);
      await act(async () => switches()[0].click());
      expect(tauri.addSkillToPreset.mock.calls).toEqual([["evals", "p1"]]);
      expect(tauri.removeSkillFromPreset).not.toHaveBeenCalled();
    });

    it("turns every one off when all are on, from a folder header too", async () => {
      app.managedSkills = [inSkillevol("cli", true), inSkillevol("evals", true)];
      await render();
      const general = container.querySelector<HTMLButtonElement>("[data-testid='source-header'] button")!;
      await act(async () => general.click());
      expect(switches().map((s) => s.getAttribute("aria-checked"))).toEqual(["true", "true"]);
      await act(async () => switches()[1].click());
      expect(tauri.removeSkillFromPreset.mock.calls).toEqual([["cli", "p1"], ["evals", "p1"]]);
      expect(tauri.addSkillToPreset).not.toHaveBeenCalled();
    });

    it("on a folder header, covers only that folder's skills", async () => {
      const inTools = { ...inSkillevol("lint", false), central_path: "/lib/skills/general/tools/lint", source_subpath: "tools/lint", repo_folder: "tools" };
      app.managedSkills = [inSkillevol("cli", false), inSkillevol("evals", false), inTools];
      await render();
      const general = container.querySelector<HTMLButtonElement>("[data-testid='source-header'] button")!;
      await act(async () => general.click());
      const headers = [...container.querySelectorAll<HTMLElement>("[data-testid='source-header']")];
      const skillevol = headers.find((el) => el.textContent?.startsWith("skillevol"))!;
      await act(async () => skillevol.querySelector<HTMLButtonElement>("[role='switch']")!.click());
      expect(tauri.addSkillToPreset.mock.calls).toEqual([["cli", "p1"], ["evals", "p1"]]);
    });

    it("leaves the multi-select toolbar turning the selection off when all of it is on", async () => {
      view.grouped = false;
      app.managedSkills = [inSkillevol("cli", true), inSkillevol("evals", true)];
      await render();
      const button = (text: string) =>
        [...container.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === text);
      await act(async () => button("mySkills.selectMode")!.click());
      await act(async () => button("mySkills.selectAll")!.click());
      await act(async () => button("mySkills.batchDisable")!.click());
      expect(tauri.removeSkillFromPreset.mock.calls).toEqual([["cli", "p1"], ["evals", "p1"]]);
      expect(tauri.addSkillToPreset).not.toHaveBeenCalled();
    });

    it("is off when none are on, and absent without a preset", async () => {
      app.managedSkills = [inSkillevol("cli", false), inSkillevol("evals", false)];
      await render();
      expect(switches().map((s) => s.getAttribute("aria-checked"))).toEqual(["false"]);
      await act(async () => root.unmount());
      root = createRoot(container);
      app.viewedPreset = null;
      await render();
      expect(switches()).toHaveLength(0);
    });
  });

  it("offers moving the selected Git repo skills that were not moved yet", async () => {
    view.mode = "grid";
    app.managedSkills = [
      { ...skill("trial"), moved_to: "me/mine/ios/trial" },
      { ...skill("other") },
    ];
    app.repoStatuses = [];
    await render();
    const selectMode = [...container.querySelectorAll("button")].find((b) => b.textContent === "mySkills.selectMode")!;
    await act(async () => selectMode.click());
    const card = (name: string) =>
      [...container.querySelectorAll<HTMLElement>(".app-panel")].find((el) => el.textContent?.includes(name))!;
    const moveAction = () =>
      [...container.querySelectorAll("button")].some((b) => b.textContent === "mySkills.moveToRepo.batchAction");
    await act(async () => card("trial").click());
    expect(container.textContent).toContain("mySkills.selectedCount");
    expect(moveAction()).toBe(false);
    await act(async () => card("other").click());
    expect(moveAction()).toBe(true);
  });
});

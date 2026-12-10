// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { MemoryRouter, Route, Routes } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MySkills } from "./MySkills";
import type { LibraryRepoStatus, ManagedSkill, RepoSourceUpdates, TrackedSkill } from "../lib/tauri";

const view = vi.hoisted(() => ({ mode: "grid" }));
const app = vi.hoisted(() => ({
  managedSkills: [] as ManagedSkill[],
  repoStatuses: [] as Partial<LibraryRepoStatus>[],
  sourceUpdates: [] as RepoSourceUpdates[],
}));

// Any call the page makes on load resolves to nothing.
vi.mock("../lib/tauri", () =>
  new Proxy({}, { get: (_, key) => (key === "then" ? undefined : vi.fn().mockResolvedValue(null)) })
);
vi.mock("../hooks/useSkillViewMode", () => ({
  useSkillViewMode: () => [view.mode, vi.fn(), false, vi.fn()],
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
        if (["viewedPreset", "activePreset", "detailSkillId"].includes(String(key))) return null;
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

    const menus = [...container.querySelectorAll<HTMLButtonElement>("button[aria-label='mySkills.moreActions']")];
    expect(menus).toHaveLength(2);
    const items = async (menu: HTMLButtonElement) => {
      await act(async () => menu.click());
      const found = [...document.body.querySelectorAll("button")].map((b) => b.textContent);
      await act(async () => menu.click());
      return found;
    };
    expect(await items(menus[0])).not.toContain("mySkills.moveToRepo.action");
    expect(await items(menus[1])).toContain("mySkills.moveToRepo.action");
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

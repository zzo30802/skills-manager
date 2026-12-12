// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ManagedSkill } from "../lib/tauri";
import { AppProvider, useApp } from "./AppContext";

const api = vi.hoisted(() => ({
  getPresets: vi.fn(),
  getActivePreset: vi.fn(),
  getToolStatus: vi.fn(),
  getProjects: vi.fn(),
  getManagedSkills: vi.fn(),
  getSettings: vi.fn(),
  setSettings: vi.fn(),
  logStartupEvent: vi.fn(),
  checkAppUpdate: vi.fn(),
  checkAllSkillUpdates: vi.fn(),
  batchUpdateSkills: vi.fn(),
  applyPresetToDefault: vi.fn(),
  listLibraryRepoStatus: vi.fn(),
  listSourceUpdates: vi.fn(),
  fetchLibraryRepos: vi.fn(),
  rescanLibraryRepos: vi.fn(),
}));
const events = vi.hoisted(() => new Map<string, () => void>());

vi.mock("../lib/tauri", () => api);
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn((name: string, handler: () => void) => {
    events.set(name, handler);
    return Promise.resolve(() => {});
  }),
}));
vi.mock("../i18n", () => ({ default: { t: (key: string) => key, language: "en", changeLanguage: vi.fn() } }));
vi.mock("../lib/textScale", () => ({ applyTextSize: vi.fn() }));
vi.mock("sonner", () => ({ toast: { info: vi.fn(), success: vi.fn(), error: vi.fn(), dismiss: vi.fn() } }));

const skill = (id: string, status: string) => ({ id, name: id, status, update_status: "local_only" }) as ManagedSkill;

function Shown() {
  const { managedSkills } = useApp();
  return <div data-testid="shown">{managedSkills.map((s) => s.id).join(",")}</div>;
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  api.getPresets.mockResolvedValue([]);
  api.getActivePreset.mockResolvedValue(null);
  api.getToolStatus.mockResolvedValue([]);
  api.getProjects.mockResolvedValue([]);
  api.getSettings.mockResolvedValue(null);
  api.setSettings.mockResolvedValue(undefined);
  api.logStartupEvent.mockResolvedValue(undefined);
  api.checkAppUpdate.mockReturnValue(new Promise(() => {}));
  api.checkAllSkillUpdates.mockReturnValue(new Promise(() => {}));
  api.listLibraryRepoStatus.mockResolvedValue([]);
  api.listSourceUpdates.mockResolvedValue([]);
  api.fetchLibraryRepos.mockResolvedValue({ tried: false, updated: [] });
  api.rescanLibraryRepos.mockResolvedValue({});
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("AppProvider", () => {
  it("hides the Git project skills off the checked-out branch and keeps one whose clone is gone", async () => {
    api.getManagedSkills.mockResolvedValue([skill("ok", "ok"), skill("off", "missing"), skill("gone", "repo_missing")]);
    await act(async () =>
      root.render(
        <AppProvider>
          <Shown />
        </AppProvider>
      )
    );
    expect(container.querySelector("[data-testid=shown]")?.textContent).toBe("ok,gone");
  });

  it("reloads the skills when the scan on window focus changed some", async () => {
    api.getManagedSkills.mockResolvedValue([]);
    await act(async () =>
      root.render(
        <AppProvider>
          <Shown />
        </AppProvider>
      )
    );
    api.rescanLibraryRepos.mockResolvedValue({
      repos: 1, added: 1, converted: 0, updated: 0, missing: 0, repo_missing: 0, restored: 0, cleared: 0,
    });
    api.getManagedSkills.mockResolvedValue([skill("new", "ok")]);
    await act(async () => events.get("tauri://focus")!());
    expect(container.querySelector("[data-testid=shown]")?.textContent).toBe("new");
  });

  it("re-reads the clones' status after a file change, without fetching", async () => {
    api.getManagedSkills.mockResolvedValue([]);
    await act(async () =>
      root.render(
        <AppProvider>
          <Shown />
        </AppProvider>
      )
    );
    api.listLibraryRepoStatus.mockClear();
    api.fetchLibraryRepos.mockClear();
    vi.useFakeTimers();
    await act(async () => {
      events.get("app-files-changed")!();
      await vi.advanceTimersByTimeAsync(600);
    });
    vi.useRealTimers();
    expect(api.rescanLibraryRepos).toHaveBeenCalledTimes(1);
    expect(api.listLibraryRepoStatus).toHaveBeenCalledTimes(1);
    expect(api.fetchLibraryRepos).not.toHaveBeenCalled();
  });
});

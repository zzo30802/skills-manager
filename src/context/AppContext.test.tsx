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
}));

vi.mock("../lib/tauri", () => api);
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));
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
});

// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { MoveToRepoDialog } from "./MoveToRepoDialog";
import type { MoveFolderCheck, MoveToRepoPreview } from "../lib/tauri";

const api = vi.hoisted(() => ({
  previewMoveToRepo: vi.fn(),
  checkMoveFolder: vi.fn(),
  moveSkillsToRepo: vi.fn(),
}));
const toast = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn() }));

vi.mock("react-i18next", () => {
  const t = (key: string, values?: Record<string, unknown>) => (values ? `${key}${JSON.stringify(values)}` : key);
  return { useTranslation: () => ({ t }) };
});
vi.mock("sonner", () => ({ toast }));
vi.mock("../lib/tauri", () => api);

const preview = (over: Partial<MoveToRepoPreview> = {}): MoveToRepoPreview => ({
  skills: [
    { id: "loop", name: "skillevol-loop", repo: "skillevol-demo", refusal: null },
    { id: "define", name: "skillevol-define", repo: "skillevol-demo", refusal: null },
    {
      id: "old",
      name: "skillevol-old",
      repo: "skillevol-demo",
      refusal: { code: "already_moved", to: "my-skills/ios/skillevol-old" },
    },
  ],
  targets: [
    { repo: "my-skills", folders: ["android", ""] },
    { repo: "empty", folders: [] },
  ],
  ...over,
});
const fine: MoveFolderCheck = { problem: null, taken: [] };

let container: HTMLDivElement;
let root: Root;
const onClose = vi.fn();
const onMoved = vi.fn();
const IDS = ["loop", "define", "old"];

async function render(ids = IDS) {
  await act(async () => root.render(<MoveToRepoDialog skillIds={ids} onClose={onClose} onMoved={onMoved} />));
}

const moveButton = () => {
  const found = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("moveToRepo.move"));
  if (!found) throw new Error(`no move button in: ${container.textContent}`);
  return found;
};
const selects = () => [...container.querySelectorAll("select")];
const text = (id: string) => container.querySelector(`[data-testid=${id}]`)?.textContent ?? null;

async function choose(select: HTMLSelectElement, value: string) {
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")!.set!;
    setter.call(select, value);
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
}

async function type(value: string) {
  const input = container.querySelector("input")!;
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    setter.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  api.previewMoveToRepo.mockResolvedValue(preview());
  api.checkMoveFolder.mockResolvedValue(fine);
  api.moveSkillsToRepo.mockResolvedValue({ moved: [{ id: "loop", name: "skillevol-loop", to: "x" }] });
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

describe("MoveToRepoDialog", () => {
  it("lists why a skill cannot move and moves only the others", async () => {
    await render();
    expect(text("move-skills")).toContain("moveToRepo.refusal.already_moved");
    expect(text("move-skills")).toContain("my-skills/ios/skillevol-old");
    expect(api.checkMoveFolder).toHaveBeenLastCalledWith(["loop", "define"], "my-skills", "android");
    expect(text("move-destination")).toBe("my-skills/android/");
    expect(moveButton().textContent).toContain('"count":2');
    expect(moveButton().disabled).toBe(false);

    await act(async () => moveButton().click());
    expect(api.moveSkillsToRepo).toHaveBeenCalledWith(["loop", "define"], "my-skills", "android");
    expect(onMoved).toHaveBeenCalled();
    expect(toast.success).toHaveBeenCalled();
  });

  it("names the one skill in the destination and offers the repo root", async () => {
    api.previewMoveToRepo.mockResolvedValue(preview({ skills: preview().skills.slice(0, 1) }));
    await render(["loop"]);
    await choose(selects()[1], "");
    expect(text("move-destination")).toBe("my-skills/skillevol-loop");
    expect(api.checkMoveFolder).toHaveBeenLastCalledWith(["loop"], "my-skills", "");
  });

  it("checks a typed new folder and shows its problem", async () => {
    await render();
    await choose(selects()[1], "\0new");
    expect(moveButton().disabled).toBe(true);
    const calls = api.checkMoveFolder.mock.calls.length;
    await type("  ");
    expect(api.checkMoveFolder.mock.calls.length).toBe(calls);

    api.checkMoveFolder.mockResolvedValue({
      problem: { code: "outside_standard", dirs: ["skills", ".agents/skills"] },
      taken: [],
    });
    await type("ios");
    expect(api.checkMoveFolder).toHaveBeenLastCalledWith(["loop", "define"], "my-skills", "ios");
    expect(text("move-folder-problem")).toContain("moveToRepo.problem.outside_standard");
    expect(text("move-folder-problem")).toContain("skills/, .agents/skills/");
    expect(moveButton().disabled).toBe(true);

    api.checkMoveFolder.mockResolvedValue(fine);
    await type("skills/ios ");
    expect(api.checkMoveFolder).toHaveBeenLastCalledWith(["loop", "define"], "my-skills", "skills/ios");
    expect(text("move-folder-problem")).toBeNull();
    expect(moveButton().disabled).toBe(false);
  });

  it("will not move into a folder that already holds one of the names", async () => {
    api.checkMoveFolder.mockResolvedValue({ problem: null, taken: ["skillevol-loop"] });
    await render();
    expect(text("move-folder-taken")).toContain("skillevol-loop");
    expect(moveButton().disabled).toBe(true);
  });

  it("asks for a new folder in a repo with no skill folder", async () => {
    await render();
    await choose(selects()[0], "empty");
    expect(container.querySelector("input")).not.toBeNull();
    expect(moveButton().disabled).toBe(true);
  });

  it("ignores a folder check that answers after the folder changed", async () => {
    let answerOld: (check: MoveFolderCheck) => void = () => {};
    api.checkMoveFolder.mockImplementationOnce(
      () => new Promise<MoveFolderCheck>((resolve) => { answerOld = resolve; })
    );
    await render();
    await choose(selects()[1], "");
    await act(async () => answerOld({ problem: { code: "invalid" }, taken: [] }));
    expect(text("move-folder-problem")).toBeNull();
    expect(moveButton().disabled).toBe(false);
  });

  it("disables moving when no skill can move or there is nowhere to go", async () => {
    api.previewMoveToRepo.mockResolvedValue(preview({ targets: [] }));
    await render();
    expect(container.textContent).toContain("moveToRepo.noTargets");
    expect(moveButton().disabled).toBe(true);

    api.previewMoveToRepo.mockResolvedValue(preview({ skills: preview().skills.slice(2) }));
    await render(["old"]);
    expect(selects()).toHaveLength(0);
    expect(moveButton().disabled).toBe(true);
  });

  it("keeps the dialog open and says why when the move fails", async () => {
    api.moveSkillsToRepo.mockRejectedValue("disk full");
    await render();
    await act(async () => moveButton().click());
    expect(toast.error).toHaveBeenCalledWith("disk full");
    expect(onMoved).not.toHaveBeenCalled();
    expect(moveButton().disabled).toBe(false);
  });
});

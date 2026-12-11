// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { SyncDialog } from "./SyncDialog";
import type { CommitList, PullPreview, PushPreview } from "../lib/tauri";

const api = vi.hoisted(() => ({
  previewRepoPush: vi.fn(),
  pushRepo: vi.fn(),
  previewRepoPull: vi.fn(),
  pullRepo: vi.fn(),
}));
const toast = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn() }));

vi.mock("react-i18next", () => {
  const t = (key: string, values?: Record<string, unknown>) => (values ? `${key}${JSON.stringify(values)}` : key);
  return { useTranslation: () => ({ t }) };
});
vi.mock("sonner", () => ({ toast }));
vi.mock("../lib/tauri", () => api);

const commits = (subjects: string[], total = subjects.length): CommitList => ({
  commits: subjects.map((subject, i) => ({
    sha: `${i}`.repeat(40),
    subject,
    author: "Me",
    time: 0,
  })),
  total,
});

const pushPreview = (over: Partial<PushPreview> = {}): PushPreview => ({
  remote: "origin",
  url: "https://github.com/zzo30802/my-skills.git",
  branch: "main",
  new_branch: false,
  head: "h".repeat(40),
  commits: commits(["tweak loop", "add notes"]),
  block: null,
  ...over,
});

const pullPreview = (over: Partial<PullPreview> = {}): PullPreview => ({
  upstream: "origin/main",
  target: "t".repeat(40),
  head: "h".repeat(40),
  commits: commits(["author v2"]),
  skills: [
    { name: "swift-review", path: "ios/swift-review", kind: "changed" },
    { name: "fresh", path: "fresh", kind: "added" },
  ],
  other_files: 2,
  block: null,
  ...over,
});

let container: HTMLDivElement;
let root: Root;
const onClose = vi.fn();
const onDone = vi.fn();

async function render(mode: "push" | "pull") {
  await act(async () =>
    root.render(<SyncDialog repo="my-skills" mode={mode} onClose={onClose} onDone={onDone} />)
  );
}

const runButton = (mode: "push" | "pull") => {
  const found = [...container.querySelectorAll("button")].find((b) => b.textContent?.startsWith(`gitRepos.${mode}.submit`));
  if (!found) throw new Error(`no ${mode} button in: ${container.textContent}`);
  return found;
};
const byTestId = (id: string) => container.querySelector(`[data-testid="${id}"]`);

async function click(el: HTMLElement) {
  await act(async () => el.click());
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("SyncDialog push", () => {
  it("shows where the commits go and pushes the commit it showed", async () => {
    api.previewRepoPush.mockResolvedValue(pushPreview());
    api.pushRepo.mockResolvedValue(pushPreview());
    await render("push");
    expect(byTestId("push-target")?.textContent).toBe(
      'gitRepos.push.to{"remote":"zzo30802/my-skills","branch":"main"}'
    );
    expect(byTestId("sync-commits")?.textContent).toContain("tweak loop");
    expect(container.textContent).not.toContain("gitRepos.push.newBranch");
    expect(runButton("push").textContent).toBe('gitRepos.push.submit{"count":2}');
    await click(runButton("push"));
    expect(api.pushRepo).toHaveBeenCalledWith("my-skills", "h".repeat(40));
    expect(toast.success).toHaveBeenCalledWith('gitRepos.push.done{"count":2,"branch":"main"}');
    expect(onDone).toHaveBeenCalled();
  });

  it("says a new branch will be made on the remote, and how many commits are not listed", async () => {
    api.previewRepoPush.mockResolvedValue(pushPreview({ new_branch: true, commits: commits(["a"], 51) }));
    await render("push");
    expect(container.textContent).toContain("gitRepos.push.newBranch");
    expect(byTestId("sync-commits")?.textContent).toContain('gitRepos.commits.more{"count":50}');
  });

  it("shows git's reason when the remote refuses, and stays open", async () => {
    api.previewRepoPush.mockResolvedValue(pushPreview());
    api.pushRepo.mockRejectedValue({ kind: "invalid_input", message: "! [rejected] main -> main (fetch first)" });
    await render("push");
    await click(runButton("push"));
    expect(byTestId("sync-error")?.textContent).toBe("! [rejected] main -> main (fetch first)");
    expect(onDone).not.toHaveBeenCalled();
    expect(runButton("push").disabled).toBe(false);
  });

  it("says why it cannot push and offers no push", async () => {
    api.previewRepoPush.mockResolvedValue(pushPreview({ block: { code: "diverged", behind: 3 } }));
    await render("push");
    expect(byTestId("sync-block")?.textContent).toBe('gitRepos.push.block.diverged{"code":"diverged","behind":3}');
    expect(byTestId("push-target")).toBeNull();
    expect(runButton("push").disabled).toBe(true);
  });
});

describe("SyncDialog pull", () => {
  it("lists the commits and the skills a pull brings, then pulls to the commit shown", async () => {
    api.previewRepoPull.mockResolvedValue(pullPreview());
    api.pullRepo.mockResolvedValue(pullPreview());
    await render("pull");
    expect(byTestId("pull-from")?.textContent).toBe('gitRepos.pull.from{"upstream":"origin/main","count":1}');
    const skills = byTestId("pull-skills")!.textContent!;
    expect(skills).toContain("gitRepos.pull.kind.changedswift-review");
    expect(skills).toContain("gitRepos.pull.kind.addedfresh");
    expect(skills).toContain('gitRepos.pull.otherFiles{"count":2}');
    expect(container.textContent).toContain("gitRepos.pull.note");
    await click(runButton("pull"));
    expect(api.pullRepo).toHaveBeenCalledWith("my-skills", "h".repeat(40), "t".repeat(40));
    expect(toast.success).toHaveBeenCalledWith('gitRepos.pull.done{"count":1}');
    expect(onDone).toHaveBeenCalled();
  });

  it("shows what it would bring but does not pull over changes not committed", async () => {
    api.previewRepoPull.mockResolvedValue(pullPreview({ block: { code: "uncommitted", count: 2 } }));
    await render("pull");
    expect(byTestId("sync-block")?.textContent).toBe('gitRepos.pull.block.uncommitted{"code":"uncommitted","count":2}');
    expect(byTestId("pull-from")).not.toBeNull();
    expect(container.textContent).not.toContain("gitRepos.pull.note");
    expect(runButton("pull").disabled).toBe(true);
  });
});

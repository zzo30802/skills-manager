// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CommitDialog } from "./CommitDialog";
import type { CommitPreview, SecretHit, SkillSourceDiffEntry, SkillSourceDiffStatus } from "../lib/tauri";

const api = vi.hoisted(() => ({
  previewRepoCommit: vi.fn(),
  commitRepoChanges: vi.fn(),
}));
const toast = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn() }));

vi.mock("react-i18next", () => {
  const t = (key: string, values?: Record<string, unknown>) => (values ? `${key}${JSON.stringify(values)}` : key);
  return { useTranslation: () => ({ t }) };
});
vi.mock("sonner", () => ({ toast }));
vi.mock("../lib/tauri", () => api);
vi.mock("./SkillSourceDiffViewer", () => ({
  SkillSourceDiffViewer: (props: { entries: SkillSourceDiffEntry[]; originalSide: string; updatedSide: string }) => (
    <div data-testid="diff" data-sides={`${props.originalSide}|${props.updatedSide}`}>
      {props.entries.map((e) => e.relative_path).join(",")}
    </div>
  ),
}));

const entry = (relative_path: string, status: SkillSourceDiffStatus = "modified"): SkillSourceDiffEntry => ({
  relative_path,
  status,
  content_kind: "text",
  original_text: "a",
  updated_text: "b",
  executable_before: false,
  executable_after: false,
});

const preview = (over: Partial<CommitPreview> = {}): CommitPreview => ({
  repo: "my-skills",
  branch: "main",
  trial: false,
  block: null,
  groups: [
    {
      skill_id: "swift",
      name: "swift-review",
      path: "ios/swift-review",
      entries: [entry("ios/swift-review/SKILL.md"), entry("ios/swift-review/notes.md", "added")],
    },
    { skill_id: null, name: null, path: null, entries: [entry(".skill-sources.json")] },
  ],
  ...over,
});

const hit = (over: Partial<SecretHit> = {}): SecretHit => ({
  id: "ios/swift-review/SKILL.md:3:github_token:abc",
  path: "ios/swift-review/SKILL.md",
  line: 3,
  kind: "github_token",
  masked: "ghp_••••••••",
  ...over,
});

let container: HTMLDivElement;
let root: Root;
const onClose = vi.fn();
const onCommitted = vi.fn();

async function render() {
  await act(async () => root.render(<CommitDialog repo="my-skills" onClose={onClose} onCommitted={onCommitted} />));
}

const buttonWith = (text: string) => {
  const found = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes(text));
  if (!found) throw new Error(`no button with "${text}" in: ${container.textContent}`);
  return found;
};
const commitButton = () => buttonWith("gitRepos.commit.submit");
const checkbox = (label: string) => container.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`)!;
const byTestId = (id: string) => container.querySelector(`[data-testid="${id}"]`);

async function click(el: HTMLElement) {
  await act(async () => el.click());
}

async function typeMessage(value: string) {
  const area = container.querySelector("textarea")!;
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    setter.call(area, value);
    area.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  api.previewRepoCommit.mockResolvedValue(preview());
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("CommitDialog", () => {
  it("lists the changes by skill, all picked, and needs a message", async () => {
    await render();
    expect(api.previewRepoCommit).toHaveBeenCalledWith("my-skills");
    expect(byTestId("commit-group:swift-review")?.textContent).toContain('gitRepos.commit.files{"count":2}');
    expect(byTestId("commit-group:other")?.textContent).toContain("gitRepos.commit.other");
    expect(checkbox("swift-review").checked).toBe(true);
    expect(commitButton().textContent).toBe('gitRepos.commit.submit{"count":3}');
    expect(commitButton().disabled).toBe(true);
    await typeMessage("   ");
    expect(commitButton().disabled).toBe(true);
    await typeMessage("tighten review");
    expect(commitButton().disabled).toBe(false);
  });

  it("commits only the picked files, a skill at a time or a file at a time", async () => {
    api.commitRepoChanges.mockResolvedValue({ result: "committed", commit: "abc1234", files: 1 });
    await render();
    await click(checkbox("swift-review"));
    expect(commitButton().textContent).toBe('gitRepos.commit.submit{"count":1}');
    // Opened, a skill's files can be picked one by one.
    await click(container.querySelector<HTMLButtonElement>('button[aria-label="swift-review"]')!);
    await click(checkbox("ios/swift-review/notes.md"));
    expect(checkbox("swift-review").checked).toBe(false);
    expect(checkbox("swift-review").indeterminate).toBe(true);
    await typeMessage("notes");
    await click(commitButton());
    expect(api.commitRepoChanges).toHaveBeenCalledWith(
      "my-skills",
      [".skill-sources.json", "ios/swift-review/notes.md"],
      "notes",
      []
    );
    expect(toast.success).toHaveBeenCalledWith('gitRepos.commit.committed{"commit":"abc1234","count":1}');
    expect(onCommitted).toHaveBeenCalled();
  });

  it("shows a skill's diff as last commit against mine", async () => {
    await render();
    const group = byTestId("commit-group:swift-review") as HTMLElement;
    await click([...group.querySelectorAll("button")].find((b) => b.textContent === "gitRepos.commit.diff")!);
    const diff = byTestId("diff") as HTMLElement;
    expect(diff.textContent).toBe("ios/swift-review/SKILL.md,ios/swift-review/notes.md");
    expect(diff.dataset.sides).toBe("gitRepos.commit.sideLastCommit|gitRepos.commit.sideMine");
  });

  it("stops at what looks like a secret until it is unpicked or let through", async () => {
    api.commitRepoChanges
      .mockResolvedValueOnce({
        result: "blocked",
        hits: [hit(), hit({ id: "big", path: ".skill-sources.json", line: 0, kind: "too_large", masked: "" })],
      })
      .mockResolvedValueOnce({ result: "committed", commit: "def5678", files: 3 });
    await render();
    await typeMessage("m");
    await click(commitButton());
    expect(onCommitted).not.toHaveBeenCalled();
    const hits = byTestId("commit-hits")!;
    expect(hits.textContent).toContain("ios/swift-review/SKILL.md");
    expect(hits.textContent).toContain('gitRepos.commit.line{"line":3}');
    expect(hits.textContent).toContain("gitRepos.commit.kind.github_token");
    expect(hits.textContent).toContain("ghp_••••••••");
    // A file not checked is let through with other words.
    expect(hits.textContent).toContain("gitRepos.commit.commitAnyway");
    expect(hits.textContent).not.toContain("gitRepos.commit.line{\"line\":0}");

    // Unpicking the file drops its hit.
    await click(checkbox("gitRepos.commit.other"));
    expect(byTestId("commit-hits")?.textContent).not.toContain(".skill-sources.json");
    await click(checkbox("gitRepos.commit.other"));

    await click(buttonWith("gitRepos.commit.notSecret"));
    expect(buttonWith("gitRepos.commit.allowed").getAttribute("aria-pressed")).toBe("true");
    await click(buttonWith("gitRepos.commit.commitAnyway"));
    await click(commitButton());
    expect(api.commitRepoChanges).toHaveBeenLastCalledWith(
      "my-skills",
      [".skill-sources.json", "ios/swift-review/SKILL.md", "ios/swift-review/notes.md"],
      "m",
      [hit().id, "big"]
    );
    expect(onCommitted).toHaveBeenCalled();
  });

  it("shows git's own words when the commit fails and stays open", async () => {
    api.commitRepoChanges.mockRejectedValue({ kind: "invalid_input", message: "Author identity unknown" });
    await render();
    await typeMessage("m");
    await click(commitButton());
    expect(byTestId("commit-error")?.textContent).toBe("Author identity unknown");
    expect(onCommitted).not.toHaveBeenCalled();
    expect(commitButton().disabled).toBe(false);
  });

  it("says why nothing can be committed and offers no commit", async () => {
    api.previewRepoCommit.mockResolvedValue(preview({ block: { code: "operation", name: "merge" }, groups: [] }));
    await render();
    expect(byTestId("commit-block")?.textContent).toBe('gitRepos.commit.block.operation{"code":"operation","name":"merge"}');
    expect(commitButton().disabled).toBe(true);
  });

  it("reminds that a trial repo's commits stay local", async () => {
    api.previewRepoCommit.mockResolvedValue(preview({ trial: true }));
    await render();
    expect(container.textContent).toContain("gitRepos.commit.trialNote");
  });
});

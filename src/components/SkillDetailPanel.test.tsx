// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import type { ManagedSkill, SkillToolToggle } from "../lib/tauri";
import * as api from "../lib/tauri";
import { SkillDetailPanel } from "./SkillDetailPanel";

vi.mock("react-i18next", () => ({
  useTranslation: () => ({
    t: (key: string, opts?: Record<string, unknown>) =>
      opts ? `${key}${JSON.stringify(opts)}` : key,
    i18n: { language: "en" },
  }),
}));
// The sheet loads SKILL.md on mount; none of that matters here.
vi.mock("../lib/tauri", () => ({
  getSkillCalls: vi.fn(() => Promise.resolve({})),
  getRepoSkillChanges: vi.fn(() =>
    Promise.resolve({ mine: { entries: [], truncated: false, error: null }, author: null })
  ),
  getSkillDocument: vi.fn(() => new Promise(() => {})),
  getSourceSkillDocument: vi.fn(() => new Promise(() => {})),
  getSkillSourceDiff: vi.fn(() => new Promise(() => {})),
  listSkillFiles: vi.fn(() => new Promise(() => {})),
  readSkillFile: vi.fn(() => new Promise(() => {})),
  revealSkillFolder: vi.fn(() => Promise.resolve()),
}));
// AgentIcon reads custom-agent icons from the app context; loading the real
// module would also start i18n, which reads settings through the tauri mock.
const appContext = vi.hoisted(() => ({ value: null as { managedSkills: ManagedSkill[] } | null }));
vi.mock("../context/AppContext", () => ({ useOptionalApp: () => appContext.value }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("./SkillSourceDiffViewer", () => ({
  SkillSourceDiffViewer: ({
    entries,
    originalSide,
    updatedSide,
  }: {
    entries: { relative_path: string }[];
    originalSide?: string;
    updatedSide?: string;
  }) => (
    <div data-testid="diff" data-sides={`${originalSide}|${updatedSide}`}>
      {entries.map((e) => e.relative_path).join(",")}
    </div>
  ),
}));
vi.mock("./SkillCompare", () => ({
  SkillCompare: ({ skillId }: { skillId: string }) => <div data-testid="compare">{skillId}</div>,
}));
vi.mock("./SkillMarkdown", () => ({
  SkillMarkdown: ({ content, onRelativeLink }: { content: string; onRelativeLink?: (path: string) => void }) => (
    <div data-testid="markdown">
      {content}
      {onRelativeLink && (
        <button type="button" data-testid="relative-link" onClick={() => onRelativeLink("../SKILL.md")} />
      )}
    </div>
  ),
}));

const skill: ManagedSkill = {
  id: "demo", name: "demo", description: null, source_type: "local", source_ref: null,
  source_ref_resolved: null, source_subpath: null, source_branch: null,
  source_revision: null, remote_revision: null, update_status: "local_only",
  last_checked_at: null, last_check_error: null, central_path: "/fixture/demo",
  enabled: true, created_at: 0, updated_at: 0, status: "ok", targets: [],
  preset_ids: ["p1"], tags: [],
};

const gitSkill: ManagedSkill = {
  ...skill,
  source_type: "git",
  source_ref: "https://github.com/example/skills",
  source_branch: "main",
  source_subpath: "skills/demo",
  source_revision: "9f2c1e7a44b0c3d5e6f708192a3b4c5d6e7f8091",
  remote_revision: "9f2c1e7a44b0c3d5e6f708192a3b4c5d6e7f8091",
  update_status: "up_to_date",
};

function toggle(tool: string, enabled: boolean, deployed: boolean): SkillToolToggle {
  return { tool, display_name: tool, installed: true, globally_enabled: true, enabled, deployed };
}

// The #384 case: intent and fact disagree in both directions.
const toggles = [
  toggle("codex", true, true),
  toggle("claude_code", true, false),
  toggle("gemini_cli", false, true),
  toggle("opencode", true, false),
];

let container: HTMLDivElement;
let root: Root;
let onToggleTool: Mock<(tool: string, enabled: boolean) => void>;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.clearAllMocks();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  onToggleTool = vi.fn<(tool: string, enabled: boolean) => void>();
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

async function render(isActivePreset: boolean, target: ManagedSkill = skill) {
  await act(async () =>
    root.render(
      <SkillDetailPanel
        skill={target}
        onClose={() => {}}
        toolToggles={toggles}
        onToggleTool={onToggleTool}
        isActivePreset={isActivePreset}
      />
    )
  );
}

function row(name: string): HTMLElement {
  const element = [...document.body.querySelectorAll<HTMLElement>("[data-state]")]
    .find((el) => el.textContent?.includes(name));
  expect(element, name).toBeDefined();
  return element!;
}

function rowSwitch(name: string): HTMLButtonElement {
  return row(name).querySelector<HTMLButtonElement>("button[role=switch]")!;
}

function tab(label: string): HTMLButtonElement {
  const button = [...document.body.querySelectorAll<HTMLButtonElement>("button[role=tab]")]
    .find((b) => b.textContent === label);
  expect(button, label).toBeDefined();
  return button!;
}

describe("SkillDetailPanel agent toggles (#384)", () => {
  it("passes the deployed fact through to the rows and the synced count", async () => {
    await render(true);
    expect(row("codex").dataset.state).toBe("deployed");
    expect(row("claude_code").dataset.state).toBe("pending");
    expect(row("gemini_cli").dataset.state).toBe("off");
    // Counts the green rows: only codex is both enabled and deployed. A count
    // from intent would read 3 (three agents are enabled), and a count from
    // deployment alone would read 2 (gemini_cli has files but is turned off).
    expect(document.body.textContent).toContain('mySkills.syncSummary{"synced":1,"total":4}');
  });

  it("deploys a pending row from its pending pill", async () => {
    await render(true);
    const pill = [...row("claude_code").querySelectorAll("button")]
      .find((b) => b.textContent === "mySkills.agentTogglePendingSync");
    expect(pill).toBeDefined();
    await act(async () => pill!.click());
    expect(onToggleTool).toHaveBeenCalledWith("claude_code", true);
  });

  it("turns a pending row off from its switch", async () => {
    await render(true);
    expect(rowSwitch("claude_code").getAttribute("aria-checked")).toBe("true");
    await act(async () => rowSwitch("claude_code").click());
    expect(onToggleTool).toHaveBeenCalledWith("claude_code", false);
  });

  it("flips intent from the switch on off and deployed rows", async () => {
    await render(true);
    await act(async () => rowSwitch("gemini_cli").click());
    await act(async () => rowSwitch("codex").click());
    expect(onToggleTool.mock.calls).toEqual([["gemini_cli", true], ["codex", false]]);
  });

  it("does not show pending on a preset that is not active", async () => {
    await render(false);
    expect(row("claude_code").dataset.state).toBe("enabled");
    expect(document.body.textContent).not.toContain("mySkills.agentTogglePendingSync");
  });
});

describe("SkillDetailPanel source loading", () => {
  it("does not reach for the source on mount, only when its tab is opened", async () => {
    await render(true, gitSkill);
    expect(api.getSkillDocument).toHaveBeenCalledTimes(1);
    expect(api.getSourceSkillDocument).not.toHaveBeenCalled();
    expect(api.getSkillSourceDiff).not.toHaveBeenCalled();
    // Only a Git project skill reads its changes from git.
    expect(api.getRepoSkillChanges).not.toHaveBeenCalled();

    await act(async () => tab("mySkills.docTabs.source").click());
    expect(api.getSourceSkillDocument).toHaveBeenCalledTimes(1);
    expect(api.getSkillSourceDiff).not.toHaveBeenCalled();

    await act(async () => tab("mySkills.docTabs.diff").click());
    expect(api.getSkillSourceDiff).toHaveBeenCalledTimes(1);

    // Coming back to a tab does not fetch again.
    await act(async () => tab("mySkills.docTabs.local").click());
    await act(async () => tab("mySkills.docTabs.source").click());
    expect(api.getSourceSkillDocument).toHaveBeenCalledTimes(1);
  });

  // A check that finds a new revision (or an update) changes the version while
  // the first request may still be out; the older response must not win.
  it.each([
    {
      name: "source",
      tab: "mySkills.docTabs.source",
      fetch: () => vi.mocked(api.getSourceSkillDocument),
      bump: { remote_revision: "1b2c3d4e5f60718293a4b5c6d7e8f9012a3b4c5d" },
      payload: (label: string) => ({
        skill_id: "demo", filename: "SKILL.md", content: label, source_label: "example/skills", revision: label,
      }),
      shown: () => document.body.querySelector("[data-testid=markdown]")?.textContent,
    },
    {
      name: "diff",
      tab: "mySkills.docTabs.diff",
      fetch: () => vi.mocked(api.getSkillSourceDiff),
      bump: { remote_revision: "1b2c3d4e5f60718293a4b5c6d7e8f9012a3b4c5d" },
      payload: (label: string) => ({
        skill_id: "demo", source_label: "example/skills", revision: label,
        entries: [{ relative_path: label }],
      }),
      shown: () => document.body.querySelector("[data-testid=diff]")?.textContent,
    },
    {
      name: "files",
      tab: "mySkills.docTabs.files",
      fetch: () => vi.mocked(api.listSkillFiles),
      bump: { updated_at: 1 },
      payload: (label: string) => [{ relative_path: label, size: 1, executable: false }],
      shown: () => document.body.querySelector(".app-panel")?.textContent?.replace(/1 B$/, ""),
    },
  ])("keeps the current $name result when an older response arrives last", async (c) => {
    const pending: Array<(value: unknown) => void> = [];
    const deferred = () => new Promise<never>((resolve) => { pending.push(resolve as (value: unknown) => void); });
    c.fetch().mockImplementationOnce(deferred).mockImplementationOnce(deferred);
    const renderSkill = (target: ManagedSkill) =>
      act(async () =>
        root.render(<SkillDetailPanel skill={target} onClose={() => {}} isActivePreset={false} />)
      );

    await renderSkill(gitSkill);
    await act(async () => tab(c.tab).click());
    await renderSkill({ ...gitSkill, ...c.bump });
    expect(c.fetch()).toHaveBeenCalledTimes(2);

    await act(async () => pending[1](c.payload("new")));
    await act(async () => pending[0](c.payload("old")));
    expect(c.shown()).toBe("new");
  });

  it("lists files only when the Files tab is opened", async () => {
    await render(true, gitSkill);
    expect(api.listSkillFiles).not.toHaveBeenCalled();
    await act(async () => tab("mySkills.docTabs.files").click());
    expect(api.listSkillFiles).toHaveBeenCalledWith("demo");
  });

  it("resolves a link in an opened file against that file's folder", async () => {
    vi.mocked(api.listSkillFiles).mockResolvedValueOnce([
      { relative_path: "SKILL.md", size: 10, executable: false },
      { relative_path: "references/a.md", size: 10, executable: false },
    ]);
    vi.mocked(api.readSkillFile)
      .mockResolvedValueOnce({ relative_path: "references/a.md", content_kind: "text", text: "a" })
      .mockResolvedValueOnce({ relative_path: "SKILL.md", content_kind: "text", text: "root" });
    await render(true, gitSkill);
    await act(async () => tab("mySkills.docTabs.files").click());
    const fileRow = [...document.body.querySelectorAll<HTMLButtonElement>(".app-panel button")]
      .find((b) => b.textContent?.includes("references/a.md"));
    await act(async () => fileRow!.click());
    expect(api.readSkillFile).toHaveBeenLastCalledWith("demo", "references/a.md");

    // `../SKILL.md` written inside references/a.md is the root SKILL.md.
    await act(async () => document.body.querySelector<HTMLButtonElement>("[data-testid=relative-link]")!.click());
    expect(api.readSkillFile).toHaveBeenLastCalledWith("demo", "SKILL.md");
    expect(document.body.textContent).not.toContain("mySkills.detail.fileNotFound");
  });
});

describe("SkillDetailPanel for a Git project skill", () => {
  const repoSkill: ManagedSkill = {
    ...skill,
    source_type: "repo",
    central_path: "/lib/skills/skills-ios/review",
    source_subpath: "review",
    source_branch: "dev",
  };

  it("names its clone and the checked-out branch", async () => {
    await render(true, repoSkill);
    expect(document.body.textContent).toContain("skills-ios · dev");
    expect(document.body.textContent).not.toContain("mySkills.repo.repoMissingHint");
  });

  it("lists the skills it calls, directly or not, by name", async () => {
    vi.mocked(api.getSkillCalls).mockResolvedValueOnce({ demo: ["run"], run: ["judge"], other: ["x"] });
    appContext.value = {
      managedSkills: [
        { ...repoSkill, id: "run", name: "skillevol-run-eval" },
        { ...repoSkill, id: "judge", name: "skillevol-eval-judge" },
      ],
    };
    try {
      await render(true, repoSkill);
      expect(document.body.querySelector("[data-testid=skill-calls]")?.textContent).toBe(
        "skillevol-eval-judge, skillevol-run-eval"
      );
    } finally {
      appContext.value = null;
    }
  });

  it("does not show the last skill's calls while reading the next one's", async () => {
    vi.mocked(api.getSkillCalls)
      .mockResolvedValueOnce({ demo: ["run"] })
      .mockReturnValueOnce(new Promise(() => {}));
    await render(true, repoSkill);
    expect(document.body.querySelector("[data-testid=skill-calls]")?.textContent).toBe("run");
    await render(true, { ...repoSkill, id: "next", name: "next" });
    expect(document.body.querySelector("[data-testid=skill-calls]")).toBeNull();
  });

  const entry = (relative_path: string) => ({
    relative_path,
    status: "modified" as const,
    content_kind: "text" as const,
    original_text: "a",
    updated_text: "b",
    executable_before: false,
    executable_after: false,
  });
  const list = (paths: string[], extra: Partial<api.RepoSkillDiffList> = {}): api.RepoSkillDiffList => ({
    entries: paths.map(entry),
    truncated: false,
    error: null,
    ...extra,
  });
  const changes = (over: Partial<api.RepoSkillChanges>): api.RepoSkillChanges => ({
    mine: list([]),
    others: false,
    author: null,
    source: null,
    ...over,
  });
  const tabLabels = () =>
    [...document.body.querySelectorAll<HTMLButtonElement>("button[role=tab]")].map((b) => b.textContent);

  it("shows the changes not committed, named as the author's original and mine", async () => {
    vi.mocked(api.getRepoSkillChanges).mockResolvedValueOnce(changes({
      mine: list(["SKILL.md", "rules/a.md"]),
      author: { ...list([]), upstream: "origin/main", fetched_at: null },
    }));
    await render(true, repoSkill);
    expect(api.getRepoSkillChanges).toHaveBeenCalledWith("demo");
    expect(tabLabels()).toContain('mySkills.docTabs.mineCount{"count":"2"}');
    // The author changed nothing: no tab for it.
    expect(tabLabels().some((label) => label?.startsWith("mySkills.docTabs.author"))).toBe(false);

    await act(async () => tab('mySkills.docTabs.mineCount{"count":"2"}').click());
    const diff = document.body.querySelector<HTMLElement>("[data-testid=diff]")!;
    expect(diff.textContent).toBe("SKILL.md,rules/a.md");
    expect(diff.dataset.sides).toBe("mySkills.repoChanges.sideOriginal|mySkills.repoChanges.sideMine");
    expect(document.body.querySelector("[data-testid=repo-changes-hint]")?.textContent).toBe(
      "mySkills.repoChanges.mineHint"
    );
  });

  it("in someone else's clone, says my changes count from the author's original, commits included", async () => {
    vi.mocked(api.getRepoSkillChanges).mockResolvedValueOnce(changes({
      mine: list(["rules/a.md"]),
      others: true,
      author: { ...list([]), upstream: "origin/main", fetched_at: null },
    }));
    await render(true, repoSkill);
    await act(async () => tab('mySkills.docTabs.mineCount{"count":"1"}').click());
    const diff = document.body.querySelector<HTMLElement>("[data-testid=diff]")!;
    expect(diff.dataset.sides).toBe("mySkills.repoChanges.sideOriginal|mySkills.repoChanges.sideMine");
    expect(document.body.querySelector("[data-testid=repo-changes-hint]")?.textContent).toBe(
      "mySkills.repoChanges.othersMineHint"
    );
  });

  it("shows what the author changed, when it was fetched, and warns off a pull over my changes", async () => {
    const fetched = new Date(2026, 11, 8, 9, 30).getTime();
    vi.mocked(api.getRepoSkillChanges).mockResolvedValueOnce(changes({
      mine: list(["SKILL.md"]),
      author: { ...list(["rules/b.md"]), upstream: "origin/main", fetched_at: fetched },
    }));
    await render(true, repoSkill);
    await act(async () => tab('mySkills.docTabs.authorCount{"count":"1"}').click());
    const diff = document.body.querySelector<HTMLElement>("[data-testid=diff]")!;
    expect(diff.textContent).toBe("rules/b.md");
    expect(diff.dataset.sides).toBe("mySkills.repoChanges.sideOriginal|mySkills.repoChanges.sideLatest");
    const hint = document.body.querySelector("[data-testid=repo-changes-hint]")?.textContent;
    expect(hint).toBe(
      `mySkills.repoChanges.authorHint${JSON.stringify({
        upstream: "origin/main",
        time: new Date(fetched).toLocaleString(),
      })}mySkills.repoChanges.authorAlsoMine`
    );
  });

  it("says a clone was never fetched and leaves out the pull warning without changes of mine", async () => {
    vi.mocked(api.getRepoSkillChanges).mockResolvedValueOnce(changes({
      mine: list([]),
      author: { ...list(["SKILL.md"]), upstream: "origin/main", fetched_at: null },
    }));
    await render(true, repoSkill);
    expect(tabLabels().some((label) => label?.startsWith("mySkills.docTabs.mine"))).toBe(false);
    await act(async () => tab('mySkills.docTabs.authorCount{"count":"1"}').click());
    expect(document.body.querySelector("[data-testid=repo-changes-hint]")?.textContent).toBe(
      `mySkills.repoChanges.authorHint${JSON.stringify({
        upstream: "origin/main",
        time: "mySkills.repoChanges.neverFetched",
      })}`
    );
  });

  it("counts a cut-off list as more and shows why changes could not be read", async () => {
    vi.mocked(api.getRepoSkillChanges).mockResolvedValueOnce(changes({
      mine: list(["a.md", "b.md"], { truncated: true }),
      author: { ...list([], { error: "bad revision HEAD...origin/main" }), upstream: "origin/main", fetched_at: null },
    }));
    await render(true, repoSkill);
    expect(tabLabels()).toContain('mySkills.docTabs.mineCount{"count":"2+"}');
    await act(async () => tab("mySkills.docTabs.author").click());
    expect(document.body.textContent).toContain("bad revision HEAD...origin/main");
    expect(document.body.querySelector("[data-testid=diff]")).toBeNull();
  });

  const moved = (over: Partial<api.RepoSkillSource> = {}): api.RepoSkillSource => ({
    url: "https://github.com/someone/ios-skills.git",
    fetched_at: new Date(2026, 11, 10, 8, 0).getTime(),
    change: { kind: "renamed", to: "skills/swift-review-2" },
    tracked: true,
    author: list(["SKILL.md", "rules/new.md"]),
    compare: list(["SKILL.md"]),
    ...over,
  });

  it("shows a moved skill's author's changes since it was moved in, and how mine differs from the latest", async () => {
    const source = moved();
    vi.mocked(api.getRepoSkillChanges).mockResolvedValueOnce(changes({
      mine: list(["SKILL.md"]),
      // My own repo's remote: not the author of a moved skill.
      author: { ...list(["other.md", "x.md", "y.md"]), upstream: "origin/main", fetched_at: null },
      source,
    }));
    await render(true, repoSkill);
    expect(tabLabels()).toEqual(
      expect.arrayContaining([
        'mySkills.docTabs.mineCount{"count":"1"}',
        'mySkills.docTabs.authorCount{"count":"2"}',
        'mySkills.docTabs.compareCount{"count":"1"}',
      ])
    );

    await act(async () => tab('mySkills.docTabs.authorCount{"count":"2"}').click());
    let diff = document.body.querySelector<HTMLElement>("[data-testid=diff]")!;
    expect(diff.textContent).toBe("SKILL.md,rules/new.md");
    expect(diff.dataset.sides).toBe("mySkills.repoChanges.sideTaken|mySkills.repoChanges.sideLatest");
    expect(document.body.querySelector("[data-testid=repo-changes-hint]")?.textContent).toBe(
      `mySkills.repoChanges.sourceHint${JSON.stringify({
        source: "someone/ios-skills",
        time: new Date(source.fetched_at!).toLocaleString(),
      })}mySkills.repoChanges.sourceRenamed${JSON.stringify({ to: "skills/swift-review-2" })}`
    );

    await act(async () => tab('mySkills.docTabs.compareCount{"count":"1"}').click());
    expect(document.body.querySelector("[data-testid=compare]")?.textContent).toBe("demo");

    await act(async () => tab('mySkills.docTabs.mineCount{"count":"1"}').click());
    diff = document.body.querySelector<HTMLElement>("[data-testid=diff]")!;
    expect(diff.dataset.sides).toBe("mySkills.repoChanges.sideLastCommit|mySkills.repoChanges.sideMine");
  });

  it("says when the version a moved skill came from is gone, and when it is no longer followed", async () => {
    vi.mocked(api.getRepoSkillChanges).mockResolvedValueOnce(changes({
      mine: list([]),
      author: null,
      source: moved({
        change: { kind: "missing_source" },
        tracked: false,
        author: list([], { error: "The commit the copy was taken from is not in the author's repository" }),
      }),
    }));
    await render(true, repoSkill);
    await act(async () => tab("mySkills.docTabs.author").click());
    expect(document.body.textContent).toContain("gitRepos.sources.missingSource");
    expect(document.body.textContent).not.toContain("not in the author's repository");
    expect(document.body.querySelector("[data-testid=repo-changes-hint]")?.textContent).toContain(
      "mySkills.repoChanges.sourceUntracked"
    );
  });

  it("shows no author tabs for a moved skill before its author's repository is downloaded", async () => {
    vi.mocked(api.getRepoSkillChanges).mockResolvedValueOnce(changes({
      mine: list([]),
      author: { ...list(["other.md"]), upstream: "origin/main", fetched_at: null },
      source: moved({ change: { kind: "not_fetched" }, fetched_at: null, author: null, compare: null }),
    }));
    await render(true, repoSkill);
    expect(tabLabels().some((label) => label?.startsWith("mySkills.docTabs.author"))).toBe(false);
    expect(tabLabels().some((label) => label?.startsWith("mySkills.docTabs.compare"))).toBe(false);
  });

  it("keeps comparing with the author when my version matches their latest again, to pick older versions", async () => {
    vi.mocked(api.getRepoSkillChanges)
      .mockResolvedValueOnce(changes({ mine: list([]), author: null, source: moved() }))
      .mockResolvedValueOnce(changes({ mine: list([]), author: null, source: moved({ compare: list([]) }) }));
    await render(true, repoSkill);
    await act(async () => tab('mySkills.docTabs.compareCount{"count":"1"}').click());
    expect(document.body.querySelector("[data-testid=compare]")).not.toBeNull();
    await render(true, { ...repoSkill, updated_at: 1 });
    expect(document.body.querySelector("[data-testid=compare]")).not.toBeNull();
    expect(tab("mySkills.docTabs.compare").getAttribute("aria-selected")).toBe("true");
  });

  it("compares a skill of a clone with its remote, or its author when the clone is tried out", async () => {
    const upstream = { ...list([]), upstream: "origin/main", fetched_at: null };
    vi.mocked(api.getRepoSkillChanges)
      .mockResolvedValueOnce(changes({ author: upstream }))
      .mockResolvedValueOnce(changes({ author: upstream, others: true }))
      .mockResolvedValueOnce(changes({ author: null }));
    await render(true, repoSkill);
    await act(async () => tab("mySkills.docTabs.compareRemote").click());
    expect(document.body.querySelector("[data-testid=compare]")?.textContent).toBe("demo");

    await render(true, { ...repoSkill, updated_at: 1 });
    expect(tab("mySkills.docTabs.compare").getAttribute("aria-selected")).toBe("true");
    expect(tabLabels()).not.toContain("mySkills.docTabs.compareRemote");

    // Tracking nothing: nothing to compare with.
    await render(true, { ...repoSkill, updated_at: 2 });
    expect(tabLabels().some((label) => label?.startsWith("mySkills.docTabs.compare"))).toBe(false);
    expect(tab("mySkills.docTabs.local").getAttribute("aria-selected")).toBe("true");
  });

  it("goes back to the document when the changes it shows are gone", async () => {
    vi.mocked(api.getRepoSkillChanges)
      .mockResolvedValueOnce(changes({ mine: list(["SKILL.md"]), author: null }))
      .mockResolvedValueOnce(changes({ mine: list([]), author: null }));
    await render(true, repoSkill);
    await act(async () => tab('mySkills.docTabs.mineCount{"count":"1"}').click());
    expect(document.body.querySelector("[data-testid=diff]")).not.toBeNull();
    // Committed: read again for the new version.
    await render(true, { ...repoSkill, updated_at: 1 });
    expect(api.getRepoSkillChanges).toHaveBeenCalledTimes(2);
    expect(document.body.querySelector("[data-testid=diff]")).toBeNull();
    expect(tabLabels().some((label) => label?.startsWith("mySkills.docTabs.mine"))).toBe(false);
    expect(tab("mySkills.docTabs.local").getAttribute("aria-selected")).toBe("true");
  });

  it("does not show the last skill's changes while reading the next one's, or after a read fails", async () => {
    vi.mocked(api.getRepoSkillChanges)
      .mockResolvedValueOnce(changes({ mine: list(["SKILL.md"]), author: null }))
      .mockReturnValueOnce(new Promise(() => {}));
    await render(true, repoSkill);
    expect(tabLabels()).toContain('mySkills.docTabs.mineCount{"count":"1"}');
    await render(true, { ...repoSkill, id: "next" });
    expect(tabLabels().some((label) => label?.startsWith("mySkills.docTabs.mine"))).toBe(false);

    vi.mocked(api.getRepoSkillChanges)
      .mockResolvedValueOnce(changes({ mine: list(["SKILL.md"]), author: null }))
      .mockRejectedValueOnce(new Error("git failed"));
    await render(true, { ...repoSkill, id: "again" });
    expect(tabLabels()).toContain('mySkills.docTabs.mineCount{"count":"1"}');
    await render(true, { ...repoSkill, id: "again", updated_at: 5 });
    expect(tabLabels().some((label) => label?.startsWith("mySkills.docTabs.mine"))).toBe(false);
  });

  it("has no change tabs when nothing changed or the changes cannot be read at all", async () => {
    await render(true, repoSkill);
    expect(tabLabels().some((label) => label?.startsWith("mySkills.docTabs.mine"))).toBe(false);

    vi.mocked(api.getRepoSkillChanges).mockRejectedValueOnce(new Error("folder gone"));
    await render(true, { ...repoSkill, id: "gone" });
    expect(tabLabels().some((label) => label?.startsWith("mySkills.docTabs.mine"))).toBe(false);
  });

  it("has no calls row when it calls nothing", async () => {
    await render(true, repoSkill);
    expect(document.body.textContent).not.toContain("mySkills.calls");
  });

  it("points a skill whose clone left the library to Settings", async () => {
    await render(true, { ...repoSkill, status: "repo_missing" });
    expect(document.body.textContent).toContain('mySkills.repo.repoMissingHint{"repo":"skills-ios"}');
    expect(document.body.textContent).not.toContain("skills-ios · dev");
  });
});

describe("SkillDetailPanel notes", () => {
  const noted: ManagedSkill = { ...skill, note: "# Use for X\nthen Y", note_updated_at: 1, note_stale: false };

  async function renderNotes(
    target: ManagedSkill,
    handlers: {
      onClose?: () => void;
      onSaveNote?: (body: string) => Promise<boolean>;
      onConfirmNote?: () => Promise<void>;
    } = {}
  ) {
    await act(async () =>
      root.render(
        <SkillDetailPanel
          skill={target}
          onClose={handlers.onClose ?? (() => {})}
          isActivePreset={false}
          onSaveNote={handlers.onSaveNote ?? (() => Promise.resolve(true))}
          onConfirmNote={handlers.onConfirmNote}
        />
      )
    );
  }

  function button(label: string): HTMLButtonElement {
    const found = [...document.body.querySelectorAll<HTMLButtonElement>("button")]
      .find((b) => b.textContent === label);
    expect(found, label).toBeDefined();
    return found!;
  }

  function editor(): HTMLTextAreaElement {
    return document.body.querySelector<HTMLTextAreaElement>("textarea")!;
  }

  async function type(value: string) {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    await act(async () => {
      setter.call(editor(), value);
      editor().dispatchEvent(new Event("input", { bubbles: true }));
    });
  }

  it("opens on the note when there is one, else on SKILL.md", async () => {
    await renderNotes(noted);
    expect(tab("mySkills.note.tab").getAttribute("aria-selected")).toBe("true");
    expect(document.body.querySelector("[data-testid=markdown]")?.textContent).toBe("# Use for X\nthen Y");

    await act(async () => root.unmount());
    root = createRoot(container);
    await renderNotes(skill);
    expect(tab("mySkills.docTabs.local").getAttribute("aria-selected")).toBe("true");
    await act(async () => tab("mySkills.note.tab").click());
    expect(document.body.textContent).toContain("mySkills.note.empty");
  });

  it("saves what was typed, with the button or ⌘Enter, and closes the editor once saved", async () => {
    const onSaveNote = vi.fn(() => Promise.resolve(true));
    await renderNotes(noted, { onSaveNote });
    await act(async () => button("mySkills.note.edit").click());
    expect(editor().value).toBe("# Use for X\nthen Y");

    await type("new text");
    await act(async () => button("common.save").click());
    expect(onSaveNote).toHaveBeenCalledWith("new text");
    expect(document.body.querySelector("textarea")).toBeNull();

    await act(async () => button("mySkills.note.edit").click());
    await type("by keyboard");
    await act(async () => {
      editor().dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", metaKey: true, bubbles: true }));
    });
    expect(onSaveNote).toHaveBeenLastCalledWith("by keyboard");
  });

  it("keeps the editor open when saving fails, and saves nothing unchanged", async () => {
    const onSaveNote = vi.fn(() => Promise.resolve(false));
    await renderNotes(noted, { onSaveNote });
    await act(async () => button("mySkills.note.edit").click());
    await act(async () => button("common.save").click());
    expect(onSaveNote).not.toHaveBeenCalled();
    expect(document.body.querySelector("textarea")).toBeNull();

    await act(async () => button("mySkills.note.edit").click());
    await type("lost?");
    await act(async () => button("common.save").click());
    expect(onSaveNote).toHaveBeenCalledWith("lost?");
    expect(editor().value).toBe("lost?");
  });

  it("cancels without saving", async () => {
    const onSaveNote = vi.fn(() => Promise.resolve(true));
    await renderNotes(skill, { onSaveNote });
    await act(async () => tab("mySkills.note.tab").click());
    await act(async () => button("mySkills.note.write").click());
    await type("draft");
    await act(async () => button("common.cancel").click());
    expect(onSaveNote).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain("mySkills.note.empty");
  });

  it("asks before closing or leaving the tab with an unsaved note", async () => {
    const onClose = vi.fn();
    await renderNotes(noted, { onClose });
    // Nothing typed: closes at once.
    await act(async () => button("mySkills.note.edit").click());
    await act(async () => document.body.querySelector<HTMLButtonElement>("header button:last-child")!.click());
    expect(onClose).toHaveBeenCalledTimes(1);

    await type("half written");
    await act(async () => document.body.querySelector<HTMLButtonElement>("header button:last-child")!.click());
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(document.body.textContent).toContain("mySkills.note.discardTitle");
    await act(async () => button("common.cancel").click());
    expect(editor().value).toBe("half written");

    await act(async () => tab("mySkills.docTabs.local").click());
    expect(tab("mySkills.note.tab").getAttribute("aria-selected")).toBe("true");
    await act(async () => button("mySkills.note.discard").click());
    expect(tab("mySkills.docTabs.local").getAttribute("aria-selected")).toBe("true");

    await act(async () => tab("mySkills.note.tab").click());
    expect(document.body.querySelector("textarea")).toBeNull();
    await act(async () => button("mySkills.note.edit").click());
    await type("again");
    await act(async () => document.body.querySelector<HTMLButtonElement>("header button:last-child")!.click());
    await act(async () => button("mySkills.note.discard").click());
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it("says when the skill changed after the note, and confirms it still holds", async () => {
    const onConfirmNote = vi.fn(() => Promise.resolve());
    await renderNotes({ ...noted, note_stale: true }, { onConfirmNote });
    expect(document.body.querySelector("[role=status]")?.textContent).toContain("mySkills.note.stale");
    await act(async () => button("mySkills.note.stillRight").click());
    expect(onConfirmNote).toHaveBeenCalledTimes(1);

    await act(async () => root.unmount());
    root = createRoot(container);
    await renderNotes(noted);
    expect(document.body.querySelector("[role=status]")).toBeNull();
  });
});

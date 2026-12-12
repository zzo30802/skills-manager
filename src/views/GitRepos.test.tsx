// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { GitRepos } from "./GitRepos";
import type { HiddenRepoSkill, LibraryRepo, LibraryRepoStatus, ManagedSkill, RepoSourceUpdates } from "../lib/tauri";

const api = vi.hoisted(() => ({
  listLibraryRepos: vi.fn(),
  fetchLibraryRepos: vi.fn(),
  listHiddenRepoSkills: vi.fn(),
  rescanLibraryRepos: vi.fn(),
  relinkLibraryRepo: vi.fn(),
  forgetLibraryRepo: vi.fn(),
  getSettings: vi.fn(),
  deleteManagedSkill: vi.fn(),
  updateLibraryRepo: vi.fn(),
  removeLibraryRepo: vi.fn(),
}));
const app = vi.hoisted(() => ({
  managedSkills: [] as ManagedSkill[],
  refreshManagedSkills: vi.fn().mockResolvedValue(undefined),
  repoStatuses: [] as LibraryRepoStatus[],
  sourceUpdates: [] as RepoSourceUpdates[],
  refreshRepoStatus: vi.fn().mockResolvedValue(undefined),
}));

// Keys come back with their values, so a test can see what a label says.
vi.mock("react-i18next", () => {
  const t = (key: string, values?: Record<string, unknown>) => (values ? `${key}${JSON.stringify(values)}` : key);
  return { useTranslation: () => ({ t }) };
});
const toast = vi.hoisted(() => ({ success: vi.fn(), error: vi.fn() }));
vi.mock("sonner", () => ({ toast }));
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
  skipped: [],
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
  await act(async () => root.render(<GitRepos />));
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
  app.repoStatuses = [];
  app.sourceUpdates = [];
  api.listLibraryRepos.mockResolvedValue([repo("skills-ios")]);
  api.listHiddenRepoSkills.mockResolvedValue([]);
  api.getSettings.mockResolvedValue(null);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("GitRepos", () => {
  it("shows the authors' updates under the repo the skills were moved into", async () => {
    api.listLibraryRepos.mockResolvedValue([repo("demo"), repo("mine"), repo("gone", { missing: true })]);
    app.managedSkills = [{ id: "s1", name: "swift-review", central_path: `${LIB}/mine/ios/swift-review` } as ManagedSkill];
    const author = {
      url: "https://github.com/someone/ios-skills.git",
      branch: "main",
      latest: "abc",
      fetched_at: 1,
      fetch_error: null,
      skills: [
        {
          path: "ios/swift-review",
          key: "mine/ios/swift-review",
          skill_id: "s1",
          author_path: "skills/swift-review",
          change: { kind: "changed" as const, files: 2 },
          fingerprint: "changed:t",
          seen: false,
          tracked: true,
        },
      ],
      new_skills: [],
    };
    app.sourceUpdates = [
      { repo: "mine", error: null, authors: [author] },
      { repo: "gone", error: null, authors: [author] },
    ];
    await render();
    const mine = container.querySelector("[data-testid='repo:mine']")?.textContent ?? "";
    expect(mine).toContain("swift-review");
    expect(mine).toContain('gitRepos.sources.changed{"count":2}');
    expect(container.querySelector("[data-testid='repo:demo']")?.textContent).not.toContain("gitRepos.sources");
    expect(container.querySelector("[data-testid='repo:gone']")?.textContent).not.toContain("gitRepos.sources");
  });

  it("lists the skill folders a clone leaves out, folded until asked", async () => {
    api.listLibraryRepos.mockResolvedValue([
      repo("skillevol", { skipped: ["specs/criteria/skillevol-loop"] }),
      repo("skills-ios"),
    ]);
    await render();
    const toggle = buttonWith('gitRepos.skipped{"count":1}');
    expect(container.textContent).not.toContain("specs/criteria/skillevol-loop");

    await click(toggle);
    expect(container.querySelector("[data-testid='skipped:skillevol']")?.textContent).toBe(
      "gitRepos.skippedHintspecs/criteria/skillevol-loop"
    );
    // Only the clone that leaves something out says so.
    expect(container.textContent?.match(/gitRepos\.skipped\{/g)).toHaveLength(1);
  });

  it("does not list left-out folders of a missing clone", async () => {
    api.listLibraryRepos.mockResolvedValue([
      repo("skillevol", { missing: true, skipped: ["specs/criteria/skillevol-loop"] }),
    ]);
    await render();
    expect(container.textContent).not.toContain("gitRepos.skipped");
  });

  it("lists the skills off the current branch with the branches and tags that have them", async () => {
    api.listHiddenRepoSkills.mockResolvedValue([hiddenSkill]);
    await render();
    const toggle = buttonWith('gitRepos.hidden{"count":1}');
    expect(container.textContent).not.toContain("new-skill");

    await click(toggle);
    expect(container.textContent).toContain("new-skill");
    expect(container.textContent).toContain("dev");
    expect(container.textContent).toContain("origin/feature");
    expect(container.textContent).toContain('gitRepos.refTag{"name":"v1.0"}');
  });

  it("says when a hidden skill's branches cannot be read", async () => {
    api.listHiddenRepoSkills.mockResolvedValue([{ ...hiddenSkill, refs: [], error: "cannot read the ref refs/heads/dev" }]);
    await render();
    await click(buttonWith("gitRepos.hidden"));
    expect(container.textContent).toContain(
      'gitRepos.refsUnknown{"error":"cannot read the ref refs/heads/dev"}'
    );
  });

  it("removes a hidden skill's record only after the user confirms", async () => {
    api.listHiddenRepoSkills.mockResolvedValue([hiddenSkill]);
    api.deleteManagedSkill.mockResolvedValue(undefined);
    await render();
    await click(buttonWith("gitRepos.hidden"));
    await click(buttonWith("gitRepos.removeHidden"));
    expect(api.deleteManagedSkill).not.toHaveBeenCalled();
    expect(container.textContent).toContain("gitRepos.removeHiddenConfirm");

    // The dialog's confirm button is the last one with the label.
    const confirms = [...container.querySelectorAll("button")].filter((b) =>
      b.textContent?.includes("gitRepos.removeHidden")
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
    await click(buttonWith('gitRepos.relinkTo{"path":"ios-renamed"}'));
    expect(api.relinkLibraryRepo).toHaveBeenCalledWith("skills-ios", "ios-renamed");
  });

  it("says where to look when no clone of a missing repository is in the library", async () => {
    api.listLibraryRepos.mockResolvedValue([repo("skills-ios", { missing: true })]);
    await render();
    expect(container.textContent).toContain("gitRepos.noCandidates");
    expect(container.textContent).not.toContain("gitRepos.relinkTo");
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
    await click(buttonWith("gitRepos.forget"));
    expect(api.forgetLibraryRepo).not.toHaveBeenCalled();
    expect(container.textContent).toContain('gitRepos.forgetConfirm{"count":2}');

    const confirms = [...container.querySelectorAll("button")].filter(
      (b) => b.textContent === "gitRepos.forget"
    );
    await click(confirms[confirms.length - 1]);
    expect(api.forgetLibraryRepo).toHaveBeenCalledWith("skills-ios");
  });

  const status = (over: Partial<LibraryRepoStatus> = {}): LibraryRepoStatus => ({
    rel_path: "skills-ios", branch: "main", has_commits: true, has_remote: true,
    upstream: "origin/main", upstream_gone: false, uncommitted: 0, conflicts: 0,
    unpushed: 0, behind: 0, operation: null, fetched_at: 1, fetch_error: null, error: null,
    missing: false, default_branch: "main", changed_skill_ids: [], used_by: [], used_globally: false,
    others: false, can_update: false,
    ...over,
  });

  it("shows each clone's own status", async () => {
    api.listLibraryRepos.mockResolvedValue([repo("skills-ios"), repo("android-skills")]);
    app.repoStatuses = [status({ rel_path: "android-skills" }), status({ uncommitted: 2, unpushed: 1 })];
    await render();
    const row = (name: string) => container.querySelector(`[data-testid="repo:${name}"]`)!.textContent!;
    expect(row("skills-ios")).toContain('gitRepos.status.uncommitted{"count":2}');
    expect(row("skills-ios")).toContain('gitRepos.status.unpushed{"count":1}');
    expect(row("skills-ios")).not.toContain("gitRepos.status.synced");
    expect(row("android-skills")).toContain("gitRepos.status.synced");
  });

  it("says whose each clone is once my accounts are set, and has no trial switch", async () => {
    api.getSettings.mockResolvedValue("me");
    api.listLibraryRepos.mockResolvedValue([repo("skills-ios"), repo("theirs"), repo("gone", { missing: true })]);
    app.repoStatuses = [
      status(),
      status({ rel_path: "theirs", others: true }),
      status({ rel_path: "gone", missing: true }),
    ];
    await render();
    expect(api.getSettings).toHaveBeenCalledWith("my_git_accounts");
    const row = (name: string) => container.querySelector(`[data-testid="repo:${name}"]`)!.textContent!;
    expect(row("skills-ios")).toContain("gitRepos.mine");
    expect(row("theirs")).toContain("gitRepos.others");
    expect(row("gone")).not.toMatch(/gitRepos\.(mine|others)/);
    expect(container.textContent).not.toContain("gitRepos.accountsHint");
    expect(container.querySelector("button[aria-pressed]")).toBeNull();
  });

  it("without my accounts, labels no clone and says where to set them", async () => {
    api.getSettings.mockResolvedValue("  ");
    app.repoStatuses = [status({ others: true })];
    await render();
    expect(container.textContent).toContain("gitRepos.accountsHint");
    expect(container.textContent).not.toMatch(/gitRepos\.(mine|others)/);
  });

  it("shows changes, commits not pushed and new commits as status only: git is done in a terminal", async () => {
    api.listLibraryRepos.mockResolvedValue([repo("skills-ios")]);
    app.repoStatuses = [status({ uncommitted: 2, unpushed: 1, behind: 3 })];
    await render();
    const row = container.querySelector('[data-testid="repo:skills-ios"]')!;
    expect(row.textContent).toContain('gitRepos.status.uncommitted{"count":2}');
    expect(row.textContent).toContain('gitRepos.status.unpushed{"count":1}');
    expect(row.textContent).toContain('gitRepos.status.behind{"count":3}');
    expect(row.textContent).not.toMatch(/gitRepos\.(commit|push|pull)\./);
  });

  it("shows why a fetch failed and when one last worked", async () => {
    app.repoStatuses = [status({ fetch_error: "could not resolve host" })];
    await render();
    expect(container.textContent).toContain("could not resolve host");
    expect(container.textContent).toContain("gitRepos.lastFetched");
    expect(container.textContent).not.toContain("gitRepos.status.synced");
  });

  it("shows why a clone cannot be read", async () => {
    app.repoStatuses = [status({ error: "not a git repository" })];
    await render();
    expect(container.textContent).toContain("gitRepos.status.unreadable");
    expect(container.textContent).toContain("not a git repository");
  });

  it("scans and fetches on Refresh", async () => {
    api.rescanLibraryRepos.mockResolvedValue({});
    api.fetchLibraryRepos.mockResolvedValue({ tried: true, updated: [] });
    await render();
    expect(app.refreshRepoStatus).toHaveBeenCalledTimes(1);
    expect(api.fetchLibraryRepos).not.toHaveBeenCalled();
    await click(buttonWith("gitRepos.refresh"));
    expect(api.rescanLibraryRepos).toHaveBeenCalled();
    expect(api.fetchLibraryRepos).toHaveBeenCalledWith(true);
    expect(app.refreshRepoStatus).toHaveBeenCalledTimes(2);
    expect(toast.success).not.toHaveBeenCalled();
  });

  it("says which clones Refresh updated automatically", async () => {
    api.rescanLibraryRepos.mockResolvedValue({});
    api.fetchLibraryRepos.mockResolvedValue({ tried: true, updated: ["skills-ios"] });
    await render();
    await click(buttonWith("gitRepos.refresh"));
    expect(toast.success).toHaveBeenCalledWith('gitRepos.autoUpdated{"repos":"skills-ios"}');
  });

  it("updates a clone the App can fast-forward, and offers it for no other", async () => {
    api.listLibraryRepos.mockResolvedValue([repo("skills-ios"), repo("edited")]);
    app.repoStatuses = [
      status({ behind: 2, can_update: true }),
      status({ rel_path: "edited", behind: 2, uncommitted: 1 }),
    ];
    api.updateLibraryRepo.mockResolvedValue(undefined);
    await render();
    const row = (name: string) => container.querySelector(`[data-testid="repo:${name}"]`)!;
    expect(row("edited").textContent).not.toContain("gitRepos.update");

    const update = [...row("skills-ios").querySelectorAll("button")].find(
      (b) => b.textContent === "gitRepos.update"
    )!;
    await click(update);

    expect(api.updateLibraryRepo).toHaveBeenCalledWith("skills-ios");
    expect(toast.success).toHaveBeenCalledWith('gitRepos.updated{"repo":"skills-ios"}');
    expect(app.refreshManagedSkills).toHaveBeenCalled();
    expect(app.refreshRepoStatus).toHaveBeenCalledTimes(2);
  });

  it("shows git's words when an update is refused", async () => {
    app.repoStatuses = [status({ behind: 1, can_update: true })];
    api.updateLibraryRepo.mockRejectedValue({ kind: "git", message: "untracked working tree files would be overwritten" });
    await render();
    await click(buttonWith("gitRepos.update"));
    expect(toast.error).toHaveBeenCalledWith("untracked working tree files would be overwritten");
  });

  /** The buttons labelled exactly `label` ("gitRepos.remove", not "gitRepos.removeHidden"). */
  const exactly = (label: string, within: ParentNode = container) =>
    [...within.querySelectorAll("button")].filter((b) => b.textContent === label);

  it("removes a clone after confirming how many skills go, with no warning when nothing is mine", async () => {
    api.listLibraryRepos.mockResolvedValue([repo("skills-ios"), repo("gone", { missing: true })]);
    app.repoStatuses = [status()];
    app.managedSkills = [
      { id: "a", central_path: `${LIB}/skills-ios/review` },
      { id: "b", central_path: `${LIB}/skills-ios/group/deep` },
      { id: "c", central_path: `${LIB}/other/review` },
    ] as ManagedSkill[];
    api.removeLibraryRepo.mockResolvedValue(2);
    await render();
    expect(exactly("gitRepos.remove", container.querySelector("[data-testid='repo:gone']")!)).toHaveLength(0);

    await click(exactly("gitRepos.remove")[0]);
    expect(api.removeLibraryRepo).not.toHaveBeenCalled();
    expect(container.textContent).toContain('gitRepos.removeConfirm{"count":2}');
    expect(container.textContent).not.toContain("gitRepos.removeChanges");
    expect(container.textContent).not.toContain("gitRepos.removeUnknown");

    const buttons = exactly("gitRepos.remove");
    await click(buttons[buttons.length - 1]);
    expect(api.removeLibraryRepo).toHaveBeenCalledWith("skills-ios");
    expect(toast.success).toHaveBeenCalledWith('gitRepos.removed{"repo":"skills-ios"}');
    expect(app.refreshManagedSkills).toHaveBeenCalled();
  });

  it.each([
    [{ uncommitted: 2, unpushed: 1 }, ['removeUncommitted{\\"count\\":2}', "removeAnd", 'removeLocalCommits{\\"count\\":1}'], []],
    [{ uncommitted: 3 }, ['removeUncommitted{\\"count\\":3}'], ["removeLocalCommits"]],
    [{ unpushed: 4 }, ['removeLocalCommits{\\"count\\":4}'], ["removeUncommitted"]],
    [{ has_remote: false, unpushed: null }, [], ["removeChanges"]],
  ])("warns in red about my changes going to the Trash: %j", async (over, shown, hidden) => {
    app.repoStatuses = [status(over)];
    await render();
    await click(exactly("gitRepos.remove")[0]);
    const warning = container.querySelector(".text-danger")?.textContent ?? "";
    for (const part of shown) expect(warning).toContain(part);
    if (shown.length > 0) expect(warning).toContain("gitRepos.removeChanges");
    else expect(warning).toBe("");
    for (const part of hidden) expect(container.textContent).not.toContain(part);
  });

  it("warns that a clone whose status cannot be read may hold my changes", async () => {
    app.repoStatuses = [status({ error: "not a git repository" })];
    await render();
    await click(exactly("gitRepos.remove")[0]);
    expect(container.textContent).toContain("gitRepos.removeUnknown");
  });

  it("shows why a clone could not be removed", async () => {
    app.repoStatuses = [status()];
    api.removeLibraryRepo.mockRejectedValue({ kind: "io", message: "Cannot move it to the Trash" });
    await render();
    await click(exactly("gitRepos.remove")[0]);
    const buttons = exactly("gitRepos.remove");
    await click(buttons[buttons.length - 1]);
    expect(toast.error).toHaveBeenCalledWith("Cannot move it to the Trash");
    expect(toast.success).not.toHaveBeenCalled();
  });

  it("names the default branch and who uses a clone checked out elsewhere", async () => {
    app.repoStatuses = [status({ branch: "try-x", used_by: ["ios-app", "watch-app"], used_globally: true })];
    await render();
    expect(container.textContent).toContain('gitRepos.status.offDefault{"branch":"main"}');
    expect(container.textContent).toContain('gitRepos.usedBy{"names":"ios-app, watch-app, sidebar.globalWorkspace"}');
  });

  it("does not name users of a clone on its default branch", async () => {
    app.repoStatuses = [status({ used_by: ["stale"], used_globally: true })];
    await render();
    expect(container.textContent).not.toContain("gitRepos.usedBy");
  });

  it("lists the clones again when their status was read again", async () => {
    await render();
    api.listLibraryRepos.mockResolvedValue([repo("skills-ios"), repo("just-cloned")]);
    app.repoStatuses = [status()];
    await render();
    expect(container.textContent).toContain("just-cloned");
  });
});

// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { SourceUpdates } from "./SourceUpdates";
import type { AuthorUpdates, NewSkill, RepoSourceUpdates, TrackedSkill } from "../lib/tauri";

const api = vi.hoisted(() => ({
  markSourceUpdatesSeen: vi.fn(),
  setSourceTracked: vi.fn(),
}));

// Keys come back with their values, so a test can see what a label says.
vi.mock("react-i18next", () => {
  const t = (key: string, values?: Record<string, unknown>) => (values ? `${key}${JSON.stringify(values)}` : key);
  return { useTranslation: () => ({ t }) };
});
vi.mock("../lib/tauri", () => api);

const tracked = (name: string, over: Partial<TrackedSkill> = {}): TrackedSkill => ({
  path: `ios/${name}`,
  key: `mine/ios/${name}`,
  skill_id: `id-${name}`,
  author_path: `skills/${name}`,
  change: { kind: "unchanged" },
  fingerprint: null,
  seen: false,
  tracked: true,
  ...over,
});

const newSkill = (name: string, called_by: string[] = [], over: Partial<NewSkill> = {}): NewSkill => ({
  path: `skills/${name}`,
  name,
  called_by,
  key: `mine:github.com/someone/ios-skills:skills/${name}`,
  seen: false,
  ...over,
});

const author = (over: Partial<AuthorUpdates> = {}): AuthorUpdates => ({
  url: "https://github.com/someone/ios-skills.git",
  branch: "main",
  latest: "abc",
  fetched_at: 1,
  fetch_error: null,
  skills: [],
  new_skills: [],
  ...over,
});

const names = new Map([["id-swift-review", "Swift Review"]]);
const run = vi.fn(async (_key: string, action: () => Promise<string | undefined>) => {
  await action();
});

let container: HTMLDivElement;
let root: Root;

async function render(updates: RepoSourceUpdates) {
  await act(async () => root.render(<SourceUpdates updates={updates} names={names} run={run} busy={null} />));
}
const repo = (...authors: AuthorUpdates[]): RepoSourceUpdates => ({ repo: "mine", error: null, authors });

const buttonWith = (text: string) => {
  const found = [...container.querySelectorAll("button")].filter((b) => b.textContent?.includes(text));
  if (found.length === 0) throw new Error(`no button with "${text}" in: ${container.textContent}`);
  return found;
};
const rowOf = (text: string) =>
  [...container.querySelectorAll("div.flex")].find((row) => row.textContent?.startsWith(text)) as HTMLElement;

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  api.markSourceUpdatesSeen.mockResolvedValue(undefined);
  api.setSourceTracked.mockResolvedValue(undefined);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

describe("SourceUpdates", () => {
  it("lists what the author changed, renamed or deleted that I have not seen", async () => {
    await render(
      repo(
        author({
          skills: [
            tracked("swift-review", { change: { kind: "changed", files: 2 }, fingerprint: "changed:t1" }),
            tracked("old", { change: { kind: "renamed", to: "skills/new" }, fingerprint: "renamed:skills/new:t" }),
            tracked("gone", { change: { kind: "removed" }, fingerprint: "removed" }),
            tracked("looked", { change: { kind: "changed", files: 1 }, fingerprint: "changed:t2", seen: true }),
            tracked("same"),
          ],
        })
      )
    );
    const text = container.textContent ?? "";
    expect(text).toContain('gitRepos.sources.author{"source":"someone/ios-skills"}');
    expect(rowOf("Swift Review")?.textContent).toContain('gitRepos.sources.changed{"count":2}');
    expect(rowOf("old")?.textContent).toContain('gitRepos.sources.renamed{"to":"skills/new"}');
    expect(rowOf("gone")?.textContent).toContain("gitRepos.sources.removed");
    expect(text).not.toContain("looked");
    expect(text).not.toContain("same");
    expect(text).not.toContain("gitRepos.sources.none");
  });

  it("marks one change seen with the fingerprint it was shown with", async () => {
    await render(
      repo(
        author({
          skills: [tracked("swift-review", { change: { kind: "changed", files: 2 }, fingerprint: "changed:t1" })],
        })
      )
    );
    await act(async () => buttonWith("gitRepos.sources.seen")[0].click());
    expect(api.markSourceUpdatesSeen).toHaveBeenCalledWith([{ key: "mine/ios/swift-review", fingerprint: "changed:t1" }], []);
  });

  it("lists the new skills a taken skill calls, folds the others, and marks them all seen at once", async () => {
    await render(
      repo(
        author({
          skills: [tracked("swift-review")],
          new_skills: [
            newSkill("helper", ["ios/swift-review"]),
            newSkill("other"),
            newSkill("another"),
            newSkill("old-news", [], { seen: true }),
          ],
        })
      )
    );
    expect(container.textContent).toContain('gitRepos.sources.newCalled{"name":"helper","by":"Swift Review"}');
    expect(container.textContent).toContain('gitRepos.sources.otherNew{"count":2}');
    expect(container.textContent).not.toContain("skills/other");
    await act(async () => buttonWith("gitRepos.sources.otherNew")[0].click());
    expect(container.textContent).toContain("skills/other");
    expect(container.textContent).not.toContain("old-news");

    await act(async () => buttonWith("gitRepos.sources.seen")[0].click());
    const keys = api.markSourceUpdatesSeen.mock.calls[0][1] as string[];
    expect(api.markSourceUpdatesSeen.mock.calls[0][0]).toEqual([]);
    expect(keys.map((key) => key.split(":").pop())).toEqual(["skills/helper", "skills/other", "skills/another"]);
  });

  it("stops following a skill and follows it again from the folded list", async () => {
    await render(
      repo(
        author({
          skills: [
            tracked("swift-review", { change: { kind: "changed", files: 1 }, fingerprint: "changed:t1" }),
            tracked("unfollowed", { change: { kind: "changed", files: 3 }, fingerprint: "changed:t3", tracked: false }),
          ],
        })
      )
    );
    expect(rowOf("unfollowed")).toBeUndefined();
    await act(async () => buttonWith("gitRepos.sources.untrack")[0].click());
    expect(api.setSourceTracked).toHaveBeenCalledWith("mine/ios/swift-review", false);

    await act(async () => buttonWith('gitRepos.sources.untracked{"count":1}')[0].click());
    await act(async () => buttonWith("gitRepos.sources.retrack")[0].click());
    expect(api.setSourceTracked).toHaveBeenCalledWith("mine/ios/unfollowed", true);
  });

  it("says when there is nothing new, and when nothing could be read", async () => {
    await render(repo(author({ skills: [tracked("swift-review")] })));
    expect(container.textContent).toContain("gitRepos.sources.none");

    await render(repo(author({ latest: null, fetched_at: null, skills: [tracked("swift-review", { change: { kind: "not_fetched" } })] })));
    expect(container.textContent).toContain("gitRepos.sources.notFetched");
    expect(container.textContent).not.toContain("gitRepos.sources.none");

    await render(repo(author({ latest: null, fetch_error: "no network", skills: [tracked("swift-review")] })));
    expect(container.textContent).toContain('gitRepos.sources.fetchFailed{"error":"no network"}');

    await render(repo(author({ skills: [tracked("swift-review", { change: { kind: "missing_source" } })] })));
    expect(rowOf("Swift Review")?.textContent).toContain("gitRepos.sources.missingSource");
    expect(container.textContent).not.toContain("gitRepos.sources.seen");
    expect(container.textContent).not.toContain("gitRepos.sources.none");

    await render({ repo: "mine", error: "bad json", authors: [] });
    expect(container.textContent).toContain('gitRepos.sources.readError{"error":"bad json"}');
  });
});

import { describe, expect, it } from "vitest";
import { needsAction, repoBadges } from "./repoStatus";
import type { LibraryRepoStatus } from "./tauri";

const synced: LibraryRepoStatus = {
  rel_path: "skills-ios", branch: "main", has_commits: true, has_remote: true,
  upstream: "origin/main", upstream_gone: false, uncommitted: 0, conflicts: 0,
  unpushed: 0, behind: 0, operation: null, fetched_at: 1, fetch_error: null, error: null,
  missing: false, default_branch: "main", changed_skill_ids: [], used_by: [], used_globally: false,
  others: false, can_update: false,
};
const keys = (over: Partial<LibraryRepoStatus>) => repoBadges({ ...synced, ...over }).map((b) => b.key);

describe("repoBadges", () => {
  it("is synced only when nothing is pending and the remote was asked", () => {
    expect(keys({})).toEqual(["synced"]);
    expect(keys({ fetched_at: null })).toEqual(["notFetched"]);
  });

  it("never calls a clone synced after a failed fetch", () => {
    expect(keys({ fetch_error: "offline" })).toEqual(["fetchFailed"]);
    expect(keys({ fetch_error: "offline", fetched_at: null })).toEqual(["fetchFailed"]);
  });

  it("shows every state that holds, with its count", () => {
    expect(repoBadges({ ...synced, uncommitted: 2, unpushed: 1, behind: 3 })).toEqual([
      { key: "uncommitted", count: 2, tone: "warn" },
      { key: "unpushed", count: 1, tone: "warn" },
      { key: "behind", count: 3, tone: "warn" },
    ]);
    expect(keys({ operation: "rebase", conflicts: 1, uncommitted: 1 })).toEqual(["rebase", "conflicts", "uncommitted"]);
  });

  it("names what keeps a clone from being compared with a remote", () => {
    expect(keys({ has_remote: false, upstream: null, unpushed: null, behind: null })).toEqual(["noRemote"]);
    expect(keys({ upstream: null, behind: null })).toEqual(["noUpstream"]);
    expect(keys({ upstream_gone: true, behind: null })).toEqual(["upstreamGone"]);
    expect(keys({ branch: null, default_branch: null, upstream: null, behind: null })).toEqual(["detached"]);
    expect(keys({ has_commits: false, upstream: null, unpushed: null, behind: null })).toEqual(["noCommits", "noUpstream"]);
  });

  it("says nothing else about a clone git cannot read", () => {
    expect(keys({ error: "not a git repository", uncommitted: 3 })).toEqual(["unreadable"]);
  });

  it("flags a clone off the remote's default branch, whatever else holds", () => {
    expect(repoBadges({ ...synced, branch: "try-x" })).toEqual([
      { key: "offDefault", branch: "main", tone: "warn" },
      { key: "synced", tone: "ok" },
    ]);
    expect(keys({ branch: "try-x", uncommitted: 1 })).toEqual(["offDefault", "uncommitted"]);
    expect(keys({ branch: null })).toEqual(["offDefault", "detached"]);
    expect(keys({ branch: "try-x", default_branch: null })).toEqual(["synced"]);
  });

  it("calls the commits in someone else's clone local, not unpushed", () => {
    expect(repoBadges({ ...synced, others: true, unpushed: 2, uncommitted: 1 })).toEqual([
      { key: "uncommitted", count: 1, tone: "warn" },
      { key: "localCommits", count: 2, tone: "muted" },
    ]);
    expect(keys({ others: true })).toEqual(["synced"]);
  });

  it("says nothing about a clone gone from the library: the page does", () => {
    expect(repoBadges({ ...synced, missing: true })).toEqual([]);
  });
});

describe("needsAction", () => {
  it("counts what the user has to do something about", () => {
    expect(needsAction(synced)).toBe(false);
    for (const over of [
      { missing: true },
      { error: "broken" },
      { operation: "merge" as const },
      { conflicts: 1 },
      { uncommitted: 1 },
      { unpushed: 1 },
      { behind: 1 },
    ]) {
      expect(needsAction({ ...synced, ...over }), JSON.stringify(over)).toBe(true);
    }
  });

  it("does not count local commits in someone else's clone, only what else it needs", () => {
    expect(needsAction({ ...synced, others: true, unpushed: 3 })).toBe(false);
    for (const over of [{ uncommitted: 1 }, { behind: 1 }, { conflicts: 1 }]) {
      expect(needsAction({ ...synced, others: true, unpushed: 3, ...over }), JSON.stringify(over)).toBe(true);
    }
  });

  it("does not count a failed fetch, a branch or what cannot be compared", () => {
    for (const over of [
      { fetch_error: "offline" },
      { branch: "try-x" },
      { unpushed: null, behind: null, has_remote: false },
      { fetched_at: null },
    ]) {
      expect(needsAction({ ...synced, ...over }), JSON.stringify(over)).toBe(false);
    }
  });
});

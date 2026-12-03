import { describe, expect, it } from "vitest";
import { repoBadges } from "./repoStatus";
import type { LibraryRepoStatus } from "./tauri";

const synced: LibraryRepoStatus = {
  rel_path: "skills-ios", branch: "main", has_commits: true, has_remote: true,
  upstream: "origin/main", upstream_gone: false, uncommitted: 0, conflicts: 0,
  unpushed: 0, behind: 0, operation: null, fetched_at: 1, fetch_error: null, error: null,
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
    expect(keys({ branch: null, upstream: null, behind: null })).toEqual(["detached"]);
    expect(keys({ has_commits: false, upstream: null, unpushed: null, behind: null })).toEqual(["noCommits", "noUpstream"]);
  });

  it("says nothing else about a clone git cannot read", () => {
    expect(keys({ error: "not a git repository", uncommitted: 3 })).toEqual(["unreadable"]);
  });
});

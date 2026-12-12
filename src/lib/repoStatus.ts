import type { LibraryRepoStatus } from "./tauri";

export type RepoBadgeTone = "error" | "warn" | "muted" | "ok";

/** One thing to say about a clone; `key` is under `gitRepos.status`. */
export interface RepoBadge {
  key: string;
  count?: number;
  branch?: string;
  tone: RepoBadgeTone;
}

/** Checked out on something other than the remote's default branch. */
export const isOffDefault = (status: LibraryRepoStatus) =>
  status.default_branch !== null && status.branch !== status.default_branch;

/**
 * Whether the user has something to do in a clone: commit, push, pull, finish
 * a merge, or fix or relink it. A failed fetch alone is not: offline, every
 * clone would count. Nor are the commits of a clone being tried out, which
 * stay local.
 */
export const needsAction = (status: LibraryRepoStatus) =>
  status.missing ||
  status.error !== null ||
  status.operation !== null ||
  status.conflicts > 0 ||
  status.uncommitted > 0 ||
  (!status.others && (status.unpushed ?? 0) > 0) ||
  (status.behind ?? 0) > 0;

/**
 * What to show for a clone's git status. Several can hold at once. "Synced"
 * only when nothing is pending and the remote was actually asked.
 */
export function repoBadges(status: LibraryRepoStatus): RepoBadge[] {
  // The Git Repos page says so itself, with what to do.
  if (status.missing) return [];
  if (status.error !== null) return [{ key: "unreadable", tone: "error" }];
  const offDefault: RepoBadge[] = isOffDefault(status)
    ? [{ key: "offDefault", branch: status.default_branch!, tone: "warn" }]
    : [];
  const badges: RepoBadge[] = [];
  const counted = (key: string, count: number | null, tone: RepoBadgeTone) => {
    if (count) badges.push({ key, count, tone });
  };
  if (status.operation) badges.push({ key: status.operation, tone: "error" });
  counted("conflicts", status.conflicts, "error");
  counted("uncommitted", status.uncommitted, "warn");
  if (status.others) counted("localCommits", status.unpushed, "muted");
  else counted("unpushed", status.unpushed, "warn");
  counted("behind", status.behind, "warn");
  if (status.fetch_error !== null) badges.push({ key: "fetchFailed", tone: "error" });
  if (!status.has_commits) badges.push({ key: "noCommits", tone: "muted" });
  if (!status.has_remote) {
    badges.push({ key: "noRemote", tone: "muted" });
  } else if (status.branch === null) {
    badges.push({ key: "detached", tone: "muted" });
  } else if (status.upstream_gone) {
    badges.push({ key: "upstreamGone", tone: "warn" });
  } else if (status.upstream === null) {
    badges.push({ key: "noUpstream", tone: "muted" });
  }
  if (badges.length === 0) {
    badges.push(status.fetched_at === null ? { key: "notFetched", tone: "muted" } : { key: "synced", tone: "ok" });
  }
  return [...offDefault, ...badges];
}

/** `owner/repo` for a GitHub-style remote, the URL itself otherwise. */
export function shortRemote(url: string): string {
  const match = url.match(/[:/]([^/:]+\/[^/]+?)(?:\.git)?\/?$/);
  return match ? match[1] : url;
}

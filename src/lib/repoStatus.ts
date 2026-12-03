import type { LibraryRepoStatus } from "./tauri";

export type RepoBadgeTone = "error" | "warn" | "muted" | "ok";

/** One thing to say about a clone; `key` is under `gitRepos.status`. */
export interface RepoBadge {
  key: string;
  count?: number;
  tone: RepoBadgeTone;
}

/**
 * What to show for a clone's git status. Several can hold at once. "Synced"
 * only when nothing is pending and the remote was actually asked.
 */
export function repoBadges(status: LibraryRepoStatus): RepoBadge[] {
  if (status.error !== null) return [{ key: "unreadable", tone: "error" }];
  const badges: RepoBadge[] = [];
  const counted = (key: string, count: number | null, tone: RepoBadgeTone) => {
    if (count) badges.push({ key, count, tone });
  };
  if (status.operation) badges.push({ key: status.operation, tone: "error" });
  counted("conflicts", status.conflicts, "error");
  counted("uncommitted", status.uncommitted, "warn");
  counted("unpushed", status.unpushed, "warn");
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
  if (badges.length > 0) return badges;
  return [status.fetched_at === null ? { key: "notFetched", tone: "muted" } : { key: "synced", tone: "ok" }];
}

import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { toast } from "sonner";
import i18n from "../i18n";
import * as api from "../lib/tauri";
import type { LibraryRepoStatus, RepoSourceUpdates, RepoSyncReport } from "../lib/tauri";

/** Whether a scan of the library's clones changed a skill record. */
function recordsChanged(report: RepoSyncReport): boolean {
  const { added, converted, updated, missing, repo_missing, restored, cleared } = report;
  return added + converted + updated + missing + repo_missing + restored + cleared > 0;
}

/**
 * The git status of the clones in the library, and what the authors of the
 * skills moved out of them did since, kept current: fetched at
 * launch, scanned (and fetched when due) when the window gets focus, and
 * re-read by the caller after a file change. Fetching is only ever started by
 * those two events and the Refresh button, never by a status change: a fetch
 * writes inside `.git`, so a refresh that fetched could feed itself. With
 * automatic updates on, a fetch also fast-forwards the clones that can be;
 * the skills are then reloaded.
 */
export function useRepoStatus(onRecordsChanged: () => Promise<void>) {
  const [repoStatuses, setRepoStatuses] = useState<LibraryRepoStatus[]>([]);
  const [sourceUpdates, setSourceUpdates] = useState<RepoSourceUpdates[]>([]);
  const latestRead = useRef(0);
  const shownRead = useRef(0);
  const launched = useRef(false);
  const scanning = useRef(false);
  const fetching = useRef(false);

  const refreshRepoStatus = useCallback(async () => {
    const read = ++latestRead.current;
    const [statuses, updates] = await Promise.all([
      api.listLibraryRepoStatus(),
      // Only reminders: failing to read them must not hide the status.
      api.listSourceUpdates().catch((error: unknown) => {
        console.error("Failed to read the authors' updates:", error);
        return null;
      }),
    ]);
    // Reads can finish out of order; an older one must not win.
    if (read < shownRead.current) return;
    shownRead.current = read;
    setRepoStatuses(statuses);
    if (updates) setSourceUpdates(updates);
  }, []);

  const fetchInBackground = useCallback(
    async (force: boolean) => {
      if (fetching.current) return;
      fetching.current = true;
      try {
        const report = await api.fetchLibraryRepos(force);
        if (report.updated.length > 0) {
          toast.success(i18n.t("gitRepos.autoUpdated", { repos: report.updated.join(", ") }));
          await onRecordsChanged();
        }
        if (report.tried) await refreshRepoStatus();
      } catch (error) {
        console.error("Failed to fetch library repositories:", error);
      } finally {
        fetching.current = false;
      }
    },
    [refreshRepoStatus, onRecordsChanged]
  );

  const readInBackground = useCallback(
    () =>
      refreshRepoStatus().catch((error) => {
        console.error("Failed to read the status of library repositories:", error);
      }),
    [refreshRepoStatus]
  );

  useEffect(() => {
    if (launched.current) return;
    launched.current = true;
    void readInBackground();
    void fetchInBackground(true);
  }, [fetchInBackground, readInBackground]);

  useEffect(() => {
    const onFocus = async () => {
      if (scanning.current) return;
      scanning.current = true;
      try {
        // A commit, push or deleted branch only changes `.git`, which the file
        // watcher ignores.
        const report = await api.rescanLibraryRepos();
        if (recordsChanged(report)) await onRecordsChanged();
      } catch (error) {
        console.error("Failed to rescan library repositories:", error);
      } finally {
        scanning.current = false;
      }
      await readInBackground();
      await fetchInBackground(false);
    };
    const unlistenPromise = listen("tauri://focus", () => void onFocus());
    return () => {
      unlistenPromise
        .then((unlisten) => unlisten())
        .catch((error) => {
          console.error("Failed to unlisten tauri://focus:", error);
        });
    };
  }, [onRecordsChanged, readInBackground, fetchInBackground]);

  return { repoStatuses, sourceUpdates, refreshRepoStatus };
}

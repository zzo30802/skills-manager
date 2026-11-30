import { useCallback, useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { GitBranch, Loader2, RefreshCw } from "lucide-react";
import { useApp } from "../context/AppContext";
import { getErrorMessage } from "../lib/error";
import * as api from "../lib/tauri";
import type { IgnoredRepoSkill, LibraryRepo } from "../lib/tauri";
import { cn } from "../utils";

const smallButton = "app-button-secondary h-7 shrink-0 gap-1.5 px-2.5 py-0 text-[12px]";

/** `owner/repo` for a GitHub-style remote, the URL itself otherwise. */
function shortRemote(url: string): string {
  const match = url.match(/[:/]([^/:]+\/[^/]+?)(?:\.git)?\/?$/);
  return match ? match[1] : url;
}

/**
 * Settings → Git projects: the git repositories cloned into the library, and
 * the Git project skills the user removed from the app (their folders stay in
 * the clone), which can be listed again.
 */
export function GitProjectsSection() {
  const { t } = useTranslation();
  const { refreshManagedSkills } = useApp();
  const [repos, setRepos] = useState<LibraryRepo[]>([]);
  const [ignored, setIgnored] = useState<IgnoredRepoSkill[]>([]);
  const [busy, setBusy] = useState<string | null>(null);

  const load = useCallback(async () => {
    try {
      const [nextRepos, nextIgnored] = await Promise.all([
        api.listLibraryRepos(),
        api.listIgnoredRepoSkills(),
      ]);
      setRepos(nextRepos);
      setIgnored(nextIgnored);
    } catch (error: unknown) {
      toast.error(getErrorMessage(error, t("common.error")));
    }
  }, [t]);

  useEffect(() => {
    void load();
  }, [load]);

  const run = async (key: string, action: () => Promise<unknown>, success?: string) => {
    setBusy(key);
    try {
      await action();
      if (success) toast.success(success);
      await Promise.all([load(), refreshManagedSkills()]);
    } catch (error: unknown) {
      toast.error(getErrorMessage(error, t("common.error")));
    } finally {
      setBusy(null);
    }
  };

  return (
    <section>
      <div className="mb-3 flex items-center justify-between gap-3">
        <h2 className="app-section-title">{t("settings.repos.title")}</h2>
        <button
          type="button"
          className={smallButton}
          disabled={busy !== null}
          onClick={() => void run("rescan", api.rescanLibraryRepos, t("settings.repos.rescanned"))}
        >
          <RefreshCw className={cn("h-3 w-3", busy === "rescan" && "animate-spin")} />
          {t("settings.repos.rescan")}
        </button>
      </div>
      <div className="app-panel overflow-hidden divide-y divide-border-faint">
        <p className="px-5 py-3 text-[12px] text-muted">{t("settings.repos.desc")}</p>
        {repos.length === 0 ? (
          <p className="px-5 py-3 text-[12px] text-muted">{t("settings.repos.empty")}</p>
        ) : (
          repos.map((repo) => (
            <div key={repo.rel_path} className="flex items-center gap-3 px-5 py-2.5">
              <GitBranch className={cn("h-3.5 w-3.5 shrink-0", repo.missing ? "text-faint" : "text-muted")} />
              <span
                className={cn(
                  "min-w-0 shrink-0 truncate font-mono text-[13px]",
                  repo.missing ? "text-muted line-through" : "text-primary"
                )}
                title={repo.rel_path}
              >
                {repo.rel_path}
              </span>
              <span className="min-w-0 flex-1 truncate text-[12px] text-muted" title={repo.origin_url ?? undefined}>
                {repo.origin_url ? shortRemote(repo.origin_url) : t("settings.repos.noRemote")}
              </span>
              {repo.missing ? (
                <>
                  <span className="shrink-0 rounded-full bg-amber-500/12 px-2 py-0.5 text-[12px] font-medium text-amber-600 dark:text-amber-400">
                    {t("settings.repos.missing")}
                  </span>
                  <button
                    type="button"
                    className={smallButton}
                    disabled={busy !== null}
                    onClick={() => void run(`forget:${repo.rel_path}`, () => api.forgetLibraryRepo(repo.rel_path))}
                  >
                    {busy === `forget:${repo.rel_path}` && <Loader2 className="h-3 w-3 animate-spin" />}
                    {t("settings.repos.forget")}
                  </button>
                </>
              ) : (
                <span className="shrink-0 font-mono text-[12px] text-muted">
                  {repo.branch ?? t("settings.repos.detached")}
                </span>
              )}
            </div>
          ))
        )}
        {ignored.length > 0 && (
          <div className="px-5 py-3">
            <h3 className="text-[13px] font-semibold text-primary">{t("settings.repos.ignoredTitle")}</h3>
            <p className="mt-0.5 mb-2 text-[12px] text-muted">{t("settings.repos.ignoredDesc")}</p>
            <div className="space-y-1.5">
              {ignored.map((skill) => (
                <div key={skill.path} className="flex items-center gap-3">
                  <span
                    className={cn(
                      "min-w-0 flex-1 truncate font-mono text-[12px]",
                      skill.exists ? "text-secondary" : "text-muted line-through"
                    )}
                    title={skill.exists ? skill.path : t("settings.repos.ignoredGone")}
                  >
                    {skill.path}
                  </span>
                  <button
                    type="button"
                    className={smallButton}
                    disabled={busy !== null}
                    onClick={() =>
                      void run(
                        `unignore:${skill.path}`,
                        () => api.unignoreRepoSkill(skill.path),
                        t("settings.repos.unignored", { path: skill.path })
                      )
                    }
                  >
                    {busy === `unignore:${skill.path}` && <Loader2 className="h-3 w-3 animate-spin" />}
                    {t("settings.repos.unignore")}
                  </button>
                </div>
              ))}
            </div>
          </div>
        )}
      </div>
    </section>
  );
}

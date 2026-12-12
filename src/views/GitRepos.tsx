import { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { ChevronDown, ChevronRight, GitBranch, Link2, Loader2, RefreshCw, Trash2 } from "lucide-react";
import { useApp } from "../context/AppContext";
import { getErrorMessage } from "../lib/error";
import * as api from "../lib/tauri";
import { isOffDefault, repoBadges, shortRemote, type RepoBadgeTone } from "../lib/repoStatus";
import type {
  HiddenRepoSkill,
  LibraryRepo,
  LibraryRepoStatus,
  SkillRef,
} from "../lib/tauri";
import { cn } from "../utils";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { MY_GIT_ACCOUNTS_KEY } from "../components/MyAccountsSetting";
import { SourceUpdates } from "../components/SourceUpdates";

const smallButton = "app-button-secondary h-7 shrink-0 gap-1.5 px-2.5 py-0 text-[12px]";

/** Whether `path` is `root` or inside it. */
const isWithin = (path: string, root: string) =>
  path === root || path.startsWith(root.endsWith("/") ? root : `${root}/`);

interface PendingConfirm {
  title: string;
  message: string;
  warning?: string;
  confirmLabel: string;
  run: () => Promise<void>;
}

const BADGE_TONE: Record<RepoBadgeTone, string> = {
  error: "bg-red-500/12 text-red-600 dark:text-red-400",
  warn: "bg-amber-500/12 text-amber-600 dark:text-amber-400",
  ok: "bg-emerald-500/12 text-emerald-600 dark:text-emerald-400",
  muted: "bg-surface-hover text-muted",
};

/**
 * The git repositories cloned into the library with their git status, the
 * skills of each that the checked-out branch does not have (hidden from the
 * library until a branch that has them is checked out), clones gone from the
 * library (to relink where they moved, or forget).
 */
export function GitRepos() {
  const { t } = useTranslation();
  const { managedSkills, refreshManagedSkills, repoStatuses, sourceUpdates, refreshRepoStatus } = useApp();
  const [repos, setRepos] = useState<LibraryRepo[]>([]);
  const [hidden, setHidden] = useState<HiddenRepoSkill[]>([]);
  // Whether the user named their accounts, so each clone can say whose it is.
  const [hasAccounts, setHasAccounts] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [confirm, setConfirm] = useState<PendingConfirm | null>(null);

  const load = useCallback(async () => {
    try {
      const [nextRepos, nextHidden, accounts] = await Promise.all([
        api.listLibraryRepos(),
        api.listHiddenRepoSkills(),
        api.getSettings(MY_GIT_ACCOUNTS_KEY),
      ]);
      setRepos(nextRepos);
      setHidden(nextHidden);
      setHasAccounts(!!accounts?.trim());
    } catch (error: unknown) {
      toast.error(getErrorMessage(error, t("common.error")));
    }
  }, [t]);

  // A new status means the clones were just looked at again, so what is listed
  // here may have changed with them.
  useEffect(() => {
    void load();
  }, [load, repoStatuses]);

  useEffect(() => {
    refreshRepoStatus().catch((error: unknown) => {
      toast.error(getErrorMessage(error, t("common.error")));
    });
  }, [refreshRepoStatus, t]);

  const run = async (key: string, action: () => Promise<string | undefined>) => {
    setBusy(key);
    try {
      const success = await action();
      if (success) toast.success(success);
      await Promise.all([load(), refreshRepoStatus(), refreshManagedSkills()]);
    } catch (error: unknown) {
      toast.error(getErrorMessage(error, t("common.error")));
    } finally {
      setBusy(null);
    }
  };

  const hiddenByRepo = useMemo(() => {
    const out = new Map<string, HiddenRepoSkill[]>();
    for (const skill of hidden) out.set(skill.repo, [...(out.get(skill.repo) ?? []), skill]);
    return out;
  }, [hidden]);

  const skillNames = useMemo(
    () => new Map(managedSkills.map((skill) => [skill.id, skill.name])),
    [managedSkills]
  );

  const refLabel = (ref: SkillRef) => {
    if (ref.kind === "head") return t("gitRepos.refHead");
    if (ref.kind === "tag") return t("gitRepos.refTag", { name: ref.name });
    return ref.name;
  };

  const toggle = (repo: string) =>
    setExpanded((current) => {
      const next = new Set(current);
      if (next.has(repo)) next.delete(repo);
      else next.add(repo);
      return next;
    });

  const askForget = (repo: LibraryRepo) => {
    const count = managedSkills.filter((skill) => isWithin(skill.central_path, repo.root)).length;
    setConfirm({
      title: t("gitRepos.forgetTitle", { repo: repo.rel_path }),
      message: t("gitRepos.forgetConfirm", { count }),
      confirmLabel: t("gitRepos.forget"),
      run: () =>
        run(`forget:${repo.rel_path}`, async () => {
          await api.forgetLibraryRepo(repo.rel_path);
          return t("gitRepos.forgotten", { repo: repo.rel_path });
        }),
    });
  };

  /** What of mine would go to the Trash with a clone, as far as its status says. */
  const changesOf = (status: LibraryRepoStatus | undefined) => {
    if (!status) return undefined;
    if (status.error) return t("gitRepos.removeUnknown");
    const changes = [
      status.uncommitted > 0 && t("gitRepos.removeUncommitted", { count: status.uncommitted }),
      (status.unpushed ?? 0) > 0 && t("gitRepos.removeLocalCommits", { count: status.unpushed }),
    ].filter(Boolean);
    return changes.length > 0 ? t("gitRepos.removeChanges", { changes: changes.join(t("gitRepos.removeAnd")) }) : undefined;
  };

  const askRemove = (repo: LibraryRepo, status: LibraryRepoStatus | undefined) => {
    const count = managedSkills.filter((skill) => isWithin(skill.central_path, repo.root)).length;
    setConfirm({
      title: t("gitRepos.removeTitle", { repo: repo.rel_path }),
      message: t("gitRepos.removeConfirm", { count }),
      warning: changesOf(status),
      confirmLabel: t("gitRepos.remove"),
      run: () =>
        run(`remove:${repo.rel_path}`, async () => {
          await api.removeLibraryRepo(repo.rel_path);
          return t("gitRepos.removed", { repo: repo.rel_path });
        }),
    });
  };

  const askRemoveHidden = (skill: HiddenRepoSkill) =>
    setConfirm({
      title: t("gitRepos.removeHiddenTitle", { name: skill.name }),
      message: t("gitRepos.removeHiddenConfirm"),
      confirmLabel: t("gitRepos.removeHidden"),
      run: () =>
        run(`hidden:${skill.id}`, async () => {
          await api.deleteManagedSkill(skill.id);
          return t("gitRepos.removedHidden", { name: skill.name });
        }),
    });

  const relink = (repo: LibraryRepo, to: string) =>
    run(`relink:${repo.rel_path}`, async () => {
      await api.relinkLibraryRepo(repo.rel_path, to);
      return t("gitRepos.relinked", { to });
    });

  return (
    <div className="app-page app-page-narrow">
      <div className="app-page-header flex items-center justify-between gap-3">
        <h1 className="app-page-title flex items-center gap-2">
          {t("gitRepos.title")}
          <span className="app-badge">{repos.length}</span>
        </h1>
        <button
          type="button"
          className={smallButton}
          disabled={busy !== null}
          onClick={() =>
            void run("refresh", async () => {
              await api.rescanLibraryRepos();
              const report = await api.fetchLibraryRepos(true);
              return report.updated.length > 0
                ? t("gitRepos.autoUpdated", { repos: report.updated.join(", ") })
                : undefined;
            })
          }
        >
          <RefreshCw className={cn("h-3 w-3", busy === "refresh" && "animate-spin")} />
          {t("gitRepos.refresh")}
        </button>
      </div>
      {!hasAccounts && repos.length > 0 && (
        <p className="text-[12px] text-muted">{t("gitRepos.accountsHint")}</p>
      )}
      <div className="app-panel overflow-hidden divide-y divide-border-faint">
        {repos.length === 0 ? (
          <p className="px-5 py-3 text-[12px] text-muted">{t("gitRepos.empty")}</p>
        ) : (
          repos.map((repo) => {
            const repoHidden = hiddenByRepo.get(repo.rel_path) ?? [];
            const open = expanded.has(repo.rel_path);
            const status = repoStatuses.find((s) => s.rel_path === repo.rel_path);
            const problem = status?.error ?? status?.fetch_error;
            const users =
              status && isOffDefault(status)
                ? [...status.used_by, ...(status.used_globally ? [t("sidebar.globalWorkspace")] : [])]
                : [];
            return (
              <div key={repo.rel_path} className="px-5 py-2.5" data-testid={`repo:${repo.rel_path}`}>
                <div className="flex items-center gap-3">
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
                  {hasAccounts && status && !repo.missing && (
                    <span
                      className={cn(
                        "shrink-0 rounded-full px-2 py-0.5 text-[12px] font-medium",
                        status.others
                          ? "bg-sky-500/12 text-sky-700 dark:text-sky-300"
                          : "bg-surface-hover text-muted"
                      )}
                    >
                      {t(status.others ? "gitRepos.others" : "gitRepos.mine")}
                    </span>
                  )}
                  <span className="min-w-0 flex-1 truncate text-[12px] text-muted" title={repo.origin_url ?? undefined}>
                    {repo.origin_url && shortRemote(repo.origin_url)}
                  </span>
                  {repo.missing ? (
                    <>
                      <span className="shrink-0 rounded-full bg-amber-500/12 px-2 py-0.5 text-[12px] font-medium text-amber-600 dark:text-amber-400">
                        {t("gitRepos.missing")}
                      </span>
                      <button
                        type="button"
                        className={smallButton}
                        disabled={busy !== null}
                        onClick={() => askForget(repo)}
                      >
                        {busy === `forget:${repo.rel_path}` && <Loader2 className="h-3 w-3 animate-spin" />}
                        {t("gitRepos.forget")}
                      </button>
                    </>
                  ) : (
                    <>
                      {status &&
                        repoBadges(status).map((badge) => (
                          <span
                            key={badge.key}
                            className={cn(
                              "shrink-0 rounded-full px-2 py-0.5 text-[12px] font-medium",
                              BADGE_TONE[badge.tone]
                            )}
                          >
                            {t(`gitRepos.status.${badge.key}`, { count: badge.count, branch: badge.branch })}
                          </span>
                        ))}
                      {status?.can_update && (
                        <button
                          type="button"
                          className={smallButton}
                          disabled={busy !== null}
                          onClick={() =>
                            void run(`update:${repo.rel_path}`, async () => {
                              await api.updateLibraryRepo(repo.rel_path);
                              return t("gitRepos.updated", { repo: repo.rel_path });
                            })
                          }
                        >
                          {busy === `update:${repo.rel_path}` ? (
                            <Loader2 className="h-3 w-3 animate-spin" />
                          ) : (
                            <RefreshCw className="h-3 w-3" />
                          )}
                          {t("gitRepos.update")}
                        </button>
                      )}
                      <span className="shrink-0 font-mono text-[12px] text-muted">
                        {repo.branch ?? t("gitRepos.detached")}
                      </span>
                      <button
                        type="button"
                        className={smallButton}
                        disabled={busy !== null}
                        onClick={() => askRemove(repo, status)}
                      >
                        {busy === `remove:${repo.rel_path}` ? (
                          <Loader2 className="h-3 w-3 animate-spin" />
                        ) : (
                          <Trash2 className="h-3 w-3" />
                        )}
                        {t("gitRepos.remove")}
                      </button>
                    </>
                  )}
                </div>

                {problem && (
                  <p className="mt-1 break-words pl-[26px] text-[12px] text-danger">
                    {problem}
                    {status?.fetch_error && status.fetched_at !== null && (
                      <span className="text-muted">
                        {" · "}
                        {t("gitRepos.lastFetched", { time: new Date(status.fetched_at).toLocaleString() })}
                      </span>
                    )}
                  </p>
                )}

                {users.length > 0 && (
                  <p className="mt-1 pl-[26px] text-[12px] text-muted">
                    {t("gitRepos.usedBy", { names: users.join(", ") })}
                  </p>
                )}

                {!repo.missing &&
                  sourceUpdates
                    .filter((updates) => updates.repo === repo.rel_path)
                    .map((updates) => (
                      <SourceUpdates
                        key={updates.repo}
                        updates={updates}
                        names={skillNames}
                        run={run}
                        busy={busy}
                      />
                    ))}

                {repo.missing && (
                  <div className="mt-2 space-y-1.5 pl-[26px]">
                    {repo.relink_candidates.length === 0 ? (
                      <p className="text-[12px] text-muted">{t("gitRepos.noCandidates")}</p>
                    ) : (
                      <div className="flex flex-wrap gap-1.5">
                        {repo.relink_candidates.map((candidate) => (
                          <button
                            key={candidate}
                            type="button"
                            className={smallButton}
                            disabled={busy !== null}
                            onClick={() => void relink(repo, candidate)}
                          >
                            {busy === `relink:${repo.rel_path}` ? (
                              <Loader2 className="h-3 w-3 animate-spin" />
                            ) : (
                              <Link2 className="h-3 w-3" />
                            )}
                            {t("gitRepos.relinkTo", { path: candidate })}
                          </button>
                        ))}
                      </div>
                    )}
                  </div>
                )}

                {repoHidden.length > 0 && (
                  <div className="mt-2 pl-[26px]">
                    <button
                      type="button"
                      className="inline-flex items-center gap-1 text-[12px] text-secondary hover:text-primary"
                      aria-expanded={open}
                      onClick={() => toggle(repo.rel_path)}
                    >
                      {open ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
                      {t("gitRepos.hidden", { count: repoHidden.length })}
                    </button>
                    {open && (
                      <div className="mt-1.5 space-y-1.5">
                        {repoHidden.map((skill) => (
                          <div key={skill.id} className="flex items-center gap-3">
                            <span className="min-w-0 shrink-0 truncate text-[12px] text-secondary" title={skill.path}>
                              {skill.name}
                            </span>
                            <span className="flex min-w-0 flex-1 flex-wrap gap-1">
                              {skill.error ? (
                                <span className="text-[12px] text-amber-600 dark:text-amber-400">
                                  {t("gitRepos.refsUnknown", { error: skill.error })}
                                </span>
                              ) : (
                                skill.refs.map((ref) => (
                                  <span
                                    key={`${ref.kind}:${ref.name}`}
                                    className="rounded-full bg-surface-hover px-1.5 py-0.5 font-mono text-[11px] text-muted"
                                  >
                                    {refLabel(ref)}
                                  </span>
                                ))
                              )}
                            </span>
                            <button
                              type="button"
                              className={smallButton}
                              disabled={busy !== null}
                              onClick={() => askRemoveHidden(skill)}
                            >
                              {busy === `hidden:${skill.id}` && <Loader2 className="h-3 w-3 animate-spin" />}
                              {t("gitRepos.removeHidden")}
                            </button>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                )}

                {!repo.missing && repo.skipped.length > 0 && (
                  <div className="mt-2 pl-[26px]">
                    <button
                      type="button"
                      className="inline-flex items-center gap-1 text-[12px] text-secondary hover:text-primary"
                      aria-expanded={expanded.has(`skipped:${repo.rel_path}`)}
                      onClick={() => toggle(`skipped:${repo.rel_path}`)}
                    >
                      {expanded.has(`skipped:${repo.rel_path}`) ? (
                        <ChevronDown className="h-3 w-3" />
                      ) : (
                        <ChevronRight className="h-3 w-3" />
                      )}
                      {t("gitRepos.skipped", { count: repo.skipped.length })}
                    </button>
                    {expanded.has(`skipped:${repo.rel_path}`) && (
                      <div className="mt-1.5 space-y-1" data-testid={`skipped:${repo.rel_path}`}>
                        <p className="text-[12px] text-muted">{t("gitRepos.skippedHint")}</p>
                        {repo.skipped.map((path) => (
                          <p key={path} className="break-all font-mono text-[12px] text-secondary">
                            {path}
                          </p>
                        ))}
                      </div>
                    )}
                  </div>
                )}
              </div>
            );
          })
        )}
      </div>
      <ConfirmDialog
        open={confirm !== null}
        title={confirm?.title}
        message={confirm?.message ?? ""}
        warning={confirm?.warning}
        confirmLabel={confirm?.confirmLabel}
        onClose={() => setConfirm(null)}
        onConfirm={async () => {
          await confirm?.run();
        }}
      />
    </div>
  );
}

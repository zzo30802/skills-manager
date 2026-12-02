import { useCallback, useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { ChevronDown, ChevronRight, GitBranch, Link2, Loader2, RefreshCw } from "lucide-react";
import { useApp } from "../context/AppContext";
import { getErrorMessage } from "../lib/error";
import * as api from "../lib/tauri";
import type { HiddenRepoSkill, IgnoredRepoSkill, LibraryRepo, SkillRef } from "../lib/tauri";
import { cn } from "../utils";
import { ConfirmDialog } from "./ConfirmDialog";

const smallButton = "app-button-secondary h-7 shrink-0 gap-1.5 px-2.5 py-0 text-[12px]";

/** `owner/repo` for a GitHub-style remote, the URL itself otherwise. */
function shortRemote(url: string): string {
  const match = url.match(/[:/]([^/:]+\/[^/]+?)(?:\.git)?\/?$/);
  return match ? match[1] : url;
}

/** Whether `path` is `root` or inside it. */
const isWithin = (path: string, root: string) =>
  path === root || path.startsWith(root.endsWith("/") ? root : `${root}/`);

interface PendingConfirm {
  title: string;
  message: string;
  confirmLabel: string;
  run: () => Promise<void>;
}

/**
 * Settings → Git projects: the git repositories cloned into the library, the
 * skills of each that the checked-out branch does not have (hidden from the
 * library until a branch that has them is checked out), clones gone from the
 * library (to relink where they moved, or forget), and the Git project skills
 * the user removed from the app (their folders stay in the clone).
 */
export function GitProjectsSection() {
  const { t } = useTranslation();
  const { managedSkills, refreshManagedSkills } = useApp();
  const [repos, setRepos] = useState<LibraryRepo[]>([]);
  const [hidden, setHidden] = useState<HiddenRepoSkill[]>([]);
  const [ignored, setIgnored] = useState<IgnoredRepoSkill[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [confirm, setConfirm] = useState<PendingConfirm | null>(null);

  const load = useCallback(async () => {
    try {
      const [nextRepos, nextHidden, nextIgnored] = await Promise.all([
        api.listLibraryRepos(),
        api.listHiddenRepoSkills(),
        api.listIgnoredRepoSkills(),
      ]);
      setRepos(nextRepos);
      setHidden(nextHidden);
      setIgnored(nextIgnored);
    } catch (error: unknown) {
      toast.error(getErrorMessage(error, t("common.error")));
    }
  }, [t]);

  useEffect(() => {
    void load();
  }, [load]);

  const run = async (key: string, action: () => Promise<string | undefined>) => {
    setBusy(key);
    try {
      const success = await action();
      if (success) toast.success(success);
      await Promise.all([load(), refreshManagedSkills()]);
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

  const refLabel = (ref: SkillRef) => {
    if (ref.kind === "head") return t("settings.repos.refHead");
    if (ref.kind === "tag") return t("settings.repos.refTag", { name: ref.name });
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
      title: t("settings.repos.forgetTitle", { repo: repo.rel_path }),
      message: t("settings.repos.forgetConfirm", { count }),
      confirmLabel: t("settings.repos.forget"),
      run: () =>
        run(`forget:${repo.rel_path}`, async () => {
          const cleared = await api.forgetLibraryRepo(repo.rel_path);
          return t("settings.repos.forgotten", { repo: repo.rel_path, count: cleared });
        }),
    });
  };

  const askRemoveHidden = (skill: HiddenRepoSkill) =>
    setConfirm({
      title: t("settings.repos.removeHiddenTitle", { name: skill.name }),
      message: t("settings.repos.removeHiddenConfirm"),
      confirmLabel: t("settings.repos.removeHidden"),
      run: () =>
        run(`hidden:${skill.id}`, async () => {
          await api.deleteManagedSkill(skill.id);
          return t("settings.repos.removedHidden", { name: skill.name });
        }),
    });

  const relink = (repo: LibraryRepo, to: string) =>
    run(`relink:${repo.rel_path}`, async () => {
      const report = await api.relinkLibraryRepo(repo.rel_path, to);
      return t("settings.repos.relinked", { from: repo.rel_path, to, count: report.moved });
    });

  return (
    <section>
      <div className="mb-3 flex items-center justify-between gap-3">
        <h2 className="app-section-title">{t("settings.repos.title")}</h2>
        <button
          type="button"
          className={smallButton}
          disabled={busy !== null}
          onClick={() =>
            void run("rescan", async () => {
              await api.rescanLibraryRepos();
              return t("settings.repos.rescanned");
            })
          }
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
          repos.map((repo) => {
            const repoHidden = hiddenByRepo.get(repo.rel_path) ?? [];
            const open = expanded.has(repo.rel_path);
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
                        onClick={() => askForget(repo)}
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

                {repo.missing && (
                  <div className="mt-2 space-y-1.5 pl-[26px]">
                    <p className="text-[12px] text-muted">{t("settings.repos.missingDesc")}</p>
                    {repo.relink_candidates.length === 0 ? (
                      <p className="text-[12px] text-muted">{t("settings.repos.noCandidates")}</p>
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
                            {t("settings.repos.relinkTo", { path: candidate })}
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
                      {t("settings.repos.hidden", { count: repoHidden.length })}
                    </button>
                    {open && (
                      <div className="mt-1.5 space-y-1.5">
                        <p className="text-[12px] text-muted">{t("settings.repos.hiddenDesc")}</p>
                        {repoHidden.map((skill) => (
                          <div key={skill.id} className="flex items-center gap-3">
                            <span className="min-w-0 shrink-0 truncate text-[12px] text-secondary" title={skill.path}>
                              {skill.name}
                            </span>
                            <span className="flex min-w-0 flex-1 flex-wrap gap-1">
                              {skill.error ? (
                                <span className="text-[12px] text-amber-600 dark:text-amber-400">
                                  {t("settings.repos.refsUnknown", { error: skill.error })}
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
                              {t("settings.repos.removeHidden")}
                            </button>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                )}
              </div>
            );
          })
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
                      void run(`unignore:${skill.path}`, async () => {
                        await api.unignoreRepoSkill(skill.path);
                        return t("settings.repos.unignored", { path: skill.path });
                      })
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
      <ConfirmDialog
        open={confirm !== null}
        title={confirm?.title}
        message={confirm?.message ?? ""}
        confirmLabel={confirm?.confirmLabel}
        onClose={() => setConfirm(null)}
        onConfirm={async () => {
          await confirm?.run();
        }}
      />
    </section>
  );
}

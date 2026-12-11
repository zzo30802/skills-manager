import { useEffect, useState } from "react";
import { ArrowDownToLine, ArrowUpFromLine, Loader2, X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import * as api from "../lib/tauri";
import type { CommitList, PullPreview, PushPreview } from "../lib/tauri";
import { getErrorMessage } from "../lib/error";
import { shortRemote } from "../lib/repoStatus";

interface Props {
  /** The clone, relative to the library's skills folder. */
  repo: string;
  mode: "push" | "pull";
  onClose: () => void;
  onDone: () => void;
}

const KIND_TONE: Record<string, string> = {
  changed: "text-sky-700 dark:text-sky-300",
  added: "text-emerald-600 dark:text-emerald-400",
  removed: "text-red-600 dark:text-red-400",
};

function Commits({ list }: { list: CommitList }) {
  const { t } = useTranslation();
  return (
    <ul data-testid="sync-commits" className="max-h-[220px] space-y-0.5 overflow-y-auto rounded-lg border border-border-subtle px-3 py-2">
      {list.commits.map((commit) => (
        <li key={commit.sha} className="flex items-baseline gap-2 text-[12px]">
          <span className="shrink-0 font-mono text-muted">{commit.sha.slice(0, 7)}</span>
          <span className="min-w-0 flex-1 truncate text-secondary">{commit.subject}</span>
          <span className="shrink-0 text-muted">{commit.author}</span>
        </li>
      ))}
      {list.total > list.commits.length && (
        <li className="text-[12px] text-muted">{t("gitRepos.commits.more", { count: list.total - list.commits.length })}</li>
      )}
    </ul>
  );
}

/**
 * Shows what a push or a pull would do in a clone, and does exactly that
 * once the user confirms: a push never forced, a pull only fast-forwarded to
 * the commit shown. git's own words come back when it refuses.
 */
export function SyncDialog({ repo, mode, onClose, onDone }: Props) {
  const { t } = useTranslation();
  const [push, setPush] = useState<PushPreview | null>(null);
  const [pull, setPull] = useState<PullPreview | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [running, setRunning] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let current = true;
    const load = mode === "push"
      ? api.previewRepoPush(repo).then((result) => current && setPush(result))
      : api.previewRepoPull(repo).then((result) => current && setPull(result));
    load.catch((err: unknown) => {
      if (current) setLoadError(getErrorMessage(err, t("common.error")));
    });
    return () => {
      current = false;
    };
  }, [repo, mode, t]);

  useEffect(() => {
    if (running) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [running, onClose]);

  const preview = mode === "push" ? push : pull;
  const block = preview?.block ?? null;
  const canRun = !!preview && !block && !running;

  const handleRun = async () => {
    if (!canRun) return;
    setRunning(true);
    setError(null);
    try {
      if (mode === "push" && push) {
        const done = await api.pushRepo(repo, push.head);
        toast.success(t("gitRepos.push.done", { count: done.commits.total, branch: done.branch }));
      } else if (pull) {
        const done = await api.pullRepo(repo, pull.head, pull.target);
        toast.success(t("gitRepos.pull.done", { count: done.commits.total }));
      }
      onDone();
    } catch (err: unknown) {
      setError(getErrorMessage(err, t("common.error")));
      setRunning(false);
    }
  };

  const Icon = mode === "push" ? ArrowUpFromLine : ArrowDownToLine;
  const title = t(`gitRepos.${mode}.title`, { repo });

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center">
      <div className="absolute inset-0 bg-black/70 backdrop-blur-sm" onClick={running ? undefined : onClose} />
      <div
        role="dialog"
        aria-label={title}
        className="relative flex max-h-[85vh] w-full max-w-[560px] flex-col rounded-xl border border-border bg-surface p-5 shadow-2xl"
      >
        <div className="mb-3 flex items-center justify-between gap-3">
          <h2 className="flex min-w-0 items-center gap-2 text-[13px] font-semibold text-primary">
            <Icon className="h-4 w-4 shrink-0 text-accent-light" />
            <span className="truncate">{title}</span>
          </h2>
          <button
            onClick={onClose}
            disabled={running}
            aria-label={t("common.cancel")}
            className="rounded-md p-1 text-muted outline-none transition-colors hover:text-secondary"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="min-h-0 flex-1 space-y-3 overflow-y-auto">
          {loadError ? (
            <p className="break-words text-[12px] text-danger">{loadError}</p>
          ) : !preview ? (
            <div className="flex justify-center py-6">
              <Loader2 className="h-4 w-4 animate-spin text-muted" />
            </div>
          ) : (
            <>
              {block && (
                <p data-testid="sync-block" className="break-words text-[12px] text-danger">
                  {t(`gitRepos.${mode}.block.${block.code}`, { ...block })}
                </p>
              )}
              {push && !block && (
                <>
                  <p data-testid="push-target" className="text-[12px] text-secondary">
                    {t("gitRepos.push.to", { remote: shortRemote(push.url), branch: push.branch })}
                  </p>
                  {push.new_branch && <p className="text-[12px] text-amber-600 dark:text-amber-400">{t("gitRepos.push.newBranch")}</p>}
                  <Commits list={push.commits} />
                  <p className="text-[12px] text-muted">{t("gitRepos.push.note")}</p>
                </>
              )}
              {pull && pull.commits.total > 0 && (
                <>
                  <p data-testid="pull-from" className="text-[12px] text-secondary">
                    {t("gitRepos.pull.from", { upstream: pull.upstream, count: pull.commits.total })}
                  </p>
                  <Commits list={pull.commits} />
                  {(pull.skills.length > 0 || pull.other_files > 0) && (
                    <div data-testid="pull-skills">
                      <p className="mb-1 text-[12px] text-muted">{t("gitRepos.pull.skills")}</p>
                      <ul className="space-y-0.5">
                        {pull.skills.map((skill) => (
                          <li key={skill.path} className="flex items-baseline gap-2 text-[12px]" title={skill.path}>
                            <span className={`w-8 shrink-0 ${KIND_TONE[skill.kind]}`}>{t(`gitRepos.pull.kind.${skill.kind}`)}</span>
                            <span className="text-secondary">{skill.name}</span>
                          </li>
                        ))}
                      </ul>
                      {pull.other_files > 0 && (
                        <p className="mt-1 text-[12px] text-muted">{t("gitRepos.pull.otherFiles", { count: pull.other_files })}</p>
                      )}
                    </div>
                  )}
                  {!block && <p className="text-[12px] text-muted">{t("gitRepos.pull.note")}</p>}
                </>
              )}
              {error && <p data-testid="sync-error" className="whitespace-pre-wrap break-words text-[12px] text-danger">{error}</p>}
            </>
          )}
        </div>

        <div className="flex justify-end gap-2 pt-4">
          <button
            onClick={onClose}
            disabled={running}
            className="rounded-lg px-3 py-1.5 text-[13px] font-medium text-tertiary outline-none transition-colors hover:bg-surface-hover hover:text-secondary"
          >
            {t("common.cancel")}
          </button>
          <button
            onClick={handleRun}
            disabled={!canRun}
            className="rounded-lg border border-accent-border bg-accent-dark px-3 py-1.5 text-[13px] font-medium text-white outline-none transition-colors hover:bg-accent disabled:cursor-not-allowed disabled:opacity-50"
          >
            {running
              ? t(`gitRepos.${mode}.running`)
              : mode === "push"
                ? t("gitRepos.push.submit", { count: push?.commits.total ?? 0 })
                : t("gitRepos.pull.submit")}
          </button>
        </div>
      </div>
    </div>
  );
}

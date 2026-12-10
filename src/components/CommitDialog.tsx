import { useEffect, useMemo, useState } from "react";
import { AlertTriangle, ChevronDown, ChevronRight, GitCommitHorizontal, Loader2, X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import * as api from "../lib/tauri";
import type { CommitBlock, CommitGroup, CommitPreview, SecretHit } from "../lib/tauri";
import { getErrorMessage } from "../lib/error";
import { cn } from "../utils";
import { SkillSourceDiffViewer } from "./SkillSourceDiffViewer";

interface Props {
  /** The clone, relative to the library's skills folder. */
  repo: string;
  onClose: () => void;
  onCommitted: () => void;
}

type T = (key: string, values?: Record<string, unknown>) => string;

const OTHER = "\0other";
const groupKey = (group: CommitGroup) => group.skill_id ?? OTHER;

function blockText(t: T, block: CommitBlock) {
  return t(`gitRepos.commit.block.${block.code}`, { ...block });
}

/** Files the check could not read, as opposed to text that looks like a secret. */
const notChecked = (hit: SecretHit) => hit.kind === "binary" || hit.kind === "too_large";

/**
 * Commits the changes of a clone the user picks, by skill or file. Before
 * committing, the backend checks what the picked files add for things that
 * look like secrets; a hit blocks the commit until the file is unpicked or
 * changed, or the user says it is not a secret (for this commit only).
 * Nothing is pushed.
 */
export function CommitDialog({ repo, onClose, onCommitted }: Props) {
  const { t } = useTranslation();
  const [preview, setPreview] = useState<CommitPreview | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [open, setOpen] = useState<Set<string>>(new Set());
  const [diffOf, setDiffOf] = useState<string | null>(null);
  const [message, setMessage] = useState("");
  const [hits, setHits] = useState<SecretHit[]>([]);
  const [allowed, setAllowed] = useState<Set<string>>(new Set());
  const [committing, setCommitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let current = true;
    api.previewRepoCommit(repo)
      .then((result) => {
        if (!current) return;
        setPreview(result);
        setPicked(new Set(result.groups.flatMap((group) => group.entries.map((entry) => entry.relative_path))));
      })
      .catch((err: unknown) => {
        if (current) setLoadError(getErrorMessage(err, t("common.error")));
      });
    return () => {
      current = false;
    };
  }, [repo, t]);

  useEffect(() => {
    if (committing) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [committing, onClose]);

  // A hit in a file no longer picked does not matter.
  const shownHits = useMemo(() => hits.filter((hit) => picked.has(hit.path)), [hits, picked]);
  const canCommit = !!preview && picked.size > 0 && message.trim() !== "" && !committing;

  const toggleSet = (set: Set<string>, keys: string[], on: boolean) => {
    const next = new Set(set);
    for (const key of keys) {
      if (on) next.add(key);
      else next.delete(key);
    }
    return next;
  };

  const handleCommit = async () => {
    if (!canCommit) return;
    setCommitting(true);
    setError(null);
    try {
      const outcome = await api.commitRepoChanges(repo, [...picked].sort(), message, [...allowed]);
      if (outcome.result === "blocked") {
        setHits(outcome.hits);
        setCommitting(false);
        return;
      }
      toast.success(t("gitRepos.commit.committed", { commit: outcome.commit, count: outcome.files }));
      onCommitted();
    } catch (err: unknown) {
      setError(getErrorMessage(err, t("common.error")));
      setCommitting(false);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center">
      <div className="absolute inset-0 bg-black/70 backdrop-blur-sm" onClick={committing ? undefined : onClose} />
      <div
        role="dialog"
        aria-label={t("gitRepos.commit.title", { repo })}
        className="relative flex max-h-[85vh] w-full max-w-[760px] flex-col rounded-xl border border-border bg-surface p-5 shadow-2xl"
      >
        <div className="mb-3 flex items-center justify-between gap-3">
          <h2 className="flex min-w-0 items-center gap-2 text-[13px] font-semibold text-primary">
            <GitCommitHorizontal className="h-4 w-4 shrink-0 text-accent-light" />
            <span className="truncate">{t("gitRepos.commit.title", { repo })}</span>
            {preview?.branch && <span className="shrink-0 font-mono text-[12px] font-normal text-muted">{preview.branch}</span>}
          </h2>
          <button
            onClick={onClose}
            disabled={committing}
            aria-label={t("common.cancel")}
            className="rounded-md p-1 text-muted outline-none transition-colors hover:text-secondary"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="min-h-0 flex-1 space-y-3 overflow-y-auto">
          {loadError ? (
            <p className="text-[12px] text-danger">{loadError}</p>
          ) : !preview ? (
            <div className="flex justify-center py-6">
              <Loader2 className="h-4 w-4 animate-spin text-muted" />
            </div>
          ) : preview.block ? (
            <p data-testid="commit-block" className="break-words text-[12px] text-danger">{blockText(t, preview.block)}</p>
          ) : (
            <>
              {preview.trial && <p className="text-[12px] text-sky-700 dark:text-sky-300">{t("gitRepos.commit.trialNote")}</p>}
              <ul data-testid="commit-groups" className="divide-y divide-border-faint rounded-lg border border-border-subtle">
                {preview.groups.map((group) => {
                  const key = groupKey(group);
                  const paths = group.entries.map((entry) => entry.relative_path);
                  const pickedCount = paths.filter((path) => picked.has(path)).length;
                  const isOpen = open.has(key);
                  return (
                    <li key={key} data-testid={`commit-group:${group.name ?? "other"}`} className="px-3 py-2">
                      <div className="flex items-center gap-2">
                        <button
                          type="button"
                          aria-label={group.name ?? t("gitRepos.commit.other")}
                          aria-expanded={isOpen}
                          onClick={() => setOpen((current) => toggleSet(current, [key], !current.has(key)))}
                          className="rounded-md p-0.5 text-muted hover:text-secondary"
                        >
                          {isOpen ? <ChevronDown className="h-3.5 w-3.5" /> : <ChevronRight className="h-3.5 w-3.5" />}
                        </button>
                        <input
                          type="checkbox"
                          aria-label={group.name ?? t("gitRepos.commit.other")}
                          checked={pickedCount === paths.length}
                          ref={(el) => {
                            if (el) el.indeterminate = pickedCount > 0 && pickedCount < paths.length;
                          }}
                          disabled={committing}
                          onChange={(e) => setPicked((current) => toggleSet(current, paths, e.target.checked))}
                        />
                        <span className="min-w-0 truncate text-[13px] font-medium text-secondary" title={group.path ?? undefined}>
                          {group.name ?? t("gitRepos.commit.other")}
                        </span>
                        <span className="shrink-0 text-[12px] text-muted">{t("gitRepos.commit.files", { count: paths.length })}</span>
                        <span className="flex-1" />
                        <button
                          type="button"
                          onClick={() => setDiffOf((current) => (current === key ? null : key))}
                          className="shrink-0 rounded-md px-2 py-0.5 text-[12px] text-muted hover:bg-surface-hover hover:text-secondary"
                        >
                          {diffOf === key ? t("gitRepos.commit.hideDiff") : t("gitRepos.commit.diff")}
                        </button>
                      </div>
                      {isOpen && (
                        <ul className="mt-1 space-y-0.5 pl-[46px]">
                          {group.entries.map((entry) => (
                            <li key={entry.relative_path} className="flex items-center gap-2 text-[12px]">
                              <input
                                type="checkbox"
                                aria-label={entry.relative_path}
                                checked={picked.has(entry.relative_path)}
                                disabled={committing}
                                onChange={(e) =>
                                  setPicked((current) => toggleSet(current, [entry.relative_path], e.target.checked))
                                }
                              />
                              <span className="w-8 shrink-0 text-muted">{t(`mySkills.sourceDiff.status.${entry.status}`)}</span>
                              <span className="min-w-0 truncate font-mono text-secondary">{entry.relative_path}</span>
                            </li>
                          ))}
                        </ul>
                      )}
                      {diffOf === key && (
                        <SkillSourceDiffViewer
                          className="mt-2"
                          entries={group.entries}
                          originalSide={t("gitRepos.commit.sideLastCommit")}
                          updatedSide={t("gitRepos.commit.sideMine")}
                        />
                      )}
                    </li>
                  );
                })}
              </ul>

              <label className="block">
                <span className="mb-1 block text-[12px] text-muted">{t("gitRepos.commit.message")}</span>
                <textarea
                  value={message}
                  onChange={(e) => setMessage(e.target.value)}
                  placeholder={t("gitRepos.commit.messagePlaceholder")}
                  disabled={committing}
                  rows={3}
                  className="app-input w-full resize-y bg-background py-2"
                />
              </label>

              {shownHits.length > 0 && (
                <div data-testid="commit-hits" className="space-y-1.5 rounded-lg border border-red-500/30 bg-red-500/5 p-3">
                  <p className="flex items-center gap-1.5 text-[12px] font-medium text-danger">
                    <AlertTriangle className="h-3.5 w-3.5" />
                    {t("gitRepos.commit.blockedTitle")}
                  </p>
                  <p className="text-[12px] text-muted">{t("gitRepos.commit.blockedHint")}</p>
                  <ul className="space-y-1">
                    {shownHits.map((hit) => {
                      const ok = allowed.has(hit.id);
                      return (
                        <li key={hit.id} className="flex items-center gap-2 text-[12px]">
                          <span className="min-w-0 flex-1 truncate">
                            <span className="font-mono text-secondary">{hit.path}</span>
                            {hit.line > 0 && <span className="text-muted"> · {t("gitRepos.commit.line", { line: hit.line })}</span>}
                            <span className="text-muted"> · {t(`gitRepos.commit.kind.${hit.kind}`)}</span>
                            {hit.masked && <span className="font-mono text-muted"> · {hit.masked}</span>}
                          </span>
                          <button
                            type="button"
                            aria-pressed={ok}
                            disabled={committing}
                            onClick={() => setAllowed((current) => toggleSet(current, [hit.id], !ok))}
                            className={cn(
                              "shrink-0 rounded-md border border-border-subtle px-2 py-0.5 text-[12px]",
                              ok ? "bg-surface-hover text-muted" : "text-secondary hover:bg-surface-hover"
                            )}
                          >
                            {ok
                              ? t("gitRepos.commit.allowed")
                              : notChecked(hit)
                                ? t("gitRepos.commit.commitAnyway")
                                : t("gitRepos.commit.notSecret")}
                          </button>
                        </li>
                      );
                    })}
                  </ul>
                </div>
              )}

              {error && <p data-testid="commit-error" className="whitespace-pre-wrap break-words text-[12px] text-danger">{error}</p>}
            </>
          )}
        </div>

        <div className="flex justify-end gap-2 pt-4">
          <button
            onClick={onClose}
            disabled={committing}
            className="rounded-lg px-3 py-1.5 text-[13px] font-medium text-tertiary outline-none transition-colors hover:bg-surface-hover hover:text-secondary"
          >
            {t("common.cancel")}
          </button>
          <button
            onClick={handleCommit}
            disabled={!canCommit}
            className="rounded-lg border border-accent-border bg-accent-dark px-3 py-1.5 text-[13px] font-medium text-white outline-none transition-colors hover:bg-accent disabled:cursor-not-allowed disabled:opacity-50"
          >
            {committing ? t("gitRepos.commit.committing") : t("gitRepos.commit.submit", { count: picked.size })}
          </button>
        </div>
      </div>
    </div>
  );
}

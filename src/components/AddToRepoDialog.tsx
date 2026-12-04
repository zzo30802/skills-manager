import { useEffect, useMemo, useState } from "react";
import { AlertTriangle, ChevronDown, GitBranch, Loader2, Square, SquareCheck, X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { cn } from "../utils";
import { AgentIcon } from "./AgentIcon";
import * as api from "../lib/tauri";
import type { AddToRepoPreview, AddToRepoRefusal, AddToRepoResult, ProjectAgentTarget } from "../lib/tauri";
import { getErrorMessage } from "../lib/error";

interface Props {
  projectId: string;
  /** The skill's folder name in the project. */
  skillRelativePath: string;
  /** The project's agents, to offer links for more of them. */
  agents: ProjectAgentTarget[];
  onClose: () => void;
  onAdded: (result: AddToRepoResult, repo: string) => void;
}

function refusalText(t: (key: string) => string, refusal: AddToRepoRefusal) {
  return t(`project.addToRepo.refusal.${refusal.code}`);
}

/**
 * Moves a skill that exists only in this project into a clone in the library
 * and leaves a link where it was. The app does not commit it.
 */
export function AddToRepoDialog({ projectId, skillRelativePath, agents, onClose, onAdded }: Props) {
  const { t } = useTranslation();
  const [preview, setPreview] = useState<AddToRepoPreview | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [repo, setRepo] = useState("");
  const [folder, setFolder] = useState("");
  const [extra, setExtra] = useState<Set<string>>(new Set());
  const [adding, setAdding] = useState(false);

  useEffect(() => {
    let current = true;
    api.previewAddToRepo(projectId, skillRelativePath)
      .then((result) => {
        if (!current) return;
        setPreview(result);
        const first = result.targets.find((target) => !target.whole_repo_skill);
        if (first) {
          setRepo(first.repo);
          setFolder(first.folders[0] ?? "");
        }
      })
      .catch((error: unknown) => {
        if (current) setLoadError(getErrorMessage(error, t("common.error")));
      });
    return () => {
      current = false;
    };
  }, [projectId, skillRelativePath, t]);

  useEffect(() => {
    if (adding) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [adding, onClose]);

  const repos = useMemo(
    () => preview?.targets.filter((target) => !target.whole_repo_skill) ?? [],
    [preview]
  );
  const target = repos.find((item) => item.repo === repo);
  const held = useMemo(() => new Set(preview?.agents ?? []), [preview]);
  const agentRows = agents.filter(
    (agent) => held.has(agent.key) || (agent.installed && agent.enabled)
  );
  const taken = !!target && target.taken.includes(folder);
  const destination = preview && target
    ? [target.repo, folder, preview.name].filter(Boolean).join("/")
    : "";
  const canAdd = !!preview && !preview.refusal && !!target && !taken && !adding;

  const chooseRepo = (next: string) => {
    setRepo(next);
    setFolder(repos.find((item) => item.repo === next)?.folders[0] ?? "");
  };

  const toggleAgent = (key: string) => {
    setExtra((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const handleAdd = async () => {
    if (!canAdd || !target) return;
    setAdding(true);
    try {
      const result = await api.addProjectSkillToRepo(
        projectId,
        skillRelativePath,
        target.repo,
        folder,
        [...held, ...extra]
      );
      onAdded(result, target.repo);
    } catch (error: unknown) {
      toast.error(getErrorMessage(error, t("common.error")));
      setAdding(false);
    }
  };

  const selectClass =
    "app-input h-[34px] w-full cursor-pointer appearance-none bg-background pr-8 dark:[color-scheme:dark]";

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center">
      <div className="absolute inset-0 bg-black/70 backdrop-blur-sm" onClick={adding ? undefined : onClose} />
      <div
        role="dialog"
        aria-label={t("project.addToRepo.title")}
        className="relative w-full max-w-[440px] rounded-xl border border-border bg-surface p-5 shadow-2xl"
      >
        <div className="mb-4 flex items-center justify-between">
          <h2 className="flex min-w-0 items-center gap-2 text-[13px] font-semibold text-primary">
            <GitBranch className="h-4 w-4 shrink-0 text-accent-light" />
            <span className="truncate">
              {t("project.addToRepo.title")}
              {preview && <span className="font-normal text-muted"> · {preview.name}</span>}
            </span>
          </h2>
          <button
            onClick={onClose}
            disabled={adding}
            aria-label={t("common.cancel")}
            className="rounded-md p-1 text-muted outline-none transition-colors hover:text-secondary"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {loadError ? (
          <p className="text-[12px] text-danger">{loadError}</p>
        ) : !preview ? (
          <div className="flex justify-center py-6">
            <Loader2 className="h-4 w-4 animate-spin text-muted" />
          </div>
        ) : preview.refusal ? (
          <p data-testid="add-to-repo-refusal" className="flex items-start gap-2 text-[12px] text-danger">
            <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
            {refusalText(t, preview.refusal)}
          </p>
        ) : repos.length === 0 ? (
          <p className="text-[12px] text-muted">{t("project.addToRepo.noRepos")}</p>
        ) : (
          <div className="space-y-3">
            <label className="block">
              <span className="mb-1 block text-[12px] text-muted">{t("project.addToRepo.repo")}</span>
              <div className="relative">
                <select
                  value={repo}
                  onChange={(e) => chooseRepo(e.target.value)}
                  disabled={adding}
                  className={selectClass}
                >
                  {repos.map((item) => (
                    <option key={item.repo} value={item.repo}>{item.repo}</option>
                  ))}
                </select>
                <ChevronDown className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
              </div>
            </label>

            {target && target.folders.length > 1 && (
              <label className="block">
                <span className="mb-1 block text-[12px] text-muted">{t("project.addToRepo.folder")}</span>
                <div className="relative">
                  <select
                    value={folder}
                    onChange={(e) => setFolder(e.target.value)}
                    disabled={adding}
                    className={selectClass}
                  >
                    {target.folders.map((item) => (
                      <option key={item} value={item}>
                        {item || t("project.addToRepo.root")}
                      </option>
                    ))}
                  </select>
                  <ChevronDown className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
                </div>
              </label>
            )}

            <p className="text-[12px] text-muted">
              {t("project.addToRepo.destination")}{" "}
              <span data-testid="add-to-repo-destination" className="font-mono text-secondary">{destination}</span>
            </p>
            {taken && (
              <p className="text-[12px] text-danger">{t("project.addToRepo.taken")}</p>
            )}

            <div>
              <span className="mb-1 block text-[12px] text-muted">{t("project.addToRepo.agents")}</span>
              <div className="grid gap-1.5 md:grid-cols-2">
                {agentRows.map((agent) => {
                  const locked = held.has(agent.key);
                  const checked = locked || extra.has(agent.key);
                  return (
                    <button
                      key={agent.key}
                      type="button"
                      onClick={() => toggleAgent(agent.key)}
                      disabled={locked || adding}
                      aria-pressed={checked}
                      className={cn(
                        "flex w-full items-center gap-2 rounded-md border px-2 py-1.5 text-left text-[12px] transition-colors",
                        checked ? "border-border bg-surface" : "border-border-subtle bg-bg-secondary",
                        locked ? "cursor-default" : "hover:bg-surface-hover"
                      )}
                    >
                      <span className="shrink-0">
                        {checked
                          ? <SquareCheck className="h-3.5 w-3.5 text-accent" />
                          : <Square className="h-3.5 w-3.5 text-faint" />}
                      </span>
                      <AgentIcon
                        agentKey={agent.key}
                        displayName={agent.display_name}
                        className="h-5 w-5 rounded-[4px]"
                      />
                      <span className="min-w-0 flex-1 truncate font-medium text-secondary">
                        {agent.display_name}
                      </span>
                    </button>
                  );
                })}
              </div>
            </div>

            {preview.tracked_by_project.length > 0 && (
              <p
                data-testid="add-to-repo-tracked"
                className="flex items-start gap-2 text-[12px] text-amber-700 dark:text-amber-300"
              >
                <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0" />
                {t("project.addToRepo.tracked")}
              </p>
            )}
          </div>
        )}

        <div className="flex justify-end gap-2 pt-5">
          <button
            onClick={onClose}
            disabled={adding}
            className="rounded-lg px-3 py-1.5 text-[13px] font-medium text-tertiary outline-none transition-colors hover:bg-surface-hover hover:text-secondary"
          >
            {t("common.cancel")}
          </button>
          <button
            onClick={handleAdd}
            disabled={!canAdd}
            className="rounded-lg border border-accent-border bg-accent-dark px-3 py-1.5 text-[13px] font-medium text-white outline-none transition-colors hover:bg-accent disabled:cursor-not-allowed disabled:opacity-50"
          >
            {adding ? t("common.loading") : t("project.addToRepo.add")}
          </button>
        </div>
      </div>
    </div>
  );
}

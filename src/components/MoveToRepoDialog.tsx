import { useEffect, useMemo, useState } from "react";
import { AlertTriangle, ChevronDown, FolderInput, Loader2, X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import * as api from "../lib/tauri";
import type { FolderProblem, MoveFolderCheck, MoveRefusal, MoveToRepoPreview } from "../lib/tauri";
import { getErrorMessage } from "../lib/error";

interface Props {
  /** Git repo skills to move, from one or more trial clones. */
  skillIds: string[];
  onClose: () => void;
  onMoved: () => void;
}

/** The folder select's value for "type a new folder". */
const NEW_FOLDER = "\0new";

type T = (key: string, values?: Record<string, unknown>) => string;

function refusalText(t: T, refusal: MoveRefusal) {
  return t(`mySkills.moveToRepo.refusal.${refusal.code}`, { ...refusal });
}

function problemText(t: T, problem: FolderProblem) {
  const values = problem.code === "outside_standard"
    ? { dirs: problem.dirs.map((dir) => `${dir}/`).join(", ") }
    : { ...problem };
  return t(`mySkills.moveToRepo.problem.${problem.code}`, values);
}

/**
 * Copies skills from a trial clone into one of the user's clones, records
 * where they came from, and points their deployments at the copy. The trial
 * clone is not changed; the app does not commit.
 */
export function MoveToRepoDialog({ skillIds, onClose, onMoved }: Props) {
  const { t } = useTranslation();
  const [preview, setPreview] = useState<MoveToRepoPreview | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [repo, setRepo] = useState("");
  const [choice, setChoice] = useState("");
  const [newFolder, setNewFolder] = useState("");
  const [checked, setChecked] = useState<{ key: string; check: MoveFolderCheck | null } | null>(null);
  const [moving, setMoving] = useState(false);

  useEffect(() => {
    let current = true;
    api.previewMoveToRepo(skillIds)
      .then((result) => {
        if (!current) return;
        setPreview(result);
        const first = result.targets[0];
        if (first) {
          setRepo(first.repo);
          setChoice(first.folders[0] ?? NEW_FOLDER);
        }
      })
      .catch((error: unknown) => {
        if (current) setLoadError(getErrorMessage(error, t("common.error")));
      });
    return () => {
      current = false;
    };
  }, [skillIds, t]);

  useEffect(() => {
    if (moving) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [moving, onClose]);

  const movable = useMemo(
    () => preview?.skills.filter((skill) => !skill.refusal) ?? [],
    [preview]
  );
  const movableIds = useMemo(() => movable.map((skill) => skill.id), [movable]);
  const target = preview?.targets.find((item) => item.repo === repo);
  const folder = choice === NEW_FOLDER ? newFolder.trim() : choice;
  const checkKey = `${repo}\0${folder}\0${movableIds.join(",")}`;
  const typing = choice === NEW_FOLDER;

  useEffect(() => {
    if (!target || movableIds.length === 0 || (typing && !folder)) return;
    let current = true;
    api.checkMoveFolder(movableIds, target.repo, folder)
      .then((check) => {
        if (current) setChecked({ key: checkKey, check });
      })
      .catch(() => {
        if (current) setChecked({ key: checkKey, check: null });
      });
    return () => {
      current = false;
    };
  }, [checkKey, target, movableIds, folder, typing]);

  const check = checked?.key === checkKey ? checked.check : undefined;
  const folderOk = !!check && !check.problem && check.taken.length === 0;
  const canMove = movable.length > 0 && !!target && folderOk && !moving;
  const destination = target
    ? [target.repo, folder, movable.length === 1 ? movable[0].name : ""].filter(Boolean).join("/")
      + (movable.length === 1 ? "" : "/")
    : "";

  const chooseRepo = (next: string) => {
    setRepo(next);
    setChoice(preview?.targets.find((item) => item.repo === next)?.folders[0] ?? NEW_FOLDER);
  };

  const handleMove = async () => {
    if (!canMove || !target) return;
    setMoving(true);
    try {
      const result = await api.moveSkillsToRepo(movableIds, target.repo, folder);
      toast.success(t("mySkills.moveToRepo.moved", { repo: target.repo, count: result.moved.length }));
      onMoved();
    } catch (error: unknown) {
      toast.error(getErrorMessage(error, t("common.error")));
      setMoving(false);
    }
  };

  const selectClass =
    "app-input h-[34px] w-full cursor-pointer appearance-none bg-background pr-8 dark:[color-scheme:dark]";

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center">
      <div className="absolute inset-0 bg-black/70 backdrop-blur-sm" onClick={moving ? undefined : onClose} />
      <div
        role="dialog"
        aria-label={t("mySkills.moveToRepo.title")}
        className="relative w-full max-w-[460px] rounded-xl border border-border bg-surface p-5 shadow-2xl"
      >
        <div className="mb-4 flex items-center justify-between">
          <h2 className="flex min-w-0 items-center gap-2 text-[13px] font-semibold text-primary">
            <FolderInput className="h-4 w-4 shrink-0 text-accent-light" />
            <span className="truncate">{t("mySkills.moveToRepo.title")}</span>
          </h2>
          <button
            onClick={onClose}
            disabled={moving}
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
        ) : (
          <div className="space-y-3">
            <ul data-testid="move-skills" className="max-h-[160px] space-y-1 overflow-y-auto">
              {preview.skills.map((skill) => (
                <li key={skill.id} className="text-[12px]">
                  <span className="font-medium text-secondary">{skill.name}</span>
                  {skill.repo && <span className="text-muted"> · {skill.repo}</span>}
                  {skill.refusal && (
                    <span className="mt-0.5 flex items-start gap-1.5 text-danger">
                      <AlertTriangle className="mt-0.5 h-3 w-3 shrink-0" />
                      {refusalText(t, skill.refusal)}
                    </span>
                  )}
                </li>
              ))}
            </ul>

            {movable.length === 0 ? null : preview.targets.length === 0 ? (
              <p className="text-[12px] text-muted">{t("mySkills.moveToRepo.noTargets")}</p>
            ) : (
              <>
                <label className="block">
                  <span className="mb-1 block text-[12px] text-muted">{t("mySkills.moveToRepo.repo")}</span>
                  <div className="relative">
                    <select
                      value={repo}
                      onChange={(e) => chooseRepo(e.target.value)}
                      disabled={moving}
                      className={selectClass}
                    >
                      {preview.targets.map((item) => (
                        <option key={item.repo} value={item.repo}>{item.repo}</option>
                      ))}
                    </select>
                    <ChevronDown className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
                  </div>
                </label>

                <label className="block">
                  <span className="mb-1 block text-[12px] text-muted">{t("mySkills.moveToRepo.folder")}</span>
                  <div className="relative">
                    <select
                      value={choice}
                      onChange={(e) => setChoice(e.target.value)}
                      disabled={moving}
                      className={selectClass}
                    >
                      {target?.folders.map((item) => (
                        <option key={item} value={item}>
                          {item || t("mySkills.moveToRepo.root")}
                        </option>
                      ))}
                      <option value={NEW_FOLDER}>{t("mySkills.moveToRepo.newFolder")}</option>
                    </select>
                    <ChevronDown className="pointer-events-none absolute right-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
                  </div>
                </label>
                {typing && (
                  <input
                    aria-label={t("mySkills.moveToRepo.newFolder")}
                    value={newFolder}
                    onChange={(e) => setNewFolder(e.target.value)}
                    placeholder={t("mySkills.moveToRepo.newFolderPlaceholder")}
                    disabled={moving}
                    autoFocus
                    className="app-input h-[34px] w-full bg-background font-mono"
                  />
                )}

                <p className="text-[12px] text-muted">
                  {t("mySkills.moveToRepo.destination")}{" "}
                  <span data-testid="move-destination" className="font-mono text-secondary">{destination}</span>
                </p>
                {check?.problem && (
                  <p data-testid="move-folder-problem" className="text-[12px] text-danger">
                    {problemText(t, check.problem)}
                  </p>
                )}
                {check && check.taken.length > 0 && (
                  <p data-testid="move-folder-taken" className="text-[12px] text-danger">
                    {t("mySkills.moveToRepo.taken", { names: check.taken.join(", ") })}
                  </p>
                )}
                <p className="text-[12px] text-muted">{t("mySkills.moveToRepo.note", { repo: target?.repo ?? "" })}</p>
              </>
            )}
          </div>
        )}

        <div className="flex justify-end gap-2 pt-5">
          <button
            onClick={onClose}
            disabled={moving}
            className="rounded-lg px-3 py-1.5 text-[13px] font-medium text-tertiary outline-none transition-colors hover:bg-surface-hover hover:text-secondary"
          >
            {t("common.cancel")}
          </button>
          <button
            onClick={handleMove}
            disabled={!canMove}
            className="rounded-lg border border-accent-border bg-accent-dark px-3 py-1.5 text-[13px] font-medium text-white outline-none transition-colors hover:bg-accent disabled:cursor-not-allowed disabled:opacity-50"
          >
            {moving ? t("common.loading") : t("mySkills.moveToRepo.move", { count: movable.length })}
          </button>
        </div>
      </div>
    </div>
  );
}

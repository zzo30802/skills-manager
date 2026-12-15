import { AlertTriangle, NotebookPen } from "lucide-react";
import { useTranslation } from "react-i18next";
import { DetailPaper } from "./DetailPaper";
import { SkillMarkdown } from "./SkillMarkdown";
import { cn } from "../utils";
import { noteSummary } from "../lib/skillNote";
import type { ManagedSkill } from "../lib/tauri";

interface Props {
  note: string | null;
  updatedAt: number | null;
  /** The skill changed after the note was written. */
  stale: boolean;
  /** The editor's text; null while the note is only shown. */
  draft: string | null;
  saving: boolean;
  /** Unset: the note can be read, not edited. */
  editable: boolean;
  onDraftChange: (value: string) => void;
  onEdit: () => void;
  onCancel: () => void;
  onSave: () => void;
  onConfirm: () => void;
}

/** The 「筆記」 tab: the user's own note on a skill, in their words. */
export function SkillNote({
  note,
  updatedAt,
  stale,
  draft,
  saving,
  editable,
  onDraftChange,
  onEdit,
  onCancel,
  onSave,
  onConfirm,
}: Props) {
  const { t } = useTranslation();

  if (draft !== null) {
    return (
      <DetailPaper className="px-5 py-5">
        <textarea
          aria-label={t("mySkills.note.tab")}
          autoFocus
          value={draft}
          placeholder={t("mySkills.note.placeholder")}
          onChange={(e) => onDraftChange(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && (e.metaKey || e.ctrlKey) && !e.nativeEvent.isComposing) {
              e.preventDefault();
              onSave();
            }
          }}
          className="app-input h-auto min-h-[280px] w-full resize-y py-2.5 leading-[20px]"
        />
        <div className="mt-3 flex items-center justify-between gap-3">
          <span className="text-[12px] text-faint">{t("mySkills.note.saveHint")}</span>
          <div className="flex gap-2">
            <button type="button" className="app-button-secondary py-1.5" onClick={onCancel} disabled={saving}>
              {t("common.cancel")}
            </button>
            <button type="button" className="app-button-primary py-1.5" onClick={onSave} disabled={saving}>
              {t("common.save")}
            </button>
          </div>
        </div>
      </DetailPaper>
    );
  }

  if (!note) {
    return (
      <DetailPaper>
        <div className="flex flex-col items-center gap-2 py-12 text-center">
          <NotebookPen className="h-5 w-5 text-faint" />
          <p className="text-[13px] text-muted">{t("mySkills.note.empty")}</p>
          {editable && (
            <button type="button" className="app-button-secondary mt-2 py-1.5" onClick={onEdit}>
              {t("mySkills.note.write")}
            </button>
          )}
        </div>
      </DetailPaper>
    );
  }

  return (
    <div className="space-y-3">
      {stale && (
        <div
          role="status"
          className="flex items-center gap-2 rounded-md border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-[12px] text-amber-600 dark:text-amber-400"
        >
          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
          <span className="min-w-0 flex-1">{t("mySkills.note.stale")}</span>
          {editable && (
            <button type="button" className="shrink-0 font-medium underline-offset-2 hover:underline" onClick={onConfirm}>
              {t("mySkills.note.stillRight")}
            </button>
          )}
        </div>
      )}
      <DetailPaper>
        <SkillMarkdown content={note} />
      </DetailPaper>
      <div className="flex items-center justify-between gap-3 text-[12px] text-muted">
        <span>
          {updatedAt !== null && t("mySkills.note.updated", { time: new Date(updatedAt).toLocaleString() })}
        </span>
        {editable && (
          <button type="button" className="app-button-secondary py-1.5" onClick={onEdit}>
            {t("mySkills.note.edit")}
          </button>
        )}
      </div>
    </div>
  );
}

/**
 * A card's or list row's one line about the skill: the first line of the
 * user's note when there is one, else the author's description.
 */
export function SkillSummaryLine({ skill, className }: { skill: ManagedSkill; className?: string }) {
  const { t } = useTranslation();
  const summary = noteSummary(skill.note);
  if (!summary) return <p className={cn("truncate", className)}>{skill.description || "—"}</p>;
  const stale = !!skill.note_stale;
  return (
    <p
      className={cn("flex min-w-0 items-center gap-1", className)}
      title={stale ? t("mySkills.note.stale") : skill.description ?? undefined}
    >
      <NotebookPen
        data-testid={stale ? "note-stale" : "note"}
        className={cn("h-3.5 w-3.5 shrink-0", stale ? "text-amber-500" : "text-faint")}
      />
      <span className="min-w-0 truncate">{summary}</span>
    </p>
  );
}

import { useState } from "react";
import { useTranslation } from "react-i18next";
import { ChevronDown, ChevronRight } from "lucide-react";

/**
 * The skill folders a Git install leaves out because the repo has skills in
 * its standard folders (§5.9), folded until asked. Nothing when none.
 */
export function GitPreviewSkipped({ skipped }: { skipped: string[] }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  if (skipped.length === 0) return null;
  return (
    <div className="mb-3">
      <button
        type="button"
        className="inline-flex items-center gap-1 text-[12px] text-secondary hover:text-primary"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
      >
        {open ? <ChevronDown className="h-3 w-3" /> : <ChevronRight className="h-3 w-3" />}
        {t("install.gitPreview.skipped", { count: skipped.length })}
      </button>
      {open && (
        <div className="mt-1.5 space-y-1" data-testid="git-preview-skipped">
          <p className="text-[12px] text-muted">{t("install.gitPreview.skippedHint")}</p>
          {skipped.map((path) => (
            <p key={path} className="break-all font-mono text-[12px] text-secondary">
              {path}
            </p>
          ))}
        </div>
      )}
    </div>
  );
}

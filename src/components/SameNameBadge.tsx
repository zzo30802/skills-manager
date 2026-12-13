import { useState, type MouseEvent } from "react";
import { createPortal } from "react-dom";
import { useTranslation } from "react-i18next";
import { cn } from "../utils";

export interface SameNameOther {
  id: string;
  /** Where it sits, e.g. `superpowers/skills/test-driven-development`. */
  place: string;
  inPreset: boolean;
}

interface Props {
  label: string;
  className: string;
  title?: string;
  others: SameNameOther[];
  onOpen: (id: string) => void;
}

/**
 * A status badge for a skill that shares its agent folder with others. Click
 * it to list them; click one to open it. The list is portalled to the body so
 * a sortable card's own stacking context cannot cover it.
 */
export function SameNameBadge({ label, className, title, others, onOpen }: Props) {
  const { t } = useTranslation();
  const [at, setAt] = useState<{ top: number; left: number } | null>(null);

  const toggle = (e: MouseEvent<HTMLButtonElement>) => {
    e.stopPropagation();
    if (at) {
      setAt(null);
      return;
    }
    const rect = e.currentTarget.getBoundingClientRect();
    setAt({ top: rect.bottom + 4, left: rect.left });
  };

  return (
    <>
      <button
        type="button"
        aria-expanded={at !== null}
        onClick={toggle}
        className={cn("rounded-full px-2 py-0.5 font-medium transition-opacity hover:opacity-80", className)}
        title={title}
      >
        {label}
      </button>
      {at &&
        createPortal(
          <>
            <div
              className="fixed inset-0 z-40"
              onClick={(e) => {
                e.stopPropagation();
                setAt(null);
              }}
            />
            <div
              role="menu"
              className="fixed z-50 min-w-[240px] max-w-[420px] overflow-hidden rounded-lg border border-border bg-surface py-1 shadow-2xl"
              style={{ top: at.top, left: at.left }}
            >
              {others.map((other) => (
                <button
                  key={other.id}
                  type="button"
                  role="menuitem"
                  onClick={(e) => {
                    e.stopPropagation();
                    setAt(null);
                    onOpen(other.id);
                  }}
                  className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[13px] text-secondary transition-colors hover:bg-surface-hover"
                >
                  <span className="min-w-0 flex-1 truncate" title={other.place}>
                    {other.place}
                  </span>
                  {other.inPreset && (
                    <span className="shrink-0 text-[12px] text-muted">
                      {t("mySkills.repo.sameNameInPreset")}
                    </span>
                  )}
                </button>
              ))}
            </div>
          </>,
          document.body
        )}
    </>
  );
}

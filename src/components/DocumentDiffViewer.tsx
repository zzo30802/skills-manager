import { useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { MergeView } from "@codemirror/merge";
import { EditorState } from "@codemirror/state";
import { EditorView, lineNumbers } from "@codemirror/view";
import { cn } from "../utils";
import { diffExceedsBudget } from "../lib/diffBudget";

interface DocumentDiffViewerProps {
  original: string;
  updated: string;
  /** What the left side is, such as its path; shown above it. */
  originalLabel?: string;
  /** What the right side is, such as its path; shown above it. */
  updatedLabel?: string;
  className?: string;
}

/** Unchanged runs longer than this fold away, keeping this many lines of context. */
const COLLAPSE = { margin: 3, minSize: 8 };

/** The app's colours, so both themes read the same as the rest of the app. */
const appTheme = EditorView.theme({
  "&": {
    backgroundColor: "var(--color-bg-secondary)",
    color: "var(--color-text-secondary)",
    fontSize: "13px",
  },
  ".cm-content": {
    fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
    caretColor: "transparent",
  },
  ".cm-gutters": {
    backgroundColor: "var(--color-surface-hover)",
    color: "var(--color-text-faint)",
    borderRight: "1px solid var(--color-border-subtle)",
  },
  ".cm-collapsedLines": {
    color: "var(--color-text-muted)",
  },
  // Room left for lines only the other side has: hatched, not a blank line.
  ".cm-mergeSpacer": {
    backgroundImage:
      "repeating-linear-gradient(135deg, transparent 0 6px, var(--color-border-subtle) 6px 7px)",
  },
  "&.cm-merge-b": { borderLeft: "1px solid var(--color-border)" },
});

/**
 * Meld's colours: what the left has that the right does not in red, the other
 * way round in green, the words that differ marked more strongly.
 */
function changeTheme(dark: boolean) {
  const red = dark ? "248, 113, 113" : "220, 38, 38";
  const green = dark ? "74, 222, 128" : "22, 163, 74";
  return EditorView.theme({
    "&.cm-merge-a .cm-changedLine": { backgroundColor: `rgba(${red}, 0.12)` },
    "&.cm-merge-b .cm-changedLine": { backgroundColor: `rgba(${green}, 0.12)` },
    "&.cm-merge-a .cm-changedText": { background: `rgba(${red}, 0.32)`, borderRadius: "2px" },
    "&.cm-merge-b .cm-changedText": { background: `rgba(${green}, 0.32)`, borderRadius: "2px" },
  });
}

function useDarkClass() {
  const read = () => document.documentElement.classList.contains("dark");
  const [dark, setDark] = useState(read);
  useEffect(() => {
    const observer = new MutationObserver(() => setDark(read()));
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
    return () => observer.disconnect();
  }, []);
  return dark;
}

function sideConfig(doc: string, dark: boolean) {
  return {
    doc,
    extensions: [
      EditorState.readOnly.of(true),
      EditorView.editable.of(false),
      EditorView.lineWrapping,
      EditorView.darkTheme.of(dark),
      lineNumbers(),
      appTheme,
      changeTheme(dark),
    ],
  };
}

/**
 * Two documents side by side, the whole of each, lined up the way Meld shows
 * them: a change sits on the same row on both sides, words that differ are
 * marked inside it, and long unchanged runs fold away.
 */
export function DocumentDiffViewer({
  original,
  updated,
  originalLabel,
  updatedLabel,
  className,
}: DocumentDiffViewerProps) {
  const { t } = useTranslation();
  const dark = useDarkClass();
  const host = useRef<HTMLDivElement>(null);
  const tooLarge = useMemo(() => diffExceedsBudget(original, updated), [original, updated]);
  const same = original === updated;

  useEffect(() => {
    if (tooLarge || same || !host.current) return;
    const view = new MergeView({
      a: sideConfig(original, dark),
      b: sideConfig(updated, dark),
      parent: host.current,
      gutter: true,
      highlightChanges: true,
      collapseUnchanged: COLLAPSE,
    });
    return () => view.destroy();
  }, [original, updated, dark, tooLarge, same]);

  if (tooLarge) {
    return (
      <div className={cn("px-4 py-4 text-[12px] text-muted", className)}>
        {t("common.diffTooLarge")}
      </div>
    );
  }

  const labels = originalLabel || updatedLabel ? (
    <div className="grid grid-cols-2 border-b border-border-subtle bg-surface">
      {[originalLabel, updatedLabel].map((label, index) => (
        <div
          key={index}
          data-testid={index === 0 ? "diff-original-label" : "diff-updated-label"}
          className={cn(
            "min-w-0 break-all px-3 py-2 font-mono text-[12px] text-secondary",
            index === 0 && "border-r border-border-subtle"
          )}
          title={label}
        >
          {label}
        </div>
      ))}
    </div>
  ) : null;

  return (
    <div className={cn("overflow-hidden rounded-xl border border-border-subtle bg-bg-secondary", className)}>
      {labels}
      {same ? (
        <div className="px-4 py-6 text-center text-[13px] font-medium text-secondary">
          {t("common.noDifferences")}
        </div>
      ) : (
        <div ref={host} data-testid="document-diff" />
      )}
    </div>
  );
}

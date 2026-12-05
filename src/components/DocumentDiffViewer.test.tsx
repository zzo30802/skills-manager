// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { DocumentDiffViewer } from "./DocumentDiffViewer";

vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

async function render(original: string, updated: string, labels = true) {
  await act(async () =>
    root.render(
      <DocumentDiffViewer
        original={original}
        updated={updated}
        originalLabel={labels ? "Local · ~/app/.cursor/skills/ios-testing/SKILL.md" : undefined}
        updatedLabel={labels ? "Center · ~/lib/skills-ios/ios-testing/SKILL.md" : undefined}
      />
    )
  );
}

const side = (which: "a" | "b") => container.querySelector(`.cm-merge-${which}`);
const lines = (which: "a" | "b") =>
  [...(side(which)?.querySelectorAll(".cm-line") ?? [])].map((line) => line.textContent);

describe("DocumentDiffViewer", () => {
  it("names each side above it", async () => {
    await render("a\n", "b\n");
    expect(container.querySelector("[data-testid=diff-original-label]")?.textContent).toBe(
      "Local · ~/app/.cursor/skills/ios-testing/SKILL.md"
    );
    expect(container.querySelector("[data-testid=diff-updated-label]")?.textContent).toBe(
      "Center · ~/lib/skills-ios/ios-testing/SKILL.md"
    );
  });

  it("shows the whole of each document side by side and marks what changed", async () => {
    await render("# Title\nsame\nold line\n", "# Title\nsame\nnew line\nadded\n");
    expect(lines("a")).toEqual(["# Title", "same", "old line", ""]);
    expect(lines("b")).toEqual(["# Title", "same", "new line", "added", ""]);
    expect(side("a")?.querySelectorAll(".cm-changedLine").length).toBeGreaterThan(0);
    expect(side("b")?.querySelectorAll(".cm-changedLine").length).toBeGreaterThan(0);
    // Unchanged lines are not marked.
    const marked = [...(side("a")?.querySelectorAll(".cm-changedLine") ?? [])].map((l) => l.textContent);
    expect(marked).not.toContain("same");
    // Inside a changed line, the words that differ are marked on their own.
    expect([...(side("a")?.querySelectorAll(".cm-changedText") ?? [])].map((m) => m.textContent)).toContain("old");
    expect([...(side("b")?.querySelectorAll(".cm-changedText") ?? [])].map((m) => m.textContent)).toContain("new");
  });

  it("compares an empty document with a written one", async () => {
    await render("", "dfdsfsdfsd");
    expect(lines("b")).toEqual(["dfdsfsdfsd"]);
  });

  it("says so when the documents are the same, and still names the sides", async () => {
    await render("same\n", "same\n");
    expect(container.textContent).toContain("common.noDifferences");
    expect(side("a")).toBeNull();
    expect(container.querySelector("[data-testid=diff-original-label]")).not.toBeNull();
  });

  it("leaves out the label row when no side is named", async () => {
    await render("a", "b", false);
    expect(container.querySelector("[data-testid=diff-original-label]")).toBeNull();
    expect(side("a")).not.toBeNull();
  });

  it("removes the editors when the documents change and builds new ones", async () => {
    await render("a", "b");
    await render("c", "d");
    expect(container.querySelectorAll(".cm-mergeView")).toHaveLength(1);
    expect(lines("a")).toEqual(["c"]);
  });
});

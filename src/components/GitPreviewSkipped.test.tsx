// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { GitPreviewSkipped } from "./GitPreviewSkipped";

vi.mock("react-i18next", () => ({
  useTranslation: () => ({
    t: (key: string, options?: Record<string, unknown>) => (options ? `${key}${JSON.stringify(options)}` : key),
  }),
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

function render(skipped: string[]) {
  act(() => root.render(<GitPreviewSkipped skipped={skipped} />));
}

describe("GitPreviewSkipped", () => {
  it("counts the left-out folders and lists them when asked", () => {
    render(["specs/criteria/skillevol-loop", "specs/old/skillevol-loop"]);
    expect(container.textContent).toBe('install.gitPreview.skipped{"count":2}');

    const toggle = container.querySelector("button")!;
    act(() => toggle.click());
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(container.querySelector("[data-testid='git-preview-skipped']")?.textContent).toBe(
      "install.gitPreview.skippedHintspecs/criteria/skillevol-loopspecs/old/skillevol-loop"
    );

    act(() => toggle.click());
    expect(container.querySelector("[data-testid='git-preview-skipped']")).toBeNull();
  });

  it("shows nothing when no folder is left out", () => {
    render([]);
    expect(container.innerHTML).toBe("");
  });
});

// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as api from "../lib/tauri";
import { SkillCompare } from "./SkillCompare";

vi.mock("react-i18next", () => ({
  useTranslation: () => ({
    t: (key: string, opts?: Record<string, unknown>) =>
      opts ? `${key}${JSON.stringify(opts)}` : key,
  }),
}));
vi.mock("../lib/tauri", () => ({
  getSkillCompareVersions: vi.fn(),
  getSkillCompareAt: vi.fn(),
}));
vi.mock("./SkillSourceDiffViewer", () => ({
  SkillSourceDiffViewer: ({
    entries,
    originalSide,
    updatedSide,
  }: {
    entries: { relative_path: string }[];
    originalSide?: string;
    updatedSide?: string;
  }) => (
    <div data-testid="diff" data-sides={`${originalSide}|${updatedSide}`}>
      {entries.map((e) => e.relative_path).join(",")}
    </div>
  ),
}));

const version = (sha: string, subject: string, start = false): api.SkillCompareVersion => ({
  sha: sha.padEnd(40, "0"),
  subject,
  author: "someone",
  time: 1_765_000_000,
  start,
});

const versions = (over: Partial<api.SkillCompareVersions> = {}): api.SkillCompareVersions => ({
  side: "author",
  label: "https://github.com/someone/ios-skills.git",
  versions: [version("aaaaaaa", "Tighten review rules"), version("bbbbbbb", "Add swift-review", true)],
  total: 2,
  not_fetched: false,
  error: null,
  ...over,
});

const compared = (paths: string[], over: Partial<api.RepoSkillDiffList & { missing: boolean }> = {}) => ({
  entries: paths.map((relative_path) => ({
    relative_path,
    status: "modified" as const,
    content_kind: "text" as const,
    original_text: "a",
    updated_text: "b",
    executable_before: false,
    executable_after: false,
  })),
  truncated: false,
  error: null,
  missing: false,
  ...over,
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.clearAllMocks();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

async function render(skillId = "demo", reloadKey: unknown = 0) {
  await act(async () => root.render(<SkillCompare skillId={skillId} reloadKey={reloadKey} />));
}

const select = () => container.querySelector<HTMLSelectElement>("[data-testid=compare-version]")!;
const hint = () => container.querySelector("[data-testid=repo-changes-hint]")?.textContent;
const diff = () => container.querySelector<HTMLElement>("[data-testid=diff]");

async function pick(sha: string) {
  await act(async () => {
    select().value = sha;
    select().dispatchEvent(new Event("change", { bubbles: true }));
  });
}

describe("SkillCompare", () => {
  it("compares the author's latest version with mine, then the one I pick", async () => {
    vi.mocked(api.getSkillCompareVersions).mockResolvedValueOnce(versions());
    vi.mocked(api.getSkillCompareAt)
      .mockResolvedValueOnce(compared(["SKILL.md"]))
      .mockResolvedValueOnce(compared(["SKILL.md", "rules/new.md"]));
    await render();
    expect(api.getSkillCompareVersions).toHaveBeenCalledWith("demo");
    const options = [...select().options].map((o) => o.textContent);
    expect(options).toHaveLength(2);
    expect(options[0]).toContain("aaaaaaa · Tighten review rules");
    expect(options[0]).not.toContain("mySkills.compare.start");
    expect(options[1]).toContain("bbbbbbb · Add swift-review · mySkills.compare.start");
    expect(api.getSkillCompareAt).toHaveBeenCalledWith("demo", "aaaaaaa".padEnd(40, "0"));
    expect(diff()?.textContent).toBe("SKILL.md");
    expect(diff()?.dataset.sides).toBe("mySkills.compare.sideAuthor|mySkills.repoChanges.sideMine");
    expect(hint()).toBe(`mySkills.compare.authorHint${JSON.stringify({ label: "someone/ios-skills" })}`);

    await pick("bbbbbbb".padEnd(40, "0"));
    expect(api.getSkillCompareAt).toHaveBeenLastCalledWith("demo", "bbbbbbb".padEnd(40, "0"));
    expect(diff()?.textContent).toBe("SKILL.md,rules/new.md");
  });

  it("names the remote's side and says when older versions are left out", async () => {
    vi.mocked(api.getSkillCompareVersions).mockResolvedValueOnce(
      versions({ side: "remote", label: "origin/main", total: 140 })
    );
    vi.mocked(api.getSkillCompareAt).mockResolvedValueOnce(compared(["SKILL.md"]));
    await render();
    expect(diff()?.dataset.sides).toBe("mySkills.compare.sideRemote|mySkills.repoChanges.sideMine");
    expect(hint()).toBe(
      `mySkills.compare.remoteHint${JSON.stringify({ label: "origin/main" })}`
      + `mySkills.compare.more${JSON.stringify({ count: 2, total: 140 })}`
    );
  });

  it("says when mine is the same, and when the version has no such skill", async () => {
    vi.mocked(api.getSkillCompareVersions).mockResolvedValueOnce(versions());
    vi.mocked(api.getSkillCompareAt)
      .mockResolvedValueOnce(compared([]))
      .mockResolvedValueOnce(compared(["SKILL.md"], { missing: true }));
    await render();
    expect(diff()).toBeNull();
    expect(container.textContent).toContain("mySkills.compare.same");
    expect(hint()).not.toContain("mySkills.compare.missing");

    await pick("bbbbbbb".padEnd(40, "0"));
    expect(diff()?.textContent).toBe("SKILL.md");
    expect(hint()).toContain("mySkills.compare.missing");
  });

  it("shows why versions or a comparison could not be read", async () => {
    vi.mocked(api.getSkillCompareVersions).mockResolvedValueOnce(versions({ versions: [], error: "bad object" }));
    await render();
    expect(container.textContent).toContain("bad object");
    expect(api.getSkillCompareAt).not.toHaveBeenCalled();

    vi.mocked(api.getSkillCompareVersions).mockResolvedValueOnce(versions({ versions: [], not_fetched: true }));
    await render("next");
    expect(container.textContent).toContain("mySkills.compare.notFetched");

    vi.mocked(api.getSkillCompareVersions).mockResolvedValueOnce(versions());
    vi.mocked(api.getSkillCompareAt).mockResolvedValueOnce(
      compared([], { error: "aaaaaaa is not in the history of origin/main" })
    );
    await render("third");
    expect(container.textContent).toContain("aaaaaaa is not in the history of origin/main");
    expect(container.textContent).not.toContain("mySkills.compare.same");

    vi.mocked(api.getSkillCompareVersions).mockRejectedValueOnce({ kind: "not_found", message: "Skill not found" });
    await render("gone");
    expect(container.textContent).toContain("Skill not found");
  });

  it("does not show another skill's or another version's comparison while reading", async () => {
    vi.mocked(api.getSkillCompareVersions)
      .mockResolvedValueOnce(versions())
      .mockReturnValueOnce(new Promise(() => {}));
    vi.mocked(api.getSkillCompareAt)
      .mockResolvedValueOnce(compared(["SKILL.md"]))
      .mockReturnValueOnce(new Promise(() => {}));
    await render();
    expect(diff()?.textContent).toBe("SKILL.md");
    await pick("bbbbbbb".padEnd(40, "0"));
    expect(diff()).toBeNull();
    expect(container.textContent).toContain("common.loading");

    await render("next");
    expect(select()).toBeNull();
    expect(container.textContent).toContain("common.loading");
  });

  it("reads the versions again when the skill's changes are read again", async () => {
    vi.mocked(api.getSkillCompareVersions)
      .mockResolvedValueOnce(versions())
      .mockResolvedValueOnce(versions({ versions: [version("ccccccc", "Newer"), ...versions().versions] }));
    vi.mocked(api.getSkillCompareAt).mockResolvedValue(compared(["SKILL.md"]));
    await render("demo", 1);
    await render("demo", 2);
    expect(api.getSkillCompareVersions).toHaveBeenCalledTimes(2);
    expect(select().options).toHaveLength(3);
    expect(api.getSkillCompareAt).toHaveBeenLastCalledWith("demo", "ccccccc".padEnd(40, "0"));
  });

  it("compares the same version again when my files change", async () => {
    vi.mocked(api.getSkillCompareVersions).mockResolvedValue(versions());
    vi.mocked(api.getSkillCompareAt)
      .mockResolvedValueOnce(compared(["SKILL.md"]))
      .mockResolvedValueOnce(compared(["SKILL.md", "rules/mine.md"]));
    await render("demo", 1);
    expect(diff()?.textContent).toBe("SKILL.md");
    await render("demo", 2);
    expect(api.getSkillCompareAt).toHaveBeenCalledTimes(2);
    expect(diff()?.textContent).toBe("SKILL.md,rules/mine.md");
  });
});

import { describe, expect, it } from "vitest";
import {
  isDeletableInApp,
  presetRivals,
  repoFolderName,
  repoLabel,
  sameNamedSkills,
  shownSkills,
  skillPlace,
} from "./repoSkill";
import type { ManagedSkill } from "./tauri";

const skill = (id: string, central_path: string, source_subpath: string | null = null) =>
  ({ id, central_path, source_subpath }) as ManagedSkill;

describe("repoFolderName", () => {
  it("takes the skill's path inside the clone off its library path", () => {
    expect(repoFolderName(skill("a", "/lib/skills/skills-ios/review", "review"))).toBe("skills-ios");
    expect(repoFolderName(skill("a", "/lib/skills/skills-ios/group/deep", "group/deep"))).toBe("skills-ios");
  });

  it("is the folder itself when the clone's root is the skill", () => {
    expect(repoFolderName(skill("a", "/lib/skills/single", null))).toBe("single");
  });
});

describe("sameNamedSkills", () => {
  it("pairs skills whose deploy folder names match, ignoring case", () => {
    const ios = skill("ios", "/lib/skills/skills-ios/review", "review");
    const android = skill("android", "/lib/skills/skills-android/Review", "Review");
    const other = skill("other", "/lib/skills/other");
    const found = sameNamedSkills([ios, android, other]);
    expect(found.get("ios")).toEqual([android]);
    expect(found.get("android")).toEqual([ios]);
    expect(found.has("other")).toBe(false);
  });
});

describe("shownSkills", () => {
  it("leaves out only the skills off the checked-out branch", () => {
    const skills = [
      { id: "ok", status: "ok" },
      { id: "off", status: "missing" },
      { id: "gone", status: "repo_missing" },
    ];
    expect(shownSkills(skills).map((s) => s.id)).toEqual(["ok", "gone"]);
  });
});

describe("repoLabel", () => {
  const base = {
    central_path: "/lib/skills-ios/review",
    source_subpath: "review",
    source_branch: "main" as string | null,
    status: "ok",
  };

  it("names the clone and the checked-out branch", () => {
    expect(repoLabel(base, "detached")).toBe("skills-ios · main");
    expect(repoLabel({ ...base, source_branch: null }, "detached")).toBe("skills-ios · detached");
  });

  it("names only the clone once it left the library", () => {
    expect(repoLabel({ ...base, status: "repo_missing" }, "detached")).toBe("skills-ios");
  });
});

describe("isDeletableInApp", () => {
  it("leaves a Git repo skill in its clone to the repository, but clears one whose clone is gone", () => {
    expect(isDeletableInApp({ source_type: "repo", status: "ok" })).toBe(false);
    expect(isDeletableInApp({ source_type: "repo", status: "repo_missing" })).toBe(true);
    expect(isDeletableInApp({ source_type: "local", status: "ok" })).toBe(true);
  });
});

describe("skillPlace", () => {
  it("names a Git repo skill by clone and path inside it, any other by its path", () => {
    const repo = { ...skill("a", "/lib/skills/superpowers/skills/tdd", "/skills/tdd/"), source_type: "repo" };
    expect(skillPlace(repo)).toBe("superpowers/skills/tdd");
    expect(skillPlace({ ...repo, source_subpath: null })).toBe("/lib/skills/superpowers/skills/tdd");
    expect(skillPlace({ ...repo, source_type: "git" })).toBe("/lib/skills/superpowers/skills/tdd");
  });
});

describe("presetRivals", () => {
  it("keeps the same-named skills that are in the preset", () => {
    const mine = { ...skill("mine", "/lib/skills/a/tdd"), preset_ids: [] };
    const inIt = { ...skill("in", "/lib/skills/b/tdd"), preset_ids: ["p1"] };
    const outOfIt = { ...skill("out", "/lib/skills/c/tdd"), preset_ids: ["p2"] };
    const sameNamed = sameNamedSkills([mine, inIt, outOfIt] as ManagedSkill[]);
    expect(presetRivals(mine as ManagedSkill, "p1", sameNamed)).toEqual([inIt]);
    expect(presetRivals(skill("alone", "/lib/skills/x"), "p1", sameNamed)).toEqual([]);
  });
});

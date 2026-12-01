import { describe, expect, it } from "vitest";
import { isMissingSkill, repoFolderName, sameNamedSkills } from "./repoSkill";
import type { ManagedSkill } from "./tauri";

const skill = (id: string, central_path: string, source_subpath: string | null = null) =>
  ({ id, central_path, source_subpath }) as ManagedSkill;

describe("isMissingSkill", () => {
  it("covers a skill off the branch and one whose whole clone is gone", () => {
    expect(isMissingSkill({ status: "missing" })).toBe(true);
    expect(isMissingSkill({ status: "repo_missing" })).toBe(true);
    expect(isMissingSkill({ status: "ok" })).toBe(false);
  });
});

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

import { describe, expect, it } from "vitest";
import { isMissingSkill, repoFolderName, repoLabel, sameNamedSkills, shownSkills } from "./repoSkill";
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

import { describe, expect, it } from "vitest";
import { gitUrlSourceKey, sourceCandidates } from "./skillSource";
import type { ManagedSkill } from "./tauri";

const skill = (id: string, source_ref: string | null, source_type = "git"): ManagedSkill => ({
  id,
  name: id,
  description: null,
  source_type,
  source_ref,
  source_ref_resolved: null,
  source_subpath: null,
  source_branch: null,
  source_revision: null,
  remote_revision: null,
  update_status: "local_only",
  last_checked_at: null,
  last_check_error: null,
  central_path: `/fixture/${id}`,
  enabled: true,
  created_at: 0,
  updated_at: 0,
  status: "ok",
  targets: [],
  preset_ids: [],
  tags: [],
});

describe("sourceCandidates", () => {
  it("offers one row per Source, with its skill count", () => {
    const skills = [
      skill("a", "https://github.com/owner/repo"),
      skill("b", "git@github.com:owner/repo.git"),
      skill("c", "https://github.com/other/repo"),
    ];
    expect(sourceCandidates(skills)).toEqual([
      { key: "repo:github.com/owner/repo", label: "owner/repo", count: 2 },
      { key: "repo:github.com/other/repo", label: "other/repo", count: 1 },
    ]);
  });

  it("puts the leftover bucket last, unlabelled", () => {
    const skills = [skill("a", "https://github.com/owner/repo"), skill("b", null, "well-known")];
    expect(sourceCandidates(skills).at(-1)).toEqual({ key: "unknown", label: null, count: 1 });
  });

  it("groups Git project skills by the clone they live in", () => {
    const repoSkill = (id: string, central_path: string, source_subpath: string | null) => ({
      ...skill(id, "https://github.com/me/shared", "repo"),
      central_path,
      source_subpath,
    });
    expect(
      sourceCandidates([
        repoSkill("loop", "/lib/skills/skillevol-demo/.agents/skills/loop", ".agents/skills/loop"),
        repoSkill("run", "/lib/skills/skillevol-demo/.agents/skills/run", ".agents/skills/run"),
        // Another clone of the same remote is a group of its own.
        repoSkill("review", "/lib/skills/team/skills-ios/review", "review"),
        // A clone whose root is the skill.
        repoSkill("single", "/lib/skills/single", null),
      ])
    ).toEqual([
      { key: "path:/lib/skills/skillevol-demo", label: "skillevol-demo", count: 2 },
      { key: "path:/lib/skills/single", label: "single", count: 1 },
      { key: "path:/lib/skills/team/skills-ios", label: "skills-ios", count: 1 },
    ]);
  });

  it("has nothing to offer for an empty list", () => {
    expect(sourceCandidates([])).toEqual([]);
  });
});

describe("gitUrlSourceKey", () => {
  it("names a repository the same way its copied skills are grouped", () => {
    const key = "repo:github.com/dimillian/skills";
    expect(gitUrlSourceKey("https://github.com/Dimillian/Skills")).toBe(key);
    expect(gitUrlSourceKey("https://github.com/Dimillian/Skills.git")).toBe(key);
    expect(gitUrlSourceKey("Dimillian/Skills")).toBe(key);
    expect(gitUrlSourceKey("https://github.com/Dimillian/Skills/tree/main/skills/review")).toBe(key);
    expect(gitUrlSourceKey("https://skills.sh/site/example.com/review")).not.toBe(key);
  });

  it("has no key for something that is not a repository", () => {
    expect(gitUrlSourceKey("   ")).toBeNull();
  });
});

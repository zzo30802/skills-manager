import { describe, expect, it } from "vitest";
import { myRepoSkillIds } from "./myRepos";
import type { ManagedSkill } from "./tauri";

const at = (id: string, central_path: string, source_subpath: string, source_type = "repo") =>
  ({ id, central_path, source_subpath, source_type }) as ManagedSkill;
const clone = (rel_path: string, others = false, missing = false) => ({ rel_path, others, missing });

describe("myRepoSkillIds", () => {
  const mine = at("mine", "/lib/general-skills/skills/tdd", "skills/tdd");
  const theirs = at("theirs", "/lib/agent-skills/tdd", "tdd");
  const statuses = [clone("general-skills"), clone("agent-skills", true)];

  it("marks the skills of my clones, and none before my accounts are set", () => {
    expect([...myRepoSkillIds([mine, theirs], statuses, true)]).toEqual(["mine"]);
    expect(myRepoSkillIds([mine, theirs], statuses, false).size).toBe(0);
  });

  it("leaves out a clone that is gone, a skill not in a clone, and one in no listed clone", () => {
    const installed = at("installed", "/lib/general-skills/skills/tdd", "skills/tdd", "git");
    const elsewhere = at("elsewhere", "/lib/unlisted/tdd", "tdd");
    expect(myRepoSkillIds([mine], [clone("general-skills", false, true)], true).size).toBe(0);
    expect(myRepoSkillIds([installed, elsewhere], statuses, true).size).toBe(0);
  });

  it("takes the deepest clone a skill is in, and a whole folder name only", () => {
    const nested = at("nested", "/lib/team/general-skills/tdd", "tdd");
    expect(
      [...myRepoSkillIds([nested], [clone("general-skills"), clone("team/general-skills", true)], true)]
    ).toEqual([]);
    expect(
      [...myRepoSkillIds([nested], [clone("team/general-skills"), clone("general-skills", true)], true)]
    ).toEqual(["nested"]);
    const lookalike = at("lookalike", "/lib/my-general-skills/tdd", "tdd");
    expect(myRepoSkillIds([lookalike], [clone("general-skills")], true).size).toBe(0);
    const top = at("top", "general-skills/tdd", "tdd");
    expect([...myRepoSkillIds([top], [clone("general-skills")], true)]).toEqual(["top"]);
  });
});

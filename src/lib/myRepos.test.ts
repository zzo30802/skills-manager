import { describe, expect, it } from "vitest";
import { isMyRepoHeader, myRepoSkillIds, segmentMyRepos } from "./myRepos";
import type { SkillListRow } from "./skillRows";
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

describe("segmentMyRepos", () => {
  const skillRow = (id: string): SkillListRow => ({ kind: "skill", skill: { id } as ManagedSkill });
  const header = (key: string, ids: string[], depth = 0): SkillListRow =>
    ({
      kind: "group",
      key,
      depth,
      label: key,
      path: "",
      group: {} as never,
      skills: ids.map((id) => ({ id }) as ManagedSkill),
      expanded: true,
      collapsible: true,
    }) as SkillListRow;
  const shape = (rows: SkillListRow[], mine: string[]) =>
    segmentMyRepos(rows, new Set(mine)).map((s) => [
      s.mine,
      s.rows.map((r) => (r.kind === "group" ? r.key : r.skill.id)),
    ]);

  it("gives each of my clones a segment of its own, from its header to the next", () => {
    const rows = [
      header("a", ["a1"]), skillRow("a1"),
      header("mine", ["m1", "m2"]), header("mine/f", ["m1"], 1), skillRow("m1"), skillRow("m2"),
      header("b", ["b1"]), skillRow("b1"),
      header("c", ["c1"]), skillRow("c1"),
    ];
    expect(shape(rows, ["m1", "m2"])).toEqual([
      [false, ["a", "a1"]],
      [true, ["mine", "mine/f", "m1", "m2"]],
      [false, ["b", "b1", "c", "c1"]],
    ]);
  });

  it("keeps two of my clones apart, and a header with only some of my skills out", () => {
    const rows = [header("m", ["m1"]), skillRow("m1"), header("n", ["n1"]), skillRow("n1"), header("x", ["m2", "o"])];
    expect(shape(rows, ["m1", "n1", "m2"])).toEqual([
      [true, ["m", "m1"]],
      [true, ["n", "n1"]],
      [false, ["x"]],
    ]);
    expect(isMyRepoHeader(header("empty", []) as Extract<SkillListRow, { kind: "group" }>, new Set())).toBe(false);
  });

  it("leaves rows without headers in one segment", () => {
    expect(shape([skillRow("m1"), skillRow("o")], ["m1"])).toEqual([[false, ["m1", "o"]]]);
    expect(segmentMyRepos([], new Set())).toEqual([]);
  });
});

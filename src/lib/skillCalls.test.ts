import { describe, expect, it } from "vitest";
import { callClosure, uncheckedCallees } from "./skillCalls";

const calls = {
  loop: ["define", "run"],
  define: ["run"],
  run: ["judge"],
  // A cycle back to the start ends the walk.
  judge: ["loop"],
};

describe("callClosure", () => {
  it("follows calls through the skills called, without the skill itself", () => {
    expect(callClosure("loop", calls).sort()).toEqual(["define", "judge", "run"]);
    expect(callClosure("run", calls).sort()).toEqual(["define", "judge", "loop"]);
    expect(callClosure("alone", calls)).toEqual([]);
  });
});

describe("uncheckedCallees", () => {
  it("lists what the selection calls but leaves out, if it can be selected", () => {
    expect(uncheckedCallees(["define"], calls, () => true).sort()).toEqual(["judge", "loop", "run"]);
    expect(uncheckedCallees(["loop", "run"], calls, (id) => id !== "judge").sort()).toEqual(["define"]);
    expect(uncheckedCallees([], calls, () => true)).toEqual([]);
  });
});

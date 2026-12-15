import { describe, expect, it } from "vitest";
import { noteDraftChanged, noteSummary } from "./skillNote";

describe("noteSummary", () => {
  it("takes the first line with text, without the marks that only format it", () => {
    expect(noteSummary("\n\n## Use for reviews\nmore")).toBe("Use for reviews");
    expect(noteSummary("- [ ] check first")).toBe("check first");
    expect(noteSummary("* item")).toBe("item");
    expect(noteSummary("12. step")).toBe("step");
    expect(noteSummary("> quoted")).toBe("quoted");
    expect(noteSummary("  #hashtag stays")).toBe("#hashtag stays");
    expect(noteSummary("-\n#\n- [ ]\nreal")).toBe("real");
  });

  it("is nothing for no note or only blank lines", () => {
    expect(noteSummary(null)).toBeNull();
    expect(noteSummary(undefined)).toBeNull();
    expect(noteSummary(" \n\t\n")).toBeNull();
    expect(noteSummary("#   \n- \nlast")).toBe("last");
  });
});

describe("noteDraftChanged", () => {
  it("is true only for an open editor whose text differs from the note", () => {
    expect(noteDraftChanged(null, "a")).toBe(false);
    expect(noteDraftChanged("a", "a")).toBe(false);
    expect(noteDraftChanged("", null)).toBe(false);
    expect(noteDraftChanged("b", "a")).toBe(true);
    expect(noteDraftChanged("b", null)).toBe(true);
  });
});

import { describe, expect, it } from "vitest";
import { notesExcerpt, notesExcerptParts } from "../boardUtils";

describe("notesExcerptParts", () => {
  it("keeps Markdown links and <url> autolinks as links", () => {
    expect(notesExcerptParts("Issue: [#35](https://example.com/issues/35)\n\nMore <https://example.com/a> here")).toEqual([
      { text: "Issue: " },
      { text: "#35", href: "https://example.com/issues/35" },
      { text: " More " },
      { text: "https://example.com/a", href: "https://example.com/a" },
      { text: " here" },
    ]);
  });

  it("keeps images and unsafe addresses as text, and the plain excerpt unchanged", () => {
    expect(notesExcerptParts("![pic](https://example.com/p.png) [x](javascript:void)")).toEqual([{ text: "pic x" }]);
    expect(notesExcerpt("See [the page](https://example.com) **now**")).toBe("See the page now");
  });

  it("is cut at the limit, links included", () => {
    const parts = notesExcerptParts(`[${"a".repeat(30)}](https://example.com) tail`, 10);
    expect(parts).toEqual([{ text: `${"a".repeat(9)}…`, href: "https://example.com" }]);
  });
});

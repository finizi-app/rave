import { describe, expect, it } from "vitest";
import { stripHtml } from "../utils";

describe("stripHtml", () => {
  it("keeps the editor's lines and blank lines", () => {
    expect(stripHtml("<p>Hej</p><p>Du</p>")).toBe("Hej\nDu");
    expect(stripHtml("<p>Hej</p><p></p><p>Du</p>")).toBe("Hej\n\nDu");
    expect(stripHtml("<p>Hej</p><p><br></p><p>Du</p>")).toBe("Hej\n\nDu");
    expect(stripHtml("<p>one<br>two</p>")).toBe("one\ntwo");
  });

  it("puts list items on lines of their own", () => {
    expect(stripHtml("<p>Plan:</p><ul><li><p>First</p></li><li><p>Second</p></li></ul><p>End</p>")).toBe("Plan:\n- First\n- Second\nEnd");
  });

  it("keeps a table signature's cells apart, one row per line", () => {
    const sig =
      '<table><tbody><tr><td><img src="https://example.com/logo.png"></td><td><b>Alex Morgan</b><br>ACME</td></tr>' +
      "<tr><td>Phone</td><td>+1 555 0100</td></tr></tbody></table>";
    expect(stripHtml(sig)).toBe("Alex Morgan\nACME\nPhone +1 555 0100");
  });
});

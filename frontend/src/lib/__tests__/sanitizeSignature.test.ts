import { describe, expect, it } from "vitest";
import { sanitizeSignatureHtml, signatureNeedsHtml, signatureStyle } from "../sanitize";

const TABLE_SIGNATURE =
  '<table cellpadding="0" cellspacing="0" style="border-collapse: collapse; font-family: Arial, sans-serif">' +
  '<tbody><tr><td width="80" valign="top" style="padding-right: 12px; border-right: 2px solid #0a66c2">' +
  '<img src="https://example.com/logo.png" alt="Example" width="64" height="64"></td>' +
  '<td style="color: rgb(51, 51, 51); font-size: 13px"><b>Alex Morgan</b><br>' +
  '<a href="https://example.com">example.com</a> · <a href="tel:+15550100">+1 555 0100</a></td></tr></tbody></table>';

describe("sanitizeSignatureHtml", () => {
  it("keeps tables, their layout attributes, safe inline styles, images and links", () => {
    const out = sanitizeSignatureHtml(TABLE_SIGNATURE);
    const doc = new DOMParser().parseFromString(out, "text/html");
    const table = doc.querySelector("table")!;
    expect(table.getAttribute("cellpadding")).toBe("0");
    expect(table.getAttribute("style")).toBe("border-collapse: collapse; font-family: Arial, sans-serif");
    const [logoCell, textCell] = Array.from(doc.querySelectorAll("td"));
    expect(logoCell.getAttribute("valign")).toBe("top");
    expect(logoCell.getAttribute("style")).toBe("padding-right: 12px; border-right: 2px solid #0a66c2");
    expect(textCell.getAttribute("style")).toBe("color: rgb(51, 51, 51); font-size: 13px");
    expect(doc.querySelector("img")?.getAttribute("src")).toBe("https://example.com/logo.png");
    expect(doc.querySelector("img")?.getAttribute("height")).toBe("64");
    expect(Array.from(doc.querySelectorAll("a"), (a) => a.getAttribute("href"))).toEqual(["https://example.com", "tel:+15550100"]);
  });

  it("keeps inline (data:image) and cid: images", () => {
    const out = sanitizeSignatureHtml('<img src="data:image/png;base64,iVBORw0KGgo="><img src="cid:logo@example.com">');
    expect(out).toContain("data:image/png;base64,iVBORw0KGgo=");
    expect(out).toContain("cid:logo@example.com");
  });

  it("drops scripts, event handlers, forms, frames, classes and unsafe links", () => {
    const out = sanitizeSignatureHtml(
      '<p onclick="alert(1)" class="fixed inset-0">Hi</p><script>alert(2)</script><style>body{display:none}</style>' +
        '<form action="https://evil.example"><input name="pw"><button>Go</button></form>' +
        '<iframe src="https://evil.example"></iframe><a href="javascript:alert(3)">x</a>' +
        '<a href="data:text/html,hi">y</a><img src="data:text/html,hi"><svg onload="alert(4)"></svg>',
    );
    for (const bad of ["onclick", "class=", "<script", "alert(2)", "<style", "<form", "<input", "<button", "<iframe", "javascript:", "data:text", "<svg", "onload"]) {
      expect(out).not.toContain(bad);
    }
    expect(out).toContain("<p>Hi</p>");
    expect(out).toContain("Go");
    expect(out).not.toContain("<img");
  });

  it("drops CSS that could move or cover the page", () => {
    const out = sanitizeSignatureHtml('<div style="position: absolute; top: 0; color: red">x</div><span style="position: fixed">y</span>');
    expect(out).toBe('<div style="color: red">x</div><span>y</span>');
  });
});

describe("signatureStyle", () => {
  it("keeps fonts, colours, borders, spacing and sizes only", () => {
    expect(signatureStyle("position: fixed; top: 0; color: red")).toBe("color: red");
    expect(signatureStyle("background: url(https://evil.example/x.png); width: 10px")).toBe("width: 10px");
    expect(signatureStyle("background-color: url(https://evil.example/x.png)")).toBe("");
    expect(signatureStyle("width: expression(alert(1)); height: 5px")).toBe("height: 5px");
    expect(signatureStyle("color: var(--x); font-size: calc(1em + 2px)")).toBe("font-size: calc(1em + 2px)");
    expect(signatureStyle("color: \\72 ed; margin: 0 /* x */")).toBe("");
    expect(signatureStyle("z-index: 9999; display: none")).toBe("");
  });
});

describe("signatureNeedsHtml", () => {
  it("is false for what the visual editor writes", () => {
    expect(signatureNeedsHtml("")).toBe(false);
    expect(signatureNeedsHtml("<p><strong>Alex</strong><br><a href=\"https://example.com\" target=\"_blank\" rel=\"noopener\" class=\"text-primary underline\">site</a></p>")).toBe(false);
    expect(signatureNeedsHtml('<p><img src="data:image/png;base64,AA==" style="width: 50%; max-width: 100%; height: auto;"></p>')).toBe(false);
  });

  it("is true for tables, inline styles and fonts", () => {
    expect(signatureNeedsHtml(TABLE_SIGNATURE)).toBe(true);
    expect(signatureNeedsHtml('<p style="color: red">Alex</p>')).toBe(true);
    expect(signatureNeedsHtml('<font color="red">Alex</font>')).toBe(true);
  });
});

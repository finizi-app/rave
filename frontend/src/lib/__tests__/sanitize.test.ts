import { describe, expect, it } from "vitest";
import { escapeHtml, sanitizeHtml } from "../sanitize";
import { fuzzySearch } from "../fuzzySearch";

describe("sanitizeHtml", () => {
  it("drops scripts, handlers, styles and javascript: links but keeps content", () => {
    const out = sanitizeHtml(
      `<p style="color:red">hi</p><img src="x" onerror="alert(1)"><script>alert(2)</script><style>body{display:none}</style><a href="javascript:alert(3)">x</a>`,
    );
    expect(out).toContain(`<p style="color: red">hi</p>`);
    expect(out).not.toMatch(/onerror|<script|<style|javascript:/i);
  });

  it("keeps mail formatting styles but removes positioning, urls and app-style hooks", () => {
    const out = sanitizeHtml(
      `<div id="compose" class="fixed inset-0" style="position: fixed; top: 0; z-index: 9999; background: #fff; background-image: url(https://evil.example/x.png); color: #333; font-size: 14px; text-align: center; width: 100px">x</div>`,
    );
    expect(out).not.toMatch(/position|z-index|url\(|background-image|id=|class=/i);
    expect(out).toContain("color: #333");
    expect(out).toContain("font-size: 14px");
    expect(out).toContain("text-align: center");
    expect(out).toContain("background: #fff");
  });

  it("drops remote-loading tags, attributes and named props from quoted replies", () => {
    const out = sanitizeHtml(
      '<td background="https://evil.example/a.png">x</td><img src="https://evil.example/b.png"><img src=https://tracker.example/c.gif><img src="cid:logo"><img src="data:image/png;base64,AA=="><img src="/api/inline/1/a.png"><video poster="https://evil.example/c.png" autoplay><source src="https://evil.example/d.mp4"></video><audio src="https://evil.example/e.mp3" autoplay></audio><div name="chip">y</div>',
    );
    expect(out).not.toMatch(/background|poster|autoplay|<video|<audio|<source|name=/i);
    expect(out).not.toMatch(/tracker\.example|evil\.example\/b\.png/i);
    expect(out).toContain('src="cid:logo"');
    expect(out).toContain('src="data:image/png;base64,AA=="');
    expect(out).toContain('src="/api/inline/1/a.png"');
  });

  it("drops SVG and MathML, whose elements could load remote URLs", () => {
    const out = sanitizeHtml(
      '<p>before</p><svg><image href="https://tracker.example/x.gif"/><image xlink:href="https://tracker.example/y.gif"/><filter><feImage href="https://tracker.example/z.gif"/></filter><use href="https://tracker.example/s.svg#a"/><text>label</text></svg><math><mi>x</mi></math><p>after</p>',
    );
    expect(out).not.toMatch(/tracker\.example|<svg|<image|<feimage|<use|<math/i);
    expect(out).toContain("<p>before</p>");
    expect(out).toContain("<p>after</p>");
  });

  it("still keeps ordinary mail HTML", () => {
    const out = sanitizeHtml(
      '<table border="0" cellpadding="2"><tr><td align="center" style="color: #333">cell</td></tr></table><a href="https://example.com/">link</a><img src="cid:logo" alt="logo" width="20">',
    );
    expect(out).toContain('<td align="center" style="color: #333">cell</td>');
    expect(out).toContain('<a href="https://example.com/">link</a>');
    expect(out).toContain('<img src="cid:logo" alt="logo" width="20">');
  });

  it("escapes text", () => {
    expect(escapeHtml(`<b a="1">'&`)).toBe("&lt;b a=&quot;1&quot;&gt;&#39;&amp;");
  });
});

describe("fuzzySearch highlighting", () => {
  it("escapes names from mail headers", () => {
    const [r] = fuzzySearch([{ email: "x@example.com", name: "<img src=x onerror=alert(1)>", source: "known" }], "img");
    expect(r.highlightedName).not.toContain("<img");
    expect(r.highlightedName).toContain("<mark>");
    expect(r.highlightedName).toContain("&lt;");
  });
});

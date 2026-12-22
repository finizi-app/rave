import { describe, expect, it } from "vitest";
import { normalizeSenderEntry, remoteImageView } from "../remoteImages";
import { hasRemoteResources, stripMetaRefresh, stripRemoteResources } from "../remoteResources";

describe("remote images in the reader", () => {
  it("loads through the proxy when the setting lets it (today's default)", () => {
    expect(remoteImageView("load", false, true)).toEqual({ blockRemote: true, blockProxied: false, heldBack: false });
  });

  it("holds every image back, proxied ones too, until Show images", () => {
    expect(remoteImageView("ask", false, true)).toEqual({ blockRemote: true, blockProxied: true, heldBack: true });
    expect(remoteImageView("ask", false, false)).toEqual({ blockRemote: true, blockProxied: true, heldBack: true });
  });

  it("Show images loads them in every mode", () => {
    for (const decision of ["load", "ask", undefined] as const) {
      for (const proxy of [true, false]) {
        expect(remoteImageView(decision, true, proxy)).toEqual({ blockRemote: false, blockProxied: false, heldBack: false });
      }
    }
  });

  it("an allowed sender without the proxy loads straight from the sender", () => {
    expect(remoteImageView("load", false, false)).toEqual({ blockRemote: false, blockProxied: false, heldBack: false });
  });

  it("a server without the setting: the proxy decides, as before", () => {
    expect(remoteImageView(undefined, false, true).blockProxied).toBe(false);
    expect(remoteImageView(undefined, false, false).blockRemote).toBe(true);
  });
});

describe("images through the proxy held back", () => {
  const html =
    '<img src="/rav/api/img/u/1/s/x" srcset="/api/img/u/1/s/y 2x"><td background="/api/img/u/1/s/bg">' +
    '<div style="background:url(\'/api/img/u/1/s/z\')"></div><img src="cid:logo"><img src="/api/inline/abc/1/a.png">';

  it("strips them only when asked to", () => {
    expect(stripRemoteResources(html).hasRemote).toBe(false);
    const { cleaned, hasRemote } = stripRemoteResources(html, { proxied: true });
    expect(hasRemote).toBe(true);
    expect(cleaned).not.toMatch(/(?<![\w-])(?:src|srcset|background)="[^"]*\/api\/img\//);
    expect(cleaned).not.toMatch(/url\('[^']*\/api\/img\//);
    expect(cleaned).toContain('data-blocked-src="/rav/api/img/u/1/s/x"');
    // Inline parts stay.
    expect(cleaned).toContain('src="cid:logo"');
    expect(cleaned).toContain('src="/api/inline/abc/1/a.png"');
  });

  it("counts them for the banner only when held back", () => {
    expect(hasRemoteResources('<img src="/api/img/u/1/s/x">')).toBe(false);
    expect(hasRemoteResources('<img src="/api/img/u/1/s/x">', { proxied: true })).toBe(true);
  });
});

describe("meta refresh in mail HTML", () => {
  // The reader's final cleanup also removes html/head/base tags; removals
  // can stitch a meta tag together from fragments.
  const finalCleanup = (html: string) =>
    stripMetaRefresh(
      html
        .replace(/<html[^>]*>/gi, "")
        .replace(/<\/html>/gi, "")
        .replace(/<head[^>]*>/gi, "")
        .replace(/<\/head>/gi, "")
        .replace(/<base\b[^>]*>/gi, ""),
    );

  it("strips it in every spelling", () => {
    for (const html of [
      '<meta http-equiv="refresh" content="0;url=https://evil.example/">',
      `<META HTTP-EQUIV='Refresh' CONTENT='0; url=https://evil.example/'>`,
      '<meta http-equiv=refresh content="0;url=https://evil.example/">',
      '<meta content="0;url=https://evil.example/" http-equiv=" refresh ">',
      '<meta http-equiv="&#114;efresh" content="0;url=https://evil.example/">',
      '<meta name="a>b" http-equiv="refresh" content="0;url=https://evil.example/">',
      '<me</head>ta http-equiv="refresh" content="0;url=https://evil.example/">',
      '<meta http-equiv="re<base>fresh" content="0;url=https://evil.example/">',
      '<p>hi</p><meta http-equiv=refresh content=0;url=https://evil.example/">',
      "<base href=//evil.example/'>",
    ]) {
      expect(finalCleanup(html), html).not.toMatch(/<meta|<base|http-equiv/i);
    }
    expect(finalCleanup("<p>keep</p>")).toBe("<p>keep</p>");
    // An Outlook conditional comment is not closed early by a removed meta tag.
    expect(finalCleanup('<!--[if mso]><meta http-equiv="refresh" content="0"><![endif]--><p>ok</p>')).toBe(
      "<!--[if mso]><![endif]--><p>ok</p>",
    );
  });

  it("strips a tag left open at the end of the HTML", () => {
    expect(finalCleanup('<p>hi</p><meta http-equiv="refresh" content="0;url=https://evil.example/"')).toBe("<p>hi</p>");
    expect(finalCleanup("<p>hi</p><base href='//evil.example/")).toBe("<p>hi</p>");
    expect(finalCleanup('<p>hi</p><meta "" "" ')).toBe("<p>hi</p>");
  });

  it("takes linear time on long runs of quotes", () => {
    const inputs = [
      "<p>x</p><meta " + '"'.repeat(20000),
      "<p>x</p><meta " + "\"\"".repeat(20000),
      "<p>x</p><meta " + "'".repeat(20001),
      '<meta "" '.repeat(3000),
    ];
    for (const html of inputs) {
      const start = performance.now();
      const out = stripMetaRefresh(html);
      expect(performance.now() - start).toBeLessThan(100);
      expect(out).not.toMatch(/<meta/i);
    }
  });
});

describe("allowed sender entries", () => {
  it("normalises addresses and domains", () => {
    expect(normalizeSenderEntry(" Anna@Example.COM ")).toBe("anna@example.com");
    expect(normalizeSenderEntry("@Example.com")).toBe("@example.com");
    expect(normalizeSenderEntry("example.com")).toBe("@example.com");
    expect(normalizeSenderEntry("anna@exämple.se")).toBe("anna@exämple.se");
  });

  it("refuses what is neither", () => {
    for (const bad of ["", "@", "anna@", "anna", "anna@localhost", "a b@example.com", "<a@example.com>", "a@-x.com", "a@x..com", "a@@example.com"]) {
      expect(normalizeSenderEntry(bad), bad).toBeNull();
    }
  });
});

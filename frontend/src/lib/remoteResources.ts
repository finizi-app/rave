/**
 * Remote resources in mail HTML (images, stylesheets and fonts on other
 * hosts): found and stripped when the user has not allowed them. Shared by the
 * reader and printing.
 */

export interface RemoteOptions {
  /**
   * Also the images the server pointed at its image proxy (`/api/img/`):
   * they come from the sender's server too, only by way of Rave's, and wait
   * for "Show images" when the user's remote image setting says so.
   */
  proxied?: boolean;
}

/** An image URL the server rewrote to its image proxy (any base path, absolute or not). */
const PROXIED = String.raw`[^"'\s)>]*\/api\/img\/[^"'\s)>]*`;

/** Take the image proxy's URLs out of `html` (images, srcset, background, CSS url()). */
function stripProxiedImages(html: string): { cleaned: string; hasRemote: boolean } {
  let hasRemote = false;
  const blocked = () => {
    hasRemote = true;
  };
  // src, srcset (any of its candidates) and the old background attribute.
  let cleaned = html.replace(
    new RegExp(String.raw`(\b(src|srcset|background)\s*=\s*)(["'])([^"']*\/api\/img\/[^"']*)\3`, "gi"),
    (_m, prefix: string, name: string, quote: string, url: string) => {
      blocked();
      return `${prefix}${quote}${quote} data-blocked-${name.toLowerCase()}=${quote}${url}${quote}`;
    },
  );
  cleaned = cleaned.replace(new RegExp(String.raw`url\(\s*(["']?)(${PROXIED})\1\s*\)`, "gi"), (_m, quote: string, url: string) => {
    blocked();
    return `url(${quote}${quote}) /* blocked: ${url} */`;
  });
  return { cleaned, hasRemote };
}

/**
 * Strip every `<meta>` (meta refresh, charset, ...) and `<base>` from mail HTML.
 * Tags are removed after the later frame-tag cleanups too, so a tag stitched
 * together by those removals, an entity in an attribute or a `>` inside a
 * quoted value cannot leave one behind. A tag still open at the end of the
 * HTML goes too. The alternatives inside the tag start with different
 * characters, so the match takes linear time even on a long run of quotes.
 */
const META_OR_BASE = /<(?:meta|base)\b(?:[^>"']|"[^"]*"|'[^']*')*(?:["'][^>]*)?(?:>|$)/gi;

export function stripMetaRefresh(html: string): string {
  let out = html;
  for (;;) {
    const next = out.replace(META_OR_BASE, '');
    if (next === out) return out;
    out = next;
  }
}

/**
 * Strip remote resource URLs from HTML, keeping data: and cid: URIs intact.
 * Returns the cleaned HTML and whether any remote resources were found.
 */
export function stripRemoteResources(
  html: string,
  options: RemoteOptions = {},
): { cleaned: string; hasRemote: boolean } {
  let hasRemote = false;
  if (options.proxied) {
    const proxied = stripProxiedImages(html);
    html = proxied.cleaned;
    hasRemote = proxied.hasRemote;
  }

  // Remote URL pattern: matches both absolute (https?://) and protocol-relative (//host) URLs
  const remoteUrl = /(?:https?:)?\/\/[^\s"')>]+/i;

  // Strip remote src attributes on img tags (keep data: and cid:)
  let cleaned = html.replace(
    /(<img\b[^>]*?\bsrc\s*=\s*)(["'])((?:https?:)?\/\/[^"']*?)\2/gi,
    (_match, prefix, quote, _url) => {
      hasRemote = true;
      return `${prefix}${quote}${quote} data-blocked-src=${quote}${_url}${quote}`;
    },
  );

  // Strip remote srcset attributes
  cleaned = cleaned.replace(
    /(<img\b[^>]*?\bsrcset\s*=\s*)(["'])([^"']*?)\2/gi,
    (match, prefix, quote, value) => {
      if (remoteUrl.test(value)) {
        hasRemote = true;
        return `${prefix}${quote}${quote} data-blocked-srcset=${quote}${value}${quote}`;
      }
      return match;
    },
  );

  // Strip remote background images and any url() references in inline styles or <style> blocks.
  cleaned = cleaned.replace(
    /url\(\s*(["']?)((?:https?:)?\/\/[^)]*?)\1\s*\)/gi,
    (_match, quote, url) => {
      hasRemote = true;
      return `url(${quote}${quote}) /* blocked: ${url} */`;
    },
  );

  // Strip CSS @import with string syntax: @import "https://..." or @import '//...'
  cleaned = cleaned.replace(
    /@import\s+["']((?:https?:)?\/\/[^"']+)["'][^;]*;/gi,
    (_match, url) => {
      hasRemote = true;
      return `/* blocked @import: ${url} */`;
    },
  );

  // Strip all <link> tags that could trigger network activity regardless of scheme:
  // stylesheets, prefetch, preload, dns-prefetch, preconnect, prerender
  cleaned = cleaned.replace(
    /<link\b[^>]*>/gi,
    (match) => {
      const relMatch = match.match(/\brel\s*=\s*["']?([^"'>\s]+)/i);
      const rel = relMatch ? relMatch[1].toLowerCase() : '';
      const networkRels = ['stylesheet', 'prefetch', 'preload', 'dns-prefetch', 'preconnect', 'prerender', 'modulepreload'];
      if (networkRels.includes(rel)) {
        hasRemote = true;
        return `<!-- blocked link[rel=${rel}] -->`;
      }
      // Also strip any link with a remote href regardless of rel
      const hrefMatch = match.match(/\bhref\s*=\s*(["'])((?:https?:)?\/\/[^"']+)\1/i);
      if (hrefMatch) {
        hasRemote = true;
        return `<!-- blocked link: ${hrefMatch[2]} -->`;
      }
      return match;
    },
  );

  // Strip <meta http-equiv="refresh"> — browser-variance risk, not safe to leave
  cleaned = stripMetaRefresh(cleaned);

  return { cleaned, hasRemote };
}

/**
 * Check if HTML contains any remote resource URLs (http/https or
 * protocol-relative), with `proxied` also images through the image proxy.
 */
export function hasRemoteResources(html: string | null, options: RemoteOptions = {}): boolean {
  if (!html) return false;
  if (options.proxied && stripProxiedImages(html).hasRemote) return true;
  return (
    // A whole attribute name: Outlook keeps a link's original address in
    // originalsrc="…", which is not something the browser loads.
    /(?<![\w-])(?:src|srcset)\s*=\s*["'](?:https?:)?\/\//i.test(html) ||
    /url\(\s*["']?(?:https?:)?\/\//i.test(html) ||
    /@import\s+["'](?:https?:)?\/\//i.test(html) ||
    /<link\b[^>]*\bhref\s*=\s*["'](?:https?:)?\/\//i.test(html)
  );
}

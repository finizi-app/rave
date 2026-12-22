import { toast } from "sonner";
import { translate } from "@/lib/i18n/runtime";
import { isNativeApp, postToApp } from "@/lib/nativeBridge";
import { stripMetaRefresh, stripRemoteResources } from "@/lib/remoteResources";

export interface PrintableEmail {
  subject: string;
  html: string | null;
  text: string | null;
}

/** What the printed copy may load, as the reader shows the message. */
export interface PrintOptions {
  /** The user allowed this message's remote content; without it, remote resources are stripped. */
  allowRemote?: boolean;
  /**
   * The server's image proxy is on: it already points remote images at
   * /api/img on this origin, and anything still remote must not load directly.
   */
  imageProxy?: boolean;
  /** The images through the proxy wait for "Show images" too (Settings → Reading → Remote images). */
  blockProxied?: boolean;
}

/**
 * Largest `print` bridge message (the JSON string) the page sends to the
 * Android app; the app accepts a little more (see core/Bridge.kt).
 */
export const NATIVE_PRINT_MAX_CHARS = 5 * 1024 * 1024;

/**
 * Sandbox flags for the print iframe.
 *
 * The email HTML is untrusted. `allow-scripts` must never be added here:
 * without it, scripts, event handlers and javascript: URLs in the email
 * cannot run. `allow-same-origin` is needed so the parent can wait for the
 * iframe to load and call print(); `allow-modals` is needed for print().
 */
export const PRINT_IFRAME_SANDBOX = "allow-same-origin allow-modals";

const PRINT_FRAME_STYLE = `
  html, body { margin: 0; padding: 0; }
  body {
    padding: 16px;
    background: #fff;
    color: #111;
    font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto,
      Helvetica, Arial, sans-serif;
  }
  img { max-width: 100%; height: auto; }
  pre { white-space: pre-wrap; word-break: break-word; }
  @media print {
    body { padding: 0; }
  }
  @page { margin: 12mm; }
`;

export function escapeHtml(value: string): string {
  return value.replace(/[&<>"']/g, (char) => {
    switch (char) {
      case "&":
        return "&amp;";
      case "<":
        return "&lt;";
      case ">":
        return "&gt;";
      case '"':
        return "&quot;";
      case "'":
        return "&#39;";
      default:
        return char;
    }
  });
}

/**
 * Build the document rendered inside the print iframe.
 *
 * HTML email is intentionally kept as-is; the iframe sandbox (no
 * `allow-scripts`) is the security boundary that prevents execution. The
 * CSP below is a second layer. Plain-text fallback is escaped because it is
 * inserted into HTML.
 */
export function buildPrintFrameDocument(email: PrintableEmail, options: PrintOptions = {}): string {
  const allowRemote = options.allowRemote ?? false;
  const html = email.html?.trim() ? email.html : null;
  const body = html
    ? stripMetaRefresh(allowRemote ? html : stripRemoteResources(html, { proxied: options.blockProxied }).cleaned)
    : `<pre>${escapeHtml(email.text ?? "")}</pre>`;

  // Inline (cid:) images and proxied images are served by Rav itself
  // (/api/inline/..., /api/img/...). Other hosts only when the user allowed
  // remote content and the proxy is off, like the reader.
  const self = typeof window !== "undefined" ? window.location.origin : "";
  const remote = allowRemote && !options.imageProxy ? " https: http:" : "";
  // Images held back: only the inline parts may come from this server.
  const selfImages = !allowRemote && options.blockProxied ? `${self}${process.env.NEXT_PUBLIC_BASE_PATH || ""}/api/inline/` : self;
  return `<!DOCTYPE html>
<html>
<head>
<meta charset="utf-8" />
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src ${selfImages} data: cid:${remote}; media-src data:;" />
<style>${PRINT_FRAME_STYLE}</style>
</head>
<body>${body}</body>
</html>`;
}

const HIDDEN_FRAME_ID = "rave-print-frame";

/**
 * Print through a sandboxed iframe in this page, out of sight: phones (a popup
 * opens a stray tab there) and a blocked popup. The frame stays until the
 * next print, since removing it while the print dialog is up can cancel it.
 */
export function printInHiddenFrame(email: PrintableEmail, options: PrintOptions = {}): HTMLIFrameElement {
  document.getElementById(HIDDEN_FRAME_ID)?.remove();
  const frame = document.createElement("iframe");
  frame.id = HIDDEN_FRAME_ID;
  frame.setAttribute("sandbox", PRINT_IFRAME_SANDBOX);
  frame.setAttribute("title", translate("reader.renderer")("printable"));
  frame.setAttribute("aria-hidden", "true");
  frame.tabIndex = -1;
  // Laid out (display:none would print nothing) but invisible and off-screen.
  frame.style.cssText =
    "position:fixed;left:-10000px;top:0;width:800px;height:600px;border:0;opacity:0;pointer-events:none;";
  frame.srcdoc = buildPrintFrameDocument(email, options);
  frame.addEventListener(
    "load",
    () => {
      const frameWindow = frame.contentWindow;
      if (!frameWindow) return;
      frameWindow.focus();
      frameWindow.print();
    },
    { once: true },
  );
  document.body.appendChild(frame);
  return frame;
}

export type PrintRoute = "app" | "too-large" | "window" | "frame";

/**
 * Print a message. In the Android app (whose WebView has no window.print) the
 * same sandboxed document goes to the app, which prints it with Android's
 * print service; in a browser it is a hidden sandboxed iframe in the page.
 */
export function printEmail(email: PrintableEmail, options: PrintOptions = {}): PrintRoute {
  if (isNativeApp()) {
    const message = { type: "print", title: email.subject, html: buildPrintFrameDocument(email, options) };
    if (JSON.stringify(message).length > NATIVE_PRINT_MAX_CHARS) {
      toast.error(translate("reader.toasts")("tooLargeToPrint"));
      return "too-large";
    }
    postToApp(message);
    return "app";
  }
  // Everywhere a browser prints from a hidden frame in the page: the print dialog opens over Rave,
  // with no extra tab (an installed PWA would otherwise open a blank browser tab).
  printInHiddenFrame(email, options);
  return "frame";
}


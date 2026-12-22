/**
 * The layout in use (phone, compact desktop or desktop), for JS and CSS alike.
 *
 * The split itself is the media queries of lib/breakpoints. But a soft keyboard
 * that resizes the window (Android WebView apps, Firefox on Android, Chrome
 * with `interactive-widget=resizes-content`) makes the window short enough for
 * the phone layout on a foldable's inner screen or a small tablet: the layout
 * flipped, the focused field was remounted and lost focus, the keyboard
 * closed, and the user could never type (e.g. in search). So the layout here
 * ignores the keyboard: when the width is unchanged and the height shrinks
 * while an editable element has focus, the layout stays as it was. Any width
 * change (fold, unfold, rotation), or a height change with nothing editable
 * focused, takes the new size.
 *
 * The layout is set as `data-layout` on <html> (first by LAYOUT_BOOT_SCRIPT
 * before the first paint, then here); the `md:` and `max-md:` variants in
 * app/globals.css select on it, so CSS and JS always agree.
 */
import { COMPACT_DESKTOP_QUERY, PHONE_QUERY } from "./breakpoints";

export type Layout = "phone" | "compact" | "desktop";

export const LAYOUT_ATTRIBUTE = "data-layout";

/**
 * Sets `data-layout` on <html> from the media queries before the first paint
 * (no flash of the wrong layout). Inline in app/layout.tsx.
 */
export const LAYOUT_BOOT_SCRIPT = `(function(){try{function m(q){return window.matchMedia(q).matches}document.documentElement.setAttribute("${LAYOUT_ATTRIBUTE}",m(${JSON.stringify(PHONE_QUERY)})?"phone":m(${JSON.stringify(COMPACT_DESKTOP_QUERY)})?"compact":"desktop");}catch(e){}})();`;

/** The layout the media queries give for the window's size now ("desktop" without matchMedia). */
function layoutFromQueries(): Layout {
  if (typeof window.matchMedia !== "function") return "desktop";
  if (window.matchMedia(PHONE_QUERY).matches) return "phone";
  if (window.matchMedia(COMPACT_DESKTOP_QUERY).matches) return "compact";
  return "desktop";
}

const NON_TEXT_INPUTS = new Set(["button", "checkbox", "color", "file", "hidden", "image", "radio", "range", "reset", "submit"]);

/** Whether an element takes typing (and so may have a soft keyboard open). */
function isEditable(el: Element | null): boolean {
  if (!el) return false;
  // (The attribute too: the focused element is the editor's root, e.g. compose's.)
  if (el instanceof HTMLElement && (el.isContentEditable || ["", "true", "plaintext-only"].includes(el.getAttribute("contenteditable") ?? "-"))) {
    return true;
  }
  if (el.tagName === "TEXTAREA") return !(el as HTMLTextAreaElement).readOnly;
  if (el.tagName === "INPUT") {
    const input = el as HTMLInputElement;
    return !input.readOnly && !NON_TEXT_INPUTS.has(input.type);
  }
  if (el.tagName === "IFRAME") {
    // A same-origin frame's own focused element; a cross-origin one can't be read.
    try {
      const doc = (el as HTMLIFrameElement).contentDocument;
      return !!doc && isEditable(doc.activeElement);
    } catch {
      return false;
    }
  }
  return false;
}

function editableFocused(): boolean {
  return typeof document !== "undefined" && isEditable(document.activeElement);
}

let layout: Layout = "desktop";
/** The window size the layout was last taken from (not one shrunk by a keyboard). */
let size = { width: 0, height: 0 };
let started = false;
let focusTimer: ReturnType<typeof setTimeout> | undefined;
const listeners = new Set<() => void>();

function apply(next: Layout) {
  if (document.documentElement.getAttribute(LAYOUT_ATTRIBUTE) !== next) {
    document.documentElement.setAttribute(LAYOUT_ATTRIBUTE, next);
  }
  if (next === layout) return;
  layout = next;
  listeners.forEach((l) => l());
}

/** Takes the layout from the window's size, unless only a soft keyboard changed it. */
function update(force = false) {
  const width = window.innerWidth;
  const height = window.innerHeight;
  if (!force && width === size.width && height < size.height && editableFocused()) return;
  size = { width, height };
  apply(layoutFromQueries());
}

// Focus left the field with the window still short (a keyboard that stayed up,
// or a desktop window made shorter while typing): take the size then. Later
// than the keyboard's closing, so a closing keyboard doesn't flash the phone layout.
function onFocusOut() {
  clearTimeout(focusTimer);
  focusTimer = setTimeout(() => {
    // The page may be gone by then (a test's window torn down).
    if (typeof window !== "undefined" && !editableFocused()) update();
  }, 1000);
}

function start() {
  if (started || typeof window === "undefined") return;
  started = true;
  update(true);
  window.addEventListener("resize", () => update());
  document.addEventListener("focusout", onFocusOut);
}

/** The layout in use now. "desktop" on the server. */
export function getLayout(): Layout {
  start();
  return layout;
}

export function getServerLayout(): Layout {
  return "desktop";
}

/** Calls `listener` whenever the layout changes; returns the unsubscribe. */
export function subscribeLayout(listener: () => void): () => void {
  start();
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/**
 * Takes the layout from the window's size now, keyboard or not (tests that
 * change matchMedia; the first update otherwise comes with a resize).
 */
export function refreshLayout(): void {
  if (!started) start();
  else update(true);
}

/** The phone layout, read once (outside React; components use useIsMobile). */
export function isPhoneLayout(): boolean {
  return getLayout() === "phone";
}

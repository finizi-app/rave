import { useLayoutEffect, useState, useSyncExternalStore } from "react";

/**
 * Where a new compose opens on the desktop: a floating window, the full
 * view, or in place of the reading pane. Kept per device (a laptop and a
 * big screen want different things); phones always use their own sheet.
 */
export type ComposePlacement = "window" | "full" | "pane";

const PREF_KEY = "rave:compose-in";

export function getComposePlacement(): ComposePlacement {
  try {
    const v = localStorage.getItem(PREF_KEY);
    return v === "full" || v === "pane" ? v : "window";
  } catch {
    return "window";
  }
}

export function setComposePlacement(v: ComposePlacement): void {
  try {
    if (v === "window") localStorage.removeItem(PREF_KEY);
    else localStorage.setItem(PREF_KEY, v);
  } catch {
    // Storage unavailable: compose opens as a window.
  }
}

// The element compose covers in "pane" placement: the mail view's reading
// pane (or its whole list area when the reading pane is off). Registered by
// the layout; null in other views, where compose falls back to a window.
let anchor: HTMLElement | null = null;
const listeners = new Set<() => void>();

export function setComposeAnchor(el: HTMLElement | null): void {
  if (anchor === el) return;
  anchor = el;
  for (const l of listeners) l();
}

function subscribe(l: () => void) {
  listeners.add(l);
  return () => listeners.delete(l);
}

export function useComposeAnchor(): HTMLElement | null {
  return useSyncExternalStore(subscribe, () => anchor, () => null);
}

export interface PaneRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

/** The element's box in the viewport, kept up to date while it resizes or moves. */
export function useElementRect(el: HTMLElement | null): PaneRect | null {
  const [rect, setRect] = useState<PaneRect | null>(null);
  // Measured before paint, so a compose docked in the pane does not show a
  // frame as a window first.
  useLayoutEffect(() => {
    if (!el) return;
    const measure = () => {
      const r = el.getBoundingClientRect();
      setRect((prev) =>
        prev && prev.left === r.left && prev.top === r.top && prev.width === r.width && prev.height === r.height
          ? prev
          : { left: r.left, top: r.top, width: r.width, height: r.height },
      );
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    // The dividers change the pane's size (it fills the rest), which the
    // observer sees; a window resize can also move it.
    window.addEventListener("resize", measure);
    return () => {
      ro.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, [el]);
  return el ? rect : null;
}

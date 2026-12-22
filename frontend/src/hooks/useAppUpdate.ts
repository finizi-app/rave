"use client";

import { useEffect } from "react";
import { useComposeStore } from "@/stores/useComposeStore";
import { BUILD_ID, offerReload } from "@/lib/appBuild";

const CHECK_EVERY_MS = 5 * 60_000;
/** Coming back to the window checks at most this often. */
const FOCUS_CHECK_GAP_MS = 30_000;

/**
 * Whether the page the server sends now belongs to another build than the
 * running app. Compared by build id: the script tags of the running page are
 * no guide, since chunks loaded later (dialogs, other views) are never in the
 * page, which made every check after a while look like a new version.
 */
export function isOtherBuild(html: string, buildId: string = BUILD_ID): boolean {
  return buildId !== "" && html.includes("_next/static/") && !html.includes(buildId);
}

/**
 * Notice a new deploy and switch to it. The page is fetched again now and then;
 * when it belongs to another build, a newer version is out. The app then reloads
 * the next time it is in the background (not while a message is being written);
 * while in front it offers a Reload button. Besides the timer it checks when
 * the tab is shown again and when the window gets focus: a browser window
 * left visible next to another app is never hidden, so it never got the
 * visibility check.
 */
export function useAppUpdate() {
  useEffect(() => {
    if (!BUILD_ID) return;

    let outdated = false;
    let offered = false;

    const reloadIfIdle = () => {
      if (outdated && document.hidden && !useComposeStore.getState().isOpen) window.location.reload();
    };

    let lastCheck = 0;
    const check = async () => {
      if (outdated) return;
      lastCheck = Date.now();
      try {
        const res = await fetch(window.location.pathname, { cache: "no-store" });
        if (!res.ok) return;
        const html = await res.text();
        if (!isOtherBuild(html)) return;
        outdated = true;
        reloadIfIdle();
        if (!offered && !document.hidden) {
          offered = true;
          offerReload();
        }
      } catch {
        // Offline or the server restarting: try again later.
      }
    };

    const onVisibility = () => {
      if (document.hidden) reloadIfIdle();
      else void check();
    };
    const onFocus = () => {
      if (Date.now() - lastCheck >= FOCUS_CHECK_GAP_MS) void check();
    };
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("focus", onFocus);
    const timer = window.setInterval(check, CHECK_EVERY_MS);
    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("focus", onFocus);
      window.clearInterval(timer);
    };
  }, []);
}

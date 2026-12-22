"use client";

/**
 * Switching to a new build of the web app (#185). After a deploy a tab can
 * still run the previous build: its chunks, CSS and worker scripts are gone
 * from the server, so the next part loaded on demand (a dialog, an editor, the
 * PGP worker) fails. When that happens, and the server's pages belong to
 * another build than the running one, the app reloads once into the new
 * build, or, while a message is being written, offers a Reload button.
 */

import { toast } from "sonner";
import { translate } from "@/lib/i18n/runtime";
import { useComposeStore } from "@/stores/useComposeStore";

/** This build's id (next.config.ts); the server's pages carry the id of the build they belong to. */
export const BUILD_ID = process.env.NEXT_PUBLIC_BUILD_ID ?? "";

/** The build the tab last reloaded into, so it never reloads twice for one build. */
const RELOADED_FOR = "rave.reloadedForBuild";
const TOAST_ID = "rave-new-version";

/** The build id in a page of the app ("b":"rave-…" in Next's inline data), or null. */
export function buildIdOf(html: string): string | null {
  const m = /\\?"b\\?"\s*:\s*\\?"(rave-[0-9a-z]+-[0-9a-z]+)\\?"/.exec(html);
  return m ? m[1] : null;
}

/**
 * Whether an error is a build file that did not load: Turbopack's
 * ChunkLoadError, webpack's and the browsers' messages for a failed dynamic
 * import or CSS chunk, and a worker whose importScripts failed.
 */
export function isAssetLoadError(e: unknown): boolean {
  if (!e) return false;
  const err = e as { name?: unknown; message?: unknown };
  if (err.name === "ChunkLoadError") return true;
  const msg = String(err.message ?? e);
  return /Failed to load chunk|Loading (CSS )?chunk .* failed|Failed to fetch dynamically imported module|error loading dynamically imported module|Importing a module script failed|importScripts/i.test(
    msg,
  );
}

/** Offer a reload (a toast with a Reload button; shown once). */
export function offerReload() {
  const t = translate("shell");
  toast(t("newVersion"), {
    id: TOAST_ID,
    duration: Infinity,
    action: { label: t("reload"), onClick: () => window.location.reload() },
  });
}

/** Whether reloading now loses nothing (no message being written). */
function reloadIsSafe(): boolean {
  return !useComposeStore.getState().isOpen;
}

/**
 * The server has build `serverBuild`: when it is not the running one, reload
 * into it, once per build (a page that still comes back old must not reload
 * for ever), or offer a reload when that would lose a draft. Returns what was
 * done.
 */
export function switchToBuild(serverBuild: string | null | undefined, runningBuild: string = BUILD_ID): "none" | "reload" | "offer" {
  if (!runningBuild || !serverBuild || serverBuild === runningBuild) return "none";
  let reloadedFor: string | null = null;
  try {
    reloadedFor = sessionStorage.getItem(RELOADED_FOR);
  } catch {
    // No sessionStorage: offer instead (no loop guard).
    reloadedFor = serverBuild;
  }
  if (reloadedFor !== serverBuild && reloadIsSafe()) {
    try {
      sessionStorage.setItem(RELOADED_FOR, serverBuild);
    } catch {
      // Checked above.
    }
    window.location.reload();
    return "reload";
  }
  offerReload();
  return "offer";
}

/** The build of the page the server sends now, or null (offline, not the app). */
export async function fetchServerBuild(): Promise<string | null> {
  try {
    const res = await fetch(window.location.pathname, { cache: "no-store" });
    if (!res.ok) return null;
    return buildIdOf(await res.text());
  } catch {
    return null;
  }
}

let checking: Promise<boolean> | null = null;

/**
 * A build file failed to load (or the service worker saw another build): when
 * the server has another build, switch to it (switchToBuild). Returns whether the server has another build; concurrent
 * failures share one check.
 */
export function handleAssetLoadFailure(): Promise<boolean> {
  if (!BUILD_ID) return Promise.resolve(false);
  checking ??= fetchServerBuild()
    .then((build) => switchToBuild(build) !== "none")
    .finally(() => {
      checking = null;
    });
  return checking;
}

/** Whether a failed script or stylesheet element is one of the app's build files. */
function isBuildFileElement(target: EventTarget | null): boolean {
  if (typeof HTMLScriptElement !== "undefined" && target instanceof HTMLScriptElement) return target.src.includes("/_next/static/");
  if (typeof HTMLLinkElement !== "undefined" && target instanceof HTMLLinkElement) return target.href.includes("/_next/static/");
  return false;
}

/**
 * Watch for build files that fail to load (script and stylesheet elements,
 * rejected dynamic imports) and for the service worker's word on the server's
 * build; switch to a new build when one is out. Returns the cleanup.
 */
export function watchAppBuild(): () => void {
  const onError = (e: Event) => {
    if (isBuildFileElement(e.target)) void handleAssetLoadFailure();
  };
  const onRejection = (e: PromiseRejectionEvent) => {
    if (isAssetLoadError(e.reason)) void handleAssetLoadFailure();
  };
  // A resource's load error does not bubble: listen while it is captured.
  window.addEventListener("error", onError, true);
  window.addEventListener("unhandledrejection", onRejection);

  const sw = typeof navigator !== "undefined" && "serviceWorker" in navigator ? navigator.serviceWorker : null;
  const onMessage = (e: MessageEvent) => {
    // Confirmed with the server first: the worker's word may lag behind a
    // page that just came from the network.
    if (e.data?.type === "rave-build" && typeof e.data.build === "string" && BUILD_ID && e.data.build !== BUILD_ID) {
      void handleAssetLoadFailure();
    }
  };
  if (sw) {
    sw.addEventListener("message", onMessage);
    // The worker may have announced a new build before this listener was
    // there (the page came from its cache): ask again.
    sw.controller?.postMessage({ type: "rave-build?" });
  }
  return () => {
    window.removeEventListener("error", onError, true);
    window.removeEventListener("unhandledrejection", onRejection);
    sw?.removeEventListener("message", onMessage);
  };
}

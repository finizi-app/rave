import { dropCache } from "@/lib/persistCache";

/**
 * Forget what this browser keeps of Rave: the saved query cache of every
 * account (IndexedDB "rave-cache") and the service worker's caches. The
 * service worker itself stays registered, so push notifications keep working.
 */
export async function clearLocalCache(): Promise<void> {
  await dropCache();
  try {
    if (typeof caches !== "undefined") {
      for (const name of await caches.keys()) await caches.delete(name);
    }
  } catch {
    // No Cache Storage here (private mode, old browser): nothing to clear.
  }
}

import { clearLocalCache } from "@/lib/clearLocalCache";
import { isNativeApp, nativeDeviceId } from "@/lib/nativeBridge";

/**
 * Signing out must stop push notifications in this browser: the server is told
 * which subscription belongs to this browser (X-Push-Endpoint) and removes it
 * for the accounts that sign out.
 */
async function currentSubscription(): Promise<PushSubscription | null> {
  try {
    if (typeof navigator === "undefined" || !("serviceWorker" in navigator)) return null;
    const reg = await navigator.serviceWorker.getRegistration();
    return (await reg?.pushManager.getSubscription()) ?? null;
  } catch {
    return null;
  }
}

/**
 * Header naming this browser's push subscription, if it has one; in the
 * Android app, the app device (X-Native-Device).
 */
export async function pushEndpointHeader(): Promise<Record<string, string>> {
  if (isNativeApp()) {
    const device = nativeDeviceId();
    return device ? { "X-Native-Device": device } : {};
  }
  const sub = await currentSubscription();
  return sub ? { "X-Push-Endpoint": sub.endpoint } : {};
}

/** Drop this browser's subscription, saved mail cache and service-worker caches (all accounts signed out). */
export async function unsubscribeThisBrowser(): Promise<void> {
  const sub = await currentSubscription();
  await sub?.unsubscribe().catch(() => {});
  await clearLocalCache();
}

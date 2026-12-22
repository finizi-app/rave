"use client";

import { AlertTriangle } from "lucide-react";
import { useDemo } from "@/components/shared/DemoLocked";
import { openSettings } from "@/components/shared/TabDrawer";
import { signedOutLogins, useChatBridges } from "@/hooks/useChat";
import { networkName } from "@/lib/chat";
import { useTranslations } from "@/lib/i18n";
import type { ChatState } from "@/types/chat";

/**
 * Above the chat list: a network account that must be signed in again (the
 * bridge says bad credentials or logged out), with a way to Settings → Chat.
 * The bridges' own notices stay out of the list; only this real error shows.
 */
export function BridgeNotice({ state }: { state: ChatState | null | undefined }) {
  const t = useTranslations("chat");
  const demo = useDemo();
  const on = !!state && !demo && state.mode === "internal" && state.connected && state.bridges_available;
  const { data } = useChatBridges(on);
  const signedOut = on ? signedOutLogins(data) : [];
  if (signedOut.length === 0) return null;
  const first = signedOut[0];
  const network = networkName(String(typeof first.bridge.network === "string" ? first.bridge.network : first.bridge.id).toLowerCase());
  const text =
    signedOut.length === 1 ? t("bridgeSignInAgain", { network, name: first.login.name }) : t("bridgeSignInAgainMany", { count: signedOut.length });
  return (
    <div
      role="status"
      className="flex items-center gap-2 border-b border-border bg-destructive/10 px-3 py-1.5 text-xs"
      data-testid="chat-bridge-notice"
    >
      <AlertTriangle className="size-3.5 shrink-0 text-destructive" aria-hidden />
      <span className="min-w-0 flex-1 truncate" title={text}>
        {text}
      </span>
      <button type="button" className="shrink-0 font-medium text-primary hover:underline" onClick={() => openSettings("chat")}>
        {t("bridgeSignInOpen")}
      </button>
    </div>
  );
}

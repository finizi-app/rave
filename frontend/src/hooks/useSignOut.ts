"use client";

import { useState } from "react";
import { useRouter } from "next/navigation";
import { useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";
import { apiPost } from "@/lib/api";
import { translate } from "@/lib/i18n";
import { pushEndpointHeader, unsubscribeThisBrowser } from "@/lib/pushSignOut";
import { useAuthStore } from "@/stores/useAuthStore";

/**
 * Sign out of every mailbox signed in to in this browser: the server ends
 * the sessions and forgets this browser's push subscription, the browser
 * drops it too, and Rave goes to the sign-in page (also when the call fails).
 */
export function useSignOut() {
  const setAccounts = useAuthStore((s) => s.setAccounts);
  const queryClient = useQueryClient();
  const router = useRouter();
  const [signingOut, setSigningOut] = useState(false);

  const signOut = async () => {
    setSigningOut(true);
    try {
      await apiPost("/auth/logout", {}, await pushEndpointHeader());
    } catch {
      // Even if the call fails, clear local state and go to the login page;
      // say the server session may still be active.
      toast.error(translate("accounts")("signOutServerUnreachable"));
    }
    try {
      await unsubscribeThisBrowser();
    } catch {
      // Local caches are cleared as far as the browser allows.
    }
    setAccounts([]);
    queryClient.clear();
    router.push("/?signed_out=1");
  };

  return { signOut, signingOut };
}

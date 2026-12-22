"use client";

import { KeyRound } from "lucide-react";
import { signInFailures, useFetchAccounts } from "@/hooks/useFetchAccounts";
import { useServerCapability } from "@/hooks/usePgp";
import { openSettings } from "@/components/shared/TabDrawer";
import { focusSettingsTarget } from "@/lib/settingsTarget";
import { useTranslations } from "@/lib/i18n";

/** How often the mail view looks at the accounts' state (a fetch retries a failed sign-in every 30 minutes). */
const POLL_MS = 5 * 60_000;

/**
 * Above the message list: connected accounts whose fetching stopped because
 * their sign-in failed (#145), each with a way to fix it in Settings →
 * Accounts. Stays until a fetch works again; shown on opening Rave too when
 * it failed while the user was away.
 */
export function FetchSignInWarning() {
  const t = useTranslations("mailList");
  const fetchOn = useServerCapability("fetch_accounts", false);
  const { data } = useFetchAccounts({ enabled: fetchOn, poll: POLL_MS });
  const failing = signInFailures(data?.accounts ?? []);
  if (failing.length === 0) return null;
  return (
    <div role="alert" className="border-b border-amber-500/30 bg-amber-500/10 px-3 py-2 text-sm" data-testid="fetch-signin-warning">
      {failing.map((a) => (
        <div key={a.id} className="flex flex-wrap items-center gap-x-3 gap-y-1">
          <KeyRound className="size-4 shrink-0 text-amber-600 dark:text-amber-400" aria-hidden />
          <span className="min-w-0 flex-1">{t("fetchSignInFailed", { account: a.username || a.name })}</span>
          <button
            type="button"
            onClick={() => {
              openSettings("accounts");
              focusSettingsTarget(`account-card-mail-${a.id}`);
            }}
            className="shrink-0 font-medium text-amber-700 underline-offset-2 hover:underline dark:text-amber-300"
          >
            {t("fetchSignInFix")}
          </button>
        </div>
      ))}
    </div>
  );
}

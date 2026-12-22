"use client";

import { useEffect, useState } from "react";
import { CloudOff, MailWarning, Unplug } from "lucide-react";
import { notDelivered, stalledAccounts, useFetchAccounts, type FetchAccount } from "@/hooks/useFetchAccounts";
import { mailboxDown, useMailConnection } from "@/hooks/useStatus";
import { useServerCapability } from "@/hooks/usePgp";
import { openSettings } from "@/components/shared/TabDrawer";
import { focusSettingsTarget } from "@/lib/settingsTarget";
import { formatDateTime } from "@/lib/i18n/format";
import { useTranslations } from "@/lib/i18n";
import { useAuthStore } from "@/stores/useAuthStore";
import { FetchSignInWarning } from "./FetchSignInWarning";
import { WarningRow, WARNING_ACTION } from "@/components/shared/WarningRow";

/** How often the mail view looks at the accounts and the mail connection. */
const POLL_MS = 5 * 60_000;
const CONNECTION_POLL_MS = 2 * 60_000;

const nowSeconds = () => Math.floor(Date.now() / 1000);

/** The time, moved on each minute so a warning that comes due shows without a refetch. */
function useNowSeconds(): number {
  const [now, setNow] = useState(nowSeconds);
  useEffect(() => {
    const id = window.setInterval(() => setNow(nowSeconds()), 60_000);
    return () => window.clearInterval(id);
  }, []);
  return now;
}

/** The dismissed not-delivered warnings of the signed-in account: account id → when (Unix seconds). */
function useSeen(): [Record<string, number>, (a: FetchAccount) => void] {
  const account = useAuthStore((s) => s.activeAccountId);
  const key = `rave:mail-warnings:not-delivered:${account ?? ""}`;
  const read = (): Record<string, number> => {
    try {
      return JSON.parse(localStorage.getItem(key) ?? "{}") as Record<string, number>;
    } catch {
      return {};
    }
  };
  const [seen, setSeen] = useState<{ key: string; value: Record<string, number> }>(() => ({ key, value: read() }));
  const value = seen.key === key ? seen.value : read();
  // At least the warning's own time, so a server clock ahead of this one
  // cannot bring the dismissed warning back.
  const dismiss = (a: FetchAccount) => {
    const next = { ...value, [String(a.id)]: Math.max(nowSeconds(), a.last_not_delivered_at ?? 0) };
    try {
      localStorage.setItem(key, JSON.stringify(next));
    } catch {
      // Private mode: dismissed for this visit only.
    }
    setSeen({ key, value: next });
  };
  return [value, dismiss];
}

function showAccount(a: FetchAccount) {
  openSettings("accounts");
  focusSettingsTarget(`account-card-mail-${a.id}`);
}

/**
 * Above the message list: lasting problems that would otherwise only show in
 * Settings. A connected account whose sign-in failed (#145), one that has
 * not been fetched for hours for another reason, mail fetched from one that
 * could not be delivered here (until dismissed), and the mail connection
 * failing for minutes. Each says what is wrong and leads to where it is
 * fixed, and goes away by itself when it is.
 */
export function MailWarnings() {
  const t = useTranslations("mailList");
  const fetchOn = useServerCapability("fetch_accounts", false);
  const { data } = useFetchAccounts({ enabled: fetchOn, poll: POLL_MS });
  const { data: connection } = useMailConnection(CONNECTION_POLL_MS);
  const [seen, dismiss] = useSeen();
  const now = useNowSeconds();
  const accounts = data?.accounts ?? [];
  const stalled = stalledAccounts(accounts, now);
  const undelivered = notDelivered(accounts, seen, now);
  const down = mailboxDown(connection, now);
  const name = (a: FetchAccount) => a.username || a.name;
  return (
    <>
      {down && connection?.failing_since && (
        <WarningRow
          icon={<Unplug className="size-4" />}
          text={t("mailboxDown", { time: formatDateTime(connection.failing_since * 1000) })}
          title={connection.error ?? undefined}
          testId="mailbox-down-warning"
          actions={
            <button type="button" onClick={() => openSettings("status")} className={WARNING_ACTION}>
              {t("warningDetails")}
            </button>
          }
        />
      )}
      <FetchSignInWarning />
      {stalled.map((a) => (
        <WarningRow
          key={`stalled-${a.id}`}
          icon={<CloudOff className="size-4" />}
          text={a.last_ok_at ? t("fetchStalled", { account: name(a), time: formatDateTime(a.last_ok_at * 1000) }) : t("fetchNeverWorked", { account: name(a) })}
          title={a.last_error ?? undefined}
          testId="fetch-stalled-warning"
          actions={
            <button type="button" onClick={() => showAccount(a)} className={WARNING_ACTION}>
              {t("warningDetails")}
            </button>
          }
        />
      ))}
      {undelivered.map((a) => (
        <WarningRow
          key={`undelivered-${a.id}`}
          icon={<MailWarning className="size-4" />}
          text={t("notDelivered", { account: name(a), time: formatDateTime((a.last_not_delivered_at ?? 0) * 1000) })}
          title={a.last_not_delivered ?? undefined}
          testId="not-delivered-warning"
          actions={
            <>
              <button type="button" onClick={() => showAccount(a)} className={WARNING_ACTION}>
                {t("warningDetails")}
              </button>
              <button type="button" onClick={() => dismiss(a)} className={WARNING_ACTION} data-testid="not-delivered-dismiss">
                {t("warningDismiss")}
              </button>
            </>
          }
        />
      ))}
    </>
  );
}

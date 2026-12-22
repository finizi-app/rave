"use client";

import { Loader2 } from "lucide-react";
import { toast } from "sonner";
import { useFetchNow, type FetchAccount } from "@/hooks/useFetchAccounts";
import { errorMessage } from "@/lib/apiErrors";
import { useTranslations } from "@/lib/i18n";
import { formatAgo } from "../format";
import { ActivityLink } from "../activity/ActivityLink";
import { importPercent } from "./ImportPanel";

/**
 * The fetch status at the top of an open card: last fetch, today's count, mail
 * left at the source (errors are in the summary), and a link to the account's
 * Activity log.
 */
export function MailStatus({ mail }: { mail: FetchAccount }) {
  const t = useTranslations("settings.otherAccounts");
  const ti = useTranslations("settings.accounts.import");
  const fetchNow = useFetchNow();
  // A one-off check of what Rave already fetches on its own (IDLE, at least every 5 minutes).
  const check = () =>
    fetchNow.mutate(mail.id, {
      onSuccess: (r) => toast.success(t("fetchedNow", { count: r.fetched })),
      onError: (e) => toast.error(errorMessage(e)),
    });
  return (
    <>
      <p className="text-xs text-muted-foreground" data-testid="account-status">
        {mail.last_ok_at ? t("lastFetch", { ago: formatAgo(mail.last_ok_at).toLocaleLowerCase() }) : t("neverFetched")}
        {" · "}
        {t("fetchedToday", { count: mail.fetched_today })}
        {mail.backfill_pending && ` · ${t("backfillPending")}`}
        {mail.import?.state === "running" && ` · ${ti("cardImporting", { percent: importPercent(mail.import) })}`}
        {mail.enabled && (
          <>
            {" · "}
            <button
              type="button"
              onClick={check}
              disabled={fetchNow.isPending}
              className="inline-flex items-center gap-1 underline underline-offset-2 hover:text-foreground disabled:opacity-60"
            >
              {fetchNow.isPending && <Loader2 className="size-3 animate-spin" />}
              {t("checkNow")}
            </button>
          </>
        )}
        {" · "}
        <ActivityLink accountId={mail.id} />
      </p>
      {mail.not_delivered > 0 && (
        <p className="text-xs text-amber-700 dark:text-amber-400">
          {t("notDelivered", { count: mail.not_delivered, reason: mail.last_not_delivered ?? "" })}
        </p>
      )}
    </>
  );
}

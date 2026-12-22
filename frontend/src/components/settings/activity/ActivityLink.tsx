"use client";

import { useTranslations } from "@/lib/i18n";
import { accountSource, activityHash, openActivity } from "@/lib/activityFilters";

/**
 * "Activity": opens the Activity log filtered to a connected account
 * (Settings → Server → Status, Settings → Accounts). A real link, so it can be
 * opened in a new tab or copied; a plain click stays in the app.
 */
export function ActivityLink({ accountId }: { accountId: number }) {
  const t = useTranslations("settings.activity");
  const source = accountSource(accountId);
  return (
    <a
      href={activityHash({ source })}
      onClick={(e) => {
        if (e.metaKey || e.ctrlKey || e.shiftKey || e.button !== 0) return;
        e.preventDefault();
        openActivity({ source });
      }}
      className="underline underline-offset-2 hover:text-foreground"
      data-testid={`activity-link-${accountId}`}
    >
      {t("link")}
    </a>
  );
}

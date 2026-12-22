"use client";

import { useState } from "react";
import { CloudOff, KeyRound } from "lucide-react";
import { useSyncProblems, type SyncProblem } from "@/hooks/useStatus";
import { openSettings } from "@/components/shared/TabDrawer";
import { focusSettingsTarget } from "@/lib/settingsTarget";
import { formatDateTime } from "@/lib/i18n/format";
import { useTranslations } from "@/lib/i18n";
import { useAuthStore } from "@/stores/useAuthStore";
import { WarningRow, WARNING_ACTION } from "./WarningRow";

const POLL_MS = 5 * 60_000;

const problemKey = (p: SyncProblem) => `${p.area}:${p.source}:${p.id}`;

/**
 * Dismissed warnings of the signed-in account: problem → the last_ok_at it had
 * then. One that works again and then fails anew is shown again.
 */
function useDismissed(): [Record<string, number | null>, (p: SyncProblem) => void] {
  const account = useAuthStore((s) => s.activeAccountId);
  const key = `rave:sync-warnings:dismissed:${account ?? ""}`;
  const read = (): Record<string, number | null> => {
    try {
      return JSON.parse(localStorage.getItem(key) ?? "{}") as Record<string, number | null>;
    } catch {
      return {};
    }
  };
  const [state, setState] = useState(() => ({ key, value: read() }));
  const value = state.key === key ? state.value : read();
  const dismiss = (p: SyncProblem) => {
    const next = { ...value, [problemKey(p)]: p.last_ok_at };
    try {
      localStorage.setItem(key, JSON.stringify(next));
    } catch {
      // Private mode: dismissed for this visit only.
    }
    setState({ key, value: next });
  };
  return [value, dismiss];
}

export function visibleProblems(problems: SyncProblem[] | undefined, area: SyncProblem["area"], dismissed: Record<string, number | null>): SyncProblem[] {
  return (problems ?? []).filter((p) => p.area === area && (p.reason === "sign_in" || !(problemKey(p) in dismissed) || dismissed[problemKey(p)] !== p.last_ok_at));
}

/**
 * At the top of the calendar, contacts or tasks: a sync of that kind that
 * keeps failing (for hours, or since it was added) or that stopped until the
 * user signs in again. Each leads to its account in Settings and goes away
 * by itself once the sync works; a failing one can also be dismissed.
 */
export function SyncWarnings({ area }: { area: SyncProblem["area"] }) {
  const t = useTranslations("syncWarnings");
  const { data } = useSyncProblems(POLL_MS);
  const [dismissed, dismiss] = useDismissed();
  const shown = visibleProblems(data, area, dismissed);
  if (shown.length === 0) return null;
  return (
    <div data-testid="sync-warnings">
      {shown.map((p) => {
        const text =
          p.reason === "sign_in"
            ? t(`${area}SignIn`, { name: p.name })
            : p.last_ok_at
              ? t(p.source === "ics" ? "subscriptionFailing" : `${area}Failing`, { name: p.name, time: formatDateTime(p.last_ok_at * 1000) })
              : t(p.source === "ics" ? "subscriptionNeverWorked" : `${area}NeverWorked`, { name: p.name });
        return (
          <WarningRow
            key={problemKey(p)}
            icon={p.reason === "sign_in" ? <KeyRound className="size-4" /> : <CloudOff className="size-4" />}
            text={text}
            title={p.error ?? undefined}
            testId={`sync-warning-${p.reason}`}
            actions={
              <>
                <button
                  type="button"
                  className={WARNING_ACTION}
                  onClick={() => {
                    openSettings("accounts");
                    focusSettingsTarget(p.settings_target);
                  }}
                >
                  {p.reason === "sign_in" ? t("fix") : t("details")}
                </button>
                {p.reason === "failing" && (
                  <button type="button" className={WARNING_ACTION} onClick={() => dismiss(p)} data-testid="sync-warning-dismiss">
                    {t("dismiss")}
                  </button>
                )}
              </>
            }
          />
        );
      })}
    </div>
  );
}

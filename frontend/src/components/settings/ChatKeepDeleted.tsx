"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { useDemo } from "@/components/shared/DemoLocked";
import { apiDelete, apiGet, apiPut } from "@/lib/api";
import { useTranslations } from "@/lib/i18n";
import { SettingsRow, SettingsSection } from "./SettingsUi";
import { confirmDialog } from "@/components/shared/ConfirmDialog";

/** `GET /api/chat/keep-deleted`. */
export interface KeepDeletedState {
  enabled: boolean;
  /** Messages kept now. */
  kept: number;
}

export const KEEP_DELETED_KEY = ["chat", "keep-deleted"] as const;

/**
 * Settings → Chat → "Keep messages others delete": off unless turned on, for
 * every network at once (deleted for everyone, disappearing-message timers).
 * Shows how many are kept and deletes them on request. Not in the demo.
 */
export function ChatKeepDeletedSetting() {
  const t = useTranslations("settings.chat");
  const tc = useTranslations("common");
  const demo = useDemo();
  const qc = useQueryClient();
  const state = useQuery({ queryKey: KEEP_DELETED_KEY, queryFn: () => apiGet<KeepDeletedState>("/chat/keep-deleted"), enabled: !demo });
  const set = useMutation({
    mutationFn: (enabled: boolean) => apiPut<KeepDeletedState>("/chat/keep-deleted", { enabled }),
    onSuccess: (data) => qc.setQueryData(KEEP_DELETED_KEY, data),
    onError: (err: Error) => toast.error(t("keepDeletedSaveFailed", { error: err.message })),
  });
  const purge = useMutation({
    mutationFn: () => apiDelete<{ deleted: number }>("/chat/kept"),
    onSuccess: (r) => {
      toast.success(t("keepDeletedPurged", { count: r.deleted }));
      void qc.invalidateQueries({ queryKey: KEEP_DELETED_KEY });
      void qc.invalidateQueries({ queryKey: ["chat"] });
    },
    onError: (err: Error) => toast.error(t("keepDeletedPurgeFailed", { error: err.message })),
  });
  if (demo || state.isError || !state.data) return null;
  const { enabled, kept } = state.data;
  const onPurge = async () => {
    if (await confirmDialog({ message: t("keepDeletedPurgeConfirm", { count: kept }), confirmLabel: tc("delete"), destructive: true })) purge.mutate();
  };
  return (
    <SettingsSection id="setting-chat-keep-deleted">
      <SettingsRow label={t("keepDeleted")} description={t("keepDeletedDescription")}>
        <Switch aria-label={t("keepDeleted")} checked={enabled} onChange={(v) => set.mutate(v)} disabled={set.isPending} />
      </SettingsRow>
      {kept > 0 && (
        <SettingsRow label={<span className="font-normal">{t("keepDeletedCount", { count: kept })}</span>} className="py-3 pl-8">
          <Button variant="outline" size="sm" onClick={() => void onPurge()} disabled={purge.isPending} data-testid="chat-kept-purge">
            {t("keepDeletedPurge")}
          </Button>
        </SettingsRow>
      )}
    </SettingsSection>
  );
}

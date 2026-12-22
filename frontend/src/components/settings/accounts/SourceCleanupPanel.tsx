"use client";

import { useState } from "react";
import { Loader2, Square, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { confirmDialog } from "@/components/shared/ConfirmDialog";
import {
  useSourceCleanup,
  useSourceCleanupStart,
  useSourceCleanupStop,
  type FetchAccount,
  type SourceCleanupBatch,
  type SourceCleanupPreview,
} from "@/hooks/useFetchAccounts";
import { errorMessage } from "@/lib/apiErrors";
import { useTranslations } from "@/lib/i18n";
import { formatDateTime, formatNumber } from "@/lib/i18n/format";

/**
 * After "Import the whole account": move the originals of imported mail to
 * the source's trash, a confirmed batch of folders at a time. The preview
 * (per folder here: verified and skipped) changes nothing; only the
 * confirmed folders' verified messages go, each checked again at the source
 * first. The copies here stay.
 */
export function SourceCleanupPanel({ mail }: { mail: FetchAccount }) {
  const t = useTranslations("settings.accounts.sourceCleanup");
  const stored = mail.source_cleanup ?? null;
  const [open, setOpen] = useState(false);
  const view = useSourceCleanup(mail.id, open || stored?.state === "running");
  const start = useSourceCleanupStart();
  const stop = useSourceCleanupStop();
  const [chosen, setChosen] = useState<string[]>([]);
  const batch = view.data?.batch ?? stored;
  const running = batch?.state === "running";

  const close = () => {
    setOpen(false);
    setChosen([]);
  };

  const confirm = async (preview: SourceCleanupPreview) => {
    const folders = preview.folders.filter((f) => chosen.includes(f.folder) && f.verified > 0);
    const count = folders.reduce((n, f) => n + f.verified, 0);
    if (count === 0) return;
    const ok = await confirmDialog({
      title: t("confirmTitle"),
      message: t("confirmMessage", { count, folders: folders.map((f) => f.folder).join(", "), name: mail.name }),
      confirmLabel: t("confirmButton", { count }),
      destructive: true,
    });
    if (!ok) return;
    start.mutate(
      { id: mail.id, folders: folders.map((f) => f.folder), token: preview.token },
      {
        onSuccess: () => {
          toast.success(t("started", { count }));
          setChosen([]);
        },
        onError: (e) => toast.error(errorMessage(e)),
      },
    );
  };

  const halt = () =>
    stop.mutate(mail.id, {
      onSuccess: () => toast.success(t("stoppedToast")),
      onError: (e) => toast.error(errorMessage(e)),
    });

  return (
    <div className="space-y-2 border-t border-border pt-2" data-testid="source-cleanup">
      <div className="flex items-center gap-2 text-sm font-medium">
        <Trash2 className="size-4 text-muted-foreground" />
        {t("title")}
      </div>

      {batch && <BatchStatus batch={batch} />}
      {running && (
        <Button type="button" size="sm" variant="outline" onClick={halt} disabled={stop.isPending}>
          {stop.isPending ? <Loader2 className="size-4 animate-spin" /> : <Square className="size-4" />}
          {t("stop")}
        </Button>
      )}

      {!running && !open && (
        <>
          <p className="text-xs text-muted-foreground">{t("intro")}</p>
          <Button type="button" size="sm" variant="outline" onClick={() => setOpen(true)}>
            {t("open")}
          </Button>
        </>
      )}

      {!running && open && (
        <div className="space-y-2 text-xs text-muted-foreground" data-testid="source-cleanup-preview">
          <p>{t("description")}</p>
          {view.isPending && (
            <p className="flex items-center gap-2">
              <Loader2 className="size-3 animate-spin" />
              {t("loading")}
            </p>
          )}
          {view.isError && (
            <p className="text-destructive" role="alert">
              {errorMessage(view.error)}
            </p>
          )}
          {view.data && <Preview preview={view.data.preview} chosen={chosen} setChosen={setChosen} />}
          <div className="flex flex-wrap gap-2">
            {view.data && (
              <Button
                type="button"
                size="sm"
                variant="destructive"
                onClick={() => void confirm(view.data.preview)}
                disabled={start.isPending || !view.data.preview.folders.some((f) => chosen.includes(f.folder) && f.verified > 0)}
              >
                {start.isPending && <Loader2 className="size-4 animate-spin" />}
                {t("move", {
                  count: view.data.preview.folders.filter((f) => chosen.includes(f.folder)).reduce((n, f) => n + f.verified, 0),
                })}
              </Button>
            )}
            <Button type="button" size="sm" variant="ghost" onClick={close}>
              {t("cancel")}
            </Button>
          </div>
        </div>
      )}
    </div>
  );
}

/** Per folder here: how many can go and how many stay, to tick. */
function Preview({ preview, chosen, setChosen }: { preview: SourceCleanupPreview; chosen: string[]; setChosen: (f: string[]) => void }) {
  const t = useTranslations("settings.accounts.sourceCleanup");
  const skipped = preview.not_imported + preview.no_id + preview.ambiguous + preview.not_here;
  return (
    <>
      {preview.folders.length === 0 ? (
        <p>{t("nothing")}</p>
      ) : (
        <fieldset className="space-y-1">
          <legend className="sr-only">{t("folders")}</legend>
          {preview.folders.map((f) => (
            <label key={f.folder} className="flex items-center gap-2 text-sm text-foreground">
              <input
                type="checkbox"
                checked={chosen.includes(f.folder)}
                disabled={f.verified === 0}
                onChange={(e) => setChosen(e.target.checked ? [...chosen, f.folder] : chosen.filter((x) => x !== f.folder))}
                className="rounded border-border"
              />
              <span>
                {f.folder}: {t("folderCounts", { verified: formatNumber(f.verified), skipped: formatNumber(f.skipped) })}
              </span>
            </label>
          ))}
        </fieldset>
      )}
      {skipped > 0 && (
        <div data-testid="source-cleanup-skipped">
          <p>{t("skipped", { count: skipped })}</p>
          <ul className="list-disc pl-5">
            {preview.not_imported > 0 && <li>{t("skipNotImported", { count: preview.not_imported })}</li>}
            {preview.not_here > 0 && <li>{t("skipNotHere", { count: preview.not_here })}</li>}
            {preview.no_id > 0 && <li>{t("skipNoId", { count: preview.no_id })}</li>}
            {preview.ambiguous > 0 && <li>{t("skipAmbiguous", { count: preview.ambiguous })}</li>}
          </ul>
        </div>
      )}
      {preview.removed > 0 && <p>{t("removed", { count: preview.removed })}</p>}
      <p>{t("checkedAgain")}</p>
    </>
  );
}

/** The batch: progress while it runs, then how it went. */
function BatchStatus({ batch }: { batch: SourceCleanupBatch }) {
  const t = useTranslations("settings.accounts.sourceCleanup");
  const done = batch.total - batch.remaining;
  return (
    <div className="space-y-1 text-xs text-muted-foreground" data-testid="source-cleanup-batch">
      {batch.state === "running" ? (
        <p className="text-sm text-foreground">{t("progress", { done: formatNumber(done), total: formatNumber(batch.total) })}</p>
      ) : batch.state === "error" ? (
        <p className="text-destructive" role="alert">
          {t("failedNote", { error: batch.last_error ?? "" })}
        </p>
      ) : (
        <p>
          {t(batch.state === "stopped" ? "stoppedNote" : "doneNote", {
            date: formatDateTime((batch.finished_at ?? batch.updated_at) * 1000),
          })}
        </p>
      )}
      <p>
        {t("result", {
          moved: formatNumber(batch.moved),
          gone: formatNumber(batch.gone),
          skipped: formatNumber(batch.skipped),
          trash: batch.trash ?? t("trash"),
        })}
      </p>
      {batch.state === "running" && batch.wait_until != null && (
        <p className="text-amber-700 dark:text-amber-400">{t("waiting", { time: formatDateTime(batch.wait_until * 1000), error: batch.last_error ?? "" })}</p>
      )}
    </div>
  );
}

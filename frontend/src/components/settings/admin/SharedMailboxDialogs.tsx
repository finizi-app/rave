"use client";

import { useState, type FormEvent } from "react";
import { Loader2 } from "lucide-react";
import { toast } from "sonner";
import { Dialog } from "@/components/ui/Dialog";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useCreateSharedMailbox } from "@/hooks/useSharedMailboxes";
import { errorMessage } from "@/lib/apiErrors";
import { useTranslations } from "@/lib/i18n";
import { LOGIN_INPUT_PROPS } from "@/lib/loginInput";

/** New shared mailbox: its name and its address (a new login on the mail server). */
export function NewSharedMailboxDialog({ onClose }: { onClose: () => void }) {
  const t = useTranslations("settings.admin.shared");
  const tc = useTranslations("common");
  const create = useCreateSharedMailbox();
  const [name, setName] = useState("");
  const [login, setLogin] = useState("");
  const [error, setError] = useState<string | null>(null);
  const busy = create.isPending;
  const ready = name.trim() !== "" && login.includes("@");

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (!ready || busy) return;
    setError(null);
    try {
      const m = await create.mutateAsync({ name: name.trim(), login: login.trim().toLowerCase() });
      toast.success(t("createdToast", { name: m.name }));
      onClose();
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  return (
    <Dialog
      title={t("new")}
      description={t("newDescription")}
      onClose={onClose}
      size="sm"
      footer={
        <>
          <Button type="button" variant="outline" size="sm" onClick={onClose} disabled={busy}>
            {tc("cancel")}
          </Button>
          <Button type="submit" form="shared-new-form" size="sm" disabled={!ready || busy}>
            {busy && <Loader2 className="size-3.5 animate-spin" />}
            {t("create")}
          </Button>
        </>
      }
    >
      <form id="shared-new-form" onSubmit={submit} className="space-y-4">
        <div className="space-y-1.5">
          <Label htmlFor="shared-new-name">{t("name")}</Label>
          <Input id="shared-new-name" autoFocus maxLength={60} placeholder={t("namePlaceholder")} value={name} onChange={(e) => setName(e.target.value)} disabled={busy} />
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="shared-new-login">{t("address")}</Label>
          <Input
            id="shared-new-login"
            {...LOGIN_INPUT_PROPS}
            autoComplete="off"
            placeholder="team@example.com"
            value={login}
            onChange={(e) => setLogin(e.target.value)}
            disabled={busy}
          />
          <p className="text-xs text-muted-foreground">{t("addressHint")}</p>
        </div>
        {error && (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        )}
      </form>
    </Dialog>
  );
}

/** Rename: the name members see above its folders. */
export function RenameSharedMailboxDialog({ name, onSave, onClose }: { name: string; onSave: (name: string) => Promise<void>; onClose: () => void }) {
  const t = useTranslations("settings.admin.shared");
  const tc = useTranslations("common");
  const [value, setValue] = useState(name);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (!value.trim() || busy) return;
    setBusy(true);
    setError(null);
    try {
      await onSave(value.trim());
    } catch (err) {
      setError(errorMessage(err));
      setBusy(false);
    }
  }

  return (
    <Dialog
      title={t("rename")}
      onClose={onClose}
      size="sm"
      footer={
        <>
          <Button type="button" variant="outline" size="sm" onClick={onClose} disabled={busy}>
            {tc("cancel")}
          </Button>
          <Button type="submit" form="shared-rename-form" size="sm" disabled={!value.trim() || busy}>
            {busy && <Loader2 className="size-3.5 animate-spin" />}
            {tc("save")}
          </Button>
        </>
      }
    >
      <form id="shared-rename-form" onSubmit={submit} className="space-y-4">
        <div className="space-y-1.5">
          <Label htmlFor="shared-rename-name">{t("name")}</Label>
          <Input id="shared-rename-name" autoFocus maxLength={60} value={value} onChange={(e) => setValue(e.target.value)} disabled={busy} />
        </div>
        {error && (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        )}
      </form>
    </Dialog>
  );
}

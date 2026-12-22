"use client";

import { useState, type FormEvent } from "react";
import { useRouter } from "next/navigation";
import { useQueryClient } from "@tanstack/react-query";
import { KeyRound, Loader2, LogOut } from "lucide-react";
import { toast } from "sonner";
import { apiPost } from "@/lib/api";
import { errorMessage } from "@/lib/apiErrors";
import { useChangePassword } from "@/hooks/usePassword";
import { pushEndpointHeader, unsubscribeThisBrowser } from "@/lib/pushSignOut";
import { useAuthStore } from "@/stores/useAuthStore";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useTranslations } from "@/lib/i18n";

/**
 * Shown instead of the app while an administrator's one-time password is in
 * use: the server answers PASSWORD_CHANGE_REQUIRED to everything but changing
 * it and signing out.
 */
export function ForcedPasswordChange() {
  const t = useTranslations("auth.mustChange");
  const tp = useTranslations("settings.password");
  const ta = useTranslations("accounts");
  const account = useAuthStore((s) => s.accounts.find((a) => a.id === s.activeAccountId));
  const setMustChangePassword = useAuthStore((s) => s.setMustChangePassword);
  const setAccounts = useAuthStore((s) => s.setAccounts);
  const queryClient = useQueryClient();
  const router = useRouter();
  const change = useChangePassword();
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [confirmNext, setConfirmNext] = useState("");
  const [error, setError] = useState<string | null>(null);

  const mismatch = confirmNext.length > 0 && next !== confirmNext;
  const canSubmit = current.length > 0 && next.length > 0 && next === confirmNext && !change.isPending;

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    if (!canSubmit || !account) return;
    setError(null);
    try {
      await change.mutateAsync({ current_password: current, new_password: next });
      toast.success(tp("changed"));
      setMustChangePassword(account.id, false);
      // Everything that failed while the password had to be changed.
      void queryClient.invalidateQueries();
    } catch (err) {
      setError(errorMessage(err));
    }
  }

  async function signOut() {
    try {
      await apiPost("/auth/logout", {}, await pushEndpointHeader());
    } catch {
      // Clear local state and go to the login page anyway, and say the
      // server session may still be active.
      toast.error(ta("signOutServerUnreachable"));
    }
    try {
      await unsubscribeThisBrowser();
    } catch {
      // Local caches are cleared as far as the browser allows.
    }
    setAccounts([]);
    queryClient.clear();
    router.push("/?signed_out=1");
  }

  return (
    <div className="flex min-h-screen items-center justify-center bg-background p-4">
      <form onSubmit={handleSubmit} className="w-full max-w-sm space-y-4 rounded-lg border border-border bg-card p-6 shadow-sm">
        <div className="flex items-start gap-3">
          <div className="mt-0.5 rounded-md bg-muted p-1.5 text-muted-foreground">
            <KeyRound className="size-4" />
          </div>
          <div className="min-w-0">
            <h1 className="text-base font-semibold">{t("title")}</h1>
            {account && <p className="truncate text-xs text-muted-foreground">{account.email}</p>}
          </div>
        </div>
        <p className="text-sm text-muted-foreground">{t("description")}</p>

        <div className="space-y-1.5">
          <Label htmlFor="forced-current-password">{t("current")}</Label>
          <Input
            id="forced-current-password"
            type="password"
            autoComplete="current-password"
            autoFocus
            value={current}
            onChange={(e) => setCurrent(e.target.value)}
            disabled={change.isPending}
          />
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="forced-new-password">{tp("new")}</Label>
          <Input
            id="forced-new-password"
            type="password"
            autoComplete="new-password"
            value={next}
            onChange={(e) => setNext(e.target.value)}
            disabled={change.isPending}
          />
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="forced-confirm-password">{tp("confirm")}</Label>
          <Input
            id="forced-confirm-password"
            type="password"
            autoComplete="new-password"
            value={confirmNext}
            onChange={(e) => setConfirmNext(e.target.value)}
            disabled={change.isPending}
            aria-invalid={mismatch}
          />
          {mismatch && <p className="text-xs text-destructive">{tp("mismatch")}</p>}
        </div>

        {error && (
          <p role="alert" className="text-xs text-destructive">
            {error}
          </p>
        )}

        <div className="flex flex-wrap items-center justify-between gap-2">
          <Button type="button" variant="ghost" size="sm" onClick={signOut}>
            <LogOut className="size-3.5" />
            {t("signOut")}
          </Button>
          <Button type="submit" size="sm" disabled={!canSubmit}>
            {change.isPending && <Loader2 className="size-3.5 animate-spin" />}
            {t("submit")}
          </Button>
        </div>
      </form>
    </div>
  );
}

"use client";

import { useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Loader2, LogIn, Plus, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { apiDelete, apiGet, apiPost, apiPut } from "@/lib/api";
import { adminCall } from "@/hooks/useAdmin";
import { securityCall } from "@/hooks/useReauth";
import { useServerCapability } from "@/hooks/usePgp";
import { useAuthStore } from "@/stores/useAuthStore";
import { errorMessage } from "@/lib/apiErrors";
import { ReauthDialog } from "@/components/settings/admin/AdminDialogs";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { AlertDialog } from "@/components/ui/AlertDialog";
import { useTranslations } from "@/lib/i18n";
import { SettingsCard, SettingsSection, StatusBadge } from "./SettingsUi";

interface SsoStatusProvider {
  id: string;
  display_name: string;
  linked: boolean;
  email: string | null;
  mailbox: string | null;
}

interface SsoStatus {
  providers: SsoStatusProvider[];
}

interface AdminSsoProvider {
  id: string;
  displayName: string;
  issuer: string;
  clientId: string;
  redirectUri: string;
  scopes: string;
  enabled: boolean;
  trustedAdminTwoStep: boolean;
  hasSecret: boolean;
  suggestedRedirectUri: string | null;
}

interface AdminSsoList {
  providers: AdminSsoProvider[];
  suggestedRedirectUriTemplate: string | null;
}

interface SsoPolicy {
  ssoOnly: boolean;
  active: boolean;
  override: boolean;
  canEnable: boolean;
  currentSessionOidc: boolean;
  currentAdminQualified: boolean;
  qualifyingAdmins: number;
  enabledProviders: number;
  publicUrlConfigured: boolean;
  directoryConfigured: boolean;
  mailboxConfigured: boolean;
  unlinkedAdmins: string[];
  unlinkedUsers: string[];
}

interface ProviderForm {
  id: string;
  displayName: string;
  issuer: string;
  clientId: string;
  clientSecret: string;
  clearSecret: boolean;
  redirectUri: string;
  scopes: string;
  enabled: boolean;
  trustedAdminTwoStep: boolean;
}

const EMPTY_FORM: ProviderForm = {
  id: "",
  displayName: "",
  issuer: "",
  clientId: "",
  clientSecret: "",
  clearSecret: false,
  redirectUri: "",
  scopes: "openid email profile",
  enabled: true,
  trustedAdminTwoStep: false,
};

/**
 * Settings → Security → Sign-in: link one or more enabled SSO providers to
 * this account. Rendered as rows inside the existing Sign-in card.
 */
export function SsoAccountLinkingCard() {
  const t = useTranslations("settings.security.sso");
  const tc = useTranslations("common");
  const queryClient = useQueryClient();
  const [linkingId, setLinkingId] = useState<string | null>(null);
  const [confirmRemove, setConfirmRemove] = useState<SsoStatusProvider | null>(null);

  const status = useQuery({
    queryKey: ["sso-status"],
    queryFn: () => apiGet<SsoStatus>("/auth/sso/status"),
    retry: false,
  });

  useEffect(() => {
    const params = new URLSearchParams(window.location.search);
    const outcome = params.get("sso");
    const account = params.get("account");
    if (outcome === "connected") toast.success(account ? t("linkedAccountToast", { account }) : t("linkedToast"));
    if (outcome === "link_failed") toast.error(t("linkFailed"));
    if (outcome === "reauth_failed") toast.error(t("reauthFailed"));
    if (outcome) {
      params.delete("sso");
      params.delete("provider");
      params.delete("account");
      const q = params.toString();
      window.history.replaceState(null, "", `${window.location.pathname}${q ? `?${q}` : ""}${window.location.hash}`);
    }
  }, [t]);

  if (status.isLoading) return null;
  const providers = status.data?.providers ?? [];
  if (providers.length === 0) return null;

  async function link(p: SsoStatusProvider) {
    setLinkingId(p.id);
    try {
      const { url } = await securityCall(() => apiPost<{ url: string }>(`/auth/oidc/${encodeURIComponent(p.id)}/link`, {}));
      window.location.assign(url);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t("linkFailed"));
      setLinkingId(null);
    }
  }

  async function unlink(p: SsoStatusProvider) {
    setConfirmRemove(null);
    setLinkingId(p.id);
    try {
      await securityCall(() => apiPost(`/auth/oidc/${encodeURIComponent(p.id)}/unlink`, {}));
      await queryClient.invalidateQueries({ queryKey: ["sso-status"] });
      toast.success(t("unlinkedToast"));
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t("unlinkFailed"));
    } finally {
      setLinkingId(null);
    }
  }

  return (
    <>
      <p className="px-4 pt-4 text-xs text-muted-foreground">{t("linkingDescription")}</p>
      {providers.map((p, index) => (
        <div
          key={p.id}
          id={index === 0 ? "setting-sso" : undefined}
          className="scroll-mt-6 p-4"
        >
          <div className="flex flex-wrap items-start justify-between gap-3">
            <div className="flex min-w-0 flex-1 items-start gap-3">
              <div className="mt-0.5 rounded-md bg-muted p-1.5 text-muted-foreground">
                <LogIn className="size-4" />
              </div>
              <div className="min-w-0">
                <div className="text-sm font-medium">{p.display_name}</div>
                <p className="mt-0.5 text-xs text-muted-foreground">
                  {p.linked
                    ? p.email
                      ? t("linkedDescription", { email: p.email, provider: p.display_name })
                      : t("linkedDescriptionNoEmail", { provider: p.display_name })
                    : t("notLinkedDescription", { provider: p.display_name })}
                </p>
              </div>
            </div>
            <div className="flex items-center gap-2">
              <StatusBadge tone={p.linked ? "ok" : "muted"}>
                {p.linked ? t("linked") : tc("off")}
              </StatusBadge>
              {p.linked ? (
                <Button
                  variant="destructive"
                  size="sm"
                  disabled={linkingId === p.id}
                  onClick={() => setConfirmRemove(p)}
                >
                  {linkingId === p.id && <Loader2 className="mr-1.5 size-3.5 animate-spin" />}
                  {t("unlink")}
                </Button>
              ) : (
                <Button size="sm" disabled={linkingId === p.id} onClick={() => void link(p)}>
                  {linkingId === p.id && <Loader2 className="mr-1.5 size-3.5 animate-spin" />}
                  {t("link", { provider: p.display_name })}
                </Button>
              )}
            </div>
          </div>
        </div>
      ))}

      <AlertDialog
        open={confirmRemove !== null}
        onCancel={() => setConfirmRemove(null)}
        title={t("unlinkTitle")}
        description={t("unlinkDescription", { provider: confirmRemove?.display_name ?? "" })}
        confirmLabel={t("unlink")}
        destructive
        onConfirm={() => confirmRemove && void unlink(confirmRemove)}
      />
    </>
  );
}

/**
 * Settings → Security → SSO providers: configure OpenID Connect providers.
 */
export function SsoAdminSettings() {
  const t = useTranslations("settings.security.sso");
  const tc = useTranslations("common");
  const queryClient = useQueryClient();
  const isAdmin = useAuthStore((s) => s.accounts.find((a) => a.id === s.activeAccountId)?.isAdmin ?? false);
  const adminCapable = useServerCapability("admin", false);
  const [editing, setEditing] = useState<AdminSsoProvider | "new" | null>(null);
  const [form, setForm] = useState<ProviderForm>(EMPTY_FORM);
  const [saving, setSaving] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState<AdminSsoProvider | null>(null);
  const [policySaving, setPolicySaving] = useState(false);
  const [confirmEnablePolicy, setConfirmEnablePolicy] = useState(false);

  const admin = useQuery({
    queryKey: ["admin", "sso"],
    queryFn: () => adminCall(() => apiGet<AdminSsoList>("/admin/sso/providers")),
    enabled: isAdmin && adminCapable,
    retry: false,
  });

  const policy = useQuery({
    queryKey: ["admin", "sso", "policy"],
    queryFn: () => adminCall(() => apiGet<SsoPolicy>("/admin/sso/policy")),
    enabled: isAdmin && adminCapable,
    retry: false,
  });

  if (!(isAdmin && adminCapable)) return null;

  async function updatePolicy(ssoOnly: boolean) {
    setPolicySaving(true);
    try {
      await adminCall(() => apiPut<SsoPolicy>("/admin/sso/policy", { ssoOnly }));
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ["admin"] }),
        queryClient.invalidateQueries({ queryKey: ["sso-status"] }),
      ]);
      toast.success(t(ssoOnly ? "ssoOnlyEnabled" : "ssoOnlyDisabled"));
    } catch (err) {
      toast.error(errorMessage(err) || t("saveFailed"));
    } finally {
      setPolicySaving(false);
      setConfirmEnablePolicy(false);
    }
  }

  function openCreate() {
    setForm(EMPTY_FORM);
    setFormError(null);
    setEditing("new");
  }

  function openEdit(p: AdminSsoProvider) {
    setForm({
      id: p.id,
      displayName: p.displayName,
      issuer: p.issuer,
      clientId: p.clientId,
      clientSecret: "",
      clearSecret: false,
      redirectUri: p.redirectUri,
      scopes: p.scopes,
      enabled: p.enabled,
      trustedAdminTwoStep: p.trustedAdminTwoStep,
    });
    setFormError(null);
    setEditing(p);
  }

  function updateForm<K extends keyof ProviderForm>(key: K, value: ProviderForm[K]) {
    setForm((old) => {
      const next = { ...old, [key]: value };
      if (key === "id" && !old.redirectUri.trim() && typeof value === "string" && value.trim()) {
        const template = admin.data?.suggestedRedirectUriTemplate;
        if (template) next.redirectUri = template.replace("{id}", value.trim());
      }
      return next;
    });
  }

  async function save() {
    if (!form.id.trim() || !form.displayName.trim() || !form.issuer.trim() || !form.clientId.trim() || !form.redirectUri.trim()) {
      setFormError(t("required"));
      return;
    }
    setSaving(true);
    setFormError(null);
    const body = {
      id: form.id.trim(),
      displayName: form.displayName.trim(),
      issuer: form.issuer.trim(),
      clientId: form.clientId.trim(),
      clientSecret: form.clientSecret,
      clearSecret: form.clearSecret,
      redirectUri: form.redirectUri.trim(),
      scopes: form.scopes.trim(),
      enabled: form.enabled,
      trustedAdminTwoStep: form.trustedAdminTwoStep,
    };
    try {
      if (editing === "new") {
        await adminCall(() => apiPost("/admin/sso/providers", body));
        toast.success(t("providerAdded"));
      } else {
        await adminCall(() => apiPut(`/admin/sso/providers/${encodeURIComponent(form.id.trim())}`, body));
        toast.success(t("providerSaved"));
      }
      setEditing(null);
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ["admin"] }),
        queryClient.invalidateQueries({ queryKey: ["sso-status"] }),
      ]);
    } catch (err) {
      setFormError(err instanceof Error ? err.message : t("saveFailed"));
    } finally {
      setSaving(false);
    }
  }

  async function removeProvider(p: AdminSsoProvider) {
    setDeleting(null);
    setSaving(true);
    try {
      await adminCall(() => apiDelete(`/admin/sso/providers/${encodeURIComponent(p.id)}`));
      toast.success(t("providerDeleted"));
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ["admin"] }),
        queryClient.invalidateQueries({ queryKey: ["sso-status"] }),
      ]);
    } catch (err) {
      toast.error(err instanceof Error ? err.message : t("saveFailed"));
    } finally {
      setSaving(false);
    }
  }

  const adminProviders = admin.data?.providers ?? [];

  return (
    <SettingsSection id="setting-sso-admin" card={false}>
      <div className="space-y-3">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div>
            <h4 className="text-sm font-semibold">{t("adminTitle")}</h4>
            <p className="mt-0.5 text-xs text-muted-foreground">{t("adminDescription")}</p>
          </div>
          <Button size="sm" variant="outline" onClick={openCreate} disabled={!admin.data}>
            <Plus className="mr-1.5 size-3.5" />
            {t("addProvider")}
          </Button>
        </div>

        {admin.isError && (
          <div role="alert" className="rounded-lg border border-destructive/40 bg-destructive/10 p-4 text-sm">
            <p className="text-destructive">{errorMessage(admin.error) || t("loadFailed")}</p>
            <Button size="sm" variant="outline" className="mt-2" onClick={() => void admin.refetch()}>
              {t("retry")}
            </Button>
          </div>
        )}

        {editing && (
          <div className="rounded-lg border border-border bg-card/40 p-4">
            <div className="mb-4 text-sm font-medium">{editing === "new" ? t("addProvider") : t("editProvider")}</div>
            <div className="grid gap-4 sm:grid-cols-2">
              <div className="space-y-1.5">
                <Label htmlFor="sso-provider-id">{t("providerId")}</Label>
                <Input
                  id="sso-provider-id"
                  value={form.id}
                  disabled={editing !== "new" || saving}
                  placeholder="microsoft"
                  onChange={(e) => updateForm("id", e.target.value.toLowerCase())}
                />
                <p className="text-xs text-muted-foreground">{t("providerIdHint")}</p>
              </div>
              <div className="space-y-1.5">
                <Label htmlFor="sso-display-name">{t("displayName")}</Label>
                <Input
                  id="sso-display-name"
                  value={form.displayName}
                  disabled={saving}
                  placeholder="Microsoft"
                  onChange={(e) => updateForm("displayName", e.target.value)}
                />
              </div>
              <div className="space-y-1.5 sm:col-span-2">
                <Label htmlFor="sso-issuer">{t("issuer")}</Label>
                <Input
                  id="sso-issuer"
                  value={form.issuer}
                  disabled={saving}
                  placeholder="https://login.microsoftonline.com/common/v2.0"
                  onChange={(e) => updateForm("issuer", e.target.value)}
                />
                <p className="text-xs text-muted-foreground">{t("issuerHint")}</p>
              </div>
              <div className="space-y-1.5">
                <Label htmlFor="sso-client-id">{t("clientId")}</Label>
                <Input id="sso-client-id" value={form.clientId} disabled={saving} onChange={(e) => updateForm("clientId", e.target.value)} />
              </div>
              <div className="space-y-1.5">
                <Label htmlFor="sso-client-secret">{t("clientSecret")}</Label>
                <Input
                  id="sso-client-secret"
                  type="password"
                  autoComplete="new-password"
                  value={form.clientSecret}
                  disabled={saving || form.clearSecret}
                  placeholder={editing !== "new" && editing.hasSecret ? t("secretKeepPlaceholder") : t("secretPlaceholder")}
                  onChange={(e) => updateForm("clientSecret", e.target.value)}
                />
                {editing !== "new" && editing.hasSecret && (
                  <label className="flex items-center gap-2 text-xs text-muted-foreground">
                    <input
                      type="checkbox"
                      checked={form.clearSecret}
                      disabled={saving}
                      onChange={(e) => updateForm("clearSecret", e.target.checked)}
                    />
                    {t("clearSecret")}
                  </label>
                )}
              </div>
              <div className="space-y-1.5 sm:col-span-2">
                <Label htmlFor="sso-redirect-uri">{t("redirectUri")}</Label>
                <Input
                  id="sso-redirect-uri"
                  value={form.redirectUri}
                  disabled={saving}
                  placeholder="https://mail.example.com/api/auth/oidc/google/callback"
                  onChange={(e) => updateForm("redirectUri", e.target.value)}
                />
                <p className="text-xs text-muted-foreground">{t("redirectUriHint")}</p>
              </div>
              <div className="space-y-1.5 sm:col-span-2">
                <Label htmlFor="sso-scopes">{t("scopes")}</Label>
                <Input id="sso-scopes" value={form.scopes} disabled={saving} onChange={(e) => updateForm("scopes", e.target.value)} />
                <p className="text-xs text-muted-foreground">{t("scopesHint")}</p>
              </div>
              <label className="flex items-center gap-2 text-sm sm:col-span-2">
                <input
                  type="checkbox"
                  checked={form.enabled}
                  disabled={saving}
                  onChange={(e) => updateForm("enabled", e.target.checked)}
                />
                {t("enabled")}
              </label>
              <div className="space-y-1 sm:col-span-2">
                <label className="flex items-center gap-2 text-sm">
                  <input
                    type="checkbox"
                    checked={form.trustedAdminTwoStep}
                    disabled={saving}
                    onChange={(e) => updateForm("trustedAdminTwoStep", e.target.checked)}
                  />
                  {t("trustedAdminTwoStep")}
                </label>
                <p className="text-xs text-muted-foreground">{t("trustedAdminTwoStepHint")}</p>
              </div>
            </div>
            {formError && (
              <p role="alert" className="mt-3 text-xs text-destructive">
                {formError}
              </p>
            )}
            <div className="mt-4 flex gap-2">
              <Button size="sm" disabled={saving} onClick={() => void save()}>
                {saving && <Loader2 className="mr-1.5 size-3.5 animate-spin" />}
                {t("save")}
              </Button>
              <Button size="sm" variant="ghost" disabled={saving} onClick={() => setEditing(null)}>
                {tc("cancel")}
              </Button>
            </div>
          </div>
        )}

        {admin.isLoading ? (
          <div className="rounded-lg border border-border bg-card/40 p-4 text-sm text-muted-foreground">{tc("loading")}</div>
        ) : admin.isError ? null : adminProviders.length === 0 && !editing ? (
          <div className="rounded-lg border border-border bg-card/40 p-4 text-sm text-muted-foreground">{t("noProviders")}</div>
        ) : (
          <SettingsCard>
            {adminProviders.map((p) => (
              <div key={p.id} className="flex flex-wrap items-center justify-between gap-3 p-4">
                <div className="min-w-0">
                  <div className="flex items-center gap-2 text-sm font-medium">
                    {p.displayName}
                    <span className="font-mono text-xs text-muted-foreground">{p.id}</span>
                    <StatusBadge tone={p.enabled ? "ok" : "muted"}>
                      {p.enabled ? t("enabled") : tc("off")}
                    </StatusBadge>
                    {p.trustedAdminTwoStep && (
                      <StatusBadge tone="muted">{t("trustedAdminBadge")}</StatusBadge>
                    )}
                  </div>
                  <div className="mt-0.5 truncate text-xs text-muted-foreground">{p.issuer}</div>
                </div>
                <div className="flex gap-2">
                  <Button size="sm" variant="outline" disabled={saving} onClick={() => openEdit(p)}>
                    {tc("change")}
                  </Button>
                  <Button size="sm" variant="destructive" disabled={saving} onClick={() => setDeleting(p)}>
                    <Trash2 className="size-3.5" />
                    {tc("delete")}
                  </Button>
                </div>
              </div>
            ))}
          </SettingsCard>
        )}
      </div>

      {policy.data && (
        <div className="space-y-3">
          <div>
            <h4 className="text-sm font-semibold">{t("policyTitle")}</h4>
            <p className="mt-0.5 text-xs text-muted-foreground">{t("policyDescription")}</p>
          </div>
          {policy.data.override && (
            <div
              role="status"
              className="rounded-lg border border-amber-500/30 bg-amber-500/10 p-3 text-xs text-amber-800 dark:text-amber-300"
            >
              {t("policyOverrideNotice")}
            </div>
          )}
          <SettingsCard>
            <div className="space-y-2 p-4">
              <label className="flex items-center gap-2 text-sm font-medium">
                <input
                  type="checkbox"
                  checked={policy.data.ssoOnly}
                  disabled={policySaving || (!policy.data.ssoOnly && !policy.data.canEnable)}
                  onChange={(e) => {
                    if (e.target.checked) setConfirmEnablePolicy(true);
                    else void updatePolicy(false);
                  }}
                />
                {t("ssoOnly")}
              </label>
              <p className="text-xs text-muted-foreground">{t("ssoOnlyDescription")}</p>
              {!policy.data.ssoOnly && (
                <ul className="mt-2 space-y-1 text-xs text-muted-foreground">
                  <li className={policy.data.directoryConfigured ? "text-foreground" : ""}>
                    {policy.data.directoryConfigured ? "✓ " : "• "}
                    {t("preconditionDirectory")}
                  </li>
                  <li className={policy.data.publicUrlConfigured ? "text-foreground" : ""}>
                    {policy.data.publicUrlConfigured ? "✓ " : "• "}
                    {t("preconditionPublicUrl")}
                  </li>
                  <li className={policy.data.mailboxConfigured ? "text-foreground" : ""}>
                    {policy.data.mailboxConfigured ? "✓ " : "• "}
                    {t("preconditionMailbox")}
                  </li>
                  <li className={policy.data.enabledProviders > 0 ? "text-foreground" : ""}>
                    {policy.data.enabledProviders > 0 ? "✓ " : "• "}
                    {t("preconditionProvider")}
                  </li>
                  <li className={policy.data.currentAdminQualified && policy.data.currentSessionOidc ? "text-foreground" : ""}>
                    {policy.data.currentAdminQualified && policy.data.currentSessionOidc ? "✓ " : "• "}
                    {t("preconditionAdmin")}
                  </li>
                </ul>
              )}
              {policy.data.unlinkedAdmins.length > 0 && (
                <p className="text-xs text-muted-foreground">
                  {t("unlinkedAdmins", { users: policy.data.unlinkedAdmins.join(", ") })}
                </p>
              )}
              {policy.data.active && policy.data.unlinkedUsers.length > 0 && (
                <p className="text-xs text-muted-foreground">
                  {t("unlinkedUsers", {
                    count: policy.data.unlinkedUsers.length,
                    users: policy.data.unlinkedUsers.slice(0, 5).join(", "),
                  })}
                </p>
              )}
            </div>
          </SettingsCard>
        </div>
      )}

      <AlertDialog
        open={confirmEnablePolicy}
        onCancel={() => setConfirmEnablePolicy(false)}
        title={t("enableSsoOnlyTitle")}
        description={t("enableSsoOnlyDescription")}
        confirmLabel={t("enableSsoOnly")}
        destructive
        onConfirm={() => void updatePolicy(true)}
      />
      <AlertDialog
        open={deleting !== null}
        onCancel={() => setDeleting(null)}
        title={t("deleteProviderTitle")}
        description={t("deleteProviderDescription", { provider: deleting?.displayName ?? "" })}
        confirmLabel={tc("delete")}
        destructive
        onConfirm={() => deleting && void removeProvider(deleting)}
      />
      <ReauthDialog />
    </SettingsSection>
  );
}

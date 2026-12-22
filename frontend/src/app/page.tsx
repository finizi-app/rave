"use client";

import { Suspense, useEffect, useRef, useState, type FormEvent } from "react";
import { mailUrlKeepingView } from "@/lib/urlState";
import { applyViewFromHash } from "@/hooks/useUrlSync";
import { useRouter, useSearchParams } from "next/navigation";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { LOGIN_INPUT_PROPS } from "@/lib/loginInput";
import { apiGet, apiPost, fetchAccounts } from "@/lib/api";
import type { HealthResponse } from "@/types/pgp";
import { useAuthStore } from "@/stores/useAuthStore";
import { useQueryClient } from "@tanstack/react-query";
import { dropCache } from "@/lib/persistCache";
import { ApiRequestError, errorMessage } from "@/lib/apiErrors";
import { useTranslations } from "@/lib/i18n";
import type {
  LoginResponse,
  LoginSuccess,
  PasskeyLoginBeginResponse,
  SecondFactorChallenge,
  SecondFactorMethod,
} from "@/types/mfa";
import { prepareRequestOptions, serializeAssertion, webauthnAvailable } from "@/lib/webauthn";
import { FirstAdminSetup, type SetupStatus } from "@/components/shared/FirstAdminSetup";
import {
  fetchPasskeyChallenge,
  isMfaRequired,
  mfaMethods,
  PasskeyNotCompleted,
  signInWithPasskey,
} from "@/lib/secondFactorSignIn";

// ---------------------------------------------------------------------------
// Misc
// ---------------------------------------------------------------------------

type LoginStep = "email" | "password" | "totp" | "passkey";

const SSO_REDIRECT_KEY = "rave-sso-redirect";
const SSO_REDIRECT_WINDOW_MS = 60_000;

/** Recent automatic SSO redirects in this tab (survives a reload loop). */
function recentSsoRedirects(): number {
  try {
    const raw = sessionStorage.getItem(SSO_REDIRECT_KEY);
    if (!raw) return 0;
    const parsed = JSON.parse(raw) as { count?: unknown; at?: unknown };
    if (typeof parsed.at !== "number" || Date.now() - parsed.at > SSO_REDIRECT_WINDOW_MS) return 0;
    return typeof parsed.count === "number" ? parsed.count : 0;
  } catch {
    return 0;
  }
}

function recordSsoRedirect(attempt: number) {
  try {
    sessionStorage.setItem(SSO_REDIRECT_KEY, JSON.stringify({ count: attempt, at: Date.now() }));
  } catch {
    // sessionStorage can be unavailable (private mode): the redirect still works.
  }
}

function clearSsoRedirectAttempts() {
  try {
    sessionStorage.removeItem(SSO_REDIRECT_KEY);
  } catch {
    // Nothing to clear.
  }
}

/** How long the sign-in page waits for `/auth/providers` before it shows the
 *  normal sign-in; an SSO-only answer that comes later still switches over. */
const PROVIDERS_WAIT_MS = 3000;

// ---------------------------------------------------------------------------
// Page
// ---------------------------------------------------------------------------

function HomeContent() {
  const t = useTranslations("auth");
  const td = useTranslations("demo");
  const tc = useTranslations("common");
  const router = useRouter();
  const searchParams = useSearchParams();
  const queryClient = useQueryClient();
  const setAccounts = useAuthStore((s) => s.setAccounts);
  const setActiveAccount = useAuthStore((s) => s.setActiveAccount);

  const [checking, setChecking] = useState(true);
  // The public demo (DEMO_MODE): signing in to the shared account by itself.
  const [demo, setDemo] = useState<"no" | "signing-in" | "failed">("no");
  const [step, setStep] = useState<LoginStep>("email");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [remember, setRemember] = useState(false);
  const ssoOutcome = searchParams.get("sso_login");
  const urlError = !ssoOutcome
    ? null
    : ssoOutcome === "unlinked"
      ? t("ssoNotLinked")
      : ssoOutcome === "cancelled"
        ? t("ssoCancelled")
        : ssoOutcome === "expired"
          ? t("ssoExpired")
          : ssoOutcome === "unavailable"
            ? t("ssoUnavailable")
            : t("ssoSignInFailed");
  const [error, setError] = useState<string | null>(urlError);
  const [loading, setLoading] = useState(false);
  const [totpCode, setTotpCode] = useState("");
  const [supportsPasskey] = useState(webauthnAvailable);
  // The second factors the account offers (passkey, totp) once the server asked.
  const [methods, setMethods] = useState<SecondFactorMethod[]>([]);
  // No users on the server yet: "Create the first administrator" first.
  const [setup, setSetup] = useState<SetupStatus | null>(null);
  // Enabled OIDC providers for the login page (only offered when the server
  // can use the bundled Dovecot mailbox path).
  const [ssoProviders, setSsoProviders] = useState<Array<{ id: string; display_name: string }>>([]);
  const [ssoOnly, setSsoOnly] = useState(false);
  const [ssoLoaded, setSsoLoaded] = useState(false);
  const signedOut = searchParams.get("signed_out") === "1";
  const ssoAutoBlocked =
    ssoLoaded && ssoOnly && ssoProviders.length === 1 && recentSsoRedirects() >= 1;
  // The first administrator was just made: said above the sign-in.
  const [notice, setNotice] = useState<string | null>(null);

  const totpInputRef = useRef<HTMLInputElement>(null);
  const abortRef = useRef<AbortController | null>(null);
  const hiddenPasswordRef = useRef<HTMLInputElement>(null);
  const ssoRedirectedRef = useRef(false);

  useEffect(() => {
    let cancelled = false;
    fetchAccounts()
      .then(async (data) => {
        if (!cancelled) {
          if (data.accounts.length > 0) {
            applyViewFromHash();
            router.replace(mailUrlKeepingView());
          } else {
            const health = await apiGet<HealthResponse>("/health").catch(() => null);
            if (cancelled) return;
            if (health?.capabilities.includes("demo")) {
              setDemo("signing-in");
              void demoSignIn();
            } else if (health?.capabilities.includes("admin")) {
              const status = await apiGet<SetupStatus>("/setup").catch(() => null);
              if (cancelled) return;
              if (status?.needed) setSetup(status);
            }
            setChecking(false);
          }
        }
      })
      .catch(() => {
        if (!cancelled) setChecking(false);
      });
    return () => {
      cancelled = true;
    };
    // demoSignIn only uses setters and the router: once, on the first check.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [router]);

  useEffect(() => {
    let cancelled = false;
    // A slow answer must not hold the page: after a short wait the normal
    // sign-in shows, and an SSO-only answer arriving later still redirects.
    const waited = setTimeout(() => {
      if (!cancelled) setSsoLoaded(true);
    }, PROVIDERS_WAIT_MS);
    apiGet<{
      providers?: Array<{ id: string; display_name: string }>;
      ssoOnly?: boolean;
    }>("/auth/providers")
      .then((data) => {
        if (cancelled) return;
        setSsoProviders(data?.providers ?? []);
        setSsoOnly(Boolean(data?.ssoOnly));
      })
      .catch(() => {})
      .finally(() => {
        clearTimeout(waited);
        if (!cancelled) setSsoLoaded(true);
      });
    return () => {
      cancelled = true;
      clearTimeout(waited);
    };
  }, []);

  useEffect(() => {
    if (signedOut) clearSsoRedirectAttempts();
  }, [signedOut]);

  useEffect(() => {
    if (ssoOutcome) {
      window.history.replaceState(null, "", window.location.pathname + window.location.hash);
    }
  }, [ssoOutcome]);

  // SSO-only: skip the sign-in page. One provider redirects immediately;
  // several offer only a provider choice below. Never while an SSO error or
  // an explicit sign-out is being shown (that would loop straight back in),
  // and only once per short window so a session cookie that does not stick
  // falls back to the provider button instead of looping forever.
  useEffect(() => {
    if (checking || !ssoLoaded || !ssoOnly || demo !== "no" || setup || signedOut || error || ssoAutoBlocked) return;
    if (ssoProviders.length === 1 && !ssoRedirectedRef.current) {
      const attempts = recentSsoRedirects();
      ssoRedirectedRef.current = true;
      recordSsoRedirect(attempts + 1);
      window.location.assign(
        `${process.env.NEXT_PUBLIC_BASE_PATH || ""}/api/auth/oidc/${encodeURIComponent(ssoProviders[0].id)}/start`,
      );
    }
  }, [checking, ssoLoaded, ssoOnly, demo, setup, signedOut, error, ssoAutoBlocked, ssoProviders]);

  function startSso(providerId: string) {
    clearSsoRedirectAttempts();
    window.location.assign(
      `${process.env.NEXT_PUBLIC_BASE_PATH || ""}/api/auth/oidc/${encodeURIComponent(providerId)}/start`,
    );
  }

  useEffect(() => {
    if (step === "totp" && totpInputRef.current) {
      totpInputRef.current.focus();
    }
  }, [step]);

  // The demo: sign in to the shared account without typing (POST /auth/demo).
  // The docs show the demo in two frames at once (phone and desktop), which
  // share this origin's cookies and storage: one signs in at a time (Web
  // Locks), and a frame that finds an account already signed in uses it.
  async function demoSignIn() {
    setDemo("signing-in");
    const signIn = async () => {
      const existing = await fetchAccounts();
      if (existing.accounts.length > 0) return existing.accounts[0].id;
      const success = await apiPost<LoginSuccess>("/auth/demo", {});
      return success.account.id;
    };
    try {
      const accountId = navigator.locks
        ? await navigator.locks.request("rave-demo-sign-in", signIn)
        : await signIn();
      const accountsData = await fetchAccounts();
      setAccounts(accountsData.accounts);
      await dropCache(accountId);
      setActiveAccount(accountId);
      queryClient.clear();
      applyViewFromHash();
      router.replace(mailUrlKeepingView());
    } catch {
      setDemo("failed");
    }
  }

  // Attempt a passkey ceremony for the given email.
  // Silently transitions to the password step on any failure.
  async function attemptPasskey(emailValue: string) {
    if (!supportsPasskey) {
      setStep("password");
      return;
    }

    setLoading(true);
    setError(null);

    try {
      const begin = await apiPost<PasskeyLoginBeginResponse>(
        "/auth/mfa/passkey/login/begin",
        { email: emailValue },
      );

      const abort = new AbortController();
      abortRef.current = abort;

      let cred: PublicKeyCredential;
      try {
        cred = (await navigator.credentials.get({
          publicKey: prepareRequestOptions(begin.options.publicKey),
          signal: abort.signal,
        })) as PublicKeyCredential;
      } catch {
        setStep("password");
        setLoading(false);
        return;
      }

      if (!cred) {
        setStep("password");
        setLoading(false);
        return;
      }

      const serialized = serializeAssertion(cred);

      const response = await apiPost<LoginSuccess>(
        "/auth/mfa/passkey/login/complete",
        {
          nonce: begin.nonce,
          credential: serialized as unknown as Record<string, unknown>,
          remember,
        },
      );

      const accountsData = await fetchAccounts();
      setAccounts(accountsData.accounts);
      await dropCache(response.account.id);
      setActiveAccount(response.account.id);
      queryClient.clear();
      applyViewFromHash();
      router.push(mailUrlKeepingView());
    } catch (err) {
      // A passkey tied to an old password says so; other failures (no passkey
      // for this address, ...) just go on to the password.
      if (err instanceof ApiRequestError && err.code === "PASSKEY_CREDENTIAL_STALE") setError(err.message);
      setStep("password");
      setLoading(false);
    } finally {
      abortRef.current = null;
    }
  }

  async function handleEmailContinue(e: FormEvent) {
    e.preventDefault();
    // Capture autofilled password into state so the password step is pre-filled
    // if the passkey attempt fails or is cancelled. Always try passkey first.
    const autofilled = hiddenPasswordRef.current?.value ?? "";
    if (autofilled) setPassword(autofilled);
    await attemptPasskey(email);
  }

  function loginPayload(): Record<string, unknown> {
    return { email, password, remember };
  }

  async function finishSignIn(success: LoginSuccess) {
    const accountsData = await fetchAccounts();
    setAccounts(accountsData.accounts);
    await dropCache(success.account.id);
    setActiveAccount(success.account.id);
    queryClient.clear();
    applyViewFromHash();
    router.push(mailUrlKeepingView());
  }

  /** The server asks for a second factor: the passkey first when there is one. */
  function askSecondFactor(response: LoginResponse) {
    if (!isMfaRequired(response)) return false;
    const offered = mfaMethods(response).filter((m) => m !== "passkey" || supportsPasskey);
    setMethods(offered);
    if (offered[0] === "passkey" && response.passkey) {
      setStep("passkey");
      void runPasskey(response.passkey);
    } else {
      setStep("totp");
      setLoading(false);
    }
    return true;
  }

  /** Confirm with a passkey: `challenge`, or a fresh one from the server. */
  async function runPasskey(challenge?: SecondFactorChallenge) {
    setLoading(true);
    setError(null);
    try {
      let current = challenge;
      if (!current) {
        const fetched = await fetchPasskeyChallenge(loginPayload());
        // Two-step verification was turned off meanwhile: the server signed
        // the account in with the password alone.
        if (fetched.kind === "signedIn") {
          await finishSignIn(fetched.success);
          return;
        }
        current = fetched.challenge ?? undefined;
      }
      if (!current) throw new PasskeyNotCompleted();
      const response = await signInWithPasskey(loginPayload(), current);
      if (isMfaRequired(response)) throw new PasskeyNotCompleted();
      await finishSignIn(response as LoginSuccess);
    } catch (err) {
      setError(
        err instanceof PasskeyNotCompleted
          ? t("passkeyNotCompleted")
          : err instanceof ApiRequestError && err.code === "INVALID_CREDENTIALS"
            ? t("wrongPasswordOrPasskey")
            : errorMessage(err),
      );
      setLoading(false);
    }
  }

  async function handlePasswordSubmit(e: FormEvent) {
    e.preventDefault();
    setLoading(true);
    setError(null);

    const payload = loginPayload();
    if (step === "totp" && totpCode.trim()) payload.totp_code = totpCode.replace(/\s/g, "");

    try {
      const response = await apiPost<LoginResponse>("/auth/login", payload);
      if (askSecondFactor(response)) return;
      await finishSignIn(response as LoginSuccess);
    } catch (err) {
      // On the code step a rejection is the password or the code: the server
      // does not say which.
      setError(
        step === "totp" && err instanceof ApiRequestError && err.code === "INVALID_CREDENTIALS"
          ? t("wrongPasswordOrCode")
          : errorMessage(err),
      );
      setLoading(false);
    }
  }

  function backToEmail() {
    setStep("email");
    setPassword("");
    setTotpCode("");
    setMethods([]);
    setError(null);
  }

  if (demo !== "no" && !checking) {
    return (
      <div className="flex min-h-screen flex-col items-center justify-center gap-4 bg-background px-4 text-center">
        {demo === "signing-in" ? (
          <>
            <div className="size-8 animate-spin rounded-full border-4 border-muted border-t-primary" />
            <p className="text-sm text-muted-foreground">{td("signingIn")}</p>
          </>
        ) : (
          <>
            <p className="text-sm text-foreground">{td("signInFailed")}</p>
            <Button onClick={() => void demoSignIn()}>{td("retry")}</Button>
          </>
        )}
      </div>
    );
  }

  if (checking || !ssoLoaded) {
    return (
      <div className="flex min-h-screen items-center justify-center bg-background">
        <div className="size-8 animate-spin rounded-full border-4 border-muted border-t-primary" />
      </div>
    );
  }

  if (setup) {
    return (
      <FirstAdminSetup
        status={setup}
        onCreated={(login, newPassword) => {
          setSetup(null);
          setEmail(login);
          setPassword(newPassword);
          setError(null);
          setStep("password");
          setNotice(t("setup.created", { login }));
        }}
        onClosed={() => {
          setSetup(null);
          setNotice(t("setup.closed"));
        }}
      />
    );
  }

  if (ssoOnly) {
    const providerButtons = (retry = false) =>
      ssoProviders.length === 0 ? (
        <p role="alert" className="text-sm text-destructive">
          {t("ssoNoProvider")}
        </p>
      ) : (
        <div className="flex flex-col gap-3">
          {ssoProviders.map((provider) => (
            <Button
              key={provider.id}
              type="button"
              variant={retry ? "outline" : "default"}
              className="w-full"
              size="lg"
              onClick={() => startSso(provider.id)}
            >
              {retry ? t("ssoRetry") : t("continueWithProvider", { provider: provider.display_name })}
            </Button>
          ))}
        </div>
      );
    const showProviders = signedOut || Boolean(error) || ssoProviders.length !== 1 || ssoAutoBlocked;
    return (
      <div className="flex min-h-screen items-center justify-center bg-background px-4">
        <div className="w-full max-w-sm">
          <div className="mb-8 text-center">
            <h1 className="text-3xl font-bold tracking-tight text-foreground">Rave</h1>
          </div>
          <Card className="rounded-lg">
            <CardHeader>
              <CardTitle className="text-lg">
                {signedOut ? t("ssoSignedOutTitle") : t("ssoOnlyTitle")}
              </CardTitle>
              <CardDescription>
                {signedOut
                  ? t("ssoSignedOutDescription")
                  : error || ssoAutoBlocked
                    ? t("ssoOnlyDescription")
                    : ssoProviders.length === 1
                      ? t("ssoRedirecting")
                      : t("ssoOnlyDescription")}
              </CardDescription>
            </CardHeader>
            <CardContent>
              {error && (
                <div role="alert" className="mb-4 rounded-md bg-destructive/10 px-4 py-3 text-sm text-destructive wrap-anywhere">
                  {error}
                </div>
              )}
              {showProviders ? (
                providerButtons(Boolean(error) || ssoAutoBlocked)
              ) : (
                <div className="flex justify-center py-4">
                  <div className="size-6 animate-spin rounded-full border-4 border-muted border-t-primary" />
                </div>
              )}
            </CardContent>
          </Card>
        </div>
      </div>
    );
  }

  return (
    <div className="flex min-h-screen items-center justify-center bg-background px-4">
      <div className="w-full max-w-sm">
        {/* Branding */}
        <div className="mb-8 text-center">
          <h1 className="text-3xl font-bold tracking-tight text-foreground">
            Rave
          </h1>
          <p className="mt-2 text-sm text-muted-foreground">
            {t("tagline")}
          </p>
        </div>

        <Card className="rounded-lg">
          <CardHeader>
            <CardTitle className="text-lg">
              {step === "totp" || step === "passkey" ? t("twoFactorTitle") : t("welcome")}
            </CardTitle>
            <CardDescription>
              {step === "email" && t("enterEmail")}
              {step === "totp" && t("enterCode")}
              {step === "passkey" && t("confirmWithPasskey")}
              {step === "password" && (
                <>
                  {t.rich("signingInAs", {
                    email,
                    b: (chunks) => <span className="font-medium text-foreground">{chunks}</span>,
                  })}
                  {" - "}
                  <button
                    type="button"
                    onClick={() => { setStep("email"); setPassword(""); setError(null); }}
                    className="text-primary hover:underline"
                  >
                    {tc("change")}
                  </button>
                </>
              )}
            </CardDescription>
          </CardHeader>

          <CardContent>
            {notice && !error && (
              <div role="status" className="mb-4 rounded-md bg-primary/10 px-4 py-3 text-sm text-foreground wrap-anywhere">
                {notice}
              </div>
            )}
            {error && (
              <div className="mb-4 rounded-md bg-destructive/10 px-4 py-3 text-sm text-destructive wrap-anywhere">
                {error}
              </div>
            )}

            {/* ---- Email step ---- */}
            {step === "email" && (
              <form onSubmit={handleEmailContinue} className="flex flex-col gap-4">
                <div className="flex flex-col gap-2">
                  <Label htmlFor="email">{t("email")}</Label>
                  <Input
                    id="email"
                    {...LOGIN_INPUT_PROPS}
                    placeholder={t("emailPlaceholder")}
                    autoComplete="username"
                    required
                    disabled={loading}
                    value={email}
                    onChange={(e) => setEmail(e.target.value)}
                  />
                </div>

                {/* Zero-height container keeps the password field in the DOM with real dimensions
                    so password managers detect the email+password pair and offer autofill. */}
                <div className="h-0 overflow-hidden" aria-hidden="true">
                  <input
                    ref={hiddenPasswordRef}
                    type="password"
                    autoComplete="current-password"
                    tabIndex={-1}
                  />
                </div>

                <Button
                  type="submit"
                  className="w-full"
                  size="lg"
                  disabled={loading}
                >
                  {loading ? t("checking") : tc("continue")}
                </Button>

              </form>
            )}

            {step === "email" && ssoProviders.length > 0 && (
              <div className="mt-4 flex flex-col gap-3">
                <div className="flex items-center gap-3 text-xs text-muted-foreground">
                  <span className="h-px flex-1 bg-border" />
                  {tc("or")}
                  <span className="h-px flex-1 bg-border" />
                </div>
                {ssoProviders.map((provider) => (
                  <Button
                    key={provider.id}
                    type="button"
                    variant="outline"
                    className="w-full"
                    size="lg"
                    disabled={loading}
                    onClick={() =>
                      window.location.assign(
                        `${process.env.NEXT_PUBLIC_BASE_PATH || ""}/api/auth/oidc/${encodeURIComponent(provider.id)}/start`,
                      )
                    }
                  >
                    {t("continueWithProvider", { provider: provider.display_name })}
                  </Button>
                ))}
              </div>
            )}

            {/* ---- Password step ---- */}
            {step === "password" && (
              <form
                onSubmit={handlePasswordSubmit}
                className="flex flex-col gap-4"
              >
                <div className="flex flex-col gap-2">
                  <Label htmlFor="password">{t("password")}</Label>
                  <Input
                    id="password"
                    type="password"
                    placeholder={t("passwordPlaceholder")}
                    autoComplete="current-password"
                    required
                    disabled={loading}
                    value={password}
                    onChange={(e) => setPassword(e.target.value)}
                  />
                </div>

                <label
                  htmlFor="remember"
                  className="flex items-center gap-2 cursor-pointer select-none"
                >
                  <input
                    id="remember"
                    type="checkbox"
                    checked={remember}
                    onChange={(e) => setRemember(e.target.checked)}
                    disabled={loading}
                    className="size-4 rounded border-muted-foreground/40 accent-primary"
                  />
                  <span className="text-sm text-muted-foreground">
                    {t("keepSignedIn")}
                  </span>
                </label>

                <Button
                  type="submit"
                  className="w-full"
                  size="lg"
                  disabled={loading}
                >
                  {loading ? t("signingIn") : t("signIn")}
                </Button>

              </form>
            )}

            {/* ---- TOTP step ---- */}
            {step === "totp" && (
              <form
                onSubmit={handlePasswordSubmit}
                className="flex flex-col gap-4"
              >
                <div className="flex flex-col gap-2">
                  <Label htmlFor="totp_code">{t("verificationCode")}</Label>
                  <Input
                    ref={totpInputRef}
                    id="totp_code"
                    type="text"
                    inputMode="numeric"
                    placeholder="000 000"
                    maxLength={7}
                    autoComplete="one-time-code"
                    disabled={loading}
                    value={totpCode}
                    onChange={(e) =>
                      setTotpCode(e.target.value.replace(/[^0-9 ]/g, ""))
                    }
                    className="font-mono tracking-widest text-center text-lg"
                  />
                </div>

                <Button
                  type="submit"
                  className="w-full"
                  size="lg"
                  disabled={
                    loading || totpCode.replace(/\s/g, "").length !== 6
                  }
                >
                  {loading ? t("verifying") : t("verify")}
                </Button>

                {methods.includes("passkey") && (
                  <button
                    type="button"
                    onClick={() => {
                      setStep("passkey");
                      void runPasskey();
                    }}
                    disabled={loading}
                    className="text-sm text-primary hover:underline text-center"
                  >
                    {t("usePasskeyInstead")}
                  </button>
                )}

                <button
                  type="button"
                  onClick={backToEmail}
                  className="text-sm text-muted-foreground hover:text-foreground text-center transition-colors"
                >
                  {t("useDifferentAccount")}
                </button>
              </form>
            )}

            {/* ---- Passkey step (two-step verification) ---- */}
            {step === "passkey" && (
              <div className="flex flex-col gap-4">
                <Button
                  type="button"
                  className="w-full"
                  size="lg"
                  disabled={loading}
                  onClick={() => void runPasskey()}
                >
                  {loading ? t("waitingForPasskey") : t("usePasskey")}
                </Button>

                {methods.includes("totp") && (
                  <button
                    type="button"
                    onClick={() => {
                      setStep("totp");
                      setError(null);
                    }}
                    disabled={loading}
                    className="text-sm text-primary hover:underline text-center"
                  >
                    {t("useAuthenticatorApp")}
                  </button>
                )}

                <button
                  type="button"
                  onClick={backToEmail}
                  disabled={loading}
                  className="text-sm text-muted-foreground hover:text-foreground text-center transition-colors"
                >
                  {t("useDifferentAccount")}
                </button>
              </div>
            )}
          </CardContent>
        </Card>

        <p className="mt-6 text-center text-xs text-muted-foreground">
          {t("footer")}
        </p>
      </div>
    </div>
  );
}

/** The login page; useSearchParams needs a Suspense boundary for static export. */
export default function Home() {
  return (
    <Suspense
      fallback={
        <div className="flex min-h-screen items-center justify-center bg-background">
          <div className="size-8 animate-spin rounded-full border-4 border-muted border-t-primary" />
        </div>
      }
    >
      <HomeContent />
    </Suspense>
  );
}

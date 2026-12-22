/**
 * What the Add account dialog knows about each network beyond what its
 * bridge says: which sign-in methods to offer, warnings, and hints for the
 * cookie sign-in. Keys are the bridges' network ids (`m.bridge` protocol).
 */
import type { BridgeCookiesParams, BridgeLoginFlow } from "@/types/chat";

/** Networks you link like a computer to your phone (the rest: sign in to an account). */
/** The networks the stack has a bridge for (deploy/stack: CHAT_BRIDGES), in the order Settings lists them. */
export const STACK_NETWORKS = ["whatsapp", "signal", "telegram", "gmessages", "slack", "facebook", "instagram", "linkedin", "bluesky", "twitter"];

export const PHONE_NETWORKS = new Set(["whatsapp", "signal", "telegram", "gmessages"]);

/**
 * Networks with a known problem, shown with a "Beta" badge that links to the
 * GitHub issue. Chat itself is not beta; only these networks are. When an
 * issue is closed, delete its line here and the network's row in docs/chat.md
 * ("Known issues"); networks not listed get no badge.
 */
const KNOWN_ISSUES: Record<string, number> = {
  // Sign-in can drop and needs signing in again (upstream mautrix-gmessages).
  gmessages: 103,
  // mautrix-meta: encrypted Messenger chats need v0.2612.0.
  facebook: 43,
  instagram: 43,
};

/** The GitHub issue of a network's known problem, if it has one. */
export function knownIssueUrl(network: string): string | null {
  const issue = KNOWN_ISSUES[network.toLowerCase()];
  return issue ? `https://github.com/henrikekblad/rave/issues/${issue}` : null;
}

/** Networks that forbid third-party clients and have locked accounts for it (WhatsApp has its own text). */
export const UNOFFICIAL_NETWORKS = new Set(["facebook", "instagram", "twitter", "linkedin"]);

/**
 * Methods not offered: Telegram's bot token (a bot, not you), raw session
 * import, and its QR code, which fails for accounts on another data centre
 * than the bridge's first ("migration to 4 needed", mautrix-telegram
 * v0.2611.0); phone number and code works.
 */
const HIDDEN_FLOWS: Record<string, string[]> = {
  telegram: ["bot", "manual", "qr"],
};

/**
 * Methods the bridge has but does not list. Google Messages lists only the
 * Google account sign-in; QR pairing works too, but only older versions of
 * Messages still have the scanner under Device pairing.
 * `name`/`description` are translation keys.
 */
const EXTRA_FLOWS: Record<string, { id: string; nameKey: "gmessagesQr"; descriptionKey: "gmessagesQrDescription" }[]> = {
  gmessages: [{ id: "qr", nameKey: "gmessagesQr", descriptionKey: "gmessagesQrDescription" }],
};

/**
 * Methods offered under "Other ways to sign in", below the usual ones:
 * Google Messages' QR pairing (most versions of Messages no longer scan).
 */
const SECONDARY_FLOWS: Record<string, string[]> = {
  gmessages: ["qr"],
};

/** The sign-in methods to show first and those under "Other ways" (all first when none is usual). */
export function splitFlows(network: string, flows: BridgeLoginFlow[]): { main: BridgeLoginFlow[]; other: BridgeLoginFlow[] } {
  const secondary = SECONDARY_FLOWS[network] ?? [];
  const main = flows.filter((f) => !secondary.includes(f.id));
  if (main.length === 0) return { main: flows, other: [] };
  return { main, other: flows.filter((f) => secondary.includes(f.id)) };
}

/**
 * A note shown under a sign-in method, as a translation key: Slack's email
 * sign-in stops at a captcha Rave cannot show, and its "Slack app" method
 * signs in as a bot, not as you.
 */
export const FLOW_NOTES: Record<string, Record<string, "flowNoteSlackEmail" | "flowNoteSlackApp">> = {
  slack: { email: "flowNoteSlackEmail", app: "flowNoteSlackApp" },
};

/** The cookie-sign-in hint for a network, as a translation key, if it has one. */
export const COOKIE_HINTS: Record<string, "cookiesHintGmessages" | "cookiesHintMeta" | "cookiesHintSession"> = {
  gmessages: "cookiesHintGmessages",
  facebook: "cookiesHintMeta",
  instagram: "cookiesHintMeta",
  linkedin: "cookiesHintSession",
  twitter: "cookiesHintSession",
};

/**
 * Networks whose cookie sign-in the Android app cannot do: the sign-in is a
 * Google account, and Google refuses sign-ins inside an app's WebView.
 */
export const NO_APP_SIGN_IN = new Set(["gmessages"]);

/**
 * Google Messages' BotGuard step (mautrix-gmessages): sent when Google asks
 * for an attestation that only a webview can produce. The bridge reads
 * `{"error": …}` in the field as "the client could not do it" and ends the
 * sign-in with PAIR_ATTESTATION_REQUIRED.
 */
export const GMESSAGES_BOTGUARD_STEP = "fi.mau.gmessages.botguard";
export const GMESSAGES_BOTGUARD_FIELD = "botguard_token";
export const GMESSAGES_ATTESTATION_ERRCODE = "FI.MAU.GMESSAGES.PAIR_ATTESTATION_REQUIRED";

/** Whether a cookie step is Google Messages' BotGuard check. */
export function isBotGuardStep(stepId: string | undefined, params: BridgeCookiesParams | undefined): boolean {
  return stepId === GMESSAGES_BOTGUARD_STEP || (params?.fields ?? []).some((f) => f.id === GMESSAGES_BOTGUARD_FIELD);
}

/** The value telling the bridge the BotGuard check cannot run here. */
export function botGuardRefusal(): Record<string, string> {
  return { [GMESSAGES_BOTGUARD_FIELD]: JSON.stringify({ error: "BotGuard cannot run in a web browser" }) };
}

/**
 * Whether a cookie step needs an embedded browser Rave does not have: one
 * meant to run unseen (`hidden`), or a required field only a script in the
 * network's page can fill (`special` sources). In the Android app (`inApp`:
 * it can sign in to this network) a visible step with a script still works,
 * as the app runs `extract_js`; outside it, `js_required` alone is enough.
 */
export function cookieStepNeedsWebview(params: BridgeCookiesParams | undefined, inApp: boolean): boolean {
  if (!params) return false;
  if (params.hidden) return true;
  if (inApp && params.extract_js) return false;
  if (params.js_required) return true;
  return (params.fields ?? []).some((f) => f.required && (f.sources ?? []).length > 0 && (f.sources ?? []).every((s) => s.type === "special"));
}

/** Defaults for input fields the bridge leaves empty. */
const FIELD_DEFAULTS: Record<string, Record<string, string>> = {
  bluesky: { domain: "bsky.social" },
};

export function fieldDefault(network: string, fieldId: string): string | undefined {
  return FIELD_DEFAULTS[network]?.[fieldId];
}

/** The sign-in methods to offer, with names to show. */
export function loginFlows(
  network: string,
  flows: BridgeLoginFlow[] | null | undefined,
  t: (key: "gmessagesQr" | "gmessagesQrDescription") => string,
): BridgeLoginFlow[] {
  const hidden = HIDDEN_FLOWS[network] ?? [];
  const out = (flows ?? []).filter((f) => !hidden.includes(f.id));
  for (const extra of EXTRA_FLOWS[network] ?? []) {
    if (!out.some((f) => f.id === extra.id)) out.push({ id: extra.id, name: t(extra.nameKey), description: t(extra.descriptionKey) });
  }
  return out;
}

/** The sign-in page to open, if it is a plain https link. */
export function cookiesUrl(params: BridgeCookiesParams | undefined): string | null {
  try {
    const u = new URL(params?.url ?? "");
    return u.protocol === "https:" ? u.toString() : null;
  } catch {
    return null;
  }
}

/** What to type in the Network tab's filter box to find Slack's API requests. */
export const SLACK_API_FILTER = "slack.com/api";

/** The site whose requests carry the cookies: the most specific cookie domain, else the sign-in page's. */
export function cookiesHost(params: BridgeCookiesParams | undefined): string {
  const domains = (params?.fields ?? [])
    .flatMap((f) => f.sources ?? [])
    .map((s) => (s.cookie_domain ?? "").replace(/^\./, ""))
    .filter(Boolean)
    .sort((a, b) => b.length - a.length);
  if (domains[0]) return domains[0];
  const url = cookiesUrl(params);
  return url ? new URL(url).hostname.replace(/^(www|accounts)\./, "") : "";
}

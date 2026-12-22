/**
 * The Activity log's filters (Settings → Server → Activity, #113), kept in the
 * URL with the tab (#/settings/activity?source=account:3&kind=cleanup,mirror)
 * so a filtered log is a link: Settings → Server → Status and Settings →
 * Accounts open it filtered to one connected account.
 */
import { useUiStore } from "@/stores/useUiStore";
import { goToView } from "@/lib/crossView";

export const ACTIVITY_TAB = "activity";

/** Jobs (backend activity_log::kind), in the order the filter lists them. */
export const ACTIVITY_KINDS = ["fetch", "backfill", "import", "cleanup", "mirror", "import_cleanup", "spam", "quiet", "invitations", "calendar_mail"] as const;
/** How a job went (backend activity_log::outcome). */
export const ACTIVITY_OUTCOMES = ["ok", "recovered", "failed", "interrupted", "stopped", "waiting", "blocked", "running"] as const;
/** The kinds that change mail at the source ("Changes at source"). */
export const SOURCE_CHANGE_KINDS = ["cleanup", "mirror", "import_cleanup", "spam"] as const;

export interface ActivityFilters {
  /** "account:<id>" or null for every source. */
  source: string | null;
  kinds: string[];
  outcomes: string[];
  /** Days as YYYY-MM-DD, local time; null: open. */
  from: string | null;
  to: string | null;
  /** Only what changed mail at the source. */
  changes: boolean;
  /** The hourly summaries of quiet checks too. */
  quiet: boolean;
  /** Words in a message's subject or sender. */
  q: string;
}

export const NO_FILTERS: ActivityFilters = { source: null, kinds: [], outcomes: [], from: null, to: null, changes: false, quiet: false, q: "" };

const DAY = /^\d{4}-\d{2}-\d{2}$/;
const list = (v: string | null, allowed: readonly string[]) =>
  (v ?? "").split(",").filter((k, i, all) => allowed.includes(k) && all.indexOf(k) === i);

/** The filters in a tab query string (unknown values dropped). */
export function parseActivityFilters(query: string): ActivityFilters {
  const p = new URLSearchParams(query);
  const source = p.get("source");
  const from = p.get("from");
  const to = p.get("to");
  return {
    source: source && /^[a-z_]+(:[^,\s]{1,64})?$/.test(source) ? source : null,
    kinds: list(p.get("kind"), ACTIVITY_KINDS),
    outcomes: list(p.get("outcome"), ACTIVITY_OUTCOMES),
    from: from && DAY.test(from) ? from : null,
    to: to && DAY.test(to) ? to : null,
    changes: p.get("changes") === "1",
    quiet: p.get("quiet") === "1",
    q: (p.get("q") ?? "").slice(0, 200),
  };
}

/** The tab query string of the filters ("" when none are set). */
export function activityFiltersQuery(f: ActivityFilters): string {
  const p = new URLSearchParams();
  if (f.source) p.set("source", f.source);
  if (f.kinds.length) p.set("kind", f.kinds.join(","));
  if (f.outcomes.length) p.set("outcome", f.outcomes.join(","));
  if (f.from) p.set("from", f.from);
  if (f.to) p.set("to", f.to);
  if (f.changes) p.set("changes", "1");
  if (f.quiet) p.set("quiet", "1");
  if (f.q.trim()) p.set("q", f.q.trim());
  return p.toString().replace(/%3A/g, ":").replace(/%2C/g, ",");
}

/** Unix seconds of the start of a local day (YYYY-MM-DD). */
export function dayStart(day: string): number {
  const [y, m, d] = day.split("-").map(Number);
  return Math.floor(new Date(y, m - 1, d).getTime() / 1000);
}

/** The API query of the filters (GET /api/activity), with a page cursor. */
export function activityApiQuery(f: ActivityFilters, cursor?: string | null): string {
  const p = new URLSearchParams();
  if (f.source) p.set("source", f.source);
  if (f.kinds.length) p.set("kind", f.kinds.join(","));
  if (f.outcomes.length) p.set("outcome", f.outcomes.join(","));
  if (f.from) p.set("from", String(dayStart(f.from)));
  // The whole of the last day.
  if (f.to) p.set("to", String(dayStart(f.to) + 86_400));
  if (f.changes) p.set("changes", "true");
  if (f.quiet) p.set("quiet", "true");
  if (f.q.trim()) p.set("q", f.q.trim());
  if (cursor) p.set("cursor", cursor);
  p.set("limit", "50");
  return p.toString();
}

/** The source filter of a connected account. */
export const accountSource = (id: number) => `account:${id}`;

/** Open the Activity log, filtered to a connected account (or as given). */
export function openActivity(filters: Partial<ActivityFilters> = {}): void {
  goToView("settings");
  useUiStore.getState().setSettingsTabQuery(ACTIVITY_TAB, activityFiltersQuery({ ...NO_FILTERS, ...filters }));
}

/** The link (hash) of the Activity log filtered so. */
export function activityHash(filters: Partial<ActivityFilters> = {}): string {
  const q = activityFiltersQuery({ ...NO_FILTERS, ...filters });
  return `#/settings/${ACTIVITY_TAB}${q ? `?${q}` : ""}`;
}

type CamelCase<S extends string> = S extends `${infer H}_${infer T}` ? `${H}${Capitalize<CamelCase<T>>}` : S;

/** The message key for a kind or trigger name from the server ("import_cleanup" → "importCleanup"). */
export const messageKey = <S extends string>(s: S) => s.replace(/_([a-z])/g, (_, c: string) => c.toUpperCase()) as CamelCase<S>;

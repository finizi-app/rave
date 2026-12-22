"use client";

import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { apiGet, apiPut } from "@/lib/api";
import { activityApiQuery, type ActivityFilters } from "@/lib/activityFilters";

/**
 * The Activity log (backend GET /api/activity, activity_log.rs; docs
 * "Activity"): what Rave did on the user's behalf, newest first, a page at a
 * time. Not to be mixed up with a board's activity (useBoardActivity).
 */

/** One entry. */
export interface ActivityEntry {
  id: number;
  /** Unix seconds: started (a quiet summary: its first check). */
  at: number;
  /** Ended or last updated (a quiet summary: its last check). */
  last_at: number;
  source: string;
  source_id: string;
  /** The source's name at the time. */
  source_name: string;
  kind: string;
  trigger: string;
  outcome: string;
  folder: string | null;
  summary: string;
  /** Messages changed at the source (confirmed). */
  changes: number;
  /** Checks (or failed attempts) the row stands for. */
  checks: number;
  error_code: string | null;
  error: string | null;
  retry_at: number | null;
  /** Counts and the policy in effect then. */
  details: {
    counts?: Record<string, number | boolean>;
    policy?: Record<string, unknown>;
    folders?: { folder: string; counts: Record<string, number> }[];
    wait?: string;
    blocked?: string;
    /** A `recovered` retry: the dropped connection it picked up again. */
    dropped?: { at: number; error_code: string | null; error: string | null };
    /** Calendar mail (`invitations`, `calendar_mail`): the iTIP method and, for incoming, what became of it. */
    itip?: { method?: string; result?: string; who?: string | null };
  } | null;
  /** Messages listed under it. */
  messages: number;
}

export interface ActivityMessage {
  status: string;
  from_folder: string | null;
  to_folder: string | null;
  subject: string;
  sender: string;
  date: string;
  message_id: string | null;
}

export interface ActivitySource {
  source: string;
  id: string;
  name: string;
}

interface ActivityPage {
  entries: ActivityEntry[];
  next: string | null;
}

export interface ActivitySettings {
  retention_days: number;
  max_retention_days: number;
}

/** Query keys of the Activity log. */
export const activityLogKeys = {
  all: ["activity-log"] as const,
  list: (f: ActivityFilters) => [...activityLogKeys.all, "list", f] as const,
  messages: (id: number, q: string) => [...activityLogKeys.all, "messages", id, q] as const,
  sources: () => [...activityLogKeys.all, "sources"] as const,
  settings: () => [...activityLogKeys.all, "settings"] as const,
};

export function useActivityLog(filters: ActivityFilters) {
  return useInfiniteQuery({
    queryKey: activityLogKeys.list(filters),
    queryFn: ({ pageParam }) => apiGet<ActivityPage>(`/activity?${activityApiQuery(filters, pageParam)}`),
    initialPageParam: null as string | null,
    getNextPageParam: (last) => last.next,
    staleTime: 15_000,
  });
}

/** The messages of an entry (when it is expanded), those matching `q` when given. */
export function useActivityMessages(id: number, q: string, enabled: boolean) {
  return useQuery({
    queryKey: activityLogKeys.messages(id, q),
    queryFn: () =>
      apiGet<{ messages: ActivityMessage[] }>(`/activity/${id}/messages${q ? `?q=${encodeURIComponent(q)}` : ""}`).then((r) => r.messages),
    enabled,
    staleTime: 60_000,
  });
}

export function useActivitySources() {
  return useQuery({
    queryKey: activityLogKeys.sources(),
    queryFn: () => apiGet<{ sources: ActivitySource[] }>("/activity/sources").then((r) => r.sources),
    staleTime: 60_000,
  });
}

export function useActivitySettings() {
  return useQuery({ queryKey: activityLogKeys.settings(), queryFn: () => apiGet<ActivitySettings>("/settings/activity") });
}

export function useUpdateActivitySettings() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (retention_days: number) => apiPut<ActivitySettings>("/settings/activity", { retention_days }),
    onSuccess: (s) => {
      qc.setQueryData(activityLogKeys.settings(), s);
      // A shorter period drops old entries right away.
      void qc.invalidateQueries({ queryKey: [...activityLogKeys.all, "list"] });
    },
  });
}

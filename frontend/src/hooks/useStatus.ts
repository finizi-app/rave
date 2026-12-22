"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { apiGet, apiPost } from "@/lib/api";
import { timeZoneQuery } from "@/lib/timeZoneQuery";
import { useAuthStore } from "@/stores/useAuthStore";
import type { FilesUsage } from "@/types/files";

/** GET /api/status (backend routes/status.rs). Times are Unix seconds. */
export interface ServerStatus {
  version: string;
  sync: {
    idle: "connected" | "connecting" | "error" | "off";
    idle_since: number | null;
    idle_error: string | null;
    /** Failing since (Unix seconds): the first failure after the last connection. */
    idle_failing_since?: number | null;
    worker_running: boolean;
    last_sync: number | null;
    last_error: string | null;
    last_error_at: number | null;
  };
  background: {
    enabled: boolean;
    remembered: boolean;
    watching: boolean;
    last_client: number | null;
  };
  push: {
    available: boolean;
    devices: number;
    last_sent: number | null;
  };
  storage: {
    database_bytes: number;
    search_index_bytes: number;
    messages_cached: number;
    bodies_cached: number;
    indexed: number;
    rebuild_progress: number | null;
    /** Message bodies kept on the server (backend body_cache.rs). */
    body_cache?: BodyCacheStatus;
  };
  /** Files (FILES_ENABLED): what the user's files take and their quota; null when Files are off. */
  files?: FilesUsage | null;
  /** Other accounts mail is fetched from; null when the server has the feature off. */
  other_accounts?: {
    id: number;
    name: string;
    enabled: boolean;
    last_ok_at: number | null;
    last_error: string | null;
    last_error_code: string | null;
    last_error_at: number | null;
    fetched_today: number;
    not_delivered: number;
    last_not_delivered: string | null;
  }[] | null;
  /** Attachment text (Rave's own readers, built-in OCR) and whether search still asks the mail server. */
  search?: {
    /** Rave reads PDF, Office, OpenDocument, RTF and text attachments itself. */
    builtin_text?: boolean;
    /** null when nothing reads attachments. */
    attachments: {
      messages: number;
      done: number;
      failed: number;
      retrying: number;
      attachments: number;
    } | null;
    /** Files: the user's files and those whose text is still to be read for search; null without Files or before the first file. */
    files_text?: { files: number; pending: number; with_text: number } | null;
    /** Scanned pages and images are read (built-in OCR). */
    ocr?: boolean;
    /** Always equal to `ocr` (kept for older clients). */
    builtin_ocr?: boolean;
    /** The built-in OCR's languages (Tesseract codes, "eng+swe"). */
    ocr_langs?: string | null;
    /** After the way attachments are read changed: the look for attachments to read again, while it runs. */
    recheck?: { checked: number; requeued: number } | null;
    server_search: "auto" | "always" | "off";
    index_complete: boolean;
  };
  /**
   * The server's hourly copy of this login's mailbox from the server it is
   * handed on to (rave-admin mail-backup); null when there is none for it.
   */
  mail_backup?: MailBackupStatus | null;
  /**
   * Sign in with Google / Microsoft as set up on the server (backend
   * fetch/oauth.rs sign_in_setup); only for administrators, else null.
   */
  sign_in?: SignInSetup[] | null;
}

export interface SignInSetup {
  provider: "google" | "microsoft";
  /** off: none of its variables set; incomplete: some missing or a bad redirect URI. */
  state: "offered" | "off" | "incomplete";
  /** Names of the variables not set (only when some others are). */
  missing: string[];
  redirect_var: string;
  redirect_problem: "not_https" | "no_host" | null;
}

export interface MailBackupStatus {
  enabled: boolean;
  /** The last copy that worked (Unix seconds) and the messages in it. */
  last_ok_at: number | null;
  messages: number | null;
  /** A failure since that copy. */
  last_error: string | null;
  last_error_at: number | null;
}

export interface BodyCacheStatus {
  /** Bodies of mail at most this many days old stay cached; null: every body. */
  recent_days: number | null;
  /** Bodies of mail opened in the last this many days stay cached. */
  open_days: number;
  bodies_bytes: number;
  /** Free space inside the database file that reclaiming gives back. */
  reclaimable_bytes: number;
  auto_vacuum: "none" | "full" | "incremental";
  /** Bodies the search index still waits for (fetched by the deep indexer). */
  to_index: number;
  /** Free disk space the one-time rewrite needs while it runs (0 when not needed). */
  reclaim_needs_bytes: number;
  reclaim: {
    running: boolean;
    finished_at: number | null;
    freed_bytes: number | null;
    error: string | null;
  } | null;
}

export function useServerStatus() {
  const account = useAuthStore((s) => s.activeAccountId);
  return useQuery({
    queryKey: ["server-status", account],
    // The browser's zone: "fetched today" counts from local midnight.
    queryFn: () => apiGet<ServerStatus>(`/status${timeZoneQuery()}`),
    enabled: !!account,
    // Faster while the search index is being rebuilt.
    refetchInterval: (q) =>
      q.state.data?.storage.rebuild_progress != null || q.state.data?.storage.body_cache?.reclaim?.running ? 2000 : 30_000,
  });
}

export function useReclaimSpace() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: () => apiPost<{ status: string; reclaimable_bytes: number }>("/status/reclaim", {}),
    onSettled: () => qc.invalidateQueries({ queryKey: ["server-status"] }),
  });
}

export function useRebuildSearchIndex() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: () => apiPost<{ status: string }>("/search/rebuild", {}),
    onSettled: () => qc.invalidateQueries({ queryKey: ["server-status"] }),
  });
}

/** The mail connection's state alone (`GET /api/status/connection`), cheap to ask. */
export interface MailConnection {
  idle: "connected" | "connecting" | "error" | "off";
  since: number | null;
  error: string | null;
  failing_since: number | null;
}

/** The mail connection's state, every `pollMs` (the mail view's warning). */
export function useMailConnection(pollMs: number) {
  const account = useAuthStore((s) => s.activeAccountId);
  return useQuery({
    queryKey: ["mail-connection", account],
    queryFn: () => apiGet<MailConnection>("/status/connection"),
    enabled: !!account,
    refetchInterval: pollMs,
    staleTime: pollMs,
  });
}

/** How long the mail connection may fail before the mail view says so. */
export const MAILBOX_DOWN_AFTER_SECONDS = 5 * 60;

/** Whether the mail connection has been failing for over MAILBOX_DOWN_AFTER_SECONDS. */
export function mailboxDown(c: MailConnection | undefined, now: number): boolean {
  return c?.idle === "error" && !!c.failing_since && now - c.failing_since > MAILBOX_DOWN_AFTER_SECONDS;
}

/** GET /api/status/sync-problems (backend db/sync_problems.rs). */
export interface SyncProblem {
  area: "calendar" | "contacts" | "tasks";
  source: "ics" | "caldav" | "microsoft" | "google";
  id: number;
  name: string;
  /** sign_in: sign in again or grant access (the sync has stopped); failing: nothing has worked for hours. */
  reason: "sign_in" | "failing";
  error: string | null;
  /** The last time it worked (Unix seconds); null: never. */
  last_ok_at: number | null;
  /** The element in Settings → Accounts that fixes it (focusSettingsTarget). */
  settings_target: string;
}

/** Calendar, contacts and tasks syncs that keep failing; asked now and then by those views. */
export function useSyncProblems(pollMs: number) {
  const account = useAuthStore((s) => s.activeAccountId);
  return useQuery({
    queryKey: ["sync-problems", account],
    queryFn: () => apiGet<{ problems: SyncProblem[] }>("/status/sync-problems"),
    enabled: !!account,
    refetchInterval: pollMs,
    staleTime: 60_000,
    select: (d) => d.problems,
  });
}

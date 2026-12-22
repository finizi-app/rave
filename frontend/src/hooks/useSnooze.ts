"use client";

import { useMemo } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import type { InfiniteData } from "@tanstack/react-query";
import { apiGet, apiPost } from "@/lib/api";
import { resolveFolderId } from "@/lib/folders";
import { refreshSearchResults } from "@/lib/searchCache";
import { useUiStore } from "@/stores/useUiStore";
import type { MessagesResponse } from "@/types/message";
import { DEFAULT_SNOOZED_FOLDER, rememberSnoozedFolder } from "@/lib/snoozedFolder";
import { patchMessageLists, restoreMessageLists, shownListKey, snapshotMessageLists } from "@/lib/messageLists";

export { DEFAULT_SNOOZED_FOLDER };

export interface SnoozeItem {
  /** UID in the Snoozed folder, when the server's cache has the message. */
  uid: number | null;
  message_id: string;
  original_folder: string;
  /** RFC 3339, UTC. */
  wake_at: string;
}

interface SnoozeList {
  folder: string | null;
  items: SnoozeItem[];
}

interface SnoozeResponse {
  folder: string;
  message_ids: string[];
  until: string;
}

/** The user's snoozes and their Snoozed folder. */
export function useSnoozes() {
  const query = useQuery({
    queryKey: ["snoozes"],
    queryFn: () => apiGet<SnoozeList>("/snooze"),
    staleTime: 30_000,
  });
  if (query.data) rememberSnoozedFolder(query.data.folder);
  return query;
}

/** Name of the Snoozed folder (the default until one exists). */
export function useSnoozedFolder(): string {
  const { data } = useSnoozes();
  return data?.folder ?? DEFAULT_SNOOZED_FOLDER;
}

/** Wake time per UID in the Snoozed folder, for the list's "until …" labels. */
export function useSnoozeTimes(): Map<number, Date> {
  const { data } = useSnoozes();
  return useMemo(() => {
    const map = new Map<number, Date>();
    for (const item of data?.items ?? []) {
      if (item.uid != null) map.set(item.uid, new Date(item.wake_at));
    }
    return map;
  }, [data]);
}

/**
 * Snooze conversations (one UID per list row; the server takes the whole
 * conversation in that folder) until `until`.
 */
export function useSnooze() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: ({ folder, uids, until }: { folder: string; uids: number[]; until: Date }) =>
      apiPost<SnoozeResponse>("/snooze", {
        folder_id: resolveFolderId(queryClient, folder),
        uids,
        until: until.toISOString(),
      }),
    onMutate: async ({ folder, uids }) => {
      // Snoozed again from the Snoozed folder: only the time changes, the rows stay.
      const snoozed = queryClient.getQueryData<SnoozeList>(["snoozes"])?.folder ?? DEFAULT_SNOOZED_FOLDER;
      if (folder === snoozed) return { prev: undefined };
      // Like a move: the rows leave the list at once, and the next one opens.
      const { activeFolder, selectedMessageUid, selectMessage } = useUiStore.getState();
      const shown = queryClient.getQueryData<InfiniteData<MessagesResponse>>(shownListKey(folder));
      if (activeFolder === folder && selectedMessageUid !== null && uids.includes(selectedMessageUid)) {
        const all = shown?.pages.flatMap((p) => p.messages) ?? [];
        const idx = all.findIndex((m) => m.uid === selectedMessageUid);
        const rest = all.filter((m) => !uids.includes(m.uid));
        const next = all.slice(idx + 1).find((m) => !uids.includes(m.uid)) ?? rest[rest.length - 1] ?? null;
        selectMessage(idx >= 0 ? (next?.uid ?? null) : null, undefined, "step");
      }
      await queryClient.cancelQueries({ queryKey: ["messages", folder] });
      // Every loaded list of the folder (the whole one, a year of the archive).
      const prev = snapshotMessageLists(queryClient, folder);
      patchMessageLists(queryClient, folder, (old) => ({
        ...old,
        pages: old.pages.map((page) => ({
          ...page,
          messages: page.messages.filter((m) => !uids.includes(m.uid)),
          total_count: Math.max(0, page.total_count - page.messages.filter((m) => uids.includes(m.uid)).length),
        })),
      }));
      return { prev };
    },
    onError: (_err, _vars, context) => {
      restoreMessageLists(queryClient, context?.prev);
    },
    onSettled: (data, _err, { folder }) => {
      void queryClient.invalidateQueries({ queryKey: ["messages", folder] });
      if (data?.folder) void queryClient.invalidateQueries({ queryKey: ["messages", data.folder] });
      void queryClient.invalidateQueries({ queryKey: ["tag-messages"] });
      void queryClient.invalidateQueries({ queryKey: ["folders"] });
      void queryClient.invalidateQueries({ queryKey: ["snoozes"] });
      refreshSearchResults(queryClient);
    },
  });
}

/** Move snoozed conversations back now: list rows of the Snoozed folder, or the Message-IDs a snooze answered with (Undo). */
export function useUnsnooze() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (args: { uids?: number[]; messageIds?: string[] }) =>
      apiPost<{ moved: number }>("/snooze/unsnooze", {
        uids: args.uids ?? [],
        message_ids: args.messageIds ?? [],
      }),
    onSettled: () => {
      void queryClient.invalidateQueries({ queryKey: ["messages"] });
      void queryClient.invalidateQueries({ queryKey: ["tag-messages"] });
      void queryClient.invalidateQueries({ queryKey: ["folders"] });
      void queryClient.invalidateQueries({ queryKey: ["snoozes"] });
      refreshSearchResults(queryClient);
    },
  });
}

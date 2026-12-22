"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { apiDelete, apiGet, apiPost, apiPut } from "@/lib/api";
import { adminCall } from "@/hooks/useAdmin";
import type { ActivityEntry } from "@/hooks/useActivityLog";

/**
 * Administration → Shared mailboxes (backend routes/shared_mailboxes.rs):
 * one mailbox several users read, and those who may send as it.
 */

export type SharedRole = "read" | "send";

export interface SharedMember {
  login: string;
  role: SharedRole;
  /** Being removed: the mail server's rights are still to go (retried hourly). */
  pendingRemoval: boolean;
}

export interface SharedMailbox {
  id: number;
  /** Its address (the mail server login that holds the mail). */
  login: string;
  name: string;
  createdAt: number;
  createdBy: string;
  members: SharedMember[];
  /** Deleted: when, and when its mail is purged. */
  deletedAt?: number;
  purgeAt?: number;
}

export interface SharedMailboxes {
  /** Only with Rave's own mail server (the shared namespace and its rights). */
  available: boolean;
  mailboxes: SharedMailbox[];
  maxMembers: number;
}

/** Query keys of the shared mailboxes (under "admin": an admin change reloads them). */
export const sharedMailboxKeys = {
  all: ["admin", "shared-mailboxes"] as const,
  list: () => [...sharedMailboxKeys.all, "list"] as const,
  activity: (id: number) => [...sharedMailboxKeys.all, "activity", id] as const,
};

const base = "/admin/shared-mailboxes";

export function useSharedMailboxes() {
  return useQuery({
    queryKey: sharedMailboxKeys.list(),
    queryFn: () => adminCall(() => apiGet<SharedMailboxes>(base)),
    retry: false,
  });
}

export function useSharedMailboxActivity(id: number, enabled: boolean) {
  return useQuery({
    queryKey: sharedMailboxKeys.activity(id),
    queryFn: () => adminCall(() => apiGet<{ entries: ActivityEntry[] }>(`${base}/${id}/activity`)).then((r) => r.entries),
    enabled,
    retry: false,
  });
}

function useSharedMutation<A, T>(fn: (arg: A) => Promise<T>) {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (arg: A) => adminCall(() => fn(arg)),
    onSettled: () => {
      void qc.invalidateQueries({ queryKey: ["admin"] });
    },
  });
}

export const useCreateSharedMailbox = () =>
  useSharedMutation(({ login, name }: { login: string; name: string }) => apiPost<SharedMailbox>(base, { login, name }));

export const useRenameSharedMailbox = () =>
  useSharedMutation(({ id, name }: { id: number; name: string }) => apiPut<SharedMailbox>(`${base}/${id}`, { name }));

/** Delete: the members lose it at once; its mail is kept for the grace period. */
export const useDeleteSharedMailbox = () =>
  useSharedMutation(({ id, confirm }: { id: number; confirm: string }) =>
    apiPost<{ deletedAt: number; purgeAt: number }>(`${base}/${id}/delete`, { confirm }),
  );

export const useSetSharedMember = () =>
  useSharedMutation(({ id, login, role }: { id: number; login: string; role: SharedRole }) =>
    apiPut<unknown>(`${base}/${id}/members/${encodeURIComponent(login)}`, { role }),
  );

export const useRemoveSharedMember = () =>
  useSharedMutation(({ id, login }: { id: number; login: string }) =>
    apiDelete<unknown>(`${base}/${id}/members/${encodeURIComponent(login)}`),
  );

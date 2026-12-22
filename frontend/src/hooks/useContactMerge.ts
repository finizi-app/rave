"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { apiDelete, apiGet, apiPost, apiPut } from "@/lib/api";
import { CHAT_LINKS_KEY } from "@/hooks/useChatLinks";
import type { ChatSuggestionsView, Contact, ContactMerge, DuplicateGroup, DuplicatesView, LinkWrite, LinkWriteReport, MergeFields, PhoneCountry } from "@/types/contact";

/** The duplicates (Contacts → Duplicates), with the dismissed pairs. */
export function useDuplicates(enabled = true) {
  return useQuery({
    queryKey: ["contact-duplicates"],
    queryFn: () => apiGet<DuplicatesView>("/contacts/duplicates"),
    enabled,
  });
}

/**
 * How many groups look like duplicates, and how many chat people look like a
 * contact (the Duplicates button's badge).
 */
export function useDuplicateCount() {
  return useQuery({
    queryKey: ["contact-duplicates", "count"],
    queryFn: () => apiGet<{ likely?: number; possible?: number; chat?: number }>("/contacts/duplicates?count=1"),
    staleTime: 60 * 1000,
    select: (d) => ({ likely: d.likely ?? 0, possible: d.possible ?? 0, chat: d.chat ?? 0 }),
  });
}

/** People in chats who look like a contact, the pairs said not to be, the recent links. */
export function useChatSuggestions(enabled = true) {
  return useQuery({
    queryKey: ["contact-duplicates", "chat"],
    queryFn: () => apiGet<ChatSuggestionsView>("/contacts/chat-suggestions"),
    enabled,
  });
}

/**
 * Two contacts the user chose to merge (one dragged onto the other, or Merge
 * with…), as a group for the merge dialog, `survivor` first.
 */
export function useMergePreview(survivor: string, other: string) {
  return useQuery({
    queryKey: ["contact-duplicates", "preview", survivor, other],
    queryFn: () => apiGet<DuplicateGroup>(`/contacts/merge/preview?survivor=${encodeURIComponent(survivor)}&other=${encodeURIComponent(other)}`),
    staleTime: 0,
    gcTime: 0,
  });
}

/** The merges of the last 30 days, newest first. */
export function useContactMerges(enabled = true) {
  return useQuery({
    queryKey: ["contact-merges"],
    queryFn: async () => (await apiGet<{ merges: ContactMerge[] }>("/contacts/merges")).merges ?? [],
    enabled,
  });
}

/** After a merge, an undo or a dismissal: the contacts and everything made of them again. */
function useReload() {
  const queryClient = useQueryClient();
  return () => {
    for (const key of ["contacts", "contacts-all-for-autocomplete", "contact-duplicates", "contact-merges", "contact-groups", "contact-group-members", "contact-photos"]) {
      queryClient.invalidateQueries({ queryKey: [key] });
    }
    // Chat names of people linked to a merged contact.
    queryClient.invalidateQueries({ queryKey: CHAT_LINKS_KEY });
    queryClient.invalidateQueries({ queryKey: ["chat", "rooms"] });
  };
}

/** Not duplicates (`on`), or that undone. */
export function useDismissDuplicates() {
  const reload = useReload();
  return useMutation({
    mutationFn: ({ members, on }: { members: string[]; on: boolean }) =>
      on ? apiPost("/contacts/duplicates/dismiss", { members }) : apiDelete("/contacts/duplicates/dismiss", { members }),
    onSettled: reload,
  });
}

export type MergeRequest = { members: string[]; survivor: string; token: string; fields?: MergeFields };
/** `write`: a merge inside one address book (the others deleted from it; "partial": not all yet). */
export type MergeResult = { id: number; survivor: Contact; removed: string[]; write?: LinkWriteReport };

export function useMergeContacts() {
  const reload = useReload();
  return useMutation({
    mutationFn: (req: MergeRequest) => apiPost<MergeResult>("/contacts/merge", req as unknown as Record<string, unknown>),
    onSettled: reload,
  });
}

export type LinkRequest = { members: string[]; primary: string; token: string; write?: LinkWrite };
export type LinkResult = { id: number; person: string; primary: Contact; members: string[]; write?: LinkWriteReport };

/**
 * Link contacts of different address books as one person; with `write`, then fill in both books or
 * move into `primary`'s book (without, nothing is written to the books).
 */
export function useLinkContacts() {
  const reload = useReload();
  return useMutation({
    mutationFn: (req: LinkRequest) => apiPost<LinkResult>("/contacts/link", req as unknown as Record<string, unknown>),
    onSettled: reload,
  });
}

/** Unlink a person: its contacts are shown on their own again. */
export function useUnlinkPerson() {
  const reload = useReload();
  return useMutation({
    mutationFn: (person: string) => apiDelete(`/contacts/people/${encodeURIComponent(person)}`),
    onSettled: reload,
  });
}

/** Show a person as one of its contacts (its name and photo). */
export function useSetPersonPrimary() {
  const reload = useReload();
  return useMutation({
    mutationFn: ({ person, member }: { person: string; member: string }) =>
      apiPut(`/contacts/people/${encodeURIComponent(person)}/primary`, { member }),
    onSettled: reload,
  });
}

export type MergeAllResult = {
  batch: string;
  /** `linked`: contacts of different address books, linked as one person rather than merged. */
  results: { members: string[]; id?: number; survivor?: Contact; linked?: boolean; error?: string }[];
};

/**
 * Merge all likely, or the groups the user selected (`chosen`: merged with the suggested values
 * also where the contacts differ): each group merged (and logged) on its own.
 */
export function useMergeAll() {
  const reload = useReload();
  return useMutation({
    mutationFn: ({ groups, chosen = false }: { groups: { members: string[]; token: string }[]; chosen?: boolean }) =>
      apiPost<MergeAllResult>("/contacts/merge/all", { groups, chosen }),
    onSettled: reload,
  });
}

/**
 * Undo a merge; `mode` when the contact that stayed was changed after it. A link with writes:
 * `left` names contacts whose additions stay (their book is read-only now).
 */
export function useUndoMerge() {
  const reload = useReload();
  return useMutation({
    mutationFn: ({ id, mode }: { id: number; mode?: "keep" | "restore" }) =>
      apiPost<{ survivor: Contact | null; restored: string[]; left?: string[] }>(`/contacts/merges/${id}/undo`, mode ? { mode } : {}),
    onSettled: reload,
  });
}

/** Give up an undo that did not finish: what it put back stays, the rest can no longer be undone. */
export function useAbandonUndo() {
  const reload = useReload();
  return useMutation({
    mutationFn: (id: number) => apiPost(`/contacts/merges/${id}/abandon`, {}),
    onSettled: reload,
  });
}

/** Go on with a link's writes that did not all happen (a "partial" one under Recent merges). */
export function useFinishLinkWrites() {
  const reload = useReload();
  return useMutation({
    mutationFn: (id: number) => apiPost<LinkWriteReport>(`/contacts/merges/${id}/finish`, {}),
    onSettled: reload,
  });
}

export type ChatPair = { user_id: string; contact_id: string; name?: string };
export type ChatLinkResult = {
  batch: string | null;
  results: { user_id: string; contact_id: string; id?: number; error?: string }[];
};

/** Link chat people to contacts (Link, Link all certain): each logged on its own. */
export function useLinkChatPeople() {
  const reload = useReload();
  return useMutation({
    mutationFn: (links: ChatPair[]) => apiPost<ChatLinkResult>("/contacts/chat-suggestions/link", { links }),
    onSettled: reload,
  });
}

/** Not the same person (`on`), or that undone. */
export function useDismissChatSuggestion() {
  const reload = useReload();
  return useMutation({
    mutationFn: ({ pair, on }: { pair: ChatPair; on: boolean }) =>
      on ? apiPost("/contacts/chat-suggestions/dismiss", pair) : apiDelete("/contacts/chat-suggestions/dismiss", pair),
    onSettled: reload,
  });
}

/** Undo a link made from a suggestion. */
export function useUndoChatLink() {
  const reload = useReload();
  return useMutation({
    mutationFn: (id: number) => apiPost(`/contacts/chat-links/${id}/undo`, {}),
    onSettled: reload,
  });
}

/** Settings → Contacts: the default country calling code for phone numbers. */
export function useContactSettings() {
  return useQuery({
    queryKey: ["contact-settings"],
    queryFn: () => apiGet<{ phone_country: PhoneCountry }>("/contacts/settings"),
  });
}

export function useUpdateContactSettings() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: (phone_country: string | null) => apiPut<{ phone_country: PhoneCountry }>("/contacts/settings", { phone_country }),
    onSuccess: (data) => {
      queryClient.setQueryData(["contact-settings"], data);
      queryClient.invalidateQueries({ queryKey: ["contact-duplicates"] });
    },
  });
}

"use client";

import { useMemo, useState } from "react";
import { ArrowRight, ChevronDown, ChevronRight } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Chip } from "@/components/ui/Chip";
import { ChatAvatar } from "@/components/chat/ChatAvatar";
import { InitialsAvatar, photoOf } from "@/components/contacts/ContactCard";
import { useDismissChatSuggestion, useLinkChatPeople, useUndoChatLink, type ChatPair } from "@/hooks/useContactMerge";
import { errorMessage } from "@/lib/apiErrors";
import { networkName } from "@/lib/chat";
import { useTranslations } from "@/lib/i18n";
import type { ChatContactRef, ChatSuggestion, ChatSuggestionsView, DuplicateGroup } from "@/types/contact";

const contactName = (c: ChatContactRef) => c.name || c.email;

/** Suggestions by person, in the server's order (certain ones first). */
export function byPerson(suggestions: ChatSuggestion[]): ChatSuggestion[][] {
  const out = new Map<string, ChatSuggestion[]>();
  for (const s of suggestions) {
    const list = out.get(s.person.user_id) ?? [];
    list.push(s);
    out.set(s.person.user_id, list);
  }
  return [...out.values()];
}

/**
 * The duplicate group two or more of a person's suggested contacts are in (one person suggested
 * once per duplicate contact): those are merged first, then the person is suggested the one left.
 */
export function duplicatesAmong(list: ChatSuggestion[], groups: DuplicateGroup[]): DuplicateGroup | undefined {
  return groups.find((g) => list.filter((s) => g.members.some((m) => m.id === s.contact.id)).length >= 2);
}

function Toggle({ title, open, onToggle, children }: { title: string; open: boolean; onToggle: () => void; children: React.ReactNode }) {
  const Icon = open ? ChevronDown : ChevronRight;
  return (
    <div className="mt-3">
      <button type="button" aria-expanded={open} onClick={onToggle} className="flex items-center gap-1 text-xs font-semibold text-muted-foreground">
        <Icon className="size-4" />
        {title}
      </button>
      {open && <div className="mt-2 flex flex-col gap-2">{children}</div>}
    </div>
  );
}

/**
 * Contacts → Duplicates: people in chats who look like a contact and are not
 * linked to one yet, with Link, Not the same and Link all certain; the pairs
 * said not to be the same and the links made here, each with Undo.
 */
export function ChatSuggestions({ view, groups = [], onReview }: { view: ChatSuggestionsView; groups?: DuplicateGroup[]; onReview?: (group: DuplicateGroup) => void }) {
  const t = useTranslations("contacts.duplicates.chat");
  const td = useTranslations("contacts.duplicates");
  const tc = useTranslations("common");
  const link = useLinkChatPeople();
  const dismiss = useDismissChatSuggestion();
  const undoLink = useUndoChatLink();
  const [open, setOpen] = useState({ dismissed: false, recent: false });
  const people = useMemo(() => byPerson(view.suggestions), [view.suggestions]);
  const certain = view.suggestions.filter((s) => s.certain);
  const busy = link.isPending || dismiss.isPending;

  const undo = (id: number) =>
    undoLink.mutate(id, {
      onSuccess: () => toast.success(t("undone")),
      onError: (err) => toast.error(errorMessage(err)),
    });

  const linkPairs = (pairs: ChatPair[], done: (n: number) => string) =>
    link.mutate(pairs, {
      onSuccess: (res) => {
        const ids = res.results.filter((r) => r.id !== undefined).map((r) => r.id as number);
        const failed = res.results.find((r) => r.error);
        if (ids.length === 0) {
          toast.error(failed?.error === "CHAT_LINK_LINKED" ? t("linkedSince") : t("failed"));
          return;
        }
        toast.success(done(ids.length), { action: { label: tc("undo"), onClick: () => ids.forEach(undo) } });
      },
      onError: (err) => toast.error(errorMessage(err)),
    });

  const pair = (s: ChatSuggestion): ChatPair => ({ user_id: s.person.user_id, contact_id: s.contact.id, name: s.person.name });

  if (people.length === 0 && view.dismissed.length === 0 && view.links.length === 0) return null;

  return (
    <section className="mt-6 flex flex-col gap-3" data-testid="chat-suggestions">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="flex-1 text-sm font-semibold text-foreground">{t("title", { count: people.length })}</h2>
        {certain.length > 0 && (
          <Button size="sm" disabled={busy} onClick={() => linkPairs(certain.map(pair), (n) => t("linkedAll", { count: n }))}>
            {t("linkAll", { count: certain.length })}
          </Button>
        )}
      </div>
      {people.length > 0 && <p className="-mt-2 text-xs text-muted-foreground">{t("hint")}</p>}
      {people.map((all) => {
        const person = all[0].person;
        // Contacts that look like duplicates of each other: one hint instead of each as an equal suggestion.
        const dup = duplicatesAmong(all, groups);
        const inDup = (s: ChatSuggestion) => !!dup?.members.some((m) => m.id === s.contact.id);
        const list = all.filter((s) => !inDup(s));
        return (
          <div key={person.user_id} data-testid="chat-suggestion" className="rounded-lg border border-border bg-card p-3">
            <div className="flex min-w-0 items-center gap-2">
              <ChatAvatar avatar={person.avatar} name={person.name} seed={person.user_id} className="size-8 text-xs" thumb={48} />
              <div className="min-w-0 flex-1">
                <div className="truncate text-sm font-medium text-foreground">{person.name}</div>
                <div className="truncate text-xs text-muted-foreground">
                  {networkName(person.network)} · {person.user_id}
                </div>
              </div>
            </div>
            <div className="mt-2 flex flex-col gap-2">
              {dup && (
                <div data-testid="chat-suggestion-duplicates" className="flex flex-wrap items-center gap-2 border-t border-border pt-2">
                  <ArrowRight className="size-4 shrink-0 text-muted-foreground" aria-label={t("mayBe")} />
                  <div className="min-w-0 flex-1">
                    <div className="text-sm text-foreground">{all.filter(inDup).map((s) => contactName(s.contact)).join(" · ")}</div>
                    <div className="text-xs text-muted-foreground">{t("mergeFirst")}</div>
                    {/* Contacts of a read-only address book: why there is no merge here, and where to do it. */}
                    {dup.blocked === "read_only" && <div className="text-xs text-muted-foreground">{td("blocked", { why: "read_only" })}</div>}
                  </div>
                  {dup.mergeable && onReview && (
                    <Button size="sm" variant="outline" onClick={() => onReview(dup)}>
                      {td("review")}
                    </Button>
                  )}
                </div>
              )}
              {list.map((s) => (
                <div key={s.contact.id} className="flex flex-wrap items-center gap-2 border-t border-border pt-2">
                  <ArrowRight className="size-4 shrink-0 text-muted-foreground" aria-label={t("mayBe")} />
                  <InitialsAvatar name={contactName(s.contact)} email={s.contact.email} size="sm" photo={photoOf({ id: s.contact.id, photo: s.contact.photo ?? "" })} />
                  <div className="min-w-0 flex-1">
                    <div className="truncate text-sm text-foreground">{contactName(s.contact)}</div>
                    <div className="mt-1 flex flex-wrap gap-1">
                      {s.certain && <Chip variant="muted">{t("certain")}</Chip>}
                      {s.reasons.map((r) => (
                        <Chip key={r} variant="muted">
                          {td("reason", { reason: r })}
                        </Chip>
                      ))}
                    </div>
                  </div>
                  <Button variant="outline" size="sm" disabled={busy} onClick={() => dismiss.mutate({ pair: pair(s), on: true }, { onError: (err) => toast.error(errorMessage(err)) })}>
                    {t("notSame")}
                  </Button>
                  <Button size="sm" disabled={busy} onClick={() => linkPairs([pair(s)], () => t("linked", { person: person.name, contact: contactName(s.contact) }))}>
                    {t("link")}
                  </Button>
                </div>
              ))}
            </div>
          </div>
        );
      })}
      {view.dismissed.length > 0 && (
        <Toggle title={t("dismissedTitle", { count: view.dismissed.length })} open={open.dismissed} onToggle={() => setOpen((o) => ({ ...o, dismissed: !o.dismissed }))}>
          {view.dismissed.map((d) => (
            <div key={`${d.user_id}|${d.contact_id}`} className="flex items-center gap-2 text-sm text-foreground">
              <span className="min-w-0 flex-1 truncate">
                {t("pairRow", { person: d.name || d.user_id, contact: d.contact ? contactName(d.contact) : t("contactGone") })}
              </span>
              <Button
                variant="ghost"
                size="sm"
                disabled={dismiss.isPending}
                onClick={() => dismiss.mutate({ pair: { user_id: d.user_id, contact_id: d.contact_id }, on: false })}
              >
                {tc("undo")}
              </Button>
            </div>
          ))}
        </Toggle>
      )}
      {view.links.length > 0 && (
        <Toggle title={t("recentTitle", { count: view.links.length })} open={open.recent} onToggle={() => setOpen((o) => ({ ...o, recent: !o.recent }))}>
          {view.links.map((l) => (
            <div key={l.id} data-testid="chat-link-log" className="flex items-center gap-2 text-sm text-foreground">
              <span className="min-w-0 flex-1 truncate">
                {t("pairRow", { person: l.name || l.user_id, contact: l.contact ? contactName(l.contact) : t("contactGone") })}
              </span>
              {l.can_undo ? (
                <Button variant="ghost" size="sm" disabled={undoLink.isPending} onClick={() => undo(l.id)}>
                  {tc("undo")}
                </Button>
              ) : (
                <span className="text-xs text-muted-foreground">{td("undoneRow")}</span>
              )}
            </div>
          ))}
        </Toggle>
      )}
    </section>
  );
}

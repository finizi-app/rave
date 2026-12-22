"use client";

import { useMemo, useState } from "react";
import { ChevronDown, ChevronLeft, ChevronRight, Loader2 } from "lucide-react";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import { Chip } from "@/components/ui/Chip";
import { InitialsAvatar, photoOf } from "@/components/contacts/ContactCard";
import { SourceBadge, bookLabel } from "@/components/contacts/ContactSource";
import { MergeDialog, type MergeChoice } from "@/components/contacts/MergeDialog";
import { ChatSuggestions } from "@/components/contacts/ChatSuggestions";
import { displayName } from "@/hooks/useAllContacts";
import { useContactBooks } from "@/hooks/useContacts";
import { useChatSuggestions, useContactMerges, useDismissDuplicates, useDuplicates, useAbandonUndo, useFinishLinkWrites, useLinkContacts, useMergeAll, useMergeContacts, useUndoMerge } from "@/hooks/useContactMerge";
import { useConfirm } from "@/components/ui/AlertDialog";
import { unfinished, useLinkMessage } from "@/components/contacts/linkWrites";
import { ApiRequestError, errorMessage } from "@/lib/apiErrors";
import { useTranslations } from "@/lib/i18n";
import type { Contact, ContactBook, DuplicateGroup } from "@/types/contact";

const ids = (members: Contact[]) => members.map((m) => m.id);

/** A group that can be acted on: merged, or (contacts of different address books) linked as one person. */
export const actionable = (g: DuplicateGroup) => g.mergeable || !!g.linkable;

/**
 * A group that can be selected for a bulk merge: not one merged inside an address book (that deletes
 * from the book, so each is reviewed and confirmed on its own).
 */
export const selectable = (g: DuplicateGroup) => actionable(g) && !g.in_book;

/**
 * Groups *Merge all likely* takes: likely, and mergeable with no choice to make, or linkable (a link
 * changes no contact, so there is nothing to choose); never one merged inside an address book.
 */
export function bulkGroups(groups: DuplicateGroup[]): DuplicateGroup[] {
  return groups.filter((g) => g.likely && !g.in_book && ((g.mergeable && g.conflicts.length === 0) || g.linkable));
}

function Section({ title, open, onToggle, actions, children }: { title: string; open: boolean; onToggle: () => void; actions?: React.ReactNode; children: React.ReactNode }) {
  const Icon = open ? ChevronDown : ChevronRight;
  return (
    <section className="mt-4">
      <div className="flex flex-wrap items-center gap-2">
        <button type="button" aria-expanded={open} onClick={onToggle} className="flex items-center gap-1 text-sm font-semibold text-foreground">
          <Icon className="size-4" />
          {title}
        </button>
        {open && actions}
      </div>
      {open && <div className="mt-2 flex flex-col gap-3">{children}</div>}
    </section>
  );
}

/** Select all / None for the mergeable groups of a section. */
function SelectButtons({ groups, selected, onChange }: { groups: DuplicateGroup[]; selected: Set<string>; onChange: (next: Set<string>) => void }) {
  const t = useTranslations("contacts.duplicates");
  const tokens = groups.filter(selectable).map((g) => g.token);
  if (tokens.length === 0) return null;
  const set = (on: boolean) => {
    const next = new Set(selected);
    for (const tok of tokens) {
      if (on) next.add(tok);
      else next.delete(tok);
    }
    onChange(next);
  };
  return (
    <span className="ml-auto flex items-center gap-1 text-xs">
      <Button variant="ghost" size="sm" className="h-7 px-2 text-xs" disabled={tokens.every((x) => selected.has(x))} onClick={() => set(true)}>
        {t("selectAll")}
      </Button>
      <Button variant="ghost" size="sm" className="h-7 px-2 text-xs" disabled={!tokens.some((x) => selected.has(x))} onClick={() => set(false)}>
        {t("selectNone")}
      </Button>
    </span>
  );
}

/** A member of a group: photo, name, where it is kept, its addresses and numbers. */
function Member({ contact, book, differs }: { contact: Contact; book?: ContactBook; differs: (c: Contact) => boolean }) {
  const lines = [contact.email, ...(contact.emails ?? []).map((e) => e.value), ...(contact.phones ?? []).map((p) => p.value), contact.company].filter(Boolean);
  return (
    <div className="flex min-w-0 items-start gap-2">
      <InitialsAvatar name={displayName(contact)} email={contact.email} size="sm" photo={photoOf(contact)} />
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-1.5">
          <span className={`truncate text-sm text-foreground ${differs(contact) ? "font-semibold" : "font-medium"}`}>{displayName(contact)}</span>
          {book && <SourceBadge book={book} />}
        </div>
        {lines.map((l, i) => (
          <div key={i} className="truncate text-xs text-muted-foreground">{l}</div>
        ))}
      </div>
    </div>
  );
}

// `single`: one group opened on its own (from the chat hint), not a walk through the list.
type Walk = { stepped: number; skipped: Set<string>; removed: Set<string>; single?: boolean };
const newWalk = (single = false): Walk => ({ stepped: 0, skipped: new Set(), removed: new Set(), single });

/**
 * Contacts → Duplicates: contacts that look like one person, likely ones
 * first, each with why; Review and merge, Not duplicates, Merge all likely;
 * the pairs said not to be duplicates and the recent merges, each with Undo;
 * then people in chats who look like a contact ([`ChatSuggestions`]).
 */
export function DuplicatesView({ onBack }: { onBack: () => void }) {
  const t = useTranslations("contacts.duplicates");
  const tc = useTranslations("common");
  const { data, isLoading, error } = useDuplicates();
  const { data: merges = [] } = useContactMerges();
  const { data: chat } = useChatSuggestions();
  const { data: books = [] } = useContactBooks();
  const bookById = useMemo(() => new Map(books.map((b) => [b.id, b])), [books]);
  const dismiss = useDismissDuplicates();
  const merge = useMergeContacts();
  const link = useLinkContacts();
  const mergeAll = useMergeAll();
  const undoMerge = useUndoMerge();
  const abandonUndo = useAbandonUndo();
  const confirm = useConfirm();
  const giveUp = async (id: number) => {
    if (!(await confirm({ title: t("write.abandonTitle"), message: t("write.abandonConfirm"), confirmLabel: t("write.abandon"), destructive: true }))) return;
    abandonUndo.mutate(id, { onError: (err) => toast.error(errorMessage(err)) });
  };
  const finishWrites = useFinishLinkWrites();
  const linkMessage = useLinkMessage();
  const [reviewing, setReviewing] = useState<DuplicateGroup | null>(null);
  // Going through the groups one by one: how many were merged or skipped,
  // the groups skipped, and the contacts the merges removed (their groups
  // are gone even before the list reloads).
  const [walk, setWalk] = useState<Walk>(() => newWalk());
  // Merge all likely, or the groups selected: confirmed first.
  const [confirming, setConfirming] = useState<"likely" | "selected" | null>(null);
  const [picked, setPicked] = useState<Set<string>>(() => new Set());
  const [open, setOpen] = useState({ possible: false, dismissed: false, recent: false });
  // A merge whose contact changed since: the user chooses how to undo it.
  const [asking, setAsking] = useState<number | null>(null);

  const groups = useMemo(() => data?.groups ?? [], [data]);
  const likely = groups.filter((g) => g.likely);
  const possible = groups.filter((g) => !g.likely);
  const bulk = bulkGroups(groups);
  // The selected groups that are still there (a merge or a reload drops the others).
  const selectedGroups = groups.filter((g) => selectable(g) && picked.has(g.token));
  const selected = new Set(selectedGroups.map((g) => g.token));
  const confirmGroups = confirming === "selected" ? selectedGroups : bulk;
  const dismissed = data?.dismissed ?? [];
  const bookName = (id?: number | null) => (id != null ? bookById.get(id)?.name : undefined) ?? "";
  const bookLabelOf = (id?: number | null) => {
    const b = id != null ? bookById.get(id) : undefined;
    return b ? bookLabel(b) : "";
  };

  const undo = (id: number, mode?: "keep" | "restore") =>
    undoMerge.mutate(
      { id, mode },
      {
        onSuccess: (done) => {
          setAsking(null);
          toast.success(t("undone"));
          // A link's additions in a book that is read-only now stay there.
          if (done.left?.length) toast(t("write.left", { names: done.left.join(", ") }));
        },
        onError: (err) => {
          if (err instanceof ApiRequestError && err.code === "CONTACT_MERGE_CHANGED") {
            setAsking(id);
            setOpen((o) => ({ ...o, recent: true }));
          } else toast.error(errorMessage(err));
        },
      },
    );

  const onLink = (group: DuplicateGroup, choice: MergeChoice) =>
    link.mutate(
      { members: ids(group.members), primary: choice.survivor, token: group.token, ...(choice.write ? { write: choice.write } : {}) },
      {
        onSuccess: (done) => {
          const said = linkMessage(displayName(done.primary), done.write);
          (said.ok ? toast.success : toast.error)(said.text, { action: { label: tc("undo"), onClick: () => undo(done.id) } });
          if (!said.ok) setOpen((o) => ({ ...o, recent: true }));
          // The contacts stay (nothing removed): this group is done, on to the next.
          step(group, { ...walk, stepped: walk.stepped + 1, skipped: new Set([...walk.skipped, group.token]) });
        },
        onError: (err) => {
          toast.error(errorMessage(err));
          setReviewing(null);
        },
      },
    );

  const onMerge = (group: DuplicateGroup, choice: MergeChoice) =>
    group.linkable ? onLink(group, choice) : merge.mutate(
      { members: ids(group.members), survivor: choice.survivor, token: group.token, fields: choice.fields },
      {
        onSuccess: (done) => {
          // Merged inside an address book: some contacts may not be deleted from it yet.
          const said = done.write ? linkMessage(displayName(done.survivor), done.write) : { ok: true, text: t("merged", { name: displayName(done.survivor) }) };
          (said.ok ? toast.success : toast.error)(said.text, { action: { label: tc("undo"), onClick: () => undo(done.id) } });
          if (!said.ok) setOpen((o) => ({ ...o, recent: true }));
          // On to the next group, if any.
          const removed = group.members.map((m) => m.id).filter((id) => id !== done.survivor.id);
          step(group, { ...walk, stepped: walk.stepped + 1, removed: new Set([...walk.removed, ...removed]) });
        },
        onError: (err) => {
          toast.error(errorMessage(err));
          setReviewing(null);
        },
      },
    );

  // The groups still to go through, in list order (the one open included).
  const queue = (w: Walk) => groups.filter((g) => actionable(g) && !w.skipped.has(g.token) && !g.members.some((m) => w.removed.has(m.id)));
  const step = (from: DuplicateGroup, w: Walk) => {
    setWalk(w);
    setReviewing(w.single ? null : (queue(w).find((g) => g.token !== from.token) ?? null));
  };
  const review = (g: DuplicateGroup, single = false) => {
    setWalk(newWalk(single));
    setReviewing(g);
  };
  const left = reviewing && !walk.single ? queue(walk).filter((g) => g.token !== reviewing.token).length : 0;

  const onMergeAll = () =>
    mergeAll.mutate(
      { groups: confirmGroups.map((g) => ({ members: ids(g.members), token: g.token })), chosen: confirming === "selected" },
      {
        onSuccess: (res) => {
          setConfirming(null);
          setPicked(new Set());
          // Each merge is listed with its own Undo.
          setOpen((o) => ({ ...o, recent: true }));
          const done = res.results.filter((r) => r.id !== undefined).map((r) => r.id as number);
          const linked = res.results.filter((r) => r.id !== undefined && r.linked).length;
          const merged = done.length - linked;
          const skipped = res.results.length - done.length;
          toast.success(
            [
              merged > 0 || linked === 0 ? t("mergeAllDone", { count: merged }) : "",
              linked > 0 ? t("linkAllDone", { count: linked }) : "",
              skipped > 0 ? t("mergeAllSkipped", { count: skipped }) : "",
            ]
              .filter(Boolean)
              .join(". "),
            done.length > 0 ? { action: { label: tc("undo"), onClick: () => done.forEach((id) => undo(id)) } } : undefined,
          );
        },
        onError: (err) => toast.error(errorMessage(err)),
      },
    );

  const toggle = (token: string) => {
    const next = new Set(selected);
    if (next.has(token)) next.delete(token);
    else next.add(token);
    setPicked(next);
  };

  const card = (g: DuplicateGroup) => {
    const names = new Set(g.members.map((m) => m.name.trim()).filter(Boolean));
    return (
      <div key={g.token} data-testid="duplicate-group" className={`rounded-lg border bg-card p-3 ${selected.has(g.token) ? "border-primary" : "border-border"}`}>
        {selectable(g) && (
          <label className="mb-2 flex w-fit items-center gap-2 text-xs text-muted-foreground">
            <input
              type="checkbox"
              checked={selected.has(g.token)}
              onChange={() => toggle(g.token)}
              aria-label={t("selectGroup", { names: g.members.map(displayName).join(" + ") })}
              className="size-4 accent-primary"
            />
            {t("select")}
          </label>
        )}
        <div className="grid gap-3 sm:grid-cols-2">
          {g.members.map((m) => (
            <Member key={m.id} contact={m} book={m.book_id != null ? bookById.get(m.book_id) : undefined} differs={() => names.size > 1} />
          ))}
        </div>
        <div className="mt-2 flex flex-wrap gap-1">
          {g.reasons.map((r) => (
            <Chip key={r} variant="muted">
              {t("reason", { reason: r })}
            </Chip>
          ))}
        </div>
        {g.into_card && (
          <p className="mt-2 text-xs text-muted-foreground">{t("intoCard", { book: bookName(g.members[0].book_id) })}</p>
        )}
        {g.linkable && <p className="mt-2 text-xs text-muted-foreground">{t("linkable")}</p>}
        {g.in_book && (
          <p className="mt-2 text-xs text-muted-foreground">
            {t("inBook", { book: bookLabelOf(g.members.find((m) => m.book_id != null)?.book_id ?? null), count: g.members.filter((m) => m.book_id != null).length })}
          </p>
        )}
        <div className="mt-3 flex flex-wrap items-center justify-end gap-2">
          {!actionable(g) && <span className="mr-auto text-xs text-muted-foreground">{t("blocked", { why: g.blocked ?? "books" })}</span>}
          <Button variant="outline" size="sm" disabled={dismiss.isPending} onClick={() => dismiss.mutate({ members: ids(g.members), on: true })}>
            {t("notDuplicates")}
          </Button>
          {actionable(g) && (
            <Button size="sm" onClick={() => review(g)}>
              {g.linkable ? t("reviewLink") : t("review")}
            </Button>
          )}
        </div>
      </div>
    );
  };

  return (
    <div className="flex min-w-0 flex-1 flex-col">
      <div className="flex shrink-0 items-center gap-2 border-b border-border px-2 py-2">
        <button
          type="button"
          aria-label={t("back")}
          title={t("back")}
          onClick={onBack}
          className="flex size-8 items-center justify-center rounded-md text-muted-foreground hover:bg-accent hover:text-foreground"
        >
          <ChevronLeft className="size-5" />
        </button>
        <h1 className="flex-1 truncate text-base font-semibold text-foreground">{t("title")}</h1>
        {selected.size > 0 ? (
          <Button size="sm" onClick={() => setConfirming("selected")} disabled={mergeAll.isPending}>
            {t("mergeSelected", { count: selected.size })}
          </Button>
        ) : (
          bulk.length > 0 && (
            <Button size="sm" onClick={() => setConfirming("likely")} disabled={mergeAll.isPending}>
              {t("mergeAll", { count: bulk.length })}
            </Button>
          )
        )}
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto px-4 pb-6">
        {confirming && confirmGroups.length > 0 && (
          <div role="alertdialog" aria-labelledby="merge-all-title" className="mt-4 rounded-lg border border-primary/40 bg-primary/5 p-3">
            <p id="merge-all-title" className="text-sm font-semibold text-foreground">
              {confirming === "selected" ? t("mergeSelectedConfirm", { count: confirmGroups.length }) : t("mergeAllConfirm", { count: confirmGroups.length })}
            </p>
            <ul className="mt-1 max-h-48 list-inside list-disc overflow-y-auto text-sm text-foreground">
              {confirmGroups.map((g) => (
                <li key={g.token}>
                  {g.members.map(displayName).join(" + ")}
                  {g.linkable && <span className="ml-1 text-xs text-muted-foreground">({t("willLink")})</span>}
                </li>
              ))}
            </ul>
            <p className="mt-2 text-xs text-muted-foreground">{confirming === "selected" ? t("mergeSelectedHint") : t("mergeAllHint")}</p>
            {confirmGroups.some((g) => g.linkable) && <p className="mt-1 text-xs text-muted-foreground">{t("bulkLinkHint")}</p>}
            <div className="mt-3 flex justify-end gap-2">
              <Button variant="outline" size="sm" onClick={() => setConfirming(null)}>
                {tc("cancel")}
              </Button>
              <Button size="sm" onClick={onMergeAll} disabled={mergeAll.isPending}>
                {mergeAll.isPending ? t("dialog.merging") : t("dialog.merge")}
              </Button>
            </div>
          </div>
        )}
        {isLoading && (
          <div className="flex justify-center py-12">
            <Loader2 className="size-5 animate-spin text-muted-foreground" />
          </div>
        )}
        {error && <p className="py-8 text-center text-sm text-destructive">{errorMessage(error)}</p>}
        {data && groups.length === 0 && (chat?.suggestions.length ?? 0) === 0 && <p className="py-8 text-center text-sm text-muted-foreground">{t("none")}</p>}
        {likely.length > 0 && (
          <section className="mt-4 flex flex-col gap-3">
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="text-sm font-semibold text-foreground">{t("likely", { count: likely.length })}</h2>
              <SelectButtons groups={likely} selected={selected} onChange={setPicked} />
            </div>
            {likely.map(card)}
          </section>
        )}
        {possible.length > 0 && (
          <Section
            title={t("possible", { count: possible.length })}
            open={open.possible}
            onToggle={() => setOpen((o) => ({ ...o, possible: !o.possible }))}
            actions={<SelectButtons groups={possible} selected={selected} onChange={setPicked} />}
          >
            {possible.map(card)}
          </Section>
        )}
        {/* After the contacts' duplicates: a person suggested once per duplicate contact is merged first. */}
        {chat && <ChatSuggestions view={chat} groups={groups} onReview={(g) => review(g, true)} />}
        {dismissed.length > 0 && (
          <Section title={t("dismissedTitle", { count: dismissed.length })} open={open.dismissed} onToggle={() => setOpen((o) => ({ ...o, dismissed: !o.dismissed }))}>
            {dismissed.map((p) => (
              <div key={ids(p.members).join("|")} className="flex items-center gap-2 text-sm text-foreground">
                <span className="min-w-0 flex-1 truncate">{p.members.map(displayName).join(" · ")}</span>
                <Button variant="ghost" size="sm" disabled={dismiss.isPending} onClick={() => dismiss.mutate({ members: ids(p.members), on: false })}>
                  {tc("undo")}
                </Button>
              </div>
            ))}
          </Section>
        )}
        {merges.length > 0 && (
          <Section title={t("recentTitle", { count: merges.length })} open={open.recent} onToggle={() => setOpen((o) => ({ ...o, recent: !o.recent }))}>
            {merges.map((m) => (
              <div key={m.id} data-testid="contact-merge" className="flex flex-col gap-1 text-sm text-foreground">
                <div className="flex items-center gap-2">
                  <span className="min-w-0 flex-1 truncate">
                    {m.kind === "move"
                      ? t("movedRow", { removed: m.removed.map((r) => r.name || r.email).join(", "), survivor: m.survivor.name || m.survivor.email })
                      : m.kind === "link"
                        ? t("linkedRow", { others: m.removed.map((r) => r.name || r.email).join(", "), shown: m.survivor.name || m.survivor.email })
                        : t("mergedRow", { removed: m.removed.map((r) => r.name || r.email).join(", "), survivor: m.survivor.name || m.survivor.email })}
                    {m.write?.kind === "fill" && <span className="ml-1 text-xs text-muted-foreground">({t("write.filledRow")})</span>}
                    {m.write?.kind === "merge" && (
                      <span className="ml-1 text-xs text-muted-foreground">({t("write.inBookRow", { book: m.write.parts[0]?.book_name ?? "" })})</span>
                    )}
                  </span>
                  {m.state === "partial" && !m.write?.undoing && (
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={finishWrites.isPending}
                      onClick={() =>
                        finishWrites.mutate(m.id, {
                          onSuccess: (r) => {
                            const said = linkMessage(m.survivor.name || m.survivor.email, r);
                            (said.ok ? toast.success : toast.error)(said.text);
                          },
                          onError: (err) => toast.error(errorMessage(err)),
                        })
                      }
                    >
                      {t("write.finish")}
                    </Button>
                  )}
                  {m.write?.undoing && (
                    <Button variant="ghost" size="sm" disabled={abandonUndo.isPending} onClick={() => void giveUp(m.id)}>
                      {t("write.abandon")}
                    </Button>
                  )}
                  {m.can_undo ? (
                    <Button variant="ghost" size="sm" disabled={undoMerge.isPending} onClick={() => undo(m.id)}>
                      {tc("undo")}
                    </Button>
                  ) : (
                    <span className="text-xs text-muted-foreground">{m.state === "abandoned" ? t("write.abandonedRow") : t("undoneRow")}</span>
                  )}
                </div>
                {m.state === "partial" && m.write?.undoing && <p className="text-xs text-destructive">{t("write.undoing")}</p>}
                {m.state === "partial" && m.write && !m.write.undoing && (
                  <p className="text-xs text-destructive">{t("write.notFinished", { names: unfinished(m.write.parts).map((p) => p.name).join(", ") })}</p>
                )}
                {m.state === "partial" && m.write && !m.write.undoing && m.write.parts.some((p) => p.error === "changed") && (
                  <p className="text-xs text-muted-foreground">
                    {t("write.changed", {
                      names: m.write.parts
                        .filter((p) => p.error === "changed")
                        .map((p) => p.name)
                        .join(", "),
                    })}
                  </p>
                )}
                {asking === m.id && (
                  <div role="alert" className="rounded-md border border-border bg-muted/40 p-2">
                    <p className="text-xs text-foreground">{t("changedTitle", { name: m.survivor.name || m.survivor.email })}</p>
                    <div className="mt-2 flex flex-wrap justify-end gap-2">
                      <Button variant="outline" size="sm" onClick={() => undo(m.id, "keep")}>
                        {t("keepChanges")}
                      </Button>
                      <Button size="sm" onClick={() => undo(m.id, "restore")}>
                        {t("restore")}
                      </Button>
                    </div>
                  </div>
                )}
              </div>
            ))}
          </Section>
        )}
      </div>
      {reviewing && (
        <MergeDialog
          key={reviewing.token}
          group={reviewing}
          onClose={() => setReviewing(null)}
          onMerge={(c) => onMerge(reviewing, c)}
          isPending={merge.isPending || link.isPending}
          position={walk.stepped + left > 0 ? { index: walk.stepped + 1, total: walk.stepped + left + 1 } : undefined}
          onSkip={left > 0 ? () => step(reviewing, { ...walk, stepped: walk.stepped + 1, skipped: new Set([...walk.skipped, reviewing.token]) }) : undefined}
        />
      )}
    </div>
  );
}

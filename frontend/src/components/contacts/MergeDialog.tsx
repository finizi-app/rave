"use client";

import { useMemo, useState } from "react";
import { Button } from "@/components/ui/button";
import { Dialog } from "@/components/ui/Dialog";
import { displayName } from "@/hooks/useAllContacts";
import { useContactBooks } from "@/hooks/useContacts";
import { SourceBadge, bookLabel } from "@/components/contacts/ContactSource";
import { useTranslations } from "@/lib/i18n";
import type { Contact, ContactBook, ContactEntry, DuplicateGroup, LinkWrite, MergeFields, PostalAddress } from "@/types/contact";

/** One line of a postal address. */
function addressLine(a: PostalAddress): string {
  return [a.street.replace(/\n/g, ", "), [a.postal_code, a.city].filter(Boolean).join(" "), a.region, a.country].filter(Boolean).join(", ");
}

/** The members' different non-empty values of a field, in the members' order. */
function choices(members: Contact[], pick: (c: Contact) => string): string[] {
  const out: string[] = [];
  for (const m of members) {
    const v = pick(m).trim();
    if (v && !out.includes(v)) out.push(v);
  }
  return out;
}

/** What the dialog starts with: the suggested merge. A link may also write to the books (`write`). */
export type MergeChoice = { survivor: string; fields: MergeFields; write?: LinkWrite };

/** The merged contact from the choices: kept entries in their order, the main address first. */
export function mergedFields(
  group: DuplicateGroup,
  c: { name: string; company: string; birthday: string; notes: string; photo: string; main: string; emails: Set<string>; phones: Set<string>; addresses: Set<number> },
): MergeFields {
  const emails: ContactEntry[] = group.defaults.emails.filter((e) => c.emails.has(e.value));
  const main = emails.findIndex((e) => e.value === c.main);
  if (main > 0) emails.unshift(...emails.splice(main, 1));
  return {
    name: c.name,
    emails,
    phones: group.defaults.phones.filter((p) => c.phones.has(p.value)),
    company: c.company,
    birthday: c.birthday,
    notes: c.notes,
    addresses: group.defaults.addresses.filter((_, i) => c.addresses.has(i)),
    photo_from: c.photo,
  };
}

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <fieldset className="grid gap-1 border-t border-border py-3 sm:grid-cols-[9rem_1fr] sm:gap-3">
      <legend className="sr-only">{label}</legend>
      <div aria-hidden="true" className="text-sm font-medium text-muted-foreground">{label}</div>
      <div className="flex min-w-0 flex-col gap-1.5">{children}</div>
    </fieldset>
  );
}

function Pick({ name, value, checked, onChange, children, type = "radio", disabled = false }: {
  name: string;
  value: string;
  checked: boolean;
  onChange: () => void;
  children: React.ReactNode;
  type?: "radio" | "checkbox";
  disabled?: boolean;
}) {
  return (
    <label className="flex min-w-0 items-start gap-2 text-sm text-foreground">
      <input type={type} name={name} value={value} checked={checked} disabled={disabled} onChange={onChange} className="mt-0.5 shrink-0 accent-primary" />
      <span className="min-w-0 break-words">{children}</span>
    </label>
  );
}

/** Digits of a phone number (with a leading +), to compare numbers however written. */
const numberKey = (v: string) => (v.trim().startsWith("+") ? "+" : "") + v.replace(/\D/g, "");

type DialogProps = {
  group: DuplicateGroup;
  onClose: () => void;
  /** Merge with the choices, or (a `linkable` group) link with `survivor` as the one shown. */
  onMerge: (choice: MergeChoice) => void;
  isPending: boolean;
  /** Where this group is when going through them one by one. */
  position?: { index: number; total: number };
  /** Leave this group as it is and go on to the next. */
  onSkip?: () => void;
};

/**
 * Review and merge: each field of the merged contact with the members'
 * values to choose from (one value, or entries to keep), the suggested
 * merge chosen; which contact stays and which go. Contacts of Rave's own, or
 * contacts of Rave's own folded into one address book's contact
 * (`into_card`): the card stays as it is (its fields and entries are not
 * choices), the entries the others bring are kept on it in Rave only.
 * Contacts of one address book Rave can write to (`in_book`): merged there,
 * after a confirmation that names what is deleted from the book (the card
 * keeps its photo). Contacts of different address books (`linkable`): linked
 * as one person instead ([`LinkBody`]), nothing to choose but the contact it
 * is shown as.
 */
export function MergeDialog(props: DialogProps) {
  return props.group.linkable ? <LinkDialog {...props} /> : <MergeFieldsDialog {...props} />;
}

/** The dialog's frame: a title, a scrolling body, the buttons. */
function Frame({ title, onClose, children, buttons }: { title: React.ReactNode; onClose: () => void; children: React.ReactNode; buttons: React.ReactNode }) {
  return (
    // Phones: a sheet sized to its content (full screen left a gap above the buttons).
    <Dialog onClose={onClose} title={title} size="lg" mobile="sheet" testId="merge-dialog" footer={buttons}>
      {children}
    </Dialog>
  );
}

/**
 * What a move into `into`'s book does with each of the others: deleted from its book (`moved`),
 * or left as it is and linked (`stays`: a read-only book, the same book, Rave's own).
 */
export function movePlan(members: Contact[], into: Contact, bookOf: (c: Contact) => ContactBook | undefined) {
  const writable = (c: Contact) => !!bookOf(c)?.can_write;
  const others = members.filter((m) => m.id !== into.id);
  const moved = others.filter((m) => writable(m) && m.book_id !== into.book_id);
  return { moved, stays: others.filter((m) => !moved.includes(m)) };
}

/**
 * Link as one person: contacts of different address books (Google, CardDAV
 * accounts) shown as one in Rave, each kept and edited where it is. The
 * choice is the contact whose name and photo the person shows, and whether
 * to write to the address books too: nothing (the default), fill in both
 * (each writable book gets what it lacks, add only), or move into the chosen
 * contact's book (the others deleted from theirs, after a confirmation that
 * names each; read-only books are never written to or deleted from).
 */
function LinkDialog({ group, onClose, onMerge, isPending, position, onSkip }: DialogProps) {
  const t = useTranslations("contacts.duplicates");
  const tc = useTranslations("common");
  const { data: books = [] } = useContactBooks();
  const bookOf = (c: Contact): ContactBook | undefined => (c.book_id != null ? books.find((b) => b.id === c.book_id) : undefined);
  const writable = (c: Contact) => !!bookOf(c)?.can_write;
  const placeOf = (c: Contact) => {
    const b = bookOf(c);
    return b ? bookLabel(b) : t("link.rave");
  };
  const [primary, setPrimary] = useState(group.members[0].id);
  const [write, setWrite] = useState<LinkWrite | "none">("none");
  const [confirming, setConfirming] = useState(false);
  const places = [...new Set(group.members.map(placeOf))];
  // Contacts a move can go into: of a writable book, with another contact to move in.
  const intoChoices = group.members.filter((m) => writable(m) && movePlan(group.members, m, bookOf).moved.length > 0);
  const canFill = group.members.some(writable);
  const moving = write === "move";
  const into = group.members.find((m) => m.id === primary) ?? group.members[0];
  const plan = movePlan(group.members, into, bookOf);
  const choose = (w: LinkWrite | "none") => {
    setWrite(w);
    setConfirming(false);
    // A move goes into a contact of a writable book.
    if (w === "move" && !intoChoices.some((m) => m.id === primary) && intoChoices[0]) setPrimary(intoChoices[0].id);
  };
  const submit = () => onMerge({ survivor: primary, fields: group.defaults, ...(write === "none" ? {} : { write }) });
  const title = (
    <>
      {position && position.index > 1 ? t("dialog.next", position) : t("link.title")}
      {position && position.index === 1 && <span className="ml-2 text-sm font-normal text-muted-foreground">{t("dialog.position", position)}</span>}
    </>
  );
  const busy = isPending ? (moving ? t("link.moving") : t("link.linking")) : null;
  return (
    <Frame
      title={title}
      onClose={onClose}
      buttons={
        <>
          <Button type="button" variant="outline" size="sm" onClick={confirming ? () => setConfirming(false) : onClose}>
            {confirming ? t("link.back") : position ? tc("done") : tc("cancel")}
          </Button>
          {onSkip && !confirming && (
            <Button type="button" variant="outline" size="sm" disabled={isPending} onClick={onSkip}>
              {t("dialog.skip")}
            </Button>
          )}
          {moving && !confirming ? (
            <Button type="button" size="sm" disabled={isPending || plan.moved.length === 0} onClick={() => setConfirming(true)}>
              {t("link.moveNext")}
            </Button>
          ) : (
            <Button type="button" size="sm" variant={confirming ? "destructive" : "default"} disabled={isPending} onClick={submit}>
              {busy ?? (confirming ? t("link.moveConfirm", { count: plan.moved.length }) : write === "fill" ? t("link.linkFill") : t("link.link"))}
            </Button>
          )}
        </>
      }
    >
      {confirming ? (
        <div role="alert" aria-labelledby="link-move-title" className="py-1 text-sm text-foreground">
          <p id="link-move-title" className="font-semibold">{t("link.moveTitle", { name: displayName(into), book: placeOf(into) })}</p>
          <ul className="mt-2 list-inside list-disc">
            {plan.moved.map((m) => (
              <li key={m.id}>{t("link.deletedFrom", { book: placeOf(m), name: displayName(m) })}</li>
            ))}
          </ul>
          {plan.stays.length > 0 && (
            <ul className="mt-2 list-inside list-disc text-muted-foreground">
              {plan.stays.map((m) => (
                <li key={m.id}>{t("link.staysLinked", { book: placeOf(m), name: displayName(m) })}</li>
              ))}
            </ul>
          )}
          <p className="mt-3 text-xs text-muted-foreground">{t("link.moveKept")}</p>
        </div>
      ) : (
        <>
          <p className="pb-3 text-sm text-foreground">{write === "none" ? t("link.explain", { places: places.join(", ") }) : t("link.explainWrite", { places: places.join(", ") })}</p>
          <Row label={moving ? t("link.moveInto") : t("link.showAs")}>
            {group.members.map((m) => {
              const book = bookOf(m);
              const lines = [m.email, ...(m.emails ?? []).map((e) => e.value), ...(m.phones ?? []).map((p) => p.value)].filter(Boolean);
              return (
                <Pick key={m.id} name="link-primary" value={m.id} checked={primary === m.id} disabled={moving && !intoChoices.some((c) => c.id === m.id)} onChange={() => setPrimary(m.id)}>
                  <span className="flex items-center gap-1.5">
                    <span className="font-medium">{displayName(m)}</span>
                    {book && <SourceBadge book={book} />}
                    <span className="text-xs text-muted-foreground">{placeOf(m)}</span>
                    {book && !book.can_write && <span className="text-xs text-muted-foreground">({t("link.readOnly")})</span>}
                  </span>
                  {lines.length > 0 && <span className="block text-xs text-muted-foreground">{lines.join(" · ")}</span>}
                </Pick>
              );
            })}
          </Row>
          <Row label={t("link.books")}>
            <Pick name="link-write" value="none" checked={write === "none"} onChange={() => choose("none")}>
              {t("link.writeNone")}
            </Pick>
            <Pick name="link-write" value="fill" checked={write === "fill"} disabled={!canFill} onChange={() => choose("fill")}>
              {t("link.fill")}
              <span className="block text-xs text-muted-foreground">{t("link.fillHint")}</span>
            </Pick>
            <Pick name="link-write" value="move" checked={moving} disabled={intoChoices.length === 0} onChange={() => choose("move")}>
              {t("link.move")}
              <span className="block text-xs text-muted-foreground">{t("link.moveHint")}</span>
            </Pick>
          </Row>
          {moving && plan.moved.length > 0 && (
            <p className="border-t border-border py-3 text-xs text-muted-foreground">
              {t("link.willDelete", { names: plan.moved.map((m) => `${displayName(m)} (${placeOf(m)})`).join(", ") })}
            </p>
          )}
          {write === "none" && <p className="border-t border-border py-3 text-xs text-muted-foreground">{t("link.hint")}</p>}
        </>
      )}
    </Frame>
  );
}

function MergeFieldsDialog({
  group,
  onClose,
  onMerge,
  isPending,
  position,
  onSkip,
}: DialogProps) {
  const t = useTranslations("contacts.duplicates");
  const tc = useTranslations("common");
  const { data: books = [] } = useContactBooks();
  const members = group.members;
  const d = group.defaults;
  const card = group.into_card ? members[0] : null;
  // Contacts of one address book: merged there; one of its cards stays.
  const inBook = !!group.in_book;
  const theBook = books.find((b) => b.id === (card ?? (inBook ? members[0] : null))?.book_id);
  const bookName = theBook ? (inBook ? bookLabel(theBook) : theBook.name) : "";
  const [confirming, setConfirming] = useState(false);
  // The card's own entries (and what it keeps in Rave only already): always kept.
  const onCard = useMemo(() => {
    if (!card) return null;
    return {
      emails: new Set([card.email, ...(card.emails ?? []).map((e) => e.value)].filter(Boolean).map((v) => v.toLowerCase())),
      phones: new Set((card.phones ?? []).map((p) => numberKey(p.value))),
      addresses: new Set((card.addresses ?? []).map((a) => addressLine(a))),
    };
  }, [card]);
  const cardEmail = (v: string) => !!onCard?.emails.has(v.toLowerCase());
  const cardPhone = (v: string) => !!onCard?.phones.has(numberKey(v));
  const cardAddress = (a: PostalAddress) => !!onCard?.addresses.has(addressLine(a));
  const localOnly = <span className="ml-1 text-xs text-muted-foreground">({t("dialog.localOnly")})</span>;
  const [survivor, setSurvivor] = useState(members[0].id);
  const [name, setName] = useState(d.name);
  const [company, setCompany] = useState(d.company);
  const [birthday, setBirthday] = useState(d.birthday);
  const [photo, setPhoto] = useState(d.photo_from);
  const [main, setMain] = useState(d.emails[0]?.value ?? "");
  const [emails, setEmails] = useState(() => new Set(d.emails.map((e) => e.value)));
  const [phones, setPhones] = useState(() => new Set(d.phones.map((p) => p.value)));
  const [addresses, setAddresses] = useState(() => new Set(d.addresses.map((_, i) => i)));
  const noteChoices = useMemo(() => choices(group.into_card ? members.slice(0, 1) : members, (m) => m.notes), [members, group.into_card]);
  const [notes, setNotes] = useState(d.notes);

  const toggle = <T,>(set: Set<T>, v: T, update: (s: Set<T>) => void) => {
    const next = new Set(set);
    if (next.has(v)) next.delete(v);
    else next.add(v);
    update(next);
  };
  const toggleEmail = (v: string) =>
    toggle(emails, v, (next) => {
      setEmails(next);
      // The main address is one that is kept.
      if (!next.has(main)) setMain(d.emails.find((e) => next.has(e.value))?.value ?? "");
    });

  // Folded into a card: its own values only.
  const pickFrom = card ? [card] : members;
  const names = choices(pickFrom, (m) => m.name);
  const companies = choices(pickFrom, (m) => m.company);
  const birthdays = choices(pickFrom, (m) => m.birthday ?? "");
  // A card keeps its own photo (Rave does not write photos to a book).
  const photos = card || inBook ? [] : members.filter((m) => m.photo);
  const going = members.filter((m) => m.id !== survivor);
  const keeping = members.find((m) => m.id === survivor) ?? members[0];
  const goingCards = going.filter((m) => inBook && m.book_id === keeping.book_id);
  const goingOwn = going.filter((m) => !goingCards.includes(m));
  const fields = mergedFields(group, { name, company, birthday, notes, photo, main, emails, phones, addresses });
  const blank = !fields.name && fields.emails.length === 0 && fields.phones.length === 0 && !fields.company;

  const single = (list: string[], value: string, set: (v: string) => void, field: string) =>
    list.length <= 1 ? (
      <span className="text-sm text-foreground">{list[0] ?? "—"}</span>
    ) : (
      list.map((v) => (
        <Pick key={v} name={`merge-${field}`} value={v} checked={value === v} onChange={() => set(v)}>
          {v}
        </Pick>
      ))
    );

  const title = (
    <>
      {position && position.index > 1 ? t("dialog.next", position) : t("dialog.title")}
      {position && position.index === 1 && <span className="ml-2 text-sm font-normal text-muted-foreground">{t("dialog.position", position)}</span>}
    </>
  );
  return (
    <Frame
      title={title}
      onClose={onClose}
      buttons={
        <>
          {confirming ? (
            <Button type="button" variant="outline" size="sm" disabled={isPending} onClick={() => setConfirming(false)}>
              {t("link.back")}
            </Button>
          ) : (
            <Button type="button" variant="outline" size="sm" onClick={onClose}>
              {position ? tc("done") : tc("cancel")}
            </Button>
          )}
          {onSkip && !confirming && (
            <Button type="button" variant="outline" size="sm" disabled={isPending} onClick={onSkip}>
              {t("dialog.skip")}
            </Button>
          )}
          <Button
            type="button"
            size="sm"
            variant={confirming ? "destructive" : "default"}
            disabled={isPending || blank}
            // Merged inside a book: what is deleted from it is confirmed first.
            onClick={() => (inBook && !confirming ? setConfirming(true) : onMerge({ survivor, fields }))}
          >
            {isPending ? t("dialog.merging") : confirming ? t("dialog.mergeAndDelete") : inBook ? t("dialog.mergeNext") : t("dialog.merge")}
          </Button>
        </>
      }
    >
          {confirming ? (
            <div role="alert" data-testid="merge-in-book-confirm" className="flex flex-col gap-2 py-2">
              <p className="text-sm font-semibold text-foreground">{t("dialog.inBookConfirmTitle", { book: bookName })}</p>
              <p className="text-sm text-foreground">
                {t(theBook?.kind === "google" ? "dialog.inBookConfirmGoogle" : "dialog.inBookConfirmBook", {
                  name: displayName(keeping),
                  names: goingCards.map(displayName).join(", "),
                  count: goingCards.length,
                  book: bookName,
                })}
              </p>
              {goingOwn.length > 0 && <p className="text-xs text-muted-foreground">{t("dialog.willDelete", { names: goingOwn.map(displayName).join(", ") })}</p>}
            </div>
          ) : (
          <>
          <Row label={t("dialog.keep")}>
            {card ? (
              <>
                <span className="text-sm text-foreground">{t("dialog.keepCard", { name: displayName(card), book: bookName })}</span>
                <p className="text-xs text-muted-foreground">{t("dialog.foldInto", { names: going.map(displayName).join(", "), book: bookName })}</p>
              </>
            ) : (
            <>
            <select
              aria-label={t("dialog.keep")}
              value={survivor}
              onChange={(e) => setSurvivor(e.target.value)}
              className="h-9 rounded-md border border-input bg-background px-2 text-sm text-foreground outline-none focus:border-ring focus:ring-[3px] focus:ring-ring/50 dark:bg-input/30"
            >
              {/* Merged inside a book: one of its cards stays. */}
              {members.filter((m) => !inBook || m.book_id === members[0].book_id).map((m) => (
                <option key={m.id} value={m.id}>
                  {[displayName(m), m.email].filter(Boolean).join(" · ")}
                </option>
              ))}
            </select>
            {inBook ? (
              <>
                <p className="text-xs text-muted-foreground">{t("dialog.inBookDelete", { book: bookName, names: goingCards.map(displayName).join(", ") })}</p>
                {goingOwn.length > 0 && <p className="text-xs text-muted-foreground">{t("dialog.willDelete", { names: goingOwn.map(displayName).join(", ") })}</p>}
              </>
            ) : (
              <p className="text-xs text-muted-foreground">{t("dialog.willDelete", { names: going.map(displayName).join(", ") })}</p>
            )}
            </>
            )}
          </Row>
          <Row label={t("dialog.name")}>{single(names, name, setName, "name")}</Row>
          {d.emails.length > 0 && (
            <Row label={t("dialog.emails")}>
              {d.emails.map((e) => (
                <div key={e.value} className="flex items-center gap-3">
                  <Pick type="checkbox" name="merge-emails" value={e.value} checked={emails.has(e.value)} disabled={cardEmail(e.value)} onChange={() => toggleEmail(e.value)}>
                    {e.value}
                    {card && !cardEmail(e.value) && localOnly}
                  </Pick>
                  {!card && d.emails.length > 1 && (
                    <label className="ml-auto flex shrink-0 items-center gap-1 text-xs text-muted-foreground">
                      <input
                        type="radio"
                        name="merge-main"
                        checked={main === e.value}
                        disabled={!emails.has(e.value)}
                        onChange={() => setMain(e.value)}
                        className="accent-primary"
                      />
                      {t("dialog.main")}
                    </label>
                  )}
                </div>
              ))}
            </Row>
          )}
          {d.phones.length > 0 && (
            <Row label={t("dialog.phones")}>
              {d.phones.map((p) => (
                <Pick key={p.value} type="checkbox" name="merge-phones" value={p.value} checked={phones.has(p.value)} disabled={cardPhone(p.value)} onChange={() => toggle(phones, p.value, setPhones)}>
                  {p.value}
                  {card && !cardPhone(p.value) && localOnly}
                </Pick>
              ))}
            </Row>
          )}
          {companies.length > 0 && <Row label={t("dialog.company")}>{single(companies, company, setCompany, "company")}</Row>}
          {birthdays.length > 0 && <Row label={t("dialog.birthday")}>{single(birthdays, birthday, setBirthday, "birthday")}</Row>}
          {d.addresses.length > 0 && (
            <Row label={t("dialog.addresses")}>
              {d.addresses.map((a, i) => (
                <Pick key={i} type="checkbox" name="merge-addresses" value={String(i)} checked={addresses.has(i)} disabled={cardAddress(a)} onChange={() => toggle(addresses, i, setAddresses)}>
                  {addressLine(a)}
                  {card && !cardAddress(a) && localOnly}
                </Pick>
              ))}
            </Row>
          )}
          {noteChoices.length > 0 && (
            <Row label={t("dialog.notes")}>
              {noteChoices.length === 1 ? (
                <span className="whitespace-pre-wrap text-sm text-foreground">{noteChoices[0]}</span>
              ) : (
                <>
                  <Pick name="merge-notes" value="both" checked={notes === d.notes} onChange={() => setNotes(d.notes)}>
                    {t("dialog.notesBoth")}
                  </Pick>
                  {noteChoices.map((n) => (
                    <Pick key={n} name="merge-notes" value={n} checked={notes === n} onChange={() => setNotes(n)}>
                      <span className="whitespace-pre-wrap">{n}</span>
                    </Pick>
                  ))}
                </>
              )}
            </Row>
          )}
          {photos.length > 0 && (
            <Row label={t("dialog.photo")}>
              {photos.map((m) => (
                <Pick key={m.id} name="merge-photo" value={m.id} checked={photo === m.id} onChange={() => setPhoto(m.id)}>
                  {t("dialog.photoOf", { name: displayName(m) })}
                </Pick>
              ))}
              <Pick name="merge-photo" value="" checked={photo === ""} onChange={() => setPhoto("")}>
                {t("dialog.noPhoto")}
              </Pick>
            </Row>
          )}
          {card && <p className="border-t border-border py-3 text-xs text-muted-foreground">{t("dialog.cardFields", { book: bookName })}</p>}
          {inBook && <p className="border-t border-border py-3 text-xs text-muted-foreground">{t("dialog.inBookPhoto", { name: displayName(keeping), book: bookName })}</p>}
          </>
          )}
    </Frame>
  );
}

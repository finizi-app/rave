"use client";

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { motion } from "framer-motion";
import { Building2, Phone, Star } from "lucide-react";
import { cn } from "@/lib/utils";
import { ContactCard, InitialsAvatar, photoOf } from "@/components/contacts/ContactCard";
import { displayName, hasAddress, secondLine } from "@/hooks/useAllContacts";
import { getMotionTokens, type AnimationMode } from "@/lib/motion/config";
import { useTranslations } from "@/lib/i18n";
import { SourceBadge } from "@/components/contacts/ContactSource";
import type { Contact, ContactBook, ContactGroup } from "@/types/contact";

/** About one small card plus the gap (px), to fill the pane. */
const CARD_W = 272 + 12;
const CARD_H = 62 + 12;

/**
 * Cards from where the list is (its first row in view) onwards, as many as
 * fill the pane, in columns of different heights. The chosen one is the full
 * card, ringed. New cards fade in and the others move to their new places
 * (with animations on).
 */
export function ContactMasonry({
  contacts,
  start,
  selectedId,
  onSelect,
  onDelete,
  isDeleting,
  groups,
  books,
  animationMode,
  onMergeWith,
}: {
  contacts: Contact[];
  start: number;
  selectedId: string | null;
  onSelect: (c: Contact) => void;
  onDelete: (id: string) => void;
  isDeleting: boolean;
  groups: ContactGroup[];
  /** Address books by id, for the source icon on each card. */
  books?: Map<number, ContactBook>;
  animationMode: AnimationMode;
  /** Merge with… on the full card. */
  onMergeWith?: (c: Contact) => void;
}) {
  const paneRef = useRef<HTMLDivElement>(null);
  const [capacity, setCapacity] = useState(24);
  useLayoutEffect(() => {
    const el = paneRef.current;
    if (!el) return;
    const measure = () => {
      const cols = Math.max(1, Math.floor((el.clientWidth - 32 + 12) / CARD_W));
      const rows = Math.ceil((el.clientHeight - 32) / CARD_H);
      setCapacity(Math.max(6, cols * rows));
    };
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // Follow the list once it rests: while it scrolls the cards stay (dimmed),
  // then the new set fades in as a whole. Cards moving one by one between
  // columns looked like a pile-up.
  const [shownStart, setShownStart] = useState(start);
  const scrolling = shownStart !== start;
  useEffect(() => {
    if (start === shownStart) return;
    const timer = setTimeout(() => setShownStart(start), 120);
    return () => clearTimeout(timer);
  }, [start, shownStart]);
  const selectedAt = contacts.slice(shownStart, shownStart + capacity).findIndex((c) => c.id === selectedId);
  // The selected card is a big one: leave room for it, but never leave it out.
  const shown = contacts.slice(shownStart, shownStart + (selectedAt < 0 ? capacity : Math.max(capacity - 4, selectedAt + 1)));

  const selectedRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    selectedRef.current?.scrollIntoView({ block: "nearest", behavior: animationMode === "off" ? "auto" : "smooth" });
  }, [selectedId, animationMode]);

  const animate = animationMode !== "off";
  const d = getMotionTokens(animationMode).duration;

  return (
    <div
      ref={paneRef}
      // Not a scroller of its own (it follows the list): what does not fit is
      // cut off, faded at the bottom.
      className="h-full overflow-hidden p-4 [mask-image:linear-gradient(to_bottom,black_calc(100%-3rem),transparent)]"
    >
      <motion.div
        key={shownStart}
        initial={animate ? { opacity: 0, y: 8 } : false}
        animate={{ opacity: scrolling ? 0.55 : 1, y: 0 }}
        transition={{ duration: d.normal, ease: [0.2, 0.8, 0.2, 1] }}
        className="columns-[17rem] gap-3"
      >
        {shown.map((c) =>
          c.id === selectedId ? (
            <motion.div
              key={c.id}
              ref={selectedRef}
              initial={animate ? { scale: 0.96 } : false}
              animate={{ scale: 1 }}
              transition={{ duration: d.fast }}
              data-testid="contact-selected-card"
              className="mb-3 break-inside-avoid rounded-xl ring-2 ring-primary ring-offset-2 ring-offset-background"
            >
              <ContactCard contact={c} onDelete={onDelete} isDeleting={isDeleting} groups={groups} onMergeWith={onMergeWith} />
            </motion.div>
          ) : (
            <div key={c.id} data-testid="contact-mini-card" className="mb-3 break-inside-avoid">
              <MiniCard contact={c} book={c.book_id != null ? books?.get(c.book_id) : undefined} onClick={() => onSelect(c)} />
            </div>
          ),
        )}
      </motion.div>
    </div>
  );
}

function MiniCard({ contact, book, onClick }: { contact: Contact; book?: ContactBook; onClick: () => void }) {
  const t = useTranslations("contacts");
  const name = displayName(contact);
  const sub = secondLine(contact);
  // Without an address the phone number is the line under the name (not repeated below).
  const phone = hasAddress(contact) ? contact.phones?.[0]?.value : undefined;
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label={t("showContact", { name })}
      className={cn(
        "flex w-full flex-col gap-2 rounded-xl border border-border bg-card p-3 text-left transition-[colors,transform] hover:-translate-y-0.5 hover:border-primary/50 hover:bg-accent/40 motion-reduce:hover:translate-y-0",
      )}
    >
      <div className="flex items-center gap-3">
        <InitialsAvatar name={name} email={contact.email} size="sm" photo={photoOf(contact)} />
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-1">
            <span className="truncate text-sm font-medium">{name}</span>
            {contact.is_favorite && <Star className="size-3 shrink-0 fill-amber-400 text-amber-400" />}
            {book && <SourceBadge book={book} className="ml-auto" />}
          </div>
          {sub && (
            <div className="flex items-center gap-1 truncate text-xs text-muted-foreground" data-testid="contact-mini-second-line">
              {!hasAddress(contact) && <Phone className="size-3 shrink-0" aria-hidden="true" />}
              <span className="truncate">{sub}</span>
            </div>
          )}
        </div>
      </div>
      {(contact.company || phone) && (
        <div className="space-y-1 text-xs text-muted-foreground">
          {contact.company && (
            <div className="flex items-center gap-1.5 truncate">
              <Building2 className="size-3 shrink-0" />
              <span className="truncate">{contact.company}</span>
            </div>
          )}
          {phone && (
            <div className="flex items-center gap-1.5 truncate">
              <Phone className="size-3 shrink-0" />
              <span className="truncate">{phone}</span>
            </div>
          )}
        </div>
      )}
      {contact.notes && <p className="line-clamp-3 text-xs text-muted-foreground">{contact.notes}</p>}
    </button>
  );
}

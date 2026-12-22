"use client";

import { BookUser } from "lucide-react";
import { cn } from "@/lib/utils";
import { GoogleIcon } from "@/components/shared/GoogleIcon";
import { useTranslations } from "@/lib/i18n";
import type { ContactBook } from "@/types/contact";

/** A book by name: "Google · account" for Google, "Book · account" for a calendar & contacts account. */
export function bookLabel(book: ContactBook): string {
  return book.kind === "google" ? `Google · ${book.account}` : `${book.name} · ${book.account}`;
}

/** The book's name and account in words, and whether it is read-only (tooltips, screen readers). */
export function useBookTitle() {
  const t = useTranslations("contacts");
  return (book: ContactBook) => {
    const from = book.kind === "google" ? t("source.fromGoogle", { account: book.account }) : t("card.fromBook", { book: book.name, account: book.account });
    return book.can_write ? from : `${from} · ${t("source.readOnly")}`;
  };
}

/** Google's G for a Google account's contacts, a book for a calendar & contacts account's. */
export function BookIcon({ book, className }: { book: ContactBook; className?: string }) {
  return book.kind === "google" ? (
    <GoogleIcon className={className} />
  ) : (
    <BookUser className={cn("text-muted-foreground", className)} aria-hidden="true" />
  );
}

/** A small icon of where a contact is kept, its book and account as tooltip and label. */
export function SourceBadge({ book, className }: { book: ContactBook; className?: string }) {
  const title = useBookTitle()(book);
  return (
    <span
      role="img"
      aria-label={title}
      title={title}
      data-testid="contact-source-icon"
      data-kind={book.kind ?? "carddav"}
      className={cn("inline-flex shrink-0 items-center", className)}
    >
      <BookIcon book={book} className="size-3.5" />
    </span>
  );
}

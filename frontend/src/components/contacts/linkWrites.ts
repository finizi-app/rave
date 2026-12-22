"use client";

import { useTranslations } from "@/lib/i18n";
import type { LinkWritePart, LinkWriteReport } from "@/types/contact";

/** The contacts a link's writes did not get to (an error, or still to be deleted). */
export function unfinished(parts: LinkWritePart[]): LinkWritePart[] {
  return parts.filter((p) => !!p.error || (p.role === "move" && (p.state === "pending" || p.state === "deleting")));
}

/**
 * The message after a link: linked, filled in (how many values), moved (how many deleted), or which
 * writes did not happen (`ok` false; the link stands, Finish under Recent merges goes on). Also for
 * a merge inside one address book (`kind` "merge"): merged, or which contacts are not deleted yet.
 */
export function useLinkMessage() {
  const t = useTranslations("contacts.duplicates");
  return (name: string, write?: LinkWriteReport): { ok: boolean; text: string } => {
    if (!write) return { ok: true, text: t("linked", { name }) };
    const names = unfinished(write.parts).map((p) => p.name).join(", ");
    if (write.kind === "merge") {
      if (write.state === "partial") return { ok: false, text: t("write.inBookPartial", { name, names }) };
      return { ok: true, text: t("merged", { name }) };
    }
    if (write.state === "partial") return { ok: false, text: t("write.partial", { names }) };
    if (write.kind === "move") {
      const deleted = write.parts.filter((p) => p.role === "move" && p.state === "deleted").length;
      return { ok: true, text: t("write.moved", { name, count: deleted }) };
    }
    return { ok: true, text: t("write.filled", { name, count: write.parts.reduce((n, p) => n + p.added, 0) }) };
  };
}

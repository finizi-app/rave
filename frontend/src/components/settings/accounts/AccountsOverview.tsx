"use client";

import { Fragment, useState } from "react";
import { Star } from "lucide-react";
import { useTranslations } from "@/lib/i18n";
import type { Identity } from "@/types/identity";
import { emptyIdentity, IdentityForm, identityFormData, useDeleteAddress, useSaveIdentity, type ReceiveOption } from "../Identities";
import { SendThroughForm } from "../SendThrough";
import { signaturePreview } from "./model";
import { RouteChip, useRouting } from "./RouteChip";

export interface OverviewRow {
  identity: Identity;
  /** Where its mail arrives: "Mailbox", an account's name (marked when it is switched off), or null (no account). */
  receivesIn: string | null;
  /** Whether its mail is fetched here (false for a switched-off account); true when left out. */
  fetched?: boolean;
  /** A connected account's own address: shown, not edited, and only removed with its account. */
  fixedEmail?: boolean;
}

/**
 * Every address at a glance, on top of the Accounts page: the address (★ for
 * the default, its sender name beneath), where it is received, how it sends
 * (a chip), its signature's first words and its Reply-To. The address opens
 * its form (where it is also deleted) and the chip its Send-through form, in a
 * row below. The one place addresses are managed: the cards only count them.
 * Each row is `address-<id>`, what links to an address point at. On phones
 * each row takes two lines.
 */
export function AccountsOverview({
  rows,
  receiveOptions,
  adding = false,
  onAddDone,
}: {
  rows: OverviewRow[];
  /** Where an address's mail can arrive: the mailbox and each connected mail account. */
  receiveOptions: ReceiveOption[];
  /** The form for a new address is open (the one place addresses are added once this overview shows). */
  adding?: boolean;
  onAddDone?: () => void;
}) {
  const t = useTranslations("settings.accounts");
  const ti = useTranslations("settings.identities");
  const tm = useTranslations("settings.mailbox");
  const { identitySmtp, route } = useRouting();
  const { save, saving } = useSaveIdentity();
  const { del, deleting } = useDeleteAddress();
  const [open, setOpen] = useState<{ id: number; form: "edit" | "send" } | null>(null);
  const showReplyTo = rows.some((r) => r.identity.reply_to);
  const columns = showReplyTo ? 5 : 4;
  const toggle = (id: number, form: "edit" | "send") => setOpen(open?.id === id && open.form === form ? null : { id, form });

  return (
    <div className="space-y-3">
      {adding && (
        <IdentityForm
          initial={{ ...emptyIdentity, account_id: null }}
          receiveOptions={receiveOptions}
          saving={saving}
          onCancel={() => onAddDone?.()}
          onSave={(data) => save(null, data, null, () => onAddDone?.())}
        />
      )}
      <div className="overflow-hidden rounded-lg border border-border bg-card/40">
        <table className="w-full table-fixed text-sm" data-testid="accounts-overview">
          <thead className="max-md:sr-only">
            <tr className="border-b border-border text-left text-xs text-muted-foreground">
              <th scope="col" className="w-[34%] px-3 py-2 font-medium max-md:w-auto">{t("colAddress")}</th>
              <th scope="col" className="px-3 py-2 font-medium max-md:hidden">{t("colReceives")}</th>
              <th scope="col" className="px-3 py-2 font-medium max-md:w-[42%]">{t("colSendsVia")}</th>
              <th scope="col" className="px-3 py-2 font-medium max-md:hidden">{t("colSignature")}</th>
              {showReplyTo && <th scope="col" className="px-3 py-2 font-medium max-md:hidden">{t("colReplyTo")}</th>}
            </tr>
          </thead>
          <tbody className="divide-y divide-border">
            {rows.length === 0 && !adding && (
              <tr>
                <td colSpan={columns} className="px-3 py-4 text-muted-foreground">
                  {tm("noAddresses")}
                </td>
              </tr>
            )}
            {rows.map(({ identity: i, receivesIn, fetched = true, fixedEmail }) => {
              const signature = signaturePreview(i.signature_html, 5);
              const receives = receivesIn ?? t("receivesNone");
              return (
                <Fragment key={i.id}>
                  <tr data-testid="overview-row" id={`address-${i.id}`} className="scroll-mt-6 align-top">
                    <td className="min-w-0 px-3 py-2">
                      <button
                        type="button"
                        className="flex max-w-full items-center gap-1.5 text-left font-medium hover:text-primary"
                        onClick={() => toggle(i.id, "edit")}
                        aria-expanded={open?.id === i.id && open.form === "edit"}
                        aria-label={t("editAddress", { email: i.email })}
                      >
                        {i.is_default && <Star className="size-3.5 shrink-0 fill-primary text-primary" aria-label={t("defaultAddress")} />}
                        <span className="break-all">{i.email}</span>
                      </button>
                      {i.display_name && <div className="truncate text-xs text-muted-foreground">{i.display_name}</div>}
                      {/* Phones: the other columns as a second line. */}
                      <div className="truncate text-xs text-muted-foreground md:hidden" data-testid="overview-row-phone">
                        {[receives, signature ?? t("signatureNone"), i.reply_to ? ti("replyToShort", { address: i.reply_to }) : null]
                          .filter(Boolean)
                          .join(" · ")}
                      </div>
                    </td>
                    <td className="break-words px-3 py-2 text-muted-foreground max-md:hidden" title={receivesIn && fetched ? undefined : t("receivesNoneTitle")}>
                      {receives}
                    </td>
                    <td className="min-w-0 px-3 py-2">
                      <RouteChip
                        route={route(i)}
                        email={i.email}
                        expanded={identitySmtp ? open?.id === i.id && open.form === "send" : undefined}
                        onClick={identitySmtp ? () => toggle(i.id, "send") : undefined}
                      />
                    </td>
                    <td className="break-words px-3 py-2 text-muted-foreground max-md:hidden">{signature ?? t("signatureNone")}</td>
                    {showReplyTo && <td className="break-all px-3 py-2 text-muted-foreground max-md:hidden">{i.reply_to || ""}</td>}
                  </tr>
                  {open?.id === i.id && (
                    <tr>
                      <td colSpan={columns} className="px-3 pb-3">
                        {open.form === "edit" ? (
                          <IdentityForm
                            initial={identityFormData(i)}
                            fixedEmail={fixedEmail}
                            receiveOptions={receiveOptions}
                            saving={saving}
                            onCancel={() => setOpen(null)}
                            onSave={(data) => save(i.id, data, i.account_id ?? null, () => setOpen(null))}
                            onDelete={fixedEmail ? undefined : () => void del(i, () => setOpen(null))}
                            deleting={deleting}
                            deleteBlocked={i.is_default ? ti("cannotDeleteDefaultTitle") : undefined}
                          />
                        ) : (
                          <SendThroughForm identity={i} onDone={() => setOpen(null)} />
                        )}
                      </td>
                    </tr>
                  )}
                </Fragment>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}

/**
 * What became of the invitations a calendar change sends (the
 * `invitations` of a save or delete when Rave mails the guests), told as a
 * toast: in the outbox, or why the guests were not emailed.
 */
import { toast } from "sonner";
import { translate } from "@/lib/i18n";
import { localizeApiError } from "@/lib/apiErrors";
import { apiPost } from "@/lib/api";
import type { HeldInvitations, InvitationsOutcome } from "@/types/calendar";

export function reportInvitations(outcome: InvitationsOutcome | null | undefined): void {
  if (!outcome) return;
  const t = translate("calendar.invitations");
  switch (outcome.status) {
    case "queued":
      if (outcome.guests > 0) {
        toast.success(outcome.method === "CANCEL" ? t("cancelQueued", { count: outcome.guests }) : t("queued", { count: outcome.guests }));
      }
      break;
    case "refused":
    case "failed":
      toast.error(t("notSent", { reason: localizeApiError({ code: outcome.code ?? undefined, message: "" }) }));
      break;
    default:
      // "skipped" (the user chose so) and "none": nothing to say.
      break;
  }
}

/** When the last notice about held invitations was told (its `at`). */
const HELD_SEEN_KEY = "rave.calendar.heldInvitationsSeen";

/**
 * Invitations a phone's meetings left waiting for a sign-in (Rave kept no
 * mail login to send them with): what went now or expired is told once,
 * what still waits (a sending limit) each time.
 */
export function reportHeldInvitations(held: HeldInvitations | null | undefined): void {
  if (!held) return;
  const t = translate("calendar.invitations");
  let seen = 0;
  try {
    seen = Number(localStorage.getItem(HELD_SEEN_KEY)) || 0;
  } catch {
    // No storage: tell it anyway.
  }
  if (held.at > seen) {
    if (held.sent > 0) toast.success(t("heldSent", { count: held.sent }));
    if (held.expired > 0) toast.error(t("heldExpired", { count: held.expired }));
    try {
      localStorage.setItem(HELD_SEEN_KEY, String(held.at));
    } catch {
      // Told again next time.
    }
  }
  if (held.waiting > 0) toast.info(t("heldWaiting", { count: held.waiting }));
}

/** Opening the calendar signed in: held invitations go out now (`POST /calendar/scheduling/held`). */
export async function sendHeldInvitations(): Promise<void> {
  let held: HeldInvitations;
  try {
    held = await apiPost<HeldInvitations>("/calendar/scheduling/held", {});
  } catch {
    // The demo (never held there) or offline: nothing to tell.
    return;
  }
  reportHeldInvitations(held);
}

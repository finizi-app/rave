import { CircleAlert, Clock } from "lucide-react";
import { useTranslations } from "@/lib/i18n";
import { cn } from "@/lib/utils";
import type { ChatMessage } from "@/types/chat";

type Status = NonNullable<ChatMessage["delivery_status"]>;

export function MessageStatus({ status }: { status: Status | "failed" | "sending" }) {
  const t = useTranslations("chat");
  const { state, read, delivered, total } = typeof status === "string"
    ? { state: status, read: 0, delivered: 0, total: null }
    : status;
  const isRead = state === "read";
  const count = isRead ? read : delivered;
  const complete = total !== null && count === total;
  function label() {
    if (state === "failed") return t("notSent");
    if (state === "sending") return t("sending");
    if (state === "sent") return t("statusSent");
    if (total === 1) return isRead ? t("statusRead") : t("statusDelivered");
    if (complete) return isRead ? t("readAllRecipients") : t("deliveredAllRecipients");
    if (total === null) return isRead ? t("readSome") : t("deliveredSome");
    return isRead ? t("readCount", { count, total }) : t("deliveredCount", { count, total });
  }
  const text = label();
  // A tick; the second overlaps the first (as other chat apps draw them).
  function tick(x: number, dim = false) {
    return <path d={`M${x + 1} 7.5l3 3 6.5-7`} fill="none" opacity={dim ? 0.45 : 1} />;
  }
  return (
    // Read in blue (like other chat apps), the rest in the timestamp's muted colour.
    <span role="img" aria-label={text} title={text} className={cn("ms-1 inline-flex align-middle", isRead && "text-sky-600 dark:text-sky-400")}>
      {state === "failed" ? <CircleAlert aria-hidden className="size-3.5 text-destructive" />
        : state === "sending" ? <Clock aria-hidden className="size-3.5" />
        : (
          <svg aria-hidden height="14" width={state === "sent" ? 12 : 17} stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round">
            {tick(0)}
            {state !== "sent" && tick(5, !complete)}
          </svg>
        )}
    </span>
  );
}

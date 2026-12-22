import { parseAddressList } from "@/lib/replyRecipients";

/** A recipient to encrypt to: the bare address to look the key up by, and how to show it. */
export type EncryptionRecipient = { address: string; label: string };

/**
 * The recipients of To, Cc and Bcc to encrypt to: parsed as address lists
 * (display names, quoted names with commas), each address once (case
 * ignored), and without `own`: addresses the user's own key already covers.
 */
export function encryptionRecipients(fields: string[], own: Iterable<string>): EncryptionRecipient[] {
  const skip = new Set([...own].map((a) => a.trim().toLowerCase()));
  const seen = new Set<string>();
  const out: EncryptionRecipient[] = [];
  for (const { name, address } of fields.flatMap((f) => parseAddressList(f))) {
    const key = address.trim().toLowerCase();
    if (!key || skip.has(key) || seen.has(key)) continue;
    seen.add(key);
    out.push({ address: address.trim(), label: name ? `${name} <${address.trim()}>` : address.trim() });
  }
  return out;
}

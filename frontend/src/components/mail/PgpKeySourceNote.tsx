import { useTranslations } from "@/lib/i18n";
import type { KeySource } from "@/lib/pgp/lookup";

/** Where the key that checked a signature came from: " · your key",
 *  " · key via WKD" or " · key from keys.openpgp.org". Nothing when not known. */
export function PgpKeySourceNote({ source }: { source: KeySource | null }) {
  const t = useTranslations("reader.pgp");
  if (!source) return null;
  return (
    <span className="ml-1 font-normal text-muted-foreground">
      · {source === "own" ? t("keyOwn") : source === "wkd" ? t("keyViaWkd") : t("keyFromServer", { server: source })}
    </span>
  );
}

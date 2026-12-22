import { apiGet } from '@/lib/api';
import type { Identity } from '@/types/identity';
import type { KeyServerLookupResponse, PgpKeySummary } from '@/types/pgp';
import { keyForAddress } from './client';
import { lookupWkd } from './wkd';

/** Where a public key came from: `own` (one of the user's own keys), `wkd`,
 *  or the key server's name. */
export type KeySource = 'own' | 'wkd' | (string & {});

export type FoundKey = { key: string; source: KeySource };

/** The user's own public key for `email`: one assigned to an identity with
 *  that address, else one whose user IDs carry it (and that is not revoked
 *  or expired). Null when the user has none for it. */
export async function ownPublicKey(email: string): Promise<string | null> {
  const res = await apiGet<{ keys: PgpKeySummary[] }>('/pgp/keys').catch(() => null);
  const keys = res?.keys ?? [];
  if (keys.length === 0) return null;
  const want = email.trim().toLowerCase();
  if (keys.some((k) => k.identity_id != null)) {
    const ids = await apiGet<{ identities: Identity[] }>('/identities').catch(() => null);
    const mine = new Set(
      (ids?.identities ?? []).filter((i) => i.email.trim().toLowerCase() === want).map((i) => i.id),
    );
    const assigned = keys.find((k) => k.identity_id != null && mine.has(k.identity_id));
    if (assigned) return assigned.public_key;
  }
  for (const k of keys) {
    const key = await keyForAddress({ armored: k.public_key, email }).catch(() => null);
    if (key) return key;
  }
  return null;
}

/** Find the public key for `email`: the user's own keys first (mail to or
 *  from oneself), then WKD (the address's own domain), then the server's
 *  public key servers (`PGP_KEYSERVERS`). A key server's key is only taken
 *  when one of its user IDs is the address. The server asks key servers
 *  only for a user with PGP keys of their own (else, and when a key server
 *  did not answer, `found: false`), and caches answers. */
export async function lookupPublicKey(email: string): Promise<FoundKey | null> {
  const own = await ownPublicKey(email).catch(() => null);
  if (own) return { key: own, source: 'own' };

  const wkd = await lookupWkd(email).catch(() => null);
  if (wkd) return { key: wkd, source: 'wkd' };

  const res = await apiGet<KeyServerLookupResponse>(
    `/pgp/keyserver?email=${encodeURIComponent(email)}`,
  ).catch(() => null);
  if (!res?.found || !res.public_key || !res.source) return null;
  const key = await keyForAddress({ armored: res.public_key, email }).catch(() => null);
  return key ? { key, source: res.source } : null;
}

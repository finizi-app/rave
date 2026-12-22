import * as openpgp from 'openpgp';
import { hasAddress } from './keyAddress';

/**
 * From a key server's answer (one or more armored keys): the first public
 * key that can be used, not revoked or expired (it has an encryption key and
 * a primary user), and whose user IDs carry `email`, armored; else null.
 * A server may return an old revoked key before the one in use.
 */
export async function keyForAddress(armored: string, email: string): Promise<string | null> {
  const keys = await openpgp.readKeys({ armoredKeys: armored });
  for (const key of keys) {
    if (key.isPrivate()) continue;
    try {
      await key.getEncryptionKey();
      await key.getPrimaryUser();
    } catch {
      continue;
    }
    if (hasAddress(key.users.map((u) => u.userID?.email ?? ''), email)) return key.armor();
  }
  return null;
}

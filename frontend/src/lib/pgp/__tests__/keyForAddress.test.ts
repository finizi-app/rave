// @vitest-environment node
import { beforeAll, describe, expect, it } from 'vitest';
import * as openpgp from 'openpgp';
import { keyForAddress } from '../keyForAddress';

const EMAIL = 'alice@example.com';
let good: string;
let revoked: string;
let expired: string;
let other: string;
let privateKey: string;

async function generate(email: string, opts: { date?: Date; keyExpirationTime?: number } = {}) {
  return openpgp.generateKey({ type: 'curve25519', userIDs: [{ name: 'Alice', email }], format: 'armored', ...opts });
}

beforeAll(async () => {
  const g = await generate(EMAIL);
  good = g.publicKey;
  privateKey = g.privateKey;
  const r = await generate(EMAIL);
  revoked = (
    await openpgp.revokeKey({
      key: await openpgp.readKey({ armoredKey: r.publicKey }),
      revocationCertificate: r.revocationCertificate,
      format: 'armored',
    })
  ).publicKey;
  expired = (await generate(EMAIL, { date: new Date(Date.now() - 3_600_000), keyExpirationTime: 60 })).publicKey;
  other = (await generate('bob@example.com')).publicKey;
}, 60_000);

const fingerprint = async (armored: string | null) =>
  armored ? (await openpgp.readKey({ armoredKey: armored })).getFingerprint() : null;

describe('keyForAddress: a usable key carrying the address', () => {
  it('takes the key for the address', async () => {
    expect(await fingerprint(await keyForAddress(good, 'Alice@Example.com'))).toBe(await fingerprint(good));
    expect(await keyForAddress(other, EMAIL)).toBeNull();
  });

  it('skips revoked and expired keys and falls back to the next', async () => {
    expect(await keyForAddress(revoked, EMAIL)).toBeNull();
    expect(await keyForAddress(expired, EMAIL)).toBeNull();
    // As a key server answers: several keys in one armored block.
    const keys = await Promise.all([revoked, expired, other, good].map((a) => openpgp.readKey({ armoredKey: a })));
    const bytes = keys.map((k) => k.write());
    const joined = new Uint8Array(bytes.reduce((n, b) => n + b.length, 0));
    bytes.reduce((at, b) => (joined.set(b, at), at + b.length), 0);
    const all = openpgp.armor(openpgp.enums.armor.publicKey, joined);
    expect(await fingerprint(await keyForAddress(all, EMAIL))).toBe(await fingerprint(good));
  });

  it('never returns a private key', async () => {
    expect(await keyForAddress(privateKey, EMAIL)).toBeNull();
  });
});

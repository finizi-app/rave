import { beforeEach, describe, expect, it, vi } from 'vitest';

const h = vi.hoisted(() => ({
  wkd: vi.fn(),
  keyserver: vi.fn(),
  keyForAddress: vi.fn(),
  // The user's own keys (/pgp/keys) and identities (/identities).
  ownKeys: [] as { id: string; identity_id: number | null; public_key: string }[],
  identities: [] as { id: number; email: string }[],
}));

const apiGet = vi.fn(async (path: string) => {
  if (path === '/pgp/keys') return { keys: h.ownKeys };
  if (path === '/identities') return { identities: h.identities };
  return h.keyserver(path);
});

vi.mock('../wkd', () => ({ lookupWkd: h.wkd }));
vi.mock('@/lib/api', () => ({ apiGet: (path: string) => apiGet(path) }));
vi.mock('../client', () => ({ keyForAddress: h.keyForAddress }));

import { lookupPublicKey } from '../lookup';

const SERVER_KEY = '-----BEGIN PGP PUBLIC KEY BLOCK-----\nserver\n-----END PGP PUBLIC KEY BLOCK-----';
const OWN_KEY = '-----BEGIN PGP PUBLIC KEY BLOCK-----\nown\n-----END PGP PUBLIC KEY BLOCK-----';

beforeEach(() => {
  vi.clearAllMocks();
  h.ownKeys = [];
  h.identities = [];
  h.keyForAddress.mockImplementation(async ({ armored }: { armored: string }) => `checked:${armored}`);
});

const keyserverAsked = () => apiGet.mock.calls.some(([p]) => p.startsWith('/pgp/keyserver'));

describe('lookupPublicKey: own keys, then WKD, then the key servers', () => {
  it("takes the user's own key for one of their addresses, asking no one", async () => {
    h.ownKeys = [{ id: 'k1', identity_id: null, public_key: OWN_KEY }];
    expect(await lookupPublicKey('alice@example.com')).toEqual({ key: `checked:${OWN_KEY}`, source: 'own' });
    expect(h.keyForAddress).toHaveBeenCalledWith({ armored: OWN_KEY, email: 'alice@example.com' });
    expect(h.wkd).not.toHaveBeenCalled();
    expect(keyserverAsked()).toBe(false);
  });

  it("takes the key assigned to the identity with the address, whatever its user IDs", async () => {
    h.ownKeys = [
      { id: 'k1', identity_id: null, public_key: 'OTHER' },
      { id: 'k2', identity_id: 7, public_key: OWN_KEY },
    ];
    h.identities = [{ id: 7, email: 'Support@Example.com' }];
    h.keyForAddress.mockResolvedValue(null);
    expect(await lookupPublicKey('support@example.com')).toEqual({ key: OWN_KEY, source: 'own' });
    expect(h.wkd).not.toHaveBeenCalled();
  });

  it("goes on to WKD when no own key carries the address", async () => {
    h.ownKeys = [{ id: 'k1', identity_id: null, public_key: OWN_KEY }];
    h.keyForAddress.mockImplementation(async ({ armored }: { armored: string }) => (armored === OWN_KEY ? null : `checked:${armored}`));
    h.wkd.mockResolvedValue('WKD-KEY');
    expect(await lookupPublicKey('bob@example.com')).toEqual({ key: 'WKD-KEY', source: 'wkd' });
  });

  it('takes the WKD key and does not ask the key servers', async () => {
    h.wkd.mockResolvedValue('WKD-KEY');
    expect(await lookupPublicKey('alice@example.com')).toEqual({ key: 'WKD-KEY', source: 'wkd' });
    expect(keyserverAsked()).toBe(false);
    expect(h.keyForAddress).not.toHaveBeenCalled();
  });

  it('asks the key servers when WKD has none, and names the server', async () => {
    h.wkd.mockResolvedValue(null);
    h.keyserver.mockResolvedValue({ found: true, public_key: SERVER_KEY, source: 'keys.openpgp.org' });
    expect(await lookupPublicKey('bob+tag@example.com')).toEqual({
      key: `checked:${SERVER_KEY}`,
      source: 'keys.openpgp.org',
    });
    expect(h.wkd.mock.invocationCallOrder[0]).toBeLessThan(h.keyserver.mock.invocationCallOrder[0]);
    expect(h.keyserver).toHaveBeenCalledWith('/pgp/keyserver?email=bob%2Btag%40example.com');
    expect(h.keyForAddress).toHaveBeenCalledWith({ armored: SERVER_KEY, email: 'bob+tag@example.com' });
  });

  it('asks the key servers when the WKD lookup fails', async () => {
    h.wkd.mockRejectedValue(new Error('Invalid email domain'));
    h.keyserver.mockResolvedValue({ found: true, public_key: SERVER_KEY, source: 'keys.mailvelope.com' });
    expect(await lookupPublicKey('bob@example.com')).toMatchObject({ source: 'keys.mailvelope.com' });
  });

  it("drops a key server's key that does not carry the address", async () => {
    h.wkd.mockResolvedValue(null);
    h.keyserver.mockResolvedValue({ found: true, public_key: SERVER_KEY, source: 'keys.openpgp.org' });
    h.keyForAddress.mockResolvedValue(null);
    expect(await lookupPublicKey('bob@example.com')).toBeNull();
    h.keyForAddress.mockRejectedValue(new Error('Misformed armored text'));
    expect(await lookupPublicKey('bob@example.com')).toBeNull();
  });

  it('is null when none has one, the key servers are off or fail', async () => {
    h.wkd.mockResolvedValue(null);
    h.keyserver.mockResolvedValue({ found: false, public_key: null, source: null });
    expect(await lookupPublicKey('nobody@example.com')).toBeNull();
    h.keyserver.mockRejectedValue(new Error('PGP is not enabled'));
    expect(await lookupPublicKey('nobody@example.com')).toBeNull();
    expect(h.keyForAddress).not.toHaveBeenCalled();
  });
});

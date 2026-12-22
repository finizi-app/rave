import { describe, expect, it } from 'vitest';
import { hasAddress } from '../keyAddress';

describe('hasAddress', () => {
  it('matches one of the user IDs, case ignored', () => {
    expect(hasAddress(['old@example.org', 'Bob@Example.com'], 'bob@example.com')).toBe(true);
    expect(hasAddress(['bob@example.com'], ' BOB@example.com ')).toBe(true);
  });

  it('does not match other or partial addresses', () => {
    expect(hasAddress(['bob@example.com.evil.test'], 'bob@example.com')).toBe(false);
    expect(hasAddress(['xbob@example.com'], 'bob@example.com')).toBe(false);
    expect(hasAddress([''], '')).toBe(false);
    expect(hasAddress([], 'bob@example.com')).toBe(false);
  });
});

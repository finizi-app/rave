/** Whether one of a key's user ID addresses is `email` (case ignored).
 *  A key from a key server is only used for an address it carries. */
export function hasAddress(userIdEmails: string[], email: string): boolean {
  const want = email.trim().toLowerCase();
  return want !== '' && userIdEmails.some((e) => e.trim().toLowerCase() === want);
}

# Single sign-on (SSO)

Rave can use an OpenID Connect (OIDC) identity provider for single sign-on.
Administrators configure providers under **Administration → Single sign-on**,
and each user links their existing Rave account to a provider from an
authenticated session under **Settings → Security → Sign-in**. Administrators
can also invite users by email from **Administration → Users**, with a
one-time link to an onboarding page that links their SSO account and signs
them in. Sign-in itself never creates a new Rave account: only an identity
that is already linked to an existing account can use it.

SSO sign-in and mailbox access work with the bundled Dovecot (the Docker stack,
the all-in-one image and the Debian/Proxmox LXC install). On a server whose
primary mailbox is an external IMAP server, users keep signing in with that
server's mailbox password; SSO is not offered on the sign-in page there.

## Prerequisites

Provider administration lives under Administration and needs the same setup as
the Users page: `USER_DIRECTORY_COMMAND` must be configured and the
administrator must be listed in `RAVE_ADMINS` (with two-step verification
according to `RAVE_ADMIN_REQUIRE_2FA`). A single administrator can also test
linking from Settings → Security → Sign-in.

## Supported providers

Any provider that supports OpenID Connect discovery works, including Google,
Microsoft Entra ID and self-hosted providers such as Keycloak or Authentik.

Rave reads the provider's configuration from
`<issuer>/.well-known/openid-configuration` and validates ID tokens through the
provider's JWKS. The authorization code flow uses PKCE (S256), a nonce and a
signed, expiring state value; the redirect URI must be registered exactly with
the provider.

Public provider issuers and endpoints must use HTTPS. A provider on a private
address or local host name (Keycloak, Authentik and similar on your own network)
must be listed in `OIDC_ALLOWED_PRIVATE_HOSTS`, in the same format as
`CALENDAR_ALLOWED_PRIVATE_HOSTS`: host names (optionally with a port) and
address ranges, separated by commas or spaces, for example
`keycloak.internal:8443, 192.168.1.0/24`. Listed hosts may also use plain HTTP.
Link-local and cloud metadata addresses stay refused even when listed; loopback
is allowed only through a listed loopback range or name. Without the setting,
only public hosts over HTTPS are accepted.

The redirect URI is not fetched by Rave, so it is not covered by
`OIDC_ALLOWED_PRIVATE_HOSTS`: it only needs to be an absolute `http` or `https`
URL with a host and path. A Rave reached at a LAN address or over plain HTTP can
therefore use its own callback URL without listing itself.

## Configure a provider

1. In your identity provider, create an application/client for Rave.
2. Add the callback URL Rave shows in the provider form:
   `https://<your host>/api/auth/oidc/<provider-id>/callback`.
3. In Rave, open **Administration → Single sign-on** and choose **Add
   provider**.
4. Enter:
   - **Provider ID**: lower-case letters, digits, `-` or `_` (for example
     `google` or `microsoft`). It is part of the callback URL and cannot be
     changed after the provider is created.
   - **Display name**: shown in Settings and on the sign-in page.
   - **Issuer URL**: the provider's OpenID Connect issuer, for example
     `https://accounts.google.com` or
     `https://login.microsoftonline.com/common/v2.0`.
   - **Client ID** and **Client secret**: from the provider application. The
     secret is optional for public clients and is stored encrypted on the
     server.
   - **Redirect URI**: the callback URL registered with the provider.
   - **Scopes**: space-separated, must include `openid`. Include `email` and
     `profile` for identity details; include `offline_access` if the provider
     needs it for refresh tokens (Google uses `access_type=offline` instead).
   - **Enabled**: whether the provider is offered for linking and sign-in.
   - **Trusted for administrator two-step verification**: off by default.
     Turn it on only when this provider always requires a second factor for
     administrators (passkeys, hardware keys or enforced MFA). Otherwise an
     administrator who signs in through this provider still needs a local
     factor and must step up with it for admin routes.
5. **Save**. Rave checks the issuer URL, client ID, redirect URI and that
   `openid` is requested. The provider list shows the configured providers and
   lets an administrator edit or delete them. Changing a provider's issuer or
   disabling it removes its account links/signs out its SSO sessions (disabling
   keeps the links for re-enabling); deleting a provider removes its links and
   signs out its SSO sessions. They also revoke the links' stored refresh
   tokens when the provider has a revocation endpoint. Existing links made
   before mailbox sign-in have no sealed refresh token until linked again.
   XOAUTH2/OAUTHBEARER is only offered by the bundled Dovecot while at least
   one provider is enabled.

### Google

Use issuer `https://accounts.google.com`. In Google Cloud Console add
`https://<your host>/api/auth/oidc/google/callback` as an authorized redirect
URI for the OAuth client, then configure the client ID and secret under
Administration → Single sign-on.

### Microsoft Entra ID

Use issuer `https://login.microsoftonline.com/common/v2.0` (or a specific
tenant instead of `common`) and add
`https://<your host>/api/auth/oidc/microsoft/callback` as a web redirect URI in
the app registration. Request the scopes you need for the provider
(`openid`, `email`, `profile`). Entra ID ID tokens do not carry
`email_verified`; linking does not require that claim, since the link is keyed
on the issuer and subject rather than the email address. Invitation onboarding
requires the provider's verified email to match the invited login, so a
provider that never sends a verified email cannot complete an invitation and
is not offered for invitations; existing users can still link from Settings →
Security → Sign-in.

### Other OpenID Connect providers

Configure the issuer URL, client ID/secret and redirect URI from the provider's
OIDC application settings. The issuer's discovery document must advertise
endpoints allowed by the endpoint policy above.

### LDAP or Active Directory

Rave does not talk to LDAP itself. To sign in with directory accounts, put an
OpenID Connect provider in front of the directory and configure that provider
in Rave:

- **Keycloak**: *User federation* → *Add LDAP provider* (or Active Directory),
  then a client of type OpenID Connect for Rave in the same realm.
- **Authentik**: *Directory* → *Federation & Social login* → *LDAP Source*, then
  an *OAuth2/OpenID Provider* and an *Application* for Rave.

The directory stays the place where people, passwords and their second factor
are managed; Rave sees only the provider. Each person still needs a mailbox in
Rave: add them under **Administration → Users** (the generated password does
not need to be handed out), and they link their directory account once from
**Settings → Security → Sign-in**. From then on they sign in with **Continue
with <provider>**. Disabling someone in the directory stops their next sign-in
and, within a few minutes, their mailbox access (the provider refuses to
refresh their token); disable or delete the Rave
user too to stop it at once. If the provider always asks administrators for a
second factor, it can be marked as trusted for administrator two-step (see
[Configure a provider](#configure-a-provider)).

## Link your account

A user links a provider from **Settings → Security → Sign-in** while already
signed in with their existing method. Rave asks for re-authentication and a
CSRF-protected request before starting the provider flow, then verifies the
returned ID token (issuer, audience, expiry, nonce, signature and subject)
before storing the link. The callback also checks that the signed-in session
belongs to the user named in the sealed state. Linking does not require an
email address or an `email_verified` claim; the provider's email is stored
when present for display, and when the provider sends none only the provider
name is shown. Linking asks the provider to select the account
(`prompt=select_account`), uses an HttpOnly `__Host-` flow cookie, requires
the signed-in session's user to match the sealed state, and tells the user
which provider account was connected.

- A provider identity (provider + issuer + subject) can be linked to only one
  Rave account, and a Rave account can have only one link per provider (even
  when a multi-tenant provider's token issuer varies).
- Linking never creates a new Rave account or changes the account's login.
- Only an account on the server's configured mail server can be linked: a
  session signed in to a custom mail server (`ALLOW_CUSTOM_MAIL_SERVERS`) is
  refused, and sign-in refuses a link that does not name the data directory
  its login resolves to.
- An administrator sees and removes a user's links under **Administration →
  Users** (the row's menu, **Single sign-on links**). Resetting a user's
  password or two-step verification there removes all their links too and
  signs out the sessions made through them (also with *keep sessions*); each
  is written to the administrators' log.
- **Disconnect** removes the link, signs out sessions created with that
  provider, and revokes the stored refresh token with the provider when it has
  a revocation endpoint.

## Invitations

Administrators can invite a new email address, or an existing user who has
never signed in, from **Administration → Users** by choosing **Invite user**
and picking the SSO provider for the invitation. For a new login, Rave adds
the account to the user directory and sends no usable temporary password (the
user signs in through SSO; an administrator can reset a password later if
needed). Accounts that have already signed in cannot be invited: an invitation
link alone must not take over an established account, so those users link SSO
from **Settings → Security** after confirming their current sign-in. This is
checked again when the invitation is resent, started and accepted: if the user
signs in (for example with a password) while the invitation is pending, the
link can no longer be used.

Rave sends an email with a one-time link to the onboarding page at
`/onboarding?token=…`. The invitation is pinned to the provider the
administrator chose: the onboarding page offers only that provider, and a
callback from another provider is refused (and the start link refuses a
mismatching `?provider=`). The callback accepts the invitation only when the
provider reports a **verified** email address that matches the invited login
(case-insensitively), the invited account is still active, the invitation is
still pending and for that provider, the account has still never signed in,
the account has no existing link for that
provider (an existing link is never replaced), and the provider identity is
not linked to another Rave account. Rave then saves the SSO link, marks the
invitation accepted and signs the user in. Only one concurrent acceptance can
win. Accepting writes `accept_invitation` to the administrators' log with the
provider and subject, and Rave notifies the user by email (through the
configured LMTP delivery when the bundled mail server is used).

The link is single-use and lasts 7 days. Only its SHA-256 hash is stored in the
database, so the raw token appears only in the invitation email, in the
administrator's create/resend response, and sealed in the OIDC state while a
provider flow started from it is in progress (so a failed callback can return
to the still-valid link). The onboarding page strips the token from the
address bar after reading it, the service worker never caches the onboarding
page, and the page and public invitation responses are served with `no-store`,
`no-referrer` and `noindex` headers. The public invitation status endpoint is
rate-limited and does not reveal the login for used, revoked, expired or
invalid tokens.

Pending invitations are listed under **Administration → Users**, and a user
with an invitation waiting to be accepted is marked **Invited** in the users
list. **Resend** rotates the token (the previous link stops working) and
extends the expiry by 7 days; **Revoke** invalidates the link immediately and,
when the invitation created the directory user and it was never accepted,
offers to remove that user account too. The account is removed only while it
has still never signed in and has no data; otherwise only the invitation is
revoked and the administrator is told the account was kept. Creating a new invitation for the same
login revokes the previous pending one, and disabling or deleting a user
revokes their pending invitations (from the web administration and the
command-line tools). When the invitation email cannot be sent (no SMTP
transport is available or sending fails), the invitation is still created and
the administrator is shown the link in the confirmation dialog to copy and
share securely; the same dialog always shows the link once.

Sending invitations needs `WEBAUTHN_RP_ORIGIN` set (so the link has an absolute
public address), `USER_DIRECTORY_COMMAND` for Administration, at least one
enabled SSO provider that sends a verified email, and the bundled-Dovecot SSO
mailbox path configured, since accepting an invitation signs the user in
through SSO. When these are missing, or when the only enabled providers cannot
confirm an email address (Microsoft Entra ID does not send `email_verified`),
the invitation actions are hidden and no invitation can be created; creating
one creates no directory user. If an invitation's provider is later disabled,
its onboarding page says so instead of offering another provider.

## SSO-only mode

An administrator can enable **Only allow SSO for authentication** under
Settings → Security → SSO administration. It needs a user directory, a public
URL (`WEBAUTHN_RP_ORIGIN`), the bundled-Dovecot SSO mailbox path, at least one
enabled SSO provider, and a session that signed in through SSO as an
administrator whose link has completed a successful SSO sign-in (linking
alone is not enough). Other administrators may stay unlinked; they cannot sign
in while SSO-only is on. While it is on:

- Only interactive sign-in is restricted. Unauthenticated visits go straight
  to the identity provider, or show only a provider choice when several are
  enabled (if the server takes more than about 3 seconds to say so, the
  normal sign-in page shows meanwhile and switches over when the answer
  arrives). Password, passkey, authenticator and MFA sign-in are refused
  (`SSO_REQUIRED`), and existing non-SSO sessions are signed out (including
  persisted sessions restored after a restart). Local sessions created before
  enabling stay revoked when the policy is later turned off.
- App passwords for WebDAV/CalDAV/CardDAV, MCP and agent tokens, and direct
  IMAP/SMTP access to Dovecot keep working: they are not web sign-ins and are
  not revoked by the policy.
- An explicit sign-out shows a signed-out page instead of signing straight
  back in, with a button to sign in again through the provider.
- The last enabled provider or active administrator SSO link that can sign in
  is protected: disabling or deleting it, changing its issuer, or unlinking it
  answers `SSO_ADMIN_LOCKOUT`. An administrator disabled in the user directory
  does not count as one who can sign in, and concurrent policy, provider and
  unlink changes are serialised.
- Administration → Users offers invitations instead of adding local users
  with passwords, and reset-password is hidden and refused server-side with
  `SSO_REQUIRED` while the policy is in effect (the add-user route still
  creates a local password but it cannot sign in). The policy lists users who
  have no link yet.
- With `ALLOW_CUSTOM_MAIL_SERVERS`, sessions signed in to an external account
  are not SSO sessions: enabling the policy signs them out and they cannot sign
  in again until the policy is disabled.

Administrator two-step verification and re-authentication follow the same
rules as [Sign in](#sign-in): an OIDC session satisfies the two-step
requirement only when its provider is marked trusted; otherwise the
administrator needs a local factor and steps up with it. A fresh provider
confirmation refreshes the recent-authentication window without replacing the
mailbox session.

For recovery when the identity provider is unavailable, start Rave with
`DISABLE_SSO_ONLY=true`: the stored setting is ignored, the normal login page
and local sign-in work again, and the stored setting is not changed. Enabling
the stored policy while this override is active does not sign local sessions
out, in memory or saved for restarts. Remove the variable and restart to
restore the stored policy. Rave logs a warning at start while the override is
active.

## Sign in

Every enabled provider appears on the sign-in page as **Continue with
<display name>**. Starting it redirects the browser to the provider; the
callback accepts the identity only when:

- the provider is enabled and the returned ID token passes the same checks as
  linking (issuer, audience, expiry, nonce, signature and subject);
- the provider subject is linked to an existing Rave account;
- the link's account is still active: not disabled or being deleted in Rave's
  database, and present and enabled in the user directory when one is
  configured;
- the server has the bundled-Dovecot mailbox path configured.

Sign-in never creates a Rave account or a link. Like a password sign-in, it
adds the account next to the other accounts already signed in in the browser
(the browser is noted when the flow starts, since the browser cookie is not
sent on the provider's cross-site redirect back). An SSO-linked user does not get
an additional Rave TOTP/passkey prompt. An administrator signed in through SSO
only satisfies Rave's administrator two-step requirement when the provider is
explicitly marked trusted by the administrator; otherwise the administrator
needs a local factor and steps up with it. An ordinary SSO sign-in does not
start the ten-minute recent-authentication window.

When the window is needed, Settings offers **Confirm with single sign-on** in a
popup: the provider flow asks for a new sign-in (`prompt=login` and
`max_age=0`), checks that the returned ID token is fresh, and then refreshes
the timer without replacing the mailbox session. The token is fresh when its
`auth_time` is from after the flow started; a provider that sends no
`auth_time` is accepted when the token was issued (`iat`) by this flow. How
each provider behaves:

- **Keycloak, Authentik** and most self-hosted providers honour
  `prompt=login`, ask for the password again and send `auth_time`.
- **Microsoft Entra ID** honours `prompt=login` but sends `auth_time` only as
  an optional claim; without it the token's `iat` is used.
- **Google** does not support `prompt=login`: Rave shows Google's account
  chooser instead (`prompt=select_account`) with `max_age=0` and asks for
  `auth_time` through the `claims` parameter. Whether Google asks for the
  password again depends on Google's own session; without `auth_time` the
  token's `iat` is used. Password changes and local TOTP/passkey
enrollment or removal are hidden for an OIDC session (and refused by the
backend), because those flows need the mailbox password: manage local sign-in
methods after signing in with the password, and manage SSO factors at the
identity provider.

The provider's refresh token is refreshed and rotated on sign-in when the
provider issues a new one; the encrypted link record on the server is updated
under the link's serialisation lock.

## Mailbox access (bundled Dovecot)

The primary mailbox on the bundled Dovecot uses IMAP, SMTP and ManageSieve
XOAUTH2. Rave does not forward the identity provider's access token to
Dovecot. For a new IMAP, SMTP or ManageSieve connection of an SSO session,
Rave:

1. checks that the sealed session marker is genuine, that the requesting
   mailbox login matches the link, that the connection targets the configured
   bundled mail server, and that the link and account are still active;
2. caches only a short timestamp (at most five minutes) for a recent provider
   refresh, not the access token itself, and refreshes with the encrypted
   refresh token and a cached discovery document when needed; the rotated
   refresh token is stored under the link's lock with a compare-and-swap update
   so concurrent sign-ins and connections do not overwrite each other;
3. mints a short-lived signed mailbox token (five minutes) bound to that live
   session's marker, so signing out ends its mailbox tokens immediately.

Dovecot's OAuth2 introspection sends that mailbox token to Rave's internal
listener (`POST /internal/sso/introspect`), which verifies the signature and
expiry, the live session, the link, the enabled provider and the active
account, then answers with the mailbox login. Only a definitive provider
refusal (`invalid_grant`, removed link) is treated as an authentication
failure; provider outages, timeouts, database errors and lost refresh races
are retryable connection errors. Dovecot's `auth_cache_size` remains 0, so a
disabled account or provider is rejected on the next connection or
introspection. A temporary provider outage therefore does not mark the mailbox
password as wrong or suspend background workers, MCP agents or queued sends.

The introspection listener is not on the public API router. In the Docker stack
it listens on Rave's port 3002 on the internal Docker network only (not
published); in the all-in-one image and the LXC install it listens on
`127.0.0.1:3002` only. Dovecot authenticates with a dedicated shared secret
generated on the `dovecot-auth` volume (`/etc/dovecot/auth/sso-introspect.key`),
not with a provider client secret. The listener accepts small form posts only
and rate-limits per verified mailbox user, not by the caller address (which is
always Dovecot).

- Unlinking a provider, disabling it, deleting it or changing its issuer signs
  out its SSO sessions and stops new mailbox connections at once. Every request
  re-checks that the session's link still exists and the provider is enabled.
  Disabling an account in Rave stops new connections and sessions immediately.
- An already-open IMAP connection (for example an IDLE connection) stays
  usable until it disconnects; the next connection has to pass the checks
  above, so disabling the account at the identity provider takes effect when
  the provider refresh fails.
- Provider access tokens never reach Dovecot. External IMAP clients (native
  mail apps) keep using their mailbox password or app password; they do not
  log in with SSO.
- ManageSieve uses the same XOAUTH2 mailbox token, so filters can be pushed
  and the server-side Sieve script can be read and edited in an SSO session.
  Updating filters replaces any previously pushed `rav-filters` script instead
  of leaving a stale script to filter mail a second time alongside Rave's own
  rules.
- On a server whose primary mailbox is an external IMAP server (not the
  bundled Dovecot), users keep that server's own mailbox credentials for
  sign-in; linking is not used to sign in there.

## Security notes

- Provider client secrets and refresh tokens are stored encrypted with
  AES-256-GCM using the server key `data_dir/oidc_signin.key`. The key never
  leaves the server's data directory. Separate AES-256-GCM keys for the client
  secret, OAuth state, refresh tokens and session marker are derived from it by
  purpose, so a ciphertext from one cannot be opened as another. An SSO
  session stores only an AEAD-sealed identity marker, bound to its mailbox
  login and live session; a user-chosen password that happens to start with the
  marker prefix is never treated as SSO. The mailbox-token signing key is
  `data_dir/oidc_mailbox.key`. Only a short refreshed-until timestamp is cached
  in memory per link; provider access tokens are never cached or sent to
  Dovecot.
- The OIDC state is sealed and expiring; the nonce and PKCE verifier are kept
  in an HttpOnly cookie path-scoped to the auth API under the configured base
  path (`/api/auth`, or e.g. `/webmail/api/auth` with `BASE_PATH=/webmail`).
- SSO invitations store only the token's SHA-256 hash; the raw token is shown
  once in the invitation email and the administrator's create/resend response,
  and is sealed in the OIDC state during a flow started from the link (so a
  failed callback can return to the onboarding page). The onboarding page
  strips it from the address bar and the service worker does not cache that
  page. Resending rotates the hash so the previous link and any in-flight
  provider flow started from it stop working. Invitations are limited to new
  or never-signed-in accounts, pinned to the chosen provider, and accepting
  re-checks the current token hash, revocation, acceptance, expiry, active
  account, provider match, that no link exists yet for that account and
  provider, that the provider identity is not linked elsewhere, and the
  provider's verified matching email before accepting in one transaction.
  Acceptance is logged with the provider and subject and the user is
  notified. The public status endpoint is rate-limited and does not reveal
  the login for unusable links.
- Only providers enabled by an administrator are offered to users.
- The internal introspection listener reads its shared secret file on every
  request and compares the Basic auth password in constant time. Its response
  carries only `active` and the mailbox `username` (never tokens or secrets).

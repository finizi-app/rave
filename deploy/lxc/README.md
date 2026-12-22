# Rave without Docker: Debian 13 and Proxmox LXC

The same setup as the [Docker stack](../stack/README.md) (Rave and a Dovecot mail store, with
previews of Word, Excel and PowerPoint files, and optionally chat and Caddy), installed from
Debian 13 packages and Rave's release tarball, with systemd services instead of containers. For a Proxmox VE host there is a
script that makes the container and runs the installer in it:
[docs/proxmox.md](../../docs/proxmox.md).

| File | |
|---|---|
| `install.sh` | Runs as root inside a fresh Debian 13 (trixie) container or VM and installs everything. Safe to run again. |
| `rave-admin` | Users, administrators, export, backup, update and rollback, chat, Office previews and removing an old Tika; installed as `/usr/local/sbin/rave-admin`. The counterpart of the stack's `rave-stack`. |
| `proxmox-rave.sh` | Runs on a Proxmox VE 8/9 host: creates the LXC container and runs `install.sh` in it. |
| `PORTING.md` | Notes for porting it to community-scripts.org's framework. |

## Install

On a Debian 13 machine, as root:

```bash
curl -fsSLO https://raw.githubusercontent.com/henrikekblad/rave/main/deploy/lxc/install.sh
RAVE_DOMAIN=mail.example.com bash install.sh
```

In a terminal it asks for what you did not set; without one it takes everything from the
environment (the list is at the top of `install.sh`):

| Variable | Default | |
|---|---|---|
| `RAVE_DOMAIN` | (asked) | The host name in the browser. Passkeys and the OAuth redirect addresses are made from it. |
| `RAVE_HTTPS` | `proxy` | `proxy`: your reverse proxy elsewhere forwards to port 3001. `caddy`: Debian's Caddy here, with a Let's Encrypt certificate (DNS pointing here, ports 80 and 443 open). `none`: plain http on the LAN, for a test only. |
| `RAVE_VERSION` | latest release | e.g. `0.6.0`. |
| `RAVE_OCR`, `RAVE_OCR_LANGS` | `0`, `swe+eng` | Rave (0.18 and later) reads scanned PDFs and photos itself ([built-in OCR](../../docs/search.md#built-in-ocr)), in English and its users' interface languages, with the language data in the release. `1` installs Debian's `tesseract-ocr-<code>` packages for Rave's 12 interface languages and those in `RAVE_OCR_LANGS`, and points Rave at them (`OCR_TESSDATA`); a `RAVE_OCR_LANGS` other than `swe+eng` also fixes Rave's `OCR_LANGS`. |
| `RAVE_IMAPS` | `0` | IMAPS on port 993 for Thunderbird, Apple Mail or a phone. `RAVE_IMAPS_CERT`/`RAVE_IMAPS_KEY` give the certificate; otherwise a self-signed one is made. |
| `RAVE_ADMIN_USER`, `RAVE_ADMIN_PASSWORD` | none | A first user who is an administrator. Without a password a random one is printed once. |
| `RAVE_ADMIN_REQUIRE_2FA` | `true` | Administrators need two-step verification before Administration opens. |
| `RAVE_OFFICE` | `1` | [Office previews](#office-previews): Word, Excel, PowerPoint, OpenDocument text and spreadsheet, and RTF attachments and files shown as PDF, by Rave's converter with ArtCraft's command-line tools (about 230 MB; Rave 0.19 and later). With an older `RAVE_VERSION` it is set up by the update to 0.19. Running `install.sh` again keeps what is there: an install made before 0.19 gets it with `rave-admin office install`. `0` stops it; `rave-admin office remove` also removes it. |
| `RAVE_CHAT` | none | `1` (WhatsApp and Signal) or a list of bridges (`whatsapp,signal,slack`): turns on [chat with the bridges](#chat) at the end, with `rave-admin chat enable`. Not remembered: later it is `rave-admin chat enable` / `disable`. |
| `RAVE_MAIL_SERVER` | `bundled` | `external`: no Dovecot here; Rave in front of the IMAP and SMTP server you run already, with `RAVE_IMAP_HOST` and friends. Chosen on the first run. See [Using an existing mail server](#using-an-existing-mail-server). |
| `RAVE_PORT`, `RAVE_TRUSTED_PROXIES` | `3001`, private ranges | Rave's port, and whose `X-Forwarded-For` it believes. Set it to your proxy's address (`10.0.0.5/32`): anything listed may claim any client address, so with all private ranges a LAN machine that reaches Rave directly can escape the per-source sign-in limits. |

The answers are kept in `/etc/rave/install.conf`; running `install.sh` again (with changed
variables, or none) applies them and keeps users, mail, data, the installed version and your own
settings.

`DRY_RUN=1 bash install.sh` changes nothing (and needs no root): it shows the settings it
would use (from the environment and, on a machine installed before, `install.conf`), the steps
it would take and skip, and the block of `/etc/rave/rave.env` it would write.

## Using an existing mail server

If you run a mail server already (mox, Stalwart, Dovecot with Postfix, a hosted one), Rave can
sit in front of it instead of bringing its own Dovecot. People then sign in to Rave with the
login and password they have on that server; their mail stays there.

```bash
RAVE_DOMAIN=webmail.example.com RAVE_MAIL_SERVER=external \
  RAVE_IMAP_HOST=mail.example.com bash install.sh
```

| Variable | Default | |
|---|---|---|
| `RAVE_MAIL_SERVER` | `bundled` | `external` for this mode. |
| `RAVE_IMAP_HOST` | (needed) | The IMAP server's host name, as on its certificate. |
| `RAVE_IMAP_TLS`, `RAVE_IMAP_PORT` | `tls`, `993` | `tls`: TLS from the first byte (IMAPS). `none`: plain text, port 143, only to a server on the same machine or a network you trust. Rave does not use STARTTLS on IMAP. |
| `RAVE_SMTP_HOST` | `RAVE_IMAP_HOST` | The submission server Rave sends through, with each person's own login. |
| `RAVE_SMTP_TLS`, `RAVE_SMTP_PORT` | `starttls`, `587` | `starttls` on port 587, `tls` (TLS from the first byte) on 465 or another port, or `none` (only together with `RAVE_IMAP_TLS=none`: Rave has one TLS setting, `TLS_ENABLED`, for both). |
| `RAVE_SIEVE_HOST`, `RAVE_SIEVE_PORT` | none, `4190` | ManageSieve, if the server has it: filters and the vacation responder then run on the server. Rave starts TLS there with STARTTLS (and refuses to send the password without it, except to the same machine). Without it, filters are kept in Rave and run while it watches the mailbox. |
| `RAVE_LMTP_HOST`, `RAVE_LMTP_PORT` | none, `24` | LMTP, for mail fetched from other accounts (delivered like incoming mail, through the server's Sieve). LMTP has no password: only a listener meant for Rave, on a network you trust. Without it, fetched mail is added over IMAP. |
| `RAVE_MAIL_CA_CERT` | none | A PEM file with the certificate (or CA) to trust for a self-signed or private certificate; copied to `/etc/rave/mail-ca.pem` (`TLS_CA_CERT_PATH`). |

`install.sh` then installs no Dovecot and leaves anything in `/etc/dovecot` alone (a Dovecot that
is your mail server can run on the same machine); it makes no `vmail` user, `/srv/vmail` or user
list, and writes `rave.env` with `IMAP_HOST`, `SMTP_HOST` and the rest pointing at your server
(`DRY_RUN=1` shows it). At the end it checks that IMAP and SMTP answer with a valid certificate
(and that ManageSieve and LMTP listen, when set); if they do not, it warns, and Rave is installed
all the same. The choice is kept: re-running `install.sh` and `rave-admin update` never add
Dovecot later, and `install.sh` refuses to switch an install between the two in either
direction (install afresh instead), also when `install.conf` is gone from a machine with the
bundled Dovecot. A mail server given by IP address has its certificate checked for that address.

What is not there, because it belongs to the bundled Dovecot (see
[What Rave uses from the mail server](../../docs/mail-server.md) for what your server can add):

- **Users and passwords** are your mail server's. `rave-admin adduser`, `passwd`, `deluser`,
  `list`, `exists`, `export`, `restore`, `purge` and `mailhomes` refuse and say so, as do
  `mail-proxy` and `mail-backup` (`MAIL_PROXY_*`). Changing the password from Rave's settings is
  not offered.
- **Administration in the web** (Administration → Users: add, reset, disable, export and delete
  users; single sign-on providers and invitations; [shared mailboxes](../../docs/shared-mailboxes.md))
  needs Rave's user directory, so it is off, and there is no first-run *Create the first
  administrator* page. `RAVE_ADMIN_USER` (and `rave-admin admin <login> on`) still names
  administrators in `RAVE_ADMINS`; nobody is made and no password is set, and they sign in with
  their login on the mail server. Being one only shows the server's notes for administrators
  (such as whether Google and Microsoft sign-in for connected accounts is set up).
- **IMAPS for mail apps** (`RAVE_IMAPS`): your server serves them.
- **Server-side search, quotas, spam training** are what your server offers; `SERVER_SEARCH` is
  left at `auto`.
- **Backups**: `rave-admin backup` copies Rave's data and settings only; back up the mail on
  the server.

Everything else (Office previews, OCR, chat, Files, calendars, connected accounts, `update` and
`rollback`) is the same as with the bundled Dovecot. `rave-admin reset-mail <login>` works for
any login Rave has data for, e.g. after the mailbox moved to another server.

## What it sets up

| Piece | From | Listens on | Runs as |
|---|---|---|---|
| Rave | release tarball, `/opt/rave/<version>`, `/opt/rave/current` | `0.0.0.0:3001` (`127.0.0.1` with Caddy) | `rave` |
| Dovecot 2.4 | Debian (`dovecot-core`, `-imapd`, `-lmtpd`, `-sieve`, `-managesieved`) | IMAP 143, LMTP 24, ManageSieve 4190, doveadm API 8080, Rave's SSO introspection 3002, all on localhost; IMAPS 993 if asked | mail as `vmail` |
| Office converter | `rave-office-convert` from the release tarball (`/opt/rave/current/bin`), ArtCraft's `wordcraft-cli`, `deckcraft-cli` and `gridcraft-cli` (SHA-256 pinned) in `/opt/rave-office`, Debian's fonts | `127.0.0.1:3000` (a socket that hands each connection into the converter's own network namespace) | `rave-office` |
| Caddy (optional) | Debian | 80, 443 | `caddy` |
| Continuwuity 26.11.1 (chat, optional) | static release binary, SHA-256 pinned, `/opt/rave-chat` | `127.0.0.1:8008` | `continuwuity` |
| mautrix bridges (chat, optional) | release binaries, SHA-256 pinned, `/opt/rave-chat` | `127.0.0.1:<the bridge's port>` | `mautrix-<bridge>` |

Files:

| Path | Holds |
|---|---|
| `/etc/rave/rave.env` | Rave's settings (mode 0600). The block at the top belongs to `install.sh` (the wiring, as `docker-compose.yml` in the stack); your settings go below it and are kept. `systemctl restart rave` after a change. |
| `/etc/rave/install.conf` | The installer's answers. |
| `/srv/vmail/<domain>/<user>/` | Each user's home: `Maildir/` (Maildir++) and Sieve scripts, owned by `vmail`. |
| `/etc/dovecot/auth/passwd` | The users (ARGON2ID hashes), owned by `rave`, mode 0600; Dovecot's auth process reads them as root. |
| `/etc/dovecot/auth/sso-introspect.key` | Dovecot's shared secret for Rave's loopback SSO mailbox introspection listener (port 3002), owned by `rave`, mode 0600 (with `doveadm-api.key` beside it). |
| `/var/lib/rave` | Rave's data: per-user databases and search indexes, sessions, and the server keys that encrypt stored account logins; each user's Files too, unless `FILES_DIR` is set (`rave-admin files-dir`). |
| `/etc/dovecot/dovecot.conf` | Written by `install.sh` (Debian's original is `dovecot.conf.debian`). |
| `/opt/rave-office` | ArtCraft's command-line tools for the Office previews (`dl/`, linked from `bin/`). |
| `/var/backups/rave/pre-update-*` | Copies of Rave's databases made before each update (the last three). |

The systemd units (`rave`, `rave-office`) are sandboxed: `ProtectSystem=strict`, `NoNewPrivileges`,
`PrivateTmp`, an empty capability set, a system-call filter and memory limits (Rave 1.5 GB, the
converter 1 GB). Rave may write only `/var/lib/rave` and `/etc/dovecot/auth`, and
reads the mail read-only (for Administration → Export) through the `vmail` group. Dovecot
creates a new home with mode 0700, so `rave-admin` and the `rave-mailhomes.path` unit
create each user's home and Maildir beforehand with mode 2750; Dovecot then writes every file
group-readable. If a container cannot set up mount namespaces (an unprivileged LXC without
*nesting*), the installer notices (status 226/NAMESPACE), relaxes the file-system sandbox for
that unit with a drop-in and says so.

## Managing it

| Command | |
|---|---|
| `rave-admin adduser [--admin] anna@example.com` | Adds a user (asks for a password, 10+ characters) and prepares their home. With an [existing mail server](#using-an-existing-mail-server) this and the other user commands refuse: the users are that server's. |
| `rave-admin passwd anna@example.com` | Sets a new password. |
| `rave-admin list` | Users with the size of their mail and Rave data, and those deleted in the web. |
| `rave-admin admin anna@example.com on` | Makes a user an administrator (`off` undoes it) and restarts Rave. |
| `rave-admin deluser anna@example.com` | Offers an export, asks for the login to be typed, removes login, home and Rave data. |
| `rave-admin export anna@example.com [file]` | Her home and Rave data as `.tar.gz` (Rave is frozen for the moment its database is copied). |
| `rave-admin restore` / `purge` | Undo, or finish now, a deletion made in the web. |
| `rave-admin backup /backups` | Stops Rave, copies users, mail, Rave data and settings, starts it again. |
| `rave-admin files-dir /mnt/files` | Puts the contents of [Files](../../docs/files.md#where-the-files-are-kept) on another disk or share (`FILES_DIR` in `rave.env`, a unit drop-in that lets Rave write there and starts it only once the share is mounted, `RequiresMountsFor=`), and moves the files kept so far with Rave stopped. With the files already in another `FILES_DIR` it refuses and says how to copy them first; run again once the copy is there. Without a path it shows the setting. |
| `rave-admin update [version]` | Installs a release (default: the latest), with its `rave-admin` and configuration changes. |
| `rave-admin update --file <package>` | Installs a package built elsewhere (`scripts/package-release.sh`) the same way. |
| `rave-admin migrate` | Applies configuration changes now (`update` does it by itself). |
| `rave-admin rollback` | Back to the version before the last update. |
| `rave-admin status` | Services, versions, health, users, disk use. |
| `rave-admin mailhomes --fix` | Makes existing homes group-readable (after copying mail in by hand). |
| `rave-admin reset-mail <login>` | Rave forgets its copy of the login's mail and the search index (after its mailbox changed, e.g. with `MAIL_PROXY_*`); read again at the next sign-in. |
| `rave-admin office status` / `install` / `remove` | The [Office previews](#office-previews). |
| `rave-admin chat enable [bridges]` / `disable [--purge]` / `status` | Chat with the internal homeserver and bridges ([below](#chat)). |
| `rave-admin mail-proxy` | Applies `MAIL_PROXY_*` from `rave.env`: one login whose mailbox stays on another IMAP server ([configuration.md](../../docs/configuration.md#keeping-one-logins-mail-on-another-server-mail_proxy_)). |

## Chat

Chat with WhatsApp, Signal, Slack and the other networks needs the internal Matrix homeserver
and the bridges, as the Docker stack's `chat` profile runs them. What users get, how they sign in
to each network and the known limits: [docs/chat.md](../../docs/chat.md).

```bash
rave-admin chat enable                          # WhatsApp and Signal
rave-admin chat enable whatsapp,signal,slack    # the bridges you want
```

The bridges: `whatsapp`, `signal`, `telegram`, `gmessages` (Google Messages), `slack`, `facebook`
(Messenger), `instagram`, `linkedin`, `bluesky` and `twitter` (X). Telegram needs
`TELEGRAM_API_ID` and `TELEGRAM_API_HASH` from [my.telegram.org/apps](https://my.telegram.org/apps)
in `rave.env` first.

`chat enable` downloads [Continuwuity](https://continuwuity.org) (its static build) and each
chosen [mautrix](https://docs.mau.fi/bridges/) bridge from their releases (the same versions as
the stack's images, each checked against a SHA-256 pinned in `rave-admin`), plus
[yq](https://github.com/mikefarah/yq), which the bridges' start script uses, and installs Debian's
`ffmpeg` (voice messages and GIFs, as in the bridges' images). It writes a systemd unit for the
homeserver (`rave-chat-matrix`) and one template for the bridges (`rave-chat-bridge@<bridge>`),
each running as a user of its own with the same sandbox as Rave's unit. Everything listens on
`127.0.0.1` only. Unlike the Office converter, they share the machine's network: the
homeserver and the bridges talk to each other over `127.0.0.1`, and the bridges need the
internet to reach their networks. The homeserver is not federated and trusts no other server,
so it makes no connections of its own beyond the bridges; its unit's `IPAddressDeny=` would
also keep it on localhost, but an unprivileged Proxmox container cannot load the BPF programs
behind that and systemd then ignores it. Nothing limits where the bridges connect.
Before each start of the homeserver, `rave-admin chat prepare` runs the stack's own
`chat/init.sh` with this machine's paths: the homeserver's configuration (server name
`chat.internal`, not federated), the bridges' appservice registrations with the double-puppeting
one, the `@_rave_admin` account and all tokens, made once and kept. Each bridge starts through the
stack's `chat/bridge-start.sh`, which applies the same settings to its `config.yaml`. Then the
command adds a block at the end of `rave.env` (`MATRIX_MODE=internal`, the homeserver's address,
`CHAT_BRIDGES`) and restarts Rave. Each user then turns chat on under Settings → Chat.

Run it again with another list to add or take out a bridge (one taken out stops and keeps its
data and sign-ins), or without one to apply changed settings: `CHAT_BACKFILL_MESSAGES`,
`CHAT_BACKFILL_<BRIDGE>`, `CHAT_BRIDGE_ADMINS`, `CHAT_CONTACT_NAMES` and `TELEGRAM_API_*` go with
your settings in `rave.env`, and the bridges get only those lines. `rave-admin chat disable` stops
and disables the services and removes the block (users can still connect their own Matrix account
with `MATRIX_EXTERNAL=on`); the data stays, so `chat enable` brings everything back. `chat disable
--purge` removes it too: the homeserver's database, the bridges' data (every network sign-in), the
binaries and the users.

| Path | Holds |
|---|---|
| `/var/lib/rave-chat/config` | The homeserver's configuration, the registrations and, in `secrets/` (root only), every token and the admin account's password. As the stack's `chat-config` volume. |
| `/var/lib/rave-chat/secrets` | What Rave reads (`registration_token`, `bridges.json`), group `rave`. |
| `/var/lib/continuwuity` | The homeserver's database. |
| `/var/lib/mautrix-<bridge>` | Each bridge's `config.yaml` (its own settings may be changed there; the wiring is set again at each start) and database with the network sign-ins. |
| `/opt/rave-chat`, `/usr/local/lib/rave/chat` | The binaries, and the stack's two scripts of the installed release. |

Idle memory: about 60–80 MB for the homeserver and 15–30 MB per bridge (measured with two and three
bridges); give the container 512 MB more than without chat (`proxmox-rave.sh` does with
`RAVE_CHAT`). The downloads take about 140 MB on disk with three bridges, `ffmpeg` with its
libraries a few hundred MB.

`rave-admin update` keeps chat current: the new release's `rave-admin` brings that release's
versions and scripts, installs the ones that changed (old binaries are removed) and restarts the
homeserver and bridges if anything did. `rave-admin rollback` leaves chat as it is (bridges only
migrate their databases forward). `rave-admin backup` copies chat too ([Backups](#backups)).

Passwords go through Rave's own user directory helper (`rav-email-server user-directory
passwd-file`, run as `rave`): the same ARGON2ID parameters as `doveadm pw`, and the same lock
as password changes and Administration in the web, so all of them can be used at any time.

## Office previews

Word (doc, docx), Excel (xlsx, xlsm, xltx, xltm), PowerPoint (ppt, pptx), OpenDocument text and
spreadsheets (odt, ods) and RTF attachments and files are shown as a PDF in Rave, as with the
stack's `compose.convert.yml`: Rave's converter,
`rave-office-convert` (from `deploy/office/convert`, in the release tarball from 0.19 on), runs
ArtCraft's command-line tools on each file. New installs have it
(`RAVE_OFFICE=1`); it costs about 230 MB on disk, a few MB of memory idle and up to 1 GB while
it converts.

```bash
rave-admin office status     # installed?, running?, the tools' versions, what Rave uses (OFFICE_CLI_URL)
rave-admin office remove     # stop it, remove its units, the tools and the user
rave-admin office install    # set it up again (the same as RAVE_OFFICE=1)
```

`install` installs Debian's fonts the tools' PDFs need (Liberation, Carlito, Caladea, DejaVu),
downloads `wordcraft-cli` and `deckcraft-cli` from ArtCraft's GitHub releases and
`gridcraft-cli` from a release of Rave's GridCraft fork (the same builds as the `rave-office`
image; each tarball is checked against a SHA-256 pinned in `rave-admin`, for ArtCraft's taken
from the release's signed `SHA256SUMS.txt`) into `/opt/rave-office`,
writes the units below, sets `RAVE_OFFICE=1` in `install.conf` and
`OFFICE_CLI_URL=http://127.0.0.1:3000` in the managed block of `rave.env`, and restarts Rave.
`remove` asks first (`--yes` skips that), puts the comment back in place of `OFFICE_CLI_URL`
(one of your own for this converter is commented out, one for a converter elsewhere is kept),
sets `RAVE_OFFICE=0`, and leaves the fonts. Without it, those files are offered as downloads.

The converter reads untrusted files, so it runs as its own user, `rave-office`, with the
stack's limits (1 GB of memory, one CPU, 128 processes, a 512 MB `/tmp` of its own, two
conversions at a time, 60 seconds each) and a sandbox like Rave's (`systemd-analyze security
rave-office` rates it 0.7, "safe"). It has no network: it runs in a network namespace of its
own with only a loopback (`PrivateNetwork=yes`), so nothing outside reaches it and it reaches
nothing. Rave connects to `rave-office-proxy.socket` on `127.0.0.1:3000`, which starts
`systemd-socket-proxyd` inside the converter's namespace to pass each connection on.
(`IPAddressDeny=` alone would not do here: an unprivileged Proxmox container usually cannot load
the BPF programs behind it, and systemd then ignores it.)
Where a container may not create network namespaces, systemd starts such a unit anyway, with
the container's network ("proceeding without"). So the converter's unit fails a start in which its network
namespace is the container's (its main process checks that it sees only a loopback before it starts, at boot too, and exits 79, which `RestartPreventExitStatus=` keeps from looping), and after each start (`office install`, the
update) `rave-admin` compares the service's network namespace with the container's
(`/proc/<pid>/ns/net` against PID 1's): if they are the same, it stops and disables the service
and says how to allow namespaces. `rave-admin status` shows which one each service runs in.

| Unit | |
|---|---|
| `rave-office.service` | The converter, `/opt/rave/current/bin/rave-office-convert`. |
| `rave-office-proxy.socket` | `127.0.0.1:3000`, Rave's `OFFICE_CLI_URL`. |
| `rave-office-proxy.service` | `systemd-socket-proxyd` in the converter's namespace; started by the socket, stops after 5 idle minutes. |

The converter is part of the release, so `rave-admin update` and `rollback` restart it with
Rave (a rollback to a release before 0.19 stops it; the next update starts it again). The tools
are pinned in `rave-admin`, which each update replaces with the release's: when the pins
change, the new tools are downloaded and the old ones removed.

A spreadsheet previews as Excel prints it, every visible sheet in order. `gridcraft-cli` is
GridCraft's `main` with a fix for blank formatted cells (hundreds of empty pages otherwise) that
no GridCraft release has yet, built by Rave's fork
([henrikekblad/gridcraft](https://github.com/henrikekblad/gridcraft/releases/tag/rave-0.20.0-printrange1);
W10 in [deploy/office/README.md](../office/README.md)); it goes back to ArtCraft's signed
release once one has the fix. An OpenDocument spreadsheet (ods) previews as a plain grid of its
data (GridCraft reads its values, not its formatting). Old Excel files (xls) and OpenDocument
presentations (odp) are not converted by the tools and download
([older formats](#optional-older-formats)).

## Optional: older formats

**Gotenberg** (LibreOffice) is still the only way to preview old Excel files (xls) and
OpenDocument presentations (odp), and ods with its formatting. It is only published as a Docker
image: run it elsewhere, on a network of its own as the stack's `compose.office.yml` does, and set
`OFFICE_CONVERTER_URL=http://<host>:3000` in `rave.env`. Rave asks its own converter first.

<a id="tika-optional"></a>

## Tika (no longer used)

Rave reads the text of every attachment type itself: PDF, Office (docx, xlsx, xlsb, pptx and the
old doc, xls, ppt, including Word 6/95 and Excel 5/95), OpenDocument, RTF and text, and scanned
pages and photos with its built-in OCR ([docs/search.md](../../docs/search.md)). Apache Tika,
optional up to 0.21, is no longer used: Rave 0.22 ignores `TIKA_URL` and logs once that Tika is
no longer used. Word 2.0, Excel 2–4 and East Asian Word 6/95 files are not searchable; they still
download. New installs have no Tika (`RAVE_TIKA` and `rave-admin tika install` are gone).

A Tika set up before is left as it is: `rave-admin update` and `install.sh` run again do not stop
or remove it (a re-run keeps its lines in `rave.env`, which Rave ignores), and the first update
to each release from 0.22 on says once that you can remove it. To free its memory (Java and
about 0.5–1 GB):

```bash
rave-admin tika status     # installed?, running?, its memory
rave-admin tika remove     # stop it, remove its units, files and user, and Java if nothing else needs it
```

`remove` asks first (`--yes` skips that). It takes Tika's lines out of the managed block of
`rave.env` and comments out a `TIKA_URL` for this machine's Tika among your own settings. Java
goes only if apt's autoremove would take it with no package depending on it; what else
autoremove would take is left alone. Then Rave restarts (`--no-restart` leaves it).

## Updating

```bash
rave-admin update          # the latest release
rave-admin update 0.6.1    # a given one
```

First it replaces itself with the `rave-admin` of that release (fetched over HTTPS from the
release's tag on GitHub; there is no checksum for it: it is only checked to be the script and to
parse, and a failed download keeps the one installed), so the update brings its own steps. It
downloads `rave_<version>_linux_<arch>.tar.gz` and `SHA256SUMS` from the GitHub release,
refuses the tarball unless its SHA-256 matches, unpacks it into `/opt/rave/<version>` and
checks that the server runs on this system. Then it stops Rave, copies its SQLite databases
with SQLite's backup API to `/var/backups/rave/pre-update-<time>-<old>-to-<new>/`, points
`/opt/rave/current` at the new version (`/opt/rave/previous` at the old one) and starts it. If
the new version does not answer `/api/health` within 90 seconds, the databases and the old
version are put back and started. The version before the previous one is removed, and of the
database copies the last three are kept.

### A package built elsewhere

```bash
rave-admin update --file /root/rave_0.9.0-mine_linux_amd64.tar.gz
```

For a build of your own (`scripts/package-release.sh --version 0.9.0-mine ...`): the version is
the package's (its files are in `rave-<version>/`), and the rest is as above: it must run here,
the databases are copied first, a version that does not answer is rolled back, `rave-admin
rollback` goes back, and older versions and copies are removed. There is no `SHA256SUMS` to
check it against (its SHA-256 is printed), and it brings no `rave-admin` of its own: copy the
matching `deploy/lxc/rave-admin` to `/usr/local/sbin/rave-admin` first when it changed. A package
for another architecture, with files outside `rave-<version>/`, or older than the running version
(without `--yes`) is refused. Name each build differently: the version that runs is not installed
again.

Before that, it replaces itself with the `rave-admin` of the release being installed (from
`deploy/lxc/` at the release's tag on GitHub, or `RAVE_SOURCE`; it must start with the script's
first line, name this repository and parse with `bash -n`, else the running one carries on) and
runs that one, so an update brings its own steps.

After a successful update it applies the **configuration changes** newer releases need around
Rave, which `install.sh` would otherwise only write on a fresh install or a re-run. Each change
checks for what it adds and is skipped when that is there, adds only that (the rest of a
configuration you edited stays as it is), validates the result (`doveconf -n`, `sievec`) and puts
the old file back if it is refused, reloads the service it changed, and says what it did. Done
changes are recorded in `/etc/rave/config-migrations` and not made again, so something you
removed on purpose stays removed (delete its line to apply it again). `rave-admin migrate` runs
them by hand; a failed one is tried again by the next `migrate` or `update`. So far:

| Change | What it does |
|---|---|
| `dovecot-rave-flags` | Adds the `rave_flags` `sieve_before` block to `/etc/dovecot/dovecot.conf` (after the user's `sieve_script`; the file before is kept as `dovecot.conf.before-rave-flags-<time>`), writes and compiles `/etc/dovecot/sieve/rave-flags.sieve`, reloads Dovecot: fetched mail keeps its read, starred and answered state over LMTP. A `dovecot.conf` that `install.sh` did not write is not changed; the block to add is printed instead. |
| `rave-service-proxy-password` | A `rave.service` written before `MAIL_PROXY_*`: adds `/etc/systemd/system/rave.service.d/mail-proxy-password.conf` with `UnsetEnvironment=MAIL_PROXY_PASSWORD` (Dovecot's password for `rave-admin mail-proxy`, not Rave's), reloads systemd and restarts Rave if it runs. A `rave.service` that has the line already is left alone. |
| `dovecot-sso` | Adds the SSO mailbox introspection secret (`/etc/dovecot/auth/sso-introspect.key`), the OAuth2 block to `/etc/dovecot/rave-secrets.conf` (Rave's loopback listener on port 3002), and `SSO_INTROSPECT_BIND`/`SSO_INTROSPECT_SECRET_FILE` to `/etc/rave/rave.env`; validates with `doveconf -n`, reloads Dovecot and restarts Rave if it runs. An install from before SSO sign-in gets it with `rave-admin migrate` or the next update. |
| `dovecot-sso-mechanisms` | Switches Dovecot's XOAUTH2/OAUTHBEARER mechanisms to follow Rave's `sso-enabled` marker (only offered while an OIDC provider is enabled) through a systemd path unit and reload script; converts old `rave-secrets.conf` installs. |

A `rave-admin` older than this cannot replace itself. Fetch the new one once, then update:

```bash
curl -fsSL -o /usr/local/sbin/rave-admin https://raw.githubusercontent.com/henrikekblad/rave/main/deploy/lxc/rave-admin
rave-admin update
```

`rave-admin rollback` goes back to the previous version and restores the databases copied
before that update (Rave's migrations only go forward; settings changed since the update are
lost, mail is not: it is in Dovecot). An older version is never installed by `update` unless
you add `--yes`.

Debian's packages (Dovecot, Caddy, ffmpeg, the fonts) update with `apt upgrade` as usual.
The Office converter comes with each release and its tools follow the release's pins
([Office previews](#office-previews)); an install made before 0.19 is told once, after the
update, how to turn the previews on (`rave-admin office install`). With a Tika from before
0.22 installed, the first `rave-admin update` to each release from 0.22 on says once that it is
no longer used and how to remove it ([Tika](#tika-optional)). With chat
on, the homeserver and bridges are pinned in `rave-admin` and updated with Rave
([Chat](#chat)).

## Backups

`rave-admin backup /backups` writes `rave-backup-<time>/` with `dovecot-auth.tar.gz`,
`mail.tar.gz` (both not with an [existing mail server](#using-an-existing-mail-server)), `rave-data.tar.gz` and `etc-rave.tar.gz`, with `FILES_DIR` set `files.tar.gz`, and with chat `chat.tar.gz` (the
homeserver's database, each bridge's data and the chat configuration with its tokens; the chat
services are stopped while it copies). Keep it as private as the mail: the Rave data holds the
keys that decrypt every user's stored account logins, and the chat copy the bridges' network
sessions. On Proxmox, a
`vzdump` snapshot of the container (Datacenter → Backup) covers everything too.

Restoring into a fresh install (same domain):

```bash
systemctl stop rave
tar -C /etc/dovecot/auth -xzf dovecot-auth.tar.gz && chown -R rave:rave /etc/dovecot/auth
tar -C /srv/vmail -xzf mail.tar.gz && chown -R vmail:vmail /srv/vmail
tar -C /var/lib/rave -xzf rave-data.tar.gz && chown -R rave:rave /var/lib/rave
systemctl restart dovecot && systemctl start rave
```

With chat: `rave-admin chat enable <the same bridges>` on the new install first (it makes the
users and services), then:

```bash
rave-admin chat disable
tar -C / -xzf chat.tar.gz
chown -R continuwuity:continuwuity /var/lib/continuwuity
for d in /var/lib/mautrix-*; do chown -R "${d##*/}:${d##*/}" "$d"; done
rave-admin chat enable
```

## How it differs from the Docker stack

- **Office previews as a service.** Word, Excel, PowerPoint, OpenDocument text and
  spreadsheet, and RTF previews come from the same converter and ArtCraft tools as the stack's
  `compose.convert.yml`, as a systemd service ([above](#office-previews)).
- **Fixed mail layout.** `/srv/vmail/<domain>/<user>/Maildir` in Maildir++ with mail owned by
  `vmail`. The stack's `MAIL_DATA`, `MAIL_LAYOUT`, `MAIL_UTF8` and friends for an existing Maildir
  are not offered; use the stack for that, or edit `dovecot.conf` by hand (and keep the edit
  over re-runs).
- **Separation by users, not networks.** Dovecot, the Office converter and the chat
  listen on localhost only instead of on an internal Docker network, so other processes on the
  machine can reach them: give Rave a machine (or container) of its own. The converter
  runs in a network namespace of its own with only a loopback (`PrivateNetwork=yes`, reached
  through a socket on `127.0.0.1`), like the stack's network without a way out; the chat's
  homeserver cannot be held in that way ([Chat](#chat)).
- **Same data.** The passwd-file, Maildir layout and Rave data are the same as the stack's, so
  `rave-stack export` / `rave-admin export` archives move between the two.
- **Chat from release binaries.** The internal homeserver and the bridges are the same
  versions as the stack's images, run as systemd services (`rave-admin chat enable`,
  [above](#chat)) instead of the `chat` profile; the configuration comes from the same
  scripts. Users' own Matrix accounts need only `MATRIX_EXTERNAL=on` in `rave.env` (new installs
  have it; add it to an older one and `systemctl restart rave`).

## Testing

Tested on a `debian:trixie` container with systemd as PID 1 and a release tarball made with
`scripts/package-release.sh`: install with each HTTPS mode, OCR and IMAPS; sign-in over the API;
a filter saved over ManageSieve; mail delivered over LMTP, filed by Sieve and listed by Rave;
OCR (Swedish) extraction; web password change; a user added in the web getting
a group-readable home; export in the web and with `rave-admin`; backup; `deluser`; update,
a refused tarball with a wrong checksum, rollback with the databases restored; and re-running
`install.sh`. With an existing mail server (`RAVE_MAIL_SERVER=external`), tested in an
unprivileged Proxmox container with nesting against Debian's Dovecot (IMAPS, ManageSieve) and
Postfix (submission with STARTTLS) configured by hand as an independent server with a private CA:
the install leaving `/etc/dovecot` as it was, the reachability check (and its warning on a wrong
port), sign-in, reading and sending through the API, filters read from ManageSieve, the refusing
`rave-admin` commands, `status`, `backup`, `migrate`, `update`, `reset-mail`, and `install.sh`
run again (no Dovecot added) and refusing a switch to the bundled one. `./test.sh` (offline, no root) checks the configuration changes against a scratch
directory: added once, nothing else in an edited `dovecot.conf` changed, the old file back when
Dovecot refuses it, and `update` replacing `rave-admin` with the release's and running it; and
that `install.sh` and `rave-admin` write the same block and script; and `rave-admin tika
remove` against a scratch directory with stand-ins for apt (only Java's packages go, and only
when nothing needs them; the managed block and your own settings), and the once-per-version note
after an update (which leaves Tika as it is). The chat part was tested in an unprivileged Proxmox container with nesting, amd64: a fresh
install, then `chat enable` with WhatsApp, Signal and Slack (each bridge's bot answers in a
management room; Settings → Chat turns chat on and lists the bridges; WhatsApp's sign-in shows its
QR code, Slack's its token form), restarts and a reboot, `backup`, an `update --file` that brought
a newer bridge, `rollback`, a bridge taken out, `disable`, `enable` again with the same account,
`disable --purge`, and `install.sh` with `RAVE_CHAT=1` and run again. The Office previews were tested in an unprivileged Proxmox container with nesting, amd64: an
install with a release without the converter, then `update --file` to one with it (set up by
itself with `RAVE_OFFICE=1`), a fresh install with it, docx, pptx, odt and RTF previews through
Rave's API, the port not reachable from outside and the converter's namespace with only a
loopback, `systemd-analyze security`, `office remove` and `install`, `rollback` to a release
without the converter and `update` forward again, and `install.sh` run again. `./test.sh`
checks the tools' pins against the `rave-office` image's, `office install|remove` against a
scratch directory, and the update (the hint once, the set-up with `RAVE_OFFICE=1`, the restart,
and the stop on a release without the converter). `./test.sh` also checks the
pinned versions against the stack's images and runs the stack's chat scripts as `chat prepare`
does (and as the stack does, unchanged). `proxmox-rave.sh` has a dry run: `DRY_RUN=1 bash proxmox-rave.sh` prints the
`pveam`/`pct` commands without a Proxmox host.

# Rave on Proxmox VE (LXC, no Docker)

One command on a Proxmox VE 8 or 9 host makes a Debian 13 container with Rave, a Dovecot mail
store, Office previews and, if you want them, chat and Caddy: the same pieces as the
[Docker stack](../deploy/stack/README.md), installed from Debian packages and Rave's release
tarball, without Docker.

On the Proxmox host, as root (the shell under *Datacenter → your node → Shell*):

```bash
bash -c "$(curl -fsSL https://raw.githubusercontent.com/henrikekblad/rave/main/deploy/lxc/proxmox-rave.sh)"
```

It asks:

- **Default or advanced settings.** Default: the next free container ID, host name `rave`,
  2 cores, 2 GB RAM (3 GB with OCR), 16 GB disk on the first container storage, DHCP on
  `vmbr0`. Advanced lets you change each of them, a static address and gateway, a VLAN tag, and
  a root password.
- **HTTPS.** `proxy` (your reverse proxy, e.g. Nginx Proxy Manager, Traefik or Caddy elsewhere,
  forwards to the container's port 3001), `caddy` (HTTPS in the container with a Let's Encrypt
  certificate: the domain's DNS must point at it and ports 80/443 must reach it) or `none` (plain
  http on your LAN, for a test).
- **The host name** people open Rave on (`mail.example.com`).
- **OCR** for scanned PDFs and photos, **IMAPS** for native mail apps, and a **first user** who
  becomes an administrator (a random password is printed once).
- **The mail server**, in the advanced settings: `bundled` (Dovecot in the container, the
  default) or `external`, your own IMAP and SMTP server ([below](#using-an-existing-mail-server)).

Then it downloads the Debian 13 template if needed, creates and starts an unprivileged container
(with *nesting*, which systemd needs for the services' sandboxing), and runs the installer in
it. A few minutes later it prints the address.

Every question can be answered beforehand in the environment (`RAVE_DOMAIN`, `RAVE_HTTPS`,
`CTID`, `RAM_SIZE`, `NET`, ...; the list is at the top of the script), and `DRY_RUN=1` shows the
`pveam`/`pct` commands without running anything:

```bash
DRY_RUN=1 RAVE_DOMAIN=mail.example.com bash proxmox-rave.sh
```

If a step fails, the script names it, shows the end of its log (`/tmp/rave-lxc-<date>.log` on the
host; `RAVE_LXC_LOG` picks another path) and keeps the container so you can look inside with
`pct enter <CTID>`. Please attach that output and the log to an issue.

## Using an existing mail server

If you run a mail server already (mox, Stalwart, Dovecot with Postfix...), the container can
hold Rave alone, in front of it: no Dovecot is installed, and people sign in with the login and
password they have on that server. Choose `external` in the advanced settings, or set it
beforehand:

```bash
RAVE_MAIL_SERVER=external RAVE_IMAP_HOST=mail.example.com RAVE_DOMAIN=webmail.example.com \
  bash proxmox-rave.sh
```

IMAP is IMAPS on 993 and SMTP is STARTTLS on 587 unless you say otherwise (`RAVE_IMAP_TLS`,
`RAVE_IMAP_PORT`, `RAVE_SMTP_HOST`, `RAVE_SMTP_TLS`, `RAVE_SMTP_PORT`); ManageSieve
(`RAVE_SIEVE_HOST`) and LMTP (`RAVE_LMTP_HOST`) are optional; `RAVE_MAIL_CA_CERT` names a PEM file
on the Proxmox host to trust for a self-signed certificate (it is copied into the container). The
script passes them to the installer, which checks at the end that IMAP and SMTP answer and warns
if not. Users and passwords are then your server's: `rave-admin adduser` and the other user
commands refuse, and Administration in the web (users, sign-on providers, shared mailboxes) is
off. What else is not there and why: [Using an existing mail server](../deploy/lxc/README.md#using-an-existing-mail-server);
what Rave uses from your server: [mail-server.md](mail-server.md).

## What is in the container

| Service | Port | |
|---|---|---|
| Rave | 3001 | The webmail. With `caddy`, only on localhost behind Caddy on 80/443. |
| Dovecot 2.4 | localhost only (IMAPS 993 if chosen) | The mailboxes, `/srv/vmail`. Not with an [existing mail server](#using-an-existing-mail-server). |
| Office previews | localhost only | On by default (Rave 0.19 and later; `RAVE_OFFICE=0` leaves it out): Rave's `rave-office-convert` with ArtCraft's command-line tools turns Word, Excel, PowerPoint, OpenDocument text and spreadsheet, and RTF attachments and files into PDF for the preview. It runs without any network of its own and reaches nothing. `rave-admin office remove` takes it away, `office install` brings it back ([details](../deploy/lxc/README.md#office-previews)). |
| Chat (optional) | localhost only | The internal Matrix homeserver and the WhatsApp, Signal and other bridges, after `rave-admin chat enable` (or `RAVE_CHAT=1` for the script). |

Settings are in `/etc/rave/rave.env`. Details, file locations and the sandboxing of the
services: [deploy/lxc/README.md](../deploy/lxc/README.md).

## Resources

| | Default | |
|---|---|---|
| CPU | 2 cores | Busy while a large mailbox is read for the first time. |
| RAM | 2 GB, 3 GB with OCR, 512 MB more with chat | Rave 150–500 MB, Dovecot 50–200 MB, the Office converter a few MB idle and up to 1 GB while it converts; chat's homeserver about 80 MB and each bridge 15–30 MB idle. |
| Disk | 16 GB | The mail, plus Rave's cache and search index (about as large again). Grow it with `pct resize <id> rootfs +20G`. |

## Users

```bash
pct exec <id> -- rave-admin adduser anna@example.com      # asks for a password
pct exec <id> -- rave-admin admin anna@example.com on     # make her an administrator
pct exec <id> -- rave-admin list
```

The login is the user's e-mail address. Administrators can also add users in the web
(Settings → Administration → Users). All commands: `rave-admin help`. With an
[existing mail server](#using-an-existing-mail-server) the users are that server's.

Two-step verification (an authenticator app or a passkey) is optional for everyone's mail. Only
the Users tab asks administrators for it, if you answered `true` to the installer's question
(the default). To turn that off, set `RAVE_ADMIN_REQUIRE_2FA=false` in `/etc/rave/rave.env` and
restart: `pct exec <id> -- systemctl restart rave`. Do that only if Rave is reachable on a private
network alone.

## Updating

```bash
pct exec <id> -- rave-admin update
```

It downloads the newest release, checks its SHA-256 checksum, copies Rave's databases, switches
to the new version and starts it, and goes back by itself if the new version does not start.
It also brings the release's `rave-admin` and applies the configuration changes the release needs
(for example in Dovecot's configuration), leaving the rest of a configuration you edited alone
([details](../deploy/lxc/README.md#updating)). From 0.22 Rave no longer uses Apache Tika. An
update leaves a Tika that an older install added (and Java) in place; `rave-admin tika remove`
removes them to free the memory. New installs have no Tika.
`rave-admin rollback` returns to the previous version later. Debian's packages update with
`apt update && apt upgrade` in the container.

## Backups

- **Proxmox backups** (`vzdump`, Datacenter → Backup) of the container hold everything: mail,
  users, Rave's data and settings. Snapshot mode works; for a copy where nothing is written
  meanwhile, use stop mode or stop Rave around it.
- **Inside the container:** `rave-admin backup /path` writes the mail, the user list, Rave's
  data and settings as `.tar.gz` files (Rave is stopped while it copies).
- `rave-admin export anna@example.com` makes one user's archive.
- A login whose mailbox is on another server (`MAIL_PROXY_*`): `rave-admin mail-backup on` keeps
  an hourly copy of it here, which the login can use when that server is lost (see
  [configuration.md](configuration.md#a-copy-here-in-case-the-other-server-is-lost-lxc)).

Keep backups as private as the mail: Rave's data holds the keys that decrypt the users' stored
account logins.

## Compared with the Docker stack

- **Office previews as a service**: Word, Excel, PowerPoint, OpenDocument text and
  spreadsheet, and RTF files are previewed by `rave-office-convert` and ArtCraft's tools, as with
  the stack's `compose.convert.yml`.
- **A fixed mail layout** (`/srv/vmail/<domain>/<user>/Maildir`); for mounting an existing
  Maildir with another layout, use the stack.
- **Services separated by Unix users and systemd sandboxing** instead of containers and an
  internal network: give Rave a container of its own.
- Users, mail and Rave's data have the same format, so per-user exports move between the two.
- **Chat**: `pct exec <id> -- rave-admin chat enable whatsapp,signal` installs the
  internal homeserver and the bridges as services in the container (release binaries, the same
  versions as the stack's images; [docs/chat.md](chat.md#on-the-lxc-install-proxmox-debian-without-docker)).
  Users' own Matrix accounts need only `MATRIX_EXTERNAL=on` in `rave.env` (new installs have it).

## Optional: older formats

Old Excel files (xls) and OpenDocument presentations (odp) preview only with a Gotenberg running
elsewhere (`OFFICE_CONVERTER_URL` in `rave.env`). See
[older formats](../deploy/lxc/README.md#optional-older-formats) and
[configuration](configuration.md). Apache Tika is no longer used
([Tika](../deploy/lxc/README.md#tika-optional)).

## Without Proxmox

`install.sh` works on any Debian 13 machine or VM:

```bash
curl -fsSLO https://raw.githubusercontent.com/henrikekblad/rave/main/deploy/lxc/install.sh
RAVE_DOMAIN=mail.example.com bash install.sh
```

See [deploy/lxc/README.md](../deploy/lxc/README.md).

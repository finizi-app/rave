# One container: Portainer, Dockhand or Docker

The all-in-one image runs Rave, its mail store (Dovecot) and the chat in one container with one
data folder. It suits Portainer, Dockhand and anything else that takes a compose stack, or
a plain `docker run`. Unraid, TrueNAS SCALE and Synology use the same image through their own
forms: [Unraid](unraid.md), [TrueNAS SCALE](truenas.md), [Synology DSM](synology.md).

You need Docker, about 1 GB of free memory, and a folder for the data.

## Installing

Paste this as a new stack (Portainer: *Stacks → Add stack → Web editor*; Dockhand: a new stack),
or save it as `compose.yaml` and run `docker compose up -d`:

```yaml
services:
  rave:
    image: ghcr.io/henrikekblad/rave-aio:latest   # :full adds every chat bridge
    container_name: rave
    restart: unless-stopped
    stop_grace_period: 20s
    ports:
      - "3011:3001"
    volumes:
      - /srv/rave:/data
    environment:
      TZ: Europe/Stockholm
```

Change `/srv/rave` to where the data should live, and `TZ` to your time zone. Without compose:

```bash
docker run -d --name rave --restart unless-stopped --stop-timeout 20 \
  -p 3011:3001 -v /srv/rave:/data ghcr.io/henrikekblad/rave-aio:latest
```

## First steps

1. Open `http://<host>:3011`.
2. Rave asks for a setup code. It is in the container's log (Portainer: the container's *Logs*),
   or run `docker logs rave 2>&1 | grep -A4 'first-run setup'`.
3. Create the administrator. Then add your mail accounts under Settings → Accounts, and more
   users under Administration → Users.

See [Moving in](getting-started.md#moving-in) for importing mail from Gmail or another server.

## Settings

Settings go under `environment:` in the stack, one per line, and take effect when the stack is
redeployed (the container is recreated; the data folder stays):

```yaml
    environment:
      TZ: Europe/Stockholm
      RAVE_CHAT: "on"                       # the chat, with WhatsApp and Signal
      CHAT_BRIDGES: whatsapp,signal,slack    # slack needs the :full image
      FILES_QUOTA_MB: "20480"                # 20 GB of Files per user
```

**Portainer and Dockhand environment panels:** a variable set only in the panel is used to fill
in `${...}` in the stack and does not reach the container by itself. Either write the setting
under `environment:` as above, add `NAME: ${NAME}` there, or add `env_file: .env` to the service
(Dockhand writes its panel to `.env` in the stack's folder; variables marked *secret* there are
not written).

Every setting the image reads is in [the image's settings](../deploy/aio/README.md#settings), and
Rave's own in [Configuration](configuration.md). Useful ones:

| Setting | What it does |
|---|---|
| `RAVE_CHAT: "on"` | The chat and its bridges ([Chat](chat.md)) |
| `CHAT_BRIDGES` | Which bridges run; the `:full` image has them all |
| `FILES_QUOTA_MB` | Space for each user's [Files](files.md) (5 GB by default; 0 = no limit) |
| `RAVE_OFFICE_PREVIEWS: "off"` | Turns off the built-in Office previews |
| `MAIL_UID`, `MAIL_GID` | Owner of the mail files (1000 by default) |

## HTTPS and use from outside

Port 3011 is plain http, fine on your own network. For phones on the go and for installing Rave
as an app, put it behind a reverse proxy with HTTPS ([reverse proxy examples](reverse-proxy.md)),
or reach it over a VPN ([remote access](remote-access.md)). Behind a proxy on the same host,
publish the port on the host alone (`"127.0.0.1:3011:3001"`).

## Other mail apps (IMAPS)

To read the same mail in Thunderbird or a phone's mail app, publish IMAPS: add `- "993:993"` under
`ports:`. The certificate is self-signed, made on the first start.

## Updating

Pull the new image and recreate the container: in Portainer *Stacks → rave → Update the stack*
with *Re-pull image*; in Dockhand, update the stack; by hand `docker compose pull && docker
compose up -d`. Database changes run at start. Read the [changelog](../CHANGELOG.md) first; pin a
version (`rave-aio:0.24.0`) instead of `latest` if you want to choose when to update.

## Where the data is

Everything is in the one folder: `rave/` (settings, indexes, Files), `mail/` (the mailboxes),
`auth/`, `ssl/` and, once the chat has been on, `chat/`. Back the whole folder up together, and
keep the backup as private as the mail. [The data folder](../deploy/aio/README.md#the-data-folder)
lists each part.

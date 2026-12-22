#!/bin/sh
# Starts Dovecot for the Rave stack. Writes the storage settings from the
# environment (.env, through docker-compose.yml) to /etc/dovecot/stack.conf,
# which dovecot.conf includes, then runs Dovecot in the foreground.
#
# Runs as root in the dovecot/dovecot:*-root image; Dovecot itself switches to
# MAIL_UID:MAIL_GID for everything that touches mail.
set -eu

fail() {
  echo "rave-stack dovecot: $*" >&2
  exit 1
}

MAIL_UID=${MAIL_UID:-1000}
MAIL_GID=${MAIL_GID:-1000}
MAIL_HOME=${MAIL_HOME:-/srv/vmail/%\{user | domain\}/%\{user | username\}}
MAIL_PATH=${MAIL_PATH:-%\{home\}/Maildir}
MAIL_LAYOUT=${MAIL_LAYOUT:-maildir++}
MAIL_UTF8=${MAIL_UTF8:-no}
MAIL_INBOX_DIR=${MAIL_INBOX_DIR:-}
MAIL_FOLDERS_AUTO=${MAIL_FOLDERS_AUTO:-subscribe}
MAIL_QUOTA=${MAIL_QUOTA:-}

case $MAIL_UID in '' | *[!0-9]*) fail "MAIL_UID must be a number, not '$MAIL_UID'" ;; esac
case $MAIL_GID in '' | *[!0-9]*) fail "MAIL_GID must be a number, not '$MAIL_GID'" ;; esac
[ "$MAIL_UID" -ne 0 ] || fail "MAIL_UID must not be 0 (root)"
case $MAIL_LAYOUT in maildir++ | fs) ;; *) fail "MAIL_LAYOUT must be maildir++ or fs, not '$MAIL_LAYOUT'" ;; esac
case $MAIL_UTF8 in yes | no) ;; *) fail "MAIL_UTF8 must be yes or no, not '$MAIL_UTF8'" ;; esac
case $MAIL_FOLDERS_AUTO in no | create | subscribe) ;; *) fail "MAIL_FOLDERS_AUTO must be no, create or subscribe" ;; esac
case $MAIL_QUOTA in '' | [0-9]*[0-9KMGT]) ;; *) fail "MAIL_QUOTA is a size such as 10G, or empty for no quota" ;; esac
case $MAIL_INBOX_DIR in */* | .*) fail "MAIL_INBOX_DIR is one directory name below the Maildir (e.g. Inbox)" ;; esac

# --- Shared mailboxes (Administration → Shared mailboxes) ---------------------
# A shared mailbox is a user nobody signs in as; its members see it under
# shared/<mailbox>/ with their own login, with the rights Rave gives them
# through the doveadm API (the acl plugin; no IMAP SETACL, so nobody shares
# folders from a mail app). Read state is the mailbox's own, the same for every
# member. Prints the settings for uid $1, gid $2, MAIL_HOME $3, MAIL_PATH $4,
# MAIL_INBOX_DIR $5 and MAIL_LAYOUT $6; nothing (and a note) when the mail
# path is not one per user, as with a single existing Maildir, or when a user
# has a folder of their own named shared (the namespace would hide it). A
# mailbox nobody was given rights to (every mailbox until one is shared)
# behaves exactly as before. deploy/lxc/install.sh writes the same settings
# (rave-shared.conf).
# The Maildirs (MAIL_HOME $1, MAIL_PATH $2, MAIL_LAYOUT $3) with a folder of
# their own named shared, or one below such a folder: the shared namespace
# (prefix shared/) would hide it. One per line. deploy/lxc/rave-admin has the
# same check for its layout (rave_shared_collisions).
rave_shared_collisions() {
  _home_glob=$(printf '%s' "$1" | sed 's/%{[^}]*}/*/g')
  _glob=$(printf '%s' "$2" | awk -v h="$_home_glob" '{ gsub(/%[{]home[}]/, h); gsub(/%[{][^}]*[}]/, "*"); print }')
  for _d in $_glob; do
    [ -d "$_d" ] || continue
    case $3 in
      fs) if [ -d "$_d/shared" ]; then echo "$_d"; fi ;;
      *)
        for _f in "$_d/.shared" "$_d"/.shared.*; do
          if [ -d "$_f" ]; then
            echo "$_d"
            break
          fi
        done
        ;;
    esac
  done
  return 0
}

rave_shared_namespace() {
  _home=$3 _path=$4 _inbox=$5 _layout=$6
  # The mailbox's Maildir: the user's variables become the owner's.
  _owner_path=$(printf '%s' "$_path" | sed -e 's/%{home}/%{owner_home}/g' -e 's/%{user/%{owner_user/g')
  case $_owner_path in
    *%{owner_home}*) case $_home in *%{user*) ;; *) _owner_path= ;; esac ;;
    *%{owner_user*) ;;
    *) _owner_path= ;;
  esac
  if [ -z "$_owner_path" ]; then
    echo "rave-stack dovecot: one mail path for all users (MAIL_HOME, MAIL_PATH): shared mailboxes are off" >&2
    return 0
  fi
  _hidden=$(rave_shared_collisions "$_home" "$_path" "$_layout")
  if [ -n "$_hidden" ]; then
    {
      echo "rave-stack dovecot: shared mailboxes are off: these Maildirs have a folder of their own named shared,"
      echo "which the shared mailboxes (shared/...) would hide:"
      printf '%s\n' "$_hidden" | sed 's/^/  /'
      echo "Rename that folder (in Rave or a mail app), then restart: ./rave-stack restart dovecot"
    } >&2
    return 0
  fi
  cat <<CONF
# Shared mailboxes: Rave decides who sees what (rave_shared_namespace in start.sh).
mail_plugins {
  acl = yes
}
acl_driver = vfile
namespace shared {
  type = shared
  separator = /
  prefix = shared/\$user/
  mail_path = $_owner_path
CONF
  if [ -n "$_inbox" ]; then
    echo "  mail_inbox_path = $_owner_path/$_inbox"
  fi
  cat <<CONF
  subscriptions = no
  list = children
}
# Who may see whose mailbox, so a LIST does not open every user's.
acl_sharing_map {
  dict file {
    path = /srv/vmail/.rave/acl-sharing.db
  }
}
# A member's IMAP process looks up the mailbox's home; with the mail user's
# uid in the answer, it is allowed to.
userdb passwd-file {
  fields {
    uid = $1
    gid = $2
  }
}
CONF
}

{
  echo "# Written by start.sh from the environment when the container starts. Edit .env, not this file."
  echo "mail_uid = $MAIL_UID"
  echo "mail_gid = $MAIL_GID"
  echo "mail_home = $MAIL_HOME"
  echo "mail_path = $MAIL_PATH"
  echo "mailbox_list_layout = $MAIL_LAYOUT"
  echo "mailbox_list_utf8 = $MAIL_UTF8"
  if [ -n "$MAIL_INBOX_DIR" ]; then
    echo "mail_inbox_path = $MAIL_PATH/$MAIL_INBOX_DIR"
  fi
  echo "namespace inbox {"
  for box in Sent Drafts Junk Trash Archive; do
    echo "  mailbox $box {"
    echo "    auto = $MAIL_FOLDERS_AUTO"
    echo "  }"
  done
  echo "}"
  if [ -n "$MAIL_QUOTA" ]; then
    # Optional per-user quota (count driver: no extra files). Rave and native
    # apps see it with GETQUOTAROOT; LMTP refuses mail over it, which Rave
    # treats as temporary (fetching waits and the mail stays at the source).
    echo "mail_plugins {"
    echo "  quota = yes"
    echo "}"
    echo "protocol imap {"
    echo "  mail_plugins {"
    echo "    imap_quota = yes"
    echo "  }"
    echo "}"
    echo "quota \"User quota\" {"
    echo "  driver = count"
    echo "  storage_size = $MAIL_QUOTA"
    echo "}"
    echo "quota_full_tempfail = yes"
  fi
  rave_shared_namespace "$MAIL_UID" "$MAIL_GID" "$MAIL_HOME" "$MAIL_PATH" "$MAIL_INBOX_DIR" "$MAIL_LAYOUT"
} > /etc/dovecot/stack.conf

# --- MAIL_PROXY_*: one login handed on to another IMAP server -----------------
# (docs/configuration.md, "Keeping one login's mail on another server"). Its own
# password is still checked here (the passwd-file); then Dovecot logs in to
# MAIL_PROXY_HOST as MAIL_PROXY_USER with MAIL_PROXY_PASSWORD, over TLS with
# the certificate checked. IMAP only: ManageSieve and LMTP stay local (Rave
# stores the login's fetched mail with APPEND, never over LMTP). Prints the
# Dovecot settings, reading the per-protocol login lists in the directory $1,
# once every value is checked; nothing when MAIL_PROXY_LOGIN is empty. The
# lists are written by rave_mail_proxy_list, after the settings are in place.
# The same function is in deploy/stack/dovecot/start.sh and
# deploy/lxc/rave-admin (deploy/lxc/test.sh compares them).
rave_mail_proxy() {
  _dir=$1
  [ -n "${MAIL_PROXY_LOGIN:-}" ] || return 0
  _login=$(printf '%s' "$MAIL_PROXY_LOGIN" | tr 'A-Z' 'a-z')
  _host=${MAIL_PROXY_HOST:-}
  _tls=${MAIL_PROXY_TLS:-ssl}
  _port=${MAIL_PROXY_PORT:-}
  _user=${MAIL_PROXY_USER:-}
  _pass=${MAIL_PROXY_PASSWORD:-}
  _nl='
'
  case $_login in *[!a-z0-9.@_+-]*)
    echo "MAIL_PROXY_LOGIN is a login of this server (letters, digits, . @ _ + -), not '$MAIL_PROXY_LOGIN'" >&2; return 1 ;;
  esac
  case $_host in '' | *[!A-Za-z0-9.-]*)
    echo "MAIL_PROXY_HOST is the other server's host name, e.g. imap.example.com" >&2; return 1 ;;
  esac
  case $_tls in
    ssl) _port=${_port:-993} _tlsline='ssl = yes' ;;
    starttls) _port=${_port:-143} _tlsline='starttls = yes' ;;
    *) echo "MAIL_PROXY_TLS is ssl (TLS from the start, port 993) or starttls (port 143), not '$_tls'" >&2; return 1 ;;
  esac
  case $_port in '' | *[!0-9]*) echo "MAIL_PROXY_PORT must be a number, not '$_port'" >&2; return 1 ;; esac
  case $_user in '' | *[[:space:]]*) echo "MAIL_PROXY_USER is the login on the other server (no spaces)" >&2; return 1 ;; esac
  case $_pass in '' | *"$_nl"* | *"$(printf '\r')"*) echo "MAIL_PROXY_PASSWORD is the password on the other server (one line)" >&2; return 1 ;; esac
  cat <<CONF
# MAIL_PROXY_LOGIN ($_login) is handed on to $_host:$_port as its user there.
passdb passwd-file {
  result_success = continue-ok
  result_failure = return-fail
}
passdb rave_proxy {
  driver = passwd-file
  passwd_file_path = $_dir/proxy-%{protocol}
  skip = unauthenticated
  fields {
    nopassword = yes
    proxy = y
    host = $_host
    port = $_port
    $_tlsline
    destuser = "$(rave_proxy_quote "$_user")"
    pass = "$(rave_proxy_quote "$_pass")"
  }
}
ssl_client {
  ca_file = /etc/ssl/certs/ca-certificates.crt
}
CONF
}

# The logins handed on, in the directory $1: MAIL_PROXY_LOGIN in the IMAP list
# (a protocol without a list, ManageSieve, LMTP, doveadm, finds no one to hand
# on); none when it is empty. Written last: the list is what makes Dovecot
# hand the login on, with the settings rave_mail_proxy wrote.
rave_mail_proxy_list() {
  rm -f "$1"/proxy-*
  [ -n "${MAIL_PROXY_LOGIN:-}" ] || return 0
  mkdir -p "$1"
  printf '%s::::::\n' "$(printf '%s' "$MAIL_PROXY_LOGIN" | tr 'A-Z' 'a-z')" > "$1/proxy-imap.new"
  chmod 0600 "$1/proxy-imap.new"
  mv -f "$1/proxy-imap.new" "$1/proxy-imap"
}

# A value inside "..." in Dovecot's configuration: \ and " escaped, and %{
# written %%{ (Dovecot would expand it as a variable).
rave_proxy_quote() {
  printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' -e 's/%{/%%{/g'
}

umask 077
rave_mail_proxy /etc/dovecot/rave-proxy > /etc/dovecot/rave-proxy.conf.new || fail "MAIL_PROXY_* in .env (above)"
mv /etc/dovecot/rave-proxy.conf.new /etc/dovecot/rave-proxy.conf
rave_mail_proxy_list /etc/dovecot/rave-proxy
if [ -n "${MAIL_PROXY_LOGIN:-}" ]; then
  echo "rave-stack dovecot: IMAP logins of $MAIL_PROXY_LOGIN are handed on to $MAIL_PROXY_HOST" >&2
  # The login on this server, not the one there (MAIL_PROXY_USER). Not fatal:
  # on a first start the user list is still empty.
  if ! cut -d: -f1 /etc/dovecot/auth/passwd 2>/dev/null | grep -qixF -- "$MAIL_PROXY_LOGIN"; then
    echo "rave-stack dovecot: WARNING: MAIL_PROXY_LOGIN=$MAIL_PROXY_LOGIN is not a user here (./rave-stack list); it is the login on this server, the one on the other server is MAIL_PROXY_USER" >&2
  fi
fi
umask 022

# The user list (./rave-stack adduser). Created empty on the first start;
# readable by root only (Dovecot's auth process runs as root).
umask 077
mkdir -p /etc/dovecot/auth
: >> /etc/dovecot/auth/passwd
# The doveadm API key Rave uses (dovecot.conf, "doveadm HTTP API"): 32 random
# bytes as hex, made once and kept on the volume, root-only like the list.
KEY_FILE=/etc/dovecot/auth/doveadm-api.key
if [ ! -s "$KEY_FILE" ]; then
  od -An -tx1 -N32 /dev/urandom | tr -d ' \n' > "$KEY_FILE.new"
  mv "$KEY_FILE.new" "$KEY_FILE"
fi
chmod 0600 "$KEY_FILE"
KEY=$(cat "$KEY_FILE")
case $KEY in '' | *[!0-9a-f]*) fail "$KEY_FILE must hold the key as hex (delete it to make a new one)" ;; esac
echo "doveadm_api_key = $KEY" >> /etc/dovecot/stack.conf
# The shared secret Dovecot sends to Rave's internal SSO mailbox-token
# introspection listener (HTTP Basic auth as dovecot:<secret>). Rave reads the
# same file from the dovecot-auth volume.
SSO_KEY_FILE=/etc/dovecot/auth/sso-introspect.key
if [ ! -s "$SSO_KEY_FILE" ]; then
  od -An -tx1 -N32 /dev/urandom | tr -d ' \n' > "$SSO_KEY_FILE.new"
  mv "$SSO_KEY_FILE.new" "$SSO_KEY_FILE"
fi
chmod 0600 "$SSO_KEY_FILE"
SSO_KEY=$(cat "$SSO_KEY_FILE")
case $SSO_KEY in '' | *[!0-9a-f]*) fail "$SSO_KEY_FILE must hold the key as hex (delete it to make a new one)" ;; esac
SSO_HOST=${SSO_INTROSPECT_HOST:-rave}
case $SSO_HOST in '' | *[!A-Za-z0-9.:-]*) fail "SSO_INTROSPECT_HOST is a host name or address, not '$SSO_HOST'" ;; esac
SSO_PORT=${SSO_INTROSPECT_PORT:-3002}
case $SSO_PORT in '' | *[!0-9]*) fail "SSO_INTROSPECT_PORT must be a number, not '$SSO_PORT'" ;; esac
cat >> /etc/dovecot/stack.conf <<EOF
# OIDC SSO mailbox sign-in: Rave issues short-lived signed mailbox tokens and
# validates them at its internal listener; ordinary passwords keep using
# passwd-file. XOAUTH2/OAUTHBEARER are offered only while at least one OIDC
# provider is enabled (Rave writes /etc/dovecot/auth/sso-enabled; the watcher
# below updates sso-mechanisms.conf and reloads Dovecot).
!include /etc/dovecot/sso-mechanisms.conf
oauth2 {
  introspection_mode = post
  introspection_url = http://dovecot:${SSO_KEY}@${SSO_HOST}:${SSO_PORT}/internal/sso/introspect
  force_introspection = yes
  username_attribute = username
  active_attribute = active
  active_value = true
}
EOF
chmod 0600 /etc/dovecot/stack.conf
umask 022

# A new, empty mail volume belongs to root: hand its top directory to the mail
# user so Dovecot can create the users' homes. Only the top directory, and
# only when root owns it: an existing Maildir mounted from the host is never
# touched.
if [ "$(stat -c %u /srv/vmail)" = 0 ]; then
  chown "$MAIL_UID:$MAIL_GID" /srv/vmail
  chmod 0750 /srv/vmail
fi

# Only advertise XOAUTH2/OAUTHBEARER while an OIDC provider is enabled. Rave
# maintains the marker on the shared auth volume; this watcher applies changes
# without restarting Dovecot.
write_sso_mechanisms() {
  mech="plain"
  if [ -s /etc/dovecot/auth/sso-enabled ] && grep -qx 'enabled' /etc/dovecot/auth/sso-enabled; then
    mech="plain xoauth2 oauthbearer"
  fi
  printf 'auth_mechanisms = %s\n' "$mech" > /etc/dovecot/sso-mechanisms.conf.new
  mv /etc/dovecot/sso-mechanisms.conf.new /etc/dovecot/sso-mechanisms.conf
  printf '%s' "$mech"
}
write_sso_mechanisms > /etc/dovecot/sso-mechanisms.current

# The sieve_before script that keeps fetched mail's read, starred and
# answered state (dovecot.conf, "Sieve and ManageSieve"; the same script as
# deploy/lxc/install.sh's). Compiled here: Dovecot cannot write next to it
# while delivering.
mkdir -p /etc/dovecot/sieve
cat > /etc/dovecot/sieve/rave-flags.sieve <<'SIEVE'
# Written by start.sh. Rave puts X-Rave-Flags on the fetched mail it
# delivers over LMTP (and removes any copy a message came with).
require "imap4flags";
if header :contains "X-Rave-Flags" "seen" { addflag "\\Seen"; }
if header :contains "X-Rave-Flags" "flagged" { addflag "\\Flagged"; }
if header :contains "X-Rave-Flags" "answered" { addflag "\\Answered"; }
SIEVE
/dovecot/bin/sievec /etc/dovecot/sieve/rave-flags.sieve || fail "the flags script (rave-flags.sieve) does not compile"

(
  while sleep 5; do
    cur=$(write_sso_mechanisms)
    if [ "$cur" != "$(cat /etc/dovecot/sso-mechanisms.current 2>/dev/null || true)" ]; then
      printf '%s' "$cur" > /etc/dovecot/sso-mechanisms.current
      doveadm reload >/dev/null 2>&1 || true
    fi
  done
) &

exec /dovecot/sbin/dovecot -F

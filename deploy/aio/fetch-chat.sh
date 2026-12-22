#!/bin/bash
# Build step of the all-in-one image (deploy/aio/Dockerfile): downloads the
# chat's release binaries, Continuwuity, yq and mautrix bridges, at the
# versions and SHA-256 sums the LXC install pins (CHAT_PINS in
# deploy/lxc/rave-admin, which deploy/lxc/test.sh keeps at the stack's
# versions), so the three installs run the same chat. Every file is checked
# against its pinned sum; a mismatch fails the build.
#
#   fetch-chat.sh RAVE_ADMIN DEST ARCH NAME...
#
# ARCH is amd64 or arm64; a NAME is continuwuity, yq or mautrix-<bridge>.
# Writes DEST/<name> and appends "<name> <version>" to DEST/VERSIONS.
set -euo pipefail

fail() {
  echo "fetch-chat: $*" >&2
  exit 1
}

(($# >= 4)) || fail "usage: fetch-chat.sh RAVE_ADMIN DEST ARCH NAME..."
admin=$1 dest=$2 arch=$3
shift 3
case $arch in amd64 | arm64) ;; *) fail "no chat binaries for $arch (amd64 and arm64 only)" ;; esac

pins=$(sed -n "/^CHAT_PINS='/,/'\$/p" "$admin" | sed "s/^CHAT_PINS='//; s/'\$//")
[[ -n $pins ]] || fail "no CHAT_PINS in $admin"
mkdir -p "$dest"

for name; do
  line=$(grep "^$name|" <<<"$pins") || fail "no pin for $name in $admin"
  IFS='|' read -r _ ver url sum_amd sum_arm <<<"$line"
  if [[ $arch == amd64 ]]; then sum=$sum_amd; else sum=$sum_arm; fi
  [[ $sum =~ ^[0-9a-f]{64}$ ]] || fail "no SHA-256 for $name on $arch"
  url=${url//\{arch\}/$arch}
  echo "fetch-chat: $name $ver ($arch)"
  curl -fsSL --retry 5 --retry-all-errors -o "$dest/.$name" "$url" || fail "could not download $url"
  echo "$sum  $dest/.$name" | sha256sum -c --quiet - || fail "$name $ver ($url) does not match its pinned SHA-256"
  chmod 0755 "$dest/.$name"
  mv -f "$dest/.$name" "$dest/$name"
  echo "$name $ver" >>"$dest/VERSIONS"
done

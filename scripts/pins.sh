#!/usr/bin/env bash
# Checks that every Rave install pins the versions in deploy/pins.env:
# Dovecot, Continuwuity and the mautrix bridges.
#
#   scripts/pins.sh     prints what differs (file:line); exits 1 if anything
#                       runs another version
#
# - Every image reference of a pinned repository in the repository's files
#   (compose files, Dockerfiles, scripts, docs; not CHANGELOG.md) has the
#   pinned tag, or for Dovecot the same version without -root (the test
#   providers). A digest after it must be the pinned one; another is a
#   warning only (the same version, built again under the same tag).
# - deploy/aio/Dockerfile: DOVECOT_IMAGE is the pin with its digest,
#   DOVECOT_VERSION its version.
# - deploy/lxc/rave-admin: CHAT_PINS has the homeserver's and each bridge's
#   version, and nothing the pins file does not know.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
pins_file=deploy/pins.env
rc=0 warnings=0

err() {
  echo "pins: $*" >&2
  [[ -z ${GITHUB_ACTIONS:-} ]] || echo "::error::$*"
  rc=1
}
warn() {
  echo "pins: warning: $*" >&2
  [[ -z ${GITHUB_ACTIONS:-} ]] || echo "::warning::$*"
  warnings=$((warnings + 1))
}

declare -A pin digest allowed
while IFS= read -r line; do
  [[ $line =~ ^([A-Z0-9_]+)=([^[:space:]]+)$ ]] || continue
  key=${BASH_REMATCH[1]} val=${BASH_REMATCH[2]}
  if [[ $key == *_DIGEST ]]; then
    [[ $val =~ ^sha256:[0-9a-f]{64}$ ]] || err "$pins_file: $key=$val is no sha256 digest"
    digest[${key%_DIGEST}]=$val
    continue
  fi
  [[ $val =~ ^[a-z0-9./_-]+:[A-Za-z0-9._-]+$ ]] || err "$pins_file: $key=$val is no image:tag"
  pin[$key]=$val
  repo=${val%:*} tag=${val##*:}
  allowed[$repo]+=" $tag ${tag%-root} "
done <"$pins_file"
((${#pin[@]})) || { err "$pins_file: no pins"; exit 1; }
for key in "${!digest[@]}"; do
  [[ -n ${pin[$key]:-} ]] || err "$pins_file: ${key}_DIGEST without $key"
done

# Image references of the pinned repositories, in every tracked text file.
pattern=$(printf '%s\n' "${!allowed[@]}" | sed 's/[.]/\\./g' | paste -sd'|')
pattern="($pattern):[A-Za-z0-9._-]+(@sha256:[0-9a-f]{64})?"
seen=0
while IFS= read -r hit; do
  file=${hit%%:*} rest=${hit#*:}
  lineno=${rest%%:*} ref=${rest#*:}
  [[ $file == CHANGELOG.md || $file == "$pins_file" ]] && continue
  seen=$((seen + 1))
  image=${ref%@*} repo=${ref%%:*}
  tag=${image#"$repo":}
  if [[ ${allowed[$repo]} != *" $tag "* ]]; then
    err "$file:$lineno: $ref, the pin is$(printf '%s\n' "${pin[@]}" | grep "^$repo:" | sed 's/^/ /' | paste -sd,)"
    continue
  fi
  if [[ $ref == *@* ]]; then
    for key in "${!pin[@]}"; do
      [[ ${pin[$key]} == "$image" && -n ${digest[$key]:-} ]] || continue
      [[ ${ref#*@} == "${digest[$key]}" ]] || warn "$file:$lineno: $image has the digest ${ref#*@}, the pin ${digest[$key]}"
    done
  fi
done < <(git ls-files -z --cached --others --exclude-standard | xargs -0 grep -nIoE "$pattern" -- 2>/dev/null || true)
((seen)) || err "no image reference of a pinned repository found (is the pattern right?)"

# The AIO image: Dovecot by tag and digest, and its version label.
aio=deploy/aio/Dockerfile
want="${pin[DOVECOT_IMAGE]}@${digest[DOVECOT_IMAGE]:-}"
have=$(sed -n 's/^ARG DOVECOT_IMAGE=//p' "$aio")
[[ $have == "$want" ]] || err "$aio: ARG DOVECOT_IMAGE=$have, the pin $want"
version=${pin[DOVECOT_IMAGE]##*:}
version=${version%-root}
have=$(sed -n 's/^ARG DOVECOT_VERSION=//p' "$aio")
[[ $have == "$version" ]] || err "$aio: ARG DOVECOT_VERSION=$have, the pin $version"

# The LXC install's chat binaries (and so the AIO image's).
admin=deploy/lxc/rave-admin
chat_pins=$(sed -n "/^CHAT_PINS='/,/'\$/p" "$admin" | sed "s/^CHAT_PINS='//; s/'\$//")
[[ -n $chat_pins ]] || err "$admin: no CHAT_PINS"
declare -A in_admin
while IFS='|' read -r name ver url _; do
  [[ -n $name ]] || continue
  case $name in
    continuwuity) key=MATRIX_IMAGE ;;
    mautrix-*) key=MAUTRIX_$(tr '[:lower:]' '[:upper:]' <<<"${name#mautrix-}")_IMAGE ;;
    *) continue ;; # yq and other tools of its own
  esac
  in_admin[$key]=1
  if [[ -z ${pin[$key]:-} ]]; then
    err "$admin: CHAT_PINS has $name, $pins_file no $key"
    continue
  fi
  tag=${pin[$key]##*:}
  tag=${tag#ig-}
  [[ $ver == "$tag" ]] || err "$admin: CHAT_PINS $name $ver, the pin $tag ($key)"
  [[ $url == *"/$ver/"* ]] || err "$admin: CHAT_PINS $name: the URL is not of $ver ($url)"
done <<<"$chat_pins"
for key in "${!pin[@]}"; do
  [[ $key == MATRIX_IMAGE || $key == MAUTRIX_*_IMAGE ]] || continue
  [[ -n ${in_admin[$key]:-} ]] || err "$admin: CHAT_PINS has nothing for $key"
done

if ((rc)); then
  echo "pins: the installs do not all run the versions in $pins_file (above)" >&2
else
  note=
  ((warnings == 0)) || note=" ($warnings warning(s) above)"
  echo "pins: $seen image references, the AIO image and the LXC chat pins agree with $pins_file$note"
fi
exit "$rc"

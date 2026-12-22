#!/usr/bin/env bash
# The CasaOS and umbrelOS apps' compose files from their one source,
# deploy/app-stores/compose.in.yml (see its head for the format).
#
#   scripts/app-stores.sh             write both files
#   scripts/app-stores.sh --check     fail if either is not what the source gives
#   scripts/app-stores.sh --print APP [SOURCE]
#                                     the file of APP (casaos or umbrel) on stdout
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
source_file=$root/deploy/app-stores/compose.in.yml
apps=(casaos umbrel)

target() { # <app>
  case $1 in
    casaos) echo "$root/deploy/casaos/docker-compose.yml" ;;
    umbrel) echo "$root/deploy/umbrel/rave/docker-compose.yml" ;;
    *) echo "app-stores.sh: unknown app '$1' (casaos or umbrel)" >&2; exit 2 ;;
  esac
}

render() { # <app> <source>
  awk -v app="$1" '
    /^#\[template\]/ { next }
    /^#\[[a-z]+\]/ {
      tag = $0; sub(/^#\[/, "", tag); sub(/\].*/, "", tag)
      if (tag != "casaos" && tag != "umbrel") { print FILENAME ":" NR ": unknown prefix #[" tag "]" > "/dev/stderr"; bad = 1; exit 1 }
      if (tag != app) next
      sub(/^#\[[a-z]+\] ?/, "")
    }
    { print }
    END { exit bad }' "$2"
}

case ${1:-} in
  --print)
    target "${2:?app-stores.sh: --print casaos|umbrel}" >/dev/null
    render "$2" "${3:-$source_file}"
    ;;
  --check)
    rc=0
    for app in "${apps[@]}"; do
      file=$(target "$app")
      if ! diff -u --label "${file#"$root"/} (committed)" --label "${file#"$root"/} (from the source)" "$file" <(render "$app" "$source_file"); then
        echo "app-stores.sh: ${file#"$root"/} is not what deploy/app-stores/compose.in.yml gives: edit the source and run scripts/app-stores.sh" >&2
        rc=1
      fi
    done
    exit "$rc"
    ;;
  '')
    for app in "${apps[@]}"; do
      file=$(target "$app")
      render "$app" "$source_file" >"$file.new"
      mv "$file.new" "$file"
    done
    ;;
  -h | --help) sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//' ;;
  *) echo "app-stores.sh: unknown option $1" >&2; exit 2 ;;
esac

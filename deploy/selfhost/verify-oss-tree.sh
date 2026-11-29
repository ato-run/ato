#!/bin/sh
# Verify an open-source source tree (ato.oss-export/1) and print its manifest digest.
#
# usage: verify-oss-tree.sh <tree> [expected-digest]
#
# <tree> must be a directory with an OSS_EXPORT.json regular file at its root.
# It may hold only regular files and directories, may not contain a newline in
# a path, and every regular file except OSS_EXPORT.json must match the manifest
# described by OSS_EXPORT.json. When <expected-digest> is given the recomputed
# manifest digest must equal it as well.
set -eu

fail() {
  echo "verify-oss-tree.sh: $*" >&2
  exit 1
}

if [ "$#" -lt 1 ] || [ "$#" -gt 2 ]; then
  echo "usage: verify-oss-tree.sh <tree> [expected-digest]" >&2
  exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
  hash_stdin() { sha256sum; }
elif command -v shasum >/dev/null 2>&1; then
  hash_stdin() { shasum -a 256; }
else
  fail "neither sha256sum nor shasum is installed"
fi

digest_of() { # file
  sum=$(hash_stdin < "$1") || return 1
  sum=${sum%% *}
  [ "${#sum}" -eq 64 ] || return 1
  printf '%s\n' "$sum"
}

json_string() { # file key
  sed -n "s/^[[:space:]]*\"$2\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p" "$1" | head -n 1
}

tree=$1
expected=${2:-}

if [ ! -d "$tree" ]; then
  fail "$tree is not a directory"
fi
tree=$(CDPATH='' cd -- "$tree" && pwd) || fail "cannot read $tree"

# A valid tree holds only regular files and directories.
unexpected=$(find "$tree" ! -type f ! -type d -print | head -n 1)
if [ -n "$unexpected" ]; then
  fail "$tree holds a path that is not a regular file or directory: $unexpected"
fi

# A path containing a newline cannot be represented in the manifest.
newline=$(printf '\nx')
newline=${newline%x}
if ! find "$tree" -exec sh -c '
  separator=$1
  shift
  for path do
    case $path in
      *"$separator"*) exit 1 ;;
    esac
  done
' sh "$newline" {} +; then
  fail "$tree contains a path with a newline, which an open-source source tree cannot contain"
fi

export_file=$tree/OSS_EXPORT.json
if [ ! -f "$export_file" ]; then
  fail "$tree is not an open-source source tree: OSS_EXPORT.json is missing or is not a regular file. The private ato-api / ato-pwa repositories cannot be used directly. Export the open-source tree with the repository's oss:export command (API: pnpm oss:export, web: npm run oss:export), or use a checkout of the public repository."
fi

schema=$(json_string "$export_file" schema)
if [ -z "$schema" ]; then
  fail "$export_file does not name a schema"
fi
if [ "$schema" != "ato.oss-export/1" ]; then
  fail "$export_file names the unsupported schema $schema"
fi

declared=$(json_string "$export_file" manifest_sha256)
case $declared in
  '' | *[!0-9a-f]*)
    fail "$export_file does not record a 64-hex manifest_sha256"
    ;;
esac
if [ "${#declared}" -ne 64 ]; then
  fail "$export_file does not record a 64-hex manifest_sha256"
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/ato-oss-verify.XXXXXXXX") || fail "cannot create a temporary directory"
trap 'rm -rf -- "$work"' EXIT
trap 'exit 1' INT TERM HUP

( cd "$tree" && find . -type f ! -path ./OSS_EXPORT.json -print ) > "$work/paths" ||
  fail "cannot list the regular files in $tree"
sed 's|^\./||' "$work/paths" > "$work/relative" || fail "cannot read the file list of $tree"
LC_ALL=C sort "$work/relative" > "$work/sorted" || fail "cannot sort the file list of $tree"

: > "$work/manifest"
while IFS= read -r path; do
  [ -n "$path" ] || continue
  sum=$(digest_of "$tree/$path") || fail "cannot hash $tree/$path"
  printf '%s  %s\n' "$sum" "$path" >> "$work/manifest"
done < "$work/sorted"

digest=$(digest_of "$work/manifest") || fail "cannot hash the manifest of $tree"

if [ "$digest" != "$declared" ]; then
  fail "$tree does not match the manifest_sha256 recorded in OSS_EXPORT.json (recomputed $digest, recorded $declared)"
fi
if [ -n "$expected" ] && [ "$digest" != "$expected" ]; then
  fail "$tree is a valid open-source source tree, but its manifest digest does not match the pinned digest (recomputed $digest, pinned $expected)"
fi

printf '%s\n' "$digest"

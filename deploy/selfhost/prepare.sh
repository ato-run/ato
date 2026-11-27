#!/bin/sh
set -eu
umask 077
site=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
repo=$(git -C "$site" rev-parse --show-toplevel)
unset ATO_VALIDATOR_REV
# shellcheck disable=SC1091
. "$site/versions.env"
mkdir -p "$site/.tmp/src"
stage=$(mktemp -d "$site/.tmp/prepare.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
trap 'exit 1' INT TERM HUP

fail() {
  echo "$*" >&2
  exit 1
}

is_hex() { # value length
  case $1 in
    *[!0-9a-f]*) return 1 ;;
  esac
  [ "${#1}" -eq "$2" ]
}

require_pin() { # name value
  if is_hex "$2" 40 || is_hex "$2" 64; then
    return 0
  fi
  fail "Unsupported $1=$2: expected a 40-hex commit of the public repository or a 64-hex OSS_EXPORT manifest digest"
}

verify_tree() { # tree [expected-digest]
  "$site/verify-oss-tree.sh" "$@" >/dev/null
}

extract_commit() { # checkout revision target
  commit_checkout=$1
  commit_revision=$2
  commit_target=$3
  if [ "$(git -C "$commit_checkout" rev-parse --verify "$commit_revision^{commit}")" != "$commit_revision" ]; then
    echo "Missing pinned commit $commit_revision in $commit_checkout" >&2
    exit 1
  fi
  mkdir "$commit_target"
  git -C "$commit_checkout" archive --output="$stage/source.tar" "$commit_revision" ||
    fail "Cannot archive pinned commit $commit_revision in $commit_checkout"
  tar -xf "$stage/source.tar" -C "$commit_target" ||
    fail "Cannot extract pinned commit $commit_revision"
}

extract() { # checkout revision
  archive_checkout=$1
  archive_revision=$2
  archive_target="$site/.tmp/src/$archive_revision"
  if [ -d "$archive_target" ]; then
    return
  fi
  extract_commit "$archive_checkout" "$archive_revision" "$stage/$archive_revision"
  mv "$stage/$archive_revision" "$archive_target" || fail "Cannot install $archive_target"
}

copy_tree() { # source target
  copy_source=$1
  copy_target=$2
  mkdir "$copy_target"
  ( cd "$copy_source" && find . -type d ! -name . -exec mkdir -p "$copy_target/{}" \; ) ||
    fail "Cannot copy the directories of $copy_source"
  ( cd "$copy_source" && find . -type f -exec cp -p {} "$copy_target/{}" \; ) ||
    fail "Cannot copy the files of $copy_source"
}

prepare_open_source() { # label source pin
  pin_label=$1
  pin_source=$2
  pin_value=$3
  pin_target="$site/.tmp/src/$pin_value"
  if is_hex "$pin_value" 64; then
    if [ -d "$pin_target" ]; then
      verify_tree "$pin_target" "$pin_value"
      return
    fi
    [ -d "$pin_source" ] || fail "No exported open-source source tree for $pin_label at $pin_source"
    verify_tree "$pin_source" "$pin_value"
    copy_tree "$pin_source" "$stage/$pin_value"
    verify_tree "$stage/$pin_value" "$pin_value"
    mv "$stage/$pin_value" "$pin_target" || fail "Cannot install $pin_target"
  else
    if [ -d "$pin_target" ]; then
      verify_tree "$pin_target"
      return
    fi
    extract_commit "$pin_source" "$pin_value" "$stage/$pin_value"
    verify_tree "$stage/$pin_value"
    mv "$stage/$pin_value" "$pin_target" || fail "Cannot install $pin_target"
  fi
}

require_pin ATO_API_REV "$ATO_API_REV"
require_pin ATO_PWA_REV "$ATO_PWA_REV"
prepare_open_source ATO_API_REV "${1:-$repo/../ato-api}" "$ATO_API_REV"
prepare_open_source ATO_PWA_REV "${2:-$repo/../ato-pwa}" "$ATO_PWA_REV"
extract "$repo" "$ATO_RUNNER_REV"
extract "$repo" "${ATO_VALIDATOR_REV:-$ATO_RUNNER_REV}"
"$site/init-runtime.sh"
echo "Prepared the pinned open-source API and web sources, and the Runner sources in $site/.tmp/src"

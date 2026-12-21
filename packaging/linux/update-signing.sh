#!/usr/bin/env bash
# Signs DSPi Console AppImages so the in-app updater can tell a genuine
# release from a tampered one: an Ed25519 signature, base64 in "<file>.sig"
# (the macOS Console's Tools/UpdateSigning key type and file). What is signed
# is a short statement naming the release's version and the file's SHA-256
# (AppUpdater::signedStatement), so a genuine AppImage can't be re-published
# as another version, as macOS checks the bundle's version:
#
#   DSPi Console for Linux update
#   version: 1.1.7-beta3
#   sha256: <64 hex digits>
#
# The private key stays on the machine that cuts releases; the app embeds the
# public half (kUpdatePublicKey in qt/src/AppUpdater.cpp).
#
#   update-signing.sh generate        make a new key (refuses to replace one)
#   update-signing.sh public-key      print the public key, base64
#   update-signing.sh sign <file> [version]
#                                     write <file>.sig; the version is the
#                                     one in DSPi-Console-v<version>-x86_64.AppImage
#                                     unless given
#   update-signing.sh verify <file> [version]
#                                     check <file>.sig against the key
#   update-signing.sh check-embedded  does the app embed this key's public half?
#   update-signing.sh has-key         exit 0 when a key is configured
#
# The key is $DSPI_UPDATE_SIGNING_KEY, or
# ${XDG_CONFIG_HOME:-~/.config}/dspi-console-release/update-signing-key.pem.
# Losing it means users have to update by hand once, to a build that embeds a
# new public key, so keep a backup of the file somewhere safe.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
key=${DSPI_UPDATE_SIGNING_KEY:-${XDG_CONFIG_HOME:-$HOME/.config}/dspi-console-release/update-signing-key.pem}

fail() { echo "$*" >&2; exit 1; }
require_key() { [ -f "$key" ] || fail "No update signing key at $key. Run '$0 generate', or set DSPI_UPDATE_SIGNING_KEY."; }
public_key() { openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | base64 -w0; }
embedded_key() { grep -oP 'kUpdatePublicKey\[\] = "\K[^"]*' "$repo/qt/src/AppUpdater.cpp"; }
# The version a release file names, or the one given; lower case, no "v"
version_of() {
    local v=${2:-}
    if [ -z "$v" ]; then
        v=$(basename "$1" | sed -n 's/^DSPi-Console-v\(.*\)-x86_64\.AppImage$/\1/p')
        [ -n "$v" ] || fail "Can't tell the version from $(basename "$1"); give it: $0 sign <file> <version>"
    fi
    v=${v#v}; v=${v#V}
    printf '%s' "$v" | tr '[:upper:]' '[:lower:]'
}
# AppUpdater::signedStatement
statement() {
    printf 'DSPi Console for Linux update\nversion: %s\nsha256: %s\n' "$(version_of "$1" "${2:-}")" \
        "$(sha256sum "$1" | cut -d' ' -f1)"
}

case "${1:-}" in
generate)
    [ -e "$key" ] && fail "A signing key already exists at $key; refusing to replace it."
    mkdir -p "$(dirname "$key")"
    (umask 077 && openssl genpkey -algorithm ed25519 -out "$key")
    public_key; echo
    ;;
public-key)
    require_key
    public_key; echo
    ;;
sign)
    [ $# -ge 2 ] && [ $# -le 3 ] || fail "usage: $0 sign <file> [version]"
    require_key
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    statement "$2" "${3:-}" > "$tmp/statement"
    openssl pkeyutl -sign -inkey "$key" -rawin -in "$tmp/statement" | base64 -w0 > "$2.sig"
    echo "Wrote $2.sig (version $(version_of "$2" "${3:-}"))"
    ;;
verify)
    [ $# -ge 2 ] && [ $# -le 3 ] || fail "usage: $0 verify <file> [version]"
    require_key
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    base64 -d "$2.sig" > "$tmp/sig" || fail "Bad signature file"
    statement "$2" "${3:-}" > "$tmp/statement"
    openssl pkey -in "$key" -pubout -out "$tmp/pub.pem"
    openssl pkeyutl -verify -pubin -inkey "$tmp/pub.pem" -rawin -in "$tmp/statement" -sigfile "$tmp/sig" >/dev/null \
        || fail "Signature does NOT match."
    echo "Signature OK (version $(version_of "$2" "${3:-}"))"
    ;;
check-embedded)
    require_key
    [ "$(public_key)" = "$(embedded_key)" ] \
        || fail "The app embeds a different public key ($(embedded_key)) from this signing key ($(public_key)). Update kUpdatePublicKey in qt/src/AppUpdater.cpp."
    echo "The app embeds this key."
    ;;
has-key)
    [ -f "$key" ]
    ;;
*)
    fail "usage: $0 generate | public-key | sign <file> [version] | verify <file> [version] | check-embedded | has-key"
    ;;
esac

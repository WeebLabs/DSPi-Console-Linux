#!/usr/bin/env bash
# Signs DSPi Console AppImages so the in-app updater can tell a genuine
# release from a tampered one. Same scheme as the macOS Console's
# Tools/UpdateSigning: an Ed25519 signature over the whole file, base64 in
# "<file>.sig". The private key stays on the machine that cuts releases; the
# app embeds the public half (kUpdatePublicKey in qt/src/AppUpdater.cpp).
#
#   update-signing.sh generate        make a new key (refuses to replace one)
#   update-signing.sh public-key      print the public key, base64
#   update-signing.sh sign <file>     write <file>.sig
#   update-signing.sh verify <file>   check <file>.sig against the key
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
    [ $# -eq 2 ] || fail "usage: $0 sign <file>"
    require_key
    openssl pkeyutl -sign -inkey "$key" -rawin -in "$2" | base64 -w0 > "$2.sig"
    echo "Wrote $2.sig"
    ;;
verify)
    [ $# -eq 2 ] || fail "usage: $0 verify <file>"
    require_key
    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp"' EXIT
    base64 -d "$2.sig" > "$tmp/sig" || fail "Bad signature file"
    openssl pkey -in "$key" -pubout -out "$tmp/pub.pem"
    openssl pkeyutl -verify -pubin -inkey "$tmp/pub.pem" -rawin -in "$2" -sigfile "$tmp/sig" >/dev/null \
        || fail "Signature does NOT match."
    echo "Signature OK"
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
    fail "usage: $0 generate | public-key | sign <file> | verify <file> | check-embedded | has-key"
    ;;
esac

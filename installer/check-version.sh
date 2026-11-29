#!/usr/bin/env bash
# Sürüm kaynaklarının (nocturne.iss, Cargo.toml, Cargo.lock) beklenen sürümle
# eşleştiğini doğrular. Kullanım: installer/check-version.sh 0.2.3
set -euo pipefail

EXPECTED="${1:?kullanım: check-version.sh <sürüm>}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

if [[ ! "$EXPECTED" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "::error::Geçersiz sürüm '$EXPECTED' (beklenen biçim: X.Y.Z)" >&2
    exit 1
fi

# Depodaki dosyalar CRLF olabilir; satır sonlarını temizleyerek oku.
iss="$(tr -d '\r' < "$ROOT/installer/nocturne.iss" |
    sed -nE 's/^[[:space:]]*#define[[:space:]]+AppVersion[[:space:]]+"([^"]*)".*/\1/p')"
cargo_toml="$(tr -d '\r' < "$ROOT/Cargo.toml" |
    awk '/^\[/ { section = $0 } section == "[package]" && /^version[[:space:]]*=/ { split($0, f, "\""); print f[2] }')"
cargo_lock="$(tr -d '\r' < "$ROOT/Cargo.lock" |
    awk '$0 == "name = \"nocturne\"" { getline; split($0, f, "\""); print f[2] }')"

status=0
check() {
    if [[ "$2" == "$EXPECTED" ]]; then
        echo "OK  $1: $2"
    else
        echo "::error::$1 sürümü '${2:-bulunamadı}', beklenen '$EXPECTED'" >&2
        status=1
    fi
}
check "installer/nocturne.iss (AppVersion)" "$iss"
check "Cargo.toml" "$cargo_toml"
check "Cargo.lock" "$cargo_lock"
exit "$status"

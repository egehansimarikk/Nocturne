#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [[ "${1:-}" == "--system" ]]; then
    PREFIX="/usr/local"
    ICON_DIR="/usr/share/icons/hicolor/256x256/apps"
    APP_DIR="/usr/share/applications"
    SUDO="sudo"
else
    PREFIX="$HOME/.local"
    ICON_DIR="$HOME/.local/share/icons/hicolor/256x256/apps"
    APP_DIR="$HOME/.local/share/applications"
    SUDO=""
fi

BIN_DIR="$PREFIX/bin"

echo "==> Nocturne kuruluyor ($BIN_DIR)..."
$SUDO mkdir -p "$BIN_DIR" "$ICON_DIR" "$APP_DIR"
$SUDO install -m 755 "$SCRIPT_DIR/nocturne" "$BIN_DIR/nocturne"
$SUDO install -m 644 "$SCRIPT_DIR/nocturne.png" "$ICON_DIR/nocturne.png"
$SUDO install -m 644 "$SCRIPT_DIR/nocturne.desktop" "$APP_DIR/nocturne.desktop"

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    $SUDO gtk-update-icon-cache -f -t "$(dirname "$(dirname "$ICON_DIR")")" 2>/dev/null || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    $SUDO update-desktop-database "$APP_DIR" 2>/dev/null || true
fi

echo "Kurulum tamamlandı!"
if [[ ":$PATH:" != *":$BIN_DIR:"* ]]; then
    echo "Not: $BIN_DIR dizini PATH içinde değil. Terminale eklemek için:"
    echo "  export PATH=\"\$HOME/.local/bin:\$PATH\""
fi

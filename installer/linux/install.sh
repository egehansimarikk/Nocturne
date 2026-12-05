#!/usr/bin/env bash
# Nocturne'ü kullanıcı alanına (~/.local) kurar; sudo gerekmez ve tekrar
# çalıştırılması güvenlidir. Kōon OS, Silverblue, Kinoite, Bazzite ve SteamOS gibi
# değişmez (atomic) dağıtımlarda önerilen kurulum budur.
# Kullanım: ./install.sh            (~/.local)
#           ./install.sh --system   (/usr/local, sudo ile)
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_NAME="nocturne-deezer"
LEGACY_NAME="nocturne"

if [[ "${1:-}" == "--system" ]]; then
    BIN_DIR="/usr/local/bin"
    APP_DIR="/usr/local/share/applications"
    ICON_ROOT="/usr/local/share/icons/hicolor"
    SUDO="sudo"
else
    BIN_DIR="$HOME/.local/bin"
    APP_DIR="$HOME/.local/share/applications"
    ICON_ROOT="$HOME/.local/share/icons/hicolor"
    SUDO=""
fi
ICON_DIR="$ICON_ROOT/256x256/apps"

echo "==> Nocturne kuruluyor ($BIN_DIR)..."
$SUDO mkdir -p "$BIN_DIR" "$APP_DIR" "$ICON_DIR"

# Önce yanına yazılıp yeniden adlandırılır: çalışan bir kopya bozulmaz.
$SUDO install -m 755 "$SCRIPT_DIR/$APP_NAME" "$BIN_DIR/.$APP_NAME.new"
$SUDO mv -f "$BIN_DIR/.$APP_NAME.new" "$BIN_DIR/$APP_NAME"
$SUDO install -m 644 "$SCRIPT_DIR/$APP_NAME.desktop" "$APP_DIR/$APP_NAME.desktop"
if [[ -f "$SCRIPT_DIR/$APP_NAME.png" ]]; then
    $SUDO install -m 644 "$SCRIPT_DIR/$APP_NAME.png" "$ICON_DIR/$APP_NAME.png"
fi

# v0.2.5 ve öncesi "nocturne" adıyla kuruluyordu. Eski komut yeni ikiliyi
# göstersin; eski menü girdisi ve simge ise yinelenmesin diye kaldırılır.
if [[ -f "$BIN_DIR/$LEGACY_NAME" && ! -L "$BIN_DIR/$LEGACY_NAME" ]]; then
    $SUDO ln -sfn "$APP_NAME" "$BIN_DIR/$LEGACY_NAME"
fi
if [[ -f "$APP_DIR/$LEGACY_NAME.desktop" ]] && grep -qx 'Name=Nocturne' "$APP_DIR/$LEGACY_NAME.desktop"; then
    $SUDO rm -f "$APP_DIR/$LEGACY_NAME.desktop" "$ICON_DIR/$LEGACY_NAME.png"
fi

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    $SUDO gtk-update-icon-cache -f -t "$ICON_ROOT" 2>/dev/null || true
fi
$SUDO update-desktop-database "$APP_DIR" 2>/dev/null || true

echo "Kurulum tamamlandı: $BIN_DIR/$APP_NAME"
if [[ ":$PATH:" != *":$BIN_DIR:"* ]]; then
    echo "Not: $BIN_DIR dizini PATH içinde değil. Terminale eklemek için:"
    echo "  export PATH=\"$BIN_DIR:\$PATH\""
fi

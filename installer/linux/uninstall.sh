#!/usr/bin/env bash
set -euo pipefail

echo "==> Nocturne kaldırılıyor..."

# Kullanıcı dizini kurulumunu temizle
rm -f "$HOME/.local/bin/nocturne" \
      "$HOME/.local/share/icons/hicolor/256x256/apps/nocturne.png" \
      "$HOME/.local/share/applications/nocturne.desktop"

# Sistem geneli (--system) kurulum varsa onu da temizle
if [[ -f "/usr/local/bin/nocturne" || -f "/usr/share/applications/nocturne.desktop" ]]; then
    sudo rm -f "/usr/local/bin/nocturne" \
               "/usr/share/icons/hicolor/256x256/apps/nocturne.png" \
               "/usr/share/applications/nocturne.desktop"
fi

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
fi

echo "Nocturne kaldırıldı. (Ayarlar ve önbellek ~/.config/nocturne içinde korundu)"

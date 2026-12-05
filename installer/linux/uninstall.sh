#!/usr/bin/env bash
# install.sh ile yapılan kurulumu kaldırır (.deb / .rpm paketlerine dokunmaz).
set -euo pipefail

echo "==> Nocturne kaldırılıyor..."

# $1: sudo ya da boş, $2: bin, $3: applications, $4: simge dizini
remove_from() {
    local sudo="$1" name
    for name in nocturne-deezer nocturne; do
        $sudo rm -f "$2/$name" "$3/$name.desktop" "$4/$name.png"
    done
}

# Kullanıcı dizini kurulumu (varsayılan)
remove_from "" "$HOME/.local/bin" "$HOME/.local/share/applications" \
    "$HOME/.local/share/icons/hicolor/256x256/apps"

# Sistem geneli (--system) kurulum
if [[ -e /usr/local/bin/nocturne-deezer ]]; then
    remove_from sudo /usr/local/bin /usr/local/share/applications \
        /usr/local/share/icons/hicolor/256x256/apps
fi
# v0.2.5 ve öncesinin --system kurulumu .desktop ve simgeyi /usr/share altına koyardı.
if [[ -e /usr/local/bin/nocturne ]]; then
    sudo rm -f /usr/local/bin/nocturne \
        /usr/share/applications/nocturne.desktop \
        /usr/share/icons/hicolor/256x256/apps/nocturne.png
fi

if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
fi
update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true

echo "Nocturne kaldırıldı. (Ayarlar ve önbellek ~/.local/share/Nocturne içinde korundu)"

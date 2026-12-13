#!/usr/bin/env bash
# Derlenmiş Linux ikilisinden .tar.gz, .deb ve .rpm paketlerini üretir.
# Kullanım: installer/linux/package.sh <sürüm> [ikili] [çıktı-dizini]
# Gerekenler (Debian/Ubuntu): dpkg-dev rpm desktop-file-utils
set -euo pipefail
umask 022

VERSION="${1:?kullanım: package.sh <sürüm> [ikili] [çıktı-dizini]}"
LINUX_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$LINUX_DIR/../.." && pwd)"
BINARY="$(realpath "${2:-$ROOT/target/release/nocturne}")"
mkdir -p "${3:-$ROOT/dist}"
OUT="$(realpath "${3:-$ROOT/dist}")"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

MAINTAINER="egehansimarikk <egehansimarikk@users.noreply.github.com>"
HOMEPAGE="https://github.com/egehansimarikk/Nocturne"
SUMMARY="Native Deezer desktop client"
# Debian/Ubuntu depolarında ilgisiz bir "nocturne" paketi var; paket, ikili,
# .desktop ve simge adları ondan farklı olmalı. Wayland app_id'si de bu addır.
PKG_NAME="nocturne-deezer"
APP_NAME="nocturne-deezer"
DESKTOP="$LINUX_DIR/$APP_NAME.desktop"

desktop-file-validate "$DESKTOP"

# ---------------------------------------------------------------- tar.gz
TAR_NAME="nocturne-linux-x86_64"
TAR_ROOT="$WORK/tar/$TAR_NAME"
mkdir -p "$TAR_ROOT"
install -m 755 "$BINARY" "$TAR_ROOT/$APP_NAME"
# Yalnızca eski sürümler için: v0.2.5 güncelleyicisi arşivden yalnızca
# "$TAR_NAME/nocturne" üyesini açar. Sabit bağ yer kaplamaz; --sort=name ile
# "nocturne" önce gelir ve verinin kendisini taşır, bu yüzden tek başına açılabilir.
ln "$TAR_ROOT/$APP_NAME" "$TAR_ROOT/nocturne"
install -m 755 "$LINUX_DIR/install.sh" "$LINUX_DIR/uninstall.sh" "$TAR_ROOT/"
install -m 644 "$DESKTOP" "$TAR_ROOT/$APP_NAME.desktop"
install -m 644 "$ROOT/assets/nocturne.png" "$TAR_ROOT/$APP_NAME.png"
install -m 644 "$ROOT/README.md" "$ROOT/LICENSE" "$TAR_ROOT/"
tar -C "$WORK/tar" --sort=name --owner=0 --group=0 --numeric-owner \
    -czf "$OUT/$TAR_NAME.tar.gz" "$TAR_NAME"

# ------------------------------------------- .deb ve .rpm ortak dosya ağacı
FS="$WORK/fs"
# Yalnızca /usr/bin ve /usr/share (asla /opt): rpm-ostree ile katmanlanabilir.
install -Dm 755 "$BINARY" "$FS/usr/bin/$APP_NAME"
install -Dm 644 "$DESKTOP" "$FS/usr/share/applications/$APP_NAME.desktop"
install -Dm 644 "$ROOT/assets/nocturne.png" "$FS/usr/share/icons/hicolor/256x256/apps/$APP_NAME.png"
install -Dm 644 "$ROOT/README.md" "$FS/usr/share/doc/$PKG_NAME/README.md"
install -Dm 644 "$ROOT/LICENSE" "$FS/usr/share/doc/$PKG_NAME/copyright"

# ---------------------------------------------------------------- .deb
DEB_ROOT="$WORK/deb"
cp -a "$FS" "$DEB_ROOT"
mkdir -p "$DEB_ROOT/DEBIAN"

# Bağlanan kitaplıkların paket adlarını derleme sistemindeki dpkg'den al
# (ör. Ubuntu 24.04'te libgtk-3-0t64), elle tahmin etme.
mkdir -p "$WORK/shlibs/debian"
printf 'Source: %s\n\nPackage: %s\nArchitecture: amd64\n' "$PKG_NAME" "$PKG_NAME" > "$WORK/shlibs/debian/control"
SHLIBS="$(cd "$WORK/shlibs" && dpkg-shlibdeps -O "$DEB_ROOT/usr/bin/$APP_NAME" | sed -n 's/^shlibs:Depends=//p')"

for pattern in 'libgtk-3-0(t64)?' 'libwebkit2gtk-4\.1-0' 'libsoup-3\.0-0' 'libjavascriptcoregtk-4\.1-0'; do
    if ! grep -Eq "(^|, )${pattern}( |,|$)" <<< "$SHLIBS"; then
        echo "::error::dpkg-shlibdeps çıktısında beklenen bağımlılık yok: $pattern ($SHLIBS)" >&2
        exit 1
    fi
done

# Çalışma anında dlopen ile yüklenenler; dpkg-shlibdeps bunları göremez.
DLOPEN_DEPS="libegl1, libwayland-client0, libwayland-egl1"

cat > "$DEB_ROOT/DEBIAN/control" <<CONTROL
Package: $PKG_NAME
Version: $VERSION
Section: sound
Priority: optional
Architecture: amd64
Maintainer: $MAINTAINER
Installed-Size: $(du -sk "$FS" | cut -f1)
Depends: $SHLIBS, $DLOPEN_DEPS
Recommends: gstreamer1.0-plugins-base, gstreamer1.0-plugins-good, gstreamer1.0-plugins-bad, gstreamer1.0-plugins-ugly, gstreamer1.0-libav, libvulkan1, mesa-vulkan-drivers
Homepage: $HOMEPAGE
Description: $SUMMARY
 Nocturne is a Deezer desktop client written in Rust on top of GPUI.
 It is free software under the GNU GPL, version 3 or later.
CONTROL

dpkg-deb --root-owner-group --build "$DEB_ROOT" "$OUT/${PKG_NAME}_${VERSION}_amd64.deb"

# ---------------------------------------------------------------- .rpm
# Kitaplık bağımlılıkları rpmbuild tarafından soname olarak çıkarılır; böylece
# dağıtıma özgü paket adlarına (Fedora/openSUSE) bağlı kalınmaz.
cat > "$WORK/$PKG_NAME.spec" <<SPEC
%global debug_package %{nil}
%global _build_id_links none
%global __strip /bin/true

Name:       $PKG_NAME
Version:    $VERSION
Release:    1
Summary:    $SUMMARY
License:    GPL-3.0-or-later
URL:        $HOMEPAGE
Packager:   $MAINTAINER

# dlopen ile yüklenen kitaplıklar
Requires:   libEGL.so.1()(64bit)
Requires:   libwayland-client.so.0()(64bit)
Requires:   libwayland-egl.so.1()(64bit)
Recommends: gstreamer1-plugins-base
Recommends: gstreamer1-plugins-good
Recommends: gstreamer1-plugins-bad-free

%description
Nocturne is a Deezer desktop client written in Rust on top of GPUI.
It is free software under the GNU GPL, version 3 or later.

%install
mkdir -p %{buildroot}
cp -a "$FS/." %{buildroot}/

%files
/usr/bin/$APP_NAME
/usr/share/applications/$APP_NAME.desktop
/usr/share/icons/hicolor/256x256/apps/$APP_NAME.png
%dir /usr/share/doc/$PKG_NAME
/usr/share/doc/$PKG_NAME/README.md
/usr/share/doc/$PKG_NAME/copyright
SPEC

rpmbuild -bb --target x86_64 \
    --define "_topdir $WORK/rpmbuild" \
    --define "_rpmdir $OUT" \
    --define "_build_name_fmt %%{NAME}-%%{VERSION}-%%{RELEASE}.%%{ARCH}.rpm" \
    "$WORK/$PKG_NAME.spec"

# ------------------------------------------------------------- doğrulama
check() {
    [[ "$2" == "$3" ]] || { echo "::error::$1: '$2', beklenen '$3'" >&2; exit 1; }
}
DEB="$OUT/${PKG_NAME}_${VERSION}_amd64.deb"
RPM="$OUT/${PKG_NAME}-${VERSION}-1.x86_64.rpm"
check "deb paket adı" "$(dpkg-deb -f "$DEB" Package)" "$PKG_NAME"
check "rpm paket adı" "$(rpm -qp --qf '%{NAME}' "$RPM")" "$PKG_NAME"
check "deb sürümü" "$(dpkg-deb -f "$DEB" Version)" "$VERSION"
check "deb mimarisi" "$(dpkg-deb -f "$DEB" Architecture)" "amd64"
check "rpm sürümü" "$(rpm -qp --qf '%{VERSION}' "$RPM")" "$VERSION"
check "rpm mimarisi" "$(rpm -qp --qf '%{ARCH}' "$RPM")" "x86_64"

# Arşiv, kendi kendini kuran kullanıcı alanı paketidir.
TAR_LIST="$(tar -tzf "$OUT/$TAR_NAME.tar.gz")"
for member in "$APP_NAME" nocturne "$APP_NAME.desktop" "$APP_NAME.png" install.sh uninstall.sh; do
    grep -qx "$TAR_NAME/$member" <<< "$TAR_LIST" \
        || { echo "::error::tar.gz içinde eksik: $TAR_NAME/$member" >&2; exit 1; }
done

# Paketler yalnızca /usr/bin ve /usr/share altına kurulmalı (rpm-ostree katmanlama).
check_paths() {
    local bad
    bad="$(grep -Ev '^/usr/(bin|share)(/|$)|^/usr/?$|^/?$' <<< "$2" || true)"
    [[ -z "$bad" ]] || { echo "::error::$1 beklenmeyen yol kuruyor: $bad" >&2; exit 1; }
}
check_paths "rpm" "$(rpm -qlp "$RPM")"
check_paths "deb" "$(dpkg-deb -c "$DEB" | awk '{print $NF}' | sed 's#^\.##; s#/$##')"

echo "== deb bağımlılıkları"; dpkg-deb -f "$DEB" Depends
echo "== rpm bağımlılıkları"; rpm -qp --requires "$RPM"
ls -l "$OUT/$TAR_NAME.tar.gz" "$DEB" "$RPM"

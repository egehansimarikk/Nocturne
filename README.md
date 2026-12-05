# NOCTURNE

**Native, GPU-Accelerated Deezer Desktop Client for Windows & Linux, built with Rust & GPUI.**

**Version `0.2.5`** • [Releases](https://github.com/egehansimarikk/nocturne/releases)

[🇬🇧 English](#-english) • [🇹🇷 Türkçe](#-türkçe)

---

## 🇬🇧 English

Nocturne is a Deezer desktop client written from the ground up in Rust. It combines the hardware-accelerated **GPUI** framework (from Zed) with a platform-specific audio engine and a real-time **10-Band Biquad Equalizer**, without Electron.

> **⚠️ Proprietary Source-Available Software:** This project is **NOT** open-source. You are permitted to clone and build the source code locally on your own personal computer for private, non-commercial use only. Redistribution of the source code or compiled binaries (executables, installers, packages or archives) is strictly prohibited. See [LICENSE.md](LICENSE.md) for full terms.

### 🆕 What's New in v0.2.5

* **Progressive streaming and instant track start (Linux):** Playback begins once about 0.5 seconds of audio is decoded. The rest of the track is downloaded, decrypted and decoded in the background while it plays, staying about 20 seconds ahead. Tracks reuse kept-alive HTTP connections, and seeking past the downloaded part uses an HTTP `Range` request aligned to Deezer's 2048-byte encryption blocks.
* **In-app update installation (Linux):** Downloaded `.deb` (`apt-get`), `.rpm` (`dnf` or `rpm`) and `.tar.gz` updates are installed from within the app, using `pkexec` when administrator rights are needed, and Nocturne restarts. The updater in v0.2.4 only downloads, so install v0.2.5 yourself this once.
* **Window controls on GNOME Wayland (Linux):** On desktops that don't draw a title bar, Nocturne shows its own minimize, maximize/restore and close buttons, and the window can be moved from the top bar and resized from its edges. KDE Plasma keeps its own title bar without duplicate buttons.
* **GStreamer plugin check (Linux):** At startup, Nocturne checks for the GStreamer plugins it needs and, if any are missing, offers a one-click install for your distribution through `pkexec` (`apt-get`, `dnf`, `pacman` or `zypper`).

### ✨ Key Features

* **Native UI (GPUI):** GPU-accelerated rendering, ambient lighting based on album art, and five themes: *Nocturne Obsidian*, *AMOLED Pure Black*, *Midnight Nebula*, *Studio Warm Vinyl* and *Nordic Slate*.
* **Audio & DSP:**
  * **10-Band Equalizer** (`32 Hz` to `16 kHz`) with preamp, built-in presets (*Flat*, *Harman Over-Ear*, *Vocal & Acoustic* and more) and your own saved presets.
  * **Spatial audio** modes: *Subtle Crossfeed*, *Studio Monitor*, *Front Stage (IEM)*, *3D Wide Stage* and *3D Concert Hall*.
  * **Streaming quality:** MP3 128 kbps, MP3 320 kbps, FLAC 16-bit / 44.1 kHz, and a *Master / Hi-Res Output* mode that targets 24-bit / 192 kHz output from a FLAC source (upsampling, limited by your device). Available quality also depends on your Deezer account.
  * Output device selection with sample rate and bit depth diagnostics.
* **Synced Lyrics:** Time-synced (LRC) and plain lyrics with active line highlighting, click-to-seek, manual refresh and optional translation.
* **Library & Queue:**
  * Search with saved history and paginated results.
  * Liked Tracks, artist top tracks, album views and playlist management (create, delete, add and remove tracks).
  * Queue with shuffle, repeat (`Off` / `List` / `One`) and Back/Forward navigation, including mouse side buttons.
* **Integrations:**
  * **Discord Rich Presence:** Track, artist, artwork and playback time.
  * **Last.fm:** *Now Playing* updates and scrobbling at 50% or 4 minutes, with an offline queue.
  * **System media controls:** Windows media transport controls and Linux MPRIS.
* **Update Checker:** Checks GitHub Releases for new versions and downloads them from within the app. On Linux, downloaded `.deb`, `.rpm` and `.tar.gz` updates are also installed in-app, after which Nocturne restarts.
* **10 Interface Languages:** Türkçe, English, Deutsch, Français, Español, Русский, Azərbaycanca, العربية, 日本語 and 简体中文. Follows your system language by default (falls back to English).

### 🖥️ Platform Differences

| | Windows | Linux |
| :--- | :--- | :--- |
| **Playback** | Deezer web player in a hidden **WebView2** instance (handles DRM) | WebKitGTK for the Deezer session; native FLAC / MP3 decoding in the app |
| **Audio output** | **WASAPI** Shared or Exclusive | ALSA devices through CPAL |
| **Exclusive mode** | Supported, with fallback to Shared | No separate exclusive path; uses the same stream as Shared |
| **Output format** | Shown in diagnostics | Sample rate (Auto, 44.1–192 kHz) and bit depth (Auto, 16, 24, 32-bit float) are selectable; if the request can't be met, the active format is shown |

### 📦 Download & Install

Official builds are published only on [GitHub Releases](https://github.com/egehansimarikk/nocturne/releases). After installing, open Nocturne and click **Deezer Session** in the top bar to sign in.

#### Windows 10 / 11 (64-bit)

1. Download **`Nocturne-Setup-v0.2.5-win64.exe`**.
2. Run the setup wizard to install or update Nocturne.

The **Microsoft Edge WebView2 Runtime** is required (pre-installed on Windows 11).

#### Linux (`x86_64`, `glibc` 2.39 or newer)

For example, Ubuntu 24.04 meets this requirement; Ubuntu 22.04 and Debian 12 do not. Check your version with `ldd --version`. Run the commands below in the folder containing the download.

> **Upgrading from v0.2.2 or earlier:** The `.deb` and `.rpm` packages used to be called `nocturne`. If you installed one of them, remove it once before installing the new package (`sudo apt remove nocturne` or `sudo dnf remove nocturne`); otherwise the installation fails because both contain `/usr/bin/nocturne`. Your settings and cache are kept.
>
> Debian-based repositories also have an unrelated `nocturne` package. Before removing `nocturne`, check which one is installed with `dpkg -s nocturne` (Debian-based) or `rpm -qi nocturne` (Fedora); our package lists `egehansimarikk` as maintainer or packager. Since the program is now installed as `nocturne-deezer`, the two no longer conflict.

**Debian / Ubuntu (`.deb`)**

```bash
sudo apt install ./nocturne-deezer_0.2.5_amd64.deb
```

**Fedora (`.rpm`)**

```bash
sudo dnf install ./nocturne-deezer-0.2.5-1.x86_64.rpm
```

**Other distributions (`.tar.gz`)**

First install the runtime libraries with your package manager: GTK 3, WebKitGTK 4.1, libsoup 3, ALSA, libxkbcommon (including X11 support), libxcb, the Wayland client and EGL libraries, and the GStreamer plugins. Then:

```bash
tar -xzf nocturne-linux-x86_64.tar.gz
cd nocturne-linux-x86_64
./install.sh            # current user (~/.local)
# ./install.sh --system # or all users (/usr/local, uses sudo)
```

A per-user install places `nocturne-deezer` in `~/.local/bin`, the menu entry in `~/.local/share/applications` and the icon in `~/.local/share/icons`. It needs no `sudo` and is safe to run again. Make sure `~/.local/bin` is in your `PATH`.

**Atomic / immutable distributions (Kōon OS, Fedora Silverblue, Kinoite, Bazzite, SteamOS)**

Use the `.tar.gz` and `./install.sh` (without `--system`). Nocturne detects these systems (`/run/ostree-booted`, or `ID=koon-os` in `/etc/os-release`) and from then on updates itself from the `.tar.gz`, entirely in `~/.local`, with no `sudo` and no reboot. If you prefer layering the package, the `.rpm` installs only into `/usr/bin` and `/usr/share`, so `sudo rpm-ostree install ./nocturne-deezer-0.2.5-1.x86_64.rpm` works. A layered copy is then updated with `rpm-ostree upgrade`; the in-app updater only tells you so.

> **GStreamer:** For WebKitGTK media support, install the `base`, `good`, `bad`, `ugly` and `libav` plugin sets. The `.deb` and `.rpm` packages only *recommend* plugins (the `.rpm` lists just `base`, `good` and `bad-free`), so check that they are installed.

> **Updating on Linux:** The in-app updater downloads the file that matches your installation: `.deb` if Nocturne is registered with `dpkg`, `.rpm` if it is registered with `rpm`, and `nocturne-linux-x86_64.tar.gz` otherwise (an AppImage looks for an `.AppImage` first). When you click **Install & Restart**, Nocturne installs the file and restarts: a `.deb` with `apt-get` and an `.rpm` with `dnf` (or `rpm`), both through `pkexec`, which asks for your password. A `.tar.gz` update replaces the program file in place and uses `pkexec` only if its folder isn't writable; a copy installed by your package manager is never overwritten from an archive. Other files, such as an AppImage, are opened for you to install yourself. A copy in `~/.local/bin` is always updated from the `.tar.gz`, even if a package is installed too.

**Uninstall:** `sudo apt remove nocturne-deezer`, `sudo dnf remove nocturne-deezer`, or `./uninstall.sh` from the extracted archive. Your settings and cache in `~/.local/share/Nocturne` are not removed.

### 🛠️ Building From Source (Personal Use)

All platforms need the **stable Rust toolchain** from [rustup.rs](https://rustup.rs/) (1.92 or newer for Linux) and Git.

#### Windows prerequisites
* The `stable-x86_64-pc-windows-msvc` toolchain.
* **Visual Studio Build Tools 2022** with the *"Desktop development with C++"* workload and a Windows 10/11 SDK.
* **Microsoft Edge WebView2 Runtime**.

#### Linux prerequisites (Ubuntu 24.04 package names)

```bash
sudo apt install build-essential pkg-config cmake git \
  libgtk-3-dev libwebkit2gtk-4.1-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev \
  libasound2-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev \
  libwayland-dev libfontconfig-dev libfreetype-dev \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
  gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav
```

#### Build and run

```bash
git clone https://github.com/egehansimarikk/nocturne.git
cd nocturne
cargo build --release --locked
cargo run --release --locked
```

The binary is created at `target/release/nocturne.exe` on Windows and `target/release/nocturne` on Linux.

### ⌨️ Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl + F` | Focus the search bar |
| `Ctrl + L` | Toggle the lyrics panel |
| `Ctrl + V` / `C` / `X` | Paste, copy or cut in search (paste also works in the new playlist dialog) |
| `Ctrl + Backspace` | Delete the previous word in search |
| `Space` | Play / Pause (when not typing) |
| `Ctrl + Left / Right` | Previous / Next track |
| `Alt + Left / Right` | Go Back / Forward in view history |
| `M` | Mute / Unmute |
| `+` / `-` | Volume up / down |
| `Esc` | Close the active dialog or leave search |

### ❤️ Support

If you enjoy Nocturne, you can support its development on Kreosus:

[![Support on Kreosus](https://img.shields.io/badge/Support%20on-Kreosus-ff424d?style=for-the-badge&logo=ko-fi&logoColor=white)](https://kreosus.com/egehansimarikk)

### 📜 License & Copyright

**Copyright © 2026 Egehan Şımarık (`egehansimarikk`). All Rights Reserved.**

Nocturne is distributed under the **Nocturne Proprietary Source-Available License**:
* **Allowed:** Viewing the source code and compiling (`cargo build`) locally on your own personal computer for private, non-commercial use.
* **Prohibited:** Redistributing, uploading, hosting or sharing the source code or compiled executables, installers or packages; publishing modified forks; or any commercial use.

Read the complete [LICENSE.md](LICENSE.md) file before cloning or building.

---

## 🇹🇷 Türkçe

**Rust ve GPUI ile geliştirilmiş, Windows ve Linux için yerel ve GPU hızlandırmalı Deezer masaüstü istemcisi.**

Nocturne, sıfırdan Rust ile yazılmış bir Deezer masaüstü istemcisidir. Zed'in donanım hızlandırmalı **GPUI** çatısını platforma özel bir ses motoru ve gerçek zamanlı **10 Bantlı Biquad Ekolayzer** ile birleştirir; Electron kullanmaz.

> **⚠️ Özel Mülkiyet, Kaynağı Görülebilir Yazılım (Proprietary Source-Available):** Bu proje açık kaynak **DEĞİLDİR**. Kaynak kodu yalnızca kendi kişisel bilgisayarınızda, özel ve ticari olmayan kullanım amacıyla klonlayıp derleyebilirsiniz. Kaynak kodun veya derlenmiş dosyaların (çalıştırılabilir dosyalar, kurulum sihirbazları, paketler veya arşivler) yeniden dağıtılması kesinlikle yasaktır. Tüm koşullar için [LICENSE.md](LICENSE.md) dosyasına bakın.

### 🆕 v0.2.5 Yenilikleri

* **Kademeli akış ve anında başlayan parçalar (Linux):** Çalma, yaklaşık 0,5 saniyelik ses çözülür çözülmez başlar. Parçanın geri kalanı çalarken arka planda indirilir, şifresi çözülür ve çözümlenir; indirme yaklaşık 20 saniye önde kalır. Parçalar açık tutulan HTTP bağlantılarını yeniden kullanır; henüz inmemiş bir konuma atlamak, Deezer'ın 2048 baytlık şifreleme bloklarına hizalı bir HTTP `Range` isteği kullanır.
* **Uygulama içinden güncelleme kurulumu (Linux):** İndirilen `.deb` (`apt-get`), `.rpm` (`dnf` veya `rpm`) ve `.tar.gz` güncellemeleri uygulama içinden, yönetici yetkisi gerekiyorsa `pkexec` ile kurulur ve Nocturne yeniden başlar. v0.2.4'teki güncelleyici yalnızca indirdiği için v0.2.5'i bu seferlik kendiniz kurun.
* **GNOME Wayland'da pencere düğmeleri (Linux):** Başlık çubuğu çizmeyen masaüstlerinde Nocturne kendi küçült, ekranı kapla / geri al ve kapat düğmelerini gösterir; pencere üst çubuktan taşınabilir ve kenarlarından boyutlandırılabilir. KDE Plasma kendi başlık çubuğunu ikinci bir düğme takımı olmadan korur.
* **GStreamer eklenti denetimi (Linux):** Nocturne açılışta gereken GStreamer eklentilerini denetler; eksik varsa dağıtımınıza uygun paketleri `pkexec` üzerinden tek tıkla kurmayı önerir (`apt-get`, `dnf`, `pacman` veya `zypper`).

### ✨ Öne Çıkan Özellikler

* **Yerel Arayüz (GPUI):** GPU hızlandırmalı görüntüleme, albüm kapağına göre ambiyans aydınlatması ve beş tema: *Nocturne Obsidian*, *AMOLED Pure Black*, *Midnight Nebula*, *Studio Warm Vinyl* ve *Nordic Slate*.
* **Ses & DSP:**
  * Ön yükselteç (preamp), yerleşik ön ayarlar (*Flat*, *Harman Over-Ear*, *Vocal & Acoustic* ve diğerleri) ve kendi kaydettiğiniz ön ayarlarla **10 Bantlı Ekolayzer** (`32 Hz` – `16 kHz`).
  * **Uzamsal ses** modları: *Subtle Crossfeed*, *Studio Monitor*, *Front Stage (IEM)*, *3D Wide Stage* ve *3D Concert Hall*.
  * **Akış kalitesi:** MP3 128 kbps, MP3 320 kbps, FLAC 16-bit / 44.1 kHz ve FLAC kaynaktan 24-bit / 192 kHz çıkış hedefleyen *Master / Hi-Res Çıkış* modu (üst örnekleme; aygıtınızın sınırına bağlıdır). Kullanılabilir kalite Deezer hesabınıza da bağlıdır.
  * Örnekleme hızı ve bit derinliği bilgisiyle çıkış aygıtı seçimi.
* **Senkronize Şarkı Sözleri:** Aktif satır vurgulaması, satıra tıklayarak atlama, manuel yenileme ve isteğe bağlı çeviri özellikli zaman senkronlu (LRC) ve düz sözler.
* **Kitaplık & Çalma Sırası:**
  * Kayıtlı arama geçmişi ve sayfalı sonuçlar.
  * Beğenilen Şarkılar, sanatçının popüler parçaları, albüm görünümleri ve çalma listesi yönetimi (oluşturma, silme, şarkı ekleme ve çıkarma).
  * Karıştırma, tekrar modları (`Kapalı` / `Liste` / `Tek`) ve fare yan tuşlarını da destekleyen İleri/Geri gezinme.
* **Entegrasyonlar:**
  * **Discord Rich Presence:** Şarkı, sanatçı, kapak görseli ve çalma süresi.
  * **Last.fm:** *Şu An Çalıyor* güncellemeleri ve %50 veya 4 dakika eşiğinde, çevrimdışı kuyruk destekli scrobble.
  * **Sistem medya kontrolleri:** Windows medya aktarım denetimleri ve Linux MPRIS.
* **Güncelleme Denetleyicisi:** GitHub Releases üzerinden yeni sürümleri denetler ve uygulama içinden indirir. Linux'ta indirilen `.deb`, `.rpm` ve `.tar.gz` güncellemeleri uygulama içinden kurulur ve Nocturne ardından yeniden başlar.
* **10 Arayüz Dili:** Türkçe, English, Deutsch, Français, Español, Русский, Azərbaycanca, العربية, 日本語 ve 简体中文. Varsayılan olarak sistem dilini izler (desteklenmeyen dillerde İngilizce kullanılır).

### 🖥️ Platform Farkları

| | Windows | Linux |
| :--- | :--- | :--- |
| **Oynatma** | Gizli bir **WebView2** örneğinde Deezer web oynatıcısı (DRM'i yönetir) | Deezer oturumu için WebKitGTK; uygulama içinde yerel FLAC / MP3 çözme |
| **Ses çıkışı** | **WASAPI** Shared veya Exclusive | CPAL üzerinden ALSA aygıtları |
| **Exclusive mod** | Desteklenir, gerekirse Shared moda döner | Ayrı bir exclusive yol yoktur; Shared ile aynı akışı kullanır |
| **Çıkış biçimi** | Tanılama bilgisinde gösterilir | Örnekleme hızı (Otomatik, 44.1–192 kHz) ve bit derinliği (Otomatik, 16, 24, 32-bit float) seçilebilir; istek karşılanamazsa etkin biçim gösterilir |

### 📦 İndirme & Kurulum

Resmi derlemeler yalnızca [GitHub Releases](https://github.com/egehansimarikk/nocturne/releases) sayfasında yayınlanır. Kurulumdan sonra Nocturne'ü açın ve üst çubuktaki **Deezer Oturumu** butonundan giriş yapın.

#### Windows 10 / 11 (64-bit)

1. **`Nocturne-Setup-v0.2.5-win64.exe`** dosyasını indirin.
2. Kurulum sihirbazını çalıştırarak Nocturne'ü kurun veya güncelleyin.

**Microsoft Edge WebView2 Runtime** gereklidir (Windows 11'de ön yüklü gelir).

#### Linux (`x86_64`, `glibc` 2.39 veya üzeri)

Örneğin Ubuntu 24.04 bu şartı karşılar; Ubuntu 22.04 ve Debian 12 karşılamaz. Sürümünüzü `ldd --version` ile kontrol edebilirsiniz. Aşağıdaki komutları indirdiğiniz dosyanın bulunduğu klasörde çalıştırın.

> **v0.2.2 veya daha eskisinden geçiş:** `.deb` ve `.rpm` paketlerinin eski adı `nocturne` idi. Bunlardan birini kurduysanız yeni paketi kurmadan önce eskisini bir kez kaldırın (`sudo apt remove nocturne` veya `sudo dnf remove nocturne`); aksi halde iki paket de `/usr/bin/nocturne` dosyasını içerdiği için kurulum başarısız olur. Ayarlarınız ve önbelleğiniz korunur.
>
> Debian tabanlı depolarda ilgisiz bir `nocturne` paketi de vardır. `nocturne` paketini kaldırmadan önce hangisinin kurulu olduğunu `dpkg -s nocturne` (Debian tabanlı) veya `rpm -qi nocturne` (Fedora) ile kontrol edin; bizim paketimizde bakımcı veya paketleyici olarak `egehansimarikk` yazar. Program artık `nocturne-deezer` adıyla kurulduğu için ikisi çakışmaz.

**Debian / Ubuntu (`.deb`)**

```bash
sudo apt install ./nocturne-deezer_0.2.5_amd64.deb
```

**Fedora (`.rpm`)**

```bash
sudo dnf install ./nocturne-deezer-0.2.5-1.x86_64.rpm
```

**Diğer dağıtımlar (`.tar.gz`)**

Önce paket yöneticinizle çalışma zamanı kitaplıklarını kurun: GTK 3, WebKitGTK 4.1, libsoup 3, ALSA, libxkbcommon (X11 desteği dahil), libxcb, Wayland istemci ve EGL kitaplıkları ile GStreamer eklentileri. Ardından:

```bash
tar -xzf nocturne-linux-x86_64.tar.gz
cd nocturne-linux-x86_64
./install.sh            # geçerli kullanıcı (~/.local)
# ./install.sh --system # veya tüm kullanıcılar (/usr/local, sudo kullanır)
```

Kullanıcıya özel kurulum `nocturne-deezer` programını `~/.local/bin`, menü girdisini `~/.local/share/applications`, simgeyi `~/.local/share/icons` altına koyar. `sudo` gerektirmez ve tekrar çalıştırılması güvenlidir. `~/.local/bin` dizininin `PATH` içinde olduğundan emin olun.

**Değişmez (atomic) dağıtımlar (Kōon OS, Fedora Silverblue, Kinoite, Bazzite, SteamOS)**

`.tar.gz` arşivini ve `./install.sh` betiğini (`--system` olmadan) kullanın. Nocturne bu sistemleri tanır (`/run/ostree-booted` ya da `/etc/os-release` içinde `ID=koon-os`) ve bundan sonra kendini `.tar.gz` ile, tamamen `~/.local` içinde, `sudo` ve yeniden başlatma gerektirmeden günceller. Paketi katmanlamayı tercih ederseniz `.rpm` yalnızca `/usr/bin` ve `/usr/share` altına kurulduğu için `sudo rpm-ostree install ./nocturne-deezer-0.2.5-1.x86_64.rpm` çalışır. Katmanlanmış kopya `rpm-ostree upgrade` ile güncellenir; uygulama içi güncelleyici yalnızca bunu hatırlatır.

> **GStreamer:** WebKitGTK medya desteği için `base`, `good`, `bad`, `ugly` ve `libav` eklenti setlerini kurun. `.deb` ve `.rpm` paketleri eklentileri yalnızca *önerir* (`.rpm` sadece `base`, `good` ve `bad-free` setlerini listeler); kurulu olduklarını kontrol edin.

> **Linux'ta güncelleme:** Uygulama içi güncelleyici kurulumunuza uyan dosyayı indirir: Nocturne `dpkg`'de kayıtlıysa `.deb`, `rpm`'de kayıtlıysa `.rpm`, aksi halde `nocturne-linux-x86_64.tar.gz` (AppImage önce `.AppImage` arar). **Kur ve Yeniden Başlat** düğmesine tıkladığınızda Nocturne dosyayı kurar ve yeniden başlar: `.deb` dosyası `apt-get`, `.rpm` dosyası `dnf` (veya `rpm`) ile, parolanızı soran `pkexec` üzerinden kurulur. `.tar.gz` güncellemesi program dosyasını yerinde değiştirir ve yalnızca klasörüne yazılamıyorsa `pkexec` kullanır; paket yöneticinizin kurduğu bir kopyanın üzerine arşivden asla yazılmaz. AppImage gibi diğer dosyalar, kendiniz kurmanız için açılır. `~/.local/bin` içindeki bir kopya, yanında paket kurulu olsa da her zaman `.tar.gz` ile güncellenir.

**Kaldırma:** `sudo apt remove nocturne-deezer`, `sudo dnf remove nocturne-deezer` veya açtığınız arşivdeki `./uninstall.sh`. `~/.local/share/Nocturne` içindeki ayarlarınız ve önbelleğiniz silinmez.

### 🛠️ Kaynak Koddan Derleme (Kişisel Kullanım)

Tüm platformlarda [rustup.rs](https://rustup.rs/) üzerinden **kararlı Rust araç zinciri** (Linux için 1.92 veya üzeri) ve Git gerekir.

#### Windows gereksinimleri
* `stable-x86_64-pc-windows-msvc` araç zinciri.
* *"C++ ile masaüstü geliştirme (Desktop development with C++)"* iş yükü ve Windows 10/11 SDK içeren **Visual Studio Build Tools 2022**.
* **Microsoft Edge WebView2 Runtime**.

#### Linux gereksinimleri (Ubuntu 24.04 paket adları)

```bash
sudo apt install build-essential pkg-config cmake git \
  libgtk-3-dev libwebkit2gtk-4.1-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev \
  libasound2-dev libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev \
  libwayland-dev libfontconfig-dev libfreetype-dev \
  gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
  gstreamer1.0-plugins-bad gstreamer1.0-plugins-ugly gstreamer1.0-libav
```

#### Derleme ve çalıştırma

```bash
git clone https://github.com/egehansimarikk/nocturne.git
cd nocturne
cargo build --release --locked
cargo run --release --locked
```

Derlenen dosya Windows'ta `target/release/nocturne.exe`, Linux'ta `target/release/nocturne` konumunda oluşur.

### ⌨️ Klavye Kısayolları

| Kısayol | İşlev |
| :--- | :--- |
| `Ctrl + F` | Arama çubuğuna odaklan |
| `Ctrl + L` | Şarkı sözleri panelini aç / kapat |
| `Ctrl + V` / `C` / `X` | Aramada yapıştır, kopyala veya kes (yapıştırma yeni çalma listesi penceresinde de çalışır) |
| `Ctrl + Backspace` | Aramada önceki kelimeyi sil |
| `Space` | Oynat / Duraklat (yazı yazmıyorken) |
| `Ctrl + Sol / Sağ` | Önceki / Sonraki parça |
| `Alt + Sol / Sağ` | Görünüm geçmişinde Geri / İleri git |
| `M` | Sesi kapat / aç |
| `+` / `-` | Sesi artır / azalt |
| `Esc` | Açık pencereyi kapat veya aramadan çık |

### ❤️ Destek

Nocturne'ü beğendiyseniz geliştirilmesine Kreosus üzerinden destek olabilirsiniz:

[![Support on Kreosus](https://img.shields.io/badge/Support%20on-Kreosus-ff424d?style=for-the-badge&logo=ko-fi&logoColor=white)](https://kreosus.com/egehansimarikk)

### 📜 Lisans & Telif Hakkı

**Telif Hakkı © 2026 Egehan Şımarık (`egehansimarikk`). Tüm Hakları Saklıdır.**

Nocturne, **Nocturne Proprietary Source-Available License** (özel mülkiyet, kaynağı görülebilir lisans) altında dağıtılmaktadır:
* **İzin Verilenler:** Kaynak kodu görüntülemek ve yalnızca kendi kişisel bilgisayarınızda, özel ve ticari olmayan kullanım amacıyla yerel olarak derlemek (`cargo build`).
* **Yasak Olanlar:** Kaynak kodun veya derlenmiş çalıştırılabilir dosyaların, kurulum sihirbazlarının ya da paketlerin yeniden dağıtılması, yüklenmesi, barındırılması veya paylaşılması; değiştirilmiş çatalların (fork) yayınlanması ya da herhangi bir ticari kullanım.

Klonlamadan veya derlemeden önce [LICENSE.md](LICENSE.md) dosyasının tamamını okuyun.

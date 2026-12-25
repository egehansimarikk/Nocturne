# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Project

Nocturne is a native Deezer desktop client written in Rust (edition 2024) on top of GPUI (a pinned fork, `sonorahq/gpui`, at a fixed git rev in `Cargo.toml`). It targets Windows and Linux from one crate. It is free software under GPL-3.0-or-later (see `LICENSE`). Code comments, log messages and many UI string keys are in Turkish.

## Commands

```bash
cargo build                     # dev build (deps are built at opt-level 2, so dev runs are usable)
cargo run --release             # run optimized
cargo build --release --locked  # what CI runs (Windows release)
cargo test                      # all unit tests
cargo test parse_lrc            # run tests whose name matches a filter
cargo test --bin nocturne lyrics::tests::<name>   # one specific test
cargo clippy
cargo fmt
```

Tests exist only as inline `#[cfg(test)]` modules (in `main.rs`, `audio_cache.rs`, `audio_cache_key.rs`, `cover_cache.rs`, `output_recovery.rs`, `gapless.rs`, `lyrics.rs`, `integrations.rs`, `output_format.rs`, `progressive_stream.rs`, `native_player.rs`, `native_session.rs`, `audio_engine_linux.rs`, `webview_bridge_linux.rs`, among others). Some of them are Linux-only because their modules are. `native_player.rs` and `native_session.rs` are Windows code that is also compiled for tests, so their tests run on Linux.

Linux build deps: GTK 3, WebKitGTK 4.1 dev libraries, plus GStreamer plugins (base/good/bad/ugly/libav) at runtime. Windows needs the MSVC toolchain, the VS Build Tools C++ workload and the WebView2 runtime. `.cargo/config.toml` raises the main-thread stack to 8 MB on MSVC.

Packaging:
- `.github/workflows/release.yml` runs on a `v*` tag (or manual dispatch). `installer/check-version.sh` first requires the tag, `installer/nocturne.iss`, `Cargo.toml` and `Cargo.lock` to agree on the version. The release is published only if both platform builds succeed.
- Windows: Inno Setup installer from `installer/nocturne.iss`.
- Linux: `installer/linux/package.sh <version>` builds `.tar.gz`, `.deb` and `.rpm` (built on `ubuntu-24.04`, so glibc 2.39 or newer).
- The binary, `.desktop` file, icon, Wayland app_id and MPRIS DesktopEntry are all named `nocturne-deezer` (Debian has an unrelated `nocturne`). `.deb`/`.rpm` install only under `/usr/bin` and `/usr/share`, so the `.rpm` can be layered with `rpm-ostree`; `package.sh` checks this.
- `nocturne-linux-x86_64.tar.gz` is a self-installing user-space bundle: `nocturne-deezer`, a `nocturne` hardlink (only so v0.2.5 updaters, which extract just that member, keep working), `nocturne-deezer.desktop`, `nocturne-deezer.png`, an idempotent `install.sh` (`~/.local` by default, `--system` for `/usr/local`) and `uninstall.sh`. Keep the asset name and top folder: old updaters match them exactly.

## Architecture

### Platform split via `#[path]` modules
`main.rs` declares the same module name with a different source file per OS:
- `audio_engine` → `audio_engine.rs` (Windows) / `audio_engine_linux.rs` (Linux)
- `webview_bridge` → `webview_bridge.rs` (Windows) / `webview_bridge_linux.rs` (Linux)

Both variants must expose the same public API used by `main.rs` and `settings_modal.rs` (`DeezerEngine`, `EngineEvent`, `PlaybackState`, `AudioQuality`, `UserPlaylist`, `AudioEngine`, `AudioOutputDevice`, `AudioDiagnostics`, `OutputShareMode`, …). When you change a signature on one side, change the other side too, or fall back to `#[cfg]` at the call sites. Linux-only extras (`LinuxSampleRate`, `LinuxBitDepth`, and fields in `AppConfig`/`NocturneApp`) are gated with `#[cfg(target_os = "linux")]`. Linux-only modules: `linux_auth_window`, `linux_icon`, `mpris_linux` (MPRIS over zbus).

### The audio path is fundamentally different per OS
- **Shared:** `audio_core.rs` holds stream opening (`StreamInput`: network or cached copy), the decode/seek loop (`decode_loop` over the `DecodeTarget` trait), the resampler and `DspState`. `progressive_stream.rs`, `audio_cache.rs` and `gapless.rs` are also used by both platforms. Stripe decryption and its key derivation stay Linux-only.
- **Windows, native (default):** `native_session.rs` (`Router`, platform-neutral, tested on Linux) routes UI commands; `windows_playback.rs` connects it to the engine and the page. A track plays from the cache, or from a clear (`cipher: NONE`) stream that `windows_resolver.js` resolves; otherwise it falls back to WebView2 at the same position. `native_player.rs` is the lock-free player: one decoder thread per track, SPSC queues, and `Player::render`, which must never lock, allocate, free or do I/O (a counting allocator in its tests enforces this). `wasapi_native.rs` owns the device: event-driven loop, MMCSS, format negotiation, and reopening after device loss without dropping the `Deck`.
- **Windows, WebView2 (fallback, or forced with `NOCTURNE_PLAYBACK_BACKEND=webview`):** a hidden WebView2 instance (`webview2-com`) runs the real Deezer web player, which handles DRM. `audio_engine.rs` then captures that process's output with WASAPI *application loopback*, applies the 10-band biquad EQ, preamp, spatial DSP and a soft limiter, and renders to the chosen device (Shared monitor or Exclusive bridge). The worker retries in a loop and falls back from Exclusive to Shared when it fails.
- **Linux:** a WebKitGTK webview handles the Deezer session and API (`/get_url` for media URLs). `audio_engine_linux.rs` downloads the stream itself, decrypts it (Blowfish-CBC with a per-track key derived from MD5), decodes with symphonia (FLAC/MP3), resamples, applies the DSP, and plays through cpal. Sample rate and bit depth are user-selectable. Login runs in a separate GTK window (`linux_auth_window.rs`), and the ARL and cookies persist under the data dir in `WebViewLinux/`.

Linux self-update (`integrations.rs` picks the asset, `update_install.rs` installs it): on atomic systems (`/run/ostree-booted`, or `ID=koon-os` in `/etc/os-release`) and for any copy in `~/.local/bin`, only the `.tar.gz` is used. It updates the binary atomically and refreshes the `~/.local/share` desktop entry and icon, without sudo. A copy under `/usr` on an atomic system (layered with rpm-ostree) is never updated in-app. A legacy `~/.local/bin/nocturne` is moved to `nocturne-deezer` (by the updater, or once at startup).

Linux output hot-plug recovery: `output_recovery.rs` is the pure state machine (retry backoff, fallback to default, return to the preferred device), driven by `AudioEngine::service_output` from the bridge loop. Detect device presence from `/proc/asound/cards`, never from cpal enumeration: `output_devices()` opens each PCM and silently skips busy ones, including the one in use. PipeWire keeps a card busy while a `default` stream is routed to it and releases it about 5 s after the stream closes, which is why the supervisor may close the fallback once to reclaim the preferred device. cpal error callbacks must not change play/pause state.

Gapless playback (Linux details; Windows reuses `gapless.rs` through `native_session.rs`, and its audio thread promotes the staged `Deck` inside `Player::render`): `main.rs` owns the queue and reports the upcoming track every tick (`DeezerEngine::set_next_track`); `gapless.rs` (pure state machine, run by the bridge loop) decides when to resolve and stage it. The web resolver's `prefetch_track` path must not touch `targetTrackId`. The staged track has its own buffer in `RingBufferState`, and the cpal callback switches to it mid-loop (`next_frame`), so UI/MPRIS metadata advances only on the reported `TrackTransition`. Each decoder is identified by a generation and may push, seek or fail only for the slot that owns it; only the active decoder consumes `has_seek`. On Linux, and on Windows while native playback is active, the UI must not end tracks by position (`near_end` is only for WebView2): the engine sends `TrackAdvanced` or `TrackEnded`.

Linux audio cache and offline mode (`audio_cache.rs`, `audio_cache_key.rs`): entries are keyed by `(track_id, AudioFormat)` and stored as 64 KiB XChaCha20-Poly1305 frames. The progressive downloader tees its contiguous prefix into a `.part` file, which becomes an `.enc` entry only when the whole track has arrived. The bridge worker checks the cache before asking the web view to resolve a track. A `CachedTrack`/`CachedReader` pins its entry against eviction. The key lives in the Secret Service keyring or a `0600` file; if existing entries' key is unreachable, the cache is disabled for the session rather than re-keyed. Offline = the user's toggle or a failed connectivity probe. Cached entries only play within 14 days of the last online verification of the Deezer session (`last_verified_online_unix` in `index.json`, stamped on an authenticated session check or a resolved stream; a missing or future stamp counts as expired). The bridge asks the web view to re-verify (`verify_session`) when the stamp goes stale. On Windows the same cache serves native playback, with its key protected by DPAPI (`audio_cache.dpapi`). It is off by default (`audio_cache_enabled` in `config.json`) because the settings UI has no control for it, and there is no offline mode.

`spatial_audio.rs` and the biquad EQ design are shared by both engines.

### UI and event loop (`main.rs`, `settings_modal.rs`)
- `NocturneApp` is one large GPUI view that holds all app state. `settings_modal.rs` is a second `impl NocturneApp` block that renders the unified settings modal (theme, language, integrations, device/WASAPI/Linux output format, stream quality, spatial, EQ).
- A `cx.spawn` loop ticks every ~33 ms. On each tick it calls `engine.pump()`, drains `engine.rx` (`EngineEvent`s from the webview bridge) and `bg_rx` (`BgTaskResult`s from worker threads), then calls `cx.notify()` when something changed.
- Blocking work (Deezer public API search/browse via `reqwest::blocking`, cover-art loading, device scans) runs on `std::thread`s that send a `BgTaskResult` back over `bg_tx`. Follow this pattern for new background work instead of blocking the render.
- Navigation is a `BrowseRoute` history (`nav_history` / `nav_cursor`) that drives Back/Forward.
- `AppConfig` is persisted as JSON (`config.json` in the data dir) with a debounced save (`config_save_deadline`). New fields need `#[serde(default)]` so older configs still load.

### Other modules
- `integrations.rs`: Discord Rich Presence (IPC frames), Last.fm (signed API calls, auth flow, offline scrobble queue persisted to disk) and the GitHub Releases update checker (picks a platform-specific asset). Credentials resolve in this order: `credentials.json` in the data dir, then the compile-time `option_env!("NOCTURNE_DISCORD_APP_ID" | "NOCTURNE_LASTFM_API_KEY" | "NOCTURNE_LASTFM_SHARED_SECRET")`. Only the Discord application ID has a built-in default. There are no built-in Last.fm keys (the obfuscated fallbacks were removed): with neither source configured, Last.fm is unconfigured and stays inactive. CI passes the GitHub secrets `NOCTURNE_LASTFM_API_KEY` / `NOCTURNE_LASTFM_SHARED_SECRET`. On Windows, secrets on disk are protected with DPAPI.
- `cover_cache.rs`: the only path for cover art. `CoverCache::lookup(url)` never blocks: it returns a decoded `RenderImage` from the memory LRU (280 entries / 64 MB) or queues a load (disk LRU in `cache/covers`, 200 MB by mtime, then HTTP; one job per URL) and returns `None`, so the caller draws its placeholder. Workers send `BgTaskResult::CoverResolved` to trigger a repaint. Draw covers with `img(cover.image)`, never `img(path_or_url)`: GPUI's global asset cache never evicts. `render` must release evicted textures via `take_retired()` + `window.drop_image`.
- `lyrics.rs`: fetches lyrics from LRCLIB, parses LRC, finds the active line, caches to disk, and translates lyrics in parallel chunks.
- `i18n.rs`: `text(language, key)`. **The key is the Turkish source string**, and each entry maps to a fixed 10-element array in locale order (tr, en, de, fr, es, ru, az, ar, ja, zh). To add a UI string, add a match arm with all 10 translations. A missing key falls back to the key itself.
- `theme.rs`: `ThemeId` → `ThemePalette`.
- `icons.rs`: every asset is embedded at compile time. A new Lucide SVG must be both placed in `assets/icons/lucide/` **and** added to the `embed_lucide!` list in `NocturneAssets::load`. Fonts are embedded in `main()` with `include_bytes!`.
- App data (config, caches, sessions) lives under `dirs::data_local_dir()/Nocturne`.

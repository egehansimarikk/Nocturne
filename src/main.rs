#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
mod linux_icon;
mod spatial_audio;

// Windows'ta önbelleği yöneten arayüz (boyut, temizleme, çevrimdışı liste) yok.
#[cfg_attr(target_os = "windows", allow(dead_code))]
mod audio_cache;
mod audio_cache_key;
mod audio_core;
#[cfg(windows)]
mod audio_engine;
#[cfg(target_os = "linux")]
#[path = "audio_engine_linux.rs"]
mod audio_engine;
mod gapless;
#[cfg(target_os = "linux")]
mod linux_auth_window;
#[cfg(target_os = "linux")]
mod linux_deps;
#[cfg(target_os = "linux")]
mod mpris_linux;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod native_player;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod native_session;
#[cfg(target_os = "linux")]
mod output_recovery;
mod progressive_stream;
#[cfg(target_os = "linux")]
mod update_install;
#[cfg(target_os = "linux")]
mod window_chrome;

mod cover_cache;
mod i18n;
mod icons;
mod integrations;
mod lyrics;
mod output_format;
mod settings_modal;
mod theme;
mod ui;

#[cfg(windows)]
mod webview_bridge;
#[cfg(target_os = "linux")]
#[path = "webview_bridge_linux.rs"]
mod webview_bridge;

use audio_engine::{AudioDiagnostics, AudioEngine, AudioOutputDevice, OutputShareMode};
#[cfg(target_os = "linux")]
use audio_engine::{LinuxBitDepth, LinuxSampleRate};
use chrono::Timelike;
use cover_cache::CoverCache;
use gpui::{
    App, Bounds, Context, ElementId, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, NavigationDirection, ParentElement,
    Pixels, Render, Rgba, SharedString, Styled, TitlebarOptions, UniformListScrollHandle, Window,
    WindowBounds, WindowOptions, div, img, point, prelude::*, px, rgb, rgba, size, uniform_list,
};
use i18n::{LanguageSetting, text};
use icons::{NocturneAssets, lucide_icon};
use integrations::{DiscordRpcManager, LastFmManager, UpdateCheckState, UpdateChecker};
use lyrics::{LyricsManager, LyricsState, LyricsTranslationSnapshot, active_line_index};
use serde::{Deserialize, Serialize};
use settings_modal::SettingsTab;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use theme::{ThemeId, ThemePalette};
use webview_bridge::{AudioQuality, DeezerEngine, EngineEvent, PlaybackState, UserPlaylist};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RepeatMode {
    Off,
    All,
    One,
}

impl RepeatMode {
    fn next(self) -> Self {
        match self {
            RepeatMode::Off => RepeatMode::All,
            RepeatMode::All => RepeatMode::One,
            RepeatMode::One => RepeatMode::Off,
        }
    }

    fn icon_name(self) -> &'static str {
        match self {
            RepeatMode::One => "repeat-one",
            RepeatMode::Off | RepeatMode::All => "repeat",
        }
    }

    fn label(self, language: LanguageSetting) -> String {
        let value = match self {
            RepeatMode::Off => "Kapalı",
            RepeatMode::All => "Liste",
            RepeatMode::One => "Tek",
        };
        format!("{}: {}", text(language, "Tekrar"), text(language, value))
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppConfig {
    volume: f32,
    exclusive_mode: bool,
    #[serde(default)]
    selected_device_id: Option<String>,
    #[cfg(target_os = "linux")]
    #[serde(default)]
    linux_sample_rate: LinuxSampleRate,
    #[cfg(target_os = "linux")]
    #[serde(default)]
    linux_bit_depth: LinuxBitDepth,
    #[serde(default)]
    theme: ThemeId,
    eq_enabled: bool,
    eq_preset_name: String,
    eq_bands: [f32; 10],
    #[serde(default)]
    eq_preamp_db: f32,
    #[serde(default)]
    spatial_enabled: bool,
    #[serde(default)]
    spatial_mode: crate::spatial_audio::SpatialMode,
    #[serde(default)]
    language: LanguageSetting,
    #[serde(default)]
    audio_quality: AudioQuality,
    #[serde(default)]
    normalize_volume: bool,
    #[serde(default = "default_true")]
    discord_rpc_enabled: bool,
    #[serde(default = "default_true")]
    lastfm_enabled: bool,
    #[serde(default)]
    window_width: Option<f32>,
    #[serde(default)]
    window_height: Option<f32>,
    #[serde(default)]
    window_x: Option<f32>,
    #[serde(default)]
    window_y: Option<f32>,
    #[serde(default)]
    window_maximized: bool,
    /// Eksik GStreamer eklentisi uyarısı için "Bir daha gösterme" seçildi.
    #[cfg(target_os = "linux")]
    #[serde(default)]
    linux_deps_warning_suppressed: bool,
    /// Çalınan parçalar şifreli olarak diske kaydedilsin.
    #[serde(default = "default_audio_cache_enabled")]
    audio_cache_enabled: bool,
    #[serde(default = "default_audio_cache_limit_mb")]
    audio_cache_limit_mb: u32,
    /// Yalnızca önbellekteki parçalar çalınsın.
    #[cfg(target_os = "linux")]
    #[serde(default)]
    offline_mode: bool,
}

/// Windows ayarlarında önbelleği açıp kapatacak ya da silecek bir denetim henüz yok;
/// orada yalnızca `config.json`'da açıkça istenirse diske yazılır.
fn default_audio_cache_enabled() -> bool {
    cfg!(target_os = "linux")
}

fn default_audio_cache_limit_mb() -> u32 {
    audio_cache::DEFAULT_LIMIT_MB
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            volume: 1.0,
            exclusive_mode: false,
            selected_device_id: None,
            #[cfg(target_os = "linux")]
            linux_sample_rate: LinuxSampleRate::Auto,
            #[cfg(target_os = "linux")]
            linux_bit_depth: LinuxBitDepth::Auto,
            theme: ThemeId::Obsidian,
            eq_enabled: true,
            eq_preset_name: "Harman Over-Ear".to_string(),
            eq_bands: [3.2, 2.5, 0.8, -0.5, 0.0, 0.5, 1.5, 2.2, 1.8, 1.0],
            eq_preamp_db: 0.0,
            spatial_enabled: false,
            spatial_mode: crate::spatial_audio::SpatialMode::default(),
            language: LanguageSetting::System,
            audio_quality: AudioQuality::HiFi,
            normalize_volume: false,
            discord_rpc_enabled: true,
            lastfm_enabled: true,
            window_width: None,
            window_height: None,
            window_x: None,
            window_y: None,
            window_maximized: false,
            #[cfg(target_os = "linux")]
            linux_deps_warning_suppressed: false,
            audio_cache_enabled: default_audio_cache_enabled(),
            audio_cache_limit_mb: audio_cache::DEFAULT_LIMIT_MB,
            #[cfg(target_os = "linux")]
            offline_mode: false,
        }
    }
}

impl AppConfig {
    fn path() -> PathBuf {
        data_dir().join("config.json")
    }

    fn load() -> Self {
        let path = Self::path();
        if let Ok(raw) = fs::read_to_string(path)
            && let Ok(cfg) = serde_json::from_str::<Self>(&raw)
        {
            return cfg;
        }
        Self::default()
    }

    fn save(&self) {
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let target = Self::path();
            let tmp = target.with_extension("json.tmp");
            if fs::write(&tmp, &json).is_ok() {
                if fs::rename(&tmp, &target).is_err() {
                    let _ = fs::write(&target, &json);
                    let _ = fs::remove_file(&tmp);
                }
            } else {
                let _ = fs::write(&target, &json);
            }
        }
    }
}

const EQ_PREAMP_MIN: f32 = -12.0;
const EQ_PREAMP_MAX: f32 = 6.0;
const EQ_PREAMP_STEP: f32 = 0.5;
const SEARCH_HISTORY_LIMIT: usize = 8;
const NAV_HISTORY_LIMIT: usize = 30;
const PLAYLIST_VERIFY_TIMEOUT: Duration = Duration::from_secs(16);
const VOLUME_SLIDER_WIDTH: f32 = 92.0;
/// "Çalma listesine ekle" penceresindeki `uniform_list` satır yüksekliği.
const PICKER_ROW_H: f32 = 36.0;
const CONFIG_SAVE_DEBOUNCE: Duration = Duration::from_millis(400);

fn data_dir() -> PathBuf {
    let dir = dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Nocturne");
    let _ = fs::create_dir_all(&dir);
    dir
}

fn clamp_preamp_db(value: f32) -> f32 {
    let stepped = (value / EQ_PREAMP_STEP).round() * EQ_PREAMP_STEP;
    stepped.clamp(EQ_PREAMP_MIN, EQ_PREAMP_MAX)
}

/// Gösterilecek parça süresi. `engine_is_exact` değilse kuyruk bilgisi önceliklidir.
fn track_duration(engine: f64, queued: Option<f64>, engine_is_exact: bool) -> f64 {
    match queued.filter(|duration| *duration > 0.0) {
        Some(queued) if !engine_is_exact || engine <= 0.0 => queued,
        _ => engine,
    }
}

/// `current`'tan ileri ya da geri, çalınabilir ilk kuyruk konumu. `wrap` ile
/// sıranın diğer ucundan sürer; en son `current`'ın kendisi denenir.
fn step_playable(
    len: usize,
    current: usize,
    forward: bool,
    wrap: bool,
    playable: impl Fn(usize) -> bool,
) -> Option<usize> {
    if current >= len {
        return None;
    }
    let steps = match (wrap, forward) {
        (true, _) => len,
        (false, true) => len - 1 - current,
        (false, false) => current,
    };
    (1..=steps)
        .map(|k| {
            if forward {
                (current + k) % len
            } else {
                (current + len - k) % len
            }
        })
        .find(|&index| playable(index))
}

fn playback_time_visible_changed(previous: f64, next: f64) -> bool {
    (previous - next).abs() >= 0.15 || previous.floor() != next.floor()
}

#[cfg(test)]
mod playback_time_tests {
    use super::playback_time_visible_changed;

    #[test]
    fn exact_engine_duration_overrides_the_queued_duration() {
        use super::track_duration;
        // FALLBACK parça kuyruktakinden uzun ya da kısa olabilir.
        assert_eq!(track_duration(251.4, Some(240.0), true), 251.4);
        assert_eq!(track_duration(188.0, Some(240.0), true), 188.0);
        assert_eq!(track_duration(0.0, Some(240.0), true), 240.0);
        assert_eq!(track_duration(251.4, Some(240.0), false), 240.0);
        assert_eq!(track_duration(251.4, Some(0.0), false), 251.4);
        assert_eq!(track_duration(251.4, None, false), 251.4);
    }

    #[test]
    fn queue_steps_skip_unplayable_tracks() {
        use super::step_playable;
        let cached = |i: usize| i == 1 || i == 4;
        assert_eq!(step_playable(6, 1, true, false, cached), Some(4));
        assert_eq!(step_playable(6, 4, true, false, cached), None);
        assert_eq!(step_playable(6, 4, true, true, cached), Some(1));
        assert_eq!(step_playable(6, 4, false, false, cached), Some(1));
        assert_eq!(step_playable(6, 1, false, false, cached), None);
        assert_eq!(step_playable(6, 1, false, true, cached), Some(4));
        // Tek çalınabilir parça kendisiyse listede tekrar ona dönülür.
        assert_eq!(step_playable(3, 2, true, true, |i| i == 2), Some(2));
        assert_eq!(step_playable(3, 0, true, true, |_| false), None);
        assert_eq!(step_playable(0, 0, true, true, |_| true), None);
    }

    #[test]
    fn playback_time_only_marks_visible_changes_dirty() {
        assert!(!playback_time_visible_changed(12.1, 12.2));
        assert!(playback_time_visible_changed(12.1, 12.26));
        assert!(playback_time_visible_changed(12.99, 13.01));
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EqPreset {
    name: String,
    #[serde(default)]
    bands: [f32; 10],
    #[serde(default)]
    preamp_db: f32,
}

fn presets_path() -> PathBuf {
    data_dir().join("presets.json")
}

fn load_eq_presets() -> Vec<EqPreset> {
    fs::read_to_string(presets_path())
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<EqPreset>>(&raw).ok())
        .map(|presets| {
            presets
                .into_iter()
                .map(|mut preset| {
                    preset.name = preset.name.trim().to_string();
                    preset.bands = preset.bands.map(|gain| gain.clamp(-12.0, 12.0));
                    preset.preamp_db = clamp_preamp_db(preset.preamp_db);
                    preset
                })
                .filter(|preset| !preset.name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn save_eq_presets(presets: &[EqPreset]) {
    if let Ok(json) = serde_json::to_string_pretty(presets) {
        let _ = fs::write(presets_path(), json);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BrowseRoute {
    Home,
    Search {
        query: String,
    },
    Category {
        query: String,
        label: String,
    },
    LovedTracks,
    Playlist {
        id: u64,
        title: String,
    },
    Artist {
        id: u64,
        name: String,
    },
    Album {
        id: u64,
        title: String,
    },
    /// Diskteki şifreli kopyalar (çevrimdışı kitaplık).
    #[cfg(target_os = "linux")]
    CachedTracks,
}

#[derive(Debug, Clone, Copy)]
struct NavItemDef {
    id: &'static str,
    label: &'static str,
    query: &'static str,
    cat_title: &'static str,
}

static NAV_PHONK: NavItemDef = NavItemDef {
    id: "nav-phonk",
    label: "Drift Phonk",
    query: "Drift Phonk",
    cat_title: "Keşfet • Drift Phonk",
};

static NAV_CAUCASIAN: NavItemDef = NavItemDef {
    id: "nav-caucasian",
    label: "Caucasian & Russian",
    query: "Babek Mamedrzaev",
    cat_title: "Keşfet • Caucasian & Russian",
};

static NAV_DARKPOP: NavItemDef = NavItemDef {
    id: "nav-darkpop",
    label: "Dark Pop & Trap",
    query: "Dark Pop",
    cat_title: "Keşfet • Dark Pop & Trap",
};

static NAV_FLAC_TEST: NavItemDef = NavItemDef {
    id: "nav-flac-test",
    label: "Hi-Fi / Audiophile Test",
    query: "Daft Punk Random Access Memories",
    cat_title: "Hi-Fi / Audiophile Test",
};

static NAV_TR_RAP: NavItemDef = NavItemDef {
    id: "nav-tr-rap",
    label: "Türkçe Hip-Hop",
    query: "Türkçe Rap",
    cat_title: "Keşfet • Türkçe Hip-Hop",
};

fn search_history_path() -> PathBuf {
    data_dir().join("search_history.json")
}

fn load_search_history() -> Vec<String> {
    fs::read_to_string(search_history_path())
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .map(|mut items| {
            items.retain(|item| !item.trim().is_empty());
            items.truncate(SEARCH_HISTORY_LIMIT);
            items
        })
        .unwrap_or_default()
}

fn save_search_history(history: &[String]) {
    if let Ok(json) = serde_json::to_string_pretty(history) {
        let _ = fs::write(search_history_path(), json);
    }
}

#[derive(Debug, Clone, Deserialize)]
struct DeezerSearchResponse {
    #[serde(default)]
    data: Vec<DeezerTrackItem>,
    #[serde(default)]
    next: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct DeezerAlbumDetailResponse {
    #[serde(default)]
    title: String,
    #[serde(default)]
    cover_medium: String,
    #[serde(default)]
    tracks: Option<DeezerSearchResponse>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeezerTrackItem {
    pub id: u64,
    pub title: String,
    pub duration: u64,
    pub artist: DeezerArtistInfo,
    #[serde(default)]
    pub album: DeezerAlbumInfo,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeezerArtistInfo {
    #[serde(default)]
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DeezerAlbumInfo {
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub cover_medium: String,
    #[serde(default)]
    pub cover_small: String,
    #[serde(default)]
    pub cover: String,
}

impl DeezerAlbumInfo {
    pub fn best_cover_url(&self) -> &str {
        if !self.cover_medium.is_empty() {
            &self.cover_medium
        } else if !self.cover_small.is_empty() {
            &self.cover_small
        } else {
            &self.cover
        }
    }
}

pub enum BgTaskResult {
    SearchResults(Vec<DeezerTrackItem>),
    SearchPage(Vec<DeezerTrackItem>, Option<String>),
    HomeTracks(Vec<DeezerTrackItem>),
    HomePlaylistTracks(u64, Vec<DeezerTrackItem>),
    HomeGenreTracks(String, Vec<DeezerTrackItem>),
    HomeLovedTracks(Vec<DeezerTrackItem>),
    LovedTrackIds(Vec<u64>),
    CoverResolved,
    AudioDevices(Vec<AudioOutputDevice>),
    #[cfg(target_os = "linux")]
    LinuxDepsChecked(linux_deps::DepsReport),
    /// Kurulum sonucu ve ardından yapılan yeniden denetim.
    #[cfg(target_os = "linux")]
    LinuxDepsInstalled(
        Result<(), update_install::InstallError>,
        linux_deps::DepsReport,
    ),
}

/// Eksik GStreamer eklentisi şeridinin durumu.
#[cfg(target_os = "linux")]
#[derive(Debug, Default)]
struct LinuxDepsUi {
    /// Son denetim; `None` = henüz sonuç yok.
    report: Option<linux_deps::DepsReport>,
    installing: bool,
    error: Option<update_install::InstallError>,
    /// Bu oturum için kapatıldı.
    dismissed: bool,
    /// Kalıcı olarak kapatıldı (yapılandırmaya kaydedilir).
    suppressed: bool,
}

#[cfg(target_os = "linux")]
impl LinuxDepsUi {
    fn banner_visible(&self) -> bool {
        !self.dismissed
            && !self.suppressed
            && self
                .report
                .as_ref()
                .is_some_and(|report| !report.is_satisfied())
    }
}

pub struct NocturneApp {
    pub focus_handle: FocusHandle,
    last_window_bounds: Option<Bounds<Pixels>>,
    last_window_maximized: bool,
    pub engine: DeezerEngine,
    pub audio: Arc<AudioEngine>,
    pub discord_rpc: DiscordRpcManager,
    pub lastfm: LastFmManager,
    pub lyrics: LyricsManager,
    pub updater: UpdateChecker,
    pub lyrics_scroll_handle: gpui::ScrollHandle,
    home_scroll_handle: gpui::ScrollHandle,
    pub track_list_scroll_handle: UniformListScrollHandle,
    pub track_list_scrollbar_dragging: bool,
    pub scrollbar_drag_start_y: f32,
    pub queue_list_scroll_handle: UniformListScrollHandle,
    pub playlist_picker_scroll_handle: UniformListScrollHandle,
    pub last_scrolled_lyric_idx: Option<usize>,
    pub state: PlaybackState,
    last_notified_current_time: f64,
    pub bg_tx: Sender<BgTaskResult>,
    pub bg_rx: Receiver<BgTaskResult>,

    // Tema
    pub theme_id: ThemeId,

    // Arama & Katalog & Çalma Listeleri
    pub search_query: String,
    pub search_focused: bool,
    pub is_searching: bool,
    pub search_history: Vec<String>,
    pub next_page_url: Option<String>,
    pub loading_more: bool,
    pub tracks: Vec<DeezerTrackItem>,
    home_tracks: Vec<DeezerTrackItem>,
    home_tracks_loading: bool,
    autoplay_after_home_fetch: bool,
    autoplay_next_load: bool,
    autoplay_tracks_loaded: bool,
    pub user_playlists: Vec<UserPlaylist>,
    pub deezer_user_id: Option<u64>,
    pub selected_playlist_id: Option<u64>,
    pub playlist_picker_track: Option<u64>,
    pub new_playlist_open: bool,
    pub new_playlist_input: String,
    pub new_playlist_error: Option<String>,
    pub new_playlist_track: Option<u64>,
    pub pending_playlist_title: Option<String>,
    pub pending_playlist_since: Option<Instant>,
    pub delete_confirm_playlist: Option<(u64, Instant)>,
    pub action_notice: Option<(String, Instant)>,
    pub liked_track_ids: HashSet<u64>,
    pub loading_loved_tracks: bool,
    pub active_category: SharedString,

    // Görünüm Geçmişi (Geri / İleri Navigasyon)
    nav_history: Vec<BrowseRoute>,
    nav_cursor: usize,

    // Kapak Önbelleği (bellek + disk)
    covers: CoverCache,

    // Akıllı Sıra (Queue) & Otomatik Geçiş & Şarkı Sözleri
    pub queue: Vec<DeezerTrackItem>,
    pub queue_index: Option<usize>,
    pub target_track_id: u64,
    pub shuffle_enabled: bool,
    pub repeat_mode: RepeatMode,
    pub queue_drawer_open: bool,
    pub lyrics_drawer_open: bool,
    pub lyrics_translation_enabled: bool,
    pub last_track_advance: Instant,
    pub last_seek_at: Instant,
    pub startup_refresh_at: Option<Instant>,
    pub startup_refresh_stage: u8,
    pub pending_eq_reapply_until: Option<Instant>,
    pending_eq_reapply_last: Option<Instant>,

    // Görsel & Ses Durumu
    /// Oynatılan parçanın kapak adresi; görsel `covers` içinden okunur.
    pub cached_artwork_url: String,
    pub volume: f32,
    pub muted: bool,
    pub volume_before_mute: f32,
    pub volume_dragging: bool,
    /// Seek çubuğu sürüklenirken önizleme oranı (0..1); `None` = sürükleme yok.
    /// Sürükleme sırasında yalnızca görünüm güncellenir, arama bırakınca yapılır.
    pub seek_drag_ratio: Option<f32>,

    // Tek Birleşik Ayarlar Penceresi
    pub settings_modal_open: bool,
    pub settings_tab: SettingsTab,
    pub language: LanguageSetting,
    pub output_devices: Vec<AudioOutputDevice>,
    pub selected_device_id: Option<String>,
    #[cfg(target_os = "linux")]
    pub linux_sample_rate: LinuxSampleRate,
    #[cfg(target_os = "linux")]
    pub linux_bit_depth: LinuxBitDepth,
    pub share_mode: OutputShareMode,
    pub audio_diag: AudioDiagnostics,
    pub audio_quality: AudioQuality,
    pub normalize_volume: bool,
    pub eq_enabled: bool,
    pub eq_preset_name: SharedString,
    pub eq_bands: [f32; 10],
    pub eq_preamp_db: f32,
    pub eq_presets: Vec<EqPreset>,
    pub eq_preset_input: String,
    pub preset_name_focused: bool,
    pub login_window_open: bool,
    engine_ready: bool,
    config_save_deadline: Option<Instant>,
    lyrics_revision: u64,
    updater_state: UpdateCheckState,
    /// İstemci taraflı başlık çubuğunda basılı fare pencere taşımaya hazır.
    #[cfg(target_os = "linux")]
    titlebar_drag_armed: bool,
    #[cfg(target_os = "linux")]
    audio_diag_revision: u64,
    #[cfg(target_os = "linux")]
    linux_deps: LinuxDepsUi,
    pub audio_cache: Arc<audio_cache::AudioCache>,
    #[cfg(target_os = "linux")]
    audio_cache_revision: u64,
    #[cfg(target_os = "linux")]
    network_was_down: bool,
}

impl NocturneApp {
    fn new(
        cx: &mut Context<Self>,
        initial_window_bounds: Bounds<Pixels>,
        initial_window_maximized: bool,
    ) -> Self {
        let cfg = AppConfig::load();
        let init_preamp = clamp_preamp_db(cfg.eq_preamp_db);
        let init_vol = cfg.volume.clamp(0.0, 1.0);

        #[cfg(windows)]
        let initial_mode = OutputShareMode::Shared;
        #[cfg(target_os = "linux")]
        let initial_mode = if cfg.exclusive_mode {
            OutputShareMode::Exclusive
        } else {
            OutputShareMode::Shared
        };

        let audio_cache = Self::open_audio_cache(&cfg);

        #[cfg(windows)]
        let (engine, audio) = {
            let audio = Arc::new(AudioEngine::start(
                initial_mode,
                cfg.eq_enabled,
                cfg.eq_bands,
                init_preamp,
                cfg.selected_device_id.clone(),
            ));
            audio.set_spatial(cfg.spatial_enabled, cfg.spatial_mode);
            let engine = DeezerEngine::spawn_with_eq(
                audio.clone(),
                cfg.eq_enabled,
                cfg.eq_bands,
                init_preamp,
                initial_mode == OutputShareMode::Shared,
                init_vol,
                cfg.audio_quality,
                cfg.normalize_volume,
                Arc::clone(&audio_cache),
            );
            (engine, audio)
        };

        #[cfg(target_os = "linux")]
        let (initial_sample_rate, initial_bit_depth) = if cfg.audio_quality == AudioQuality::Master
            && cfg.linux_sample_rate == LinuxSampleRate::Auto
            && cfg.linux_bit_depth == LinuxBitDepth::Auto
        {
            (LinuxSampleRate::Hz192000, LinuxBitDepth::Bit24)
        } else {
            (cfg.linux_sample_rate, cfg.linux_bit_depth)
        };

        #[cfg(target_os = "linux")]
        let (engine, audio) = {
            let engine = DeezerEngine::spawn_with_eq(
                cfg.eq_enabled,
                cfg.eq_bands,
                init_preamp,
                false,
                init_vol,
                cfg.audio_quality,
                cfg.normalize_volume,
                Arc::clone(&audio_cache),
            );
            let audio = engine.audio_engine();
            if cfg.selected_device_id.is_some() {
                audio.set_output_device(cfg.selected_device_id.clone());
            }
            audio.set_output_format(initial_sample_rate, initial_bit_depth);
            audio.set_mode(initial_mode);
            audio.set_eq(cfg.eq_enabled, cfg.eq_bands, init_preamp);
            audio.set_spatial(cfg.spatial_enabled, cfg.spatial_mode);
            (engine, audio)
        };

        let discord_rpc = DiscordRpcManager::new(cfg.discord_rpc_enabled);
        let lastfm = LastFmManager::new();
        lastfm.set_enabled(cfg.lastfm_enabled);
        let lyrics = LyricsManager::new();
        let updater = UpdateChecker::new();
        updater.check_in_background(Duration::from_secs(3));
        let updater_state = updater.state();

        let (bg_tx, bg_rx) = mpsc::channel();
        let cover_tx = bg_tx.clone();
        let covers = CoverCache::new(data_dir().join("cache").join("covers"), move |_| {
            let _ = cover_tx.send(BgTaskResult::CoverResolved);
        });

        let initial_category = text(cfg.language, "Ana Sayfa");
        let initial_route = BrowseRoute::Home;

        Self::spawn_home_tracks(bg_tx.clone());
        Self::spawn_device_scan(bg_tx.clone());
        // Uyarı kalıcı olarak kapatıldıysa denetim de yapılmaz.
        #[cfg(target_os = "linux")]
        if !cfg.linux_deps_warning_suppressed {
            Self::spawn_linux_deps_check(bg_tx.clone());
        }
        thread::spawn(|| cover_cache::remove_legacy_cache(&data_dir().join("ArtworkCache")));

        let init_bands = cfg.eq_bands;
        let init_eq_enabled = cfg.eq_enabled;

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(33))
                    .await;

                let ok = this.update(cx, |app, cx| {
                    let mut should_notify = false;
                    app.engine.pump();

                    while let Ok(evt) = app.engine.rx.try_recv() {
                        match evt {
                            EngineEvent::State(st) => {
                                let mut state_changed = false;
                                let matches_target = if app.target_track_id == 0 {
                                    st.is_playing && !st.title.is_empty()
                                } else {
                                    st.track_id == app.target_track_id
                                        || (st.track_id == 0
                                            && app.last_track_advance.elapsed()
                                                > Duration::from_secs(3))
                                };

                                // Linux motoru akış çözümlenirken de duraklatma durumunu
                                // bildirir; düğme basışı hemen yansısın.
                                #[cfg(target_os = "linux")]
                                if st.pending_switch
                                    && app.target_track_id != 0
                                    && st.track_id == app.target_track_id
                                {
                                    state_changed |= app.state.is_playing != st.is_playing;
                                    app.state.is_playing = st.is_playing;
                                }

                                if !st.pending_switch && matches_target {
                                    let track_changed =
                                        st.track_id > 0 && st.track_id != app.state.track_id;
                                    let started_playing = st.is_playing && !app.state.is_playing;
                                    if track_changed {
                                        app.last_scrolled_lyric_idx = None;
                                        app.cached_artwork_url.clear();
                                    }

                                    if st.track_id > 0 {
                                        state_changed |= app.state.track_id != st.track_id;
                                        app.state.track_id = st.track_id;
                                    }
                                    if !st.title.is_empty() {
                                        state_changed |= app.state.title != st.title;
                                        app.state.title = st.title;
                                    }
                                    if !st.artist.is_empty() {
                                        state_changed |= app.state.artist != st.artist;
                                        app.state.artist = st.artist;
                                    }

                                    if !st.artwork.is_empty()
                                        && st.artwork != app.cached_artwork_url
                                    {
                                        state_changed = true;
                                        app.cached_artwork_url = st.artwork.clone();
                                    }

                                    if st.duration > 0.0 {
                                        let queued = app
                                            .queue
                                            .iter()
                                            .find(|track| track.id == st.track_id)
                                            .map(|track| track.duration as f64);
                                        // Linux motoru süreyi çaldığı akıştan okur;
                                        // FALLBACK parçanın uzunluğu farklı olabilir.
                                        let duration = track_duration(
                                            st.duration,
                                            queued,
                                            cfg!(target_os = "linux"),
                                        );
                                        state_changed |= app.state.duration != duration;
                                        app.state.duration = duration;
                                    }

                                    let seek_settled =
                                        app.last_seek_at.elapsed() > Duration::from_millis(650);

                                    if seek_settled {
                                        state_changed |= playback_time_visible_changed(
                                            app.last_notified_current_time,
                                            st.current_time,
                                        );
                                        app.state.current_time = st.current_time;
                                    }

                                    if track_changed || started_playing {
                                        app.sync_eq_live();
                                        app.engine.set_volume(if app.muted {
                                            0.0
                                        } else {
                                            app.volume
                                        });
                                        app.engine.send_command("eq_now");
                                        app.audio.notify_playback_started();
                                        app.pending_eq_reapply_until =
                                            Some(Instant::now() + Duration::from_secs(4));
                                        app.pending_eq_reapply_last = Some(Instant::now());
                                    }
                                    state_changed |= app.state.is_playing != st.is_playing;
                                    app.state.is_playing = st.is_playing;

                                    if !app.state.title.is_empty() && !app.state.artist.is_empty() {
                                        app.lyrics.fetch_for_track(
                                            &app.state.title,
                                            &app.state.artist,
                                            app.state.duration,
                                        );
                                    }

                                    let active_artwork = if !st.artwork.is_empty() {
                                        st.artwork.as_str()
                                    } else {
                                        app.cached_artwork_url.as_str()
                                    };
                                    app.discord_rpc.on_playback_state(
                                        app.state.track_id,
                                        &app.state.title,
                                        &app.state.artist,
                                        active_artwork,
                                        app.state.current_time,
                                        app.state.duration,
                                        app.state.is_playing,
                                        st.pending_switch,
                                    );
                                    app.lastfm.on_playback_state(
                                        app.state.track_id,
                                        &app.state.title,
                                        &app.state.artist,
                                        app.state.duration,
                                        app.state.is_playing,
                                        st.pending_switch,
                                    );

                                    // Linux'ta parça sonunu motor bildirir (`TrackEnded` ya
                                    // da `TrackAdvanced`); erken ilerlemek sonu keser ve
                                    // kesintisiz geçişi bozar.
                                    #[cfg(target_os = "linux")]
                                    let ends_by_position = false;
                                    #[cfg(target_os = "windows")]
                                    let ends_by_position = !st.native;
                                    let near_end = ends_by_position
                                        && seek_settled
                                        && app.state.duration > 3.0
                                        && st.current_time >= app.state.duration - 0.45;
                                    let ended_stopped = ends_by_position
                                        && seek_settled
                                        && app.state.duration > 3.0
                                        && !st.is_playing
                                        && st.current_time >= app.state.duration - 1.2;

                                    if (near_end || ended_stopped)
                                        && app.last_track_advance.elapsed() > Duration::from_secs(2)
                                    {
                                        app.handle_track_ended();
                                        state_changed = true;
                                    }
                                }
                                state_changed |= app.state.volume != st.volume;
                                app.state.volume = st.volume;
                                should_notify |= state_changed;
                            }
                            EngineEvent::EqApplied(applied) => {
                                app.audio.set_web_eq_applied(applied);
                                if applied {
                                    app.pending_eq_reapply_until = None;
                                    app.pending_eq_reapply_last = None;
                                }
                            }
                            EngineEvent::QualityApplied(_) => {}
                            EngineEvent::Spectrum(_) => {}
                            EngineEvent::TrackEnded => {
                                if app.last_track_advance.elapsed() > Duration::from_secs(2) {
                                    app.handle_track_ended();
                                    should_notify = true;
                                }
                            }
                            EngineEvent::TrackAdvanced {
                                track_id,
                                play_sequence,
                            } => {
                                if app.engine.is_current_play_sequence(play_sequence) {
                                    app.apply_gapless_advance(track_id);
                                    should_notify = true;
                                }
                            }
                            #[cfg(target_os = "linux")]
                            EngineEvent::PreviousTrack => {
                                app.play_prev();
                                should_notify = true;
                            }
                            EngineEvent::Playlists(lists) => {
                                if !lists.is_empty() {
                                    app.user_playlists = lists;
                                    should_notify = true;
                                }
                                app.verify_pending_playlist();
                            }
                            EngineEvent::UserId(uid) => {
                                if uid > 0 && app.deezer_user_id != Some(uid) {
                                    app.deezer_user_id = Some(uid);
                                    should_notify = true;
                                    Self::spawn_loved_track_ids(uid, app.bg_tx.clone());
                                    #[cfg(target_os = "linux")]
                                    app.engine.refresh_playlists();
                                }
                                should_notify |= app.login_window_open;
                                app.login_window_open = false;
                            }
                            EngineEvent::LoginWindowClosed => {
                                should_notify |= app.login_window_open;
                                app.login_window_open = false;
                            }
                            EngineEvent::ActionResult {
                                success,
                                message,
                                kind,
                                track_id,
                                playlist_id,
                            } => {
                                should_notify = true;
                                if success && kind == "favorite" && track_id > 0 {
                                    app.liked_track_ids.insert(track_id);
                                } else if success && kind == "unfavorite" && track_id > 0 {
                                    app.liked_track_ids.remove(&track_id);
                                    if app
                                        .active_category
                                        .as_ref()
                                        .starts_with(&text(app.language, "Beğenilen Şarkılar"))
                                    {
                                        app.tracks.retain(|t| t.id != track_id);
                                    }
                                } else if success
                                    && kind == "playlist_track_removed"
                                    && track_id > 0
                                {
                                    if app.selected_playlist_id == Some(playlist_id) {
                                        app.tracks.retain(|t| t.id != track_id);
                                    }
                                    if let Some(pl) = app
                                        .user_playlists
                                        .iter_mut()
                                        .find(|pl| pl.id == playlist_id)
                                    {
                                        pl.nb_tracks = pl.nb_tracks.saturating_sub(1);
                                    }
                                }
                                if kind == "playlist_created" {
                                    app.new_playlist_open = false;
                                    app.new_playlist_input.clear();
                                    app.new_playlist_error = None;
                                    app.new_playlist_track = None;
                                    app.pending_playlist_title = None;
                                    app.pending_playlist_since = None;
                                } else if kind == "playlist_create_error" {
                                    app.pending_playlist_since.get_or_insert_with(Instant::now);
                                    app.new_playlist_error = Some(text(app.language, &message));
                                } else if kind == "playlist_deleted" {
                                    app.delete_confirm_playlist = None;
                                    if success {
                                        app.user_playlists.retain(|pl| pl.id != track_id);
                                        if app.selected_playlist_id == Some(track_id) {
                                            app.selected_playlist_id = None;
                                            app.loading_loved_tracks = false;
                                            app.is_searching = false;
                                            app.tracks.clear();
                                            app.active_category =
                                                text(app.language, "Çalma Listeleri").into();
                                        }
                                    }
                                }
                                if kind != "playlist_create_error" {
                                    let shown_message = if success {
                                        match kind.as_str() {
                                            "favorite" => {
                                                text(app.language, "Şarkı beğenilenlere eklendi.")
                                            }
                                            "unfavorite" => text(
                                                app.language,
                                                "Şarkı beğenilenlerden çıkarıldı.",
                                            ),
                                            "playlist_created" => {
                                                text(app.language, "Çalma listesi oluşturuldu.")
                                            }
                                            "playlist_deleted" => {
                                                text(app.language, "Çalma listesi silindi.")
                                            }
                                            "playlist_track_removed" => text(
                                                app.language,
                                                "Şarkı çalma listesinden çıkarıldı.",
                                            ),
                                            _ => {
                                                text(app.language, "Şarkı çalma listesine eklendi.")
                                            }
                                        }
                                    } else {
                                        let localized_err = text(app.language, &message);
                                        format!("{} {localized_err}", text(app.language, "Hata:"))
                                    };
                                    app.action_notice = Some((shown_message, Instant::now()));
                                }
                                if success {
                                    app.engine.refresh_playlists();
                                }
                            }
                            EngineEvent::Ready => {
                                should_notify = true;
                                app.engine_ready = true;
                                app.engine.refresh_playlists();
                                app.sync_eq_live();
                                app.engine
                                    .set_volume(if app.muted { 0.0 } else { app.volume });
                                app.engine
                                    .set_audio_quality(app.audio_quality, app.normalize_volume);
                                if app.autoplay_after_home_fetch && app.autoplay_tracks_loaded {
                                    if app.start_home_shuffle() {
                                        app.autoplay_after_home_fetch = false;
                                        app.autoplay_tracks_loaded = false;
                                    } else if !app.home_tracks_loading && app.tracks.is_empty() {
                                        app.autoplay_after_home_fetch = false;
                                        app.autoplay_tracks_loaded = false;
                                        app.action_notice = Some((
                                            text(
                                                app.language,
                                                "Öneriler şu anda yüklenemedi.",
                                            ),
                                            Instant::now(),
                                        ));
                                    }
                                } else if app.autoplay_next_load
                                    && app.autoplay_tracks_loaded
                                    && !app.tracks.is_empty()
                                {
                                    app.start_from_current_list(0, false);
                                    app.autoplay_next_load = false;
                                    app.autoplay_tracks_loaded = false;
                                }
                                app.startup_refresh_stage = 0;
                                app.startup_refresh_at =
                                    Some(Instant::now() + Duration::from_millis(250));
                            }
                        }
                    }

                    #[cfg(target_os = "linux")]
                    {
                        should_notify |= app.sync_audio_cache();
                    }

                    // Atlama, sıra, karışık ya da tekrar değişimi adayı değiştirir;
                    // motor eski hazırlığı o zaman atar.
                    app.engine.set_next_track(app.gapless_next_track());

                    while let Ok(res) = app.bg_rx.try_recv() {
                        match res {
                            BgTaskResult::SearchResults(items) => {
                                should_notify = true;
                                if app.loading_loved_tracks {
                                    app.liked_track_ids
                                        .extend(items.iter().map(|track| track.id));
                                    app.loading_loved_tracks = false;
                                }
                                app.tracks = items;
                                app.is_searching = false;
                                app.next_page_url = None;
                                app.loading_more = false;
                            }
                            BgTaskResult::SearchPage(items, next) => {
                                should_notify = true;
                                if app.loading_more {
                                    Self::push_unique_tracks(&mut app.tracks, items);
                                } else {
                                    app.tracks.clear();
                                    Self::push_unique_tracks(&mut app.tracks, items);
                                    app.is_searching = false;
                                }
                                app.loading_more = false;
                                app.next_page_url = next;
                            }
                            BgTaskResult::HomeTracks(items) => {
                                app.prefetch_covers(&items);
                                app.home_tracks = items;
                                app.home_tracks_loading = false;
                                if app.autoplay_after_home_fetch {
                                    app.autoplay_tracks_loaded = true;
                                    if !app.home_tracks.is_empty() && app.engine_ready {
                                        app.start_home_shuffle();
                                        app.autoplay_after_home_fetch = false;
                                        app.autoplay_tracks_loaded = false;
                                    } else if app.home_tracks.is_empty()
                                        && !app.user_playlists.is_empty()
                                    {
                                        if let Some(playlist) = app.user_playlists.first().cloned() {
                                            app.open_home_playlist(&playlist, false);
                                        }
                                    } else if app.home_tracks.is_empty() {
                                        app.autoplay_after_home_fetch = false;
                                        app.autoplay_tracks_loaded = false;
                                        app.action_notice = Some((
                                            text(
                                                app.language,
                                                "Öneriler şu anda yüklenemedi.",
                                            ),
                                            Instant::now(),
                                        ));
                                    }
                                }
                                should_notify = true;
                            }
                            BgTaskResult::HomePlaylistTracks(playlist_id, items) => {
                                let route_matches = matches!(
                                    app.nav_history.get(app.nav_cursor),
                                    Some(BrowseRoute::Playlist { id, .. }) if *id == playlist_id
                                );
                                if route_matches {
                                    app.tracks = items;
                                    app.is_searching = false;
                                    app.next_page_url = None;
                                    app.autoplay_tracks_loaded = true;
                                    if !app.tracks.is_empty() {
                                        if app.autoplay_after_home_fetch && app.engine_ready {
                                            app.start_from_current_list(0, true);
                                            app.autoplay_after_home_fetch = false;
                                            app.autoplay_tracks_loaded = false;
                                        } else if app.autoplay_next_load && app.engine_ready {
                                            app.start_from_current_list(0, false);
                                            app.autoplay_next_load = false;
                                            app.autoplay_tracks_loaded = false;
                                        }
                                    } else if app.autoplay_after_home_fetch || app.autoplay_next_load {
                                        app.autoplay_after_home_fetch = false;
                                        app.autoplay_next_load = false;
                                        app.autoplay_tracks_loaded = false;
                                        app.action_notice = Some((
                                            text(app.language, "Bu listede çalınacak parça bulunamadı."),
                                            Instant::now(),
                                        ));
                                    }
                                    should_notify = true;
                                }
                            }
                            BgTaskResult::HomeGenreTracks(query, items) => {
                                let route_matches = matches!(
                                    app.nav_history.get(app.nav_cursor),
                                    Some(BrowseRoute::Category { query: active, .. }) if active == &query
                                );
                                if route_matches {
                                    app.tracks = items;
                                    app.is_searching = false;
                                    app.next_page_url = None;
                                    app.autoplay_tracks_loaded = true;
                                    if !app.tracks.is_empty() {
                                        if app.autoplay_next_load && app.engine_ready {
                                            app.start_from_current_list(0, false);
                                            app.autoplay_next_load = false;
                                            app.autoplay_tracks_loaded = false;
                                        }
                                    } else if app.autoplay_next_load {
                                        app.autoplay_next_load = false;
                                        app.autoplay_tracks_loaded = false;
                                        app.action_notice = Some((
                                            text(app.language, "Öneriler şu anda yüklenemedi."),
                                            Instant::now(),
                                        ));
                                    }
                                    should_notify = true;
                                }
                            }
                            BgTaskResult::HomeLovedTracks(items) => {
                                let route_matches = matches!(
                                    app.nav_history.get(app.nav_cursor),
                                    Some(BrowseRoute::LovedTracks)
                                );
                                if route_matches {
                                    app.tracks = items;
                                    app.is_searching = false;
                                    app.loading_loved_tracks = false;
                                    app.next_page_url = None;
                                    app.autoplay_tracks_loaded = true;
                                    if !app.tracks.is_empty() {
                                        if app.autoplay_next_load && app.engine_ready {
                                            app.start_from_current_list(0, false);
                                            app.autoplay_next_load = false;
                                            app.autoplay_tracks_loaded = false;
                                        }
                                    } else if app.autoplay_next_load {
                                        app.autoplay_next_load = false;
                                        app.autoplay_tracks_loaded = false;
                                        app.action_notice = Some((
                                            text(app.language, "Beğenilen şarkı bulunamadı."),
                                            Instant::now(),
                                        ));
                                    }
                                    should_notify = true;
                                }
                            }
                            BgTaskResult::LovedTrackIds(ids) => {
                                app.liked_track_ids.extend(ids);
                                should_notify = true;
                            }
                            BgTaskResult::CoverResolved => {
                                should_notify = true;
                            }
                            BgTaskResult::AudioDevices(mut devs) => {
                                // Kayıtlı seçim artık listede gösterilmeyen bir aygıtsa
                                // (ör. eski ayardaki ham "hw:" girdisi) yine de görünür
                                // kalsın: hangi aygıtın etkin olduğu belli olur ve
                                // kullanıcı başka birine geçebilir.
                                if let Some(selected) = app.selected_device_id.as_ref()
                                    && !devs.iter().any(|d| &d.id == selected)
                                {
                                    devs.push(AudioOutputDevice {
                                        id: selected.clone(),
                                        name: selected.clone(),
                                        is_default: false,
                                    });
                                }
                                app.output_devices = devs;
                                should_notify = true;
                            }
                            #[cfg(target_os = "linux")]
                            BgTaskResult::LinuxDepsChecked(report) => {
                                if !report.is_satisfied() {
                                    eprintln!(
                                        "[Nocturne Linux] Eksik GStreamer bileşenleri: {}",
                                        report.missing_summary()
                                    );
                                }
                                app.linux_deps.report = Some(report);
                                should_notify = true;
                            }
                            #[cfg(target_os = "linux")]
                            BgTaskResult::LinuxDepsInstalled(result, report) => {
                                app.finish_linux_deps_install(result, report);
                                should_notify = true;
                            }
                        }
                    }

                    if app
                        .action_notice
                        .as_ref()
                        .is_some_and(|(_, created)| created.elapsed() > Duration::from_secs(4))
                    {
                        app.action_notice = None;
                        should_notify = true;
                    }

                    let pending_playlist_before = app.pending_playlist_since;
                    app.check_pending_playlist_timeout();
                    should_notify |= pending_playlist_before != app.pending_playlist_since;

                    if app
                        .delete_confirm_playlist
                        .is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(4))
                    {
                        app.delete_confirm_playlist = None;
                        should_notify = true;
                    }

                    if app
                        .startup_refresh_at
                        .is_some_and(|at| Instant::now() >= at)
                    {
                        let session_ready = app.deezer_user_id.is_some();
                        let playlists_ready = !app.user_playlists.is_empty();
                        let attempts_exhausted = app.startup_refresh_stage >= 16;

                        app.engine.refresh_playlists();

                        if (session_ready && playlists_ready) || attempts_exhausted {
                            app.startup_refresh_at = None;
                        } else {
                            app.startup_refresh_stage = app.startup_refresh_stage.saturating_add(1);
                            let delay_ms = if session_ready {
                                2500
                            } else if app.startup_refresh_stage <= 8 {
                                400
                            } else {
                                1200
                            };
                            app.startup_refresh_at =
                                Some(Instant::now() + Duration::from_millis(delay_ms));
                        }
                    }

                    if let Some(until) = app.pending_eq_reapply_until {
                        let now = Instant::now();
                        if now <= until {
                            if app.state.is_playing
                                && app.pending_eq_reapply_last.is_none_or(|last| {
                                    now.duration_since(last) >= Duration::from_millis(250)
                                })
                            {
                                app.sync_eq_live();
                                app.engine.send_command("eq_now");
                                app.pending_eq_reapply_last = Some(now);
                            }
                        } else {
                            app.pending_eq_reapply_until = None;
                            app.pending_eq_reapply_last = None;
                        }
                    }

                    #[cfg(target_os = "linux")]
                    if let Some((revision, audio_diag)) = app
                        .audio
                        .get_diagnostics_if_changed(app.audio_diag_revision)
                    {
                        if audio_diag.active_mode != app.audio_diag.active_mode {
                            app.sync_eq_live();
                        }
                        // Tak-çıkar ya da yedeğe geçiş: aygıt listesi de güncellensin.
                        if audio_diag.device_generation != app.audio_diag.device_generation
                            || audio_diag.active_device_name != app.audio_diag.active_device_name
                        {
                            Self::spawn_device_scan(app.bg_tx.clone());
                        }
                        should_notify |= audio_diag != app.audio_diag;
                        app.audio_diag = audio_diag;
                        app.audio_diag_revision = revision;
                        app.share_mode = app.audio_diag.active_mode;
                    }

                    #[cfg(windows)]
                    {
                        let audio_diag = app.audio.get_diagnostics();
                        let changed = audio_diag.badge != app.audio_diag.badge
                            || audio_diag.active_device_name != app.audio_diag.active_device_name
                            || audio_diag.active_mode != app.audio_diag.active_mode
                            || audio_diag.exclusive_verified != app.audio_diag.exclusive_verified
                            || audio_diag.sample_rate != app.audio_diag.sample_rate
                            || audio_diag.bit_depth != app.audio_diag.bit_depth
                            || audio_diag.format_label != app.audio_diag.format_label
                            || audio_diag.channels != app.audio_diag.channels
                            || audio_diag.eq_active != app.audio_diag.eq_active
                            || audio_diag.status_detail != app.audio_diag.status_detail;
                        if changed {
                            app.audio_diag = audio_diag;
                            should_notify = true;
                        }
                        app.share_mode = app.audio_diag.active_mode;
                    }

                    let lyrics_revision = app.lyrics.revision();
                    if lyrics_revision != app.lyrics_revision {
                        app.lyrics_revision = lyrics_revision;
                        should_notify = true;
                        app.ensure_lyrics_translation();
                    }

                    let updater_state = app.updater.state();
                    if updater_state != app.updater_state {
                        if matches!(
                            &updater_state,
                            UpdateCheckState::Error(message)
                                if message.starts_with("İndirme başarısız:")
                        ) {
                            let notice = match &updater_state {
                                UpdateCheckState::Error(message)
                                    if message.contains("sürüm sayfası açılamadı") =>
                                {
                                    text(
                                        app.language,
                                        "İndirme başarısız; sürüm sayfası açılamadı.",
                                    )
                                }
                                _ => text(
                                    app.language,
                                    "İndirme başarısız; sürüm sayfası açıldı.",
                                ),
                            };
                            app.action_notice = Some((
                                notice,
                                Instant::now(),
                            ));
                        }
                        #[cfg(target_os = "linux")]
                        if let UpdateCheckState::InstallFailed { error, .. } = &updater_state {
                            app.action_notice =
                                Some((app.install_error_message(error), Instant::now()));
                        }
                        app.updater_state = updater_state;
                        should_notify = true;
                        #[cfg(target_os = "linux")]
                        if let UpdateCheckState::Installed { restart_path, .. } =
                            &app.updater_state
                        {
                            app.restart_after_update(restart_path.clone(), cx);
                        }
                    }

                    if app
                        .config_save_deadline
                        .is_some_and(|deadline| Instant::now() >= deadline)
                    {
                        app.config_save_deadline = None;
                        app.persist_config();
                    }

                    if should_notify {
                        app.last_notified_current_time = app.state.current_time;
                        cx.notify();
                    }
                });

                if ok.is_err() {
                    break;
                }
            }
        })
        .detach();

        Self {
            focus_handle: cx.focus_handle(),
            last_window_bounds: Some(initial_window_bounds),
            last_window_maximized: initial_window_maximized,
            engine,
            audio,
            discord_rpc,
            lastfm,
            lyrics,
            updater,
            lyrics_scroll_handle: gpui::ScrollHandle::new(),
            home_scroll_handle: gpui::ScrollHandle::new(),
            track_list_scroll_handle: UniformListScrollHandle::new(),
            track_list_scrollbar_dragging: false,
            scrollbar_drag_start_y: 0.0,
            queue_list_scroll_handle: UniformListScrollHandle::new(),
            playlist_picker_scroll_handle: UniformListScrollHandle::new(),
            last_scrolled_lyric_idx: None,
            state: PlaybackState::default(),
            last_notified_current_time: 0.0,
            bg_tx,
            bg_rx,
            theme_id: cfg.theme,
            search_query: String::new(),
            search_focused: true,
            is_searching: true,
            search_history: load_search_history(),
            next_page_url: None,
            loading_more: false,
            tracks: Vec::new(),
            home_tracks: Vec::new(),
            home_tracks_loading: true,
            autoplay_after_home_fetch: false,
            autoplay_next_load: false,
            autoplay_tracks_loaded: false,
            user_playlists: Vec::new(),
            deezer_user_id: None,
            selected_playlist_id: None,
            playlist_picker_track: None,
            new_playlist_open: false,
            new_playlist_input: String::new(),
            new_playlist_error: None,
            new_playlist_track: None,
            pending_playlist_title: None,
            pending_playlist_since: None,
            delete_confirm_playlist: None,
            action_notice: None,
            liked_track_ids: HashSet::new(),
            loading_loved_tracks: false,
            active_category: initial_category.into(),
            nav_history: vec![initial_route],
            nav_cursor: 0,
            covers,
            queue: Vec::new(),
            queue_index: None,
            target_track_id: 0,
            shuffle_enabled: false,
            repeat_mode: RepeatMode::All,
            queue_drawer_open: false,
            lyrics_drawer_open: false,
            lyrics_translation_enabled: false,
            last_track_advance: Instant::now() - Duration::from_secs(10),
            last_seek_at: Instant::now() - Duration::from_secs(10),
            startup_refresh_at: Some(Instant::now() + Duration::from_millis(350)),
            startup_refresh_stage: 0,
            pending_eq_reapply_until: None,
            pending_eq_reapply_last: None,
            cached_artwork_url: String::new(),
            volume: init_vol,
            muted: false,
            volume_before_mute: init_vol,
            volume_dragging: false,
            seek_drag_ratio: None,
            settings_modal_open: false,
            settings_tab: SettingsTab::Appearance,
            language: cfg.language,
            output_devices: Vec::new(),
            selected_device_id: cfg.selected_device_id,
            #[cfg(target_os = "linux")]
            linux_sample_rate: initial_sample_rate,
            #[cfg(target_os = "linux")]
            linux_bit_depth: initial_bit_depth,
            share_mode: initial_mode,
            audio_diag: AudioDiagnostics::default(),
            audio_quality: cfg.audio_quality,
            normalize_volume: cfg.normalize_volume,
            eq_enabled: init_eq_enabled,
            eq_preset_name: cfg.eq_preset_name.into(),
            eq_bands: init_bands,
            eq_preamp_db: init_preamp,
            eq_presets: load_eq_presets(),
            eq_preset_input: String::new(),
            preset_name_focused: false,
            login_window_open: false,
            engine_ready: false,
            config_save_deadline: None,
            lyrics_revision: 0,
            updater_state,
            #[cfg(target_os = "linux")]
            titlebar_drag_armed: false,
            #[cfg(target_os = "linux")]
            audio_diag_revision: 0,
            #[cfg(target_os = "linux")]
            linux_deps: LinuxDepsUi {
                suppressed: cfg.linux_deps_warning_suppressed,
                ..LinuxDepsUi::default()
            },
            audio_cache,
            #[cfg(target_os = "linux")]
            audio_cache_revision: 0,
            #[cfg(target_os = "linux")]
            network_was_down: false,
        }
    }

    /// Dizini okur; anahtarı (anahtarlık yanıtı gecikebilir) arka planda yükler.
    fn open_audio_cache(cfg: &AppConfig) -> Arc<audio_cache::AudioCache> {
        let choices = audio_cache::LIMIT_CHOICES_MB;
        let limit_mb = cfg
            .audio_cache_limit_mb
            .clamp(choices[0], choices[choices.len() - 1]);
        let cache = audio_cache::AudioCache::open(
            data_dir().join("cache").join("audio_cache"),
            cfg.audio_cache_enabled,
            u64::from(limit_mb) * audio_cache::MIB,
        );
        #[cfg(target_os = "linux")]
        cache.set_offline_mode(cfg.offline_mode);
        // Windows'ta oturum sırasında açılamaz: kapalıyken anahtar da üretilmez.
        #[cfg(target_os = "windows")]
        if !cfg.audio_cache_enabled {
            return cache;
        }
        let loading = Arc::clone(&cache);
        thread::spawn(move || {
            let key = audio_cache_key::resolve(loading.expected_key_id().as_deref());
            loading.set_key(
                key.inspect_err(|error| eprintln!("[Nocturne] Ses önbelleği kapalı: {error}"))
                    .ok(),
            );
        });
        cache.check_connectivity();
        cache
    }

    /// Önbellek ya da bağlantı durumu değiştiyse arayüzü günceller.
    #[cfg(target_os = "linux")]
    fn sync_audio_cache(&mut self) -> bool {
        let revision = self.audio_cache.revision();
        if revision == self.audio_cache_revision {
            return false;
        }
        self.audio_cache_revision = revision;
        let network_down = self.audio_cache.is_network_down();
        let lost = network_down && !self.network_was_down;
        let restored = !network_down && self.network_was_down;
        self.network_was_down = network_down;

        let route = self.nav_history.get(self.nav_cursor);
        if route == Some(&BrowseRoute::CachedTracks) {
            self.tracks = self.cached_track_items();
        } else if lost
            && route == Some(&BrowseRoute::Home)
            && self.home_tracks.is_empty()
            && !self.audio_cache.tracks().is_empty()
        {
            // Ana sayfa boş kalacak: çalınabilecek parçalar gösterilir.
            self.apply_route(BrowseRoute::CachedTracks, true);
        }
        if restored && self.home_tracks.is_empty() {
            self.home_tracks_loading = true;
            Self::spawn_home_tracks(self.bg_tx.clone());
        }
        true
    }

    #[cfg(target_os = "linux")]
    fn cached_track_items(&self) -> Vec<DeezerTrackItem> {
        self.audio_cache
            .tracks()
            .into_iter()
            .map(|(id, info)| DeezerTrackItem {
                id,
                title: info.title,
                duration: info.duration_sec.max(0.0) as u64,
                artist: DeezerArtistInfo {
                    id: 0,
                    name: info.artist,
                },
                album: DeezerAlbumInfo {
                    cover_medium: info.artwork,
                    ..DeezerAlbumInfo::default()
                },
            })
            .collect()
    }

    /// Parça şu an çalınabilir mi (çevrimdışıyken yalnızca önbellektekiler).
    fn is_playable(&self, track_id: u64) -> bool {
        #[cfg(target_os = "linux")]
        {
            !self.audio_cache.is_offline()
                || (!self.audio_cache.verification_required()
                    && self.audio_cache.contains(track_id))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = track_id;
            true
        }
    }

    fn notify_offline_miss(&mut self) {
        #[cfg(target_os = "linux")]
        let key = if self.audio_cache.verification_required() {
            audio_cache::VERIFICATION_REQUIRED_MESSAGE
        } else {
            "Çevrimdışı: bu parça önbellekte yok."
        };
        #[cfg(not(target_os = "linux"))]
        let key = "Çevrimdışı: bu parça önbellekte yok.";
        self.action_notice = Some((text(self.language, key), Instant::now()));
    }

    /// Kuyrukta `current`'tan sonraki (ya da önceki) çalınabilir konum.
    fn adjacent_queue_index(&self, current: usize, forward: bool) -> Option<usize> {
        step_playable(
            self.queue.len(),
            current,
            forward,
            self.repeat_mode == RepeatMode::All,
            |index| self.is_playable(self.queue[index].id),
        )
    }

    pub fn spawn_device_scan(tx: Sender<BgTaskResult>) {
        thread::spawn(move || {
            let devs = AudioEngine::enumerate_output_devices();
            let _ = tx.send(BgTaskResult::AudioDevices(devs));
        });
    }

    #[cfg(target_os = "linux")]
    fn spawn_linux_deps_check(tx: Sender<BgTaskResult>) {
        thread::spawn(move || {
            let report = linux_deps::probe_system();
            let _ = tx.send(BgTaskResult::LinuxDepsChecked(report));
        });
    }

    /// Eksik paketleri `pkexec` ile kurar, ardından yeniden denetler.
    #[cfg(target_os = "linux")]
    fn install_linux_deps(&mut self) {
        if self.linux_deps.installing {
            return;
        }
        let Some(command) = self
            .linux_deps
            .report
            .as_ref()
            .and_then(|report| report.install_command.clone())
        else {
            return;
        };
        self.linux_deps.installing = true;
        self.linux_deps.error = None;
        let tx = self.bg_tx.clone();
        thread::spawn(move || {
            let result = linux_deps::install_missing(&command);
            if let Err(error) = &result {
                eprintln!("[Nocturne Linux] GStreamer paket kurulumu başarısız: {error:?}");
            }
            let report = linux_deps::probe_system();
            let _ = tx.send(BgTaskResult::LinuxDepsInstalled(result, report));
        });
    }

    #[cfg(target_os = "linux")]
    fn finish_linux_deps_install(
        &mut self,
        result: Result<(), update_install::InstallError>,
        report: linux_deps::DepsReport,
    ) {
        self.linux_deps.installing = false;
        let notice = match &result {
            Ok(()) if report.is_satisfied() => Some(text(
                self.language,
                "Eksik paketler kuruldu. Değişikliklerin uygulanması için Nocturne'ü yeniden başlatın.",
            )),
            Ok(()) => Some(text(
                self.language,
                "Paketler kuruldu ancak bazı bileşenler hâlâ eksik.",
            )),
            Err(_) => None,
        };
        if let Some(notice) = notice {
            self.action_notice = Some((notice, Instant::now()));
        }
        self.linux_deps.error = result.err();
        self.linux_deps.report = Some(report);
    }

    #[cfg(target_os = "linux")]
    fn linux_deps_error_message(&self, error: &update_install::InstallError) -> String {
        match error {
            update_install::InstallError::PkexecMissing => {
                text(self.language, "pkexec bulunamadı; paketleri elle kurun.")
            }
            other => self.install_error_message(other),
        }
    }

    /// Üst çubuğun altındaki eksik GStreamer eklentisi uyarı şeridi.
    #[cfg(target_os = "linux")]
    fn render_linux_deps_banner(
        &self,
        pal: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        use gpui::{Animation, AnimationExt, Transformation, percentage};

        if !self.linux_deps.banner_visible() {
            return None;
        }
        let report = self.linux_deps.report.as_ref()?;
        let lang = self.language;
        let installing = self.linux_deps.installing;
        let failed = self.linux_deps.error.is_some();
        let can_install = report.install_command.is_some();
        let fg = rgb(pal.on_warning_container);

        let detail = if let Some(error) = &self.linux_deps.error {
            self.linux_deps_error_message(error)
        } else if installing {
            text(lang, "Paketler kuruluyor; yetki penceresini onaylayın.")
        } else if can_install {
            text(
                lang,
                "Müzik çalma için gerekli medya eklentileri eksik; dağıtımınıza uygun paketler tek tıkla kurulabilir.",
            )
        } else if report.manager.is_some() {
            format!(
                "{} {}",
                text(lang, "Eksik paketleri şu komutla kurun:"),
                report.manual_hint()
            )
        } else {
            format!(
                "{} {}",
                text(
                    lang,
                    "Dağıtımınızın paket yöneticisiyle şu paketleri kurun:"
                ),
                report.manual_hint()
            )
        };

        let install_action = if installing {
            Some(
                div()
                    .id("linux-deps-installing")
                    .h(px(ui::kit::ControlSize::Small.height()))
                    .px(px(12.0))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(rgb(pal.surface_high))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(12.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.text_primary))
                    .child(
                        lucide_icon("loader-circle", 14.0, rgb(pal.text_primary)).with_animation(
                            "linux-deps-spinner",
                            Animation::new(Duration::from_millis(900)).repeat(),
                            |icon, delta| {
                                icon.with_transformation(Transformation::rotate(percentage(delta)))
                            },
                        ),
                    )
                    .child(text(lang, "Kuruluyor..."))
                    .into_any_element(),
            )
        } else if can_install {
            Some(
                ui::kit::button(
                    "linux-deps-install",
                    ui::kit::ButtonVariant::Filled,
                    ui::kit::ControlSize::Small,
                    Some(if failed { "refresh-cw" } else { "download" }),
                    text(
                        lang,
                        if failed {
                            "Kurulumu Tekrar Dene"
                        } else {
                            "Eksik Paketleri Kur"
                        },
                    ),
                    pal,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.install_linux_deps();
                    cx.notify();
                }))
                .into_any_element(),
            )
        } else {
            None
        };

        let banner = div()
            .id("linux-deps-banner")
            .mx(px(ui::PANE_GAP))
            .mb(px(ui::PANE_GAP))
            .px(px(14.0))
            .py(px(10.0))
            .flex_shrink_0()
            .rounded(px(12.0))
            .bg(rgb(pal.warning_container))
            .text_color(fg)
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(lucide_icon("triangle-alert", 18.0, fg))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(format!(
                                "{} {}",
                                text(lang, "Eksik GStreamer bileşenleri:"),
                                report.missing_summary()
                            )),
                    )
                    .child(div().text_size(px(11.5)).child(detail)),
            )
            .children(install_action)
            .child(
                ui::kit::button(
                    "linux-deps-dismiss",
                    ui::kit::ButtonVariant::Text,
                    ui::kit::ControlSize::Small,
                    None,
                    text(lang, "Kapat"),
                    pal,
                )
                .text_color(fg)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.linux_deps.dismissed = true;
                    cx.notify();
                })),
            )
            .child(
                ui::kit::button(
                    "linux-deps-suppress",
                    ui::kit::ButtonVariant::Text,
                    ui::kit::ControlSize::Small,
                    None,
                    text(lang, "Bir Daha Gösterme"),
                    pal,
                )
                .text_color(fg)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.linux_deps.suppressed = true;
                    this.save_config();
                    cx.notify();
                })),
            );
        Some(banner.into_any_element())
    }

    /// Henüz çizilmeyen parçaların kapaklarını önceden yükletir.
    fn prefetch_covers(&self, tracks: &[DeezerTrackItem]) {
        for track in tracks {
            let _ = self.covers.lookup(track.album.best_cover_url());
        }
    }

    fn can_navigate_back(&self) -> bool {
        self.nav_cursor > 0
    }

    fn can_navigate_forward(&self) -> bool {
        self.nav_cursor + 1 < self.nav_history.len()
    }

    fn push_route(&mut self, route: BrowseRoute) {
        if self.nav_history.get(self.nav_cursor) == Some(&route) {
            return;
        }
        self.nav_history.truncate(self.nav_cursor + 1);
        self.nav_history.push(route);
        if self.nav_history.len() > NAV_HISTORY_LIMIT {
            let overflow = self.nav_history.len() - NAV_HISTORY_LIMIT;
            self.nav_history.drain(0..overflow);
        }
        self.nav_cursor = self.nav_history.len().saturating_sub(1);
    }

    fn navigate_back(&mut self) {
        if !self.can_navigate_back() {
            return;
        }
        self.nav_cursor -= 1;
        if let Some(route) = self.nav_history.get(self.nav_cursor).cloned() {
            self.apply_route(route, false);
        }
    }

    fn navigate_forward(&mut self) {
        if !self.can_navigate_forward() {
            return;
        }
        self.nav_cursor += 1;
        if let Some(route) = self.nav_history.get(self.nav_cursor).cloned() {
            self.apply_route(route, false);
        }
    }

    /// Kenar çubuğunda önbellek kitaplığı ve çevrimdışı göstergesi.
    #[cfg(target_os = "linux")]
    fn render_offline_nav(
        &self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let active = self.nav_history.get(self.nav_cursor) == Some(&BrowseRoute::CachedTracks);
        let mut rows = vec![
            ui::nav_row(
                "nav-cached-tracks",
                "hard-drive",
                None,
                text(self.language, "Önbellekteki Parçalar"),
                active,
                pal,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.apply_route(BrowseRoute::CachedTracks, true);
                cx.notify();
            }))
            .into_any_element(),
        ];
        if self.audio_cache.is_offline() {
            rows.push(
                div()
                    .px(px(10.0))
                    .py(px(4.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(11.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(pal.warning))
                    .child(lucide_icon("wifi-off", 13.0, rgb(pal.warning)).flex_shrink_0())
                    .child(text(self.language, "Çevrimdışı"))
                    .into_any_element(),
            );
            if self.audio_cache.verification_required() {
                rows.push(
                    div()
                        .px(px(10.0))
                        .text_size(px(10.5))
                        .text_color(rgb(pal.warning))
                        .child(text(
                            self.language,
                            audio_cache::VERIFICATION_REQUIRED_MESSAGE,
                        ))
                        .into_any_element(),
                );
            }
        }
        rows
    }

    #[cfg(not(target_os = "linux"))]
    fn render_offline_nav(&self, _: ThemePalette, _: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        Vec::new()
    }

    fn apply_route(&mut self, route: BrowseRoute, record: bool) {
        self.autoplay_after_home_fetch = false;
        self.autoplay_next_load = false;
        self.autoplay_tracks_loaded = false;
        self.search_focused = false;
        self.loading_more = false;
        self.next_page_url = None;
        self.track_list_scroll_handle
            .scroll_to_item(0, gpui::ScrollStrategy::Top);

        if record {
            self.push_route(route.clone());
        }

        match route {
            #[cfg(target_os = "linux")]
            BrowseRoute::CachedTracks => {
                self.loading_loved_tracks = false;
                self.selected_playlist_id = None;
                self.active_category = text(self.language, "Önbellekteki Parçalar").into();
                self.is_searching = false;
                self.tracks = self.cached_track_items();
            }
            BrowseRoute::Home => {
                self.loading_loved_tracks = false;
                self.selected_playlist_id = None;
                self.active_category = text(self.language, "Ana Sayfa").into();
                self.is_searching = false;
            }
            BrowseRoute::Search { query } => {
                self.search_query = query.clone();
                self.loading_loved_tracks = false;
                self.selected_playlist_id = None;
                self.active_category =
                    format!("{} {}", text(self.language, "Arama:"), query).into();
                self.is_searching = true;
                Self::spawn_search(&query, self.bg_tx.clone());
            }
            BrowseRoute::Category { query, label } => {
                self.loading_loved_tracks = false;
                self.selected_playlist_id = None;
                self.active_category = label.into();
                self.is_searching = true;
                Self::spawn_search(&query, self.bg_tx.clone());
            }
            BrowseRoute::LovedTracks => {
                self.loading_loved_tracks = true;
                self.selected_playlist_id = None;
                self.active_category = text(self.language, "Beğenilen Şarkılar").into();
                if let Some(uid) = self.deezer_user_id {
                    self.is_searching = true;
                    Self::spawn_loved_tracks(uid, self.bg_tx.clone());
                } else {
                    self.is_searching = false;
                    self.engine.refresh_playlists();
                    self.active_category = format!(
                        "{} ({} Deezer)",
                        text(self.language, "Beğenilen Şarkılar"),
                        text(self.language, "Deezer Oturumu")
                    )
                    .into();
                }
            }
            BrowseRoute::Playlist { id, title } => {
                self.loading_loved_tracks = false;
                self.selected_playlist_id = Some(id);
                self.active_category =
                    format!("{} • {}", text(self.language, "Çalma Listesi"), title).into();
                self.is_searching = true;
                Self::spawn_playlist_tracks(id, self.bg_tx.clone());
            }
            BrowseRoute::Artist { id, name } => {
                self.selected_playlist_id = None;
                self.loading_loved_tracks = false;
                self.active_category =
                    format!("{} • {}", text(self.language, "Sanatçı"), name).into();
                self.is_searching = true;
                Self::spawn_artist_top(id, self.bg_tx.clone());
            }
            BrowseRoute::Album { id, title } => {
                self.selected_playlist_id = None;
                self.loading_loved_tracks = false;
                self.active_category =
                    format!("{} • {}", text(self.language, "Albüm"), title).into();
                self.is_searching = true;
                Self::spawn_album_tracks(id, self.bg_tx.clone());
            }
        }
    }

    pub fn toggle_discord_rpc(&mut self) {
        let next = !self.discord_rpc.is_enabled();
        self.discord_rpc.set_enabled(next);
        self.save_config();
    }

    pub fn toggle_lastfm_enabled(&mut self) {
        let next = !self.lastfm.is_enabled();
        self.lastfm.set_enabled(next);
        self.save_config();
    }

    pub fn save_config(&mut self) {
        self.config_save_deadline = Some(Instant::now() + CONFIG_SAVE_DEBOUNCE);
    }

    fn persist_config(&self) {
        let cfg = self.config_snapshot();
        thread::spawn(move || cfg.save());
    }

    /// Süreç hemen kapanacağı için kaydı bekler; arka plan iş parçacığı yarıda kalır.
    fn persist_before_exit(&mut self) {
        self.discord_rpc.clear();
        self.config_snapshot().save();
    }

    fn config_snapshot(&self) -> AppConfig {
        AppConfig {
            volume: self.volume,
            exclusive_mode: self.share_mode == OutputShareMode::Exclusive,
            selected_device_id: self.selected_device_id.clone(),
            #[cfg(target_os = "linux")]
            linux_sample_rate: self.linux_sample_rate,
            #[cfg(target_os = "linux")]
            linux_bit_depth: self.linux_bit_depth,
            theme: self.theme_id,
            eq_enabled: self.eq_enabled,
            eq_preset_name: self.eq_preset_name.to_string(),
            eq_bands: self.eq_bands,
            eq_preamp_db: self.eq_preamp_db,
            spatial_enabled: self.audio.is_spatial_enabled(),
            spatial_mode: self.audio.spatial_mode(),
            language: self.language,
            audio_quality: self.audio_quality,
            normalize_volume: self.normalize_volume,
            discord_rpc_enabled: self.discord_rpc.is_enabled(),
            lastfm_enabled: self.lastfm.is_enabled(),
            window_width: self
                .last_window_bounds
                .map(|bounds| bounds.size.width.as_f32()),
            window_height: self
                .last_window_bounds
                .map(|bounds| bounds.size.height.as_f32()),
            window_x: self
                .last_window_bounds
                .map(|bounds| bounds.origin.x.as_f32()),
            window_y: self
                .last_window_bounds
                .map(|bounds| bounds.origin.y.as_f32()),
            window_maximized: self.last_window_maximized,
            #[cfg(target_os = "linux")]
            linux_deps_warning_suppressed: self.linux_deps.suppressed,
            audio_cache_enabled: self.audio_cache.is_enabled(),
            audio_cache_limit_mb: (self.audio_cache.max_bytes() / audio_cache::MIB) as u32,
            #[cfg(target_os = "linux")]
            offline_mode: self.audio_cache.offline_mode(),
        }
    }

    fn update_window_state(&mut self, window: &Window) {
        let bounds = window.bounds();
        if bounds.size.width <= px(0.0) || bounds.size.height <= px(0.0) {
            return;
        }

        self.last_window_maximized = window.is_maximized();
        if !self.last_window_maximized {
            self.last_window_bounds = Some(bounds);
        }
    }

    pub fn sync_eq(&mut self) {
        self.sync_eq_live();
        self.save_config();
    }

    fn sync_eq_live(&mut self) {
        self.eq_preamp_db = clamp_preamp_db(self.eq_preamp_db);
        self.audio
            .set_eq(self.eq_enabled, self.eq_bands, self.eq_preamp_db);
        self.engine.set_eq(
            self.eq_enabled,
            self.eq_bands,
            self.eq_preamp_db,
            self.share_mode == OutputShareMode::Shared,
        );
    }

    pub fn apply_preset(&mut self, name: &'static str, bands: [f32; 10]) {
        self.eq_enabled = true;
        self.eq_preset_name = name.into();
        self.eq_bands = bands;
        self.sync_eq();
    }

    pub fn apply_saved_preset(&mut self, index: usize) {
        let Some(preset) = self.eq_presets.get(index).cloned() else {
            return;
        };
        self.eq_enabled = true;
        self.eq_preset_name = preset.name.into();
        self.eq_bands = preset.bands;
        self.eq_preamp_db = clamp_preamp_db(preset.preamp_db);
        self.sync_eq();
    }

    pub fn save_preset_from_input(&mut self) {
        let typed = self.eq_preset_input.trim().to_string();
        let name = if typed.is_empty() {
            format!(
                "{} {}",
                text(self.language, "Özel"),
                self.eq_presets.len() + 1
            )
        } else {
            typed
        };

        if let Some(existing) = self
            .eq_presets
            .iter_mut()
            .find(|preset| preset.name.eq_ignore_ascii_case(&name))
        {
            existing.bands = self.eq_bands;
            existing.preamp_db = self.eq_preamp_db;
        } else {
            self.eq_presets.push(EqPreset {
                name: name.clone(),
                bands: self.eq_bands,
                preamp_db: self.eq_preamp_db,
            });
        }

        self.eq_preset_name = name.clone().into();
        self.eq_preset_input.clear();
        self.preset_name_focused = false;
        save_eq_presets(&self.eq_presets);
        self.sync_eq();
        self.action_notice = Some((
            format!("{}: {name}", text(self.language, "Preset kaydedildi")),
            Instant::now(),
        ));
    }

    pub fn delete_saved_preset(&mut self, index: usize) {
        if index >= self.eq_presets.len() {
            return;
        }
        let removed = self.eq_presets.remove(index);
        if self.eq_preset_name.as_ref() == removed.name {
            self.eq_preset_name = "Custom".into();
        }
        save_eq_presets(&self.eq_presets);
    }

    fn toggle_mute(&mut self) {
        self.search_focused = false;
        if self.muted {
            self.muted = false;
            self.volume = self.volume_before_mute.clamp(0.0, 1.0);
        } else {
            self.volume_before_mute = self.volume;
            self.muted = true;
        }
        self.engine
            .set_volume(if self.muted { 0.0 } else { self.volume });
    }

    fn adjust_volume(&mut self, delta: f32) {
        self.search_focused = false;
        self.muted = false;
        self.volume = (self.volume + delta).clamp(0.0, 1.0);
        self.engine.set_volume(self.volume);
        self.save_config();
    }

    /// Seek çubuğundaki oranı uygular (tıklama/sürükleme bırakıldığında).
    /// Sona 1 sn'den yakınsa parça bitmiş sayılır; aksi halde motor o konuma gider.
    fn commit_seek(&mut self, ratio: f32) {
        if self.state.duration <= 0.0 {
            return;
        }
        let target_sec = ratio.clamp(0.0, 1.0) as f64 * self.state.duration;
        self.last_seek_at = Instant::now();
        if target_sec >= self.state.duration - 1.0 {
            self.handle_track_ended();
        } else {
            self.state.current_time = target_sec;
            self.engine.seek_to(target_sec);
        }
    }

    fn set_volume_from_mouse_x(&mut self, mouse_x: f32, slider_right: f32) {
        let slider_left = slider_right - VOLUME_SLIDER_WIDTH;
        let ratio = ((mouse_x - slider_left) / VOLUME_SLIDER_WIDTH).clamp(0.0, 1.0);
        self.search_focused = false;
        self.muted = false;
        self.volume = ratio;
        self.engine.set_volume(self.volume);
    }

    fn track_list_scrollbar_metrics(&self) -> (f32, f32, f32, f32, f32) {
        let scroll_handle = self.track_list_scroll_handle.0.borrow().base_handle.clone();
        let bounds = scroll_handle.bounds();
        let track_top = bounds.origin.y.into();
        let track_height: f32 = bounds.size.height.into();
        let max_offset: f32 = scroll_handle.max_offset().y.into();
        let offset: f32 = scroll_handle.offset().y.into();
        let thumb_height = if track_height > 0.0 {
            (track_height * track_height / (track_height + max_offset.max(0.0)))
                .max(28.0)
                .min(track_height)
        } else {
            0.0
        };
        let thumb_travel = (track_height - thumb_height).max(0.0);
        let scroll_ratio = if max_offset > 0.0 {
            (-offset / max_offset).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let thumb_top = thumb_travel * scroll_ratio;

        (track_top, track_height, max_offset, thumb_height, thumb_top)
    }

    fn set_track_list_scrollbar_from_y(&self, mouse_y: f32, grab_offset: f32) {
        let (track_top, track_height, max_offset, thumb_height, _) =
            self.track_list_scrollbar_metrics();
        let thumb_travel = (track_height - thumb_height).max(0.0);
        if max_offset <= 0.0 || thumb_travel <= 0.0 {
            return;
        }

        let thumb_top = (mouse_y - track_top - grab_offset).clamp(0.0, thumb_travel);
        let scroll_ratio = thumb_top / thumb_travel;
        let scroll_handle = self.track_list_scroll_handle.0.borrow().base_handle.clone();
        let offset = scroll_handle.offset();
        scroll_handle.set_offset(point(offset.x, px(-max_offset * scroll_ratio)));
    }

    fn begin_track_list_scrollbar_drag(&mut self, mouse_y: f32) {
        let (track_top, _, max_offset, thumb_height, thumb_top) =
            self.track_list_scrollbar_metrics();
        if max_offset <= 0.0 {
            return;
        }

        let local_y = mouse_y - track_top;
        self.scrollbar_drag_start_y = if (thumb_top..=thumb_top + thumb_height).contains(&local_y) {
            local_y - thumb_top
        } else {
            thumb_height / 2.0
        };
        self.track_list_scrollbar_dragging = true;
        self.set_track_list_scrollbar_from_y(mouse_y, self.scrollbar_drag_start_y);
    }

    fn toggle_playback(&mut self) {
        self.search_focused = false;
        self.engine.send_command("toggle");
    }

    fn volume_icon_name(&self) -> &'static str {
        if self.muted || self.volume <= 0.001 {
            "volume-x"
        } else if self.volume < 0.5 {
            "volume-1"
        } else {
            "volume-2"
        }
    }

    fn volume_label(&self) -> String {
        if self.muted {
            text(self.language, "Sessiz")
        } else {
            format!("{}%", (self.volume * 100.0).round() as u32)
        }
    }

    fn ensure_lyrics_translation(&self) {
        if !self.lyrics_translation_enabled {
            return;
        }

        let LyricsState::Loaded(track) = self.lyrics.snapshot() else {
            return;
        };
        if track.instrumental {
            return;
        }

        let source_lines: Vec<String> = if !track.synced.is_empty() {
            track.synced.iter().map(|line| line.text.clone()).collect()
        } else {
            track
                .plain
                .as_deref()
                .map(|plain| plain.lines().map(str::to_string).collect())
                .unwrap_or_default()
        };
        let _ = self
            .lyrics
            .translate_lines(&source_lines, self.language.translation_code());
    }

    fn rgba_with_alpha(rgb_hex: u32, alpha: u8) -> Rgba {
        rgba((rgb_hex << 8) | (alpha as u32))
    }

    fn fetch_paginated_tracks(initial_url: String, max_pages: usize) -> Vec<DeezerTrackItem> {
        let mut all = Vec::new();
        let mut next_url = Some(initial_url);
        let mut pages = 0;

        while let Some(url) = next_url {
            if pages >= max_pages {
                break;
            }
            pages += 1;
            if let Ok(resp) = reqwest::blocking::get(&url) {
                if let Ok(parsed) = resp.json::<DeezerSearchResponse>() {
                    all.extend(parsed.data);
                    next_url = parsed.next;
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        all
    }

    fn fetch_search_page(url: &str) -> (Vec<DeezerTrackItem>, Option<String>) {
        match reqwest::blocking::get(url) {
            Ok(response) => match response.json::<DeezerSearchResponse>() {
                Ok(page) => (page.data, page.next),
                Err(_) => (Vec::new(), None),
            },
            Err(_) => (Vec::new(), None),
        }
    }

    fn push_unique_tracks(target: &mut Vec<DeezerTrackItem>, incoming: Vec<DeezerTrackItem>) {
        let mut known: HashSet<u64> = target.iter().map(|track| track.id).collect();
        for track in incoming {
            if known.insert(track.id) {
                target.push(track);
            }
        }
    }

    fn spawn_home_tracks(tx: Sender<BgTaskResult>) {
        thread::spawn(move || {
            let (mut items, _) =
                Self::fetch_search_page("https://api.deezer.com/chart/0/tracks?limit=25");
            if items.is_empty() {
                let top_hits = format!(
                    "https://api.deezer.com/search?q={}&limit=25",
                    Self::encode_deezer_query("Top Hits")
                );
                let (fallback_tracks, _) = Self::fetch_search_page(&top_hits);
                items = fallback_tracks;
            }
            if items.is_empty() {
                let phonk = format!(
                    "https://api.deezer.com/search?q={}&limit=25",
                    Self::encode_deezer_query("Phonk")
                );
                let (fallback_tracks, _) = Self::fetch_search_page(&phonk);
                items = fallback_tracks;
            }
            let _ = tx.send(BgTaskResult::HomeTracks(items));
        });
    }

    fn spawn_home_loved_tracks(user_id: u64, tx: Sender<BgTaskResult>) {
        thread::spawn(move || {
            let url = format!("https://api.deezer.com/user/{user_id}/tracks?limit=100");
            let items = Self::fetch_paginated_tracks(url, 10);
            let _ = tx.send(BgTaskResult::HomeLovedTracks(items));
        });
    }

    fn spawn_home_playlist(playlist_id: u64, tx: Sender<BgTaskResult>) {
        thread::spawn(move || {
            let url = format!("https://api.deezer.com/playlist/{playlist_id}/tracks?limit=100");
            let items = Self::fetch_paginated_tracks(url, 10);
            let _ = tx.send(BgTaskResult::HomePlaylistTracks(playlist_id, items));
        });
    }

    fn spawn_home_genre(query: String, tx: Sender<BgTaskResult>) {
        thread::spawn(move || {
            let url = format!(
                "https://api.deezer.com/search?q={}&limit=50",
                Self::encode_deezer_query(&query)
            );
            let (items, _) = Self::fetch_search_page(&url);
            let _ = tx.send(BgTaskResult::HomeGenreTracks(query, items));
        });
    }

    fn encode_deezer_query(query: &str) -> String {
        query
            .bytes()
            .map(|byte| match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                    (byte as char).to_string()
                }
                b' ' => "+".to_string(),
                _ => format!("%{byte:02X}"),
            })
            .collect()
    }

    fn spawn_search(query: &str, tx: Sender<BgTaskResult>) {
        let q = query.trim().to_string();
        if q.is_empty() {
            return;
        }
        thread::spawn(move || {
            let url = format!(
                "https://api.deezer.com/search?q={}&limit=50",
                Self::encode_deezer_query(&q)
            );
            let (items, next) = Self::fetch_search_page(&url);
            let _ = tx.send(BgTaskResult::SearchPage(items, next));
        });
    }

    fn spawn_search_page(url: String, tx: Sender<BgTaskResult>) {
        thread::spawn(move || {
            let (items, next) = Self::fetch_search_page(&url);
            let _ = tx.send(BgTaskResult::SearchPage(items, next));
        });
    }

    fn spawn_playlist_tracks(playlist_id: u64, tx: Sender<BgTaskResult>) {
        thread::spawn(move || {
            let url = format!("https://api.deezer.com/playlist/{playlist_id}/tracks?limit=100");
            let items = Self::fetch_paginated_tracks(url, 10);
            let _ = tx.send(BgTaskResult::SearchResults(items));
        });
    }

    fn spawn_loved_tracks(user_id: u64, tx: Sender<BgTaskResult>) {
        thread::spawn(move || {
            let url = format!("https://api.deezer.com/user/{user_id}/tracks?limit=100");
            let items = Self::fetch_paginated_tracks(url, 10);
            let _ = tx.send(BgTaskResult::SearchResults(items));
        });
    }

    fn spawn_loved_track_ids(user_id: u64, tx: Sender<BgTaskResult>) {
        thread::spawn(move || {
            let client = reqwest::blocking::Client::new();
            let mut next = Some(format!(
                "https://api.deezer.com/user/{user_id}/tracks?limit=100"
            ));
            let mut ids = HashSet::new();
            while let Some(url) = next.take() {
                let Ok(response) = client.get(url).send() else {
                    break;
                };
                let Ok(page) = response.json::<DeezerSearchResponse>() else {
                    break;
                };
                ids.extend(page.data.into_iter().map(|track| track.id));
                next = page.next;
                if ids.len() >= 10_000 {
                    break;
                }
            }
            let _ = tx.send(BgTaskResult::LovedTrackIds(ids.into_iter().collect()));
        });
    }

    fn spawn_artist_top(artist_id: u64, tx: Sender<BgTaskResult>) {
        thread::spawn(move || {
            let url = format!("https://api.deezer.com/artist/{artist_id}/top?limit=50");
            let items = Self::fetch_paginated_tracks(url, 1);
            let _ = tx.send(BgTaskResult::SearchResults(items));
        });
    }

    fn spawn_album_tracks(album_id: u64, tx: Sender<BgTaskResult>) {
        thread::spawn(move || {
            let url = format!("https://api.deezer.com/album/{album_id}");
            if let Ok(resp) = reqwest::blocking::get(&url)
                && let Ok(album) = resp.json::<DeezerAlbumDetailResponse>()
            {
                let mut items = album.tracks.map(|t| t.data).unwrap_or_default();
                for item in &mut items {
                    if item.album.id == 0 {
                        item.album.id = album_id;
                    }
                    if item.album.title.is_empty() {
                        item.album.title = album.title.clone();
                    }
                    if item.album.cover_medium.is_empty() {
                        item.album.cover_medium = album.cover_medium.clone();
                    }
                }
                let _ = tx.send(BgTaskResult::SearchResults(items));
                return;
            }
            let _ = tx.send(BgTaskResult::SearchResults(Vec::new()));
        });
    }

    fn submit_search(&mut self) {
        self.search_focused = false;
        let query = self.search_query.trim().to_string();
        if query.is_empty() {
            return;
        }
        self.record_search(&query);
        self.apply_route(BrowseRoute::Search { query }, true);
    }

    fn record_search(&mut self, query: &str) {
        let query = query.trim().to_string();
        if query.is_empty() {
            return;
        }
        self.search_history
            .retain(|item| !item.eq_ignore_ascii_case(&query));
        self.search_history.insert(0, query);
        self.search_history.truncate(SEARCH_HISTORY_LIMIT);
        save_search_history(&self.search_history);
    }

    fn use_history_query(&mut self, query: String) {
        self.search_query = query;
        self.search_focused = false;
        self.submit_search();
    }

    fn load_more_search(&mut self) {
        if self.loading_more {
            return;
        }
        let Some(next_url) = self.next_page_url.take() else {
            return;
        };
        self.loading_more = true;
        Self::spawn_search_page(next_url, self.bg_tx.clone());
    }

    fn trigger_search(&mut self, query: &str, category_label: &str) {
        self.apply_route(
            BrowseRoute::Category {
                query: query.to_string(),
                label: category_label.to_string(),
            },
            true,
        );
    }

    fn open_loved_tracks(&mut self) {
        self.apply_route(BrowseRoute::LovedTracks, true);
    }

    fn open_playlist(&mut self, pl: &UserPlaylist) {
        self.apply_route(
            BrowseRoute::Playlist {
                id: pl.id,
                title: pl.title.clone(),
            },
            true,
        );
    }

    fn open_home_playlist(&mut self, playlist: &UserPlaylist, auto_play: bool) {
        let auto_play = auto_play && self.deezer_user_id.is_some();
        if auto_play && !self.engine_ready {
            self.action_notice =
                Some((text(self.language, "Parça hazırlanıyor..."), Instant::now()));
        } else if auto_play {
            self.action_notice = None;
        } else if self.deezer_user_id.is_none() {
            self.prompt_for_deezer_login();
        }
        self.search_focused = false;
        self.loading_more = false;
        self.next_page_url = None;
        self.track_list_scroll_handle
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.loading_loved_tracks = false;
        if auto_play {
            self.autoplay_after_home_fetch = false;
        }
        self.autoplay_next_load = auto_play;
        self.autoplay_tracks_loaded = false;
        self.selected_playlist_id = Some(playlist.id);
        self.active_category = format!(
            "{} • {}",
            text(self.language, "Çalma Listesi"),
            playlist.title
        )
        .into();
        self.is_searching = true;
        let route = BrowseRoute::Playlist {
            id: playlist.id,
            title: playlist.title.clone(),
        };
        self.push_route(route);
        Self::spawn_home_playlist(playlist.id, self.bg_tx.clone());
    }

    fn open_home_genre(&mut self, query: &str, label: &str) {
        let auto_play = self.deezer_user_id.is_some();
        if !auto_play {
            self.prompt_for_deezer_login();
        } else if !self.engine_ready {
            self.action_notice =
                Some((text(self.language, "Parça hazırlanıyor..."), Instant::now()));
        }
        self.search_focused = false;
        self.loading_more = false;
        self.next_page_url = None;
        self.track_list_scroll_handle
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.loading_loved_tracks = false;
        self.autoplay_after_home_fetch = false;
        self.autoplay_next_load = auto_play;
        self.autoplay_tracks_loaded = false;
        self.selected_playlist_id = None;
        self.active_category = label.to_string().into();
        self.is_searching = true;
        let route = BrowseRoute::Category {
            query: query.to_string(),
            label: label.to_string(),
        };
        self.push_route(route);
        Self::spawn_home_genre(query.to_string(), self.bg_tx.clone());
    }

    fn open_home_loved_tracks(&mut self) {
        let Some(user_id) = self.deezer_user_id else {
            self.prompt_for_deezer_login();
            return;
        };
        if !self.engine_ready {
            self.action_notice =
                Some((text(self.language, "Parça hazırlanıyor..."), Instant::now()));
        }
        self.search_focused = false;
        self.loading_more = false;
        self.next_page_url = None;
        self.track_list_scroll_handle
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.loading_loved_tracks = true;
        self.autoplay_after_home_fetch = false;
        self.autoplay_next_load = true;
        self.autoplay_tracks_loaded = false;
        self.selected_playlist_id = None;
        self.active_category = text(self.language, "Beğenilen Şarkılar").into();
        self.is_searching = true;
        self.push_route(BrowseRoute::LovedTracks);
        Self::spawn_home_loved_tracks(user_id, self.bg_tx.clone());
    }

    fn prompt_for_deezer_login(&mut self) {
        self.action_notice = Some((
            text(self.language, "Önce Deezer oturumu aç."),
            Instant::now(),
        ));
        if !self.login_window_open {
            self.login_window_open = self.engine.toggle_login_window();
        }
    }

    fn toggle_search_track_favorite(&mut self, track_id: u64) {
        self.search_focused = false;
        if self.deezer_user_id.is_none() {
            self.action_notice = Some((
                text(
                    self.language,
                    "Beğenilenlere eklemek için önce Deezer oturumu aç.",
                ),
                Instant::now(),
            ));
            if !self.login_window_open {
                self.login_window_open = self.engine.toggle_login_window();
            }
            return;
        }
        if self.liked_track_ids.contains(&track_id) {
            self.engine.remove_track_from_favorites(track_id);
        } else {
            self.engine.add_track_to_favorites(track_id);
        }
    }

    fn remove_track_from_current_playlist(&mut self, track_id: u64) {
        self.search_focused = false;
        let Some(playlist_id) = self.selected_playlist_id else {
            return;
        };
        if self.deezer_user_id.is_none() {
            self.action_notice = Some((
                text(
                    self.language,
                    "Çalma listesine eklemek için önce Deezer oturumu aç.",
                ),
                Instant::now(),
            ));
            if !self.login_window_open {
                self.login_window_open = self.engine.toggle_login_window();
            }
            return;
        }
        self.engine
            .remove_track_from_playlist(track_id, playlist_id);
    }

    fn open_track_playlist_picker(&mut self, track_id: u64) {
        self.search_focused = false;
        if self.deezer_user_id.is_none() {
            self.action_notice = Some((
                text(
                    self.language,
                    "Çalma listesine eklemek için önce Deezer oturumu aç.",
                ),
                Instant::now(),
            ));
            if !self.login_window_open {
                self.login_window_open = self.engine.toggle_login_window();
            }
            return;
        }
        self.engine.refresh_playlists();
        self.playlist_picker_scroll_handle
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        self.playlist_picker_track = Some(track_id);
    }

    fn add_track_to_selected_playlist(&mut self, playlist_id: u64) {
        if let Some(track_id) = self.playlist_picker_track.take() {
            self.engine.add_track_to_playlist(track_id, playlist_id);
        }
    }

    fn open_new_playlist_modal(&mut self, track_id: Option<u64>) {
        self.search_focused = false;
        self.new_playlist_open = true;
        self.target_track_id = 0;
        self.new_playlist_track = track_id;
        self.new_playlist_input.clear();
        self.new_playlist_error = None;
    }

    fn close_new_playlist_modal(&mut self) {
        self.new_playlist_open = false;
        self.new_playlist_track = None;
        self.new_playlist_input.clear();
        self.new_playlist_error = None;
        self.pending_playlist_title = None;
        self.pending_playlist_since = None;
    }

    fn verify_pending_playlist(&mut self) {
        let Some(title) = self.pending_playlist_title.clone() else {
            return;
        };
        let matched = self
            .user_playlists
            .iter()
            .any(|pl| pl.title.trim().eq_ignore_ascii_case(title.trim()));
        if !matched {
            return;
        }
        self.pending_playlist_title = None;
        self.pending_playlist_since = None;
        self.new_playlist_open = false;
        self.new_playlist_error = None;
        self.new_playlist_track = None;
        self.new_playlist_input.clear();
        self.action_notice = Some((
            text(self.language, "Çalma listesi oluşturuldu."),
            Instant::now(),
        ));
    }

    fn check_pending_playlist_timeout(&mut self) {
        let Some(since) = self.pending_playlist_since else {
            return;
        };
        if since.elapsed() < PLAYLIST_VERIFY_TIMEOUT {
            return;
        }
        let title = self.pending_playlist_title.take();
        self.pending_playlist_since = None;
        if let Some(title) = title
            && self
                .user_playlists
                .iter()
                .any(|pl| pl.title.trim().eq_ignore_ascii_case(title.trim()))
        {
            self.new_playlist_input.clear();
            self.new_playlist_error = None;
            self.new_playlist_track = None;
            self.action_notice = Some((
                text(self.language, "Çalma listesi oluşturuldu."),
                Instant::now(),
            ));
            return;
        }
        self.new_playlist_open = true;
        self.search_focused = false;
        if self.new_playlist_error.is_none() {
            self.new_playlist_error = Some(text(self.language, "Çalma listesi oluşturulamadı."));
        }
    }

    fn request_delete_playlist(&mut self, playlist_id: u64) {
        self.search_focused = false;
        if matches!(self.delete_confirm_playlist, Some((id, _)) if id == playlist_id) {
            self.delete_confirm_playlist = None;
            self.engine.delete_playlist(playlist_id);
            self.action_notice = Some((
                text(self.language, "Çalma listesi siliniyor..."),
                Instant::now(),
            ));
        } else {
            self.delete_confirm_playlist = Some((playlist_id, Instant::now()));
        }
    }

    fn submit_new_playlist(&mut self) {
        let title = self.new_playlist_input.trim().to_string();
        if title.is_empty() {
            self.new_playlist_error = Some(text(self.language, "Çalma listesi adı boş olamaz."));
            return;
        }
        if self.deezer_user_id.is_none() {
            self.new_playlist_error = Some(text(
                self.language,
                "Çalma listesine eklemek için önce Deezer oturumu aç.",
            ));
            if !self.login_window_open {
                self.login_window_open = self.engine.toggle_login_window();
            }
            return;
        }
        self.new_playlist_error = None;
        self.new_playlist_open = false;
        self.pending_playlist_title = Some(title.clone());
        self.pending_playlist_since = Some(Instant::now());
        let track = self.new_playlist_track;
        self.engine.create_playlist(title, track);
        self.action_notice = Some((
            text(self.language, "Çalma listesi oluşturuluyor..."),
            Instant::now(),
        ));
    }

    fn render_new_playlist_modal(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let language = self.language;
        let input_empty = self.new_playlist_input.is_empty();
        let input_display = if input_empty {
            text(language, "Çalma listesi adı")
        } else {
            format!("{}|", self.new_playlist_input)
        };
        let error = self.new_playlist_error.clone();
        let with_track = self.new_playlist_track.is_some();
        let can_submit = !input_empty;

        div()
            .id("new-playlist-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(0x040408A8))
            .flex()
            .items_center()
            .justify_center()
            .p(px(20.0))
            .on_click(cx.listener(|this, _, _, cx| {
                this.close_new_playlist_modal();
                cx.notify();
            }))
            .child(
                div()
                    .id("new-playlist-card")
                    // Yükseltilmiş iletişim kutusu; dar pencerede ekrana sığar.
                    .w_full()
                    .max_w(px(420.0))
                    .p(px(20.0))
                    .rounded(px(ui::kit::RADIUS_LG + 4.0))
                    .bg(rgb(pal.surface_high))
                    .shadow(ui::kit::elevation(3))
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                ui::truncate_label(text(language, "Yeni çalma listesi"))
                                    .text_size(px(18.0))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(pal.text_primary)),
                            )
                            .child(
                                ui::kit::toggle_button(
                                    "close-new-playlist",
                                    "x",
                                    Some(text(language, "Kapat").into()),
                                    false,
                                    &pal,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_new_playlist_modal();
                                    cx.notify();
                                })),
                            ),
                    )
                    .child(
                        div()
                            .id("new-playlist-input")
                            .h(px(40.0))
                            .px(px(14.0))
                            .rounded(px(ui::kit::RADIUS_MD))
                            .bg(rgb(pal.surface_container))
                            .border_1()
                            .border_color(rgb(pal.accent_bright))
                            .flex()
                            .items_center()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_start()
                            .text_size(px(13.0))
                            .cursor_text()
                            .text_color(if input_empty {
                                rgb(pal.text_muted)
                            } else {
                                rgb(pal.text_primary)
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.search_focused = false;
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(input_display),
                    )
                    .when_some(error, |card, message| {
                        card.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(11.5))
                                .text_color(rgb(pal.danger))
                                .child(lucide_icon("x", 13.0, rgb(pal.danger)).flex_shrink_0())
                                .child(message),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(pal.text_muted))
                            .child(if with_track {
                                text(
                                    language,
                                    "Liste oluşturulunca çalan şarkı eklenecek. Enter ile onayla, Esc ile kapat.",
                                )
                            } else {
                                text(language, "Enter ile oluştur, Esc ile kapat.")
                            }),
                    )
                    // Eylemler sağda: metin "İptal", dolu "Oluştur" (ad boşken soluk).
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(8.0))
                            .child(
                                ui::kit::button(
                                    "cancel-new-playlist",
                                    ui::kit::ButtonVariant::Text,
                                    ui::kit::ControlSize::Medium,
                                    None,
                                    text(language, "İptal"),
                                    &pal,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_new_playlist_modal();
                                    cx.notify();
                                })),
                            )
                            .child(
                                ui::kit::button(
                                    "confirm-new-playlist",
                                    ui::kit::ButtonVariant::Filled,
                                    ui::kit::ControlSize::Medium,
                                    Some("plus"),
                                    text(language, "Oluştur"),
                                    &pal,
                                )
                                .when(!can_submit, |b| b.opacity(0.45))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.submit_new_playlist();
                                    cx.notify();
                                })),
                            ),
                    ),
            )
    }

    fn render_playlist_picker(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let has_playlists = !self.user_playlists.is_empty();
        div()
            .id("playlist-picker-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(0x040408A8))
            .flex()
            .items_center()
            .justify_center()
            .p(px(20.0))
            .on_click(cx.listener(|this, _, _, cx| {
                this.playlist_picker_track = None;
                cx.notify();
            }))
            .child(
                div()
                    .id("playlist-picker-card")
                    .w_full()
                    .max_w(px(390.0))
                    .max_h(px(460.0))
                    .p(px(20.0))
                    .rounded(px(ui::kit::RADIUS_LG + 4.0))
                    .bg(rgb(pal.surface_high))
                    .shadow(ui::kit::elevation(3))
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                ui::truncate_label(text(
                                    self.language,
                                    "Şarkıyı çalma listesine ekle",
                                ))
                                .text_size(px(17.0))
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary)),
                            )
                            .child(
                                ui::kit::toggle_button(
                                    "close-playlist-picker",
                                    "x",
                                    Some(text(self.language, "Kapat").into()),
                                    false,
                                    &pal,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.playlist_picker_track = None;
                                    cx.notify();
                                })),
                            ),
                    )
                    .when(!has_playlists, |card| {
                        card.child(
                            ui::kit::card(ui::kit::Surface::Container, &pal)
                                .p(px(14.0))
                                .text_size(px(12.0))
                                .text_color(rgb(pal.text_secondary))
                                .child(text(
                                    self.language,
                                    "Çalma listesi bulunamadı. Deezer oturumunu açıp tekrar dene.",
                                )),
                        )
                    })
                    .when(has_playlists, |card| {
                        card.child(
                            div()
                                .id("playlist-picker-options")
                                // uniform_list'in kendi yüksekliği yok: yalnızca max_h ile
                                // kap 0 px kalıyor ve liste hiç görünmüyordu. Satır sayısına
                                // göre açık yükseklik, 350 px'te kaydırma.
                                .h(px(
                                    (self.user_playlists.len() as f32 * PICKER_ROW_H).min(350.0),
                                ))
                                .overflow_hidden()
                                .child(
                                    uniform_list(
                                        "playlist-picker-virtual-items",
                                        self.user_playlists.len(),
                                        cx.processor({
                                            let picker_entity = cx.entity();
                                            move |this, range: std::ops::Range<usize>, _, _| {
                                                range
                                                    .map(|idx| {
                                                        let Some(playlist) =
                                                            this.user_playlists.get(idx)
                                                        else {
                                                            return div().id(idx).h(px(PICKER_ROW_H));
                                                        };
                                                        let id = playlist.id;
                                                        let title = playlist.title.clone();
                                                        let action_entity = picker_entity.clone();
                                                            div()
                                                                .id(ElementId::Name(
                                                                    format!("add-to-playlist-{id}")
                                                                        .into(),
                                                                ))
                                                                .w_full()
                                                                .h(px(PICKER_ROW_H))
                                                                .px(px(12.0))
                                                                .rounded(px(ui::kit::RADIUS_SM))
                                                                .hover(|s| s.bg(rgb(pal.surface_highest)))
                                                                .cursor_pointer()
                                                                .flex()
                                                                .items_center()
                                                                .gap(px(8.0))
                                                                .text_size(px(12.0))
                                                                .text_color(rgb(pal.text_primary))
                                                                .on_click(move |_, _, cx| {
                                                                    let _ = action_entity.update(
                                                                        cx,
                                                                        |this, cx| {
                                                                            this.add_track_to_selected_playlist(id);
                                                                            cx.notify();
                                                                        },
                                                                    );
                                                                })
                                                                .child(lucide_icon(
                                                                    "list-music",
                                                                    14.0,
                                                                    rgb(pal.text_secondary),
                                                                ))
                                                                .child(
                                                                    div()
                                                                        .flex_1()
                                                                        .min_w(px(0.0))
                                                                        .truncate()
                                                                        .child(title),
                                                                )
                                                    })
                                                    .collect::<Vec<_>>()
                                            }
                                        }),
                                    )
                                    .size_full()
                                    .track_scroll(&self.playlist_picker_scroll_handle),
                                ),
                        )
                    })
                    .when_some(self.playlist_picker_track, move |card, track_id| {
                        card.child(
                            ui::kit::button(
                                "create-playlist-from-picker",
                                ui::kit::ButtonVariant::Tonal,
                                ui::kit::ControlSize::Medium,
                                Some("plus"),
                                text(self.language, "Yeni çalma listesi oluştur"),
                                &pal,
                            )
                            .w_full()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.playlist_picker_track = None;
                                this.open_new_playlist_modal(Some(track_id));
                                cx.notify();
                            })),
                        )
                    }),
            )
    }

    fn open_artist(&mut self, artist: &DeezerArtistInfo) {
        self.search_focused = false;
        if artist.id == 0 {
            return;
        }
        self.apply_route(
            BrowseRoute::Artist {
                id: artist.id,
                name: artist.name.clone(),
            },
            true,
        );
    }

    fn open_album(&mut self, album: &DeezerAlbumInfo) {
        self.search_focused = false;
        if album.id == 0 {
            return;
        }
        self.apply_route(
            BrowseRoute::Album {
                id: album.id,
                title: album.title.clone(),
            },
            true,
        );
    }

    fn select_track_optimistic(&mut self, track: &DeezerTrackItem) {
        self.last_scrolled_lyric_idx = None;
        self.target_track_id = track.id;
        self.state.track_id = track.id;
        self.state.title = track.title.clone();
        self.state.artist = track.artist.name.clone();
        self.state.duration = track.duration as f64;
        self.state.current_time = 0.0;
        self.state.is_playing = true;
        self.last_track_advance = Instant::now();
        self.last_seek_at = Instant::now();
        self.audio.notify_playback_started();

        self.lyrics
            .fetch_for_track(&track.title, &track.artist.name, track.duration as f64);

        self.cached_artwork_url = track.album.best_cover_url().to_string();
    }

    fn start_from_current_list(&mut self, start_idx: usize, shuffle: bool) {
        self.search_focused = false;
        if self.tracks.is_empty() {
            return;
        }
        self.start_from_track_list(&self.tracks.clone(), start_idx, shuffle);
    }

    fn start_from_track_list(
        &mut self,
        tracks: &[DeezerTrackItem],
        start_idx: usize,
        shuffle: bool,
    ) {
        self.search_focused = false;
        if tracks.is_empty() {
            return;
        }
        let mut list = tracks.to_vec();
        // Çevrimdışıyken seçilenden başlayarak ilk çalınabilir parça.
        let start_idx = start_idx.min(list.len() - 1);
        let Some(start_idx) = (0..list.len())
            .map(|offset| (start_idx + offset) % list.len())
            .find(|&index| self.is_playable(list[index].id))
        else {
            self.notify_offline_miss();
            return;
        };
        let chosen_id = list[start_idx].id;

        if shuffle {
            self.shuffle_enabled = true;
            Self::shuffle_vec(&mut list, chosen_id);
        }

        let new_idx = list.iter().position(|t| t.id == chosen_id).unwrap_or(0);
        let track = list[new_idx].clone();
        self.queue = list;
        self.queue_index = Some(new_idx);
        self.select_track_optimistic(&track);
        self.sync_eq_live();
        self.engine
            .set_volume(if self.muted { 0.0 } else { self.volume });
        self.engine.send_command("eq_now");
        self.engine.play_track_id(track.id);
        self.pending_eq_reapply_until = Some(Instant::now() + Duration::from_secs(4));
        self.pending_eq_reapply_last = Some(Instant::now());
    }

    fn start_home_shuffle(&mut self) -> bool {
        let tracks = if !self.home_tracks.is_empty() {
            self.home_tracks.clone()
        } else {
            self.tracks.clone()
        };
        if tracks.is_empty() || !self.engine_ready {
            return false;
        }
        self.start_from_track_list(&tracks, 0, true);
        true
    }

    fn quick_shuffle_home(&mut self) {
        self.search_focused = false;
        if self.deezer_user_id.is_none() {
            self.prompt_for_deezer_login();
            return;
        }

        if !self.home_tracks.is_empty() || !self.tracks.is_empty() {
            if self.start_home_shuffle() {
                self.autoplay_after_home_fetch = false;
                self.autoplay_tracks_loaded = false;
            } else {
                self.autoplay_after_home_fetch = true;
                self.autoplay_tracks_loaded = true;
                self.action_notice =
                    Some((text(self.language, "Parça hazırlanıyor..."), Instant::now()));
            }
            return;
        }

        self.autoplay_after_home_fetch = true;
        self.autoplay_tracks_loaded = false;
        if !self.home_tracks_loading
            && let Some(playlist) = self.user_playlists.first().cloned()
        {
            self.open_home_playlist(&playlist, false);
        } else if !self.home_tracks_loading {
            self.home_tracks_loading = true;
            Self::spawn_home_tracks(self.bg_tx.clone());
        }
        self.action_notice = Some((text(self.language, "Parça hazırlanıyor..."), Instant::now()));
    }

    fn play_queue_index(&mut self, idx: usize) {
        self.search_focused = false;
        if let Some(track) = self.queue.get(idx).cloned() {
            if !self.is_playable(track.id) {
                self.notify_offline_miss();
                return;
            }
            self.queue_index = Some(idx);
            self.select_track_optimistic(&track);
            self.sync_eq_live();
            self.engine
                .set_volume(if self.muted { 0.0 } else { self.volume });
            self.engine.send_command("eq_now");
            self.engine.play_track_id(track.id);
            self.pending_eq_reapply_until = Some(Instant::now() + Duration::from_secs(4));
            self.pending_eq_reapply_last = Some(Instant::now());
        }
    }

    #[allow(dead_code)]
    fn _nocturne_eq_now_only(&self) {
        let _ = self.engine.send_command("eq_now");
    }

    fn toggle_shuffle(&mut self) {
        self.search_focused = false;
        self.shuffle_enabled = !self.shuffle_enabled;
        if self.shuffle_enabled && self.queue.len() > 1 {
            let current_id = self
                .queue_index
                .and_then(|i| self.queue.get(i))
                .map(|t| t.id)
                .unwrap_or(0);
            Self::shuffle_vec(&mut self.queue, current_id);
            self.queue_index = self.queue.iter().position(|t| t.id == current_id);
        }
    }

    fn shuffle_vec(list: &mut [DeezerTrackItem], keep_first_id: u64) {
        if list.len() <= 1 {
            return;
        }
        let mut seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);

        for i in (1..list.len()).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let j = (seed as usize) % (i + 1);
            list.swap(i, j);
        }

        if keep_first_id != 0
            && let Some(pos) = list.iter().position(|t| t.id == keep_first_id)
        {
            list.swap(0, pos);
        }
    }

    fn play_next(&mut self) {
        self.search_focused = false;
        if self.queue.is_empty() {
            self.state.is_playing = false;
            self.engine.send_command("stop");
            return;
        }
        let current = self.queue_index.unwrap_or(0).min(self.queue.len() - 1);
        if let Some(next) = self.adjacent_queue_index(current, true) {
            self.play_queue_index(next);
        } else {
            self.state.is_playing = false;
            self.state.current_time = 0.0;
            self.engine.send_command("stop");
        }
    }

    fn play_prev(&mut self) {
        self.search_focused = false;
        if self.state.current_time > 3.0 {
            self.state.current_time = 0.0;
            self.last_seek_at = Instant::now();
            self.engine.seek_to(0.0);
            return;
        }
        if self.queue.is_empty() {
            self.engine.send_command("prev");
            return;
        }
        let current = self.queue_index.unwrap_or(0).min(self.queue.len() - 1);
        if let Some(previous) = self.adjacent_queue_index(current, false) {
            self.play_queue_index(previous);
        } else {
            self.state.current_time = 0.0;
            self.last_seek_at = Instant::now();
            self.engine.seek_to(0.0);
        }
    }

    fn handle_track_ended(&mut self) {
        self.last_track_advance = Instant::now();
        self.last_seek_at = Instant::now();
        if self.repeat_mode == RepeatMode::One {
            if let Some(idx) = self.queue_index
                && idx < self.queue.len()
                && self.is_playable(self.queue[idx].id)
            {
                self.play_queue_index(idx);
                return;
            }
            let repeat_id = if self.target_track_id > 0 {
                self.target_track_id
            } else {
                self.state.track_id
            };
            if repeat_id > 0 && self.is_playable(repeat_id) {
                self.state.current_time = 0.0;
                self.state.is_playing = true;
                self.sync_eq_live();
                self.engine
                    .set_volume(if self.muted { 0.0 } else { self.volume });
                self.engine.play_track_id(repeat_id);
                return;
            }
            self.state.current_time = 0.0;
            self.state.is_playing = true;
            self.engine.send_command("restart");
            return;
        }
        self.play_next();
    }

    /// Parça kendiliğinden bitince çalınacak kuyruk konumu.
    fn gapless_next_index(&self) -> Option<usize> {
        let index =
            gapless::next_queue_index(self.queue.len(), self.queue_index, self.repeat_mode)?;
        if self.is_playable(self.queue[index].id) {
            return Some(index);
        }
        self.adjacent_queue_index(self.queue_index?, true)
    }

    fn gapless_next_track(&self) -> Option<u64> {
        self.gapless_next_index()
            .and_then(|index| self.queue.get(index))
            .map(|track| track.id)
    }

    /// Motor sıradaki parçaya kendiliğinden geçti: arayüzü yeni parçaya taşı.
    /// Motora yeni bir oynatma isteği gönderilmez.
    fn apply_gapless_advance(&mut self, track_id: u64) {
        let next = self
            .gapless_next_index()
            .and_then(|index| Some((index, self.queue.get(index)?.clone())))
            .filter(|(_, track)| track.id == track_id);
        self.engine.forget_next_track();
        match next {
            Some((index, track)) => {
                self.queue_index = Some(index);
                // Yazı alanının odağı kullanıcıda kalır (`play_queue_index`'ten farklı).
                self.select_track_optimistic(&track);
            }
            // Sıra tam geçiş anında değişti: doğru parçaya olağan yoldan geç.
            None => self.handle_track_ended(),
        }
    }

    fn stop_playback(&mut self) {
        self.state.is_playing = false;
        self.state.current_time = 0.0;
        self.target_track_id = 0;
        self.last_track_advance = Instant::now();
        self.discord_rpc.clear();
        self.lastfm.on_playback_state(
            self.state.track_id,
            &self.state.title,
            &self.state.artist,
            self.state.duration,
            false,
            false,
        );
        self.engine.send_command("stop");
    }

    fn remove_queue_item(&mut self, index: usize) {
        if index >= self.queue.len() {
            return;
        }
        self.search_focused = false;
        let was_current = self.queue_index == Some(index);
        self.queue.remove(index);

        self.queue_index = match self.queue_index {
            Some(current) if current > index => Some(current - 1),
            _ if was_current => {
                if self.queue.is_empty() {
                    None
                } else {
                    Some(index.min(self.queue.len() - 1))
                }
            }
            other => other,
        };

        if was_current && self.queue.is_empty() {
            self.stop_playback();
        }
    }

    fn clear_queue(&mut self) {
        self.search_focused = false;
        if self.queue.is_empty() {
            return;
        }
        self.queue.clear();
        self.queue_index = None;
        self.stop_playback();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        let typed_char = event.keystroke.key_char.as_deref();

        if self.new_playlist_open {
            if modifiers.control && key.eq_ignore_ascii_case("v") {
                if let Some(item) = cx.read_from_clipboard()
                    && let Some(text) = item.text()
                {
                    let cleaned: String = text
                        .chars()
                        .map(|c| {
                            if matches!(c, '\r' | '\n' | '\t') {
                                ' '
                            } else {
                                c
                            }
                        })
                        .collect();
                    let cleaned = cleaned.trim();
                    if !cleaned.is_empty() {
                        self.new_playlist_input.push_str(cleaned);
                        self.new_playlist_error = None;
                    }
                }
            } else if key == "escape" {
                self.close_new_playlist_modal();
            } else if key == "backspace" {
                self.new_playlist_input.pop();
                self.new_playlist_error = None;
            } else if key == "enter" {
                self.submit_new_playlist();
            } else if key == "space" {
                self.new_playlist_input.push(' ');
                self.new_playlist_error = None;
            } else if !modifiers.control
                && !modifiers.alt
                && let Some(ch) = typed_char
            {
                self.new_playlist_input.push_str(ch);
                self.new_playlist_error = None;
            }
            cx.notify();
            return;
        }

        if self.settings_modal_open {
            if key == "escape" {
                self.settings_modal_open = false;
                self.preset_name_focused = false;
                cx.notify();
                return;
            }
            if self.preset_name_focused && self.settings_tab == SettingsTab::Equalizer {
                if key == "backspace" {
                    self.eq_preset_input.pop();
                } else if key == "enter" {
                    self.save_preset_from_input();
                } else if key == "space" {
                    self.eq_preset_input.push(' ');
                } else if !modifiers.control
                    && !modifiers.alt
                    && let Some(ch) = typed_char
                {
                    self.eq_preset_input.push_str(ch);
                }
                cx.notify();
            }
            return;
        }

        if modifiers.alt && matches!(key, "left" | "arrowleft") {
            self.navigate_back();
            cx.notify();
            return;
        }
        if modifiers.alt && matches!(key, "right" | "arrowright") {
            self.navigate_forward();
            cx.notify();
            return;
        }

        if modifiers.control && key == "f" {
            self.search_focused = true;
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }

        if modifiers.control && key == "l" {
            self.search_focused = false;
            self.lyrics_drawer_open = !self.lyrics_drawer_open;
            if self.lyrics_drawer_open {
                self.queue_drawer_open = false;
            }
            cx.notify();
            return;
        }

        if modifiers.control && matches!(key, "left" | "arrowleft") {
            self.play_prev();
            cx.notify();
            return;
        }
        if modifiers.control && matches!(key, "right" | "arrowright") {
            self.play_next();
            cx.notify();
            return;
        }

        if self.search_focused {
            if modifiers.control && key.eq_ignore_ascii_case("v") {
                if let Some(item) = cx.read_from_clipboard()
                    && let Some(text) = item.text()
                {
                    let cleaned: String = text
                        .chars()
                        .map(|c| {
                            if matches!(c, '\r' | '\n' | '\t') {
                                ' '
                            } else {
                                c
                            }
                        })
                        .collect();
                    let cleaned = cleaned.trim();
                    if !cleaned.is_empty() {
                        if !self.search_query.is_empty() && !self.search_query.ends_with(' ') {
                            self.search_query.push(' ');
                        }
                        self.search_query.push_str(cleaned);
                    }
                    cx.notify();
                }
            } else if modifiers.control && key.eq_ignore_ascii_case("c") {
                if !self.search_query.is_empty() {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                        self.search_query.clone(),
                    ));
                }
            } else if modifiers.control && key.eq_ignore_ascii_case("x") {
                if !self.search_query.is_empty() {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                        self.search_query.clone(),
                    ));
                    self.search_query.clear();
                    cx.notify();
                }
            } else if modifiers.control && key == "backspace" {
                let trimmed = self.search_query.trim_end().len();
                self.search_query.truncate(trimmed);
                if let Some(pos) = self.search_query.rfind(' ') {
                    self.search_query.truncate(pos + 1);
                } else {
                    self.search_query.clear();
                }
                cx.notify();
            } else if key == "escape" {
                self.search_focused = false;
                cx.notify();
            } else if key == "backspace" {
                self.search_query.pop();
                cx.notify();
            } else if key == "enter" {
                self.search_focused = false;
                self.submit_search();
                cx.notify();
            } else if key == "space" {
                self.search_query.push(' ');
                cx.notify();
            } else if !modifiers.control
                && !modifiers.alt
                && let Some(ch) = typed_char
            {
                self.search_query.push_str(ch);
                cx.notify();
            }
            return;
        }

        let plus = matches!(key, "+" | "add" | "num_add") || typed_char == Some("+");
        let minus = matches!(key, "-" | "subtract" | "num_sub") || typed_char == Some("-");

        if key == "space" {
            self.toggle_playback();
            cx.notify();
        } else if key == "m" && !modifiers.control && !modifiers.alt {
            self.toggle_mute();
            cx.notify();
        } else if plus && !modifiers.control {
            self.adjust_volume(0.05);
            cx.notify();
        } else if minus && !modifiers.control {
            self.adjust_volume(-0.05);
            cx.notify();
        }
    }

    fn nav_item(
        item: &'static NavItemDef,
        active_cat: &SharedString,
        pal: ThemePalette,
        language: LanguageSetting,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let localized_category = if let Some((_, label)) = item.cat_title.split_once(" • ") {
            format!("{} • {}", text(language, "Keşfet"), text(language, label))
        } else {
            text(language, item.cat_title)
        };
        let is_active = active_cat.as_ref() == localized_category;
        let query = item.query;
        let label = item.label;
        ui::nav_row(
            item.id,
            "disc-3",
            None,
            text(language, label),
            is_active,
            pal,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            this.trigger_search(query, &localized_category);
            cx.notify();
        }))
    }

    fn activate_update_action(&mut self, cx: &mut Context<Self>) {
        match self.updater.state() {
            UpdateCheckState::Available(_) => match self.updater.download_update() {
                Ok(true) => {
                    self.action_notice = Some((
                        text(self.language, "Güncelleme indirilmeye başladı."),
                        Instant::now(),
                    ));
                }
                Ok(false) => {
                    self.action_notice = Some((
                        text(
                            self.language,
                            "İndirme dosyası bulunamadı; sürüm sayfası açıldı.",
                        ),
                        Instant::now(),
                    ));
                }
                Err(error) => {
                    self.action_notice = Some((
                        format!("{} {error}", text(self.language, "Hata:")),
                        Instant::now(),
                    ));
                }
            },
            UpdateCheckState::Downloaded { .. } => {
                // Linux'ta desteklenen paketler uygulama içinden kurulur; diğerleri açılır.
                #[cfg(target_os = "linux")]
                if self.updater.install_update() {
                    return;
                }
                if !self.updater.open_downloaded_file() {
                    self.action_notice = Some((
                        text(self.language, "İndirilen dosya açılamadı."),
                        Instant::now(),
                    ));
                }
            }
            #[cfg(target_os = "linux")]
            UpdateCheckState::InstallFailed { .. } => {
                self.updater.install_update();
            }
            // Otomatik yeniden başlatma başarısız olduysa düğme yeniden dener.
            #[cfg(target_os = "linux")]
            UpdateCheckState::Installed { restart_path, .. } => {
                self.restart_after_update(restart_path, cx);
            }
            _ => {
                let _ = cx;
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn restart_after_update(&mut self, restart_path: PathBuf, cx: &mut Context<Self>) {
        self.persist_before_exit();
        // GPUI eski süreç kapanınca verilen ikiliyi başlatır; iki örnek aynı anda
        // MPRIS adını ve WebKit verisini kullanmaz. Başlatılamazsa uygulama açık kalır.
        cx.set_restart_path(restart_path);
        cx.restart();
    }

    /// Üst çubuk ve ayarlardaki güncelleme düğmesinin etiketi.
    fn update_action_label(&self, state: &UpdateCheckState) -> Option<String> {
        match state {
            UpdateCheckState::Available(info) => Some(format!(
                "v{} {}",
                info.latest_version,
                text(self.language, "İndir")
            )),
            UpdateCheckState::Downloading { progress_pct, .. } => Some(format!(
                "{} %{progress_pct}",
                text(self.language, "İndiriliyor...")
            )),
            #[cfg(target_os = "linux")]
            UpdateCheckState::Downloaded { file_path, .. }
                if update_install::AssetFormat::from_path(file_path).is_some() =>
            {
                Some(text(self.language, "Kur ve Yeniden Başlat"))
            }
            UpdateCheckState::Downloaded { .. } => Some(text(self.language, "Kur / Klasörde Aç")),
            #[cfg(target_os = "linux")]
            UpdateCheckState::Installing { .. } => Some(text(self.language, "Kuruluyor...")),
            #[cfg(target_os = "linux")]
            UpdateCheckState::Installed { .. } => Some(text(self.language, "Yeniden Başlat")),
            #[cfg(target_os = "linux")]
            UpdateCheckState::InstallFailed { .. } => {
                Some(text(self.language, "Kurulumu Tekrar Dene"))
            }
            _ => None,
        }
    }

    #[cfg(target_os = "linux")]
    fn install_error_message(&self, error: &update_install::InstallError) -> String {
        use update_install::InstallError;
        let with_detail = |message: String, detail: &str| format!("{message} {detail}");
        match error {
            InstallError::Cancelled => text(
                self.language,
                "Kurulum iptal edildi: kimlik doğrulama penceresi kapatıldı.",
            ),
            InstallError::NotAuthorized(detail) => {
                with_detail(text(self.language, "Kurulum için yetki alınamadı:"), detail)
            }
            InstallError::PkexecMissing => text(
                self.language,
                "pkexec bulunamadı; indirilen dosyayı elle kurun.",
            ),
            InstallError::ToolMissing(tool) => {
                with_detail(text(self.language, "Gerekli araç bulunamadı:"), tool)
            }
            InstallError::UnsupportedAsset => {
                text(self.language, "Bu dosya türü uygulama içinden kurulamıyor.")
            }
            InstallError::ManagedBinary(path) => with_detail(
                text(
                    self.language,
                    "Bu kopya paket yöneticisine ait; arşivle güncellenmedi:",
                ),
                &path.display().to_string(),
            ),
            InstallError::ImmutableSystem => text(self.language, RPM_OSTREE_UPDATE_HINT),
            InstallError::Failed(detail) => {
                with_detail(text(self.language, "Kurulum başarısız:"), detail)
            }
        }
    }

    fn render_home(
        &mut self,
        pal: ThemePalette,
        grid_columns: u16,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hour = chrono::Local::now().hour() as u8;
        let greeting = if hour < 6 {
            text(self.language, "İyi Geceler")
        } else if hour < 12 {
            text(self.language, "Günaydın")
        } else if hour < 18 {
            text(self.language, "İyi Günler")
        } else {
            text(self.language, "İyi Akşamlar")
        };
        // İki platformda da sabit bir iddia değil, açık akışın durumu gösterilir.
        let engine_summary = text(self.language, &self.audio_diag.badge);

        let genre_data = [
            ("Drift Phonk", "Bass-heavy night drive", "Drift Phonk"),
            (
                "Hi-Fi / Audiophile Test",
                "Listen closer",
                "Daft Punk Random Access Memories",
            ),
            ("Dark Pop & Trap", "After-hours essentials", "Dark Pop"),
            (
                "Caucasian & Russian",
                "Caucasian and Russian hits",
                "Babek Mamedrzaev",
            ),
            ("Türkçe Hip-Hop", "Yeni nesil Türkçe rap", "Türkçe Rap"),
            (
                "Late Night Synthwave",
                "Neon-lit synth journeys",
                "Late Night Synthwave",
            ),
        ];
        let language = self.language;
        let render_genre_card =
            |index: usize,
             (label, description, query): (&'static str, &'static str, &'static str)| {
                let route_label = format!("{} • {}", text(language, "Keşfet"), label);
                // Kenarlıksız yüzey kartı: üzerine gelince bir ton açılır.
                ui::kit::interactive_card(
                    ElementId::Name(format!("home-genre-{index}").into()),
                    ui::kit::Surface::Container,
                    &pal,
                )
                .min_w(px(0.0))
                .h(px(72.0))
                .px(px(14.0))
                .flex()
                .items_center()
                .gap(px(12.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.open_home_genre(query, &route_label);
                    cx.notify();
                }))
                .child(ui::kit::icon_tile(
                    40.0,
                    pal.primary_container,
                    "disc-3",
                    pal.on_primary_container,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .text_size(px(ui::TEXT_CARD_TITLE))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(text(language, label)),
                        )
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .text_size(px(ui::TEXT_CARD_SUBTITLE))
                                .text_color(rgb(pal.text_secondary))
                                .child(text(language, description)),
                        ),
                )
            };
        // Hızlı erişim kartının ortak gövdesi: simge kutusu, başlık (+ sayı), oynat işareti.
        let quick_access_body = |tile: gpui::Div, title: String, count: Option<u32>| {
            div()
                .w_full()
                .h_full()
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(tile)
                // Başlık + parça sayısı: aynı adlı listeler (ör. iki
                // "Favorite Songs") kartlarda ayırt edilebilsin.
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .text_size(px(ui::TEXT_CARD_TITLE))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(title),
                        )
                        .when_some(count.filter(|n| *n > 0), |col, n| {
                            col.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .text_size(px(ui::TEXT_CARD_SUBTITLE))
                                    .font_features(ui::tabular_nums())
                                    .text_color(rgb(pal.text_muted))
                                    .child(lucide_icon("music", 11.0, rgb(pal.text_muted)))
                                    .child(format!("{n}")),
                            )
                        }),
                )
                .child(ui::kit::play_badge(28.0, &pal))
        };
        let render_home_playlist = |index: usize, playlist: &UserPlaylist| {
            let playlist = playlist.clone();
            let selected_playlist = playlist.clone();
            let (tile_bg, tile_fg) = if index % 2 == 0 {
                (pal.primary_container, pal.on_primary_container)
            } else {
                (pal.surface_high, pal.text_secondary)
            };
            ui::kit::interactive_card(
                ElementId::Name(format!("home-playlist-{}", playlist.id).into()),
                ui::kit::Surface::Container,
                &pal,
            )
            .min_w(px(0.0))
            .h(px(ui::TRACK_ROW_HEIGHT + 4.0))
            .pl(px(10.0))
            .pr(px(12.0))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open_home_playlist(&selected_playlist, true);
                cx.notify();
            }))
            .child(quick_access_body(
                ui::kit::icon_tile(ui::COVER_TILE, tile_bg, "list-music", tile_fg),
                playlist.title.clone(),
                Some(u32::try_from(playlist.nb_tracks).unwrap_or(u32::MAX)),
            ))
        };

        let scroll_bounds = self.home_scroll_handle.bounds();
        let scroll_height: f32 = scroll_bounds.size.height.into();
        let max_scroll: f32 = self.home_scroll_handle.max_offset().y.into();
        let current_scroll: f32 = self.home_scroll_handle.offset().y.into();
        let scrollbar_thumb_height = if scroll_height > 0.0 {
            (scroll_height * scroll_height / (scroll_height + max_scroll.max(0.0)))
                .max(26.0)
                .min(scroll_height)
        } else {
            0.0
        };
        let scrollbar_thumb_top = if max_scroll > 0.0 {
            (scroll_height - scrollbar_thumb_height)
                * (-current_scroll / max_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };

        // Karşılama kartı: vurgu tonundan kart yüzeyine yumuşak geçiş, kenarlıksız.
        let hero_from = ui::kit::solid(crate::theme::mix(pal.surface_container, pal.accent, 0.42));
        let hero_to = ui::kit::solid(pal.surface_container);
        let content = div()
            .id("home-content-stack")
            .flex()
            .flex_col()
            .w_full()
            .h_auto()
            .gap(px(ui::SECTION_GAP))
            .pb(px(48.0))
            .child(
                div()
                    .relative()
                    .w_full()
                    .h_auto()
                    .px(px(28.0))
                    .py(px(26.0))
                    .rounded(px(ui::kit::RADIUS_LG + 4.0))
                    .bg(gpui::linear_gradient(
                        110.0,
                        gpui::linear_color_stop(rgba(hero_from), 0.0),
                        gpui::linear_color_stop(rgba(hero_to), 1.0),
                    ))
                    .shadow(ui::kit::elevation(1))
                    // Dar orta panelde düğme metnin altına iner; ikisi asla çakışmaz.
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(220.0))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(px(30.0))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(greeting),
                            )
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(text(self.language, "Müziğin, kendi ritminde.")),
                            )
                            .child(
                                div()
                                    .mt(px(6.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(px(11.5))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(rgb(pal.on_primary_container))
                                    .child(lucide_icon(
                                        "headphones",
                                        13.0,
                                        rgb(pal.on_primary_container),
                                    ))
                                    .child(engine_summary),
                            ),
                    )
                    .child(
                        ui::kit::button(
                            "home-quick-shuffle",
                            ui::kit::ButtonVariant::Filled,
                            ui::kit::ControlSize::Medium,
                            Some("shuffle"),
                            text(self.language, "Hızlı Karışık Çal"),
                            &pal,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.quick_shuffle_home();
                            cx.notify();
                        })),
                    ),
            )
            .child(
                ui::kit::section()
                    .child(ui::kit::section_header(
                        text(self.language, "Hızlı Erişim"),
                        Some(text(self.language, "Çalma listelerin").into()),
                        &pal,
                    ))
                    .when(self.user_playlists.is_empty(), |container| {
                        container.child(
                            ui::kit::card(ui::kit::Surface::Container, &pal)
                                .p(px(14.0))
                                .text_size(px(12.0))
                                .text_color(rgb(pal.text_secondary))
                                .child(text(self.language, "Kişisel listelerin burada görünecek.")),
                        )
                    })
                    // Hızlı erişim: "Beğenilen Şarkılar" + en fazla 5 liste.
                    // Boş hücreler ızgara tarafından korunur; dolgu div'lerine gerek yok.
                    .child(
                        div()
                            .grid()
                            .grid_cols(grid_columns)
                            .w_full()
                            .gap(px(ui::CARD_GAP))
                            .child(
                                ui::kit::interactive_card(
                                    "home-loved-tracks",
                                    ui::kit::Surface::Container,
                                    &pal,
                                )
                                .min_w(px(0.0))
                                .h(px(ui::TRACK_ROW_HEIGHT + 4.0))
                                .pl(px(10.0))
                                .pr(px(12.0))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_home_loved_tracks();
                                    cx.notify();
                                }))
                                .child(quick_access_body(
                                    ui::kit::icon_tile(
                                        ui::COVER_TILE,
                                        pal.primary_container,
                                        "heart-filled",
                                        pal.accent_bright,
                                    ),
                                    text(self.language, "Beğenilen Şarkılar"),
                                    None,
                                )),
                            )
                            .children(
                                self.user_playlists
                                    .iter()
                                    .take(5)
                                    .enumerate()
                                    .map(|(index, playlist)| render_home_playlist(index, playlist)),
                            ),
                    ),
            )
            .child(
                ui::kit::section()
                    .child(ui::kit::section_header(
                        text(self.language, "Türler ve Ruh Halleri"),
                        None,
                        &pal,
                    ))
                    .child(
                        div()
                            .grid()
                            .grid_cols(grid_columns)
                            .w_full()
                            .gap(px(ui::CARD_GAP))
                            .children(
                                genre_data
                                    .iter()
                                    .enumerate()
                                    .map(|(index, genre)| render_genre_card(index, *genre)),
                            ),
                    ),
            )
            // Öne çıkan parçalar: tek bir gruplu liste kartı (Material liste).
            .child(
                ui::kit::section()
                    .child(ui::kit::section_header(
                        text(self.language, "Öne Çıkan Parçalar"),
                        Some(
                            if self.home_tracks_loading {
                                text(self.language, "Öneriler yükleniyor...")
                            } else {
                                text(self.language, "Deezer listelerinden")
                            }
                            .into(),
                        ),
                        &pal,
                    ))
                    .when(!self.home_tracks.is_empty(), |section| {
                        section.child(
                            ui::kit::card(ui::kit::Surface::Container, &pal)
                                .w_full()
                                .p(px(6.0))
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .children(self.home_tracks.iter().take(20).enumerate().map(
                                    |(index, track)| {
                                        let track_id = track.id;
                                        let title = track.title.clone();
                                        let artist = track.artist.name.clone();
                                        let album = track.album.title.clone();
                                        let subtitle = if album.is_empty() {
                                            artist
                                        } else {
                                            format!("{artist} • {album}")
                                        };
                                        let cover = self.covers.lookup(track.album.best_cover_url());
                                        let has_cover = cover.is_some();
                                        let track_entity = cx.entity();
                                        let favorite_entity = cx.entity();
                                        let playlist_entity = cx.entity();
                                        let liked = self.liked_track_ids.contains(&track_id);
                                        div()
                                            .id(ElementId::Name(
                                                format!("home-track-{track_id}").into(),
                                            ))
                                            .w_full()
                                            .h(px(ui::TRACK_ROW_HEIGHT))
                                            .flex_shrink_0()
                                            .px(px(8.0))
                                            .rounded(px(ui::kit::RADIUS_SM))
                                            .hover(|style| style.bg(rgb(pal.surface_high)))
                                            .active(|style| style.bg(rgb(pal.surface_highest)))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .gap(px(ui::TRACK_ROW_INNER_GAP + 1.0))
                                            .on_click(move |_, _, cx| {
                                                let _ = track_entity.update(cx, |this, cx| {
                                                    let tracks = this.home_tracks.clone();
                                                    this.start_from_track_list(
                                                        &tracks, index, false,
                                                    );
                                                    cx.notify();
                                                });
                                            })
                                            .child(
                                                div()
                                                    .w(px(ui::COVER_ROW + 2.0))
                                                    .h(px(ui::COVER_ROW + 2.0))
                                                    .flex_shrink_0()
                                                    .rounded(px(6.0))
                                                    .bg(rgb(pal.surface_high))
                                                    .overflow_hidden()
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .when_some(cover, |cover_box, cover| {
                                                        cover_box.child(img(cover.image).size_full())
                                                    })
                                                    .when(!has_cover, |cover_box| {
                                                        cover_box.child(lucide_icon(
                                                            "music",
                                                            15.0,
                                                            rgb(pal.text_muted),
                                                        ))
                                                    }),
                                            )
                                            .child(ui::track_text_block(
                                                title,
                                                subtitle,
                                                rgb(pal.text_primary),
                                                rgb(pal.text_secondary),
                                            ))
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(2.0))
                                                    .child(
                                                        ui::duration_label(
                                                            track.duration as f64,
                                                            rgb(pal.text_muted),
                                                        )
                                                        .mr(px(6.0)),
                                                    )
                                                    .child(
                                                        ui::kit::icon_button_tinted(
                                                            ElementId::Name(
                                                                format!("home-favorite-{track_id}")
                                                                    .into(),
                                                            ),
                                                            if liked { "heart-filled" } else { "heart" },
                                                            ui::kit::CONTROL_SM,
                                                            if liked {
                                                                pal.accent_bright
                                                            } else {
                                                                pal.text_secondary
                                                            },
                                                            &pal,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            let _ = favorite_entity.update(
                                                                cx,
                                                                |this, cx| {
                                                                    cx.stop_propagation();
                                                                    this.toggle_search_track_favorite(
                                                                        track_id,
                                                                    );
                                                                    cx.notify();
                                                                },
                                                            );
                                                        }),
                                                    )
                                                    .child(
                                                        ui::kit::icon_button(
                                                            ElementId::Name(
                                                                format!("home-add-{track_id}").into(),
                                                            ),
                                                            "list-plus",
                                                            ui::kit::CONTROL_SM,
                                                            ui::kit::IconButtonStyle::Standard,
                                                            &pal,
                                                        )
                                                        .on_click(move |_, _, cx| {
                                                            let _ = playlist_entity.update(
                                                                cx,
                                                                |this, cx| {
                                                                    cx.stop_propagation();
                                                                    this.open_track_playlist_picker(
                                                                        track_id,
                                                                    );
                                                                    cx.notify();
                                                                },
                                                            );
                                                        }),
                                                    ),
                                            )
                                    },
                                )),
                        )
                    }),
            );

        div()
            .id("home-scroll-wrapper")
            .flex_1()
            .h_full()
            .min_h(px(0.0))
            .w_full()
            .flex()
            .overflow_hidden()
            .child(
                div()
                    .id("home-scroll-container")
                    .flex_1()
                    .h_full()
                    .min_h(px(0.0))
                    .w_full()
                    .overflow_y_scroll()
                    .p(px(ui::HOME_CONTENT_PAD))
                    .track_scroll(&self.home_scroll_handle)
                    .child(content),
            )
            .child(
                div()
                    .id("home-scrollbar-track")
                    .relative()
                    .w(px(5.0))
                    .h_full()
                    .when(max_scroll > 0.0, |track| {
                        track.child(
                            div()
                                .id("home-scrollbar-thumb")
                                .absolute()
                                .top(px(scrollbar_thumb_top))
                                .left_0()
                                .right_0()
                                .h(px(scrollbar_thumb_height))
                                .rounded(px(3.0))
                                .bg(rgb(pal.border_strong)),
                        )
                    }),
            )
    }
}

/// Üst çubuktaki etkileşimli grup; özel başlık çubuğunda sürükleme başlatmaz.
fn titlebar_item<E: InteractiveElement>(element: E) -> E {
    #[cfg(target_os = "linux")]
    let element = window_chrome::swallow_titlebar_press(element);
    element
}

impl Focusable for NocturneApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NocturneApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.update_window_state(window);
        // Yeni kare kurulmadan önce, bellekten atılan kapakların GPU dokusunu bırak.
        for image in self.covers.take_retired() {
            let _ = window.drop_image(image);
        }
        let pal = self.theme_id.palette();
        let now_playing_cover = self.covers.lookup(&self.cached_artwork_url);
        let ambient_hex = now_playing_cover
            .as_ref()
            .and_then(|cover| cover.ambient)
            .unwrap_or(pal.accent);
        let can_back = self.can_navigate_back();
        let can_forward = self.can_navigate_forward();

        let progress_ratio = if let Some(ratio) = self.seek_drag_ratio {
            ratio
        } else if self.state.duration > 0.0 {
            (self.state.current_time / self.state.duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        // Sürüklerken geçen süre etiketi önizleme konumunu gösterir.
        let shown_time = match self.seek_drag_ratio {
            Some(ratio) => ratio as f64 * self.state.duration,
            None => self.state.current_time,
        };

        let title_text = if self.state.title.is_empty() {
            text(self.language, "Parça Seçilmedi")
        } else {
            self.state.title.clone()
        };

        let artist_text = if self.state.artist.is_empty() {
            text(self.language, "Listeden bir şarkıya tıkla veya arama yap")
        } else {
            self.state.artist.clone()
        };

        let search_display = if self.search_query.is_empty() {
            text(self.language, "Sanatçı, şarkı veya albüm ara (Enter)...")
        } else {
            format!("{}|", self.search_query)
        };

        let win_width: f32 = window.viewport_size().width.into();
        let win_height: f32 = window.viewport_size().height.into();
        // Dar pencerede ana sayfa ızgaraları 3 yerine 2 sütuna iner.
        let home_grid_columns = ui::home_grid_columns(win_width);
        // Başlık çubuğunu uygulama çiziyorsa (ör. GNOME Wayland) `Some`; düğmeler,
        // sürükleme ve boyutlandırma şeritleri bu tek karara bağlıdır.
        #[cfg(target_os = "linux")]
        let client_tiling = window_chrome::client_tiling(window);
        #[cfg(target_os = "linux")]
        let window_controls_width = client_tiling.map_or(0.0, |_| window_chrome::CONTROLS_WIDTH);
        #[cfg(not(target_os = "linux"))]
        let window_controls_width = 0.0;
        // Dar pencerede üst çubuk düğmeleri yalnızca simgeye iner.
        let compact_topbar = win_width - window_controls_width < ui::TOPBAR_COMPACT_BELOW;
        // Dar orta panelde "Karışık Çal" yalnızca simgeye iner.
        let compact_page_actions =
            ui::centre_content_width(win_width) < ui::PAGE_ACTIONS_COMPACT_BELOW;
        // Alt çubuk isabet hesapları; düzen sabitleri ui.rs içinde.
        let volume_slider_right = ui::volume_slider_right(win_width);
        let effective_volume = if self.muted {
            0.0
        } else {
            self.volume.clamp(0.0, 1.0)
        };
        let active_queue_id = self
            .queue_index
            .and_then(|i| self.queue.get(i))
            .map(|t| t.id)
            .unwrap_or(self.target_track_id);
        let in_playlist_view = self.selected_playlist_id.is_some();
        let is_home = matches!(
            self.nav_history.get(self.nav_cursor),
            Some(BrowseRoute::Home)
        );
        let loved_active = self.loading_loved_tracks
            || self
                .active_category
                .as_ref()
                .starts_with(&text(self.language, "Beğenilen Şarkılar"));
        let (_, _, scrollbar_max_offset, scrollbar_thumb_height, scrollbar_thumb_top) =
            self.track_list_scrollbar_metrics();
        let show_track_list_scrollbar = scrollbar_max_offset > 0.0 || self.tracks.len() > 10;
        let update_action_label = self.update_action_label(&self.updater_state);
        #[cfg(target_os = "linux")]
        let deps_banner = self.render_linux_deps_banner(&pal, cx);
        #[cfg(not(target_os = "linux"))]
        let deps_banner: Option<gpui::AnyElement> = None;

        div()
            .id("nocturne-root")
            .font_family("Inter")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_move(cx.listener(move |this, evt: &MouseMoveEvent, _, cx| {
                if this.seek_drag_ratio.is_some() {
                    // Sürükleme önizlemesi: yalnız görünüm; arama bırakınca yapılır.
                    let move_x: f32 = evt.position.x.into();
                    this.seek_drag_ratio = Some(ui::seek_ratio_at(move_x, win_width));
                    cx.notify();
                }
                if this.volume_dragging {
                    let move_x: f32 = evt.position.x.into();
                    this.set_volume_from_mouse_x(move_x, volume_slider_right);
                    cx.notify();
                }
                if this.track_list_scrollbar_dragging {
                    let move_y: f32 = evt.position.y.into();
                    this.set_track_list_scrollbar_from_y(move_y, this.scrollbar_drag_start_y);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    let mut should_notify = false;
                    if let Some(ratio) = this.seek_drag_ratio.take() {
                        this.commit_seek(ratio);
                        should_notify = true;
                    }
                    if this.track_list_scrollbar_dragging {
                        this.track_list_scrollbar_dragging = false;
                        should_notify = true;
                    }
                    if this.volume_dragging {
                        this.volume_dragging = false;
                        this.save_config();
                        should_notify = true;
                    }
                    if should_notify {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                cx.listener(|this, _, _, cx| {
                    this.navigate_back();
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, _, cx| {
                    this.navigate_forward();
                    cx.notify();
                }),
            )
            .relative()
            .flex()
            .flex_col()
            .size_full()
            // Sayfa zemini: yüzen paneller bunun üzerinde durur.
            .bg(rgb(pal.surface))
            .text_color(rgb(pal.text_primary))
            // 1. ÜST AUDIOPHILE DURUM, TEMA VE ARAMA BARI
            // 32 px kontroller; arama hapı dar pencerede sıkışmayı üstlenir,
            // panel düğmeleri dar pencerede yalnızca simgeye iner.
            .child({
                let top_bar = div()
                    .id("top-bar")
                    .h(px(ui::TOPBAR_H))
                    .px(px(16.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        titlebar_item(div())
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_size(px(14.5))
                                    .text_color(rgb(pal.accent_bright))
                                    .child("NOCTURNE"),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(2.0))
                                    .child(if can_back {
                                        ui::kit::icon_button(
                                            "nav-history-back",
                                            "chevron-left",
                                            ui::kit::CONTROL_SM,
                                            ui::kit::IconButtonStyle::Standard,
                                            &pal,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.navigate_back();
                                            cx.notify();
                                        }))
                                    } else {
                                        ui::kit::icon_button_disabled(
                                            "nav-history-back",
                                            "chevron-left",
                                            ui::kit::CONTROL_SM,
                                            &pal,
                                        )
                                    })
                                    .child(if can_forward {
                                        ui::kit::icon_button(
                                            "nav-history-forward",
                                            "chevron-right",
                                            ui::kit::CONTROL_SM,
                                            ui::kit::IconButtonStyle::Standard,
                                            &pal,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.navigate_forward();
                                            cx.notify();
                                        }))
                                    } else {
                                        ui::kit::icon_button_disabled(
                                            "nav-history-forward",
                                            "chevron-right",
                                            ui::kit::CONTROL_SM,
                                            &pal,
                                        )
                                    }),
                            )
                            .child(
                                // Ses durumu: doğrulanmış özel modda başarı tonunda.
                                if self.audio_diag.exclusive_verified {
                                    ui::kit::button(
                                        "status-badge-pill",
                                        ui::kit::ButtonVariant::Success,
                                        ui::kit::ControlSize::Small,
                                        Some("headphones"),
                                        text(self.language, &self.audio_diag.badge),
                                        &pal,
                                    )
                                } else {
                                    ui::kit::chip(
                                        "status-badge-pill",
                                        Some("headphones"),
                                        text(self.language, &self.audio_diag.badge),
                                        false,
                                        &pal,
                                    )
                                }
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_focused = false;
                                    this.settings_modal_open = true;
                                    Self::spawn_device_scan(this.bg_tx.clone());
                                    cx.notify();
                                })),
                            ),
                    )
                    .child(
                        titlebar_item(div())
                            .id("search-box")
                            .flex_1()
                            // Dar pencerede üst çubuktaki sıkışmayı arama kutusu üstlenir.
                            .min_w(px(0.0))
                            .max_w(px(420.0))
                            .h(px(ui::kit::CONTROL_SM + 4.0))
                            .pl(px(14.0))
                            .pr(px(6.0))
                            .rounded(px(ui::kit::RADIUS_FULL))
                            .bg(rgb(if self.search_focused {
                                pal.surface_highest
                            } else {
                                pal.surface_high
                            }))
                            // Kenarlık her zaman 1 px: odaklanınca boyut değişmez, yalnız renk.
                            .border_1()
                            .border_color(if self.search_focused {
                                rgb(pal.accent_bright)
                            } else {
                                rgba(ui::kit::TRANSPARENT)
                            })
                            .hover(|s| s.bg(rgb(pal.surface_highest)))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .cursor_text()
                            .on_click(cx.listener(|this, _, window, cx| {
                                if this.new_playlist_open {
                                    return;
                                }
                                this.search_focused = true;
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .items_center()
                                    .gap(px(8.0))
                                    .overflow_hidden()
                                    .child(
                                        lucide_icon(
                                            "search",
                                            15.0,
                                            rgb(if self.search_focused {
                                                pal.accent_bright
                                            } else {
                                                pal.text_secondary
                                            }),
                                        )
                                        .flex_shrink_0(),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            // Yazarken imleç ("|") sonda görünür kalsın diye
                                            // başından, yer tutucu metinde sonundan kesilir.
                                            .map(|t| {
                                                if self.search_query.is_empty() {
                                                    t.text_ellipsis()
                                                } else {
                                                    t.text_ellipsis_start()
                                                }
                                            })
                                            .text_size(px(12.5))
                                            .text_color(if self.search_query.is_empty() {
                                                rgb(pal.text_secondary)
                                            } else {
                                                rgb(pal.text_primary)
                                            })
                                            .child(search_display),
                                    ),
                            )
                            .when(!self.search_query.is_empty(), |box_div| {
                                box_div.child(
                                    ui::kit::icon_button(
                                        "clear-search-btn",
                                        "x",
                                        24.0,
                                        ui::kit::IconButtonStyle::Standard,
                                        &pal,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.search_query.clear();
                                        cx.notify();
                                    })),
                                )
                            }),
                    )
                    .child(
                        titlebar_item(div())
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(4.0))
                            .when_some(update_action_label, |bar, label| {
                                bar.child(
                                    ui::kit::button(
                                        "topbar-update-available",
                                        ui::kit::ButtonVariant::Success,
                                        ui::kit::ControlSize::Small,
                                        Some("download"),
                                        label,
                                        &pal,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.search_focused = false;
                                        this.activate_update_action(cx);
                                        cx.notify();
                                    })),
                                )
                            })
                            .child(
                                ui::kit::toggle_button(
                                    "quick-theme-cycle",
                                    "palette",
                                    (!compact_topbar).then(|| self.theme_id.label().into()),
                                    false,
                                    &pal,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_focused = false;
                                    this.theme_id = this.theme_id.next();
                                    this.save_config();
                                    cx.notify();
                                })),
                            )
                            .child(
                                ui::kit::toggle_button(
                                    "toggle-lyrics-drawer",
                                    "music",
                                    (!compact_topbar).then(|| text(self.language, "Sözler").into()),
                                    self.lyrics_drawer_open,
                                    &pal,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_focused = false;
                                    this.lyrics_drawer_open = !this.lyrics_drawer_open;
                                    if this.lyrics_drawer_open {
                                        this.queue_drawer_open = false;
                                    }
                                    cx.notify();
                                })),
                            )
                            .child(
                                ui::kit::toggle_button(
                                    "toggle-queue-drawer",
                                    "list-music",
                                    Some(if compact_topbar {
                                        // Dar pencerede yalnız simge + sayı.
                                        format!("{}", self.queue.len()).into()
                                    } else {
                                        format!(
                                            "{} ({})",
                                            text(self.language, "Sıra"),
                                            self.queue.len()
                                        )
                                        .into()
                                    }),
                                    self.queue_drawer_open,
                                    &pal,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_focused = false;
                                    this.queue_drawer_open = !this.queue_drawer_open;
                                    if this.queue_drawer_open {
                                        this.lyrics_drawer_open = false;
                                    }
                                    cx.notify();
                                })),
                            )
                            .child(
                                ui::kit::toggle_button(
                                    "open-unified-settings",
                                    "settings",
                                    (!compact_topbar).then(|| text(self.language, "Ayarlar").into()),
                                    self.settings_modal_open,
                                    &pal,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_focused = false;
                                    this.settings_modal_open = !this.settings_modal_open;
                                    if this.settings_modal_open {
                                        Self::spawn_device_scan(this.bg_tx.clone());
                                    }
                                    cx.notify();
                                })),
                            )
                            .child(
                                ui::kit::toggle_button(
                                    "toggle-deezer-web",
                                    if self.login_window_open {
                                        "log-out"
                                    } else {
                                        "circle-user-round"
                                    },
                                    (!compact_topbar).then(|| {
                                        if self.login_window_open {
                                            text(self.language, "Oturumu Gizle")
                                        } else {
                                            text(self.language, "Deezer Oturumu")
                                        }
                                        .into()
                                    }),
                                    self.login_window_open,
                                    &pal,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.search_focused = false;
                                    this.login_window_open =
                                        this.engine.toggle_login_window();
                                    cx.notify();
                                })),
                            ),
                    );
                #[cfg(target_os = "linux")]
                let top_bar = top_bar.when(client_tiling.is_some(), |bar| {
                    window_chrome::titlebar_gestures(bar, cx)
                        .child(window_chrome::window_controls(window, &pal))
                });
                top_bar
            })
            // EKSİK LİNUX MEDYA BAĞIMLILIKLARI UYARISI
            .children(deps_banner)
            // ARAMA GEÇMİŞİ HIZLI ERİŞİM
            .when(!self.search_history.is_empty(), |root| {
                root.child(
                    // Material öneri çipleri; sığmayanlar sağda kırpılır.
                    div()
                        .h(px(40.0))
                        .px(px(16.0))
                        .pb(px(6.0))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .overflow_hidden()
                        .child(
                            div()
                                .flex_shrink_0()
                                .whitespace_nowrap()
                                .text_size(px(10.5))
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(pal.text_muted))
                                .child(text(self.language, "ARAMA GEÇMİŞİ")),
                        )
                        .children(self.search_history.iter().enumerate().map(
                            |(idx, entry)| {
                                let query = entry.clone();
                                let label = entry.clone();
                                ui::kit::chip(
                                    ElementId::Name(format!("search-history-{idx}").into()),
                                    Some("search"),
                                    label,
                                    false,
                                    &pal,
                                )
                                .max_w(px(220.0))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.use_history_query(query.clone());
                                    cx.notify();
                                }))
                            },
                        )),
                )
            })
            // 2. ORTA ÇALIŞMA ALANI: sayfa zemini üzerinde üç yüzen panel.
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .p(px(ui::PANE_GAP))
                    .pt(px(0.0))
                    .gap(px(ui::PANE_GAP))
                    .overflow_hidden()
                    // SOL KENAR ÇUBUĞU
                    .child(
                        ui::kit::pane(&pal)
                            .id("left-sidebar-scroll")
                            .w(px(ui::SIDEBAR_W))
                            .flex_shrink_0()
                            .p(px(12.0))
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .overflow_y_scroll()
                            .child(ui::kit::overline(text(self.language, "KİTAPLIĞIM"), &pal))
                            .child(
                                ui::nav_row(
                                    "nav-home",
                                    "home",
                                    None,
                                    text(self.language, "Ana Sayfa"),
                                    is_home,
                                    pal,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.apply_route(BrowseRoute::Home, true);
                                    cx.notify();
                                })),
                            )
                            .child(
                                // Kalp ikonu her durumda vurgu renginde kalır.
                                ui::nav_row(
                                    "nav-loved-tracks",
                                    "heart-filled",
                                    Some(rgb(pal.accent_bright)),
                                    text(self.language, "Beğenilen Şarkılar"),
                                    loved_active,
                                    pal,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.open_loved_tracks();
                                    cx.notify();
                                })),
                            )
                            .children(self.render_offline_nav(pal, cx))
                            .child(
                                ui::kit::overline(text(self.language, "HIZLI KATEGORİLER"), &pal)
                                    .mt(px(14.0)),
                            )
                            .child(Self::nav_item(
                                &NAV_PHONK,
                                &self.active_category,
                                pal,
                                self.language,
                                cx,
                            ))
                            .child(Self::nav_item(
                                &NAV_CAUCASIAN,
                                &self.active_category,
                                pal,
                                self.language,
                                cx,
                            ))
                            .child(Self::nav_item(
                                &NAV_DARKPOP,
                                &self.active_category,
                                pal,
                                self.language,
                                cx,
                            ))
                            .child(Self::nav_item(
                                &NAV_FLAC_TEST,
                                &self.active_category,
                                pal,
                                self.language,
                                cx,
                            ))
                            .child(Self::nav_item(
                                &NAV_TR_RAP,
                                &self.active_category,
                                pal,
                                self.language,
                                cx,
                            ))
                            // Bölüm başlığı: soluk etiket + sıkışık tonlu "+" (yeni liste) ve yenile.
                            .child(
                                div()
                                    .mt(px(14.0))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(6.0))
                                    .child(
                                        ui::kit::overline(
                                            text(self.language, "ÇALMA LİSTELERİM"),
                                            &pal,
                                        )
                                        .flex_shrink_1()
                                        .min_w(px(0.0))
                                        .overflow_hidden()
                                        .text_ellipsis(),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap(px(2.0))
                                            .child(
                                                // 225 px kenar çubuğunda etiketli "+ Yeni" başlığı
                                                // kırpıyordu; yuvarlak tonlu "+" başlığı tam bırakır.
                                                ui::kit::icon_button(
                                                    "new-playlist-btn",
                                                    "plus",
                                                    ui::kit::CONTROL_XS,
                                                    ui::kit::IconButtonStyle::Tonal,
                                                    &pal,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.open_new_playlist_modal(None);
                                                    cx.notify();
                                                })),
                                            )
                                            .child(
                                                ui::kit::icon_button(
                                                    "refresh-playlists-btn",
                                                    "refresh-cw",
                                                    ui::kit::CONTROL_XS,
                                                    ui::kit::IconButtonStyle::Standard,
                                                    &pal,
                                                )
                                                .on_click(cx.listener(|this, _, _, _| {
                                                    this.engine.refresh_playlists();
                                                })),
                                            ),
                                    ),
                            )
                            .children(self.user_playlists.iter().enumerate().map(|(i, pl)| {
                                let pl_clone = pl.clone();
                                let pl_id = pl.id;
                                let is_sel = self.selected_playlist_id == Some(pl.id);
                                let confirming_delete = matches!(self.delete_confirm_playlist, Some((id, _)) if id == pl.id);
                                let row_language = self.language;
                                let pl_color = rgb(ui::nav_text_color(is_sel, &pal));
                                // Gezinme haplarıyla aynı kabuk: 36 px, etkinken ton kabında.
                                ui::nav_pill(
                                    ElementId::Name(format!("user-pl-{i}-{}", pl.id).into()),
                                    is_sel,
                                    pal,
                                )
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_playlist(&pl_clone);
                                        cx.notify();
                                    }))
                                    // Sol: ikon + başlık (uzun başlık "…" ile kesilir).
                                    .child(
                                        lucide_icon("list-music", ui::NAV_ICON, pl_color)
                                            .flex_shrink_0(),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .truncate()
                                            .child(pl.title.clone()),
                                    )
                                    // Sağ: parça sayısı + sil düğmesi asla küçülmez.
                                    .child(
                                        div()
                                            .flex()
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap(px(4.0))
                                            .when(pl.nb_tracks > 0, |right| {
                                                right.child(
                                                    div()
                                                        .whitespace_nowrap()
                                                        .font_features(ui::tabular_nums())
                                                        .font_weight(gpui::FontWeight::NORMAL)
                                                        .text_size(px(10.5))
                                                        .text_color(rgb(if is_sel {
                                                            pal.text_secondary
                                                        } else {
                                                            pal.text_muted
                                                        }))
                                                        .child(format!("{}", pl.nb_tracks)),
                                                )
                                            })
                                            .child(
                                                ui::kit::delete_confirm_button(
                                                    ElementId::Name(
                                                        format!("delete-pl-{i}-{pl_id}").into(),
                                                    ),
                                                    confirming_delete,
                                                    text(row_language, "Sil?"),
                                                    &pal,
                                                )
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.request_delete_playlist(pl_id);
                                                    cx.notify();
                                                })),
                                            ),
                                    )
                            })),
                    )
                    // ORTA ŞARKI LİSTESİ / DETAY GÖRÜNÜMÜ
                    .child(
                        ui::kit::pane(&pal)
                            .relative()
                            .flex_1()
                            // İçeriğin asgari genişliği (kesilmeyen tek satırlık metinler)
                            // orta paneli genişletip sağ paneli pencere dışına itmesin.
                            .min_w(px(0.0))
                            .overflow_hidden()
                            // Kapak rengindeki ortam ışığı yalnızca orta panelin arkasında,
                            // aşağı doğru şeffaflaşarak (sert kenar çizgisi olmadan).
                            // Mutlak konumlu olduğu için akışı ve boşlukları etkilemez.
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left_0()
                                    .right_0()
                                    .h(px(ui::AMBIENT_BAND_H))
                                    .bg(gpui::linear_gradient(
                                        180.0,
                                        gpui::linear_color_stop(
                                            Self::rgba_with_alpha(ambient_hex, 0x26),
                                            0.0,
                                        ),
                                        gpui::linear_color_stop(
                                            Self::rgba_with_alpha(ambient_hex, 0x00),
                                            1.0,
                                        ),
                                    )),
                            )
                            .when(!is_home, |panel| {
                                panel
                                    .p(px(20.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(14.0))
                                    .overflow_hidden()
                            })
                            .when(is_home, |panel| {
                                panel.child(self.render_home(pal, home_grid_columns, cx))
                            })
                            // Sayfa başlığı: büyük başlık + parça sayısı; sağda dolu
                            // "Tümünü Çal" ve tonlu "Karışık Çal". Başlık kesilir,
                            // düğmeler küçülmez; dar panelde çakışma olmaz.
                            .when(!is_home, |panel| panel.child(
                                div()
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(16.0))
                                    .pb(px(4.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(4.0))
                                            .child(
                                                div()
                                                    .w_full()
                                                    .truncate()
                                                    .text_size(px(22.0))
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(rgb(pal.text_primary))
                                                    .child(self.active_category.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .text_size(px(12.0))
                                                    .font_features(ui::tabular_nums())
                                                    .text_color(rgb(pal.text_secondary))
                                                    .when(self.is_searching, |sub| {
                                                        sub.text_color(rgb(pal.accent_bright))
                                                            .child(text(self.language, "Yükleniyor..."))
                                                    })
                                                    .when(!self.is_searching, |sub| {
                                                        sub.child(lucide_icon(
                                                            "music",
                                                            12.0,
                                                            rgb(pal.text_muted),
                                                        ))
                                                        .child(format!(
                                                            "{}{}",
                                                            self.tracks.len(),
                                                            if self.next_page_url.is_some() {
                                                                "+"
                                                            } else {
                                                                ""
                                                            }
                                                        ))
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_shrink_0()
                                            .items_center()
                                            .gap(px(8.0))
                                            .when(!self.tracks.is_empty(), |bar| {
                                                bar.child(
                                                    ui::kit::button(
                                                        "play-all-list-btn",
                                                        ui::kit::ButtonVariant::Filled,
                                                        ui::kit::ControlSize::Medium,
                                                        Some("play-filled"),
                                                        text(self.language, "Tümünü Çal"),
                                                        &pal,
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.start_from_current_list(0, false);
                                                        cx.notify();
                                                    })),
                                                )
                                                .child(
                                                    if compact_page_actions {
                                                        ui::kit::icon_button(
                                                            "shuffle-all-list-btn",
                                                            "shuffle",
                                                            ui::kit::CONTROL_MD,
                                                            ui::kit::IconButtonStyle::Tonal,
                                                            &pal,
                                                        )
                                                    } else {
                                                        ui::kit::button(
                                                            "shuffle-all-list-btn",
                                                            ui::kit::ButtonVariant::Tonal,
                                                            ui::kit::ControlSize::Medium,
                                                            Some("shuffle"),
                                                            text(self.language, "Karışık Çal"),
                                                            &pal,
                                                        )
                                                    }
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.start_from_current_list(0, true);
                                                        cx.notify();
                                                    })),
                                                )
                                            }),
                                    )),
                            )
                            // Ana sayfada liste çizilmez: aksi halde gizli uniform_list her
                            // karede satır üretip ölçer ve küçük resim ister. Kaydırma tutamacı
                            // `self` içinde kalır; ertelenen scroll_to_item listeye dönünce uygulanır.
                            .when(!is_home, |panel| panel.child(
                                div()
                                    .id("track-list-scroll")
                                    .relative()
                                    .flex_1()
                                    .flex()
                                    .overflow_hidden()
                                    .child(
                                        uniform_list(
                                            "track-list-virtual-items",
                                            self.tracks.len()
                                                + usize::from(self.next_page_url.is_some()),
                                            cx.processor({
                                                let app_entity = cx.entity();
                                                move |this, range: std::ops::Range<usize>, _, _| {
                                                    range
                                                        .map(|idx| {
                                                            if idx == this.tracks.len() {
                                                                let action_entity =
                                                                    app_entity.clone();
                                                                return div()
                                                                    .id("load-more-search-wrapper")
                                                                    .w_full()
                                                                    .h(px(ui::TRACK_ROW_SLOT))
                                                                    .pb(px(ui::TRACK_ROW_GAP))
                                                                    .child(
                                                                        div()
                                                                    .id("load-more-search-btn")
                                                                    .w_full()
                                                                    .h(px(ui::TRACK_ROW_HEIGHT))
                                                                    .rounded(px(ui::kit::RADIUS_MD))
                                                                    .bg(rgb(pal.surface_container))
                                                                    .hover(|s| s.bg(rgb(pal.surface_high)))
                                                                    .active(|s| s.bg(rgb(pal.surface_highest)))
                                                                    .cursor_pointer()
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_center()
                                                                    .gap(px(8.0))
                                                                    .text_size(px(12.5))
                                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                                    .text_color(rgb(pal.accent_bright))
                                                                    .child(lucide_icon(
                                                                        "chevron-down",
                                                                        15.0,
                                                                        rgb(pal.accent_bright),
                                                                    ))
                                                                    .on_click(move |_, _, cx| {
                                                                        let _ = action_entity.update(cx, |this, cx| {
                                                                            this.load_more_search();
                                                                            cx.notify();
                                                                        });
                                                                    })
                                                                    .child(if this.loading_more {
                                                                        text(this.language, "Yükleniyor...")
                                                                    } else {
                                                                        text(this.language, "Daha Fazla Yükle")
                                                                    }),
                                                                    );
                                                            }
                                                            let Some(track) =
                                                                this.tracks.get(idx).cloned()
                                                            else {
                                                                return div()
                                                                    .id(idx)
                                                                    .h(px(ui::TRACK_ROW_SLOT));
                                                            };
                                            let track_id = track.id;
                                            let t_title = track.title.clone();
                                            let artist_clone = track.artist.clone();
                                            let album_clone = track.album.clone();
                                            let t_artist = track.artist.name.clone();
                                            let t_album = track.album.title.clone();
                                            let t_dur_sec = track.duration as f64;
                                            let is_current = active_queue_id == track_id;
                                            let unavailable = !this.is_playable(track_id);
                                            let is_liked = this.liked_track_ids.contains(&track_id);
                                            let cover = this
                                                .covers
                                                .lookup(track.album.best_cover_url());
                                            let has_cover = cover.is_some();
                                            let row_entity = app_entity.clone();
                                            let artist_entity = app_entity.clone();
                                            let album_entity_for_click = app_entity.clone();
                                            let favorite_entity = app_entity.clone();
                                            let playlist_entity = app_entity.clone();
                                            let remove_entity = app_entity.clone();
                                            // Kenarlıksız satır: çalan parça ton kabında, diğerleri
                                            // saydam ve üzerine gelince bir ton açılır.
                                            let (row_bg, row_hover, row_pressed) = if is_current {
                                                (
                                                    ui::kit::solid(pal.primary_container),
                                                    ui::kit::legible_state_layer(
                                                        pal.primary_container,
                                                        pal.on_primary_container,
                                                        ui::kit::STATE_HOVER,
                                                    ),
                                                    ui::kit::legible_state_layer(
                                                        pal.primary_container,
                                                        pal.on_primary_container,
                                                        ui::kit::STATE_PRESSED,
                                                    ),
                                                )
                                            } else {
                                                (
                                                    ui::kit::TRANSPARENT,
                                                    ui::kit::solid(pal.surface_container),
                                                    ui::kit::solid(pal.surface_high),
                                                )
                                            };
                                            let meta_color = if is_current {
                                                pal.text_secondary
                                            } else {
                                                pal.text_muted
                                            };

                                            div()
                                                .id(ElementId::Name(
                                                    format!("track-row-wrapper-{idx}-{track_id}")
                                                        .into(),
                                                ))
                                                .w_full()
                                                .h(px(ui::TRACK_ROW_SLOT))
                                                .pb(px(ui::TRACK_ROW_GAP))
                                                .child(
                                                    div()
                                                .id(ElementId::Name(
                                                    format!("track-row-{idx}-{track_id}").into(),
                                                ))
                                                .w_full()
                                                .h(px(ui::TRACK_ROW_HEIGHT))
                                                .px(px(ui::TRACK_ROW_PAD_X))
                                                .rounded(px(ui::kit::RADIUS_MD))
                                                .bg(rgba(row_bg))
                                                .hover(move |s| s.bg(rgba(row_hover)))
                                                .active(move |s| s.bg(rgba(row_pressed)))
                                                .cursor_pointer()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .gap(px(12.0))
                                                .when(unavailable, |row| row.opacity(0.45))
                                                .on_click(move |_, _, cx| {
                                                    let _ = row_entity.update(cx, |this, cx| {
                                                        if this.is_playable(track_id) {
                                                            this.start_from_current_list(idx, false);
                                                        } else {
                                                            this.notify_offline_miss();
                                                        }
                                                        cx.notify();
                                                    });
                                                })
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_1()
                                                        .min_w(px(0.0))
                                                        .overflow_hidden()
                                                        .items_center()
                                                        .gap(px(ui::TRACK_ROW_INNER_GAP))
                                                        .child(
                                                            div()
                                                                .w(px(ui::TRACK_INDEX_WIDTH))
                                                                .flex_shrink_0()
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .text_size(px(12.0))
                                                                .font_features(ui::tabular_nums())
                                                                .text_color(rgb(pal.text_muted))
                                                                .when(is_current, |cell| {
                                                                    cell.child(lucide_icon(
                                                                        "play-filled",
                                                                        13.0,
                                                                        rgb(pal.on_primary_container),
                                                                    ))
                                                                })
                                                                .when(!is_current && !unavailable, |cell| {
                                                                    cell.child(format!(
                                                                        "{}",
                                                                        idx + 1
                                                                    ))
                                                                })
                                                                .when(!is_current && unavailable, |cell| {
                                                                    cell.child(lucide_icon(
                                                                        "wifi-off",
                                                                        13.0,
                                                                        rgb(pal.text_muted),
                                                                    ))
                                                                }),
                                                        )
                                                        .child(
                                                            div()
                                                                .w(px(ui::COVER_ROW))
                                                                .h(px(ui::COVER_ROW))
                                                                .flex_shrink_0()
                                                                .rounded(px(6.0))
                                                                .bg(rgb(pal.surface_high))
                                                                .overflow_hidden()
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .when_some(cover, |cover_box, cover| {
                                                                    cover_box.child(
                                                                        img(cover.image).size_full(),
                                                                    )
                                                                })
                                                                .when(
                                                                    !has_cover,
                                                                    |cover_box| {
                                                                        cover_box.child(
                                                                            lucide_icon(
                                                                                "music",
                                                                                15.0,
                                                                                rgb(pal.text_muted),
                                                                            ),
                                                                        )
                                                                    },
                                                                ),
                                                        )
                                                        .child(ui::track_text_block(
                                                            t_title,
                                                                    // Sanatçı ve albüm ayrı tıklanabilir
                                                                    // bağlantılar; her biri kendi içinde
                                                                    // "…" ile kesilir, "•" hiç küçülmez.
                                                                    div()
                                                                        .w_full()
                                                                        .min_w(px(0.0))
                                                                        .flex()
                                                                        .items_center()
                                                                        .gap(px(6.0))
                                                                        .child(
                                                                            div()
                                                                                .id(ElementId::Name(
                                                                                    format!(
                                                                                        "artist-link-{idx}-{track_id}"
                                                                                    )
                                                                                    .into(),
                                                                                ))
                                                                                .min_w(px(0.0))
                                                                                .truncate()
                                                                                .hover(|s| {
                                                                                    s.text_color(rgb(
                                                                                        pal.accent_bright,
                                                                                    ))
                                                                                })
                                                                                .on_click(move |_, _, cx| {
                                                                                    let _ = artist_entity.update(cx, |this, cx| {
                                                                                        cx.stop_propagation();
                                                                                        this.open_artist(&artist_clone);
                                                                                        cx.notify();
                                                                                    });
                                                                                })
                                                                                .child(t_artist),
                                                                        )
                                                                        .when(
                                                                            !t_album.is_empty(),
                                                                            |sub| {
                                                                                sub.child(div().flex_shrink_0().child("•")).child(
                                                                                    div()
                                                                                        .id(ElementId::Name(
                                                                                            format!(
                                                                                                "album-link-{idx}-{track_id}"
                                                                                            )
                                                                                            .into(),
                                                                                        ))
                                                                                        .min_w(px(0.0))
                                                                                        .truncate()
                                                                                        .hover(|s| {
                                                                                            s.text_color(rgb(
                                                                                                pal.accent_bright,
                                                                                            ))
                                                                                        })
                                                                                        .on_click(move |_, _, cx| {
                                                                                            let _ = album_entity_for_click.update(cx, |this, cx| {
                                                                                                cx.stop_propagation();
                                                                                                this.open_album(&album_clone);
                                                                                                cx.notify();
                                                                                            });
                                                                                        })
                                                                                        .child(t_album),
                                                                                )
                                                                            },
                                                                        ),
                                                            if is_current {
                                                                rgb(pal.on_primary_container)
                                                            } else {
                                                                rgb(pal.text_primary)
                                                            },
                                                            rgb(pal.text_secondary),
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_shrink_0()
                                                        .items_center()
                                                        .gap(px(2.0))
                                                        .child(
                                                            ui::duration_label(
                                                                t_dur_sec,
                                                                rgb(meta_color),
                                                            )
                                                            .mr(px(6.0)),
                                                        )
                                                        .child(
                                                            ui::kit::icon_button_tinted(
                                                                ElementId::Name(format!("favorite-track-{track_id}").into()),
                                                                if is_liked { "heart-filled" } else { "heart" },
                                                                ui::kit::CONTROL_SM,
                                                                if is_liked {
                                                                    pal.accent_bright
                                                                } else {
                                                                    pal.text_secondary
                                                                },
                                                                &pal,
                                                            )
                                                            .on_click(move |_, _, cx| {
                                                                let _ = favorite_entity.update(cx, |this, cx| {
                                                                    cx.stop_propagation();
                                                                    this.toggle_search_track_favorite(track_id);
                                                                    cx.notify();
                                                                });
                                                            }),
                                                        )
                                                        .child(
                                                            ui::kit::icon_button(
                                                                ElementId::Name(format!("playlist-add-track-{track_id}").into()),
                                                                "list-plus",
                                                                ui::kit::CONTROL_SM,
                                                                ui::kit::IconButtonStyle::Standard,
                                                                &pal,
                                                            )
                                                            .on_click(move |_, _, cx| {
                                                                let _ = playlist_entity.update(cx, |this, cx| {
                                                                    cx.stop_propagation();
                                                                    this.open_track_playlist_picker(track_id);
                                                                    cx.notify();
                                                                });
                                                            }),
                                                        )
                                                        .when(in_playlist_view, |actions| {
                                                            actions.child(
                                                                ui::kit::icon_button(
                                                                    ElementId::Name(
                                                                        format!(
                                                                            "playlist-remove-track-{idx}-{track_id}"
                                                                        )
                                                                        .into(),
                                                                    ),
                                                                    "minus",
                                                                    ui::kit::CONTROL_SM,
                                                                    ui::kit::IconButtonStyle::Danger,
                                                                    &pal,
                                                                )
                                                                .on_click(move |_, _, cx| {
                                                                    let _ = remove_entity.update(cx, |this, cx| {
                                                                        cx.stop_propagation();
                                                                        this.remove_track_from_current_playlist(
                                                                            track_id,
                                                                        );
                                                                        cx.notify();
                                                                    });
                                                                }),
                                                            )
                                                        }),
                                                )
                                                )
                                                        })
                                                        .collect::<Vec<_>>()
                                                }
                                            }),
                                        )
                                        .flex_1()
                                        .h_full()
                                        .track_scroll(&self.track_list_scroll_handle),
                                    )
                                    .when(show_track_list_scrollbar, |container| {
                                        container.child(
                                            div()
                                                .id("track-list-scrollbar")
                                                .relative()
                                                // Satır kenarlığına yapışmasın; sürükleme yalnızca Y kullanır.
                                                .ml(px(6.0))
                                                .flex_shrink_0()
                                                .w(px(8.0))
                                                .h_full()
                                                .bg(rgba(ui::kit::tint(pal.text_primary, 0.04)))
                                                .on_mouse_down(
                                                    MouseButton::Left,
                                                    cx.listener(
                                                        |this, evt: &MouseDownEvent, _, cx| {
                                                            let mouse_y: f32 =
                                                                evt.position.y.into();
                                                            this.begin_track_list_scrollbar_drag(
                                                                mouse_y,
                                                            );
                                                            cx.notify();
                                                        },
                                                    ),
                                                )
                                                .child(
                                                    div()
                                                        .id("track-list-scrollbar-thumb")
                                                        .absolute()
                                                        .top(px(scrollbar_thumb_top))
                                                        .left_0()
                                                        .right_0()
                                                        .h(px(scrollbar_thumb_height))
                                                        .rounded(px(4.0))
                                                        .bg(if self.track_list_scrollbar_dragging {
                                                            rgb(pal.accent_bright)
                                                        } else {
                                                            rgb(pal.border_strong)
                                                        })
                                                        .hover(|style| {
                                                            style.bg(rgb(pal.accent_bright))
                                                        }),
                                                ),
                                        )
                                    }),
                            )),
                    )
                    // SAĞ PANEL: ALBÜM KAPAĞI, ŞARKI SÖZLERİ VEYA ÇALMA SIRASI
                    .child(
                        ui::kit::pane(&pal)
                            .w(px(ui::NOW_PLAYING_W))
                            .flex_shrink_0()
                            .p(px(18.0))
                            .flex()
                            .flex_col()
                            .when(self.lyrics_drawer_open, |panel| {
                                let lyrics_snapshot = self.lyrics.snapshot();
                                let lyrics_translation = if self.lyrics_translation_enabled {
                                    self.lyrics.translation_snapshot()
                                } else {
                                    LyricsTranslationSnapshot::default()
                                };
                                let cur_sec = self.state.current_time;
                                let has_track =
                                    !self.state.title.is_empty() && !self.state.artist.is_empty();
                                let track_header = if has_track {
                                    format!("{} • {}", self.state.title, self.state.artist)
                                } else {
                                    text(self.language, "Parça Seçilmedi")
                                };

                                panel
                                    .gap(px(10.0))
                                    .child(ui::kit::panel_header(
                                        text(self.language, "Şarkı Sözleri"),
                                        None,
                                        div()
                                            .when(has_track, |bar| {
                                                bar.child(
                                                    ui::kit::chip(
                                                        "toggle-lyrics-translation",
                                                        Some("languages"),
                                                        text(self.language, "Çevir"),
                                                        self.lyrics_translation_enabled,
                                                        &pal,
                                                    )
                                                    .mr(px(2.0))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.lyrics_translation_enabled =
                                                            !this.lyrics_translation_enabled;
                                                        if this.lyrics_translation_enabled {
                                                            this.lyrics.clear_translation_error();
                                                            this.ensure_lyrics_translation();
                                                        }
                                                        cx.notify();
                                                    })),
                                                )
                                                .child(
                                                    ui::kit::icon_button(
                                                        "refresh-lyrics-btn",
                                                        "refresh-cw",
                                                        ui::kit::CONTROL_SM,
                                                        ui::kit::IconButtonStyle::Standard,
                                                        &pal,
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.lyrics.force_refresh(
                                                            &this.state.title,
                                                            &this.state.artist,
                                                            this.state.duration,
                                                        );
                                                        cx.notify();
                                                    })),
                                                )
                                            })
                                            .child(
                                                ui::kit::icon_button(
                                                    "close-lyrics-panel",
                                                    "x",
                                                    ui::kit::CONTROL_SM,
                                                    ui::kit::IconButtonStyle::Standard,
                                                    &pal,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.search_focused = false;
                                                    this.lyrics_drawer_open = false;
                                                    cx.notify();
                                                })),
                                            ),
                                        &pal,
                                    ))
                                    .child(
                                        div()
                                            .w_full()
                                            .flex_shrink_0()
                                            .truncate()
                                            .text_size(px(12.0))
                                            .text_color(rgb(pal.text_secondary))
                                            .child(track_header),
                                    )
                                    .when(
                                        self.lyrics_translation_enabled
                                            && lyrics_translation.loading,
                                        |panel| {
                                            panel.child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(pal.text_muted))
                                                    .child(text(
                                                        self.language,
                                                        "Çevriliyor...",
                                                    )),
                                            )
                                        },
                                    )
                                    .when(
                                        self.lyrics_translation_enabled
                                            && lyrics_translation.error.is_some(),
                                        |panel| {
                                            panel.child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(pal.text_muted))
                                                    .child(
                                                        lyrics_translation
                                                            .error
                                                            .clone()
                                                            .unwrap_or_else(|| {
                                                                text(
                                                                    self.language,
                                                                    "Çeviri yüklenemedi, tekrar deneyin.",
                                                                )
                                                            }),
                                                    ),
                                            )
                                        },
                                    )
                                    .child(
                                        div()
                                            .id("lyrics-content-scroll")
                                            .flex_1()
                                            .flex()
                                            .flex_col()
                                            .gap(px(6.0))
                                            .overflow_y_scroll()
                                            .track_scroll(&self.lyrics_scroll_handle)
                                            .map(|scroll_box| match lyrics_snapshot {
                                                LyricsState::Idle => scroll_box.child(
                                                    div()
                                                        .py(px(24.0))
                                                        .text_size(px(12.0))
                                                        .text_color(rgb(pal.text_muted))
                                                        .child(text(
                                                            self.language,
                                                            "Şarkı sözleri için bir parça çal.",
                                                        )),
                                                ),
                                                LyricsState::Loading { .. } => scroll_box.child(
                                                    div()
                                                        .py(px(24.0))
                                                        .text_size(px(12.0))
                                                        .text_color(rgb(pal.accent_bright))
                                                        .child(text(
                                                            self.language,
                                                            "Şarkı sözleri yükleniyor...",
                                                        )),
                                                ),
                                                LyricsState::NotFound { .. } => scroll_box.child(
                                                    div()
                                                        .py(px(24.0))
                                                        .text_size(px(12.0))
                                                        .text_color(rgb(pal.text_muted))
                                                        .child(text(
                                                            self.language,
                                                            "Bu parça için şarkı sözü bulunamadı.",
                                                        )),
                                                ),
                                                LyricsState::Error { message, .. } => {
                                                    scroll_box.child(
                                                        div()
                                                            .py(px(24.0))
                                                            .text_size(px(12.0))
                                                            .text_color(rgb(pal.text_muted))
                                                            .child(format!(
                                                                "{}: {}",
                                                                text(self.language, "Şarkı sözleri yüklenemedi"),
                                                                message
                                                            )),
                                                    )
                                                }
                                                LyricsState::Loaded(track) => {
                                                    if track.instrumental {
                                                        scroll_box.child(
                                                            div()
                                                                .py(px(24.0))
                                                                .text_size(px(12.5))
                                                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                                                .text_color(rgb(pal.accent_soft_text))
                                                                .child(text(
                                                                    self.language,
                                                                    "Enstrümantal parça",
                                                                )),
                                                        )
                                                    } else {
                                                        let translation_lines =
                                                                lyrics_translation.lines.as_ref();

                                                        if !track.synced.is_empty() {
                                                        let active_idx =
                                                            active_line_index(&track.synced, cur_sec);
                                                        let spacer_height = (self
                                                            .lyrics_scroll_handle
                                                            .bounds()
                                                            .size
                                                            .height
                                                            / 2.0)
                                                            .max(window.bounds().size.height / 2.0)
                                                            .max(px(120.0));
                                                        let scroll_box = scroll_box
                                                            .child(div().h(spacer_height));
                                                        if let Some(idx) = active_idx {
                                                            if self.last_scrolled_lyric_idx
                                                                != Some(idx)
                                                            {
                                                                self.last_scrolled_lyric_idx =
                                                                    Some(idx);
                                                                let scroll_index = idx + 1;
                                                                self.lyrics_scroll_handle
                                                                    .scroll_to_item(scroll_index);
                                                                let scroll_handle = self
                                                                    .lyrics_scroll_handle
                                                                    .clone();
                                                                cx.on_next_frame(
                                                                    window,
                                                                    move |_, _, cx| {
                                                                        if let Some(item_bounds) =
                                                                            scroll_handle
                                                                                .bounds_for_item(
                                                                                    scroll_index,
                                                                                )
                                                                        {
                                                                            let viewport_bounds =
                                                                                scroll_handle
                                                                                    .bounds();
                                                                            let current_offset =
                                                                                scroll_handle
                                                                                    .offset();
                                                                            let centered_y =
                                                                                viewport_bounds
                                                                                    .center()
                                                                                    .y
                                                                                    - item_bounds
                                                                                        .center()
                                                                                        .y;
                                                                            let max_offset =
                                                                                scroll_handle
                                                                                    .max_offset()
                                                                                    .y;
                                                                                scroll_handle.set_offset(
                                                                                    gpui::point(
                                                                                        current_offset
                                                                                            .x,
                                                                                        centered_y
                                                                                            .clamp(
                                                                                                -max_offset,
                                                                                                px(0.0),
                                                                                            ),
                                                                                    ),
                                                                                );
                                                                            cx.notify();
                                                                        }
                                                                    },
                                                                );
                                                            }
                                                        }
                                                        scroll_box
                                                            .children(
                                                                track
                                                                    .synced
                                                                    .into_iter()
                                                                    .enumerate()
                                                                    .map(|(l_idx, line)| {
                                                                        let is_active =
                                                                            active_idx == Some(l_idx);
                                                                        let target_time =
                                                                            line.time_sec;
                                                                        let line_text = if line
                                                                            .text
                                                                            .trim()
                                                                            .is_empty()
                                                                        {
                                                                            "♪".to_string()
                                                                        } else {
                                                                            line.text
                                                                        };
                                                                        let row = div()
                                                                            .id(ElementId::Name(
                                                                                format!(
                                                                                    "lyric-line-{l_idx}"
                                                                                )
                                                                                .into(),
                                                                            ))
                                                                            .flex()
                                                                            .flex_col()
                                                                            .px(px(10.0))
                                                                            .py(px(6.0))
                                                                            .rounded(px(ui::kit::RADIUS_SM))
                                                                            .bg(if is_active {
                                                                                rgb(pal.primary_container)
                                                                            } else {
                                                                                rgba(ui::kit::TRANSPARENT)
                                                                            })
                                                                            .hover(move |s| {
                                                                                s.bg(rgb(if is_active {
                                                                                    pal.primary_container
                                                                                } else {
                                                                                    pal.surface_container
                                                                                }))
                                                                            })
                                                                            .cursor_pointer()
                                                                            .text_size(if is_active {
                                                                                px(13.5)
                                                                            } else {
                                                                                px(12.5)
                                                                            })
                                                                            .font_weight(if is_active {
                                                                                gpui::FontWeight::BOLD
                                                                            } else {
                                                                                gpui::FontWeight::NORMAL
                                                                            })
                                                                            .text_color(if is_active {
                                                                                rgb(pal.on_primary_container)
                                                                            } else {
                                                                                rgb(pal.text_secondary)
                                                                            })
                                                                            .on_click(cx.listener(
                                                                                move |this, _, _, cx| {
                                                                                    if this.state.duration
                                                                                        > 0.0
                                                                                    {
                                                                                        this.last_seek_at =
                                                                                            Instant::now();
                                                                                        this.state
                                                                                            .current_time =
                                                                                            target_time;
                                                                                        this.engine
                                                                                            .seek_to(
                                                                                                target_time,
                                                                                            );
                                                                                        cx.notify();
                                                                                    }
                                                                                },
                                                                            ))
                                                                            .child(line_text);
                                                                        if let Some(translated) =
                                                                            translation_lines
                                                                                .as_ref()
                                                                                .and_then(|lines| lines.get(l_idx))
                                                                                .filter(|line| !line.trim().is_empty())
                                                                        {
                                                                            row.child(
                                                                                div()
                                                                                    .mt(px(2.0))
                                                                                    .text_size(px(10.5))
                                                                                    .text_color(if is_active {
                                                                                        rgb(pal.text_secondary)
                                                                                    } else {
                                                                                        rgb(pal.text_muted)
                                                                                    })
                                                                                    .child(translated.clone()),
                                                                            )
                                                                        } else {
                                                                            row
                                                                        }
                                                                    }),
                                                            )
                                                            .child(div().h(spacer_height))
                                                        } else if let Some(plain) = track.plain {
                                                            scroll_box.children(
                                                                plain.lines().enumerate().map(
                                                                    |(p_idx, line)| {
                                                                        let row = div()
                                                                            .id(ElementId::Name(
                                                                                format!(
                                                                                    "plain-lyric-{p_idx}"
                                                                                )
                                                                                .into(),
                                                                            ))
                                                                            .flex()
                                                                            .flex_col()
                                                                            .px(px(6.0))
                                                                            .py(px(3.0))
                                                                            .text_size(px(12.0))
                                                                            .text_color(rgb(
                                                                                pal.text_secondary,
                                                                            ))
                                                                            .child(line.to_string());
                                                                        if let Some(translated) =
                                                                            translation_lines
                                                                                .as_ref()
                                                                                .and_then(|lines| lines.get(p_idx))
                                                                                .filter(|line| !line.trim().is_empty())
                                                                        {
                                                                            row.child(
                                                                                div()
                                                                                    .mt(px(2.0))
                                                                                    .text_size(px(10.5))
                                                                                    .text_color(rgb(pal.text_muted))
                                                                                    .child(translated.clone()),
                                                                            )
                                                                        } else {
                                                                            row
                                                                        }
                                                                    },
                                                                ),
                                                            )
                                                    } else {
                                                        scroll_box.child(
                                                            div()
                                                                .py(px(24.0))
                                                                .text_size(px(12.0))
                                                                .text_color(rgb(pal.text_muted))
                                                                .child(text(
                                                                    self.language,
                                                                    "Bu parça için şarkı sözü bulunamadı.",
                                                                )),
                                                        )
                                                    }
                                                    }
                                                }
                                            }),
                                    )
                            })
                            .when(!self.lyrics_drawer_open && self.queue_drawer_open, |panel| {
                                panel
                                    .gap(px(10.0))
                                    .child(ui::kit::panel_header(
                                        text(self.language, "Çalma Sırası"),
                                        Some(self.queue.len()),
                                        div()
                                            .when(!self.queue.is_empty(), |bar| {
                                                bar.child(
                                                    ui::kit::quiet_danger_button(
                                                        "clear-queue-btn",
                                                        "trash-2",
                                                        text(self.language, "Temizle"),
                                                        &pal,
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.clear_queue();
                                                        cx.notify();
                                                    })),
                                                )
                                            })
                                            .child(
                                                ui::kit::icon_button(
                                                    "close-queue-panel",
                                                    "x",
                                                    ui::kit::CONTROL_SM,
                                                    ui::kit::IconButtonStyle::Standard,
                                                    &pal,
                                                )
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.search_focused = false;
                                                    this.queue_drawer_open = false;
                                                    cx.notify();
                                                })),
                                            ),
                                        &pal,
                                    ))
                                    .child(
                                        div()
                                            .id("queue-list-scroll")
                                            .flex_1()
                                            .overflow_hidden()
                                            .child(
                                                uniform_list(
                                                    "queue-list-virtual-items",
                                                    self.queue.len(),
                                                    cx.processor({
                                                        let queue_entity = cx.entity();
                                                        move |this, range: std::ops::Range<usize>, _, _| {
                                                            range
                                                                .map(|q_idx| {
                                                    let Some(q_track) =
                                                        this.queue.get(q_idx).cloned()
                                                    else {
                                                        return div().id(q_idx).h(px(ui::QUEUE_ROW_H));
                                                    };
                                                    let is_q_cur = this.queue_index == Some(q_idx);
                                                    let q_unavailable = !this.is_playable(q_track.id);
                                                    let q_cover = this
                                                        .covers
                                                        .lookup(q_track.album.best_cover_url());
                                                    let has_q_cover = q_cover.is_some();
                                                    let play_entity = queue_entity.clone();
                                                    let remove_entity = queue_entity.clone();
                                                    // Kenarlıksız satır: çalan öğe ton kabında.
                                                    let (q_bg, q_hover) = if is_q_cur {
                                                        (
                                                            ui::kit::solid(pal.primary_container),
                                                            ui::kit::legible_state_layer(
                                                                pal.primary_container,
                                                                pal.on_primary_container,
                                                                ui::kit::STATE_HOVER,
                                                            ),
                                                        )
                                                    } else {
                                                        (
                                                            ui::kit::TRANSPARENT,
                                                            ui::kit::solid(pal.surface_container),
                                                        )
                                                    };
                                                    div()
                                                        .id(ElementId::Name(
                                                            format!(
                                                                "q-item-{q_idx}-{}",
                                                                q_track.id
                                                            )
                                                            .into(),
                                                        ))
                                                        .w_full()
                                                        .h(px(ui::QUEUE_ROW_H))
                                                        .pl(px(6.0))
                                                        .pr(px(2.0))
                                                        .rounded(px(ui::kit::RADIUS_SM))
                                                        .bg(rgba(q_bg))
                                                        .hover(move |s| s.bg(rgba(q_hover)))
                                                        .cursor_pointer()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(8.0))
                                                        .when(q_unavailable, |row| row.opacity(0.45))
                                                        .on_click(move |_, _, cx| {
                                                            let _ = play_entity.update(cx, |this, cx| {
                                                                this.play_queue_index(q_idx);
                                                                cx.notify();
                                                            });
                                                        })
                                                        .child(
                                                            div()
                                                                .w(px(18.0))
                                                                .flex_shrink_0()
                                                                .text_right()
                                                                .text_size(px(10.5))
                                                                .font_features(ui::tabular_nums())
                                                                .text_color(rgb(if is_q_cur {
                                                                    pal.on_primary_container
                                                                } else {
                                                                    pal.text_muted
                                                                }))
                                                                .child(format!("{}", q_idx + 1)),
                                                        )
                                                        // Küçük resim yokken de aynı yer tutulur; satır kaymaz.
                                                        .child(
                                                            div()
                                                                .w(px(32.0))
                                                                .h(px(32.0))
                                                                .flex_shrink_0()
                                                                .rounded(px(6.0))
                                                                .bg(rgb(pal.surface_high))
                                                                .overflow_hidden()
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .when_some(q_cover, |cover_box, cover| {
                                                                    cover_box.child(img(cover.image).size_full())
                                                                })
                                                                .when(!has_q_cover, |cover_box| {
                                                                    cover_box.child(lucide_icon(
                                                                        "music",
                                                                        13.0,
                                                                        rgb(pal.text_muted),
                                                                    ))
                                                                }),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex()
                                                                .flex_col()
                                                                .flex_1()
                                                                .min_w(px(0.0))
                                                                .overflow_hidden()
                                                                .child(
                                                                    div()
                                                                        .w_full()
                                                                        .truncate()
                                                                        .text_size(px(12.0))
                                                                        .font_weight(
                                                                            gpui::FontWeight::SEMIBOLD,
                                                                        )
                                                                        .text_color(if is_q_cur {
                                                                            rgb(pal.on_primary_container)
                                                                        } else {
                                                                            rgb(pal.text_primary)
                                                                        })
                                                                        .child(q_track.title.clone()),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .w_full()
                                                                        .truncate()
                                                                        .text_size(px(11.0))
                                                                        .text_color(rgb(
                                                                            pal.text_secondary,
                                                                        ))
                                                                        .child(
                                                                            q_track.artist.name.clone(),
                                                                        ),
                                                                ),
                                                        )
                                                        .child(
                                                            ui::kit::quiet_danger_icon_button(
                                                                ElementId::Name(
                                                                    format!(
                                                                        "q-remove-{q_idx}-{}",
                                                                        q_track.id
                                                                    )
                                                                    .into(),
                                                                ),
                                                                "x",
                                                                28.0,
                                                                &pal,
                                                            )
                                                            .on_click(move |_, _, cx| {
                                                                let _ = remove_entity.update(cx, |this, cx| {
                                                                    cx.stop_propagation();
                                                                    this.remove_queue_item(q_idx);
                                                                    cx.notify();
                                                                });
                                                            }),
                                                        )
                                                                })
                                                                .collect::<Vec<_>>()
                                                        }
                                                    }),
                                                )
                                                .size_full()
                                                .track_scroll(&self.queue_list_scroll_handle),
                                            ),
                                    )
                            })
                            .when(!self.lyrics_drawer_open && !self.queue_drawer_open, |panel| {
                                panel
                                    .items_center()
                                    .justify_center()
                                    .gap(px(16.0))
                                    // Kapak: büyük yuvarlak köşe + kapak renginde yumuşak parıltı.
                                    .child(
                                        div()
                                            .w(px(ui::NOW_PLAYING_COVER))
                                            .h(px(ui::NOW_PLAYING_COVER))
                                            .flex_shrink_0()
                                            .rounded(px(ui::kit::RADIUS_LG + 4.0))
                                            .bg(rgb(pal.surface_container))
                                            .shadow(ui::kit::glow_shadow(ambient_hex))
                                            .overflow_hidden()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .when_some(now_playing_cover.clone(), |box_div, cover| {
                                                box_div.child(img(cover.image).size_full())
                                            })
                                            .when(now_playing_cover.is_none(), |box_div| {
                                                box_div.child(
                                                    div()
                                                        .flex()
                                                        .flex_col()
                                                        .items_center()
                                                        .gap(px(10.0))
                                                        .child(lucide_icon(
                                                            "disc-3",
                                                            44.0,
                                                            rgb(pal.accent_bright),
                                                        ))
                                                        .child(
                                                            div()
                                                                .text_size(px(15.0))
                                                                .font_weight(
                                                                    gpui::FontWeight::BOLD,
                                                                )
                                                                .text_color(rgb(pal.accent_bright))
                                                                .child("NOCTURNE"),
                                                        ),
                                                )
                                            }),
                                    )
                                    // Başlık/sanatçı panel genişliğinde ortalanır,
                                    // taşarsa "…" ile kesilir.
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .mt(px(6.0))
                                            .flex()
                                            .flex_col()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .w_full()
                                                    .truncate()
                                                    .text_center()
                                                    .text_size(px(18.0))
                                                    .font_weight(gpui::FontWeight::BOLD)
                                                    .text_color(rgb(pal.text_primary))
                                                    .child(title_text),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .truncate()
                                                    .text_center()
                                                    .text_size(px(13.0))
                                                    .text_color(rgb(pal.text_secondary))
                                                    .child(artist_text),
                                            ),
                                    )
                            }),
                    ),
            )
            // 3. ALT OYNATMA, KARIŞTIR/TEKRAR, SEEK VE SES BARI
            .child(
                // Tam genişlik ve PLAYER_BAR_PAD_X iç boşluğu korunur: seek/ses
                // isabet hesapları (ui::seek_bar_left vb.) bu düzene dayanır.
                div()
                    .h(px(88.0))
                    .flex_shrink_0()
                    .px(px(ui::PLAYER_BAR_PAD_X))
                    .bg(rgb(pal.surface_low))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(ui::PLAYER_SEEK_GAP))
                            .child(ui::player_time_label(
                                shown_time,
                                rgb(pal.text_secondary),
                            ))
                            .child(
                                div()
                                    .id("seek-bar-track")
                                    .flex_1()
                                    .h(px(14.0))
                                    .flex()
                                    .items_center()
                                    .cursor_pointer()
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, evt: &MouseDownEvent, _, cx| {
                                            // Basınca sürükleme başlar (önizleme); arama, kök
                                            // öğedeki bırakma işleyicisinde commit_seek ile yapılır.
                                            // Yerinde tıklama = bas + bırak, aynı noktaya arar.
                                            if this.state.duration > 0.0 {
                                                let click_x: f32 = evt.position.x.into();
                                                this.seek_drag_ratio =
                                                    Some(ui::seek_ratio_at(click_x, win_width));
                                                cx.notify();
                                            }
                                        }),
                                    )
                                    // Yuvarlak ray + dolgu + tutamaç. Tutamaç mutlak konumlu;
                                    // düzeni ve isabet hesabını (yalnızca fare X) etkilemez.
                                    .child(ui::kit::slider_visual(
                                        progress_ratio,
                                        self.state.duration > 0.0,
                                        &pal,
                                    )),
                            )
                            .child(ui::player_time_label(
                                self.state.duration,
                                rgb(pal.text_secondary),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .w(px(220.0))
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        ui::kit::chip(
                                            "shuffle-toggle-btn",
                                            Some("shuffle"),
                                            text(self.language, "Karıştır"),
                                            self.shuffle_enabled,
                                            &pal,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_shuffle();
                                            cx.notify();
                                        })),
                                    )
                                    .child(
                                        ui::kit::chip(
                                            "repeat-toggle-btn",
                                            Some(self.repeat_mode.icon_name()),
                                            self.repeat_mode.label(self.language),
                                            self.repeat_mode != RepeatMode::Off,
                                            &pal,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.repeat_mode = this.repeat_mode.next();
                                            cx.notify();
                                        })),
                                    ),
                            )
                            // Aktarım: 40 px önceki/sonraki, 48 px dolu oynat/duraklat.
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(12.0))
                                    .child(
                                        ui::kit::icon_button_tinted(
                                            "prev-btn",
                                            "skip-back",
                                            ui::kit::ICON_BUTTON_LG,
                                            pal.text_primary,
                                            &pal,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.play_prev();
                                            cx.notify();
                                        })),
                                    )
                                    .child(
                                        ui::kit::icon_button(
                                            "play-pause-btn",
                                            if self.state.is_playing {
                                                "pause-filled"
                                            } else {
                                                "play-filled"
                                            },
                                            ui::kit::PLAY_BUTTON,
                                            ui::kit::IconButtonStyle::Filled,
                                            &pal,
                                        )
                                        .shadow(ui::kit::elevation(2))
                                        .on_click(cx.listener(|this, _, _, _| {
                                            this.engine.send_command("toggle");
                                        })),
                                    )
                                    .child(
                                        ui::kit::icon_button_tinted(
                                            "next-btn",
                                            "skip-forward",
                                            ui::kit::ICON_BUTTON_LG,
                                            pal.text_primary,
                                            &pal,
                                        )
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.play_next();
                                            cx.notify();
                                        })),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(220.0))
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .gap(px(8.0))
                                    // Sessizken ton kabında; etiket ses yüzdesini gösterir.
                                    .child(
                                        ui::kit::toggle_button(
                                            "mute-toggle-btn",
                                            self.volume_icon_name(),
                                            Some(self.volume_label().into()),
                                            self.muted,
                                            &pal,
                                        )
                                        .font_features(ui::tabular_nums())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_mute();
                                            cx.notify();
                                        })),
                                    )
                                    .child(
                                        div()
                                            .id("volume-slider-track")
                                            .w(px(VOLUME_SLIDER_WIDTH))
                                            .h(px(16.0))
                                            .flex()
                                            .items_center()
                                            .cursor_pointer()
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(
                                                    move |this, evt: &MouseDownEvent, _, cx| {
                                                        let click_x: f32 = evt.position.x.into();
                                                        this.volume_dragging = true;
                                                        this.set_volume_from_mouse_x(
                                                            click_x,
                                                            volume_slider_right,
                                                        );
                                                        cx.notify();
                                                    },
                                                ),
                                            )
                                            .child(ui::kit::slider_visual(
                                                effective_volume,
                                                true,
                                                &pal,
                                            )),
                                    ),
                            ),
                    ),
            )
            // 4. AYRI MODÜLDEN GELEN AYARLAR PENCERESİ
            .when(self.settings_modal_open, |root| {
                root.child(self.render_settings_modal(pal, win_height, cx))
            })
            .when(self.new_playlist_open, |root| {
                root.child(self.render_new_playlist_modal(pal, cx))
            })
            .when(self.playlist_picker_track.is_some(), |root| {
                root.child(self.render_playlist_picker(pal, cx))
            })
            .map(|root| {
                // Sistem çerçevesi yokken kenardan boyutlandırma da uygulamaya düşer.
                #[cfg(target_os = "linux")]
                let root = root.when_some(
                    client_tiling.filter(|_| !window.is_fullscreen()),
                    |root, tiling| root.children(window_chrome::resize_handles(tiling)),
                );
                root
            })
            .when_some(self.action_notice.clone(), |root, (message, _)| {
                root.child(
                    div()
                        .absolute()
                        .bottom(px(104.0))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .px(px(14.0))
                                .py(px(9.0))
                                .rounded(px(8.0))
                                .bg(rgb(pal.bg_panel))
                                .border_1()
                                .border_color(rgb(pal.border_strong))
                                .text_size(px(12.0))
                                .text_color(rgb(pal.text_primary))
                                .child(message),
                        ),
                )
            })
    }
}

#[cfg(windows)]
fn register_windows_app_identity() {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCreateKeyExW,
        RegSetValueExW,
    };
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows::core::{HSTRING, PCWSTR, w};

    const AUMID: &str = "com.egehansimarikk.nocturne";

    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(AUMID));
    }

    thread::spawn(|| unsafe {
        let subkey = HSTRING::from(format!("Software\\Classes\\AppUserModelId\\{AUMID}"));
        let mut hkey = HKEY::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &subkey,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .is_ok()
        {
            let set_str = |name: PCWSTR, val: &str| {
                let wide: Vec<u16> = val.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                let _ = RegSetValueExW(hkey, name, None, REG_SZ, Some(bytes));
            };

            set_str(w!("DisplayName"), "Nocturne");

            if let Ok(exe_path) = std::env::current_exe() {
                let icon_val = format!("{},0", exe_path.display());
                set_str(w!("IconUri"), &icon_val);
            }
        }
    });
}

/// rpm-ostree ile katmanlanmış kopya uygulama içinden güncellenmez (i18n anahtarı).
#[cfg(target_os = "linux")]
const RPM_OSTREE_UPDATE_HINT: &str = "Bu kopya rpm-ostree ile kuruldu; güncellemek için `rpm-ostree upgrade` çalıştırın ya da .tar.gz arşivini ./install.sh ile kurun.";

/// v0.2.5 güncelleyicisinin eski `~/.local/bin/nocturne` yoluna kurduğu kopyayı
/// bir kez `nocturne-deezer` adına ve masaüstü girdisine taşır.
#[cfg(target_os = "linux")]
fn spawn_legacy_install_migration() {
    let (Ok(exe), Some(home)) = (std::env::current_exe(), dirs::home_dir()) else {
        return;
    };
    std::thread::spawn(move || {
        match update_install::migrate_legacy_user_install(&exe, &home, linux_icon::ICON_PNG) {
            Ok(true) => eprintln!("[Updater] Eski kurulum nocturne-deezer adına taşındı."),
            Ok(false) => {}
            Err(error) => eprintln!("[Updater] Eski kurulum taşınamadı: {error}"),
        }
    });
}

fn main() {
    #[cfg(windows)]
    register_windows_app_identity();
    #[cfg(target_os = "linux")]
    spawn_legacy_install_migration();

    let app = gpui_platform::application().with_assets(NocturneAssets);

    app.run(|cx: &mut App| {
        let _ = cx.text_system().add_fonts(vec![
            std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Regular.ttf")),
            std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Medium.ttf")),
            std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Inter-SemiBold.ttf")),
            std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Bold.ttf")),
            std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/Inter-Italic.ttf")),
            std::borrow::Cow::Borrowed(include_bytes!("../assets/fonts/SonoraHangul.ttf")),
        ]);

        let config = AppConfig::load();
        let window_size = match (config.window_width, config.window_height) {
            (Some(width), Some(height)) if width.is_finite() && height.is_finite() => {
                size(px(width.max(860.0)), px(height.max(600.0)))
            }
            _ => size(px(1180.0), px(760.0)),
        };
        let restored_origin = match (config.window_x, config.window_y) {
            (Some(x), Some(y)) if x.is_finite() && y.is_finite() => {
                let origin = point(px(x), px(y));
                cx.displays()
                    .iter()
                    .any(|display| display.bounds().contains(&origin))
                    .then_some(origin)
            }
            _ => None,
        };
        let bounds = restored_origin
            .map(|origin| Bounds {
                origin,
                size: window_size,
            })
            .unwrap_or_else(|| Bounds::centered(None, window_size, cx));
        let initially_maximized = config.window_maximized;
        let window_bounds = if initially_maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        };
        let window_handle = cx
            .open_window(
                WindowOptions {
                    app_id: Some("nocturne-deezer".into()),
                    window_bounds: Some(window_bounds),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Nocturne".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |window, cx| {
                    #[cfg(target_os = "linux")]
                    crate::linux_icon::apply_window_icon(window);
                    cx.new(|cx| {
                        // Süsleme modu birleştiriciden sonradan gelebilir.
                        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
                            .detach();
                        cx.observe_window_bounds(window, |app: &mut NocturneApp, window, _cx| {
                            app.update_window_state(window);
                        })
                        .detach();
                        NocturneApp::new(cx, bounds, initially_maximized)
                    })
                },
            )
            .expect("GPUI ana penceresi açılamadı");

        let view_entity = window_handle.entity(cx).ok();
        cx.on_window_closed(move |cx: &mut App, _window_id| {
            if let Some(ref view) = view_entity {
                let _ = view.update(cx, |app, _| app.persist_before_exit());
            }
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    });
}

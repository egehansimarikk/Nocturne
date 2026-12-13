use crate::audio_cache::{
    AudioCache, AudioFormat, CachedTrack, TrackInfo, VERIFICATION_REQUIRED_MESSAGE,
};
use crate::audio_engine::{AudioEngine, OutputShareMode, StreamInput, StreamSource};
use crate::gapless::{Action, Playback, Prebuffer};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Ses akış kalitesi (Windows `webview_bridge.rs` ve `settings_modal.rs` ile birebir uyumlu).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AudioQuality {
    Standard,
    High,
    #[default]
    HiFi,
    Master,
}

impl AudioQuality {
    pub const ALL: [Self; 4] = [Self::Standard, Self::High, Self::HiFi, Self::Master];

    pub fn title(self) -> &'static str {
        match self {
            AudioQuality::Standard => "Standart",
            AudioQuality::High => "Yüksek Kalite",
            AudioQuality::HiFi => "Hi-Fi (Kayıpsız)",
            AudioQuality::Master => "Master / Hi-Res Çıkış",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            AudioQuality::Standard => "MP3 128 kbps • Düşük bant genişliği ve veri kullanımı",
            AudioQuality::High => "MP3 320 kbps • Yüksek bit hızlı sıkıştırılmış stereo",
            AudioQuality::HiFi => "FLAC 16-bit / 44.1 kHz • CD kalitesi, yaklaşık 1411 kbps",
            AudioQuality::Master => {
                "FLAC kaynak • Yerel 24-bit / 192 kHz'e (veya DAC sınırına) upsampling"
            }
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            AudioQuality::Standard => "STANDARD",
            AudioQuality::High => "HIGH",
            AudioQuality::HiFi => "HIFI",
            AudioQuality::Master => "MASTER",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            AudioQuality::Standard => "MP3 • 128 kbps",
            AudioQuality::High => "MP3 • 320 kbps",
            AudioQuality::HiFi => "FLAC • 16-bit / 44.1 kHz",
            AudioQuality::Master => "FLAC • 24-bit / 192 kHz hedefi",
        }
    }
}

/// Deezer oynatıcısından gelen anlık çalma durumu.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlaybackState {
    pub track_id: u64,
    pub title: String,
    pub artist: String,
    pub artwork: String,
    pub current_time: f64,
    pub duration: f64,
    pub is_playing: bool,
    pub volume: f32,
    pub pending_switch: bool,
}

/// Kullanıcının Deezer çalma listesi özeti.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UserPlaylist {
    pub id: u64,
    pub title: String,
    #[serde(default)]
    pub nb_tracks: u32,
}

/// WebView köprüsünden ana GPUI döngüsüne iletilen olaylar.
#[derive(Debug, Clone)]
pub enum EngineEvent {
    Ready,
    State(PlaybackState),
    EqApplied(bool),
    QualityApplied(AudioQuality),
    Spectrum([f32; 16]),
    TrackEnded,
    PreviousTrack,
    /// Ses, önceden hazırlanan sıradaki parçaya kesintisiz geçti.
    TrackAdvanced {
        track_id: u64,
        play_sequence: u64,
    },
    Playlists(Vec<UserPlaylist>),
    UserId(u64),
    LoginWindowClosed,
    ActionResult {
        success: bool,
        message: String,
        kind: String,
        track_id: u64,
        playlist_id: u64,
    },
}

/// `linux_auth_window.rs` içinden Rust native FLAC motoruna aktarılan akış bilgisi.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedStreamPayload {
    /// Uygulamanın istediği parça; arayüz ve kuyruk bu kimliği kullanır.
    pub track_id: u64,
    /// Akışın ait olduğu parça (FALLBACK ise farklı); şifre çözme anahtarı bundan türetilir.
    pub stream_track_id: u64,
    pub title: String,
    pub artist: String,
    pub artwork: String,
    pub duration_sec: f64,
    pub stream_url: String,
    pub format: String,
    /// Web köprüsü FALLBACK parçasını kullandı mı (`None` = bildirilmedi).
    pub used_fallback: Option<bool>,
}

/// Web köprüsünden gelen akış çözümleme sonucu.
#[derive(Debug, Clone)]
pub(crate) enum StreamResolution {
    Resolved(ResolvedStreamPayload),
    /// Akış adresi alınamadı. `track_id` 0 ise parça bilinmiyor.
    Failed {
        track_id: u64,
        message: String,
    },
    /// Kesintisiz geçiş için önceden çözümlenen akış.
    Prefetched {
        token: u64,
        payload: ResolvedStreamPayload,
    },
    /// Ön çözümleme başarısız; kullanıcıya hata gösterilmez.
    PrefetchFailed {
        token: u64,
        message: String,
    },
    /// Web oturumu Deezer'da doğrulandı.
    SessionVerified,
}

impl StreamResolution {
    /// `prefetch_stream` ve `prefetch_error` iletilerini ayrıştırır.
    pub(crate) fn prefetch_from_message(payload: &serde_json::Value) -> Self {
        let token = payload
            .get("token")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if payload.get("type").and_then(serde_json::Value::as_str) == Some("prefetch_stream") {
            return Self::Prefetched {
                token,
                payload: ResolvedStreamPayload::from_message(payload),
            };
        }
        Self::PrefetchFailed {
            token,
            message: payload
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string(),
        }
    }

    pub(crate) fn failure_from_message(payload: &serde_json::Value) -> Self {
        Self::Failed {
            track_id: payload
                .get("track_id")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
            message: payload
                .get("message")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("Deezer akışı başlatılamadı.")
                .to_string(),
        }
    }
}

const MAX_LOGGED_ERRORS: usize = 8;
/// Betikteki sınırla aynı: döndürülen medya ve alanların tamamı yazılır.
const MAX_LOGGED_ITEMS: usize = 64;

/// Alan değerleri için bilinen kalite sözcükleri (büyük/küçük harf duyarsız).
const QUALITY_WORDS: [&str; 10] = [
    "low", "medium", "high", "standard", "lossless", "lossy", "hifi", "hi_res", "hires", "master",
];

/// Yalnızca küçük sayılar, mantıksal değerler ve kısa kalite adları yazılır.
fn safe_log_value(value: Option<&serde_json::Value>) -> String {
    use serde_json::Value;
    const MAX_NUMBER: f64 = 100_000_000.0;
    match value {
        None | Some(Value::Null) => "null".to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) if number.as_f64().is_some_and(|n| n.abs() <= MAX_NUMBER) => {
            number.to_string()
        }
        Some(Value::String(text)) => {
            let numeric = !text.is_empty()
                && text.len() <= 9
                && text.bytes().all(|b| b.is_ascii_digit() || b == b'.');
            if numeric || QUALITY_WORDS.iter().any(|w| text.eq_ignore_ascii_case(w)) {
                text.clone()
            } else {
                safe_log_name(value).to_string()
            }
        }
        _ => "redacted".to_string(),
    }
}

/// Betikten gelen alan yolunu (`data[0].media[1].bit_depth`) yeniden denetler.
fn safe_log_path(path: Option<&str>) -> &str {
    let segment_ok = |segment: &str| {
        let (name, indexes) = segment.split_at(segment.find('[').unwrap_or(segment.len()));
        let name_ok = name == "*"
            || (name.len() <= 32
                && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
        name_ok
            && indexes
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'[' || b == b']')
    };
    match path {
        Some(path) if path.len() <= 160 && path.split('.').all(segment_ok) => path,
        _ => "redacted",
    }
}

/// Sunucudan gelen bir adı günlüğe yazılabilir hâle getirir. Bilinen adlar listesi
/// kullanılmaz (yeni bir biçim adı görülebilmeli); onun yerine yalnızca kısa,
/// BÜYÜK_HARF_RAKAM biçimindeki adlar geçer. Adres, belirteç ya da çerez bu kalıba uymaz.
fn safe_log_name(value: Option<&serde_json::Value>) -> &str {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return "unknown";
    };
    match value.as_str() {
        Some(name)
            if name.len() <= 24
                && name.starts_with(|c: char| c.is_ascii_uppercase())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_') =>
        {
            name
        }
        _ => "redacted",
    }
}

fn media_label(media: &serde_json::Value) -> String {
    format!(
        "{}/{}",
        safe_log_name(media.get("format")),
        safe_log_name(media.get("cipher"))
    )
}

fn log_list(items: Vec<String>, limit: usize) -> String {
    if items.is_empty() {
        return "none".to_string();
    }
    let omitted = items.len().saturating_sub(limit);
    let mut shown = items.into_iter().take(limit).collect::<Vec<_>>().join(",");
    if omitted > 0 {
        shown.push_str(&format!(",+{omitted}"));
    }
    shown
}

/// `get_url` tanılama iletisinden günlük satırı üretir. Yalnızca adı geçen alanlar
/// okunur; iletideki diğer her şey yok sayılır. Başka aşamalar için `None`.
pub(crate) fn get_url_log_line(payload: &serde_json::Value) -> Option<String> {
    let array = |key: &str| {
        payload
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
    };
    let number = |key: &str| payload.get(key).and_then(serde_json::Value::as_u64);
    let track = number("track_id").unwrap_or(0);
    let media = |key: &str| {
        log_list(
            array(key).iter().map(media_label).collect(),
            MAX_LOGGED_ITEMS,
        )
    };

    match payload.get("stage")?.as_str()? {
        "get_url_request" => Some(format!(
            "[Nocturne] get_url isteği: track={track} requested={}",
            media("formats")
        )),
        "get_url_response" => {
            let status = number("status").unwrap_or(0);
            if payload.get("parsed").and_then(serde_json::Value::as_bool) == Some(false) {
                return Some(format!(
                    "[Nocturne] get_url yanıtı: track={track} http={status} json=invalid"
                ));
            }
            let selected = payload
                .get("selected")
                .filter(|selected| selected.is_object())
                .map_or_else(|| "none".to_string(), media_label);
            let error_codes = log_list(
                array("error_codes")
                    .iter()
                    .filter_map(serde_json::Value::as_i64)
                    .map(|code| code.to_string())
                    .collect(),
                MAX_LOGGED_ERRORS,
            );
            let quality_fields = log_list(
                array("quality_fields")
                    .iter()
                    .map(|field| {
                        format!(
                            "{}={}",
                            safe_log_path(field.get("path").and_then(serde_json::Value::as_str)),
                            safe_log_value(field.get("value"))
                        )
                    })
                    .collect(),
                MAX_LOGGED_ITEMS,
            );
            // "yes" ise arama sınırlara takıldı; "none" alan yok anlamına gelmez.
            let truncated = match payload
                .get("fields_truncated")
                .and_then(serde_json::Value::as_bool)
            {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown",
            };
            Some(format!(
                "[Nocturne] get_url yanıtı: track={track} http={status} json=ok \
                 media_count={} returned={} selected={selected} quality_fields={quality_fields} \
                 fields_truncated={truncated} error_codes={error_codes}",
                array("returned").len(),
                media("returned")
            ))
        }
        _ => None,
    }
}

/// Akış adresi için en uzun bekleme; web isteklerinin kendi zaman aşımı yoktur.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResolveFailure {
    /// Beklenen parça yüklenemedi; motor yükleme durumundan çıkmalı.
    LoadFailed(u64),
    /// Bekleyen yükleme yok (ör. kalite değişiminde yeniden çözümleme); yalnızca bildir.
    NoticeOnly,
    /// Artık istenmeyen bir parçaya ait.
    Ignore,
}

/// İstenen parçanın akış adresi bekleyişini izler.
#[derive(Debug, Default)]
struct ResolveTracker {
    pending: Option<(u64, std::time::Instant)>,
    /// Hata, zaman aşımı ya da durdurma ile vazgeçilen parça; geç yanıtı çalınmaz.
    abandoned: Option<u64>,
    /// Son istenen ya da kesintisiz geçilen parça. Bekleyen istek yokken gelen
    /// akış (kalite değişimi) yalnızca bu parçaya aitse kabul edilir.
    current: Option<u64>,
}

impl ResolveTracker {
    fn begin(&mut self, track_id: u64, now: std::time::Instant) {
        self.pending = Some((track_id, now));
        self.abandoned = None;
        self.current = Some(track_id);
    }

    /// Parça web köprüsü beklenmeden (önbellekten) yüklendi ya da ses ona geçti.
    fn set_current(&mut self, track_id: u64) {
        self.pending = None;
        self.abandoned = None;
        self.current = Some(track_id);
    }

    fn accept_stream(&mut self, track_id: u64) -> bool {
        match self.pending {
            Some((pending, _)) if pending == track_id => {
                self.pending = None;
                true
            }
            Some(_) => false,
            None => {
                self.abandoned != Some(track_id)
                    && self.current.is_none_or(|current| current == track_id)
            }
        }
    }

    /// Bekleyen yüklemeden vazgeçer ve varsa parça kimliğini döndürür.
    fn abandon(&mut self) -> Option<u64> {
        let (track_id, _) = self.pending.take()?;
        self.abandoned = Some(track_id);
        Some(track_id)
    }

    fn fail(&mut self, track_id: u64) -> ResolveFailure {
        match self.pending {
            Some((pending, _)) if track_id == pending || track_id == 0 => {
                self.abandon();
                ResolveFailure::LoadFailed(pending)
            }
            Some(_) => ResolveFailure::Ignore,
            None if track_id != 0 && self.abandoned == Some(track_id) => ResolveFailure::Ignore,
            None => ResolveFailure::NoticeOnly,
        }
    }

    fn expire(&mut self, now: std::time::Instant) -> Option<u64> {
        let (_, since) = self.pending?;
        if now.duration_since(since) < RESOLVE_TIMEOUT {
            return None;
        }
        self.abandon()
    }
}

/// Yüklenemeyen parçayı bırakır. Boş üst veri, önceki parçanın başlığının arayüzdeki
/// yeni seçimin üzerine yazılmasını önler.
fn fail_pending_load(track_id: u64, audio: &AudioEngine, meta_cache: &mut TrackMetadataCache) {
    audio.fail_load(track_id);
    *meta_cache = TrackMetadataCache {
        track_id,
        ..Default::default()
    };
}

/// Çevrimdışıyken önbellekte olmayan parça istendiğinde (`i18n.rs` anahtarı).
const OFFLINE_MISS_MESSAGE: &str = "Çevrimdışı: bu parça önbellekte yok.";

/// Bağlantı varken oturum doğrulaması bundan sık istenmez.
const VERIFY_INTERVAL: Duration = Duration::from_secs(60);

/// Parça çevrimdışı çalınamadığında gösterilecek ileti.
fn offline_message(cache: &AudioCache) -> &'static str {
    if cache.verification_required() {
        VERIFICATION_REQUIRED_MESSAGE
    } else {
        OFFLINE_MISS_MESSAGE
    }
}

/// Bu istek için ağa gitmeden çalınabilecek kopya. Çevrimdışıyken her kalite olur.
fn cached_copy(
    cache: &Arc<AudioCache>,
    track_id: u64,
    quality: AudioQuality,
) -> Option<CachedTrack> {
    cache.lookup(track_id, quality).or_else(|| {
        cache
            .is_offline()
            .then(|| cache.lookup_any(track_id))
            .flatten()
    })
}

fn cached_stream(track_id: u64, track: CachedTrack) -> (StreamSource, TrackMetadataCache) {
    let info = track.info.clone();
    (
        StreamSource {
            track_id,
            stream_track_id: track_id,
            format_hint: track.format().deezer_name().to_string(),
            input: StreamInput::Cached(track),
            used_fallback: None,
            duration_sec: info.duration_sec,
        },
        TrackMetadataCache {
            track_id,
            title: info.title,
            artist: info.artist,
            artwork: info.artwork,
            duration_sec: info.duration_sec,
            pending_switch: false,
        },
    )
}

/// Web köprüsünün çözümlediği akış: aynı biçim zaten diskteyse oradan, değilse
/// ağdan (ve önbelleğe kaydedilerek) çalınır.
fn network_stream(
    cache: &Arc<AudioCache>,
    quality: AudioQuality,
    payload: ResolvedStreamPayload,
) -> (StreamSource, TrackMetadataCache) {
    let track_id = payload.track_id;
    let format = AudioFormat::from_deezer(&payload.format);
    if let Some(track) = format.and_then(|f| cache.lookup_served(track_id, f, quality)) {
        return cached_stream(track_id, track);
    }
    let pending = format.and_then(|format| {
        cache.pending(
            track_id,
            format,
            quality,
            TrackInfo {
                title: payload.title.clone(),
                artist: payload.artist.clone(),
                artwork: payload.artwork.clone(),
                duration_sec: payload.duration_sec,
            },
        )
    });
    let (mut stream, meta) = payload.into_stream_and_metadata();
    if let StreamInput::Network { cache, .. } = &mut stream.input {
        *cache = pending;
    }
    (stream, meta)
}

fn playback_error_event(track_id: u64, message: String) -> EngineEvent {
    EngineEvent::ActionResult {
        success: false,
        message,
        kind: "playback_error".to_string(),
        track_id,
        playlist_id: 0,
    }
}

impl ResolvedStreamPayload {
    fn into_stream_and_metadata(self) -> (StreamSource, TrackMetadataCache) {
        (
            StreamSource {
                track_id: self.track_id,
                stream_track_id: self.stream_track_id,
                input: StreamInput::Network {
                    url: self.stream_url,
                    cache: None,
                },
                format_hint: self.format,
                used_fallback: self.used_fallback,
                duration_sec: self.duration_sec,
            },
            TrackMetadataCache {
                track_id: self.track_id,
                title: self.title,
                artist: self.artist,
                artwork: self.artwork,
                duration_sec: self.duration_sec,
                pending_switch: false,
            },
        )
    }

    /// Web köprüsünün `play_stream` iletisini ayrıştırır.
    pub(crate) fn from_message(payload: &serde_json::Value) -> Self {
        let text = |key: &str, fallback: &str| {
            payload
                .get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or(fallback)
                .to_string()
        };
        let id = |key: &str| {
            payload
                .get(key)
                .and_then(serde_json::Value::as_u64)
                .filter(|id| *id > 0)
        };
        let track_id = id("track_id").unwrap_or(0);
        Self {
            track_id,
            stream_track_id: id("stream_track_id").unwrap_or(track_id),
            title: text("title", ""),
            artist: text("artist", ""),
            artwork: text("artwork", ""),
            duration_sec: payload
                .get("duration_sec")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0),
            stream_url: text("stream_url", ""),
            format: text("format", "FLAC"),
            used_fallback: payload
                .get("used_fallback")
                .and_then(serde_json::Value::as_bool),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum BridgeCommand {
    SendCommand(String),
    PlayTrackId(u64),
    SeekTo(f64),
    SetVolume(f32),
    SetEq {
        enabled: bool,
        bands: [f32; 10],
        preamp_db: f32,
        #[allow(dead_code)]
        apply_in_web: bool,
    },
    SetAudioQuality {
        quality: AudioQuality,
        normalize: bool,
    },
    RefreshPlaylists,
    AddTrackToFavorites(u64),
    RemoveTrackFromFavorites(u64),
    AddTrackToPlaylist {
        track_id: u64,
        playlist_id: u64,
    },
    RemoveTrackFromPlaylist {
        track_id: u64,
        playlist_id: u64,
    },
    CreatePlaylist {
        title: String,
        first_track: Option<u64>,
    },
    DeletePlaylist(u64),
    SetLoginVisible(bool),
    /// Parça kendiliğinden bitince çalınacak parça (kesintisiz geçiş adayı).
    SetNextTrack(Option<u64>),
    /// Arayüzün son oynat/durdur isteğinin sıra numarası.
    UiPlaySequence(u64),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedSession {
    #[serde(default)]
    arl: Option<String>,
    #[serde(default)]
    user_id: Option<u64>,
    #[serde(default)]
    playlists: Vec<UserPlaylist>,
}

#[derive(Debug, Clone, Default)]
struct TrackMetadataCache {
    track_id: u64,
    title: String,
    artist: String,
    artwork: String,
    duration_sec: f64,
    pending_switch: bool,
}

pub(crate) fn webview_data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Nocturne")
        .join("WebViewLinux")
}

pub(crate) fn persist_login_credentials(user_id: u64, arl: String) -> Result<(), String> {
    let data_dir = webview_data_dir();
    fs::create_dir_all(&data_dir)
        .map_err(|error| format!("Deezer veri klasörü oluşturulamadı: {error}"))?;
    fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("Deezer veri klasörü izinleri ayarlanamadı: {error}"))?;
    let mut session = load_persisted_session();
    session.user_id = Some(user_id);
    session.arl = Some(arl);
    let json = serde_json::to_vec_pretty(&session)
        .map_err(|error| format!("Deezer oturumu serileştirilemedi: {error}"))?;
    let path = session_file_path();
    let mut file = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(|error| format!("Deezer oturumu açılamadı: {error}"))?;
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|error| format!("Deezer oturumu izinleri ayarlanamadı: {error}"))?;
    file.set_len(0)
        .map_err(|error| format!("Deezer oturumu sıfırlanamadı: {error}"))?;
    file.write_all(&json)
        .map_err(|error| format!("Deezer oturumu kaydedilemedi: {error}"))
}

fn session_file_path() -> PathBuf {
    webview_data_dir().join("session.json")
}

fn load_persisted_session() -> PersistedSession {
    fs::read_to_string(session_file_path())
        .ok()
        .and_then(|raw| serde_json::from_str::<PersistedSession>(&raw).ok())
        .unwrap_or(PersistedSession {
            arl: None,
            user_id: None,
            playlists: Vec::new(),
        })
}

pub(crate) fn load_persisted_arl() -> Option<String> {
    load_persisted_session()
        .arl
        .filter(|arl| !arl.trim().is_empty())
}

fn save_persisted_session(session: &PersistedSession) {
    if let Ok(json) = serde_json::to_string_pretty(session) {
        let _ = fs::write(session_file_path(), json);
    }
}

fn build_bootstrap_script(
    eq_enabled: bool,
    eq_bands: [f32; 10],
    preamp_db: f32,
    apply_in_web: bool,
    volume: f32,
    quality: AudioQuality,
    normalize: bool,
) -> String {
    let bands_json = format!(
        "[{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2}]",
        eq_bands[0],
        eq_bands[1],
        eq_bands[2],
        eq_bands[3],
        eq_bands[4],
        eq_bands[5],
        eq_bands[6],
        eq_bands[7],
        eq_bands[8],
        eq_bands[9]
    );
    format!(
        r#"
(function() {{
  if (window.__nocturneBridgeInstalled) return;
  window.__nocturneBridgeInstalled = true;

  window.__nocturneCfg = {{
    eqEnabled: {eq_enabled},
    bands: {bands_json},
    preampDb: {preamp_db:.2},
    applyInWeb: {apply_in_web},
    volume: {volume:.4},
    quality: "{quality_str}",
    normalize: {normalize},
    targetTrackId: 0,
    apiToken: '',
    licenseToken: '',
    userId: 0
  }};

  function postHost(payload) {{
    try {{
      if (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.nocturne) {{
        window.webkit.messageHandlers.nocturne.postMessage(JSON.stringify(payload));
      }}
    }} catch (_) {{}}
  }}

  const nativeFetch = window.fetch.bind(window);

  async function gwCall(method, bodyObj = {{}}, forceRefreshToken = false) {{
    if (forceRefreshToken) {{
      window.__nocturneCfg.apiToken = '';
    }}
    let token = window.__nocturneCfg.apiToken;
    if (!token && method !== 'deezer.getUserData') {{
      token = await refreshSessionTokens();
    }}
    const effectiveToken = method === 'deezer.getUserData' ? 'null' : (token || 'null');
    const url = 'https://www.deezer.com/ajax/gw-light.php?method=' + encodeURIComponent(method)
      + '&input=3&api_version=1.0&api_token=' + encodeURIComponent(effectiveToken);
    const response = await nativeFetch(url, {{
      method: 'POST',
      credentials: 'include',
      headers: {{ 'Content-Type': 'application/json' }},
      body: JSON.stringify(bodyObj)
    }});
    if (!response.ok) {{
      throw new Error('HTTP ' + response.status);
    }}
    const data = await response.json();
    if (data?.error && Object.keys(data.error).length > 0 && !forceRefreshToken && method !== 'deezer.getUserData') {{
      return gwCall(method, bodyObj, true);
    }}
    return data;
  }}

  async function refreshSessionTokens() {{
    try {{
      const data = await gwCall('deezer.getUserData', {{}});
      const results = data?.results || {{}};
      window.__nocturneCfg.apiToken = String(results?.checkForm || '');
      window.__nocturneCfg.licenseToken = String(
        results?.USER?.OPTIONS?.license_token ||
        results?.PLAYER_TOKEN ||
        window.__nocturneCfg.licenseToken ||
        ''
      );
      const uid = Number(results?.USER?.USER_ID || 0);
      if (uid > 0) {{
        window.__nocturneCfg.userId = uid;
        postHost({{ type: 'user_id', user_id: uid }});
      }}
      postHost({{
        type: 'playback_diagnostic',
        stage: 'session_check',
        http_status: 200,
        authenticated: Boolean(uid > 0 && window.__nocturneCfg.apiToken)
      }});
      return window.__nocturneCfg.apiToken;
    }} catch (_) {{
      postHost({{
        type: 'playback_diagnostic',
        stage: 'session_check',
        http_status: 0,
        authenticated: false
      }});
      return '';
    }}
  }}

  function desiredFormatsForQuality(quality) {{
    if (quality === 'STANDARD') {{
      return [{{ cipher: 'BF_CBC_STRIPE', format: 'MP3_128' }}];
    }}
    if (quality === 'HIGH') {{
      return [
        {{ cipher: 'BF_CBC_STRIPE', format: 'MP3_320' }},
        {{ cipher: 'BF_CBC_STRIPE', format: 'MP3_128' }}
      ];
    }}
    if (quality === 'MASTER') {{
      return [
        {{ cipher: 'BF_CBC_STRIPE', format: 'FLAC' }},
        {{ cipher: 'BF_CBC_STRIPE', format: 'MP3_320' }},
        {{ cipher: 'BF_CBC_STRIPE', format: 'MP3_128' }}
      ];
    }}
    return [
      {{ cipher: 'BF_CBC_STRIPE', format: 'FLAC' }},
      {{ cipher: 'BF_CBC_STRIPE', format: 'MP3_320' }},
      {{ cipher: 'BF_CBC_STRIPE', format: 'MP3_128' }}
    ];
  }}

  // get_url tanılaması: yanıttan yalnızca biçim/şifre adlarını ve sayısal hata
  // kodlarını alır. Kaynak adresleri, belirteçler ve serbest metin kopyalanmaz.
  function describeMedia(media) {{
    return {{
      format: media?.format,
      cipher: typeof media?.cipher === 'object' ? media?.cipher?.type : media?.cipher
    }};
  }}

  // Yanıtın herhangi bir yerindeki kalite / bit derinliği / örnekleme hızı alanlarını,
  // ayrıca beklenen yerin dışındaki biçim ve şifre alanlarını bulur.
  function collectQualityFields(root) {{
    const wanted = /quality|bitdepth|bitspersample|bitrate|samplerate|samplingrate|samplingfrequency|samplefrequency|resolution|hires|lossless|^bits$|^khz$|formats?$|cipher(type)?$/;
    const secret = /url|uri|href|token|cookie|license|licence|auth|session|secret|key|arl/;
    const structural = ['data', 'media', 'errors', 'sources', 'cipher'];
    const normalize = name => name.toLowerCase().replace(/[^a-z0-9]/g, '');
    const safeKey = name => /^[A-Za-z_][A-Za-z0-9_-]{{0,31}}$/.test(name);
    const fields = [];
    let visited = 0;
    let truncated = false;

    function walk(node, path, inside, depth) {{
      if (node === null || typeof node !== 'object') return;
      if (depth > 8) {{ truncated = true; return; }}
      const isArray = Array.isArray(node);
      for (const [name, value] of Object.entries(node)) {{
        if (++visited > 2000 || fields.length >= 64) {{ truncated = true; return; }}
        if (isArray) {{
          const itemPath = `${{path}}[${{name}}]`;
          if (inside && (value === null || typeof value !== 'object')) {{
            fields.push({{ path: itemPath, value }});
          }} else {{
            walk(value, itemPath, inside, depth + 1);
          }}
          continue;
        }}
        const normalized = normalize(name);
        if (secret.test(normalized)) continue;
        const matched = safeKey(name) && wanted.test(normalized);
        // Bilinmeyen nesne adları yazılmaz: adın kendisi bir belirteç olabilir.
        const shown = matched || structural.includes(name) || (inside && safeKey(name))
          ? name : '*';
        const childPath = path ? `${{path}}.${{shown}}` : shown;
        // data[].media[].format/cipher zaten `returned` listesinde.
        const listed = /^data\[\d+\]\.media\[\d+\](\.cipher)?$/.test(path)
          && (name === 'format' || name === 'cipher' || (path.endsWith('.cipher') && name === 'type'));
        const isObject = value !== null && typeof value === 'object';
        if ((matched || inside) && !listed && !isObject) {{
          fields.push({{ path: childPath, value }});
        }}
        if (isObject) walk(value, childPath, inside || (matched && !listed), depth + 1);
      }}
    }}

    try {{
      walk(root, '', false, 0);
    }} catch (_) {{
      truncated = true;
    }}
    return {{ quality_fields: fields, fields_truncated: truncated }};
  }}

  function summarizeGetUrl(mediaData) {{
    const entries = Array.isArray(mediaData?.data) ? mediaData.data : [];
    const list = value => (Array.isArray(value) ? value : []);
    const errorCodes = [...list(mediaData?.errors), ...entries.flatMap(e => list(e?.errors))]
      .map(e => Number(/^-?\d{{1,10}}$/.test(String(e?.code)) ? e.code : NaN))
      .filter(code => Number.isSafeInteger(code));
    return {{
      returned: entries.flatMap(e => list(e?.media)).map(describeMedia),
      error_codes: errorCodes,
      ...collectQualityFields(mediaData)
    }};
  }}
  // get_url tanılaması sonu

  // ön çözümleme eşlemesi
  function asPrefetch(payload, token) {{
    if (payload.type === 'play_stream') return {{ ...payload, type: 'prefetch_stream', token }};
    if (payload.type === 'playback_error') return {{ ...payload, type: 'prefetch_error', token }};
    return payload.type === 'playback_diagnostic' ? payload : null;
  }}
  // ön çözümleme eşlemesi sonu

  async function resolveAndStreamTrack(trackId, prefetchToken = 0) {{
    const id = Number(trackId);
    // Ön çözümleme çalan parçanın isteğine karışmaz: kendi belirteciyle eskir ve
    // sonucunu ayrı ileti türleriyle bildirir.
    const post = payload => {{
      const message = prefetchToken ? asPrefetch(payload, prefetchToken) : payload;
      if (message) postHost(message);
    }};
    const superseded = () => prefetchToken
      ? window.__nocturneCfg.prefetchToken !== prefetchToken
      : window.__nocturneCfg.targetTrackId !== id;
    if (!Number.isSafeInteger(id) || id <= 0) {{
      post({{ type: 'playback_error', track_id: id, message: 'Geçersiz Deezer parça kimliği.' }});
      return;
    }}

    if (prefetchToken) {{
      window.__nocturneCfg.prefetchToken = prefetchToken;
    }} else {{
      window.__nocturneCfg.targetTrackId = id;
    }}
    post({{
      type: 'playback_diagnostic',
      stage: 'play_requested',
      player_available: true
    }});

    try {{
      if (!window.__nocturneCfg.apiToken || !window.__nocturneCfg.licenseToken) {{
        await refreshSessionTokens();
      }}
      if (superseded()) return;

      const songResp = await gwCall('song.getListData', {{ sng_ids: [id] }});
      if (superseded()) return;

      const rawSong = songResp?.results?.data?.[0];
      const song = rawSong?.FALLBACK?.TRACK_TOKEN ? rawSong.FALLBACK : rawSong;
      const streamTrackId = Number(song?.SNG_ID || id);
      const trackToken = String(song?.TRACK_TOKEN || '');
      if (!song || !trackToken) {{
        post({{
          type: 'playback_error',
          track_id: id,
          message: 'Deezer parça belirteci (TRACK_TOKEN) alınamadı; oturumu kontrol edin.'
        }});
        return;
      }}

      const title = String(song.SNG_TITLE || rawSong?.SNG_TITLE || '');
      const artist = String(song.ART_NAME || rawSong?.ART_NAME || '');
      const coverId = song.ALB_PICTURE || rawSong?.ALB_PICTURE || '';
      const artwork = coverId
        ? ('https://e-cdns-images.dzcdn.net/images/cover/' + coverId + '/500x500-000000-80-0-0.jpg')
        : '';
      const durationSec = Number(song.DURATION || rawSong?.DURATION || 0);

      let licenseToken = window.__nocturneCfg.licenseToken;
      if (!licenseToken) {{
        await refreshSessionTokens();
        licenseToken = window.__nocturneCfg.licenseToken;
      }}

      const formats = desiredFormatsForQuality(window.__nocturneCfg.quality);
      post({{
        type: 'playback_diagnostic',
        stage: 'get_url_request',
        track_id: id,
        formats: formats.map(describeMedia)
      }});

      const mediaResp = await nativeFetch('https://media.deezer.com/v1/get_url', {{
        method: 'POST',
        headers: {{ 'Content-Type': 'application/json' }},
        body: JSON.stringify({{
          license_token: licenseToken,
          media: [{{
            type: 'FULL',
            formats
          }}],
          track_tokens: [trackToken]
        }})
      }});

      if (superseded()) return;

      let mediaData;
      try {{
        mediaData = await mediaResp.json();
      }} catch (err) {{
        post({{
          type: 'playback_diagnostic',
          stage: 'get_url_response',
          track_id: id,
          status: Number(mediaResp.status) || 0,
          parsed: false
        }});
        throw err;
      }}
      const entries = Array.isArray(mediaData?.data) ? mediaData.data : [];
      const mediaList = entries.flatMap(e => Array.isArray(e?.media) ? e.media : []);
      const chosen = mediaList.find(m => Array.isArray(m?.sources) && m.sources.length > 0) || mediaList[0];
      const streamUrl = String(chosen?.sources?.[0]?.url || '');
      const actualFormat = String(chosen?.format || '');
      const cipher = String(typeof chosen?.cipher === 'object' ? (chosen?.cipher?.type || 'BF_CBC_STRIPE') : (chosen?.cipher || 'BF_CBC_STRIPE'));

      post({{
        type: 'playback_diagnostic',
        stage: 'get_url_response',
        track_id: id,
        status: Number(mediaResp.status) || 0,
        parsed: true,
        ...summarizeGetUrl(mediaData),
        selected: chosen ? describeMedia(chosen) : null
      }});

      if (!mediaResp.ok || !streamUrl) {{
        const apiErr = entries[0]?.errors?.[0]?.message || 'Deezer akış URL adresi döndürmedi.';
        post({{
          type: 'playback_error',
          track_id: id,
          message: `Deezer akış hatası: ${{apiErr}}`
        }});
        return;
      }}

      if (!['FLAC', 'MP3_320', 'MP3_128'].includes(actualFormat)) {{
        post({{
          type: 'playback_error',
          track_id: id,
          message: `Desteklenmeyen Deezer akış biçimi: ${{actualFormat || 'bilinmiyor'}}`
        }});
        return;
      }}

      post({{
        type: 'quality_applied',
        quality: window.__nocturneCfg.quality,
        actual_format: actualFormat
      }});

      post({{
        type: 'play_stream',
        track_id: id,
        stream_track_id: streamTrackId,
        used_fallback: song !== rawSong,
        title,
        artist,
        artwork,
        duration_sec: durationSec,
        stream_url: streamUrl,
        format: actualFormat,
        cipher
      }});
    }} catch (err) {{
      post({{
        type: 'playback_error',
        track_id: id,
        message: 'Deezer FLAC akışı çözümlenemedi: ' + String(err?.message || err)
      }});
    }}
  }}

  async function fetchAllUserPlaylists() {{
    try {{
      const userData = await gwCall('deezer.getUserData', {{}});
      const results = userData?.results || {{}};
      window.__nocturneCfg.apiToken = String(results?.checkForm || window.__nocturneCfg.apiToken || '');
      window.__nocturneCfg.licenseToken = String(
        results?.USER?.OPTIONS?.license_token ||
        results?.PLAYER_TOKEN ||
        window.__nocturneCfg.licenseToken ||
        ''
      );
      const uid = Number(results?.USER?.USER_ID || window.__nocturneCfg.userId || 0);
      if (!uid) return;
      window.__nocturneCfg.userId = uid;
      postHost({{ type: 'user_id', user_id: uid }});

      const seen = new Set();
      const collected = [];
      const pushPlaylist = (raw) => {{
        const id = Number(raw?.PLAYLIST_ID || raw?.id || 0);
        const title = String(raw?.TITLE || raw?.title || '').trim();
        const nbTracks = Number(raw?.NB_SONG || raw?.NB_SONGS || raw?.nb_tracks || 0);
        if (id > 0 && title && !seen.has(id)) {{
          seen.add(id);
          collected.push({{ id, title, nb_tracks: nbTracks }});
        }}
      }};

      const embeddedLists = results?.USER?.PLAYLISTS?.data || results?.PLAYLISTS?.data || [];
      if (Array.isArray(embeddedLists)) {{
        embeddedLists.forEach(pushPlaylist);
      }}

      let index = 0;
      const nb = 100;
      for (let page = 0; page < 20; page++) {{
        const resp = await gwCall('user.getPlaylists', {{
          user_id: uid,
          tab: 'playlists',
          nb,
          start: index
        }});
        const batch = resp?.results?.data || resp?.results || [];
        if (!Array.isArray(batch) || batch.length === 0) break;
        batch.forEach(pushPlaylist);
        if (batch.length < nb) break;
        index += batch.length;
      }}

      postHost({{ type: 'playlists', items: collected }});
    }} catch (_) {{}}
  }}

  window.__nocturneHandleMessage = function(data) {{
    if (!data || !data.type) return;
    if (data.type === 'play_track') {{
      resolveAndStreamTrack(data.id);
    }} else if (data.type === 'prefetch_track') {{
      resolveAndStreamTrack(data.id, Number(data.token));
    }} else if (data.type === 'track_advanced') {{
      // Ses sıradakine geçti: kalite değişimi artık bu parçayı yeniden çözmeli.
      window.__nocturneCfg.targetTrackId = Number(data.id);
    }} else if (data.type === 'set_quality') {{
      const changed = window.__nocturneCfg.quality !== String(data.quality || 'HIFI');
      window.__nocturneCfg.quality = String(data.quality || 'HIFI');
      window.__nocturneCfg.normalize = !!data.normalize_volume;
      postHost({{ type: 'quality_applied', quality: window.__nocturneCfg.quality }});
      if (changed && window.__nocturneCfg.targetTrackId > 0) {{
        resolveAndStreamTrack(window.__nocturneCfg.targetTrackId);
      }}
    }} else if (data.type === 'verify_session') {{
      refreshSessionTokens();
    }} else if (data.type === 'fetch_playlists') {{
      fetchAllUserPlaylists();
    }} else if (data.type === 'favorite_track') {{
      const trackId = Number(data.id || 0);
      gwCall('favorite_song.add', {{ SNG_ID: trackId }})
        .then(() => postHost({{
          type: 'action_result',
          success: true,
          message: 'Şarkı beğenilenlere eklendi.',
          kind: 'favorite',
          track_id: trackId,
          playlist_id: 0
        }}))
        .catch(() => postHost({{
          type: 'action_result',
          success: false,
          message: 'Şarkı beğenilenlere eklenemedi.',
          kind: 'favorite',
          track_id: trackId,
          playlist_id: 0
        }}));
    }} else if (data.type === 'unfavorite_track') {{
      const trackId = Number(data.id || 0);
      gwCall('favorite_song.remove', {{ SNG_ID: trackId }})
        .then(() => postHost({{
          type: 'action_result',
          success: true,
          message: 'Şarkı beğenilenlerden çıkarıldı.',
          kind: 'unfavorite',
          track_id: trackId,
          playlist_id: 0
        }}))
        .catch(() => postHost({{
          type: 'action_result',
          success: false,
          message: 'Şarkı beğenilenlerden çıkarılamadı.',
          kind: 'unfavorite',
          track_id: trackId,
          playlist_id: 0
        }}));
    }} else if (data.type === 'add_track_to_playlist') {{
      const trackId = Number(data.track_id || 0);
      const playlistId = Number(data.playlist_id || 0);
      gwCall('playlist.addSongs', {{
        playlist_id: String(playlistId),
        songs: [[trackId, 0]],
        offset: -1
      }})
        .then(() => {{
          fetchAllUserPlaylists();
          postHost({{
            type: 'action_result',
            success: true,
            message: 'Şarkı çalma listesine eklendi.',
            kind: 'playlist_add',
            track_id: trackId,
            playlist_id: playlistId
          }});
        }})
        .catch(() => postHost({{
          type: 'action_result',
          success: false,
          message: 'Şarkı çalma listesine eklenemedi.',
          kind: 'playlist_add',
          track_id: trackId,
          playlist_id: playlistId
        }}));
    }} else if (data.type === 'remove_track_from_playlist') {{
      const trackId = Number(data.track_id || 0);
      const playlistId = Number(data.playlist_id || 0);
      gwCall('playlist.deleteSongs', {{
        playlist_id: String(playlistId),
        songs: [[trackId, 0]]
      }})
        .then(() => {{
          fetchAllUserPlaylists();
          postHost({{
            type: 'action_result',
            success: true,
            message: 'Şarkı çalma listesinden çıkarıldı.',
            kind: 'playlist_track_removed',
            track_id: trackId,
            playlist_id: playlistId
          }});
        }})
        .catch(() => postHost({{
          type: 'action_result',
          success: false,
          message: 'Şarkı çalma listesinden çıkarılamadı.',
          kind: 'playlist_track_removed',
          track_id: trackId,
          playlist_id: playlistId
        }}));
    }} else if (data.type === 'create_playlist') {{
      const title = String(data.title || '').trim();
      const firstTrack = Number(data.track_id || 0);
      const songs = firstTrack > 0 ? [[firstTrack, 0]] : [];
      gwCall('playlist.create', {{
        title,
        description: '',
        songs,
        status: 0
      }})
        .then((res) => {{
          const newId = Number(res?.results || 0);
          fetchAllUserPlaylists();
          postHost({{
            type: 'action_result',
            success: newId > 0,
            message: newId > 0 ? 'Çalma listesi oluşturuldu.' : 'Çalma listesi oluşturulamadı.',
            kind: newId > 0 ? 'playlist_created' : 'playlist_create_error',
            track_id: firstTrack,
            playlist_id: newId
          }});
        }})
        .catch(() => postHost({{
          type: 'action_result',
          success: false,
          message: 'Çalma listesi oluşturulamadı.',
          kind: 'playlist_create_error',
          track_id: firstTrack,
          playlist_id: 0
        }}));
    }} else if (data.type === 'delete_playlist') {{
      const playlistId = Number(data.playlist_id || 0);
      gwCall('playlist.delete', {{ playlist_id: String(playlistId) }})
        .then(() => {{
          fetchAllUserPlaylists();
          postHost({{
            type: 'action_result',
            success: true,
            message: 'Çalma listesi silindi.',
            kind: 'playlist_deleted',
            track_id: playlistId,
            playlist_id: playlistId
          }});
        }})
        .catch(() => postHost({{
          type: 'action_result',
          success: false,
          message: 'Çalma listesi silinemedi.',
          kind: 'playlist_deleted',
          track_id: playlistId,
          playlist_id: playlistId
        }}));
    }}
  }};

  const signalReady = async () => {{
    await refreshSessionTokens();
    postHost({{ type: 'eq_applied', applied: !!window.__nocturneCfg.eqEnabled }});
    postHost({{ type: 'quality_applied', quality: window.__nocturneCfg.quality }});
    postHost({{ type: 'ready' }});
    fetchAllUserPlaylists();
  }};
  if (document.readyState === 'loading') {{
    document.addEventListener('DOMContentLoaded', signalReady, {{ once: true }});
  }} else {{
    signalReady();
  }}
}})();
"#,
        quality_str = quality.as_str()
    )
}

/// Linux için Deezer WebView API + Native Rust FLAC ses motoru köprüsü.
pub struct DeezerEngine {
    pub rx: Receiver<EngineEvent>,
    cmd_tx: Sender<BridgeCommand>,
    login_visible: Arc<Mutex<bool>>,
    native_audio: Arc<AudioEngine>,
    /// Oynat/durdur istekleri sayacı; eskimiş geçiş olaylarını ayırt eder.
    play_sequence: AtomicU64,
    /// Köprüye en son bildirilen aday (`None` = henüz bildirilmedi).
    sent_next_track: Mutex<Option<Option<u64>>>,
}

impl DeezerEngine {
    pub fn audio_engine(&self) -> Arc<AudioEngine> {
        Arc::clone(&self.native_audio)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn_with_eq(
        eq_enabled: bool,
        eq_bands: [f32; 10],
        eq_preamp_db: f32,
        apply_in_web: bool,
        volume: f32,
        quality: AudioQuality,
        normalize: bool,
        cache: Arc<AudioCache>,
    ) -> Self {
        let (evt_tx, evt_rx) = mpsc::channel::<EngineEvent>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<BridgeCommand>();
        let (stream_tx, stream_rx) = mpsc::channel::<StreamResolution>();
        let login_visible = Arc::new(Mutex::new(false));
        let login_visible_clone = Arc::clone(&login_visible);
        let (webview_tx, webview_rx) = mpsc::channel::<String>();

        let native_audio = AudioEngine::start(
            OutputShareMode::Shared,
            eq_enabled,
            eq_bands,
            eq_preamp_db,
            None,
        );
        native_audio.set_volume(volume);

        let evt_for_ended = evt_tx.clone();
        native_audio.set_on_track_ended(move || {
            let _ = evt_for_ended.send(EngineEvent::TrackEnded);
        });
        let evt_for_audio_error = evt_tx.clone();
        let cache_for_audio_error = Arc::clone(&cache);
        native_audio.set_on_error(move |error| {
            // Hata ağ kopmasından olabilir.
            cache_for_audio_error.check_connectivity();
            let _ = evt_for_audio_error.send(EngineEvent::ActionResult {
                success: false,
                message: error.message,
                kind: "playback_error".to_string(),
                track_id: error.track_id,
                playlist_id: 0,
            });
        });

        let reload_web = Arc::new(AtomicBool::new(false));
        let auth_window_tx = crate::linux_auth_window::spawn(
            evt_tx.clone(),
            Arc::clone(&login_visible),
            webview_rx,
            stream_tx,
            Arc::clone(&reload_web),
            build_bootstrap_script(
                eq_enabled,
                eq_bands,
                eq_preamp_db,
                apply_in_web,
                volume,
                quality,
                normalize,
            ),
        );

        let cmd_tx_for_mpris = cmd_tx.clone();
        let native_audio_for_worker = Arc::clone(&native_audio);
        thread::spawn(move || {
            Self::run_bridge_worker(
                evt_tx,
                cmd_rx,
                cmd_tx_for_mpris,
                stream_rx,
                webview_tx,
                auth_window_tx,
                login_visible_clone,
                native_audio_for_worker,
                quality,
                cache,
                reload_web,
            );
        });

        Self {
            rx: evt_rx,
            cmd_tx,
            login_visible,
            native_audio,
            play_sequence: AtomicU64::new(0),
            sent_next_track: Mutex::new(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_bridge_worker(
        evt_tx: Sender<EngineEvent>,
        cmd_rx: Receiver<BridgeCommand>,
        cmd_tx_for_mpris: Sender<BridgeCommand>,
        stream_rx: Receiver<StreamResolution>,
        webview_tx: Sender<String>,
        auth_window_tx: Sender<bool>,
        login_visible: Arc<Mutex<bool>>,
        native_audio: Arc<AudioEngine>,
        initial_quality: AudioQuality,
        cache: Arc<AudioCache>,
        reload_web: Arc<AtomicBool>,
    ) {
        let mut mpris = crate::mpris_linux::MprisHandle::start(cmd_tx_for_mpris);
        let mut session = load_persisted_session();
        let mut meta_cache = TrackMetadataCache::default();
        let mut resolving = ResolveTracker::default();
        let mut prebuffer = Prebuffer::<TrackMetadataCache>::default();
        let mut stream_quality = initial_quality;
        let mut ui_play_sequence = 0u64;
        let mut was_network_down = false;
        let mut last_verify_request: Option<std::time::Instant> = None;

        if let Some(uid) = session.user_id {
            let _ = evt_tx.send(EngineEvent::UserId(uid));
        }
        if !session.playlists.is_empty() {
            let _ = evt_tx.send(EngineEvent::Playlists(session.playlists.clone()));
        }

        let mut last_state_emit = std::time::Instant::now();

        loop {
            while let Ok(cmd) = cmd_rx.try_recv() {
                // Parça isteği, önbellekte yoksa aşağıda gönderilir.
                if !matches!(cmd, BridgeCommand::PlayTrackId(_))
                    && let Some(payload) = Self::webview_payload(&cmd)
                {
                    let _ = webview_tx.send(payload);
                }
                match cmd {
                    BridgeCommand::SendCommand(raw_cmd) => {
                        if raw_cmd == "toggle" {
                            native_audio.toggle_pause();
                        } else if raw_cmd == "pause" {
                            native_audio.set_paused(true);
                        } else if raw_cmd == "play" {
                            native_audio.set_paused(false);
                        } else if raw_cmd == "stop" {
                            prebuffer.reset();
                            if resolving.abandon().is_some() {
                                meta_cache.pending_switch = false;
                            }
                            native_audio.stop_playback();
                        } else if raw_cmd == "restart" {
                            native_audio.seek_to(0.0);
                            native_audio.set_paused(false);
                        } else if raw_cmd == "next" {
                            let _ = evt_tx.send(EngineEvent::TrackEnded);
                        } else if raw_cmd == "previous" || raw_cmd == "prev" {
                            let _ = evt_tx.send(EngineEvent::PreviousTrack);
                        } else if let Some(sec_str) = raw_cmd.strip_prefix("seek:") {
                            if let Ok(sec) = sec_str.parse::<f64>() {
                                native_audio.seek_to(sec);
                            }
                        } else if let Some(vol_str) = raw_cmd.strip_prefix("vol:")
                            && let Ok(vol) = vol_str.parse::<f32>()
                        {
                            native_audio.set_volume(vol);
                        }
                    }
                    BridgeCommand::PlayTrackId(track_id) => {
                        // `begin_load` motordaki hazırlığı da atar.
                        prebuffer.clear();
                        meta_cache.track_id = track_id;
                        meta_cache.pending_switch = true;
                        resolving.begin(track_id, std::time::Instant::now());
                        native_audio.begin_load(track_id);
                        if let Some(track) = cached_copy(&cache, track_id, stream_quality) {
                            resolving.set_current(track_id);
                            let (stream, meta) = cached_stream(track_id, track);
                            meta_cache = meta;
                            Self::start_stream(&native_audio, &evt_tx, stream);
                            // Kalite değişimi artık bu parçayı yeniden çözmeli.
                            Self::announce_current(&webview_tx, track_id);
                        } else if cache.is_offline() {
                            resolving.abandon();
                            fail_pending_load(track_id, &native_audio, &mut meta_cache);
                            let _ = evt_tx.send(playback_error_event(
                                track_id,
                                offline_message(&cache).to_string(),
                            ));
                        } else if let Some(payload) =
                            Self::webview_payload(&BridgeCommand::PlayTrackId(track_id))
                        {
                            let _ = webview_tx.send(payload);
                        }
                    }
                    BridgeCommand::SeekTo(seconds) => {
                        native_audio.seek_to(seconds);
                    }
                    BridgeCommand::SetVolume(volume) => {
                        native_audio.set_volume(volume);
                    }
                    BridgeCommand::SetEq {
                        enabled,
                        bands,
                        preamp_db,
                        ..
                    } => {
                        native_audio.set_eq(enabled, bands, preamp_db);
                        let _ = evt_tx.send(EngineEvent::EqApplied(enabled));
                    }
                    BridgeCommand::SetAudioQuality { quality, .. } => {
                        // Eski kalitede hazırlanan parça atılır.
                        if quality != stream_quality {
                            stream_quality = quality;
                            if prebuffer.reset() {
                                native_audio.cancel_next();
                            }
                        }
                    }
                    BridgeCommand::SetNextTrack(next) => {
                        if prebuffer.set_next(next) {
                            native_audio.cancel_next();
                        }
                    }
                    BridgeCommand::UiPlaySequence(sequence) => ui_play_sequence = sequence,
                    BridgeCommand::AddTrackToFavorites(_)
                    | BridgeCommand::RemoveTrackFromFavorites(_)
                    | BridgeCommand::AddTrackToPlaylist { .. }
                    | BridgeCommand::RemoveTrackFromPlaylist { .. } => {}
                    BridgeCommand::RefreshPlaylists => {
                        session = load_persisted_session();
                        if let Some(uid) = session.user_id {
                            let _ = evt_tx.send(EngineEvent::UserId(uid));
                            if let Some(lists) = Self::fetch_user_playlists(uid)
                                && !lists.is_empty()
                            {
                                session.playlists = lists.clone();
                                save_persisted_session(&session);
                                let _ = evt_tx.send(EngineEvent::Playlists(lists));
                            } else if !session.playlists.is_empty() {
                                let _ =
                                    evt_tx.send(EngineEvent::Playlists(session.playlists.clone()));
                            }
                        }
                    }
                    BridgeCommand::CreatePlaylist { title, first_track } => {
                        if session.user_id.is_none() {
                            let _ = evt_tx.send(EngineEvent::ActionResult {
                                success: false,
                                message: "Çalma listesine eklemek için önce Deezer oturumu aç."
                                    .to_string(),
                                kind: "playlist_create_error".to_string(),
                                track_id: first_track.unwrap_or(0),
                                playlist_id: 0,
                            });
                        } else {
                            let _ = title;
                        }
                    }
                    BridgeCommand::DeletePlaylist(playlist_id) => {
                        session.playlists.retain(|pl| pl.id != playlist_id);
                        save_persisted_session(&session);
                        let _ = evt_tx.send(EngineEvent::Playlists(session.playlists.clone()));
                    }
                    BridgeCommand::SetLoginVisible(visible) => {
                        if let Ok(mut guard) = login_visible.lock() {
                            *guard = visible;
                        }
                        let _ = auth_window_tx.send(visible);
                    }
                }
            }

            native_audio.service_output();

            // Açılışta bağlantı yoksa web sayfası yüklenemez; bağlantı dönünce
            // yeniden yüklenir.
            let network_down = cache.is_network_down();
            if was_network_down && !network_down {
                reload_web.store(true, Ordering::SeqCst);
            }
            was_network_down = network_down;

            if last_verify_request.is_none_or(|at| at.elapsed() >= VERIFY_INTERVAL)
                && cache.should_verify_session()
            {
                last_verify_request = Some(std::time::Instant::now());
                let _ = webview_tx.send(r#"{"type":"verify_session"}"#.to_string());
            }

            while let Ok(resolution) = stream_rx.try_recv() {
                let resolved = match resolution {
                    StreamResolution::Resolved(resolved) => {
                        cache.mark_verified();
                        resolved
                    }
                    StreamResolution::SessionVerified => {
                        cache.mark_verified();
                        continue;
                    }
                    StreamResolution::Failed { track_id, message } => {
                        cache.check_connectivity();
                        let failed_id = match resolving.fail(track_id) {
                            ResolveFailure::LoadFailed(id) => {
                                // Ağ hatasında başka kalitedeki kopya da olur.
                                if let Some(track) = cache.lookup_any(id) {
                                    resolving.set_current(id);
                                    let (stream, meta) = cached_stream(id, track);
                                    meta_cache = meta;
                                    Self::start_stream(&native_audio, &evt_tx, stream);
                                    continue;
                                }
                                fail_pending_load(id, &native_audio, &mut meta_cache);
                                id
                            }
                            ResolveFailure::NoticeOnly if !cache.is_offline() => track_id,
                            ResolveFailure::NoticeOnly | ResolveFailure::Ignore => continue,
                        };
                        let message = if cache.verification_required() {
                            VERIFICATION_REQUIRED_MESSAGE.to_string()
                        } else {
                            message
                        };
                        let _ = evt_tx.send(playback_error_event(failed_id, message));
                        continue;
                    }
                    StreamResolution::Prefetched { token, payload } => {
                        cache.mark_verified();
                        // İptal edilmiş isteğin geç yanıtı yok sayılır.
                        if prebuffer.resolved(token) != Some(payload.track_id) {
                            continue;
                        }
                        let track_id = payload.track_id;
                        let (stream, meta) = network_stream(&cache, stream_quality, payload);
                        if native_audio.stage_next(stream) {
                            prebuffer.staged(track_id, meta);
                        } else {
                            prebuffer.failed(token);
                        }
                        continue;
                    }
                    StreamResolution::PrefetchFailed { token, message } => {
                        if prebuffer.failed(token) {
                            cache.check_connectivity();
                            eprintln!("[Nocturne Linux] Sıradaki parça çözümlenemedi: {message}");
                        }
                        continue;
                    }
                };
                // Kullanıcı bu arada başka parça istediyse ya da vazgeçildiyse geç
                // gelen yanıt yok sayılır.
                if !resolving.accept_stream(resolved.track_id) {
                    continue;
                }
                // Aynı parça yeni kaliteyle baştan yüklenebilir; hazırlık geçersiz.
                prebuffer.reset();
                let (stream, meta) = network_stream(&cache, stream_quality, resolved);
                meta_cache = meta;
                Self::start_stream(&native_audio, &evt_tx, stream);
            }

            // Bağlantı olmadığı anlaşıldıysa web köprüsünün zaman aşımı beklenmez.
            let offline_pending = cache.is_offline().then(|| resolving.abandon()).flatten();
            if let Some(track_id) =
                offline_pending.or_else(|| resolving.expire(std::time::Instant::now()))
            {
                cache.check_connectivity();
                if let Some(track) = cache.lookup_any(track_id) {
                    resolving.set_current(track_id);
                    let (stream, meta) = cached_stream(track_id, track);
                    meta_cache = meta;
                    Self::start_stream(&native_audio, &evt_tx, stream);
                } else {
                    fail_pending_load(track_id, &native_audio, &mut meta_cache);
                    let message = if cache.is_offline() || cache.verification_required() {
                        offline_message(&cache)
                    } else {
                        "Deezer akış adresi zamanında alınamadı."
                    };
                    let _ = evt_tx.send(playback_error_event(track_id, message.to_string()));
                }
            }

            // Geçiş ve durum aynı anda okunur: yeni parça kimliği eski başlıkla
            // eşleşmez.
            let poll = native_audio.poll_playback();
            let advanced = poll.transition.map(|transition| transition.to_track_id);
            if let Some(track_id) = advanced {
                meta_cache = prebuffer
                    .advance(track_id)
                    .unwrap_or_else(|| TrackMetadataCache {
                        track_id,
                        ..Default::default()
                    });
                resolving.set_current(track_id);
                Self::announce_current(&webview_tx, track_id);
                native_audio.refresh_source_badge();
                // Durumdan önce gönderilir ki arayüz yeni parçayı tanısın.
                let _ = evt_tx.send(EngineEvent::TrackAdvanced {
                    track_id,
                    play_sequence: ui_play_sequence,
                });
            }

            let playback = Playback {
                track_id: poll.snapshot.track_id,
                position: poll.snapshot.position_secs,
                duration: poll.snapshot.duration_secs,
                ready: poll.ready_for_next,
            };
            match prebuffer.tick(std::time::Instant::now(), playback, poll.staged_track_id) {
                Action::None => {}
                Action::Resolve { track_id, token } => {
                    if let Some(track) = cached_copy(&cache, track_id, stream_quality) {
                        let (stream, meta) = cached_stream(track_id, track);
                        if native_audio.stage_next(stream) {
                            prebuffer.staged(track_id, meta);
                        } else {
                            prebuffer.failed(token);
                        }
                    } else if cache.is_offline() {
                        prebuffer.failed(token);
                    } else {
                        let _ = webview_tx.send(
                            serde_json::json!({
                                "type": "prefetch_track", "id": track_id, "token": token,
                            })
                            .to_string(),
                        );
                    }
                }
                Action::Discard => native_audio.cancel_next(),
            }

            if advanced.is_some() || last_state_emit.elapsed() >= Duration::from_millis(120) {
                last_state_emit = std::time::Instant::now();
                let snap = poll.snapshot;
                let active_id = if snap.track_id > 0 {
                    snap.track_id
                } else {
                    meta_cache.track_id
                };
                let duration = if snap.duration_secs > 0.0 {
                    snap.duration_secs
                } else {
                    meta_cache.duration_sec
                };
                let state_snapshot = PlaybackState {
                    track_id: active_id,
                    title: meta_cache.title.clone(),
                    artist: meta_cache.artist.clone(),
                    artwork: meta_cache.artwork.clone(),
                    current_time: snap.position_secs,
                    duration,
                    is_playing: snap.is_playing,
                    volume: snap.volume,
                    pending_switch: meta_cache.pending_switch,
                };
                if let Some(mpris_srv) = mpris.as_mut() {
                    mpris_srv.sync_state(&state_snapshot);
                }
                let _ = evt_tx.send(EngineEvent::State(state_snapshot));
            }

            thread::sleep(Duration::from_millis(25));
        }
    }

    fn start_stream(audio: &AudioEngine, events: &Sender<EngineEvent>, stream: StreamSource) {
        let track_id = stream.track_id;
        if let Err(message) = audio.play_stream(stream) {
            let _ = events.send(playback_error_event(track_id, message));
        }
    }

    /// Web köprüsüne sesin hangi parçada olduğunu bildirir.
    fn announce_current(webview: &Sender<String>, track_id: u64) {
        let _ = webview
            .send(serde_json::json!({ "type": "track_advanced", "id": track_id }).to_string());
    }

    fn webview_payload(command: &BridgeCommand) -> Option<String> {
        let payload = match command {
            BridgeCommand::PlayTrackId(track_id) => serde_json::json!({
                "type": "play_track",
                "id": track_id,
            }),
            BridgeCommand::SetAudioQuality { quality, normalize } => serde_json::json!({
                "type": "set_quality",
                "quality": quality.as_str(),
                "normalize_volume": normalize,
            }),
            BridgeCommand::RefreshPlaylists => serde_json::json!({ "type": "fetch_playlists" }),
            BridgeCommand::AddTrackToFavorites(track_id) => serde_json::json!({
                "type": "favorite_track",
                "id": track_id,
            }),
            BridgeCommand::RemoveTrackFromFavorites(track_id) => serde_json::json!({
                "type": "unfavorite_track",
                "id": track_id,
            }),
            BridgeCommand::AddTrackToPlaylist {
                track_id,
                playlist_id,
            } => serde_json::json!({
                "type": "add_track_to_playlist",
                "track_id": track_id,
                "playlist_id": playlist_id,
            }),
            BridgeCommand::RemoveTrackFromPlaylist {
                track_id,
                playlist_id,
            } => serde_json::json!({
                "type": "remove_track_from_playlist",
                "track_id": track_id,
                "playlist_id": playlist_id,
            }),
            BridgeCommand::CreatePlaylist { title, first_track } => serde_json::json!({
                "type": "create_playlist",
                "title": title,
                "track_id": first_track,
            }),
            BridgeCommand::DeletePlaylist(playlist_id) => serde_json::json!({
                "type": "delete_playlist",
                "playlist_id": playlist_id,
            }),
            BridgeCommand::SendCommand(_)
            | BridgeCommand::SeekTo(_)
            | BridgeCommand::SetVolume(_)
            | BridgeCommand::SetEq { .. }
            | BridgeCommand::SetNextTrack(_)
            | BridgeCommand::UiPlaySequence(_)
            | BridgeCommand::SetLoginVisible(_) => return None,
        };
        Some(payload.to_string())
    }

    fn fetch_user_playlists(user_id: u64) -> Option<Vec<UserPlaylist>> {
        #[derive(Deserialize)]
        struct PlaylistsResp {
            #[serde(default)]
            data: Vec<UserPlaylist>,
        }
        let url = format!("https://api.deezer.com/user/{user_id}/playlists?limit=100");
        let resp = reqwest::blocking::get(url).ok()?;
        let parsed = resp.json::<PlaylistsResp>().ok()?;
        Some(parsed.data)
    }

    pub fn pump(&self) {}

    pub fn send_command(&self, cmd: &str) {
        if cmd == "stop" {
            self.begin_play_request();
        }
        let _ = self
            .cmd_tx
            .send(BridgeCommand::SendCommand(cmd.to_string()));
    }

    fn begin_play_request(&self) {
        let sequence = self.play_sequence.fetch_add(1, Ordering::SeqCst) + 1;
        self.forget_next_track();
        let _ = self.cmd_tx.send(BridgeCommand::UiPlaySequence(sequence));
    }

    /// Bir geçiş olayı hâlâ arayüzün son isteğine mi ait.
    pub fn is_current_play_sequence(&self, sequence: u64) -> bool {
        self.play_sequence.load(Ordering::SeqCst) == sequence
    }

    /// Sıradaki adayı bildirir; yalnızca değiştiğinde köprüye gider.
    pub fn set_next_track(&self, next: Option<u64>) {
        let Ok(mut sent) = self.sent_next_track.lock() else {
            return;
        };
        if *sent != Some(next) {
            *sent = Some(next);
            let _ = self.cmd_tx.send(BridgeCommand::SetNextTrack(next));
        }
    }

    /// Köprü adayı unuttu; sıradaki bildirim aynı olsa da gönderilsin.
    pub fn forget_next_track(&self) {
        if let Ok(mut sent) = self.sent_next_track.lock() {
            *sent = None;
        }
    }

    pub fn play_track_id(&self, track_id: u64) {
        self.begin_play_request();
        let _ = self.cmd_tx.send(BridgeCommand::PlayTrackId(track_id));
    }

    pub fn seek_to(&self, seconds: f64) {
        let _ = self.cmd_tx.send(BridgeCommand::SeekTo(seconds));
    }

    pub fn set_volume(&self, volume: f32) {
        let _ = self.cmd_tx.send(BridgeCommand::SetVolume(volume));
    }

    pub fn set_eq(&self, enabled: bool, bands: [f32; 10], preamp_db: f32, apply_in_web: bool) {
        let _ = self.cmd_tx.send(BridgeCommand::SetEq {
            enabled,
            bands,
            preamp_db,
            apply_in_web,
        });
    }

    pub fn set_audio_quality(&self, quality: AudioQuality, normalize: bool) {
        let _ = self
            .cmd_tx
            .send(BridgeCommand::SetAudioQuality { quality, normalize });
    }

    pub fn refresh_playlists(&self) {
        let _ = self.cmd_tx.send(BridgeCommand::RefreshPlaylists);
    }

    pub fn add_track_to_favorites(&self, track_id: u64) {
        let _ = self
            .cmd_tx
            .send(BridgeCommand::AddTrackToFavorites(track_id));
    }

    pub fn remove_track_from_favorites(&self, track_id: u64) {
        let _ = self
            .cmd_tx
            .send(BridgeCommand::RemoveTrackFromFavorites(track_id));
    }

    pub fn add_track_to_playlist(&self, track_id: u64, playlist_id: u64) {
        let _ = self.cmd_tx.send(BridgeCommand::AddTrackToPlaylist {
            track_id,
            playlist_id,
        });
    }

    pub fn remove_track_from_playlist(&self, track_id: u64, playlist_id: u64) {
        let _ = self.cmd_tx.send(BridgeCommand::RemoveTrackFromPlaylist {
            track_id,
            playlist_id,
        });
    }

    pub fn create_playlist(&self, title: String, first_track: Option<u64>) {
        let _ = self
            .cmd_tx
            .send(BridgeCommand::CreatePlaylist { title, first_track });
    }

    pub fn delete_playlist(&self, playlist_id: u64) {
        let _ = self.cmd_tx.send(BridgeCommand::DeletePlaylist(playlist_id));
    }

    pub fn toggle_login_window(&self) -> bool {
        let next = self.login_visible.lock().map(|g| !*g).unwrap_or(false);
        let _ = self.cmd_tx.send(BridgeCommand::SetLoginVisible(next));
        next
    }
}

#[cfg(test)]
mod tests {
    use super::{RESOLVE_TIMEOUT, ResolveFailure, ResolveTracker, StreamResolution};
    use std::time::{Duration, Instant};

    #[test]
    fn resolution_failure_ends_the_pending_load_and_blocks_late_streams() {
        let now = Instant::now();
        let mut tracker = ResolveTracker::default();
        tracker.begin(5, now);

        assert_eq!(
            tracker.fail(4),
            ResolveFailure::Ignore,
            "eski parçanın hatası"
        );
        assert_eq!(tracker.fail(5), ResolveFailure::LoadFailed(5));
        assert_eq!(tracker.fail(5), ResolveFailure::Ignore);
        assert!(!tracker.accept_stream(5));

        // Aynı parçayı yeniden seçmek engeli kaldırır.
        tracker.begin(5, now);
        assert!(tracker.accept_stream(5));
        // Çalarken yeniden çözümleme: akış kabul edilir, hata yalnızca bildirilir.
        assert!(tracker.accept_stream(5));
        assert_eq!(tracker.fail(5), ResolveFailure::NoticeOnly);
    }

    #[test]
    fn unidentified_failures_stale_streams_stop_and_timeout() {
        let now = Instant::now();
        let mut tracker = ResolveTracker::default();
        assert_eq!(tracker.fail(0), ResolveFailure::NoticeOnly);

        tracker.begin(7, now);
        assert!(!tracker.accept_stream(6));
        assert_eq!(tracker.fail(0), ResolveFailure::LoadFailed(7));

        tracker.begin(8, now);
        assert_eq!(tracker.abandon(), Some(8));
        assert!(!tracker.accept_stream(8), "durdurulan parça çalmamalı");
        assert_eq!(tracker.expire(now + RESOLVE_TIMEOUT), None);

        tracker.begin(9, now);
        assert_eq!(
            tracker.expire(now + RESOLVE_TIMEOUT - Duration::from_millis(1)),
            None
        );
        assert_eq!(tracker.expire(now + RESOLVE_TIMEOUT), Some(9));
        assert_eq!(tracker.expire(now + RESOLVE_TIMEOUT), None);
        assert!(!tracker.accept_stream(9));
    }

    /// Betikteki gerçek özetleyiciyi JavaScriptCore'da çalıştırır.
    fn run_summarizer(response: &str) -> serde_json::Value {
        use java_script_core::ValueExt;
        let script = super::build_bootstrap_script(
            true,
            [0.0; 10],
            0.0,
            true,
            0.75,
            super::AudioQuality::Master,
            false,
        );
        let start = script.find("function describeMedia").unwrap();
        let end = script.find("// get_url tanılaması sonu").unwrap();
        let context = Context::new();
        let output = context
            .evaluate(&format!(
                "{}\nJSON.stringify(summarizeGetUrl({response}))",
                &script[start..end]
            ))
            .expect("değer");
        assert!(context.exception().is_none(), "{:?}", context.exception());
        serde_json::from_str(&output.to_str()).unwrap()
    }

    const SECRETS: [&str; 5] = ["https", "cdn.example", "gizli", "arl=", "serbest"];

    #[test]
    fn get_url_response_logs_names_and_numeric_codes_only() {
        let mut summary = run_summarizer(
            r#"{
              errors: [{ code: 1000, message: 'serbest gizli' }],
              data: [
                { media: [{ format: 'FLAC', cipher: { type: 'BF_CBC_STRIPE' },
                            sources: [{ url: 'https://cdn.example/a?token=gizli' }] },
                          { format: 'NEW_FORMAT_24', cipher: 'OTHER_CIPHER' }] },
                { errors: [{ code: '2002', message: 'arl=gizli' },
                           { code: 'https://cdn.example/gizli' }, {}] }
              ]
            }"#,
        );
        let raw = summary.to_string();
        assert!(SECRETS.iter().all(|s| !raw.contains(s)), "{raw}");

        summary["stage"] = "get_url_response".into();
        summary["track_id"] = 42.into();
        summary["status"] = 200.into();
        summary["parsed"] = true.into();
        summary["selected"] = serde_json::json!({ "format": "FLAC", "cipher": "BF_CBC_STRIPE" });
        assert_eq!(
            super::get_url_log_line(&summary).unwrap(),
            "[Nocturne] get_url yanıtı: track=42 http=200 json=ok media_count=2 \
             returned=FLAC/BF_CBC_STRIPE,NEW_FORMAT_24/OTHER_CIPHER \
             selected=FLAC/BF_CBC_STRIPE quality_fields=none fields_truncated=no \
             error_codes=1000,2002"
        );
    }

    #[test]
    fn get_url_log_redacts_hostile_values_and_ignores_extra_fields() {
        let line = super::get_url_log_line(&serde_json::json!({
            "stage": "get_url_response",
            "track_id": "https://cdn.example/gizli",
            "status": 403,
            "returned": [
                { "format": "https://cdn.example/gizli", "cipher": "arl=gizli" },
                { "format": "AbCdEfgizli", "cipher": "A".repeat(25) },
                { "cipher": null },
            ],
            "selected": null,
            "error_codes": ["serbest gizli", 7, -3],
            "license_token": "gizli",
            "url": "https://cdn.example/gizli",
            "cookie": "arl=gizli",
        }))
        .unwrap();
        assert!(SECRETS.iter().all(|s| !line.contains(s)), "{line}");
        assert!(line.contains(
            "track=0 http=403 json=ok media_count=3 \
             returned=redacted/redacted,redacted/redacted,unknown/unknown \
             selected=none quality_fields=none fields_truncated=unknown error_codes=7,-3"
        ));
    }

    #[test]
    fn get_url_log_covers_request_invalid_json_and_limits() {
        let request = serde_json::json!({
            "stage": "get_url_request", "track_id": 5,
            "formats": [{ "format": "FLAC", "cipher": "BF_CBC_STRIPE" },
                        { "format": "MP3_320", "cipher": "BF_CBC_STRIPE" }],
        });
        assert_eq!(
            super::get_url_log_line(&request).unwrap(),
            "[Nocturne] get_url isteği: track=5 \
             requested=FLAC/BF_CBC_STRIPE,MP3_320/BF_CBC_STRIPE"
        );
        let invalid = serde_json::json!({
            "stage": "get_url_response", "track_id": 5, "status": 502, "parsed": false,
        });
        assert!(
            super::get_url_log_line(&invalid)
                .unwrap()
                .ends_with("track=5 http=502 json=invalid")
        );
        let many = serde_json::json!({
            "stage": "get_url_response", "error_codes": (1..=11).collect::<Vec<_>>(),
        });
        assert!(
            super::get_url_log_line(&many)
                .unwrap()
                .ends_with("error_codes=1,2,3,4,5,6,7,8,+3")
        );
        assert_eq!(
            super::get_url_log_line(&serde_json::json!({ "stage": "session_check" })),
            None
        );
    }

    fn response_line(response: &str) -> (String, String) {
        let mut summary = run_summarizer(response);
        let raw = summary.to_string();
        summary["stage"] = "get_url_response".into();
        summary["parsed"] = true.into();
        (super::get_url_log_line(&summary).unwrap(), raw)
    }

    #[test]
    fn quality_fields_are_found_anywhere_in_the_response() {
        let (line, _) = response_line(
            r#"{
              quality: 'lossless',
              data: [{
                media_quality: { level: 3, label: 'HI_RES' },
                media: [
                  { format: 'FLAC', cipher: { type: 'BF_CBC_STRIPE' }, bit_depth: 24,
                    sampleRate: '96000', 'sampling-rate': 96.5, is_hi_res: true,
                    bitrate: null },
                  { format: 'NEW_24', cipher: { type: 'CENC', kid_format: 'X_1' },
                    sources: [{ format: 'OTHER', provider: 'ak' }] }
                ],
                available_formats: ['FLAC', 'MP3_320'],
                abc123opaque: { BITS_PER_SAMPLE: 16 },
                cipher_type: 'BF_CBC_STRIPE', information: 'serbest', platform: 'x'
              }]
            }"#,
        );
        for expected in [
            "returned=FLAC/BF_CBC_STRIPE,NEW_24/CENC ",
            "quality=lossless",
            "data[0].media_quality.level=3",
            "data[0].media_quality.label=HI_RES",
            "data[0].media[0].bit_depth=24",
            "data[0].media[0].sampleRate=96000",
            "data[0].media[0].sampling-rate=96.5",
            "data[0].media[0].is_hi_res=true",
            "data[0].media[0].bitrate=null",
            "data[0].media[1].cipher.kid_format=X_1",
            "data[0].media[1].sources[0].format=OTHER",
            "data[0].available_formats[0]=FLAC",
            "data[0].available_formats[1]=MP3_320",
            "data[0].*.BITS_PER_SAMPLE=16",
            "data[0].cipher_type=BF_CBC_STRIPE",
            "fields_truncated=no",
        ] {
            assert!(line.contains(expected), "{expected} yok: {line}");
        }
        assert!(!line.contains("abc123opaque") && !line.contains("provider"));
        assert!(!line.contains("information") && !line.contains("platform"));
        // Beklenen yerdeki biçim/şifre alanları iki kez yazılmaz.
        assert!(!line.contains("media[0].format=") && !line.contains("cipher.type="));
    }

    #[test]
    fn quality_field_search_never_leaks_urls_tokens_or_cookies() {
        let (line, raw) = response_line(
            r#"{
              license_token: 'gizli', session_quality: 'gizli',
              'https://cdn.example/gizli': { bit_depth: 24 },
              data: [{
                quality_url: 'https://cdn.example/gizli',
                quality: { url: 'https://cdn.example/gizli', token: 'gizli',
                           cookie: 'arl=gizli', note: 'serbest gizli', id: 987654321012 },
                media: [{ format: 'https://cdn.example/gizli', resolution: 'arl=gizli',
                          sources: [{ url: 'https://cdn.example/gizli' }] }]
              }]
            }"#,
        );
        assert!(SECRETS.iter().all(|s| !line.contains(s)), "{line}");
        assert!(!line.contains("987654321012"), "{line}");
        assert!(line.contains("*.bit_depth=24"));
        assert!(line.contains("data[0].quality.note=redacted"));
        assert!(line.contains("data[0].media[0].resolution=redacted"));
        // Gizli sayılan adlar betikten hiç çıkmaz.
        assert!(!raw.contains("license_token") && !raw.contains("session_quality"));
        assert!(!raw.contains("quality_url"));

        // Betik atlatılsa bile ana süreç yolu ve değeri yeniden denetler.
        let hostile = super::get_url_log_line(&serde_json::json!({
            "stage": "get_url_response",
            "quality_fields": [
                { "path": "https://cdn.example/gizli", "value": "serbest gizli" },
                { "path": "data[0].quality\narl=gizli", "value": { "url": "gizli" } },
                { "value": 123456789012_u64 },
            ],
        }))
        .unwrap();
        assert!(SECRETS.iter().all(|s| !hostile.contains(s)), "{hostile}");
        assert!(
            hostile
                .contains("quality_fields=redacted=redacted,redacted=redacted,redacted=redacted ")
        );
    }

    #[test]
    fn every_returned_item_is_logged_and_search_limits_are_flagged() {
        let (line, _) = response_line(
            r#"{ data: [{ media: Array.from({ length: 12 }, (_, i) => ({ format: 'F' + i })) }] }"#,
        );
        assert!(line.contains("media_count=12") && line.contains("F11/unknown"));
        assert!(line.contains("fields_truncated=no"));

        let (line, _) =
            response_line(r#"{ data: Array.from({ length: 70 }, () => ({ bit_depth: 16 })) }"#);
        assert!(line.contains("data[63].bit_depth=16") && !line.contains("data[64]"));
        assert!(line.contains("fields_truncated=yes"));

        let (line, _) = response_line(
            "{ a: { a: { a: { a: { a: { a: { a: { a: { a: { a: \
             { bit_depth: 24 } } } } } } } } } } }",
        );
        assert!(line.contains("quality_fields=none fields_truncated=yes"));
    }

    #[test]
    fn every_script_resolution_error_names_its_track() {
        let script = super::build_bootstrap_script(
            true,
            [0.0; 10],
            0.0,
            true,
            0.75,
            super::AudioQuality::HiFi,
            false,
        );
        let start = script.find("async function resolveAndStreamTrack").unwrap();
        let end = script.find("async function fetchAllUserPlaylists").unwrap();
        let resolver = &script[start..end];
        let errors = resolver.matches("type: 'playback_error'").count();
        assert_eq!(errors, 5);
        let tagged = resolver
            .split("type: 'playback_error',")
            .skip(1)
            .filter(|rest| rest.trim_start().starts_with("track_id: "))
            .count();
        assert_eq!(tagged, errors);

        let failure = StreamResolution::failure_from_message(&serde_json::json!({
            "type": "playback_error", "track_id": 12, "message": "yok",
        }));
        assert!(matches!(
            failure,
            StreamResolution::Failed { track_id: 12, ref message } if message == "yok"
        ));
    }

    use super::{AudioQuality, ResolvedStreamPayload, build_bootstrap_script};
    use java_script_core::{Context, ContextExt};

    #[test]
    fn fallback_stream_keeps_requested_id_and_separate_decryption_id() {
        let payload = ResolvedStreamPayload::from_message(&serde_json::json!({
            "type": "play_stream", "track_id": 111, "stream_track_id": 222,
        }));
        assert_eq!((payload.track_id, payload.stream_track_id), (111, 222));
        assert_eq!(payload.used_fallback, None);
        for flag in [true, false] {
            let flagged = ResolvedStreamPayload::from_message(&serde_json::json!({
                "track_id": 111, "used_fallback": flag,
            }));
            assert_eq!(flagged.used_fallback, Some(flag));
        }

        let without_stream_id =
            ResolvedStreamPayload::from_message(&serde_json::json!({ "track_id": 111 }));
        assert_eq!(without_stream_id.stream_track_id, 111);

        let script =
            build_bootstrap_script(true, [0.0; 10], 0.0, true, 0.75, AudioQuality::HiFi, false);
        assert!(script.contains("track_id: id,"));
        assert!(script.contains("stream_track_id: streamTrackId,"));
        assert!(script.contains("used_fallback: song !== rawSong,"));
    }

    #[test]
    fn prefetch_results_use_their_own_messages_and_never_report_errors() {
        use java_script_core::ValueExt;
        let script =
            build_bootstrap_script(true, [0.0; 10], 0.0, true, 0.75, AudioQuality::HiFi, false);
        let start = script.find("function asPrefetch").unwrap();
        let end = script.find("// ön çözümleme eşlemesi sonu").unwrap();
        let context = Context::new();
        let output = context
            .evaluate(&format!(
                "{}\nJSON.stringify(['play_stream','playback_error','quality_applied']\
                 .map(type => asPrefetch({{ type, track_id: 5, message: 'yok' }}, 7)))",
                &script[start..end]
            ))
            .expect("değer");
        assert!(context.exception().is_none(), "{:?}", context.exception());
        let mapped: Vec<serde_json::Value> = serde_json::from_str(&output.to_str()).unwrap();

        assert!(matches!(
            StreamResolution::prefetch_from_message(&mapped[0]),
            StreamResolution::Prefetched { token: 7, ref payload } if payload.track_id == 5
        ));
        assert!(matches!(
            StreamResolution::prefetch_from_message(&mapped[1]),
            StreamResolution::PrefetchFailed { token: 7, ref message } if message == "yok"
        ));
        // Çalan parçanın kalite bildirimi ön çözümlemeden etkilenmez.
        assert!(mapped[2].is_null());
        // Ön çözümleme çalan parçanın hedefini değiştirmez.
        assert!(script.contains("resolveAndStreamTrack(data.id, Number(data.token));"));
        assert!(script.contains("window.__nocturneCfg.prefetchToken !== prefetchToken"));
    }

    #[test]
    fn bootstrap_script_has_valid_javascript_syntax() {
        let script =
            build_bootstrap_script(true, [0.0; 10], 0.0, true, 0.75, AudioQuality::HiFi, false);
        let encoded_script = serde_json::to_string(&script).unwrap();
        let context = Context::new();
        context.evaluate(&format!("new Function({encoded_script})"));
        assert!(context.exception().is_none(), "{:?}", context.exception());
    }

    #[test]
    fn master_profile_uses_flac_as_its_preferred_source() {
        let script = build_bootstrap_script(
            true,
            [0.0; 10],
            0.0,
            true,
            0.75,
            AudioQuality::Master,
            false,
        );

        assert!(script.contains("quality: \"MASTER\""));
        assert!(script.contains("quality === 'MASTER'"));
        assert!(script.contains("format: 'FLAC'"));
    }
}

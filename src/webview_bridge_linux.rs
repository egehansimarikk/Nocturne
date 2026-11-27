use crate::audio_engine::{AudioEngine, OutputShareMode};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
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
            AudioQuality::Master => "FLAC • 24-bit / 192 kHz çıkış",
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
    pub cipher: String,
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
}

impl StreamResolution {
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
}

impl ResolveTracker {
    fn begin(&mut self, track_id: u64, now: std::time::Instant) {
        self.pending = Some((track_id, now));
        self.abandoned = None;
    }

    fn accept_stream(&mut self, track_id: u64) -> bool {
        match self.pending {
            Some((pending, _)) if pending == track_id => {
                self.pending = None;
                true
            }
            Some(_) => false,
            None => self.abandoned != Some(track_id),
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
            cipher: text("cipher", "BF_CBC_STRIPE"),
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

  async function resolveAndStreamTrack(trackId) {{
    const id = Number(trackId);
    if (!Number.isSafeInteger(id) || id <= 0) {{
      postHost({{ type: 'playback_error', track_id: id, message: 'Geçersiz Deezer parça kimliği.' }});
      return;
    }}

    window.__nocturneCfg.targetTrackId = id;
    postHost({{
      type: 'playback_diagnostic',
      stage: 'play_requested',
      player_available: true
    }});

    try {{
      if (!window.__nocturneCfg.apiToken || !window.__nocturneCfg.licenseToken) {{
        await refreshSessionTokens();
      }}
      if (window.__nocturneCfg.targetTrackId !== id) return;

      const songResp = await gwCall('song.getListData', {{ sng_ids: [id] }});
      if (window.__nocturneCfg.targetTrackId !== id) return;

      const rawSong = songResp?.results?.data?.[0];
      const song = rawSong?.FALLBACK?.TRACK_TOKEN ? rawSong.FALLBACK : rawSong;
      const streamTrackId = Number(song?.SNG_ID || id);
      const trackToken = String(song?.TRACK_TOKEN || '');
      if (!song || !trackToken) {{
        postHost({{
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
      postHost({{
        type: 'playback_diagnostic',
        stage: 'get_url_request',
        changed: true,
        formats: formats.map(f => f.format)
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

      if (window.__nocturneCfg.targetTrackId !== id) return;

      const mediaData = await mediaResp.json();
      const entries = Array.isArray(mediaData?.data) ? mediaData.data : [];
      const mediaList = entries.flatMap(e => Array.isArray(e?.media) ? e.media : []);
      const chosen = mediaList.find(m => Array.isArray(m?.sources) && m.sources.length > 0) || mediaList[0];
      const streamUrl = String(chosen?.sources?.[0]?.url || '');
      const actualFormat = String(chosen?.format || '');
      const cipher = String(typeof chosen?.cipher === 'object' ? (chosen?.cipher?.type || 'BF_CBC_STRIPE') : (chosen?.cipher || 'BF_CBC_STRIPE'));

      postHost({{
        type: 'playback_diagnostic',
        stage: 'get_url_response',
        status: Number(mediaResp.status) || 0,
        media_count: mediaList.length,
        format: actualFormat
      }});

      if (!mediaResp.ok || !streamUrl) {{
        const apiErr = entries[0]?.errors?.[0]?.message || 'Deezer akış URL adresi döndürmedi.';
        postHost({{
          type: 'playback_error',
          track_id: id,
          message: `Deezer akış hatası: ${{apiErr}}`
        }});
        return;
      }}

      if (!['FLAC', 'MP3_320', 'MP3_128'].includes(actualFormat)) {{
        postHost({{
          type: 'playback_error',
          track_id: id,
          message: `Desteklenmeyen Deezer akış biçimi: ${{actualFormat || 'bilinmiyor'}}`
        }});
        return;
      }}

      postHost({{
        type: 'quality_applied',
        quality: window.__nocturneCfg.quality,
        actual_format: actualFormat
      }});

      postHost({{
        type: 'play_stream',
        track_id: id,
        stream_track_id: streamTrackId,
        title,
        artist,
        artwork,
        duration_sec: durationSec,
        stream_url: streamUrl,
        format: actualFormat,
        cipher
      }});
    }} catch (err) {{
      postHost({{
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
    }} else if (data.type === 'set_quality') {{
      const changed = window.__nocturneCfg.quality !== String(data.quality || 'HIFI');
      window.__nocturneCfg.quality = String(data.quality || 'HIFI');
      window.__nocturneCfg.normalize = !!data.normalize_volume;
      postHost({{ type: 'quality_applied', quality: window.__nocturneCfg.quality }});
      if (changed && window.__nocturneCfg.targetTrackId > 0) {{
        resolveAndStreamTrack(window.__nocturneCfg.targetTrackId);
      }}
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
}

impl DeezerEngine {
    pub fn audio_engine(&self) -> Arc<AudioEngine> {
        Arc::clone(&self.native_audio)
    }

    pub fn spawn_with_eq(
        eq_enabled: bool,
        eq_bands: [f32; 10],
        eq_preamp_db: f32,
        apply_in_web: bool,
        volume: f32,
        quality: AudioQuality,
        normalize: bool,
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
        native_audio.set_on_error(move |error| {
            let _ = evt_for_audio_error.send(EngineEvent::ActionResult {
                success: false,
                message: error.message,
                kind: "playback_error".to_string(),
                track_id: error.track_id,
                playlist_id: 0,
            });
        });

        let auth_window_tx = crate::linux_auth_window::spawn(
            evt_tx.clone(),
            Arc::clone(&login_visible),
            webview_rx,
            stream_tx,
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
            );
        });

        Self {
            rx: evt_rx,
            cmd_tx,
            login_visible,
            native_audio,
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
    ) {
        let mut mpris = crate::mpris_linux::MprisHandle::start(cmd_tx_for_mpris);
        let mut session = load_persisted_session();
        let mut meta_cache = TrackMetadataCache::default();
        let mut resolving = ResolveTracker::default();

        if let Some(uid) = session.user_id {
            let _ = evt_tx.send(EngineEvent::UserId(uid));
        }
        if !session.playlists.is_empty() {
            let _ = evt_tx.send(EngineEvent::Playlists(session.playlists.clone()));
        }

        let mut last_state_emit = std::time::Instant::now();

        loop {
            while let Ok(cmd) = cmd_rx.try_recv() {
                if let Some(payload) = Self::webview_payload(&cmd) {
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
                        meta_cache.track_id = track_id;
                        meta_cache.pending_switch = true;
                        resolving.begin(track_id, std::time::Instant::now());
                        native_audio.begin_load(track_id);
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
                    BridgeCommand::SetAudioQuality { .. }
                    | BridgeCommand::AddTrackToFavorites(_)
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

            while let Ok(resolution) = stream_rx.try_recv() {
                let resolved = match resolution {
                    StreamResolution::Resolved(resolved) => resolved,
                    StreamResolution::Failed { track_id, message } => {
                        let failed_id = match resolving.fail(track_id) {
                            ResolveFailure::LoadFailed(id) => {
                                fail_pending_load(id, &native_audio, &mut meta_cache);
                                id
                            }
                            ResolveFailure::NoticeOnly => track_id,
                            ResolveFailure::Ignore => continue,
                        };
                        let _ = evt_tx.send(playback_error_event(failed_id, message));
                        continue;
                    }
                };
                // Kullanıcı bu arada başka parça istediyse ya da vazgeçildiyse geç
                // gelen yanıt yok sayılır.
                if !resolving.accept_stream(resolved.track_id) {
                    continue;
                }
                meta_cache = TrackMetadataCache {
                    track_id: resolved.track_id,
                    title: resolved.title,
                    artist: resolved.artist,
                    artwork: resolved.artwork,
                    duration_sec: resolved.duration_sec,
                    pending_switch: false,
                };

                if let Err(err) = native_audio.play_encrypted_stream(
                    resolved.track_id,
                    resolved.stream_track_id,
                    resolved.stream_url,
                    resolved.format,
                    resolved.cipher,
                    resolved.duration_sec,
                ) {
                    let _ = evt_tx.send(EngineEvent::ActionResult {
                        success: false,
                        message: err,
                        kind: "playback_error".to_string(),
                        track_id: resolved.track_id,
                        playlist_id: 0,
                    });
                }
            }

            if let Some(track_id) = resolving.expire(std::time::Instant::now()) {
                fail_pending_load(track_id, &native_audio, &mut meta_cache);
                let _ = evt_tx.send(playback_error_event(
                    track_id,
                    "Deezer akış adresi zamanında alınamadı.".to_string(),
                ));
            }

            if last_state_emit.elapsed() >= Duration::from_millis(120) {
                last_state_emit = std::time::Instant::now();
                let snap = native_audio.get_playback_snapshot();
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
        let _ = self
            .cmd_tx
            .send(BridgeCommand::SendCommand(cmd.to_string()));
    }

    pub fn play_track_id(&self, track_id: u64) {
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

        let without_stream_id =
            ResolvedStreamPayload::from_message(&serde_json::json!({ "track_id": 111 }));
        assert_eq!(without_stream_id.stream_track_id, 111);

        let script =
            build_bootstrap_script(true, [0.0; 10], 0.0, true, 0.75, AudioQuality::HiFi, false);
        assert!(script.contains("track_id: id,"));
        assert!(script.contains("stream_track_id: streamTrackId,"));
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

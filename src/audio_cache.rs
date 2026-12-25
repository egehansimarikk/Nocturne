//! Şifreli ses parçaları için diskte LRU önbellek ve çevrimdışı durumu.
//!
//! * Her girdi `(parça kimliği, ses biçimi)` ile ayrılır; FLAC ve MP3 kopyaları
//!   birbirinin üzerine yazılmaz.
//! * Dosyalar XChaCha20-Poly1305 ile 64 KiB'lık bağımsız parçalar hâlinde
//!   şifrelidir: seek yalnızca gereken parçayı okuyup çözer.
//! * Yazma `.part` dosyasına yapılır; ancak parça eksiksiz indiğinde `.enc`
//!   adıyla yerine konur ve dizine (`index.json`) eklenir.
//! * Toplam boyut sınırı aşılınca en uzun süredir çalınmayan girdiler silinir.
//!   Çalınmakta olan (tutulan) girdiler silinmez.
//!
//! Dosya düzeni:
//!
//! ```text
//! başlık (32 bayt): "NCA1" | parça boyu u32 | açık boyut u64 | rastgele nonce öneki [16]
//! parçalar:         her biri (açık veri ≤ parça boyu) + 16 baytlık doğrulama etiketi
//! nonce (24 bayt):  nonce öneki | parça dizini u64
//! AAD:              başlık | parça kimliği u64 | biçim u8
//! ```
//!
//! AAD dosyayı kendi dizin kaydına bağlar: yeri değiştirilen, kısaltılan ya da
//! bozulan bir dosya doğrulamadan geçmez.
//!
//! Deezer oturumu en son [`OFFLINE_TTL_SECS`] süresi içinde çevrimiçi
//! doğrulanmadıysa kayıtlı parçalar çalınmaz (silinmez; doğrulama gelince açılır).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chacha20poly1305::aead::rand_core::RngCore;
use chacha20poly1305::aead::{Aead, KeyInit, OsRng, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use symphonia::core::io::MediaSource;

use crate::audio_cache_key::CacheKey;
use crate::webview_bridge::AudioQuality;

pub const MIB: u64 = 1024 * 1024;
pub const DEFAULT_LIMIT_MB: u32 = 2048;
/// Ayarlarda sunulan boyut sınırları.
pub const LIMIT_CHOICES_MB: [u32; 5] = [512, 1024, 2048, 5120, 10240];

const MAGIC: &[u8; 4] = b"NCA1";
const HEADER_LEN: u64 = 32;
const CHUNK_LEN: usize = 64 * 1024;
const TAG_LEN: u64 = 16;
/// Tek parça için kabul edilen en büyük açık boyut (indiricinin sınırıyla aynı).
const MAX_PLAIN_LEN: u64 = 512 * MIB;
const INDEX_FILE: &str = "index.json";
const INDEX_VERSION: u32 = 1;
const ENTRY_EXTENSION: &str = "enc";
const PART_EXTENSION: &str = "part";
/// Bağlantı yokken erişilebilirlik bu aralıkla yeniden denenir.
const PROBE_INTERVAL: Duration = Duration::from_secs(10);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_URL: &str = "https://api.deezer.com/infos";
/// Son çevrimiçi oturum doğrulamasından sonra önbelleğin çalınabildiği süre.
const OFFLINE_TTL_SECS: u64 = 14 * 86400;
/// Damga bu yaşı geçince bağlantı varken oturum yeniden doğrulanır.
const REVERIFY_AFTER_SECS: u64 = 86400;
/// Saat düzeltmeleri için pay; damga bundan daha ilerideyse saat geri alınmıştır.
const CLOCK_SKEW_SECS: u64 = 86400;
/// Damga bundan sık diske yazılmaz.
const STAMP_GRANULARITY_SECS: u64 = 3600;
/// Süre dolduğunda gösterilen ileti (`i18n.rs` anahtarı).
pub const VERIFICATION_REQUIRED_MESSAGE: &str = "Çevrimdışı dinleme süresi doldu: aboneliğini doğrulamak için kısa süreliğine internete bağlan.";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn verification_expired(last_verified: Option<u64>, now: u64) -> bool {
    last_verified.is_none_or(|stamp| {
        stamp > now.saturating_add(CLOCK_SKEW_SECS) || now.saturating_sub(stamp) > OFFLINE_TTL_SECS
    })
}

/// Önbellekteki bir girdinin ses biçimi (Deezer biçim adlarıyla).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AudioFormat {
    #[serde(rename = "MP3_128")]
    Mp3128,
    #[serde(rename = "MP3_320")]
    Mp3320,
    #[serde(rename = "FLAC")]
    Flac,
}

impl AudioFormat {
    /// İyi kaliteden kötüye.
    const BEST_FIRST: [Self; 3] = [Self::Flac, Self::Mp3320, Self::Mp3128];

    pub fn from_deezer(name: &str) -> Option<Self> {
        match name {
            "FLAC" => Some(Self::Flac),
            "MP3_320" => Some(Self::Mp3320),
            "MP3_128" => Some(Self::Mp3128),
            _ => None,
        }
    }

    pub fn deezer_name(self) -> &'static str {
        match self {
            Self::Flac => "FLAC",
            Self::Mp3320 => "MP3_320",
            Self::Mp3128 => "MP3_128",
        }
    }

    fn code(self) -> u8 {
        match self {
            Self::Mp3128 => 1,
            Self::Mp3320 => 2,
            Self::Flac => 3,
        }
    }

    /// Bu kalite ayarının Deezer'dan ilk istediği biçim.
    fn ideal_for(quality: AudioQuality) -> Self {
        match quality {
            AudioQuality::Standard => Self::Mp3128,
            #[cfg(not(target_os = "windows"))]
            AudioQuality::High => Self::Mp3320,
            #[cfg(target_os = "windows")]
            AudioQuality::Superior => Self::Mp3320,
            AudioQuality::HiFi | AudioQuality::Master => Self::Flac,
        }
    }
}

/// Hi-Fi ve Master aynı akışı ister.
fn tier(quality: AudioQuality) -> AudioQuality {
    match quality {
        AudioQuality::Master => AudioQuality::HiFi,
        other => other,
    }
}

/// Web köprüsüne gitmeden çalabilmek için saklanan üst veri.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TrackInfo {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub artwork: String,
    #[serde(default)]
    pub duration_sec: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    track_id: u64,
    format: AudioFormat,
    file_size: u64,
    last_accessed_unix: u64,
    completed: bool,
    /// Deezer'ın bu biçimi döndürdüğü kalite ayarları. Hesabı FLAC vermeyen bir
    /// kullanıcıda Hi-Fi isteği de MP3 kopyasından karşılanır.
    #[serde(default)]
    served: Vec<AudioQuality>,
    #[serde(default)]
    info: TrackInfo,
}

impl Entry {
    fn key(&self) -> EntryKey {
        (self.track_id, self.format)
    }
}

type EntryKey = (u64, AudioFormat);

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    #[serde(default)]
    version: u32,
    /// Girdileri şifreleyen anahtarın parmak izi.
    #[serde(default)]
    key_id: Option<String>,
    #[serde(default)]
    entries: Vec<Entry>,
    /// Deezer oturumunun en son çevrimiçi doğrulandığı an.
    #[serde(default)]
    last_verified_online_unix: Option<u64>,
}

struct Inner {
    index: Index,
    /// Açık okuyucusu olan girdiler; silinmezler.
    pins: HashMap<EntryKey, usize>,
    /// [`AudioCache::clear`] sayacı: temizlemeden önce başlayan yazmalar yok sayılır.
    epoch: u64,
    enabled: bool,
    max_bytes: u64,
}

impl Inner {
    fn usage(&self) -> u64 {
        self.index.entries.iter().map(|e| e.file_size).sum()
    }

    fn position(&self, key: EntryKey) -> Option<usize> {
        self.index.entries.iter().position(|e| e.key() == key)
    }
}

pub struct AudioCache {
    dir: PathBuf,
    inner: Mutex<Inner>,
    /// Boş: henüz yükleniyor. `Some(None)`: anahtar yok, önbellek bu oturumda kapalı.
    key: OnceLock<Option<CacheKey>>,
    /// Dizin okunamadıysa hiçbir dosyaya dokunulmaz.
    broken: bool,
    revision: AtomicU64,
    part_counter: AtomicU64,
    offline_mode: AtomicBool,
    network_down: AtomicBool,
    probing: AtomicBool,
}

impl AudioCache {
    /// Dizini okur ve artıkları temizler. Anahtar ayrıca [`Self::set_key`] ile verilir.
    pub fn open(dir: PathBuf, enabled: bool, max_bytes: u64) -> Arc<Self> {
        let loaded = fs::create_dir_all(&dir)
            .and_then(|()| restrict_dir(&dir))
            .and_then(|()| load_index(&dir));
        let (mut index, broken) = match loaded {
            Ok(index) => (index, false),
            Err(error) => {
                eprintln!("[Nocturne] Ses önbelleği açılamadı: {error}");
                (Index::default(), true)
            }
        };
        if !broken {
            sweep(&dir, &mut index);
        }
        let cache = Arc::new(Self {
            dir,
            inner: Mutex::new(Inner {
                index,
                pins: HashMap::new(),
                epoch: 0,
                enabled,
                max_bytes,
            }),
            key: OnceLock::new(),
            broken,
            revision: AtomicU64::new(0),
            part_counter: AtomicU64::new(0),
            offline_mode: AtomicBool::new(false),
            network_down: AtomicBool::new(false),
            probing: AtomicBool::new(false),
        });
        if !broken {
            let mut inner = lock(&cache.inner);
            cache.evict(&mut inner);
            cache.save(&inner);
        }
        cache
    }

    /// Girdiler varsa onları şifreleyen anahtarın parmak izi.
    pub fn expected_key_id(&self) -> Option<String> {
        let inner = lock(&self.inner);
        inner
            .index
            .key_id
            .clone()
            .filter(|_| !inner.index.entries.is_empty())
    }

    /// Anahtarı bir kez ayarlar. Girdiler başka bir anahtarla şifrelenmişse artık
    /// okunamazlar ve silinirler.
    pub fn set_key(&self, key: Option<CacheKey>) {
        let mut inner = lock(&self.inner);
        if self.key.set(key).is_err() {
            return;
        }
        if let Some(Some(key)) = self.key.get()
            && !self.broken
        {
            let id = key.id();
            if inner.index.key_id.as_ref().is_some_and(|old| *old != id) {
                for entry in std::mem::take(&mut inner.index.entries) {
                    let _ = fs::remove_file(self.entry_path(entry.key()));
                }
            }
            inner.index.key_id = Some(id);
            self.save(&inner);
        }
        self.bump();
    }

    fn cipher(&self) -> Option<XChaCha20Poly1305> {
        if self.broken {
            return None;
        }
        let key = self.key.get()?.as_ref()?;
        Some(XChaCha20Poly1305::new(key.bytes().into()))
    }

    /// Anahtar arandı ve bulunamadı (ya da dizin bozuk): önbellek çalışmıyor.
    pub fn is_unavailable(&self) -> bool {
        self.broken || matches!(self.key.get(), Some(None))
    }

    /// Arayüzün yeniden çizmesi gereken her değişiklikte artar.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    fn bump(&self) {
        self.revision.fetch_add(1, Ordering::Release);
    }

    pub fn is_enabled(&self) -> bool {
        lock(&self.inner).enabled
    }

    /// Kapalıyken yeni parça kaydedilmez; kayıtlı olanlar çalınmaya devam eder.
    pub fn set_enabled(&self, enabled: bool) {
        lock(&self.inner).enabled = enabled;
        self.bump();
    }

    pub fn max_bytes(&self) -> u64 {
        lock(&self.inner).max_bytes
    }

    pub fn set_max_bytes(&self, max_bytes: u64) {
        let mut inner = lock(&self.inner);
        inner.max_bytes = max_bytes;
        if !self.broken && self.evict(&mut inner) {
            self.save(&inner);
        }
        drop(inner);
        self.bump();
    }

    pub fn usage_bytes(&self) -> u64 {
        lock(&self.inner).usage()
    }

    /// Parçanın herhangi bir biçimde kopyası var mı?
    pub fn contains(&self, track_id: u64) -> bool {
        if self.is_unavailable() {
            return false;
        }
        lock(&self.inner)
            .index
            .entries
            .iter()
            .any(|e| e.track_id == track_id)
    }

    /// Önbellekteki parçalar; en son çalınan önce.
    pub fn tracks(&self) -> Vec<(u64, TrackInfo)> {
        if self.is_unavailable() {
            return Vec::new();
        }
        let inner = lock(&self.inner);
        let mut entries: Vec<&Entry> = inner.index.entries.iter().collect();
        entries.sort_by_key(|e| std::cmp::Reverse(e.last_accessed_unix));
        let mut seen = HashSet::new();
        entries
            .into_iter()
            .filter(|e| seen.insert(e.track_id))
            .map(|e| (e.track_id, e.info.clone()))
            .collect()
    }

    /// Bu kalite ayarında ağa gitmeden çalınabilecek kopya.
    pub fn lookup(self: &Arc<Self>, track_id: u64, quality: AudioQuality) -> Option<CachedTrack> {
        let ideal = AudioFormat::ideal_for(quality);
        let format = {
            let inner = lock(&self.inner);
            let of_track = || {
                inner
                    .index
                    .entries
                    .iter()
                    .filter(|e| e.track_id == track_id)
            };
            of_track()
                .find(|e| e.format == ideal)
                .or_else(|| of_track().find(|e| e.served.contains(&tier(quality))))
                .map(|e| e.format)?
        };
        self.checkout(track_id, format)
    }

    /// Çevrimdışıyken: hangi kalitede olursa olsun en iyi kopya.
    pub fn lookup_any(self: &Arc<Self>, track_id: u64) -> Option<CachedTrack> {
        AudioFormat::BEST_FIRST
            .into_iter()
            .find_map(|format| self.checkout(track_id, format))
    }

    /// Bu istek için ağa gitmeden çalınabilecek kopya. Çevrimdışıyken her kalite olur.
    pub fn playable_copy(
        self: &Arc<Self>,
        track_id: u64,
        quality: AudioQuality,
    ) -> Option<CachedTrack> {
        self.lookup(track_id, quality).or_else(|| {
            self.is_offline()
                .then(|| self.lookup_any(track_id))
                .flatten()
        })
    }

    /// Tam olarak bu biçimdeki kopya. Deezer'ın `quality` için bu biçimi
    /// döndürdüğü de kaydedilir.
    pub fn lookup_served(
        self: &Arc<Self>,
        track_id: u64,
        format: AudioFormat,
        quality: AudioQuality,
    ) -> Option<CachedTrack> {
        let found = self.checkout(track_id, format)?;
        let mut inner = lock(&self.inner);
        if let Some(position) = inner.position((track_id, format)) {
            let served = &mut inner.index.entries[position].served;
            if !served.contains(&tier(quality)) {
                served.push(tier(quality));
                self.save(&inner);
            }
        }
        Some(found)
    }

    /// Deezer oturumu çevrimiçi doğrulandı: çevrimdışı süre yeniden başlar.
    pub fn mark_verified(&self) {
        self.mark_verified_at(now_unix());
    }

    fn mark_verified_at(&self, now: u64) {
        let mut inner = lock(&self.inner);
        let previous = inner.index.last_verified_online_unix;
        if previous.is_some_and(|old| old <= now && now - old < STAMP_GRANULARITY_SECS) {
            return;
        }
        inner.index.last_verified_online_unix = Some(now);
        self.save(&inner);
        drop(inner);
        if verification_expired(previous, now) {
            self.bump();
        }
    }

    /// Kayıtlı parçalar var ama süre dolduğu için çalınamıyor.
    pub fn verification_required(&self) -> bool {
        self.verification_required_at(now_unix())
    }

    fn verification_required_at(&self, now: u64) -> bool {
        let inner = lock(&self.inner);
        !inner.index.entries.is_empty()
            && verification_expired(inner.index.last_verified_online_unix, now)
    }

    /// Oturum yeniden doğrulanmalı mı? Çevrimdışı modda yalnızca süre dolduysa
    /// ağa çıkılır.
    pub fn should_verify_session(&self) -> bool {
        if self.is_network_down() {
            return false;
        }
        if self.verification_required() {
            return true;
        }
        let inner = lock(&self.inner);
        !self.offline_mode()
            && !inner.index.entries.is_empty()
            && inner
                .index
                .last_verified_online_unix
                .is_none_or(|stamp| now_unix().saturating_sub(stamp) > REVERIFY_AFTER_SECS)
    }

    /// Girdiyi doğrular, tutar (silinmez yapar) ve son erişimini günceller.
    fn checkout(self: &Arc<Self>, track_id: u64, format: AudioFormat) -> Option<CachedTrack> {
        let cipher = self.cipher()?;
        let key = (track_id, format);
        let (pin, info) = {
            let mut inner = lock(&self.inner);
            if verification_expired(inner.index.last_verified_online_unix, now_unix()) {
                return None;
            }
            let position = inner.position(key)?;
            *inner.pins.entry(key).or_insert(0) += 1;
            let entry = &mut inner.index.entries[position];
            entry.last_accessed_unix = now_unix();
            let info = entry.info.clone();
            self.save(&inner);
            let pin = Arc::new(Pin {
                cache: Arc::downgrade(self),
                key,
            });
            (pin, info)
        };
        // İlk parça çözülemiyorsa girdi bozuktur: silinir, parça ağdan alınır.
        if let Err(error) = CachedReader::open(&self.entry_path(key), cipher, key, pin.clone()) {
            eprintln!("[Nocturne] Bozuk önbellek girdisi siliniyor ({track_id}): {error}");
            self.remove(key);
            return None;
        }
        Some(CachedTrack {
            cache: Arc::clone(self),
            key,
            info,
            pin,
        })
    }

    fn remove(&self, key: EntryKey) {
        let mut inner = lock(&self.inner);
        let _ = fs::remove_file(self.entry_path(key));
        inner.index.entries.retain(|e| e.key() != key);
        self.save(&inner);
        drop(inner);
        self.bump();
    }

    /// Çalınmakta olanlar dışındaki her şeyi siler.
    pub fn clear(&self) {
        if self.broken {
            return;
        }
        let mut inner = lock(&self.inner);
        inner.epoch += 1;
        let entries = std::mem::take(&mut inner.index.entries);
        for entry in entries {
            if inner.pins.contains_key(&entry.key()) {
                inner.index.entries.push(entry);
            } else {
                let _ = fs::remove_file(self.entry_path(entry.key()));
            }
        }
        // Boş dizin eski anahtara bağlı kalmaz.
        if inner.index.entries.is_empty() {
            inner.index.key_id = self.key.get().and_then(Option::as_ref).map(CacheKey::id);
        }
        self.save(&inner);
        drop(inner);
        self.bump();
    }

    /// Ağdan çalınacak parça için yazma isteği. Önbellek kapalıysa ya da parça
    /// zaten kayıtlıysa `None`.
    pub fn pending(
        self: &Arc<Self>,
        track_id: u64,
        format: AudioFormat,
        quality: AudioQuality,
        info: TrackInfo,
    ) -> Option<PendingEntry> {
        self.cipher()?;
        let inner = lock(&self.inner);
        if !inner.enabled || inner.position((track_id, format)).is_some() {
            return None;
        }
        Some(PendingEntry {
            cache: Arc::clone(self),
            track_id,
            format,
            quality: tier(quality),
            info,
        })
    }

    fn entry_path(&self, (track_id, format): EntryKey) -> PathBuf {
        self.dir.join(format!(
            "{track_id}_{}.{ENTRY_EXTENSION}",
            format.deezer_name()
        ))
    }

    /// Sınır aşılıyorsa en eski erişilen, tutulmayan girdileri siler.
    fn evict(&self, inner: &mut Inner) -> bool {
        let mut total = inner.usage();
        let mut evicted = false;
        while total > inner.max_bytes {
            let oldest = inner
                .index
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| !inner.pins.contains_key(&e.key()))
                .min_by_key(|(_, e)| e.last_accessed_unix)
                .map(|(position, _)| position);
            let Some(position) = oldest else {
                break;
            };
            let entry = inner.index.entries.remove(position);
            total -= entry.file_size;
            let _ = fs::remove_file(self.entry_path(entry.key()));
            evicted = true;
        }
        evicted
    }

    fn save(&self, inner: &Inner) {
        if self.broken {
            return;
        }
        if let Err(error) = save_index(&self.dir, &inner.index) {
            eprintln!("[Nocturne] Ses önbelleği dizini yazılamadı: {error}");
        }
    }

    // --- Çevrimdışı durumu ------------------------------------------------

    /// Kullanıcı çevrimdışı modu açtıysa ya da Deezer'a ulaşılamıyorsa.
    pub fn is_offline(&self) -> bool {
        self.offline_mode.load(Ordering::SeqCst) || self.is_network_down()
    }

    pub fn is_network_down(&self) -> bool {
        self.network_down.load(Ordering::SeqCst)
    }

    pub fn offline_mode(&self) -> bool {
        self.offline_mode.load(Ordering::SeqCst)
    }

    pub fn set_offline_mode(&self, offline: bool) {
        self.offline_mode.store(offline, Ordering::SeqCst);
        self.bump();
    }

    /// Bir ağ isteği başarısız oldu (ya da açılış denetimi): Deezer'a erişim arka
    /// planda sınanır. Ulaşılamıyorsa bağlantı dönene kadar çevrimdışı sayılır.
    pub fn check_connectivity(self: &Arc<Self>) {
        self.check_connectivity_with(api_reachable, PROBE_INTERVAL);
    }

    fn check_connectivity_with(
        self: &Arc<Self>,
        reachable: impl Fn() -> bool + Send + 'static,
        interval: Duration,
    ) {
        if self.probing.swap(true, Ordering::SeqCst) {
            return;
        }
        let cache = Arc::downgrade(self);
        thread::spawn(move || {
            loop {
                let online = reachable();
                let Some(cache) = cache.upgrade() else {
                    return;
                };
                if cache.network_down.swap(!online, Ordering::SeqCst) == online {
                    cache.bump();
                }
                if online {
                    cache.probing.store(false, Ordering::SeqCst);
                    return;
                }
                drop(cache);
                thread::sleep(interval);
            }
        });
    }
}

/// Herhangi bir HTTP yanıtı ağın çalıştığını gösterir.
fn api_reachable() -> bool {
    crate::progressive_stream::build_client(PROBE_TIMEOUT, PROBE_TIMEOUT)
        .is_ok_and(|client| client.head(PROBE_URL).send().is_ok())
}

/// Dizin yalnızca kullanıcıya açık olsun. Windows'ta kullanıcı profilinin
/// devralınan erişim listesi bunu zaten sağlar.
fn restrict_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn load_index(dir: &Path) -> io::Result<Index> {
    let raw = match fs::read(dir.join(INDEX_FILE)) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Index::default()),
        Err(error) => return Err(error),
    };
    // Bozuk dizin: girdiler öksüz kalır ve süpürmede silinir.
    Ok(serde_json::from_slice::<Index>(&raw)
        .ok()
        .filter(|index| index.version == INDEX_VERSION)
        .unwrap_or_default())
}

/// Geçici dosyaya yazıp yeniden adlandırır; çökme eski ya da yeni dizini bırakır.
fn save_index(dir: &Path, index: &Index) -> io::Result<()> {
    #[derive(Serialize)]
    struct Versioned<'a> {
        version: u32,
        key_id: &'a Option<String>,
        entries: &'a [Entry],
        last_verified_online_unix: Option<u64>,
    }
    let json = serde_json::to_vec(&Versioned {
        version: INDEX_VERSION,
        key_id: &index.key_id,
        entries: &index.entries,
        last_verified_online_unix: index.last_verified_online_unix,
    })?;
    let temp = dir.join(format!("{INDEX_FILE}.tmp"));
    let mut file = File::create(&temp)?;
    file.write_all(&json)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, dir.join(INDEX_FILE))
}

/// `.part` adındaki süreç kimliği hâlâ çalışan başka bir kopyaya mı ait?
fn part_is_live(name: &str) -> bool {
    name.rsplit('.')
        .nth(1)
        .and_then(|tag| tag.split('-').next())
        .and_then(|pid| pid.parse::<u32>().ok())
        .is_some_and(|pid| pid != std::process::id() && process_is_alive(pid))
}

#[cfg(target_os = "linux")]
fn process_is_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

#[cfg(target_os = "windows")]
fn process_is_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    // SAFETY: tanıtıcı yalnızca burada kullanılır ve hemen kapatılır.
    unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .is_ok_and(|handle| CloseHandle(handle).is_ok())
    }
}

/// Yarım `.part` dosyalarını, dizinde olmayan `.enc` dosyalarını ve dosyası
/// eksik ya da boyutu tutmayan dizin kayıtlarını siler.
fn sweep(dir: &Path, index: &mut Index) {
    index.entries.retain(|entry| {
        let path = dir.join(format!(
            "{}_{}.{ENTRY_EXTENSION}",
            entry.track_id,
            entry.format.deezer_name()
        ));
        entry.completed && fs::metadata(path).is_ok_and(|meta| meta.len() == entry.file_size)
    });
    let known: HashSet<String> = index
        .entries
        .iter()
        .map(|e| {
            format!(
                "{}_{}.{ENTRY_EXTENSION}",
                e.track_id,
                e.format.deezer_name()
            )
        })
        .collect();
    let Ok(files) = fs::read_dir(dir) else {
        return;
    };
    for file in files.flatten() {
        let name = file.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let stale = match Path::new(name).extension().and_then(|e| e.to_str()) {
            Some(PART_EXTENSION) => !part_is_live(name),
            Some(ENTRY_EXTENSION) => !known.contains(name),
            _ => false,
        };
        if stale {
            let _ = fs::remove_file(file.path());
        }
    }
}

struct Pin {
    cache: Weak<AudioCache>,
    key: EntryKey,
}

impl Drop for Pin {
    fn drop(&mut self) {
        let Some(cache) = self.cache.upgrade() else {
            return;
        };
        let mut inner = lock(&cache.inner);
        if let Some(count) = inner.pins.get_mut(&self.key) {
            *count -= 1;
            if *count == 0 {
                inner.pins.remove(&self.key);
                // Tutulduğu için ertelenen silme şimdi yapılır.
                if cache.evict(&mut inner) {
                    cache.save(&inner);
                    cache.bump();
                }
            }
        }
    }
}

/// Önbellekte bulunan bir parça. Yaşadığı sürece girdi silinmez.
#[derive(Clone)]
pub struct CachedTrack {
    cache: Arc<AudioCache>,
    key: EntryKey,
    pub info: TrackInfo,
    pin: Arc<Pin>,
}

impl std::fmt::Debug for CachedTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedTrack")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl CachedTrack {
    pub fn format(&self) -> AudioFormat {
        self.key.1
    }

    pub fn open(&self) -> io::Result<CachedReader> {
        let cipher = self
            .cache
            .cipher()
            .ok_or_else(|| io::Error::other("ses önbelleği anahtarı yok"))?;
        CachedReader::open(
            &self.cache.entry_path(self.key),
            cipher,
            self.key,
            Arc::clone(&self.pin),
        )
    }
}

/// Ağdan inen bir parçanın önbelleğe yazılma isteği.
#[derive(Clone)]
pub struct PendingEntry {
    cache: Arc<AudioCache>,
    track_id: u64,
    format: AudioFormat,
    quality: AudioQuality,
    info: TrackInfo,
}

impl std::fmt::Debug for PendingEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingEntry")
            .field("track_id", &self.track_id)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl PendingEntry {
    /// Toplam boyut öğrenilince `.part` dosyasını açar. Parça sınıra sığmıyorsa
    /// ya da dosya açılamıyorsa `None`; çalma etkilenmez.
    pub fn begin(self, total: u64) -> Option<CacheWriter> {
        let cipher = self.cache.cipher()?;
        let epoch = {
            let inner = lock(&self.cache.inner);
            let stored = stored_len(total)?;
            if !inner.enabled || stored > inner.max_bytes {
                return None;
            }
            inner.epoch
        };

        let mut header = [0u8; HEADER_LEN as usize];
        header[..4].copy_from_slice(MAGIC);
        header[4..8].copy_from_slice(&(CHUNK_LEN as u32).to_le_bytes());
        header[8..16].copy_from_slice(&total.to_le_bytes());
        OsRng.fill_bytes(&mut header[16..]);

        let sequence = self.cache.part_counter.fetch_add(1, Ordering::SeqCst);
        let part = self.cache.dir.join(format!(
            "{}_{}.{}-{sequence}.{PART_EXTENSION}",
            self.track_id,
            self.format.deezer_name(),
            std::process::id()
        ));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&part).ok()?;
        if file.write_all(&header).is_err() {
            let _ = fs::remove_file(&part);
            return None;
        }
        Some(CacheWriter {
            sealer: Sealer::new(cipher, header, (self.track_id, self.format)),
            entry: self,
            file: Some(file),
            part,
            total,
            written: 0,
            buffer: Vec::with_capacity(CHUNK_LEN),
            chunk: 0,
            epoch,
        })
    }
}

/// `plain` baytlık içeriğin şifreli dosya boyutu.
fn stored_len(plain: u64) -> Option<u64> {
    (plain > 0 && plain <= MAX_PLAIN_LEN)
        .then(|| HEADER_LEN + plain + plain.div_ceil(CHUNK_LEN as u64) * TAG_LEN)
}

/// Parça şifreleme: nonce ve AAD başlıktan türetilir.
struct Sealer {
    cipher: XChaCha20Poly1305,
    nonce_prefix: [u8; 16],
    aad: Vec<u8>,
}

impl Sealer {
    fn new(cipher: XChaCha20Poly1305, header: [u8; 32], (track_id, format): EntryKey) -> Self {
        let mut nonce_prefix = [0u8; 16];
        nonce_prefix.copy_from_slice(&header[16..]);
        let mut aad = header.to_vec();
        aad.extend_from_slice(&track_id.to_le_bytes());
        aad.push(format.code());
        Self {
            cipher,
            nonce_prefix,
            aad,
        }
    }

    fn nonce(&self, chunk: u64) -> XNonce {
        let mut nonce = [0u8; 24];
        nonce[..16].copy_from_slice(&self.nonce_prefix);
        nonce[16..].copy_from_slice(&chunk.to_le_bytes());
        nonce.into()
    }

    fn seal(&self, chunk: u64, plain: &[u8]) -> io::Result<Vec<u8>> {
        self.cipher
            .encrypt(
                &self.nonce(chunk),
                Payload {
                    msg: plain,
                    aad: &self.aad,
                },
            )
            .map_err(|_| io::Error::other("önbellek parçası şifrelenemedi"))
    }

    fn unseal(&self, chunk: u64, sealed: &[u8]) -> io::Result<Vec<u8>> {
        self.cipher
            .decrypt(
                &self.nonce(chunk),
                Payload {
                    msg: sealed,
                    aad: &self.aad,
                },
            )
            .map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "önbellek parçası doğrulanamadı")
            })
    }
}

/// `.part` yazarı. [`Self::commit`] çağrılmadan bırakılırsa dosya silinir.
pub struct CacheWriter {
    sealer: Sealer,
    entry: PendingEntry,
    file: Option<File>,
    part: PathBuf,
    total: u64,
    /// Alınan açık bayt.
    written: u64,
    buffer: Vec<u8>,
    chunk: u64,
    epoch: u64,
}

impl CacheWriter {
    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn written(&self) -> u64 {
        self.written
    }

    pub fn is_complete(&self) -> bool {
        self.written == self.total
    }

    /// Dosyanın sıradaki baytları.
    pub fn append(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        if self.written + bytes.len() as u64 > self.total {
            return Err(io::Error::other("önbelleğe beklenenden fazla veri"));
        }
        self.written += bytes.len() as u64;
        while !bytes.is_empty() {
            let take = (CHUNK_LEN - self.buffer.len()).min(bytes.len());
            self.buffer.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.buffer.len() == CHUNK_LEN {
                self.flush_chunk()?;
            }
        }
        if self.is_complete() && !self.buffer.is_empty() {
            self.flush_chunk()?;
        }
        Ok(())
    }

    fn flush_chunk(&mut self) -> io::Result<()> {
        let sealed = self.sealer.seal(self.chunk, &self.buffer)?;
        if let Some(file) = self.file.as_mut() {
            file.write_all(&sealed)?;
        }
        self.chunk += 1;
        self.buffer.clear();
        Ok(())
    }

    /// Eksiksiz dosyayı yerine koyar, dizine ekler ve sınırı uygular.
    pub fn commit(mut self) -> io::Result<()> {
        if !self.is_complete() {
            return Err(io::Error::other("eksik parça önbelleğe alınmaz"));
        }
        let Some(file) = self.file.take() else {
            return Ok(());
        };
        file.sync_all()?;
        drop(file);

        let cache = Arc::clone(&self.entry.cache);
        let key = (self.entry.track_id, self.entry.format);
        let mut inner = lock(&cache.inner);
        // Bu arada temizlendiyse, kapatıldıysa ya da başka bir yazar bitirdiyse
        // vazgeçilir; çalınan dosyanın üzerine yazılmaz.
        if !inner.enabled || inner.epoch != self.epoch || inner.position(key).is_some() {
            return Ok(());
        }
        let file_size = fs::metadata(&self.part)?.len();
        fs::rename(&self.part, cache.entry_path(key))?;
        inner.index.entries.push(Entry {
            track_id: self.entry.track_id,
            format: self.entry.format,
            file_size,
            last_accessed_unix: now_unix(),
            completed: true,
            served: vec![self.entry.quality],
            info: self.entry.info.clone(),
        });
        cache.evict(&mut inner);
        cache.save(&inner);
        drop(inner);
        cache.bump();
        Ok(())
    }
}

impl Drop for CacheWriter {
    fn drop(&mut self) {
        // Yerine konduysa bu yol artık yoktur.
        let _ = fs::remove_file(&self.part);
    }
}

/// Şifreli girdiyi Symphonia'ya sunar; bellekte yalnızca bir parça tutulur.
pub struct CachedReader {
    sealer: Sealer,
    file: File,
    len: u64,
    pos: u64,
    chunk_len: u64,
    /// Çözülmüş parça ve dizini.
    loaded: Option<(u64, Vec<u8>)>,
    _pin: Arc<Pin>,
}

impl CachedReader {
    fn open(
        path: &Path,
        cipher: XChaCha20Poly1305,
        key: EntryKey,
        pin: Arc<Pin>,
    ) -> io::Result<Self> {
        let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
        let mut file = File::open(path)?;
        let mut header = [0u8; HEADER_LEN as usize];
        file.read_exact(&mut header)?;
        if &header[..4] != MAGIC {
            return Err(invalid("tanınmayan önbellek dosyası"));
        }
        let chunk_len = u64::from(u32::from_le_bytes([
            header[4], header[5], header[6], header[7],
        ]));
        let mut len = [0u8; 8];
        len.copy_from_slice(&header[8..16]);
        let len = u64::from_le_bytes(len);
        if chunk_len != CHUNK_LEN as u64 || Some(file.metadata()?.len()) != stored_len(len) {
            return Err(invalid("önbellek dosyasının boyutu tutmuyor"));
        }
        let mut reader = Self {
            sealer: Sealer::new(cipher, header, key),
            file,
            len,
            pos: 0,
            chunk_len,
            loaded: None,
            _pin: pin,
        };
        reader.load(0)?;
        Ok(reader)
    }

    fn load(&mut self, chunk: u64) -> io::Result<()> {
        if self
            .loaded
            .as_ref()
            .is_some_and(|(index, _)| *index == chunk)
        {
            return Ok(());
        }
        let plain = (self.len - chunk * self.chunk_len).min(self.chunk_len);
        let mut sealed = vec![0u8; (plain + TAG_LEN) as usize];
        self.file.seek(SeekFrom::Start(
            HEADER_LEN + chunk * (self.chunk_len + TAG_LEN),
        ))?;
        self.file.read_exact(&mut sealed)?;
        self.loaded = Some((chunk, self.sealer.unseal(chunk, &sealed)?));
        Ok(())
    }
}

impl Read for CachedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.len {
            return Ok(0);
        }
        let chunk = self.pos / self.chunk_len;
        let offset = (self.pos % self.chunk_len) as usize;
        self.load(chunk)?;
        let Some((_, data)) = &self.loaded else {
            return Ok(0);
        };
        let n = buf.len().min(data.len() - offset);
        buf[..n].copy_from_slice(&data[offset..offset + n]);
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for CachedReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let target = match from {
            SeekFrom::Start(pos) => pos as i128,
            SeekFrom::Current(delta) => self.pos as i128 + delta as i128,
            SeekFrom::End(delta) => self.len as i128 + delta as i128,
        };
        self.pos = u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "negatif konum"))?;
        Ok(self.pos)
    }
}

impl MediaSource for CachedReader {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::Instant;

    /// Sistem anahtarlığına dokunmayan, geçici dizinli önbellek.
    pub(crate) struct TempCache {
        pub cache: Arc<AudioCache>,
        pub dir: PathBuf,
    }

    impl TempCache {
        pub(crate) fn new(max_bytes: u64) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "nocturne-audio-cache-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = fs::remove_dir_all(&dir);
            let cache = AudioCache::open(dir.clone(), true, max_bytes);
            cache.set_key(Some(CacheKey::new([7; 32])));
            cache.mark_verified();
            Self { cache, dir }
        }

        /// Bağlantı denetimi testte gerçek ağa çıkmasın.
        pub(crate) fn never_probe(&self) {
            self.cache.probing.store(true, Ordering::SeqCst);
        }

        fn reopen(&mut self, key: [u8; 32]) {
            self.cache = AudioCache::open(self.dir.clone(), true, 100 * MIB);
            self.cache.set_key(Some(CacheKey::new(key)));
        }

        fn files(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(&self.dir)
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name != INDEX_FILE)
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TempCache {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn body(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    fn store(cache: &Arc<AudioCache>, track_id: u64, format: AudioFormat, data: &[u8]) {
        let pending = cache
            .pending(track_id, format, AudioQuality::HiFi, TrackInfo::default())
            .expect("yazılabilir");
        let mut writer = pending.begin(data.len() as u64).expect("sığar");
        for piece in data.chunks(10_000) {
            writer.append(piece).unwrap();
        }
        writer.commit().unwrap();
    }

    fn read_all(track: &CachedTrack) -> Vec<u8> {
        let mut out = Vec::new();
        track.open().unwrap().read_to_end(&mut out).unwrap();
        out
    }

    fn set_accessed(cache: &AudioCache, track_id: u64, when: u64) {
        let mut inner = lock(&cache.inner);
        for entry in &mut inner.index.entries {
            if entry.track_id == track_id {
                entry.last_accessed_unix = when;
            }
        }
    }

    #[test]
    fn round_trip_is_encrypted_and_randomly_seekable() {
        let temp = TempCache::new(100 * MIB);
        let data = body(3 * CHUNK_LEN + 123);
        store(&temp.cache, 1, AudioFormat::Flac, &data);

        let raw = fs::read(temp.dir.join("1_FLAC.enc")).unwrap();
        assert_eq!(raw.len() as u64, stored_len(data.len() as u64).unwrap());
        assert!(!raw.windows(64).any(|w| w == &data[..64]), "açık veri");

        let track = temp.cache.lookup(1, AudioQuality::HiFi).unwrap();
        assert!(read_all(&track) == data);
        let mut reader = track.open().unwrap();
        assert_eq!(reader.byte_len(), Some(data.len() as u64));
        for pos in [2 * CHUNK_LEN - 5, 7, 3 * CHUNK_LEN + 100, CHUNK_LEN] {
            reader.seek(SeekFrom::Start(pos as u64)).unwrap();
            let mut out = [0u8; 20];
            reader.read_exact(&mut out).unwrap();
            assert_eq!(out, data[pos..pos + 20], "{pos}");
        }
    }

    #[test]
    fn qualities_never_collide() {
        let temp = TempCache::new(100 * MIB);
        store(&temp.cache, 1, AudioFormat::Flac, b"flac verisi");
        store(&temp.cache, 1, AudioFormat::Mp3128, b"mp3 verisi");

        let hifi = temp.cache.lookup(1, AudioQuality::Master).unwrap();
        assert_eq!(read_all(&hifi), b"flac verisi");
        let low = temp.cache.lookup(1, AudioQuality::Standard).unwrap();
        assert_eq!(read_all(&low), b"mp3 verisi");
        assert!(temp.cache.lookup(1, AudioQuality::High).is_none());
        let best = temp.cache.lookup_any(1).unwrap();
        assert_eq!(best.format(), AudioFormat::Flac);
    }

    #[test]
    fn a_downgraded_stream_satisfies_the_quality_that_requested_it() {
        let temp = TempCache::new(100 * MIB);
        // Ücretsiz hesap: Hi-Fi isteğine MP3 döndü.
        store(&temp.cache, 1, AudioFormat::Mp3128, b"mp3");
        assert!(temp.cache.lookup(1, AudioQuality::HiFi).is_some());
        assert!(temp.cache.lookup(1, AudioQuality::High).is_none());
        assert!(
            temp.cache
                .lookup_served(1, AudioFormat::Mp3128, AudioQuality::High)
                .is_some()
        );
        assert!(temp.cache.lookup(1, AudioQuality::High).is_some());
    }

    #[test]
    fn unfinished_writes_never_become_entries() {
        let temp = TempCache::new(100 * MIB);
        let pending = temp
            .cache
            .pending(
                1,
                AudioFormat::Flac,
                AudioQuality::HiFi,
                TrackInfo::default(),
            )
            .unwrap();
        let mut writer = pending.begin(CHUNK_LEN as u64 * 2).unwrap();
        writer.append(&body(CHUNK_LEN + 10)).unwrap();
        assert!(!temp.cache.contains(1));
        assert_eq!(temp.files().len(), 1);
        drop(writer);
        assert!(temp.files().is_empty());
        assert!(!temp.cache.contains(1));
    }

    #[test]
    fn startup_sweeps_parts_orphans_and_dangling_records() {
        let mut temp = TempCache::new(100 * MIB);
        store(&temp.cache, 1, AudioFormat::Flac, b"kalan");
        store(&temp.cache, 2, AudioFormat::Flac, b"dosyasi silinecek");
        fs::remove_file(temp.dir.join("2_FLAC.enc")).unwrap();
        // Çökmüş bir süreçten kalanlar ve dizinde olmayan dosya.
        fs::write(temp.dir.join("3_FLAC.4294967295-0.part"), b"x").unwrap();
        fs::write(temp.dir.join("4_FLAC.enc"), b"x").unwrap();

        temp.reopen([7; 32]);
        assert_eq!(temp.files(), ["1_FLAC.enc"]);
        assert!(temp.cache.contains(1) && !temp.cache.contains(2));
    }

    #[test]
    fn a_different_key_discards_unreadable_entries() {
        let mut temp = TempCache::new(100 * MIB);
        store(&temp.cache, 1, AudioFormat::Flac, b"eski");
        temp.reopen([8; 32]);
        assert!(!temp.cache.contains(1));
        assert!(temp.files().is_empty());
    }

    #[test]
    fn without_a_key_entries_are_kept_but_unused() {
        let mut temp = TempCache::new(100 * MIB);
        store(&temp.cache, 1, AudioFormat::Flac, b"veri");
        temp.cache = AudioCache::open(temp.dir.clone(), true, 100 * MIB);
        assert!(temp.cache.expected_key_id().is_some());
        temp.cache.set_key(None);
        assert!(temp.cache.is_unavailable());
        assert!(temp.cache.lookup(1, AudioQuality::HiFi).is_none());
        assert_eq!(temp.files(), ["1_FLAC.enc"]);
    }

    #[test]
    fn tampered_entries_are_rejected_and_removed() {
        let temp = TempCache::new(100 * MIB);
        store(&temp.cache, 1, AudioFormat::Flac, &body(1000));
        // Başka parçanın adıyla yerine konan dosya AAD'den geçmez.
        store(&temp.cache, 2, AudioFormat::Flac, &body(1000));
        fs::copy(temp.dir.join("1_FLAC.enc"), temp.dir.join("2_FLAC.enc")).unwrap();
        assert!(temp.cache.lookup(2, AudioQuality::HiFi).is_none());
        assert!(!temp.cache.contains(2));

        let path = temp.dir.join("1_FLAC.enc");
        let mut raw = fs::read(&path).unwrap();
        raw[HEADER_LEN as usize + 3] ^= 1;
        fs::write(&path, raw).unwrap();
        assert!(temp.cache.lookup(1, AudioQuality::HiFi).is_none());
        assert!(temp.files().is_empty());
    }

    #[test]
    fn least_recently_used_is_evicted_but_never_an_open_track() {
        let entry = stored_len(1000).unwrap();
        let temp = TempCache::new(3 * entry);
        for id in 1..=3 {
            store(&temp.cache, id, AudioFormat::Flac, &body(1000));
        }
        let playing = temp.cache.lookup(1, AudioQuality::HiFi).unwrap();
        // 1 çalınıyor ama en eski görünüyor; 2 ondan sonra en eski.
        set_accessed(&temp.cache, 1, 1);
        set_accessed(&temp.cache, 2, 2);
        set_accessed(&temp.cache, 3, 3);
        store(&temp.cache, 4, AudioFormat::Flac, &body(1000));
        assert!(temp.cache.contains(1), "çalınan parça silinmez");
        assert!(!temp.cache.contains(2));
        assert!(temp.cache.contains(3) && temp.cache.contains(4));

        // Sınır küçülse de tutulan kalır; bırakılınca uygulanır.
        temp.cache.set_max_bytes(0);
        assert!(temp.cache.contains(1) && !temp.cache.contains(3));
        assert_eq!(read_all(&playing), body(1000));
        drop(playing);
        assert!(!temp.cache.contains(1));
        assert!(temp.files().is_empty());
    }

    #[test]
    fn clear_and_disable_behave() {
        let temp = TempCache::new(100 * MIB);
        store(&temp.cache, 1, AudioFormat::Flac, b"bir");
        store(&temp.cache, 2, AudioFormat::Flac, b"iki");
        let playing = temp.cache.lookup(1, AudioQuality::HiFi).unwrap();

        let late = temp
            .cache
            .pending(
                3,
                AudioFormat::Flac,
                AudioQuality::HiFi,
                TrackInfo::default(),
            )
            .unwrap();
        let mut late = late.begin(2).unwrap();
        temp.cache.clear();
        late.append(b"uc").unwrap();
        late.commit().unwrap();
        assert!(temp.cache.contains(1) && !temp.cache.contains(2) && !temp.cache.contains(3));
        drop(playing);

        let midway = temp
            .cache
            .pending(
                5,
                AudioFormat::Flac,
                AudioQuality::HiFi,
                TrackInfo::default(),
            )
            .unwrap();
        let mut midway = midway.begin(2).unwrap();
        temp.cache.set_enabled(false);
        midway.append(b"be").unwrap();
        midway.commit().unwrap();
        assert!(!temp.cache.contains(5));
        assert!(
            temp.cache
                .pending(
                    4,
                    AudioFormat::Flac,
                    AudioQuality::HiFi,
                    TrackInfo::default()
                )
                .is_none()
        );
        assert!(temp.cache.lookup(1, AudioQuality::HiFi).is_some());
    }

    #[test]
    fn last_access_is_recorded_on_playback() {
        let temp = TempCache::new(100 * MIB);
        store(&temp.cache, 1, AudioFormat::Flac, b"x");
        set_accessed(&temp.cache, 1, 5);
        let _track = temp.cache.lookup(1, AudioQuality::HiFi).unwrap();
        let index = load_index(&temp.dir).unwrap();
        assert!(index.entries[0].last_accessed_unix > 5);
    }

    #[test]
    fn verification_expires_after_fourteen_days_or_a_rewound_clock() {
        let now = 100 * OFFLINE_TTL_SECS;
        assert!(verification_expired(None, now));
        assert!(!verification_expired(Some(now), now));
        assert!(!verification_expired(Some(now - OFFLINE_TTL_SECS), now));
        assert!(verification_expired(Some(now - OFFLINE_TTL_SECS - 1), now));
        assert!(!verification_expired(Some(now + CLOCK_SKEW_SECS), now));
        assert!(verification_expired(Some(now + CLOCK_SKEW_SECS + 1), now));
    }

    #[test]
    fn an_expired_session_locks_entries_until_verified_again() {
        let mut temp = TempCache::new(100 * MIB);
        store(&temp.cache, 1, AudioFormat::Flac, b"veri");
        let stale = now_unix() - OFFLINE_TTL_SECS - 60;
        temp.cache.mark_verified_at(stale);
        // Damga yeniden açılışta korunur.
        temp.reopen([7; 32]);
        assert!(temp.cache.verification_required());
        assert!(temp.cache.should_verify_session());
        assert!(temp.cache.lookup(1, AudioQuality::HiFi).is_none());
        assert!(temp.cache.lookup_any(1).is_none());
        // Kilitli girdi silinmez.
        assert!(temp.cache.contains(1));
        assert_eq!(temp.files(), ["1_FLAC.enc"]);

        temp.cache.mark_verified();
        assert!(!temp.cache.verification_required());
        assert!(!temp.cache.should_verify_session());
        assert!(temp.cache.lookup(1, AudioQuality::HiFi).is_some());
    }

    #[test]
    fn connectivity_probe_marks_offline_until_the_network_returns() {
        let temp = TempCache::new(MIB);
        let up = Arc::new(AtomicBool::new(false));
        let probe_up = Arc::clone(&up);
        temp.cache.check_connectivity_with(
            move || probe_up.load(Ordering::SeqCst),
            Duration::from_millis(5),
        );
        let wait = |offline: bool| {
            let started = Instant::now();
            while temp.cache.is_offline() != offline {
                assert!(started.elapsed() < Duration::from_secs(2));
                thread::sleep(Duration::from_millis(2));
            }
        };
        wait(true);
        up.store(true, Ordering::SeqCst);
        wait(false);
        temp.cache.set_offline_mode(true);
        assert!(temp.cache.is_offline() && !temp.cache.is_network_down());
    }
}

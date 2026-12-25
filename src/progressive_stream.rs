//! Deezer akışını parça parça indirir, 2048 baytlık şeritler hâlinde çözer ve
//! Symphonia'ya engelleyen bir [`MediaSource`] olarak sunar.
//!
//! İndirici iş parçacığı çözülmüş baytları paylaşılan bir tampona yazar ve hangi
//! bayt aralıklarının hazır olduğunu tutar. Okuyucu (çözücü iş parçacığı) henüz
//! gelmemiş bir konuma ulaşırsa bekler. İndirici okuyucunun yalnızca
//! [`LOOKAHEAD_SECS`] kadar önünde kalır; parça erken geçilirse ya da duraklatılırsa
//! dosyanın tamamı indirilmez. Okuyucu indirilmemiş uzak bir konuma atlarsa (seek)
//! indirici, sunucu destekliyorsa o konumdan şerit sınırına hizalı bir `Range`
//! isteği açar; desteklemiyorsa sıralı indirme o konuma kadar ilerler.
//!
//! Önbellek yazarı verilmişse baştan itibaren kesintisiz inen kısım ona
//! aktarılır; parça tamamlanınca girdi kaydedilir. Okuyucunun atladığı
//! boşluklar, önü dolduktan sonra indirilir.
//!
//! Deezer şeması: dosya 2048 baytlık şeritlere bölünür; dizini 3'ün katı olan tam
//! şeritler sabit IV ile ayrı ayrı Blowfish-CBC şifrelidir. Bu yüzden şifre çözme
//! yalnızca şeridin mutlak dizinine bağlıdır ve her hizalı konumdan başlayabilir.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use blowfish::Blowfish;
#[cfg(target_os = "linux")]
use cbc::cipher::{BlockDecryptMut, InnerIvInit, KeyInit, block_padding::NoPadding};
use reqwest::StatusCode;
use reqwest::blocking::{Client, Response};
use reqwest::header::{ACCEPT_RANGES, CONTENT_RANGE, RANGE};
use symphonia::core::io::MediaSource;

use crate::audio_cache::{CacheWriter, PendingEntry};

/// Deezer şifreleme şeridi.
pub const STRIPE: u64 = 2048;
#[cfg(target_os = "linux")]
const IV: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];
const READ_CHUNK: usize = 64 * 1024;
/// Okuyucunun beklediği konum açık bağlantının "erişimi" içindeyse yeni istek
/// açılmaz; veri zaten yoldadır. Erişim, bağlantının bu sürede getirdiği veridir:
/// hızlı CDN'de yeni istek açmak beklemekten pahalı, yavaş bağlantıda ucuzdur.
const RESTART_HORIZON: Duration = Duration::from_millis(250);
const MIN_REACH: u64 = 64 * 1024;
const MAX_REACH: u64 = 2 * 1024 * 1024;
/// İndiricinin okuyucunun önünde tuttuğu (sıkıştırılmış) ses süresi.
pub const LOOKAHEAD_SECS: f64 = 20.0;
const MIN_LOOKAHEAD: u64 = 1024 * 1024;
const MAX_LOOKAHEAD: u64 = 32 * 1024 * 1024;
/// Süre ya da boyut bilinmiyorsa.
const DEFAULT_LOOKAHEAD: u64 = 8 * 1024 * 1024;
/// İlerleme olmadan art arda yeniden bağlanma denemesi.
const MAX_RECONNECTS: u32 = 3;
const RECONNECT_BACKOFF: Duration = Duration::from_millis(250);
/// Bekleyen taraflar iptali en geç bu aralıkla fark eder.
const WAIT_TICK: Duration = Duration::from_millis(100);

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Yanıt başlıkları ya da sıradaki veri parçası için en uzun sessizlik süresi.
const STALL_TIMEOUT: Duration = Duration::from_secs(20);
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(90);
const TCP_KEEPALIVE: Duration = Duration::from_secs(30);

/// Parça artık istenmiyorsa `true`.
pub type CancelFn = Arc<dyn Fn() -> bool + Send + Sync>;

/// reqwest 0.13'ün engelleyen istemcisinde `timeout`, başlık bekleme ve her `read`
/// çağrısına ayrı ayrı uygulanır. Gövde parça parça okunduğu sürece bu bir toplam
/// indirme sınırı değil, takılma sınırıdır.
pub fn build_client(connect: Duration, stall: Duration) -> Result<Client, String> {
    Client::builder()
        .connect_timeout(connect)
        .timeout(stall)
        .pool_idle_timeout(POOL_IDLE_TIMEOUT)
        .tcp_keepalive(TCP_KEEPALIVE)
        .build()
        .map_err(|e| format!("HTTP istemcisi başlatılamadı: {e}"))
}

/// Tüm parçaların paylaştığı istemci. Bağlantı havuzu sayesinde art arda gelen
/// parça istekleri CDN'e açık bağlantıyı yeniden kullanır, TLS el sıkışmasını
/// tekrarlamaz; engelleyen istemcinin iç çalışma zamanı da bir kez kurulur.
pub fn shared_client() -> Result<Client, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| build_client(CONNECT_TIMEOUT, STALL_TIMEOUT))
        .clone()
}

/// Deezer şerit şifresini çözer. Anahtar düzeni bir kez kurulur.
#[cfg(target_os = "linux")]
#[derive(Clone)]
pub struct StripeDecryptor {
    cipher: Blowfish,
}

#[cfg(target_os = "linux")]
impl StripeDecryptor {
    pub fn new(key: &[u8; 16]) -> Self {
        Self {
            cipher: Blowfish::new_from_slice(key).expect("Blowfish 16 baytlık anahtarı kabul eder"),
        }
    }

    /// `data` şerit sınırında başlar; `first_stripe` ilk baytın şerit dizinidir.
    /// Sondaki eksik şerit (dosya sonu) şifresizdir.
    pub fn decrypt(&self, first_stripe: u64, data: &mut [u8]) {
        for (index, chunk) in data.chunks_mut(STRIPE as usize).enumerate() {
            if (first_stripe + index as u64).is_multiple_of(3)
                && chunk.len() == STRIPE as usize
                && let Ok(decryptor) =
                    cbc::Decryptor::<Blowfish>::inner_iv_slice_init(self.cipher.clone(), &IV)
            {
                let _ = decryptor.decrypt_padded_mut::<NoPadding>(chunk);
            }
        }
    }
}

fn align_down(pos: u64) -> u64 {
    pos / STRIPE * STRIPE
}

/// Hazır bayt aralıkları: sıralı, çakışmasız ve bitişik olmayan `[başlangıç, bitiş)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Ranges(Vec<(u64, u64)>);

impl Ranges {
    fn insert(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut merged = (start, end);
        self.0.retain(|&(s, e)| {
            let touches = s <= merged.1 && merged.0 <= e;
            if touches {
                merged = (merged.0.min(s), merged.1.max(e));
            }
            !touches
        });
        let at = self.0.partition_point(|&(s, _)| s < merged.0);
        self.0.insert(at, merged);
    }

    /// `pos` hazırsa, onu içeren aralığın bitişi.
    fn end_of(&self, pos: u64) -> Option<u64> {
        self.0
            .iter()
            .find(|&&(s, e)| s <= pos && pos < e)
            .map(|&(_, e)| e)
    }

    /// `pos` ya da sonrasındaki ilk hazır olmayan konum.
    fn first_gap_from(&self, pos: u64) -> u64 {
        self.end_of(pos).unwrap_or(pos)
    }
}

/// İndirici ile okuyucunun paylaştığı durum.
#[derive(Debug, Default)]
struct State {
    /// Çözülmüş baytlar; boyut biliniyorsa baştan o uzunluktadır.
    data: Vec<u8>,
    total: Option<u64>,
    covered: Ranges,
    /// Okuyucunun konumu: geri basınç buna göre uygulanır.
    read_pos: u64,
    /// Okuyucu bu hazır olmayan konumda bekliyor.
    want: Option<u64>,
    error: Option<String>,
    /// Okuyucu bırakıldı ya da parça iptal edildi.
    closed: bool,
    /// Sunucu `Range` isteklerini yanıtlıyor.
    ranges_supported: bool,
    lookahead: u64,
    /// Önbelleğe yazılıyor: okuyucunun gerisinde kalan boşluklar da indirilir.
    fill_all: bool,
    /// Ağdan alınan toplam bayt (yeniden istekler dahil).
    fetched: u64,
}

impl State {
    fn fully_covered(&self) -> bool {
        self.total
            .is_some_and(|total| self.covered.first_gap_from(0) >= total)
    }

    fn write(&mut self, offset: u64, bytes: &[u8]) {
        let end = offset + bytes.len() as u64;
        if (self.data.len() as u64) < end {
            self.data.resize(end as usize, 0);
        }
        self.data[offset as usize..end as usize].copy_from_slice(bytes);
        self.covered.insert(offset, end);
        self.fetched += bytes.len() as u64;
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Durum değişene ya da [`WAIT_TICK`] dolana kadar bekler.
    fn wait<'a>(&self, guard: MutexGuard<'a, State>, timeout: Duration) -> MutexGuard<'a, State> {
        self.changed
            .wait_timeout(guard, timeout)
            .map(|(guard, _)| guard)
            .unwrap_or_else(|poisoned| poisoned.into_inner().0)
    }

    fn close(&self) {
        self.lock().closed = true;
        self.changed.notify_all();
    }
}

/// İndiricinin sıradaki adımı.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// Açık bağlantıdan okumaya devam et.
    Continue,
    /// Bağlantıyı kapat, bu (hizalı) konumdan yeni istek aç.
    Restart(u64),
    /// Okuyucu yeterince geride: bağlantıyı tutarak bekle.
    Wait,
    /// Okuyucunun önünde eksik yok: bağlantıyı bırakıp bekle.
    Idle,
    /// Dosyanın tamamı hazır.
    Done,
}

/// `conn`: açık bağlantının yazacağı sıradaki (hizalı) konum ve erişimi.
fn plan(state: &State, conn: Option<(u64, u64)>) -> Plan {
    if state.fully_covered() {
        return Plan::Done;
    }
    let in_file = |pos: u64| state.total.is_none_or(|total| pos < total);
    let wanted = state
        .want
        .filter(|&pos| in_file(pos) && state.covered.end_of(pos).is_none());
    if let Some(pos) = wanted {
        return match conn {
            Some((next, reach)) if next <= pos && pos < next + reach => Plan::Continue,
            // Aralık isteği yok: sıralı indirme konuma kadar ilerler.
            Some(_) if !state.ranges_supported => Plan::Continue,
            _ => Plan::Restart(align_down(pos)),
        };
    }
    let mut gap = state.covered.first_gap_from(state.read_pos);
    if !in_file(gap) {
        if !state.fill_all {
            return Plan::Idle;
        }
        gap = state.covered.first_gap_from(0);
    }
    // Geri basınç yalnızca aralık desteğiyle: bekleyen bağlantıyı sunucu kapatırsa
    // indirme kaldığı yerden sürdürülebilmeli. Destek yoksa eskisi gibi sonuna
    // kadar indirilir.
    if state.ranges_supported && gap.saturating_sub(state.read_pos) >= state.lookahead {
        return Plan::Wait;
    }
    match conn {
        Some((next, _)) if next == align_down(gap) || !state.ranges_supported => Plan::Continue,
        _ => Plan::Restart(align_down(gap)),
    }
}

/// Saniye başına bayt × [`LOOKAHEAD_SECS`].
fn lookahead_bytes(total: Option<u64>, duration_sec: f64) -> u64 {
    match total {
        Some(total) if duration_sec >= 1.0 => ((total as f64 / duration_sec * LOOKAHEAD_SECS)
            as u64)
            .clamp(MIN_LOOKAHEAD, MAX_LOOKAHEAD),
        _ => DEFAULT_LOOKAHEAD,
    }
}

/// `Content-Range: bytes 100-199/1000` → `(100, Some(1000))`.
fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes")?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let total = total.trim().parse().ok();
    Some((start, total))
}

/// Yanıtın gövdesinin dosyadaki başlangıcı, dosya boyutu ve aralık desteği.
fn response_layout(response: &Response) -> (u64, Option<u64>, bool) {
    if response.status() == StatusCode::PARTIAL_CONTENT
        && let Some((start, total)) = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range)
    {
        return (start, total, true);
    }
    let ranges = response
        .headers()
        .get(ACCEPT_RANGES)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("bytes"));
    (0, response.content_length(), ranges)
}

/// Hata metinleri imzalı akış adresini içermez.
fn request(client: &Client, url: &str, start: u64) -> Result<Response, String> {
    let response = client
        .get(url)
        .header(RANGE, format!("bytes={start}-"))
        .send()
        .map_err(|e| format!("Akış indirilemedi: {}", e.without_url()))?;
    if !response.status().is_success() {
        return Err(format!("Deezer CDN HTTP hatası: {}", response.status()));
    }
    Ok(response)
}

struct Connection {
    body: Response,
    /// Sıradaki tam şeridin dosyadaki konumu.
    offset: u64,
    /// Henüz tamamlanmamış şeridin baytları.
    pending: Vec<u8>,
    opened: Instant,
    received: u64,
}

impl Connection {
    fn new(body: Response, offset: u64) -> Self {
        Self {
            body,
            offset: align_down(offset),
            pending: Vec::new(),
            opened: Instant::now(),
            received: 0,
        }
    }

    /// Bağlantının [`RESTART_HORIZON`] içinde getirmesi beklenen bayt.
    fn reach(&self) -> u64 {
        let secs = self.opened.elapsed().as_secs_f64();
        if secs < 0.05 || self.received == 0 {
            return MIN_REACH;
        }
        let rate = self.received as f64 / secs;
        ((rate * RESTART_HORIZON.as_secs_f64()) as u64).clamp(MIN_REACH, MAX_REACH)
    }
}

struct Downloader {
    shared: Arc<Shared>,
    client: Client,
    url: String,
    /// `None`: akış zaten açık (şifresiz) gelir.
    #[cfg(target_os = "linux")]
    decryptor: Option<StripeDecryptor>,
    cancelled: CancelFn,
    failures: u32,
    cache: Option<CacheWriter>,
}

impl Downloader {
    fn run(mut self, mut conn: Option<Connection>) {
        let mut buf = vec![0u8; READ_CHUNK];
        loop {
            // İptal denetiminden önce: tamamlanan parça, hemen atlansa da kaydedilir.
            self.tee();
            if (self.cancelled)() {
                self.shared.close();
                return;
            }
            let step = {
                let state = self.shared.lock();
                if state.closed {
                    return;
                }
                plan(&state, conn.as_ref().map(|c| (c.offset, c.reach())))
            };
            match step {
                Plan::Done => return,
                Plan::Idle | Plan::Wait => {
                    if step == Plan::Idle {
                        conn = None;
                    }
                    let state = self.shared.lock();
                    drop(self.shared.wait(state, WAIT_TICK));
                    continue;
                }
                Plan::Restart(pos) => {
                    conn = None;
                    match request(&self.client, &self.url, pos) {
                        Ok(body) => conn = Some(self.adopt(body)),
                        Err(message) => {
                            if !self.retry(message) {
                                return;
                            }
                        }
                    }
                    continue;
                }
                Plan::Continue => {}
            }
            let Some(active) = conn.as_mut() else {
                continue;
            };
            match active.body.read(&mut buf) {
                Ok(0) => {
                    let finished = self.finish(active);
                    conn = None;
                    if let Err(message) = finished
                        && !self.retry(message)
                    {
                        return;
                    }
                }
                Ok(n) => self.absorb(active, &buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    conn = None;
                    if !self.retry(format!("Akış verisi okunamadı: {e}")) {
                        return;
                    }
                }
            }
        }
    }

    /// Baştan itibaren hazır olan yeni baytları önbellek yazarına aktarır ve
    /// dosya tamamlanınca kaydeder. Disk hatası çalmayı etkilemez.
    fn tee(&mut self) {
        let Some(writer) = self.cache.as_mut() else {
            return;
        };
        while !writer.is_complete() {
            let start = writer.written();
            let chunk = {
                let state = self.shared.lock();
                if state.total != Some(writer.total()) {
                    break;
                }
                let Some(end) = state.covered.end_of(start) else {
                    return;
                };
                let end = end.min(start + READ_CHUNK as u64);
                state.data[start as usize..end as usize].to_vec()
            };
            if let Err(error) = writer.append(&chunk) {
                eprintln!("[Nocturne] Parça önbelleğe yazılamadı: {error}");
                self.cache = None;
                return;
            }
        }
        if let Some(writer) = self.cache.take()
            && writer.is_complete()
            && let Err(error) = writer.commit()
        {
            eprintln!("[Nocturne] Parça önbelleğe kaydedilemedi: {error}");
        }
    }

    /// Yeni yanıtı kabul eder; boyut ilk kez öğrenildiyse tamponu büyütür.
    fn adopt(&self, body: Response) -> Connection {
        let (offset, total, ranges) = response_layout(&body);
        let mut state = self.shared.lock();
        state.ranges_supported |= ranges;
        if state.total.is_none()
            && let Some(total) = total
        {
            state.total = Some(total);
        }
        // Sunucu aralığı yok sayıp baştan gönderdiyse `offset` 0'dır.
        Connection::new(body, offset)
    }

    /// Tamamlanan şeritleri çözüp tampona yazar.
    fn absorb(&mut self, conn: &mut Connection, bytes: &[u8]) {
        conn.pending.extend_from_slice(bytes);
        conn.received += bytes.len() as u64;
        let full = conn.pending.len() / STRIPE as usize * STRIPE as usize;
        if full == 0 {
            return;
        }
        let block: Vec<u8> = conn.pending.drain(..full).collect();
        #[cfg(target_os = "linux")]
        let mut block = block;
        #[cfg(target_os = "linux")]
        if let Some(decryptor) = &self.decryptor {
            decryptor.decrypt(conn.offset / STRIPE, &mut block);
        }
        self.shared.lock().write(conn.offset, &block);
        self.shared.changed.notify_all();
        conn.offset += full as u64;
        self.failures = 0;
    }

    /// Gövde bitti: sondaki eksik şeridi yazar. Dosya bitmeden kesildiyse hata.
    fn finish(&mut self, conn: &mut Connection) -> Result<(), String> {
        let end = conn.offset + conn.pending.len() as u64;
        let mut state = self.shared.lock();
        if let Some(total) = state.total
            && end < total
        {
            return Err(format!("Akış eksik indirildi ({end} / {total} bayt)"));
        }
        let tail = std::mem::take(&mut conn.pending);
        state.write(conn.offset, &tail);
        state.total = Some(end);
        state.data.truncate(end as usize);
        drop(state);
        self.shared.changed.notify_all();
        Ok(())
    }

    /// Yeniden bağlanılacaksa `true`; aksi hâlde hatayı okuyucuya bildirir.
    fn retry(&mut self, message: String) -> bool {
        self.failures += 1;
        let state = self.shared.lock();
        if !state.ranges_supported || self.failures > MAX_RECONNECTS || state.closed {
            let mut state = state;
            state.error = Some(message);
            drop(state);
            self.shared.changed.notify_all();
            return false;
        }
        eprintln!("[Nocturne] Akış bağlantısı yeniden kuruluyor: {message}");
        // İptal beklemeyi kısaltır: kapanış bildirimi uyandırır.
        drop(self.shared.wait(state, RECONNECT_BACKOFF * self.failures));
        true
    }
}

/// İlk isteği açar (HTTP hataları hemen bildirilsin diye çağıranın iş
/// parçacığında) ve indiriciyi başlatır. İptal edilmişse `Ok(None)`.
/// `key` yalnızca Linux'ta vardır; Windows yolu şifreli akış kabul etmez.
pub fn open(
    client: Client,
    url: String,
    #[cfg(target_os = "linux")] key: Option<&[u8; 16]>,
    duration_sec: f64,
    cancelled: CancelFn,
    cache: Option<PendingEntry>,
) -> Result<Option<ProgressiveReader>, String> {
    if cancelled() {
        return Ok(None);
    }
    let body = request(&client, &url, 0)?;
    let (start, total, ranges_supported) = response_layout(&body);
    // Boyutu bilinmeyen akış önbelleğe alınmaz: eksikliği anlaşılamaz.
    let cache = total.and_then(|total| cache.and_then(|pending| pending.begin(total)));
    let state = State {
        fill_all: cache.is_some(),
        // Sayfalar ancak yazıldıkça gerçekten ayrılır.
        data: vec![0u8; total.unwrap_or(0).min(512 * 1024 * 1024) as usize],
        total,
        ranges_supported,
        lookahead: lookahead_bytes(total, duration_sec),
        ..State::default()
    };
    let shared = Arc::new(Shared {
        state: Mutex::new(state),
        changed: Condvar::new(),
    });
    let downloader = Downloader {
        shared: Arc::clone(&shared),
        client,
        url,
        #[cfg(target_os = "linux")]
        decryptor: key.map(StripeDecryptor::new),
        cancelled: Arc::clone(&cancelled),
        failures: 0,
        cache,
    };
    let conn = Connection::new(body, start);
    thread::Builder::new()
        .name("nocturne-stream-dl".into())
        .spawn(move || downloader.run(Some(conn)))
        .map_err(|e| format!("İndirme iş parçacığı başlatılamadı: {e}"))?;
    Ok(Some(ProgressiveReader {
        shared,
        pos: 0,
        byte_len: total,
        cancelled,
    }))
}

/// Symphonia'nın okuduğu uç. Hazır olmayan baytlar için bekler; bırakılınca
/// indirici durur.
pub struct ProgressiveReader {
    shared: Arc<Shared>,
    pos: u64,
    /// Açılışta bilinen boyut; Symphonia bunu bir kez sorar.
    byte_len: Option<u64>,
    /// İndirici takılı bir okumada beklese bile okuyucu iptali kendisi görür.
    cancelled: CancelFn,
}

impl ProgressiveReader {
    #[cfg(all(test, target_os = "linux"))]
    fn fetched(&self) -> u64 {
        self.shared.lock().fetched
    }

    #[cfg(all(test, target_os = "linux"))]
    fn downgrade(&self) -> std::sync::Weak<Shared> {
        Arc::downgrade(&self.shared)
    }
}

impl Read for ProgressiveReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut state = self.shared.lock();
        loop {
            if let Some(end) = state.covered.end_of(self.pos) {
                let n = (buf.len() as u64).min(end - self.pos) as usize;
                let start = self.pos as usize;
                buf[..n].copy_from_slice(&state.data[start..start + n]);
                self.pos += n as u64;
                state.read_pos = self.pos;
                state.want = None;
                drop(state);
                self.shared.changed.notify_all();
                return Ok(n);
            }
            if state.total.is_some_and(|total| self.pos >= total) {
                return Ok(0);
            }
            if let Some(message) = &state.error {
                // `UnexpectedEof` değil: Symphonia onu olağan parça sonu sayar.
                return Err(io::Error::other(message.clone()));
            }
            if state.closed || (self.cancelled)() {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "akış iptal edildi",
                ));
            }
            state.want = Some(self.pos);
            state.read_pos = self.pos;
            self.shared.changed.notify_all();
            state = self.shared.wait(state, WAIT_TICK);
        }
    }
}

impl Seek for ProgressiveReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let mut state = self.shared.lock();
        let target = match from {
            SeekFrom::Start(pos) => pos as i128,
            SeekFrom::Current(delta) => self.pos as i128 + delta as i128,
            SeekFrom::End(delta) => match state.total {
                Some(total) => total as i128 + delta as i128,
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "akış boyutu bilinmiyor",
                    ));
                }
            },
        };
        let target = u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "negatif konum"))?;
        self.pos = target;
        // İndirici yeni konumun önünü doldurmaya başlar.
        state.read_pos = target;
        state.want = None;
        drop(state);
        self.shared.changed.notify_all();
        Ok(target)
    }
}

impl MediaSource for ProgressiveReader {
    fn is_seekable(&self) -> bool {
        self.byte_len.is_some()
    }

    fn byte_len(&self) -> Option<u64> {
        self.byte_len
    }
}

impl Drop for ProgressiveReader {
    fn drop(&mut self) {
        self.shared.close();
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod test_server {
    //! Testler için aralık destekli, yavaşlatılabilir yerel HTTP sunucusu.

    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    #[derive(Clone)]
    pub struct ServerOptions {
        pub ranges: bool,
        /// Her yazımın boyu ve arasındaki bekleme.
        pub chunk: usize,
        pub gap: Duration,
        /// İlk yanıtta bu bayttan sonra `gate` açılana kadar bekler.
        pub hold_after: Option<usize>,
    }

    impl Default for ServerOptions {
        fn default() -> Self {
            Self {
                ranges: true,
                chunk: 16 * 1024,
                gap: Duration::ZERO,
                hold_after: None,
            }
        }
    }

    pub struct TestServer {
        pub url: String,
        /// İstenen aralık başlangıçları (başlıksız istek 0 sayılır).
        pub requests: Arc<Mutex<Vec<u64>>>,
        pub gate: Arc<AtomicBool>,
        /// Gönderilen toplam bayt.
        pub sent: Arc<Mutex<u64>>,
    }

    pub fn serve(body: Vec<u8>, options: ServerOptions) -> TestServer {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/track?token=gizli",
            listener.local_addr().unwrap()
        );
        let body = Arc::new(body);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(AtomicBool::new(false));
        let sent = Arc::new(Mutex::new(0u64));
        let server = TestServer {
            url,
            requests: Arc::clone(&requests),
            gate: Arc::clone(&gate),
            sent: Arc::clone(&sent),
        };
        thread::spawn(move || {
            let mut first = true;
            for socket in listener.incoming() {
                let Ok(socket) = socket else {
                    return;
                };
                let held = if first { options.hold_after } else { None };
                first = false;
                let (body, requests, gate, sent, options) = (
                    Arc::clone(&body),
                    Arc::clone(&requests),
                    Arc::clone(&gate),
                    Arc::clone(&sent),
                    options.clone(),
                );
                thread::spawn(move || {
                    handle(socket, &body, &requests, &gate, &sent, &options, held)
                });
            }
        });
        server
    }

    fn handle(
        mut socket: TcpStream,
        body: &[u8],
        requests: &Mutex<Vec<u64>>,
        gate: &AtomicBool,
        sent: &Mutex<u64>,
        options: &ServerOptions,
        hold_after: Option<usize>,
    ) {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            match socket.read(&mut byte) {
                Ok(1) => head.push(byte[0]),
                _ => return,
            }
        }
        let head = String::from_utf8_lossy(&head).to_ascii_lowercase();
        let start = head
            .lines()
            .find_map(|line| line.strip_prefix("range: bytes="))
            .and_then(|range| range.split('-').next())
            .and_then(|start| start.trim().parse::<usize>().ok())
            .unwrap_or(0);
        requests.lock().unwrap().push(start as u64);
        let start = if options.ranges {
            start.min(body.len())
        } else {
            0
        };
        let header = if options.ranges {
            format!(
                "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\n\
                 Content-Range: bytes {start}-{}/{}\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n",
                body.len().saturating_sub(1),
                body.len(),
                body.len() - start
            )
        } else {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
        };
        if socket.write_all(header.as_bytes()).is_err() {
            return;
        }
        let mut pos = start;
        while pos < body.len() {
            if hold_after.is_some_and(|limit| pos >= limit) {
                while !gate.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(5));
                }
            }
            let mut end = (pos + options.chunk).min(body.len());
            if let Some(limit) = hold_after.filter(|&limit| pos < limit) {
                end = end.min(limit);
            }
            if socket.write_all(&body[pos..end]).is_err() {
                return;
            }
            *sent.lock().unwrap() += (end - pos) as u64;
            pos = end;
            if !options.gap.is_zero() {
                thread::sleep(options.gap);
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::test_server::{ServerOptions, serve};
    use super::*;
    use crate::audio_cache::tests::TempCache;
    use crate::audio_cache::{AudioFormat, TrackInfo};
    use crate::webview_bridge::AudioQuality;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    const KEY: [u8; 16] = *b"0123456789abcdef";
    const SHORT: Duration = Duration::from_millis(600);

    /// Deezer şemasıyla şifreler (testte bağımsız gerçekleme).
    fn encrypt(mut data: Vec<u8>) -> Vec<u8> {
        use cbc::cipher::{BlockEncryptMut, KeyIvInit};
        for (index, chunk) in data.chunks_mut(STRIPE as usize).enumerate() {
            if index % 3 == 0 && chunk.len() == STRIPE as usize {
                cbc::Encryptor::<Blowfish>::new_from_slices(&KEY, &IV)
                    .unwrap()
                    .encrypt_padded_mut::<NoPadding>(chunk, STRIPE as usize)
                    .unwrap();
            }
        }
        data
    }

    fn plaintext(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    fn never() -> CancelFn {
        Arc::new(|| false)
    }

    fn client() -> Client {
        build_client(SHORT, SHORT).unwrap()
    }

    fn open_url(url: &str, duration_sec: f64, cancelled: CancelFn) -> ProgressiveReader {
        open(
            client(),
            url.to_string(),
            Some(&KEY),
            duration_sec,
            cancelled,
            None,
        )
        .unwrap()
        .unwrap()
    }

    fn read_exact_at(reader: &mut ProgressiveReader, pos: u64, len: usize) -> Vec<u8> {
        reader.seek(SeekFrom::Start(pos)).unwrap();
        let mut out = vec![0u8; len];
        reader.read_exact(&mut out).unwrap();
        out
    }

    #[test]
    fn ranges_merge_and_report_gaps() {
        let mut ranges = Ranges::default();
        ranges.insert(4096, 6144);
        ranges.insert(0, 2048);
        assert_eq!(ranges.first_gap_from(0), 2048);
        ranges.insert(2048, 4096);
        assert_eq!(ranges, Ranges(vec![(0, 6144)]));
        ranges.insert(10_000, 12_000);
        ranges.insert(5_000, 10_500);
        assert_eq!(ranges, Ranges(vec![(0, 12_000)]));
        assert_eq!(ranges.end_of(11_999), Some(12_000));
        assert_eq!(ranges.end_of(12_000), None);
        assert_eq!(ranges.first_gap_from(12_500), 12_500);
    }

    fn state(total: u64, covered: &[(u64, u64)], read_pos: u64) -> State {
        let mut ranges = Ranges::default();
        for &(s, e) in covered {
            ranges.insert(s, e);
        }
        State {
            total: Some(total),
            covered: ranges,
            read_pos,
            ranges_supported: true,
            lookahead: 1_000_000,
            ..State::default()
        }
    }

    #[test]
    fn planner_respects_lookahead_and_seeks() {
        const MB: u64 = 1024 * 1024;
        // Okuyucunun önünde yeterince veri var: bağlantı tutularak beklenir.
        let ahead = state(40 * MB, &[(0, 3 * MB)], 2 * MB - 100_000);
        assert_eq!(plan(&ahead, Some((3 * MB, MIN_REACH))), Plan::Wait);
        // Aralık desteği yoksa beklenmez: bağlantı koparsa sürdürülemez.
        let mut no_ranges = state(40 * MB, &[(0, 3 * MB)], 2 * MB - 100_000);
        no_ranges.ranges_supported = false;
        assert_eq!(plan(&no_ranges, Some((3 * MB, MIN_REACH))), Plan::Continue);
        // Okuyucu ilerledi: sıralı indirme sürer.
        let mut near = state(40 * MB, &[(0, 3 * MB)], 2 * MB + 500_000);
        assert_eq!(plan(&near, Some((3 * MB, MIN_REACH))), Plan::Continue);
        // Bağlantı yoksa (ör. düştü) eksik yerden hizalı yeni istek.
        assert_eq!(plan(&near, None), Plan::Restart(3 * MB));

        // İndirilmemiş uzak konuma seek: aralık isteği şerit sınırına hizalanır.
        near.want = Some(30 * MB + 123);
        assert_eq!(
            plan(&near, Some((3 * MB, MIN_REACH))),
            Plan::Restart(30 * MB)
        );
        // Yakınsa veri zaten yolda.
        near.want = Some(3 * MB + 1000);
        assert_eq!(plan(&near, Some((3 * MB, MIN_REACH))), Plan::Continue);
        // Aralık desteklenmiyorsa sıralı indirme ilerler.
        near.want = Some(30 * MB + 123);
        near.ranges_supported = false;
        assert_eq!(plan(&near, Some((3 * MB, MIN_REACH))), Plan::Continue);

        // Geri seek sonrası okuyucunun önündeki boşluk, uzaktaki bağlantı yerine
        // hizalı yeni bir istekle doldurulur; boşluk henüz uzaksa beklenir.
        let back = state(
            40 * MB,
            &[(0, 3 * MB), (30 * MB, 31 * MB)],
            3 * MB - 500_000,
        );
        assert_eq!(
            plan(&back, Some((31 * MB, MIN_REACH))),
            Plan::Restart(3 * MB)
        );
        let early = state(40 * MB, &[(0, 3 * MB), (30 * MB, 31 * MB)], 100);
        assert_eq!(plan(&early, Some((31 * MB, MIN_REACH))), Plan::Wait);
        // Önü sonuna kadar dolu: bağlantı bırakılır.
        let tail = state(4 * MB, &[(MB, 4 * MB)], 2 * MB);
        assert_eq!(plan(&tail, Some((4 * MB, MIN_REACH))), Plan::Idle);
        assert_eq!(plan(&state(4 * MB, &[(0, 4 * MB)], 0), None), Plan::Done);
    }

    #[test]
    fn lookahead_scales_with_bitrate() {
        // ~30 MB / 240 s FLAC: 20 s ≈ 2,5 MB.
        assert_eq!(lookahead_bytes(Some(30_000_000), 240.0), 2_500_000);
        // 320 kbps MP3 alt sınıra takılır.
        assert_eq!(lookahead_bytes(Some(9_600_000), 240.0), MIN_LOOKAHEAD);
        assert_eq!(lookahead_bytes(None, 240.0), DEFAULT_LOOKAHEAD);
        assert_eq!(lookahead_bytes(Some(30_000_000), 0.0), DEFAULT_LOOKAHEAD);
    }

    #[test]
    fn content_range_is_parsed() {
        assert_eq!(
            parse_content_range("bytes 2048-9999/10000"),
            Some((2048, Some(10_000)))
        );
        assert_eq!(parse_content_range("bytes 0-9/*"), Some((0, None)));
        assert_eq!(parse_content_range("items 0-9/10"), None);
    }

    #[test]
    fn decryption_is_independent_of_how_bytes_arrive() {
        let plain = plaintext(10 * STRIPE as usize + 777);
        // Şerit sınırına denk gelmeyen garip parça boyları.
        for chunk in [1, 777, 2048, 5000] {
            let server = serve(
                encrypt(plain.clone()),
                ServerOptions {
                    chunk,
                    ..ServerOptions::default()
                },
            );
            let mut reader = open_url(&server.url, 0.0, never());
            let mut out = Vec::new();
            reader.read_to_end(&mut out).unwrap();
            assert!(out == plain, "parça boyu {chunk}");
        }
    }

    #[test]
    fn first_bytes_are_readable_before_the_download_finishes() {
        let plain = plaintext(512 * 1024);
        let server = serve(
            encrypt(plain.clone()),
            ServerOptions {
                hold_after: Some(64 * 1024),
                ..ServerOptions::default()
            },
        );
        let mut reader = open_url(&server.url, 0.0, never());
        // Sunucu dosyanın yalnızca ilk 64 KB'ını gönderdi.
        let head = read_exact_at(&mut reader, 0, 60 * 1024);
        assert!(head == plain[..60 * 1024]);
        assert!(*server.sent.lock().unwrap() <= 64 * 1024);

        server.gate.store(true, Ordering::SeqCst);
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).unwrap();
        assert!(rest == plain[60 * 1024..]);
    }

    #[test]
    fn seek_past_the_download_uses_an_aligned_range_request() {
        let plain = plaintext(4 * 1024 * 1024);
        // Yavaş sunucu: sıralı indirme 3 MB'a saniyeler içinde ulaşamaz.
        let server = serve(
            encrypt(plain.clone()),
            ServerOptions {
                chunk: 8 * 1024,
                gap: Duration::from_millis(20),
                ..ServerOptions::default()
            },
        );
        let mut reader = open_url(&server.url, 0.0, never());
        assert!(read_exact_at(&mut reader, 0, 1000) == plain[..1000]);

        let target = 3 * 1024 * 1024 + 123;
        let started = Instant::now();
        let far = read_exact_at(&mut reader, target, 4096);
        assert!(far == plain[target as usize..target as usize + 4096]);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "aralık isteği bekleniyordu"
        );
        assert!(
            server
                .requests
                .lock()
                .unwrap()
                .contains(&align_down(target)),
            "{:?}",
            server.requests.lock().unwrap()
        );

        // İndirilmiş bölgeye geri dönüş ağ beklemeden yanıtlanır.
        assert!(read_exact_at(&mut reader, 100, 500) == plain[100..600]);
        // İki bölge arasındaki boşluk da sonradan doldurulur.
        let middle = 2 * 1024 * 1024;
        assert!(read_exact_at(&mut reader, middle, 3000) == plain[middle as usize..][..3000]);
    }

    #[test]
    fn seek_without_range_support_fast_forwards_the_stream() {
        let plain = plaintext(1024 * 1024 + 5);
        let server = serve(
            encrypt(plain.clone()),
            ServerOptions {
                ranges: false,
                ..ServerOptions::default()
            },
        );
        let mut reader = open_url(&server.url, 0.0, never());
        let target = 1024 * 1024 - 10;
        assert!(read_exact_at(&mut reader, target, 15) == plain[target as usize..]);
        assert_eq!(*server.requests.lock().unwrap(), [0]);
        assert!(read_exact_at(&mut reader, 7, 7) == plain[7..14]);
    }

    #[test]
    fn download_pauses_once_the_lookahead_is_filled() {
        // 8 MB / 160 s → 20 s ≈ 1 MB önden indirme.
        let plain = plaintext(8 * 1024 * 1024);
        let server = serve(encrypt(plain), ServerOptions::default());
        let mut reader = open_url(&server.url, 160.0, never());
        let mut head = [0u8; 16];
        reader.read_exact(&mut head).unwrap();
        thread::sleep(Duration::from_millis(400));
        let fetched = reader.fetched();
        assert!(
            (MIN_LOOKAHEAD..MIN_LOOKAHEAD + 2 * READ_CHUNK as u64).contains(&fetched),
            "{fetched}"
        );
        // Okuyucu ilerleyince indirme sürer.
        let mut skip = vec![0u8; 2 * 1024 * 1024];
        reader.read_exact(&mut skip).unwrap();
        assert!(reader.fetched() > 2 * 1024 * 1024);
    }

    #[test]
    fn cancellation_stops_reader_and_downloader_promptly() {
        let plain = plaintext(4 * 1024 * 1024);
        let server = serve(
            encrypt(plain),
            ServerOptions {
                chunk: 4096,
                gap: Duration::from_millis(5),
                ..ServerOptions::default()
            },
        );
        let flag = Arc::new(AtomicBool::new(false));
        let cancel_flag = Arc::clone(&flag);
        let mut reader = open_url(
            &server.url,
            0.0,
            Arc::new(move || cancel_flag.load(Ordering::SeqCst)),
        );
        let mut head = [0u8; 8192];
        reader.read_exact(&mut head).unwrap();

        flag.store(true, Ordering::SeqCst);
        let started = Instant::now();
        let mut far = [0u8; 16];
        reader.seek(SeekFrom::Start(3 * 1024 * 1024)).unwrap();
        let err = reader.read_exact(&mut far).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionAborted);
        assert!(started.elapsed() < Duration::from_millis(500));

        // Sunucu kısa süre içinde göndermeyi keser; bant genişliği sızmaz.
        let weak = reader.downgrade();
        drop(reader);
        thread::sleep(Duration::from_millis(300));
        let sent = *server.sent.lock().unwrap();
        thread::sleep(Duration::from_millis(300));
        assert!(*server.sent.lock().unwrap() - sent < 64 * 1024);
        assert!(sent < 4 * 1024 * 1024);
        // İndirici çıktı ve tamponu bıraktı.
        let started = Instant::now();
        while weak.upgrade().is_some() {
            assert!(started.elapsed() < Duration::from_secs(2), "tampon sızdı");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn dropping_the_reader_stops_the_download() {
        let server = serve(
            encrypt(plaintext(4 * 1024 * 1024)),
            ServerOptions {
                chunk: 4096,
                gap: Duration::from_millis(5),
                ..ServerOptions::default()
            },
        );
        let reader = open_url(&server.url, 0.0, never());
        let weak = reader.downgrade();
        drop(reader);
        let started = Instant::now();
        while weak.upgrade().is_some() {
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "indirici çıkmadı"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Ham HTTP yanıtı: `declared_len` bildirir, `chunks` × 100 bayt gönderir.
    fn serve_raw(
        status: &'static str,
        declared_len: usize,
        chunks: usize,
        gap: Duration,
        hold_open: Duration,
    ) -> String {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://{}/track?token=gizli",
            listener.local_addr().unwrap()
        );
        thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let _ = socket.read(&mut [0u8; 4096]);
            let _ = write!(
                socket,
                "HTTP/1.1 {status}\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n"
            );
            for _ in 0..chunks {
                thread::sleep(gap);
                if socket.write_all(&[7u8; 100]).is_err() {
                    return;
                }
                let _ = socket.flush();
            }
            thread::sleep(hold_open);
        });
        url
    }

    #[test]
    fn slow_but_steady_download_outlives_the_stall_timeout() {
        let url = serve_raw(
            "200 OK",
            1_000,
            10,
            Duration::from_millis(150),
            Duration::ZERO,
        );
        let started = Instant::now();
        let mut reader = open_url(&url, 0.0, never());
        let mut data = Vec::new();
        reader.read_to_end(&mut data).unwrap();
        assert_eq!(data.len(), 1_000);
        assert!(started.elapsed() > SHORT, "toplam süre sınırı olmamalı");
    }

    #[test]
    fn stalled_truncated_and_rejected_streams_fail_without_leaking_the_url() {
        let stalled = serve_raw("200 OK", 1_000, 2, Duration::ZERO, Duration::from_secs(3));
        let truncated = serve_raw("200 OK", 1_000, 3, Duration::ZERO, Duration::ZERO);
        let rejected = serve_raw("403 Forbidden", 0, 0, Duration::ZERO, Duration::ZERO);

        let started = Instant::now();
        for url in [stalled, truncated] {
            let mut reader = open_url(&url, 0.0, never());
            let err = reader.read_to_end(&mut Vec::new()).unwrap_err();
            assert_ne!(err.kind(), io::ErrorKind::UnexpectedEof);
            assert!(!err.to_string().contains("gizli"), "{err}");
        }
        let err = open(client(), rejected, Some(&KEY), 0.0, never(), None)
            .err()
            .expect("403 reddedilmeli");
        assert!(err.contains("403") && !err.contains("gizli"), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    fn open_cached(url: &str, duration_sec: f64, temp: &TempCache) -> ProgressiveReader {
        let pending = temp.cache.pending(
            1,
            AudioFormat::Flac,
            AudioQuality::HiFi,
            TrackInfo::default(),
        );
        open(
            client(),
            url.to_string(),
            Some(&KEY),
            duration_sec,
            never(),
            pending,
        )
        .unwrap()
        .unwrap()
    }

    fn wait_cached(temp: &TempCache) {
        let started = Instant::now();
        while !temp.cache.contains(1) {
            assert!(started.elapsed() < Duration::from_secs(5), "kaydedilmedi");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn cached_bytes(temp: &TempCache) -> Vec<u8> {
        let track = temp.cache.lookup(1, AudioQuality::HiFi).unwrap();
        let mut out = Vec::new();
        track.open().unwrap().read_to_end(&mut out).unwrap();
        out
    }

    #[test]
    fn a_fully_played_stream_is_cached_decrypted() {
        let plain = plaintext(700 * 1024 + 5);
        let server = serve(encrypt(plain.clone()), ServerOptions::default());
        let temp = TempCache::new(64 * 1024 * 1024);
        let mut reader = open_cached(&server.url, 0.0, &temp);
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        wait_cached(&temp);
        assert!(cached_bytes(&temp) == plain);
    }

    #[test]
    fn gaps_left_by_a_seek_are_filled_before_caching() {
        let plain = plaintext(4 * 1024 * 1024);
        let server = serve(
            encrypt(plain.clone()),
            ServerOptions {
                chunk: 8 * 1024,
                gap: Duration::from_millis(1),
                ..ServerOptions::default()
            },
        );
        let temp = TempCache::new(64 * 1024 * 1024);
        let mut reader = open_cached(&server.url, 0.0, &temp);
        let target = 3 * 1024 * 1024;
        assert!(read_exact_at(&mut reader, target, 1000) == plain[target as usize..][..1000]);
        wait_cached(&temp);
        assert!(cached_bytes(&temp) == plain);
    }

    #[test]
    fn a_skipped_or_truncated_stream_is_not_cached() {
        let temp = TempCache::new(64 * 1024 * 1024);
        let server = serve(
            encrypt(plaintext(4 * 1024 * 1024)),
            ServerOptions {
                chunk: 4096,
                gap: Duration::from_millis(5),
                ..ServerOptions::default()
            },
        );
        let reader = open_cached(&server.url, 0.0, &temp);
        let weak = reader.downgrade();
        drop(reader);
        let truncated = serve_raw("200 OK", 1_000, 3, Duration::ZERO, Duration::ZERO);
        let mut reader = open_cached(&truncated, 0.0, &temp);
        assert!(reader.read_to_end(&mut Vec::new()).is_err());
        drop(reader);
        let started = Instant::now();
        let parts = || {
            std::fs::read_dir(&temp.dir)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
                .count()
        };
        while weak.upgrade().is_some() || parts() > 0 {
            assert!(started.elapsed() < Duration::from_secs(3), ".part kaldı");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!temp.cache.contains(1));
    }

    #[test]
    fn cancelled_open_is_not_an_error() {
        let url = serve_raw("200 OK", 1_000, 10, Duration::ZERO, Duration::ZERO);
        assert!(matches!(
            open(client(), url, Some(&KEY), 0.0, Arc::new(|| true), None),
            Ok(None)
        ));
    }
}

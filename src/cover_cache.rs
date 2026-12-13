//! Kapak görselleri için iki katmanlı (bellek + disk) LRU önbellek.
//!
//! * Bellek katmanı çözülmüş, çizime hazır `RenderImage` tutar; hem girdi sayısı
//!   hem de toplam piksel boyutu sınırlıdır.
//! * Disk katmanı indirilen ham baytları saklar; toplam boyut aşılınca en eski
//!   erişilen dosyalar (mtime) silinir.
//! * [`CoverCache::lookup`] çizim iş parçacığında disk ya da ağ beklemez. Eksik
//!   kapak işçi kuyruğuna girer, aynı URL için tek bir iş açılır ve iş bitince
//!   bildirim geri çağrısı çalışır.
//!
//! Görseller `img(Arc<RenderImage>)` ile çizildiği için GPUI'nin hiç boşalmayan
//! genel varlık önbelleği devreye girmez. Bellekten atılan görsellerin GPU
//! dokusu [`CoverCache::take_retired`] üzerinden çizim iş parçacığında bırakılır.

use gpui::RenderImage;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const MEMORY_MAX_ENTRIES: usize = 280;
const MEMORY_MAX_BYTES: usize = 64 * 1024 * 1024;
const DISK_MAX_BYTES: u64 = 200 * 1024 * 1024;
const WORKER_COUNT: usize = 4;
/// Hızlı kaydırmada kuyruk bunu aşarsa en eski istekler bırakılır; satır yeniden
/// görünürse tekrar istenir.
const QUEUE_LIMIT: usize = 512;
const DOWNLOAD_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Daha büyük görseller çözüldükten sonra küçültülür (oynatılan kapak 500 px).
const DECODED_MAX_SIDE: u32 = 500;
const RETRY_BASE_DELAY: Duration = Duration::from_secs(5);
const RETRY_MAX_DELAY: Duration = Duration::from_secs(300);
const FAILURE_LIMIT: usize = 512;
const DISK_EXTENSION: &str = "img";
const TEMP_EXTENSION: &str = "tmp";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Bellek katmanı
// ---------------------------------------------------------------------------

struct LruEntry<V> {
    value: V,
    weight: usize,
    stamp: u64,
}

/// Girdi sayısı ve toplam ağırlıkla sınırlı LRU eşlemi.
struct WeightedLru<V> {
    max_entries: usize,
    max_weight: usize,
    total_weight: usize,
    clock: u64,
    entries: HashMap<String, LruEntry<V>>,
    /// Erişim damgası → anahtar; ilk öğe en uzun süredir kullanılmayandır.
    order: BTreeMap<u64, String>,
}

impl<V: Clone> WeightedLru<V> {
    fn new(max_entries: usize, max_weight: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_weight,
            total_weight: 0,
            clock: 0,
            entries: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    fn get(&mut self, key: &str) -> Option<V> {
        let entry = self.entries.get_mut(key)?;
        self.clock += 1;
        if let Some(owned_key) = self.order.remove(&entry.stamp) {
            self.order.insert(self.clock, owned_key);
        }
        entry.stamp = self.clock;
        Some(entry.value.clone())
    }

    /// Değeri ekler ve yer açmak için çıkarılanları döndürür. Yeni eklenen girdi
    /// tek başına sınırı aşsa da tutulur; aksi halde sürekli yeniden yüklenirdi.
    fn insert(&mut self, key: String, value: V, weight: usize) -> Vec<V> {
        let mut evicted = Vec::new();
        if let Some(previous) = self.entries.remove(&key) {
            self.order.remove(&previous.stamp);
            self.total_weight -= previous.weight;
            evicted.push(previous.value);
        }

        self.clock += 1;
        self.total_weight += weight;
        self.order.insert(self.clock, key.clone());
        self.entries.insert(
            key,
            LruEntry {
                value,
                weight,
                stamp: self.clock,
            },
        );

        while self.entries.len() > 1
            && (self.entries.len() > self.max_entries || self.total_weight > self.max_weight)
        {
            let Some((_, oldest)) = self.order.pop_first() else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.total_weight -= entry.weight;
                evicted.push(entry.value);
            }
        }
        evicted
    }
}

// ---------------------------------------------------------------------------
// Disk katmanı
// ---------------------------------------------------------------------------

/// FNV-1a (128 bit). `DefaultHasher` Rust sürümleri arasında değişebildiği için
/// diskte kalıcı dosya adı üretmekte kullanılmaz.
fn stable_hash(url: &str) -> u128 {
    const OFFSET: u128 = 0x6c62272e07bb014262b821756295c58d;
    const PRIME: u128 = 0x0000000001000000000000000000013b;
    url.bytes().fold(OFFSET, |hash, byte| {
        (hash ^ u128::from(byte)).wrapping_mul(PRIME)
    })
}

struct DiskCache {
    dir: PathBuf,
    max_bytes: u64,
    /// Toplam boyut; ilk yazmada dizin taranarak hesaplanır. Kilit aynı zamanda
    /// yazma ve silme işlemlerini sıraya sokar.
    total_bytes: Mutex<Option<u64>>,
}

impl DiskCache {
    fn new(dir: PathBuf, max_bytes: u64) -> Self {
        Self {
            dir,
            max_bytes,
            total_bytes: Mutex::new(None),
        }
    }

    /// Boyut son eki URL'nin parçası olduğundan her boyut ayrı dosyadır.
    fn path_for(&self, url: &str) -> PathBuf {
        self.dir
            .join(format!("{:032x}.{DISK_EXTENSION}", stable_hash(url)))
    }

    fn get(&self, url: &str) -> Option<Vec<u8>> {
        let path = self.path_for(url);
        let bytes = fs::read(&path).ok()?;
        // Erişim zamanı mtime'a işlenir; birçok sistemde atime güncellenmez.
        if let Ok(file) = File::options().write(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
        Some(bytes)
    }

    fn put(&self, url: &str, bytes: &[u8]) -> io::Result<()> {
        let size = bytes.len() as u64;
        if size > self.max_bytes {
            return Ok(());
        }

        let mut total = lock(&self.total_bytes);
        fs::create_dir_all(&self.dir)?;
        let before = match *total {
            Some(value) => value,
            None => self.scan().iter().map(|file| file.size).sum(),
        };

        let target = self.path_for(url);
        let replaced = fs::metadata(&target).map(|meta| meta.len()).unwrap_or(0);
        let temp = target.with_extension(TEMP_EXTENSION);
        if let Err(error) = fs::write(&temp, bytes).and_then(|()| fs::rename(&temp, &target)) {
            let _ = fs::remove_file(&temp);
            *total = None;
            return Err(error);
        }

        let mut current = before.saturating_sub(replaced) + size;
        if current > self.max_bytes {
            current = self.evict(&target);
        }
        *total = Some(current);
        Ok(())
    }

    fn remove(&self, url: &str) {
        let mut total = lock(&self.total_bytes);
        let _ = fs::remove_file(self.path_for(url));
        *total = None;
    }

    /// Önbellek dosyalarını listeler, yarım kalmış geçici dosyaları siler.
    /// Yalnızca `total_bytes` kilidi tutulurken çağrılır.
    fn scan(&self) -> Vec<DiskFile> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                match path.extension().and_then(|ext| ext.to_str()) {
                    Some(DISK_EXTENSION) => {
                        let meta = entry.metadata().ok()?;
                        Some(DiskFile {
                            modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                            size: meta.len(),
                            path,
                        })
                    }
                    Some(TEMP_EXTENSION) => {
                        let _ = fs::remove_file(path);
                        None
                    }
                    _ => None,
                }
            })
            .collect()
    }

    /// Her yazmada yeniden taramamak için sınırın %90'ına kadar iner.
    fn evict(&self, keep: &Path) -> u64 {
        let mut files = self.scan();
        files.sort_by_key(|file| file.modified);
        let mut total: u64 = files.iter().map(|file| file.size).sum();
        let target = self.max_bytes - self.max_bytes / 10;
        for file in files {
            if total <= target {
                break;
            }
            if file.path != keep && fs::remove_file(&file.path).is_ok() {
                total -= file.size;
            }
        }
        total
    }
}

struct DiskFile {
    modified: SystemTime,
    size: u64,
    path: PathBuf,
}

/// Eski `ArtworkCache` dizinindeki kapakları siler. Dosya adlarından URL geri
/// elde edilemediği için taşınamazlar. Tanımadığı dosyalara dokunmaz.
pub fn remove_legacy_cache(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("art_") && name.ends_with(".jpg") {
            let _ = fs::remove_file(entry.path());
        }
    }
    // Dizin boş değilse başarısız olur ve olduğu gibi kalır.
    let _ = fs::remove_dir(dir);
}

// ---------------------------------------------------------------------------
// Çözme
// ---------------------------------------------------------------------------

/// Çizime hazır kapak.
#[derive(Clone)]
pub struct CoverImage {
    pub image: Arc<RenderImage>,
    /// Kapağın baskın rengi (`0xRRGGBB`).
    pub ambient: Option<u32>,
}

fn dominant_color(image: &image::DynamicImage) -> Option<u32> {
    let sample = image.thumbnail(32, 32).to_rgb8();
    let mut r_sum = 0u64;
    let mut g_sum = 0u64;
    let mut b_sum = 0u64;
    let mut weight_sum = 0u64;

    for p in sample.pixels() {
        let [r, g, b] = p.0;
        let max_c = r.max(g).max(b) as u64;
        let min_c = r.min(g).min(b) as u64;
        let sat = max_c.saturating_sub(min_c);
        let w = 1 + (sat * sat) / 64;
        r_sum += r as u64 * w;
        g_sum += g as u64 * w;
        b_sum += b as u64 * w;
        weight_sum += w;
    }

    if weight_sum == 0 {
        return None;
    }
    let r = ((r_sum / weight_sum) as u32).min(255);
    let g = ((g_sum / weight_sum) as u32).min(255);
    let b = ((b_sum / weight_sum) as u32).min(255);
    Some((r << 16) | (g << 8) | b)
}

/// Görseli ve bellekte kapladığı bayt sayısını döndürür.
fn decode_cover(bytes: &[u8]) -> Option<(CoverImage, usize)> {
    let mut decoded = image::load_from_memory(bytes).ok()?;
    if decoded.width().max(decoded.height()) > DECODED_MAX_SIDE {
        decoded = decoded.thumbnail(DECODED_MAX_SIDE, DECODED_MAX_SIDE);
    }
    let ambient = dominant_color(&decoded);
    let mut pixels = decoded.into_rgba8();
    // GPUI BGRA bekler.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let weight = pixels.as_raw().len();
    let image = Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]));
    Some((CoverImage { image, ambient }, weight))
}

// ---------------------------------------------------------------------------
// İşçi havuzu ve genel API
// ---------------------------------------------------------------------------

type Fetcher = Box<dyn Fn(&str) -> Option<Vec<u8>> + Send + Sync>;
type Notifier = Box<dyn Fn(&str) + Send + Sync>;

struct Limits {
    memory_entries: usize,
    memory_bytes: usize,
    disk_bytes: u64,
    workers: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory_entries: MEMORY_MAX_ENTRIES,
            memory_bytes: MEMORY_MAX_BYTES,
            disk_bytes: DISK_MAX_BYTES,
            workers: WORKER_COUNT,
        }
    }
}

struct Failure {
    attempts: u32,
    retry_at: Instant,
}

struct State {
    memory: WeightedLru<CoverImage>,
    /// Son istenen en önde: ekrandaki satırlar kaydırılıp geçilenlerden önce iner.
    queue: VecDeque<String>,
    /// Kuyrukta bekleyen ve işlenen URL'ler; tekrar isteklerini birleştirir.
    pending: HashSet<String>,
    failures: HashMap<String, Failure>,
    /// Bellekten atılmış, GPU dokusu henüz bırakılmamış görseller.
    retired: Vec<Arc<RenderImage>>,
    shutdown: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    disk: DiskCache,
    fetch: Fetcher,
    notify: Notifier,
}

impl Shared {
    /// Disk → ağ sırasıyla yükler. Ağdan gelen veri ancak çözülebiliyorsa yazılır.
    fn load(&self, url: &str) -> Option<(CoverImage, usize)> {
        if let Some(bytes) = self.disk.get(url) {
            if let Some(cover) = decode_cover(&bytes) {
                return Some(cover);
            }
            self.disk.remove(url);
        }
        let bytes = (self.fetch)(url)?;
        let cover = decode_cover(&bytes)?;
        // Disk yazılamasa da kapak bu oturumda gösterilir.
        let _ = self.disk.put(url, &bytes);
        Some(cover)
    }

    fn run_worker(&self) {
        loop {
            let url = {
                let mut state = lock(&self.state);
                loop {
                    if state.shutdown {
                        return;
                    }
                    if let Some(url) = state.queue.pop_front() {
                        break url;
                    }
                    state = self
                        .wake
                        .wait(state)
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                }
            };

            // Bozuk bir görsel çözücüyü çökertirse URL "bekliyor"da takılmasın.
            let result = catch_unwind(AssertUnwindSafe(|| self.load(&url))).unwrap_or(None);

            {
                let mut state = lock(&self.state);
                state.pending.remove(&url);
                match result {
                    Some((cover, weight)) => {
                        state.failures.remove(&url);
                        let evicted = state.memory.insert(url.clone(), cover, weight);
                        state
                            .retired
                            .extend(evicted.into_iter().map(|cover| cover.image));
                    }
                    None => {
                        if state.failures.len() >= FAILURE_LIMIT {
                            state.failures.clear();
                        }
                        let failure = state.failures.entry(url.clone()).or_insert(Failure {
                            attempts: 0,
                            retry_at: Instant::now(),
                        });
                        let delay = RETRY_BASE_DELAY
                            .saturating_mul(1 << failure.attempts.min(16))
                            .min(RETRY_MAX_DELAY);
                        failure.attempts = failure.attempts.saturating_add(1);
                        failure.retry_at = Instant::now() + delay;
                    }
                }
            }
            (self.notify)(&url);
        }
    }
}

pub struct CoverCache {
    shared: Arc<Shared>,
}

impl CoverCache {
    /// `notify`, bir istek (başarılı ya da başarısız) sonuçlanınca işçi iş
    /// parçacığından çağrılır.
    pub fn new(dir: PathBuf, notify: impl Fn(&str) + Send + Sync + 'static) -> Self {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::blocking::Client::new());
        Self::with_fetcher(
            dir,
            Limits::default(),
            Box::new(move |url| download(&client, url)),
            Box::new(notify),
        )
    }

    fn with_fetcher(dir: PathBuf, limits: Limits, fetch: Fetcher, notify: Notifier) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                memory: WeightedLru::new(limits.memory_entries, limits.memory_bytes),
                queue: VecDeque::new(),
                pending: HashSet::new(),
                failures: HashMap::new(),
                retired: Vec::new(),
                shutdown: false,
            }),
            wake: Condvar::new(),
            disk: DiskCache::new(dir, limits.disk_bytes),
            fetch,
            notify,
        });
        for _ in 0..limits.workers {
            let worker = Arc::clone(&shared);
            thread::spawn(move || worker.run_worker());
        }
        Self { shared }
    }

    /// Bellekteki kapağı döndürür. Yoksa arka planda yüklenmesini ister ve hemen
    /// `None` döner; çağıran yer tutucuyu çizer. Disk ya da ağ beklemez.
    pub fn lookup(&self, url: &str) -> Option<CoverImage> {
        let url = url.trim();
        if url.is_empty() {
            return None;
        }
        let mut state = lock(&self.shared.state);
        if let Some(cover) = state.memory.get(url) {
            return Some(cover);
        }
        if state.pending.contains(url)
            || state
                .failures
                .get(url)
                .is_some_and(|failure| Instant::now() < failure.retry_at)
        {
            return None;
        }
        state.pending.insert(url.to_string());
        state.queue.push_front(url.to_string());
        if state.queue.len() > QUEUE_LIMIT
            && let Some(dropped) = state.queue.pop_back()
        {
            state.pending.remove(&dropped);
        }
        drop(state);
        self.shared.wake.notify_one();
        None
    }

    /// Bellekten atılan görseller. Çizim iş parçacığı, yeni kareyi kurmadan önce
    /// bunları `Window::drop_image` ile bırakmalıdır.
    pub fn take_retired(&self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut lock(&self.shared.state).retired)
    }
}

impl Drop for CoverCache {
    fn drop(&mut self) {
        // İndirmedeki işçiler beklenmez; ellerindeki iş bitince çıkarlar.
        lock(&self.shared.state).shutdown = true;
        self.shared.wake.notify_all();
    }
}

fn download(client: &reqwest::blocking::Client, url: &str) -> Option<Vec<u8>> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return None;
    }
    let response = client.get(url).send().ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut bytes = Vec::new();
    response
        .take(DOWNLOAD_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= DOWNLOAD_MAX_BYTES).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Receiver};

    const WAIT: Duration = Duration::from_secs(5);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "nocturne-cover-test-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = fs::remove_dir_all(&path);
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn png(side: u32, rgb: [u8; 3]) -> Vec<u8> {
        let mut bytes = io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(side, side, image::Rgb(rgb))
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    fn cache_with(dir: &Path, limits: Limits, fetch: Fetcher) -> (CoverCache, Receiver<String>) {
        let (tx, rx) = mpsc::channel();
        let cache = CoverCache::with_fetcher(
            dir.to_path_buf(),
            limits,
            fetch,
            Box::new(move |url| {
                let _ = tx.send(url.to_string());
            }),
        );
        (cache, rx)
    }

    fn counting_fetcher(calls: &Arc<AtomicUsize>, bytes: Option<Vec<u8>>) -> Fetcher {
        let calls = Arc::clone(calls);
        Box::new(move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            bytes.clone()
        })
    }

    fn load(cache: &CoverCache, done: &Receiver<String>, url: &str) -> CoverImage {
        if let Some(cover) = cache.lookup(url) {
            return cover;
        }
        assert_eq!(done.recv_timeout(WAIT).unwrap(), url);
        cache.lookup(url).expect("cover should be in memory")
    }

    fn set_age(path: &Path, seconds: u64) {
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(seconds))
            .unwrap();
    }

    #[test]
    fn memory_lru_evicts_the_least_recently_used_entry() {
        let mut lru = WeightedLru::new(2, 1000);
        assert!(lru.insert("a".into(), 'a', 1).is_empty());
        assert!(lru.insert("b".into(), 'b', 1).is_empty());
        assert_eq!(lru.get("a"), Some('a'));

        assert_eq!(lru.insert("c".into(), 'c', 1), vec!['b']);
        assert_eq!(lru.get("b"), None);
        assert_eq!(lru.get("a"), Some('a'));
        assert_eq!(lru.get("c"), Some('c'));
    }

    #[test]
    fn memory_lru_respects_the_weight_cap() {
        let mut lru = WeightedLru::new(100, 10);
        lru.insert("a".into(), 'a', 4);
        lru.insert("b".into(), 'b', 4);
        assert_eq!(lru.insert("c".into(), 'c', 8), vec!['a', 'b']);
        assert_eq!(lru.total_weight, 8);

        // Aynı anahtar yeniden yazılınca ağırlık iki kez sayılmaz.
        assert_eq!(lru.insert("c".into(), 'C', 3), vec!['c']);
        assert_eq!(lru.total_weight, 3);

        // Sınırdan büyük tek girdi tutulur, diğerleri çıkar.
        assert_eq!(lru.insert("huge".into(), 'h', 50), vec!['C']);
        assert_eq!(lru.get("huge"), Some('h'));
        assert_eq!(lru.order.len(), lru.entries.len());
    }

    #[test]
    fn cache_retires_evicted_images_for_texture_release() {
        let dir = TempDir::new("retire");
        let calls = Arc::new(AtomicUsize::new(0));
        let limits = Limits {
            memory_entries: 2,
            workers: 1,
            ..Limits::default()
        };
        let (cache, done) = cache_with(
            &dir.0,
            limits,
            counting_fetcher(&calls, Some(png(4, [200, 10, 10]))),
        );

        let first = load(&cache, &done, "https://example.test/1");
        load(&cache, &done, "https://example.test/2");
        assert!(cache.take_retired().is_empty());
        load(&cache, &done, "https://example.test/3");

        let retired = cache.take_retired();
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].id, first.image.id);
        assert!(cache.take_retired().is_empty());

        // Bellekten düşen kapak ağa gitmeden diskten geri gelir.
        load(&cache, &done, "https://example.test/1");
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn disk_cache_round_trip_survives_a_restart() {
        let dir = TempDir::new("persist");
        let url = "https://example.test/cover/250x250.jpg";
        let bytes = png(8, [10, 20, 230]);

        let calls = Arc::new(AtomicUsize::new(0));
        let (cache, done) = cache_with(
            &dir.0,
            Limits::default(),
            counting_fetcher(&calls, Some(bytes.clone())),
        );
        let downloaded = load(&cache, &done, url);
        drop(cache);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(DiskCache::new(dir.0.clone(), 1000).get(url), Some(bytes));

        let offline_calls = Arc::new(AtomicUsize::new(0));
        let (cache, done) = cache_with(
            &dir.0,
            Limits::default(),
            counting_fetcher(&offline_calls, None),
        );
        let restored = load(&cache, &done, url);
        assert_eq!(offline_calls.load(Ordering::SeqCst), 0);
        assert_eq!(restored.image.as_bytes(0), downloaded.image.as_bytes(0));
        // BGRA sırası ve baskın renk.
        assert_eq!(
            &restored.image.as_bytes(0).unwrap()[..4],
            [230, 20, 10, 255]
        );
        assert_eq!(restored.ambient, Some(0x0A14E6));
    }

    #[test]
    fn disk_cache_evicts_oldest_access_when_over_capacity() {
        let dir = TempDir::new("disk-lru");
        let disk = DiskCache::new(dir.0.clone(), 100);
        disk.put("a", &[1; 40]).unwrap();
        disk.put("b", &[2; 40]).unwrap();
        set_age(&disk.path_for("a"), 200);
        set_age(&disk.path_for("b"), 100);
        // Okuma "a"yı tazeler; artık en eski "b"dir.
        assert!(disk.get("a").is_some());

        disk.put("c", &[3; 40]).unwrap();

        assert!(disk.path_for("a").exists());
        assert!(!disk.path_for("b").exists());
        assert!(disk.path_for("c").exists());
        assert_eq!(*lock(&disk.total_bytes), Some(80));

        // Sınırdan büyük dosya hiç yazılmaz.
        disk.put("huge", &[4; 101]).unwrap();
        assert!(!disk.path_for("huge").exists());
        assert!(disk.path_for("a").exists());
    }

    #[test]
    fn disk_cap_counts_files_from_earlier_sessions() {
        let dir = TempDir::new("disk-restart");
        let first = DiskCache::new(dir.0.clone(), 100);
        first.put("a", &[1; 60]).unwrap();
        set_age(&first.path_for("a"), 100);
        let leftover = dir.0.join("half-written.tmp");
        fs::write(&leftover, b"x").unwrap();

        let second = DiskCache::new(dir.0.clone(), 100);
        second.put("b", &[2; 60]).unwrap();

        assert!(!second.path_for("a").exists());
        assert!(second.path_for("b").exists());
        assert!(!leftover.exists());
    }

    #[test]
    fn disk_keys_are_stable_and_size_specific() {
        assert_eq!(stable_hash(""), 0x6c62272e07bb014262b821756295c58d);
        assert_eq!(stable_hash("a"), 0xd228cb696f1a8caf78912b704e4a8964);
        let disk = DiskCache::new(PathBuf::from("covers"), 1);
        assert_ne!(
            disk.path_for("https://example.test/250x250.jpg"),
            disk.path_for("https://example.test/500x500.jpg")
        );
    }

    #[test]
    fn corrupt_disk_entry_is_downloaded_again() {
        let dir = TempDir::new("corrupt");
        let url = "https://example.test/cover";
        let disk = DiskCache::new(dir.0.clone(), DISK_MAX_BYTES);
        disk.put(url, b"not an image").unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let bytes = png(4, [1, 2, 3]);
        let (cache, done) = cache_with(
            &dir.0,
            Limits::default(),
            counting_fetcher(&calls, Some(bytes.clone())),
        );
        load(&cache, &done, url);

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(disk.get(url), Some(bytes));
    }

    #[test]
    fn concurrent_requests_for_one_url_share_a_single_download() {
        const REQUESTS: usize = 20;
        let dir = TempDir::new("dedup");
        let url = "https://example.test/album";
        let calls = Arc::new(AtomicUsize::new(0));
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let release_rx = Mutex::new(release_rx);
        let fetch_calls = Arc::clone(&calls);
        let bytes = png(4, [9, 9, 9]);
        let (cache, done) = cache_with(
            &dir.0,
            Limits::default(),
            Box::new(move |_| {
                fetch_calls.fetch_add(1, Ordering::SeqCst);
                // Bütün istekler gelene kadar indirme "sürüyor" kalır.
                lock(&release_rx).recv_timeout(WAIT).ok()?;
                Some(bytes.clone())
            }),
        );

        let barrier = Barrier::new(REQUESTS);
        thread::scope(|scope| {
            for _ in 0..REQUESTS {
                scope.spawn(|| {
                    barrier.wait();
                    assert!(cache.lookup(url).is_none());
                });
            }
        });
        release_tx.send(()).unwrap();

        assert_eq!(done.recv_timeout(WAIT).unwrap(), url);
        assert!(cache.lookup(url).is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(done.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn failed_download_is_not_retried_before_the_backoff_expires() {
        let dir = TempDir::new("failure");
        let url = "https://example.test/missing";
        let calls = Arc::new(AtomicUsize::new(0));
        let (cache, done) = cache_with(&dir.0, Limits::default(), counting_fetcher(&calls, None));

        assert!(cache.lookup(url).is_none());
        assert_eq!(done.recv_timeout(WAIT).unwrap(), url);
        for _ in 0..50 {
            assert!(cache.lookup(url).is_none());
        }
        assert!(done.recv_timeout(Duration::from_millis(100)).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        lock(&cache.shared.state)
            .failures
            .get_mut(url)
            .unwrap()
            .retry_at = Instant::now();
        assert!(cache.lookup(url).is_none());
        assert_eq!(done.recv_timeout(WAIT).unwrap(), url);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn legacy_cleanup_keeps_unknown_files() {
        let dir = TempDir::new("legacy");
        fs::create_dir_all(&dir.0).unwrap();
        fs::write(dir.0.join("art_123.jpg"), b"x").unwrap();
        fs::write(dir.0.join("notes.txt"), b"x").unwrap();

        remove_legacy_cache(&dir.0);
        assert!(!dir.0.join("art_123.jpg").exists());
        assert!(dir.0.join("notes.txt").exists());

        fs::remove_file(dir.0.join("notes.txt")).unwrap();
        remove_legacy_cache(&dir.0);
        assert!(!dir.0.exists());
    }
}

//! Windows yerel oynatıcısının kilitsiz çekirdeği. WASAPI'ye dokunmaz; bu yüzden
//! testleri Linux'ta da çalışır.
//!
//! Her parçanın bir çözücü iş parçacığı ve ses tarafında bir [`Deck`]'i vardır.
//! Aralarında yalnızca atomikler ve tek üretici/tek tüketici kuyruklar bulunur:
//!
//! * Çözücü sesi bir [`Feed`] içinde gönderir. Seek ya da çıkış hızı değişimi yeni bir
//!   `Feed` açar; ses tarafı onu görünce eskisini bırakır.
//! * Ses iş parçacığı bellek ayırmaz ve bırakmaz: biten `Feed`'ler çözücüye, biten
//!   `Deck`'ler [`Stage`]'e geri gönderilir ve orada silinir.
//! * Sıradaki parça [`Stage`] ile hazırlanır. Geçiş ile iptal aynı atomik üzerinde
//!   yarışır; ikisinden yalnızca biri kazanır.

use crate::audio_core::{
    DecodeTarget, DspState, Frame, MAX_BUFFER_SECS, PREROLL_SECS, PcmReader, PcmWriter,
    PushOutcome, StreamInput, TargetStatus, decode_loop, pcm_queue, probe,
};
use crate::output_format::OutputFormat;
use crate::progressive_stream::CancelFn;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

/// Kuyruk doluyken ya da çıkış henüz açılmamışken çözücünün bekleme adımı.
const DECODER_WAIT: Duration = Duration::from_millis(4);
/// Yanıtlanmamış seek sayısının pratikteki üst sınırı; dolarsa çözücü bekler.
const FEED_SLOTS: usize = 16;
const DECK_SLOTS: usize = 8;

const STAGED: u8 = 0;
const PLAYING: u8 = 1;
const CANCELLED: u8 = 2;

/// Çalınacak parça ve başlangıç durumu.
pub(crate) struct TrackSpec {
    pub id: u64,
    pub input: StreamInput,
    pub format: String,
    pub duration: f64,
    pub start_secs: f64,
    pub paused: bool,
    pub volume: f32,
}

/// Bir parçanın köprü, çözücü ve ses iş parçacıklarınca paylaşılan durumu.
pub(crate) struct NativeTrack {
    pub id: u64,
    phase: AtomicU8,
    paused: AtomicBool,
    volume: AtomicU32,
    position_us: AtomicU64,
    /// Seek hedefi `seek_asked`'dan önce yazılır; `seek_served` yanıtlanan son istektir.
    seek_ms: AtomicU64,
    seek_asked: AtomicU32,
    seek_served: AtomicU32,
    ended: AtomicBool,
    failed: AtomicBool,
}

impl NativeTrack {
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    /// Yalnızca köprü iş parçacığından çağrılır.
    pub fn seek(&self, seconds: f64) {
        self.seek_ms
            .store((seconds.max(0.0) * 1000.0) as u64, Ordering::Release);
        self.seek_asked.fetch_add(1, Ordering::AcqRel);
    }

    fn seek_pending(&self) -> bool {
        self.seek_served.load(Ordering::Acquire) != self.seek_asked.load(Ordering::Acquire)
    }

    /// Duyulan konum; bekleyen bir seek varsa onun hedefi.
    pub fn position_secs(&self) -> f64 {
        if self.seek_pending() {
            self.seek_ms.load(Ordering::Acquire) as f64 / 1e3
        } else {
            self.position_us.load(Ordering::Acquire) as f64 / 1e6
        }
    }

    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    pub fn mark_ended(&self) {
        self.ended.store(true, Ordering::Release);
    }

    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }

    pub fn mark_failed(&self) {
        self.failed.store(true, Ordering::Release);
    }

    pub fn is_playing(&self) -> bool {
        self.phase.load(Ordering::Acquire) == PLAYING
    }

    fn cancelled(&self) -> bool {
        self.phase.load(Ordering::Acquire) == CANCELLED
    }

    pub fn cancel(&self) {
        self.phase.store(CANCELLED, Ordering::Release);
    }

    fn leave_stage(&self, to: u8) -> bool {
        self.phase
            .compare_exchange(STAGED, to, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Hazırlığı iptal eder. `false`: ses bu parçaya çoktan geçmiş.
    pub fn cancel_staged(&self) -> bool {
        self.leave_stage(CANCELLED) || self.cancelled()
    }
}

/// Tek bir kesintisiz ses parçası. Çözücü yazıcısını bıraktığında sonu gelmiştir.
struct Feed {
    rx: PcmReader,
    rate: u32,
    start_us: u64,
}

impl Feed {
    /// Çözücü bitirdi ve her kare çalındı. Yazıcının bırakıldığı, boşluktan önce
    /// okunmalı: tersi, arada yazılan son kareleri yutar.
    fn drained(&self) -> bool {
        if !self.rx.is_abandoned() {
            return false;
        }
        std::sync::atomic::fence(Ordering::Acquire);
        self.rx.is_empty()
    }
}

/// Bir parçanın ses tarafı. Aygıt yeniden açılırken de yaşar; böylece kopmadan
/// sonra tampondaki ses kaldığı kareden sürer. Bırakılınca çözücüsü çıkar.
pub(crate) struct Deck {
    track: Arc<NativeTrack>,
    feeds: rtrb::Consumer<Feed>,
    retired: rtrb::Producer<Feed>,
    current: Option<Feed>,
    played: u64,
    primed: bool,
}

enum Pull {
    Frame(Frame),
    /// Ses henüz gelmedi: sessizlik yazılır, konum ilerlemez.
    Starved,
    Finished,
}

impl Deck {
    /// Parçayı açar ve çözücüsünü başlatır. `rate`, çıkışın hızıdır (0 = henüz yok).
    pub fn load(spec: TrackSpec, rate: Arc<AtomicU32>) -> Self {
        let start_ms = (spec.start_secs.max(0.0) * 1000.0) as u64;
        let track = Arc::new(NativeTrack {
            id: spec.id,
            phase: AtomicU8::new(STAGED),
            paused: AtomicBool::new(spec.paused),
            volume: AtomicU32::new(spec.volume.clamp(0.0, 1.0).to_bits()),
            position_us: AtomicU64::new(start_ms * 1000),
            seek_ms: AtomicU64::new(start_ms),
            seek_asked: AtomicU32::new(u32::from(start_ms > 0)),
            seek_served: AtomicU32::new(0),
            ended: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        });
        let (feeds_tx, feeds_rx) = rtrb::RingBuffer::new(FEED_SLOTS);
        let (retired_tx, retired_rx) = rtrb::RingBuffer::new(FEED_SLOTS);
        let mut target = FeedTarget {
            track: Arc::clone(&track),
            out_rate: rate,
            feeds: feeds_tx,
            retired: retired_rx,
            writer: None,
            rate: 0,
            polled_rate: 0,
            lost_frames: false,
            serving: None,
        };
        let spawned = thread::Builder::new()
            .name("nocturne-decode".into())
            .spawn(move || {
                let (input, format, duration) = (spec.input, spec.format, spec.duration);
                // Bozuk veri çözücüde panik yaratırsa parça sonsuza dek sessiz kalmamalı.
                let result = catch_unwind(AssertUnwindSafe(|| {
                    decode(input, &format, duration, &mut target)
                }));
                let error = match result {
                    Ok(Ok(())) => return,
                    Ok(Err(message)) => message,
                    Err(_) => "çözücü beklenmedik biçimde durdu".to_string(),
                };
                // `target` (ve yazıcısı) bundan sonra bırakılır: ses tarafı hatayı
                // parça sonu sanmaz.
                if !target.track.cancelled() {
                    eprintln!("[Nocturne] Yerel çözme başarısız: {error}");
                    target.track.mark_failed();
                }
            });
        if spawned.is_err() {
            track.mark_failed();
        }
        Self {
            track,
            feeds: feeds_rx,
            retired: retired_tx,
            current: None,
            played: 0,
            primed: false,
        }
    }

    pub fn track(&self) -> &Arc<NativeTrack> {
        &self.track
    }

    /// Yeni gelen `Feed`'lere geçer. Bekleyen seek varsa `true`.
    fn refresh(&mut self) -> bool {
        // Önce okunur: yanıtlanmış görünen seek'in `Feed`'i artık kuyruktadır.
        let pending = self.track.seek_pending();
        while self.retired.slots() > 0 {
            let Ok(feed) = self.feeds.pop() else { break };
            if let Some(old) = self.current.replace(feed) {
                let _ = self.retired.push(old);
            }
            self.played = 0;
            self.primed = false;
        }
        pending
    }

    fn pull(&mut self, rate: u32, seek_pending: bool) -> Pull {
        let Some(feed) = self.current.as_mut().filter(|feed| feed.rate == rate) else {
            return Pull::Starved;
        };
        if !self.primed {
            let needed = (rate as f64 * PREROLL_SECS) as usize;
            if feed.rx.slots() < needed && !feed.rx.is_abandoned() {
                return Pull::Starved;
            }
            self.primed = true;
        }
        if let Ok(frame) = feed.rx.pop() {
            self.played += 1;
            return Pull::Frame(frame);
        }
        // Son kareler, denemeden sonra ama yazıcı bırakılmadan önce gelmiş olabilir.
        // Hata yazıcıdan önce işaretlenir: yarım kalan parça bitmiş sayılmaz.
        if !seek_pending && feed.drained() && !self.track.failed() {
            Pull::Finished
        } else {
            Pull::Starved
        }
    }

    /// Hazırlanan parçanın çalınacak sesi var mı.
    fn has_audio(&mut self, rate: u32) -> bool {
        self.refresh();
        self.current
            .as_ref()
            .is_some_and(|feed| feed.rate == rate && !feed.rx.is_empty())
    }

    fn publish_position(&self) {
        if let Some(feed) = &self.current {
            self.track.position_us.store(
                feed.start_us + self.played * 1_000_000 / u64::from(feed.rate.max(1)),
                Ordering::Release,
            );
        }
    }
}

impl Drop for Deck {
    fn drop(&mut self) {
        self.track.cancel();
    }
}

/// Hazırlık kuyruklarının köprü tarafı. Ses iş parçacığı buna hiç dokunmaz.
pub(crate) struct Stage {
    staged: rtrb::Producer<Deck>,
    trash: rtrb::Consumer<Deck>,
}

impl Stage {
    /// Ses tarafının bıraktıklarını siler. Düzenli çağrılır.
    pub fn collect(&mut self) {
        while self.trash.pop().is_ok() {}
    }

    /// `false`: kuyruk dolu; parça sonu olağan yoldan işlenir.
    pub fn push(&mut self, deck: Deck) -> bool {
        self.collect();
        self.staged.push(deck).is_ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Progress {
    Playing,
    /// Çalan parça bitti; bu tampon yalnızca sessizliktir.
    Drained,
    Failed,
}

/// Ses iş parçacığının sahip olduğu çalan ve sıradaki parça.
pub(crate) struct Player {
    deck: Option<Deck>,
    next: Option<Deck>,
    staged: rtrb::Consumer<Deck>,
    trash: rtrb::Producer<Deck>,
}

impl Player {
    pub fn new() -> (Self, Stage) {
        let (staged_tx, staged_rx) = rtrb::RingBuffer::new(DECK_SLOTS);
        let (trash_tx, trash_rx) = rtrb::RingBuffer::new(DECK_SLOTS);
        (
            Self {
                deck: None,
                next: None,
                staged: staged_rx,
                trash: trash_tx,
            },
            Stage {
                staged: staged_tx,
                trash: trash_rx,
            },
        )
    }

    /// Yeni parçayı takar. Gerçek zamanlı değildir: eskiler burada bırakılır.
    pub fn load(&mut self, deck: Deck) {
        self.clear();
        if deck.track.leave_stage(PLAYING) {
            self.deck = Some(deck);
        }
    }

    /// Gerçek zamanlı değildir.
    pub fn clear(&mut self) {
        self.deck = None;
        self.next = None;
        while self.staged.pop().is_ok() {}
    }

    pub fn track(&self) -> Option<&Arc<NativeTrack>> {
        self.deck.as_ref().map(|deck| &deck.track)
    }

    /// Sıradaki parçayı kuyruktan alır; iptal edilmiş ya da bozulmuş olanı atar.
    fn refresh_next(&mut self) {
        while self.trash.slots() > 0 {
            let stale = self
                .next
                .as_ref()
                .is_some_and(|next| next.track.cancelled() || next.track.failed());
            if !stale && (self.next.is_none() || self.staged.is_empty()) {
                break;
            }
            if let Some(old) = self.next.take() {
                let _ = self.trash.push(old);
            }
        }
        if self.next.is_none() {
            self.next = self.staged.pop().ok();
        }
    }

    /// Sıradaki parça hazırsa **aynı karede** ona geçer.
    fn promote(&mut self, rate: u32) -> bool {
        if self.trash.slots() == 0 {
            return false;
        }
        let Some(next) = self.next.as_mut() else {
            return false;
        };
        // Hazır değilse sahneden alınmaz; parça sonu olağan yoldan işlenir.
        if next.track.failed() || !next.has_audio(rate) || !next.track.leave_stage(PLAYING) {
            return false;
        }
        next.primed = true;
        if let Some(old) = std::mem::replace(&mut self.deck, self.next.take()) {
            old.track.mark_ended();
            let _ = self.trash.push(old);
        }
        true
    }

    /// Bir aygıt tamponunu doldurur. Kilit almaz, bellek ayırmaz ya da bırakmaz,
    /// G/Ç yapmaz.
    pub fn render(
        &mut self,
        data: &mut [u8],
        format: OutputFormat,
        channels: usize,
        rate: u32,
        dsp: &mut DspState,
    ) -> Progress {
        self.refresh_next();
        let Some(deck) = self.deck.as_mut() else {
            data.fill(0);
            return Progress::Drained;
        };
        if deck.track.failed() {
            data.fill(0);
            return Progress::Failed;
        }
        let mut seek_pending = deck.refresh();
        let paused = deck.track.paused.load(Ordering::Acquire);
        let volume = f32::from_bits(deck.track.volume.load(Ordering::Relaxed));
        let mut finished = false;
        let written = format.render_pcm(data, channels, || {
            if paused {
                return None;
            }
            loop {
                match self.deck.as_mut()?.pull(rate, seek_pending) {
                    Pull::Frame((l, r)) => return Some(dsp.process_frame(l * volume, r * volume)),
                    Pull::Starved => return None,
                    Pull::Finished => {
                        if !self.promote(rate) {
                            finished = true;
                            return None;
                        }
                        // Yeni parçada bekleyen bir seek olamaz: henüz sahnedeydi.
                        seek_pending = false;
                    }
                }
            }
        });
        if let Some(deck) = &self.deck {
            deck.publish_position();
        }
        if finished && written == 0 {
            Progress::Drained
        } else {
            Progress::Playing
        }
    }
}

fn decode(
    input: StreamInput,
    format: &str,
    duration: f64,
    target: &mut FeedTarget,
) -> Result<(), String> {
    let cancelled: CancelFn = {
        let track = Arc::clone(&target.track);
        Arc::new(move || track.cancelled())
    };
    let Some(reader) = input.open(
        #[cfg(target_os = "linux")]
        None,
        duration,
        Arc::clone(&cancelled),
    )?
    else {
        return Ok(());
    };
    let stream = probe(reader, format)?;
    let src_rate = stream
        .track
        .codec_params
        .sample_rate
        .filter(|rate| *rate > 0)
        .ok_or("Örnekleme hızı bilinmiyor")?;
    let Some(out_rate) = target.wait_for_rate() else {
        return Ok(());
    };
    decode_loop(stream, src_rate, out_rate, target, &cancelled)
}

/// Ortak çözücü döngüsünün kilitsiz tamponu.
struct FeedTarget {
    track: Arc<NativeTrack>,
    out_rate: Arc<AtomicU32>,
    feeds: rtrb::Producer<Feed>,
    retired: rtrb::Consumer<Feed>,
    writer: Option<PcmWriter>,
    /// Son `Feed`'in hızı (0 = henüz yok).
    rate: u32,
    /// `decode_loop`'un bu turda kullandığı hız.
    polled_rate: u32,
    /// Bir paketin tamamı yazılamadı: ses, duyulan konumdan yeniden üretilmeli.
    lost_frames: bool,
    /// İşlenmekte olan seek isteği; hız değişimindeki yeniden üretimde de dolar.
    serving: Option<u32>,
}

impl FeedTarget {
    fn wait_for_rate(&mut self) -> Option<u32> {
        loop {
            if self.track.cancelled() {
                return None;
            }
            match self.out_rate.load(Ordering::Acquire) {
                0 => thread::sleep(DECODER_WAIT),
                rate => return Some(rate),
            }
        }
    }

    /// Yeni bir konum isteği geldi: yazılmakta olan ses artık geçersiz.
    fn outdated(&self) -> bool {
        self.track.seek_pending() || self.out_rate.load(Ordering::Acquire) != self.rate
    }

    fn open_feed(&mut self, start_us: u64, rate: u32) -> bool {
        self.writer = None;
        let (tx, rx) = pcm_queue(rate as usize * (MAX_BUFFER_SECS + 1));
        let mut feed = Feed { rx, rate, start_us };
        loop {
            while self.retired.pop().is_ok() {}
            match self.feeds.push(feed) {
                Ok(()) => break,
                Err(rtrb::PushError::Full(back)) => feed = back,
            }
            if self.track.cancelled() {
                return false;
            }
            thread::sleep(DECODER_WAIT);
        }
        self.writer = Some(tx);
        self.rate = rate;
        self.lost_frames = false;
        true
    }

    fn mark_served(&mut self) {
        if let Some(request) = self.serving.take() {
            self.track.seek_served.store(request, Ordering::Release);
        }
    }
}

impl DecodeTarget for FeedTarget {
    fn poll(&mut self) -> Option<TargetStatus> {
        while self.retired.pop().is_ok() {}
        let rate = self.wait_for_rate()?;
        self.polled_rate = rate;
        let asked = self.track.seek_asked.load(Ordering::Acquire);
        let seek_ms = if asked != self.track.seek_served.load(Ordering::Acquire) {
            self.serving = Some(asked);
            Some(self.track.seek_ms.load(Ordering::Acquire))
        } else if self.rate != 0 && (self.rate != rate || self.lost_frames) {
            // Aygıt başka hızda açıldı: duyulan konumdan yeniden üret.
            self.serving = Some(asked);
            Some(self.track.position_us.load(Ordering::Acquire) / 1000)
        } else {
            None
        };
        // `decode_loop` hızı buradan öğrenir; ilk `Feed` ilk yazımda açılır.
        Some(TargetStatus {
            rate,
            buffered_frames: self
                .writer
                .as_ref()
                .map_or(0, |tx| tx.buffer().capacity().saturating_sub(tx.slots())),
            seek_ms,
        })
    }

    fn seeked(&mut self, target_ms: u64) {
        if self.open_feed(target_ms * 1000, self.polled_rate) {
            self.track
                .position_us
                .store(target_ms * 1000, Ordering::Release);
            self.mark_served();
        }
    }

    fn seek_failed(&mut self, at_eof: bool) {
        if self.lost_frames || (self.rate != 0 && self.rate != self.polled_rate) {
            // Tampondaki ses çalınamaz, yenisi de üretilemiyor.
            self.track.mark_failed();
        }
        self.mark_served();
        if at_eof {
            self.finished();
        }
    }

    fn push(&mut self, rate: u32, frames: &[Frame]) -> PushOutcome {
        if self.rate == 0 && !self.open_feed(0, rate) {
            return PushOutcome::TrackChanged;
        }
        if self.rate != rate {
            self.lost_frames = true;
            return PushOutcome::StaleRate;
        }
        let mut rest = frames;
        while !rest.is_empty() {
            let Some(tx) = self.writer.as_mut() else {
                return PushOutcome::StaleRate;
            };
            let (now, later) = rest.split_at(tx.slots().min(rest.len()));
            if tx.push_entire_slice(now).is_err() {
                return PushOutcome::StaleRate;
            }
            rest = later;
            if rest.is_empty() {
                break;
            }
            if self.track.cancelled() {
                return PushOutcome::TrackChanged;
            }
            if self.outdated() {
                self.lost_frames = true;
                return PushOutcome::StaleRate;
            }
            thread::sleep(DECODER_WAIT);
        }
        PushOutcome::Pushed
    }

    fn finished(&mut self) {
        // Yazıcının bırakılması parça sonudur; yarım kalan yazım son sayılmaz.
        if !self.outdated() && !self.lost_frames {
            self.writer = None;
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::audio_engine::tests::{FLAC_BLOCK, flac_with};
    use crate::progressive_stream::test_server::{ServerOptions, TestServer, serve};
    use crate::spatial_audio::{SpatialAudioController, SpatialMode};
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;
    use std::time::Instant;

    const FLOAT: OutputFormat = OutputFormat {
        valid_bits: 32,
        container_bits: 32,
        float: true,
    };
    const RATE: u32 = 44_100;

    thread_local! {
        static HEAP_CALLS: Cell<Option<usize>> = const { Cell::new(None) };
    }

    /// Ses yolunun yığına dokunmadığını iş parçacığı bazında sayar.
    struct CountingAllocator;

    fn count_heap_call() {
        let _ = HEAP_CALLS.try_with(|calls| calls.set(calls.get().map(|n| n + 1)));
    }

    // SAFETY: tüm çağrılar olduğu gibi `System`'e aktarılır.
    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            count_heap_call();
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            count_heap_call();
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;

    fn first(i: usize) -> i16 {
        (i % 9_973) as i16 + 1
    }

    fn second(i: usize) -> i16 {
        -((i % 7_919) as i16) - 1
    }

    fn pcm(sample: i16) -> f32 {
        sample as f32 / 32_768.0
    }

    struct Rig {
        player: Player,
        stage: Stage,
        rate: Arc<AtomicU32>,
        dsp: DspState,
    }

    impl Rig {
        fn new() -> Self {
            let (player, stage) = Player::new();
            Self {
                player,
                stage,
                rate: Arc::new(AtomicU32::new(RATE)),
                dsp: dsp(RATE),
            }
        }

        fn deck(&self, id: u64, url: &str, start_secs: f64) -> Deck {
            Deck::load(
                TrackSpec {
                    id,
                    input: StreamInput::Network {
                        url: url.to_string(),
                        cache: None,
                    },
                    format: "FLAC".into(),
                    duration: 0.0,
                    start_secs,
                    paused: false,
                    volume: 1.0,
                },
                Arc::clone(&self.rate),
            )
        }

        fn play(&mut self, url: &str, start_secs: f64) -> Arc<NativeTrack> {
            let deck = self.deck(1, url, start_secs);
            let track = Arc::clone(deck.track());
            self.player.load(deck);
            track
        }

        /// Bir aygıt tamponu çalar; ses yolu yığına dokunursa düşer.
        fn render(&mut self, frames: usize, out: &mut Vec<f32>) -> Progress {
            let mut data = vec![0u8; frames * 8];
            let rate = self.rate.load(Ordering::Acquire);
            HEAP_CALLS.set(Some(0));
            let progress = self.player.render(&mut data, FLOAT, 2, rate, &mut self.dsp);
            let heap_calls = HEAP_CALLS.take();
            assert_eq!(heap_calls, Some(0), "ses yolu bellek ayırdı ya da bıraktı");
            // Test sinyali hiç 0 üretmez: sıfırlar sessizliktir.
            out.extend(
                data.chunks_exact(8)
                    .map(|frame| f32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]))
                    .filter(|sample| *sample != 0.0),
            );
            progress
        }

        fn render_until(
            &mut self,
            what: &str,
            out: &mut Vec<f32>,
            done: impl Fn(Progress, &[f32]) -> bool,
        ) {
            let started = Instant::now();
            loop {
                let progress = self.render(441, out);
                if done(progress, out) {
                    return;
                }
                assert!(started.elapsed() < Duration::from_secs(10), "{what}");
                thread::sleep(Duration::from_micros(200));
            }
        }
    }

    fn dsp(rate: u32) -> DspState {
        DspState::new(rate, SpatialAudioController::new(false, SpatialMode::Off))
    }

    fn wait(what: &str, done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(10), "{what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn flac_server(blocks: u8, sample: fn(usize) -> i16) -> TestServer {
        serve(flac_with(blocks, blocks, sample), ServerOptions::default())
    }

    fn assert_signal(out: &[f32], sample: fn(usize) -> i16, from: usize) {
        for (i, &heard) in out.iter().enumerate() {
            assert_eq!(heard, pcm(sample(from + i)), "kare {i}");
        }
    }

    #[test]
    fn tracks_hand_off_in_the_same_buffer_without_heap_use() {
        let (a, b) = (flac_server(12, first), flac_server(9, second));
        let mut rig = Rig::new();
        let current = rig.play(&a.url, 0.0);
        let next = rig.deck(2, &b.url, 0.0);
        let staged = Arc::clone(next.track());
        assert!(rig.stage.push(next));

        let mut out = Vec::new();
        rig.render_until("ilk parça", &mut out, |_, out| out.len() > 1000);
        assert!(!staged.is_playing());
        rig.render_until("iki parça", &mut out, |p, _| p == Progress::Drained);

        let split = 12 * FLAC_BLOCK;
        assert_eq!(out.len(), split + 9 * FLAC_BLOCK);
        assert_signal(&out[..split], first, 0);
        assert_signal(&out[split..], second, 0);
        assert!(current.ended() && staged.is_playing());
        assert!(!staged.cancel_staged(), "geçişten sonra iptal kaybeder");
        // Biten parça ses iş parçacığında değil, köprüde bırakılır.
        assert!(!current.cancelled());
        rig.stage.collect();
        assert!(current.cancelled());
    }

    #[test]
    fn a_cancelled_or_broken_next_track_is_never_played() {
        let (a, b) = (flac_server(8, first), flac_server(8, second));
        let missing = "http://127.0.0.1:9/yok";
        for (url, cancel) in [(b.url.as_str(), true), (missing, false)] {
            let mut rig = Rig::new();
            rig.play(&a.url, 0.0);
            let next = rig.deck(2, url, 0.0);
            let staged = Arc::clone(next.track());
            assert!(rig.stage.push(next));
            if cancel {
                assert!(staged.cancel_staged());
            } else {
                wait("hata", || staged.failed());
            }
            let mut out = Vec::new();
            rig.render_until("parça sonu", &mut out, |p, _| p == Progress::Drained);
            assert_eq!(out.len(), 8 * FLAC_BLOCK);
            assert!(!staged.is_playing());
        }
    }

    #[test]
    fn seeking_is_in_place_and_revives_a_finished_decoder() {
        let server = flac_server(40, first);
        let mut rig = Rig::new();
        let track = rig.play(&server.url, 0.0);
        let mut out = Vec::new();
        rig.render_until("başlangıç", &mut out, |_, out| out.len() > 2000);
        assert_signal(&out, first, 0);

        // Çözücü bu kısa parçanın sonuna çoktan ulaştı.
        for seconds in [2.0, 0.5, 3.0] {
            track.seek(seconds);
            assert!((track.position_secs() - seconds).abs() < 1e-3);
            wait("seek", || !track.seek_pending());
            out.clear();
            rig.render_until("seek sonrası", &mut out, |_, out| out.len() > 2000);
            assert_signal(&out, first, (seconds * f64::from(RATE)) as usize);
            let heard = seconds + out.len() as f64 / f64::from(RATE);
            assert!((track.position_secs() - heard).abs() < 1e-3);
        }
        assert_eq!(
            server.requests.lock().unwrap().as_slice(),
            [0],
            "yeniden indirilmez"
        );
    }

    #[test]
    fn a_track_opened_midway_starts_at_the_requested_position() {
        let server = flac_server(40, first);
        let mut rig = Rig::new();
        let track = rig.play(&server.url, 1.0);
        assert!((track.position_secs() - 1.0).abs() < 1e-3);
        let mut out = Vec::new();
        rig.render_until("başlangıç", &mut out, |_, out| out.len() > 500);
        assert_signal(&out, first, RATE as usize);
    }

    #[test]
    fn a_reopened_device_continues_from_the_heard_position() {
        let server = flac_server(60, first);
        let mut rig = Rig::new();
        let track = rig.play(&server.url, 0.0);
        let mut out = Vec::new();
        rig.render_until("başlangıç", &mut out, |_, out| out.len() > 5000);

        // Aynı hız: tampondaki ses kaldığı kareden sürer.
        rig.dsp = dsp(RATE);
        let resumed = out.len() + 3000;
        rig.render_until("aynı hız", &mut out, |_, out| out.len() > resumed);
        assert_signal(&out, first, 0);

        // Başka hız: eski ses çalınmaz, konum korunur.
        let before = track.position_secs();
        rig.rate.store(RATE * 2, Ordering::Release);
        rig.dsp = dsp(RATE * 2);
        let mut high = Vec::new();
        rig.render_until("yeni hız", &mut high, |_, out| out.len() > 4000);
        let elapsed = high.len() as f64 / f64::from(RATE * 2);
        assert!((track.position_secs() - before - elapsed).abs() < 2e-3);
        // Çift hızda her ikinci kare bir kaynak karesine denk gelir.
        let start = ((before * 1000.0) as usize * RATE as usize) / 1000;
        for i in 40..1000 {
            assert!(
                (high[i * 2] - pcm(first(start + i))).abs() < 2e-3,
                "kare {i}"
            );
        }
    }

    #[test]
    fn pause_holds_the_position_and_volume_applies() {
        let server = flac_server(20, first);
        let mut rig = Rig::new();
        let track = rig.play(&server.url, 0.0);
        let mut out = Vec::new();
        rig.render_until("başlangıç", &mut out, |_, out| out.len() > 1000);
        track.set_paused(true);
        let (held, heard) = (track.position_secs(), out.len());
        for _ in 0..20 {
            assert_eq!(rig.render(441, &mut out), Progress::Playing);
        }
        assert_eq!((track.position_secs(), out.len()), (held, heard));
        track.set_paused(false);
        track.set_volume(0.5);
        out.clear();
        rig.render(441, &mut out);
        assert_eq!(out[0], pcm(first(heard)) * 0.5);
    }

    #[test]
    fn broken_streams_fail_instead_of_ending() {
        let truncated = serve(flac_with(40, 10, first), ServerOptions::default());
        let garbage = serve(vec![0x55; 50_000], ServerOptions::default());
        for url in [&truncated.url, &garbage.url, "http://127.0.0.1:9/yok"] {
            let mut rig = Rig::new();
            let track = rig.play(url, 0.0);
            rig.render_until("hata", &mut Vec::new(), |progress, _| {
                assert_ne!(progress, Progress::Drained);
                progress == Progress::Failed
            });
            assert!(track.failed() && !track.ended());
        }
    }

    #[test]
    fn dsp_changes_do_not_allocate_while_rendering() {
        let server = flac_server(20, first);
        let mut rig = Rig::new();
        rig.play(&server.url, 0.0);
        let mut out = Vec::new();
        rig.render_until("başlangıç", &mut out, |_, out| out.len() > 1000);
        rig.dsp = DspState::new(
            RATE,
            SpatialAudioController::new(true, SpatialMode::ConcertHall),
        );
        rig.dsp.eq_enabled = true;
        for step in 0..5 {
            HEAP_CALLS.set(Some(0));
            rig.dsp.gains_db = [step as f32; 10];
            rig.dsp.rebuild_filters();
            assert_eq!(HEAP_CALLS.take(), Some(0));
            rig.render(441, &mut out);
        }
    }
}

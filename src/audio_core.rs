//! Her iki platformun akış açma, paket çözme, seek, yeniden örnekleme ve DSP yolu.
//!
//! Çözücü döngüsü ([`decode_loop`]) ortaktır; platforma özgü tampon [`DecodeTarget`]
//! arkasındadır (Linux'ta kilitli halka, Windows'ta kilitsiz kuyruk).
use crate::audio_cache::{AudioCache, AudioFormat, CachedTrack, PendingEntry, TrackInfo};
use crate::progressive_stream::{self, CancelFn};
use crate::spatial_audio::{SpatialAudioController, SpatialDspEngine};
use biquad::{Biquad, Coefficients, DirectForm1, Q_BUTTERWORTH_F32, ToHertz, Type};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use symphonia::core::{
    audio::{AudioBufferRef, SampleBuffer},
    codecs::{CODEC_TYPE_FLAC, CODEC_TYPE_NULL, Decoder, DecoderOptions},
    errors::Error as SymphoniaError,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo, Track},
    io::{MediaSource, MediaSourceStream},
    meta::MetadataOptions,
    probe::Hint,
};

pub(crate) type Frame = (f32, f32);
pub(crate) type PcmWriter = rtrb::Producer<Frame>;
pub(crate) type PcmReader = rtrb::Consumer<Frame>;

pub(crate) fn pcm_queue(frames: usize) -> (PcmWriter, PcmReader) {
    rtrb::RingBuffer::new(frames)
}

pub(crate) trait AudioSink: Sized {
    type Config<'a>;
    type Error;
    fn open(config: Self::Config<'_>) -> Result<Self, Self::Error>;
    #[cfg(target_os = "linux")]
    fn open_started(config: Self::Config<'_>) -> Result<Self, Self::Error> {
        let sink = Self::open(config)?;
        sink.start()?;
        Ok(sink)
    }
    fn start(&self) -> Result<(), Self::Error> {
        self.resume()
    }
    fn pause(&self) -> Result<(), Self::Error>;
    fn resume(&self) -> Result<(), Self::Error>;
    fn stop(&self) -> Result<(), Self::Error> {
        self.pause()
    }
}

/// Sesin geldiği yer.
#[derive(Debug, Clone)]
pub enum StreamInput {
    /// Deezer CDN'i; `cache` verilirse tamamlanan parça diske kaydedilir.
    Network {
        url: String,
        cache: Option<PendingEntry>,
    },
    /// Diskteki şifreli kopya; ağa gidilmez.
    Cached(CachedTrack),
}

impl StreamInput {
    /// Çözümlenmiş akış: aynı biçim zaten diskteyse oradan, değilse ağdan (ve
    /// önbelleğe kaydedilerek) çalınır.
    pub(crate) fn resolved(
        cache: &Arc<AudioCache>,
        quality: crate::webview_bridge::AudioQuality,
        track_id: u64,
        format: &str,
        url: String,
        info: TrackInfo,
    ) -> Self {
        let format = AudioFormat::from_deezer(format);
        if let Some(track) = format.and_then(|f| cache.lookup_served(track_id, f, quality)) {
            return Self::Cached(track);
        }
        let cache = format.and_then(|format| cache.pending(track_id, format, quality, info));
        Self::Network { url, cache }
    }

    /// Symphonia'nın okuyacağı ucu açar. İptal edilmişse `Ok(None)`.
    /// `key == None`: akış şifresizdir.
    pub(crate) fn open(
        self,
        #[cfg(target_os = "linux")] key: Option<&[u8; 16]>,
        duration_sec: f64,
        cancelled: CancelFn,
    ) -> Result<Option<Box<dyn MediaSource>>, String> {
        match self {
            // Akış indirilirken çözülür: ilk baytlar gelir gelmez Symphonia okumaya başlar.
            Self::Network { url, cache } => Ok(progressive_stream::open(
                progressive_stream::shared_client()?,
                url,
                #[cfg(target_os = "linux")]
                key,
                duration_sec,
                cancelled,
                cache,
            )?
            .map(|reader| Box::new(reader) as Box<dyn MediaSource>)),
            Self::Cached(track) => track
                .open()
                .map(|reader| Some(Box::new(reader) as Box<dyn MediaSource>))
                .map_err(|e| format!("Önbellekteki parça okunamadı: {e}")),
        }
    }
}

/// Çalmaya başlamadan önce tampona girmesi beklenen ses.
pub(crate) const PREROLL_SECS: f64 = 0.5;
/// Çözücü, çalınan konumun en çok bu kadar önünde gider.
pub(crate) const MAX_BUFFER_SECS: usize = 4;
const DECODER_IDLE: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PushOutcome {
    Pushed,
    /// Kareler, tamponun artık kullanmadığı bir hızda üretilmiş; atıldı.
    StaleRate,
    /// Parça değişti ya da durduruldu; çözücü çıkmalı.
    TrackChanged,
}

/// Çözücünün her turda tampondan öğrendiği durum.
pub(crate) struct TargetStatus {
    /// Tamponun beklediği çıkış hızı.
    pub rate: u32,
    pub buffered_frames: usize,
    /// Bekleyen seek'in hedefi (ms). Bildirildiğinde tüketilmiş sayılır.
    pub seek_ms: Option<u64>,
}

/// Çözülen parçanın yazıldığı, platforma özgü tampon.
pub(crate) trait DecodeTarget {
    /// `None`: parça artık istenmiyor, çözücü çıkar.
    fn poll(&mut self) -> Option<TargetStatus>;
    /// Kaynak `target_ms` konumuna gitti; eski konumun örnekleri geçersizdir.
    fn seeked(&mut self, target_ms: u64);
    fn seek_failed(&mut self, at_eof: bool);
    fn push(&mut self, rate: u32, frames: &[Frame]) -> PushOutcome;
    /// Parçanın sonuna kadar her şey tampona yazıldı.
    fn finished(&mut self);
    /// Her yazımdan sonra çağrılır.
    fn pushed(&mut self) {}
}

/// Parçayı `target` bırakana kadar çözer. Parça sonunda çıkmaz; çıkış hızı
/// değişirse ya da seek gelirse tampondaki son saniyeleri yeniden üretebilmek için
/// bekler. `Ok` = iptal edildi, `Err` = kullanıcıya bildirilecek hata.
pub(crate) fn decode_loop(
    mut stream: DecodedStream,
    src_rate: u32,
    out_rate: u32,
    target: &mut impl DecodeTarget,
    cancelled: &CancelFn,
) -> Result<(), String> {
    let mut resampler = SincResampler::new(src_rate, out_rate);
    let mut resampled: Vec<Frame> = Vec::new();
    let mut at_eof = false;
    while let Some(status) = target.poll() {
        if resampler.dst_sr() != status.rate {
            resampler = SincResampler::new(src_rate, status.rate);
        }

        if let Some(target_ms) = status.seek_ms {
            match stream.seek(target_ms.saturating_mul(src_rate as u64) / 1000) {
                Ok(()) => {
                    resampler.reset();
                    at_eof = false;
                    target.seeked(target_ms);
                }
                Err(_) if cancelled() => break,
                Err(e) => {
                    eprintln!("[Nocturne] Seek başarısız: {e}");
                    target.seek_failed(at_eof);
                }
            }
            continue;
        }

        if at_eof || status.buffered_frames > status.rate as usize * MAX_BUFFER_SECS {
            thread::sleep(DECODER_IDLE);
            continue;
        }

        at_eof = match stream.decode_into(&mut resampler, &mut resampled) {
            Ok(eof) => eof,
            Err(_) if cancelled() => break,
            Err(e) => return Err(e),
        };
        if !at_eof && resampled.is_empty() {
            continue;
        }
        // Eski hızda üretilmiş kareler reddedilir; bekleyen seek yeni hızla devam eder.
        if target.push(resampler.dst_sr(), &resampled) == PushOutcome::TrackChanged {
            break;
        }
        if at_eof {
            target.finished();
        }
        target.pushed();
    }
    Ok(())
}

pub(crate) struct DecodedStream {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    pub track: Track,
    skip: u64,
    decoded: bool,
    end_ts: u64,
    error_streak: u32,
}
pub(crate) fn probe(
    reader: Box<dyn MediaSource>,
    format_hint: &str,
) -> Result<DecodedStream, String> {
    let mss = MediaSourceStream::new(reader, Default::default());

    let mut hint = Hint::new();
    let ext = if format_hint.to_ascii_uppercase().contains("FLAC") {
        "flac"
    } else {
        "mp3"
    };
    hint.with_extension(ext);

    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            // MP3 kodlayıcı boşluklarını kırp: yoksa parçalar arasında
            // duyulur sessizlik kalır.
            &FormatOptions {
                enable_gapless: true,
                ..Default::default()
            },
            &MetadataOptions::default(),
        )
        .map_err(|e| format!("Ses biçimi tanınamadı: {e}"))?;

    let format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .cloned()
        .ok_or_else(|| "Akışta çalınabilir ses izi yok".to_string())?;
    let decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|e| format!("Ses çözücü oluşturulamadı: {e}"))?;

    Ok(DecodedStream {
        format,
        decoder,
        track,
        skip: 0,
        decoded: false,
        end_ts: 0,
        error_streak: 0,
    })
}
pub(crate) const MAX_CONSECUTIVE_DECODE_ERRORS: u32 = 32;
/// Symphonia olağan dosya sonunu `UnexpectedEof` G/Ç hatasıyla bildirir.
pub(crate) fn is_end_of_stream(err: &SymphoniaError) -> bool {
    matches!(err, SymphoniaError::IoError(e) if e.kind() == std::io::ErrorKind::UnexpectedEof)
}

/// Tek tük bozuk paket atlanabilir; art arda gelenler ya da başka hata türleri ölümcüldür.
pub(crate) fn decode_error_is_fatal(err: &SymphoniaError, consecutive: u32) -> bool {
    match err {
        SymphoniaError::DecodeError(_) | SymphoniaError::IoError(_) => {
            consecutive >= MAX_CONSECUTIVE_DECODE_ERRORS
        }
        _ => true,
    }
}

/// Bildirilen uzunluktan bir saniyeden fazla kısa biten akış eksiktir.
pub(crate) fn is_truncated(decoded_frames: u64, expected_frames: u64, sample_rate: u32) -> bool {
    expected_frames > 0 && decoded_frames.saturating_add(sample_rate as u64) < expected_frames
}

impl DecodedStream {
    pub(crate) fn seek(&mut self, ts: u64) -> Result<(), String> {
        let result = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::TimeStamp {
                    ts,
                    track_id: self.track.id,
                },
            )
            .map_err(|e| e.to_string())?;
        self.decoder.reset();
        self.skip = result.required_ts.saturating_sub(result.actual_ts);
        self.end_ts = result.required_ts;
        self.decoded = true;
        self.error_streak = 0;
        Ok(())
    }

    /// Bir paket işler. Son çağrıda filtrenin kuyruğunu da teslim eder.
    pub(crate) fn decode_into(
        &mut self,
        resampler: &mut SincResampler,
        out: &mut Vec<Frame>,
    ) -> Result<bool, String> {
        out.clear();
        let packet = match self.format.next_packet() {
            Ok(packet) => packet,
            Err(e) if !is_end_of_stream(&e) => return Err(format!("Ses akışı okunamadı: {e}")),
            Err(_) => {
                if !self.decoded {
                    return Err("Akıştan hiç ses çözülemedi".into());
                }
                let params = &self.track.codec_params;
                if params.codec == CODEC_TYPE_FLAC
                    && is_truncated(
                        self.end_ts,
                        params.n_frames.unwrap_or(0),
                        resampler.src_sr as u32,
                    )
                {
                    return Err("Ses akışı eksik: parça erken bitti".into());
                }
                resampler.flush(out);
                return Ok(true);
            }
        };
        if packet.track_id() != self.track.id {
            return Ok(false);
        }
        self.end_ts = self.end_ts.max(packet.ts().saturating_add(packet.dur()));
        let decoded = match self.decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(e) => {
                self.error_streak += 1;
                if decode_error_is_fatal(&e, self.error_streak) {
                    return Err(format!("Ses çözülemedi: {e}"));
                }
                return Ok(false);
            }
        };
        self.error_streak = 0;
        self.decoded = true;
        let pcm = stereo(decoded);
        let skip = self.skip.min(pcm.len() as u64);
        self.skip -= skip;
        resampler.process(&pcm[skip as usize..], out);
        Ok(false)
    }
}

fn stereo(decoded: AudioBufferRef<'_>) -> Vec<(f32, f32)> {
    let spec = *decoded.spec();
    let ch_count = spec.channels.count();
    let mut sample_buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
    sample_buf.copy_interleaved_ref(decoded);
    let interleaved = sample_buf.samples();

    let mut stereo_frames = Vec::with_capacity(interleaved.len() / ch_count.max(1));
    for chunk in interleaved.chunks(ch_count.max(1)) {
        let l = chunk.first().copied().unwrap_or(0.0);
        let r = if ch_count > 1 { chunk[1] } else { l };
        stereo_frames.push((l, r));
    }

    stereo_frames
}
const EQ_FREQS: [f32; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];
/// Bu düzeyin altı hiç değişmez; üstü eğimi koruyarak 1.0'a yaklaşır.
pub(crate) const LIMITER_THRESHOLD: f32 = 0.9;

/// Belleksiz yumuşak sınırlayıcı (eşikte değer ve eğim süreklidir).
#[inline]
pub(crate) fn soft_limit(sample: f32) -> f32 {
    if !sample.is_finite() {
        return 0.0;
    }
    let magnitude = sample.abs();
    if magnitude <= LIMITER_THRESHOLD {
        return sample;
    }
    let headroom = 1.0 - LIMITER_THRESHOLD;
    let over = magnitude - LIMITER_THRESHOLD;
    (LIMITER_THRESHOLD + headroom * over / (over + headroom)).copysign(sample)
}
pub(crate) struct DspState {
    pub(crate) eq_enabled: bool,
    pub(crate) preamp_db: f32,
    pub(crate) gains_db: [f32; 10],
    filters_l: Vec<DirectForm1<f32>>,
    filters_r: Vec<DirectForm1<f32>>,
    pub(crate) spatial_engine: SpatialDspEngine,
    spatial_ctrl: SpatialAudioController,
    pub(crate) sample_rate: f32,
}

impl DspState {
    pub(crate) fn new(sample_rate: u32, spatial_ctrl: SpatialAudioController) -> Self {
        let sr = sample_rate.max(8000) as f32;
        let mut state = Self {
            eq_enabled: false,
            preamp_db: 0.0,
            gains_db: [0.0; 10],
            filters_l: Vec::with_capacity(10),
            filters_r: Vec::with_capacity(10),
            spatial_engine: SpatialDspEngine::new(sample_rate),
            spatial_ctrl,
            sample_rate: sr,
        };
        state.rebuild_filters();
        state
    }

    pub(crate) fn rebuild_filters(&mut self) {
        self.filters_l.clear();
        self.filters_r.clear();
        let nyquist = self.sample_rate * 0.49;

        for (i, &freq) in EQ_FREQS.iter().enumerate() {
            let safe_freq = freq.min(nyquist).max(20.0);
            let gain = self.gains_db[i];
            let filter_type = if i == 0 {
                Type::LowShelf(gain)
            } else if i == 9 {
                Type::HighShelf(gain)
            } else {
                Type::PeakingEQ(gain)
            };

            if let Ok(coeffs) = Coefficients::<f32>::from_params(
                filter_type,
                self.sample_rate.hz(),
                safe_freq.hz(),
                Q_BUTTERWORTH_F32,
            ) {
                self.filters_l.push(DirectForm1::<f32>::new(coeffs));
                self.filters_r.push(DirectForm1::<f32>::new(coeffs));
            }
        }
    }

    #[inline]
    pub(crate) fn process_frame(&mut self, mut l: f32, mut r: f32) -> (f32, f32) {
        if self.eq_enabled {
            let preamp_lin = 10.0_f32.powf(self.preamp_db / 20.0);
            l *= preamp_lin;
            r *= preamp_lin;

            for i in 0..self.filters_l.len() {
                l = self.filters_l[i].run(l);
                r = self.filters_r[i].run(r);
            }
        }

        let mode = self.spatial_ctrl.active_mode();
        let (sl, sr) = self.spatial_engine.process_frame(l, r, mode);
        // EQ ya da uzamsal işlem sinyali değiştirmiyorsa tam ölçekli kaynak aynen geçer.
        if self.eq_enabled || sl != l || sr != r {
            (soft_limit(sl), soft_limit(sr))
        } else {
            (sl.clamp(-1.0, 1.0), sr.clamp(-1.0, 1.0))
        }
    }
}

/// Paketler arasında durum koruyan, Blackman pencereli sinc yeniden örnekleyici.
///
/// Çıkış örneği `n`, kaynakta tam olarak `n * src / dst` konumuna karşılık gelir; bu konum
/// tamsayı aritmetiğiyle hesaplandığından paket sınırlarında faz kayması ya da yuvarlama
/// birikmez. Filtrenin ihtiyaç duyduğu geçmiş örnekler bir sonraki pakete taşınır ve
/// gelecekteki örnekleri henüz gelmemiş çıkışlar bir sonraki `process` çağrısına (ya da
/// parça sonunda `flush`'a) ertelenir. Kenar örnekleri yalnızca parçanın gerçek başında
/// ve sonunda tekrarlanır, paket sınırlarında asla.
pub(crate) struct SincResampler {
    src_sr: u64,
    dst_sr: u64,
    cutoff: f64,
    /// `history[0]` mutlak giriş indeksi `history_start`'a karşılık gelir.
    history: Vec<(f32, f32)>,
    history_start: u64,
    /// Şimdiye kadar alınan toplam giriş karesi.
    input_len: u64,
    /// Üretilecek bir sonraki çıkış karesinin mutlak indeksi.
    next_out: u64,
}

impl SincResampler {
    const HALF_TAPS: u64 = 16;

    pub(crate) fn new(src_sr: u32, dst_sr: u32) -> Self {
        let src_sr = src_sr.max(1) as u64;
        let dst_sr = dst_sr.max(1) as u64;
        Self {
            src_sr,
            dst_sr,
            cutoff: (dst_sr as f64 / src_sr as f64).min(1.0),
            history: Vec::with_capacity(Self::HALF_TAPS as usize * 4),
            history_start: 0,
            input_len: 0,
            next_out: 0,
        }
    }

    pub(crate) fn dst_sr(&self) -> u32 {
        self.dst_sr as u32
    }

    /// Seek sonrası gibi süreksiz bir noktadan yeniden başlamak için durumu temizler.
    pub(crate) fn reset(&mut self) {
        self.history.clear();
        self.history_start = 0;
        self.input_len = 0;
        self.next_out = 0;
    }

    fn is_passthrough(&self) -> bool {
        self.src_sr == self.dst_sr
    }

    /// Çıkış karesi `n` için kaynak konumunu (tamsayı kısım, kesir) döndürür.
    #[inline]
    fn source_position(&self, n: u64) -> (u64, f64) {
        let num = n as u128 * self.src_sr as u128;
        let dst = self.dst_sr as u128;
        ((num / dst) as u64, (num % dst) as f64 / self.dst_sr as f64)
    }

    #[inline]
    fn sample_at(&self, idx: i64) -> (f32, f32) {
        if self.input_len == 0 {
            return (0.0, 0.0);
        }
        // Yalnızca parçanın gerçek kenarlarında sıkıştırılır.
        let abs = idx.clamp(0, self.input_len as i64 - 1) as u64;
        self.history[(abs - self.history_start) as usize]
    }

    fn render(&self, int_pos: u64, frac: f64) -> (f32, f32) {
        let half = Self::HALF_TAPS as i64;
        let center = int_pos as i64;
        let mut left = 0.0;
        let mut right = 0.0;
        let mut weight_sum = 0.0;

        for tap in (center - half + 1)..=(center + half) {
            let distance = (center - tap) as f64 + frac;
            let window_pos = distance / half as f64;
            if window_pos.abs() >= 1.0 {
                continue;
            }

            let scaled_distance = distance * self.cutoff;
            let sinc = if scaled_distance.abs() < f64::EPSILON {
                1.0
            } else {
                let x = std::f64::consts::PI * scaled_distance;
                x.sin() / x
            };
            let window = 0.42
                + 0.5 * (std::f64::consts::PI * window_pos).cos()
                + 0.08 * (2.0 * std::f64::consts::PI * window_pos).cos();
            let weight = self.cutoff * sinc * window;
            let sample = self.sample_at(tap);
            left += sample.0 as f64 * weight;
            right += sample.1 as f64 * weight;
            weight_sum += weight;
        }

        if weight_sum.abs() > f64::EPSILON {
            left /= weight_sum;
            right /= weight_sum;
        }
        (left as f32, right as f32)
    }

    /// Bir paket girişi ekler ve tüm filtre örnekleri hazır olan çıkışları `out`'a ekler.
    pub(crate) fn process(&mut self, input: &[(f32, f32)], out: &mut Vec<(f32, f32)>) {
        if self.is_passthrough() {
            out.extend_from_slice(input);
            self.input_len += input.len() as u64;
            self.next_out = self.input_len;
            return;
        }

        self.history.extend_from_slice(input);
        self.input_len += input.len() as u64;

        loop {
            let (int_pos, frac) = self.source_position(self.next_out);
            // En sağdaki filtre örneği (int_pos + HALF_TAPS) henüz gelmediyse bekle.
            if int_pos + Self::HALF_TAPS >= self.input_len {
                break;
            }
            out.push(self.render(int_pos, frac));
            self.next_out += 1;
        }

        // Sonraki çıkışın ihtiyaç duyacağı en eski örnekten önceki geçmişi at.
        let (next_int, _) = self.source_position(self.next_out);
        let keep_from = (next_int + 1)
            .saturating_sub(Self::HALF_TAPS)
            .min(self.input_len.saturating_sub(1));
        if keep_from > self.history_start {
            let drop = (keep_from - self.history_start) as usize;
            self.history.drain(..drop);
            self.history_start = keep_from;
        }
    }

    /// Parça sonunda ertelenmiş çıkışları üretir. Toplam çıkış uzunluğu
    /// `ceil(input_len * dst / src)` olur; yuvarlama paket başına değil, parça başına bir kez yapılır.
    pub(crate) fn flush(&mut self, out: &mut Vec<(f32, f32)>) {
        if self.is_passthrough() {
            return;
        }
        loop {
            let (int_pos, frac) = self.source_position(self.next_out);
            if int_pos >= self.input_len {
                break;
            }
            out.push(self.render(int_pos, frac));
            self.next_out += 1;
        }
    }
}

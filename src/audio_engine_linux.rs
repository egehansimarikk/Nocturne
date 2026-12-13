use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::output_recovery::{
    Action, DeviceTarget, Presence, StreamState, Supervisor, card_presence, pcm_card_id,
    resolve_device,
};
use biquad::{Biquad, Coefficients, DirectForm1, Q_BUTTERWORTH_F32, ToHertz, Type};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SampleRate, StreamConfig, SupportedStreamConfig};
use serde::{Deserialize, Serialize};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{
    CODEC_TYPE_FLAC, CODEC_TYPE_MP3, CODEC_TYPE_NULL, CodecParameters, DecoderOptions,
};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::audio_cache::{CachedTrack, PendingEntry};
use crate::output_format::OutputFormat;
use crate::progressive_stream::{self, CancelFn};
use crate::spatial_audio::{SpatialAudioController, SpatialDspEngine, SpatialMode};

const EQ_FREQS: [f32; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputShareMode {
    #[default]
    Shared,
    Exclusive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LinuxSampleRate {
    #[default]
    Auto,
    Hz44100,
    Hz48000,
    Hz88200,
    Hz96000,
    Hz176400,
    Hz192000,
}

impl LinuxSampleRate {
    pub const ALL: [Self; 7] = [
        Self::Auto,
        Self::Hz44100,
        Self::Hz48000,
        Self::Hz88200,
        Self::Hz96000,
        Self::Hz176400,
        Self::Hz192000,
    ];

    pub fn hz(self) -> Option<u32> {
        match self {
            Self::Auto => None,
            Self::Hz44100 => Some(44_100),
            Self::Hz48000 => Some(48_000),
            Self::Hz88200 => Some(88_200),
            Self::Hz96000 => Some(96_000),
            Self::Hz176400 => Some(176_400),
            Self::Hz192000 => Some(192_000),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Otomatik (Maks)",
            Self::Hz44100 => "44.1 kHz",
            Self::Hz48000 => "48 kHz",
            Self::Hz88200 => "88.2 kHz",
            Self::Hz96000 => "96 kHz",
            Self::Hz176400 => "176.4 kHz",
            Self::Hz192000 => "192 kHz",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LinuxBitDepth {
    #[default]
    Auto,
    Bit16,
    Bit24,
    Bit32,
}

impl LinuxBitDepth {
    pub const ALL: [Self; 4] = [Self::Auto, Self::Bit16, Self::Bit24, Self::Bit32];

    pub fn bits(self) -> Option<u16> {
        match self {
            Self::Auto => None,
            Self::Bit16 => Some(16),
            Self::Bit24 => Some(24),
            Self::Bit32 => Some(32),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Otomatik (24/32-bit)",
            Self::Bit16 => "16-bit",
            Self::Bit24 => "24-bit",
            Self::Bit32 => "32-bit Float",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioOutputDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

/// `/proc/asound/cards` içindeki bir ses kartı.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlsaCard {
    /// ALSA kart kimliği (`CARD=` değeri), ör. "PCH".
    pub id: String,
    /// Okunur ad, ör. "HDA Intel PCH".
    pub long_name: String,
    /// USB ses aygıtı mı (sürücü `USB-Audio`).
    pub usb: bool,
}

/// `/proc/asound/cards` metnini ayrıştırır. Biçim:
/// ` 0 [PCH            ]: HDA-Intel - HDA Intel PCH` (+ girintili ikinci satır).
pub fn parse_asound_cards(text: &str) -> Vec<AlsaCard> {
    text.lines()
        .filter_map(|line| {
            let open = line.find('[')?;
            let close = line[open..].find(']')? + open;
            // Kart satırı numarayla başlar; girintili açıklama satırları atlanır.
            if !line[..open].trim().chars().all(|c| c.is_ascii_digit())
                || line[..open].trim().is_empty()
            {
                return None;
            }
            let id = line[open + 1..close].trim().to_string();
            let rest = line[close + 1..].trim_start_matches(':').trim();
            let (driver, long_name) = rest.split_once(" - ").unwrap_or((rest, rest));
            Some(AlsaCard {
                id,
                long_name: long_name.trim().to_string(),
                usb: driver.trim().eq_ignore_ascii_case("USB-Audio"),
            })
        })
        .collect()
}

/// cpal bir aygıtı listelemek için açar; meşgul olanı (çaldığımız DAC ya da
/// PipeWire'ın tuttuğu kart) atlar. Kartı hâlâ takılı olan, daha önce görülmüş
/// PCM adları bu yüzden listede tutulur.
fn merge_device_names(known: &[String], fresh: &[String], cards: &[AlsaCard]) -> Vec<String> {
    let mut merged: Vec<String> = known
        .iter()
        .filter(|name| {
            fresh.contains(name)
                || pcm_card_id(name).is_some_and(|id| cards.iter().any(|card| card.id == id))
        })
        .cloned()
        .collect();
    for name in fresh {
        if !merged.contains(name) {
            merged.push(name.clone());
        }
    }
    merged
}

fn read_asound_cards() -> Option<Vec<AlsaCard>> {
    std::fs::read_to_string("/proc/asound/cards")
        .ok()
        .map(|text| parse_asound_cards(&text))
}

/// Takılı kart kimlikleri. Aygıt açmadan okunur; yoklama için yeterince hafiftir.
fn present_card_ids() -> Option<Vec<String>> {
    read_asound_cards().map(|cards| cards.into_iter().map(|card| card.id).collect())
}

/// Ham ALSA aygıt listesini kullanıcıya uygun hale getirir:
/// - Her kart için tek girdi: `front:` (hoparlör/kulaklık analog çıkışı),
///   yoksa `sysdefault:`; USB kartlarda son çare `plughw:CARD=X,DEV=0`.
///   Yalnızca HDMI/ham çıkışı olan kartlar (ör. ekran kartı HDMI sesi) gizlenir.
/// - Bluetooth (bluealsa) çıkışları korunur.
/// - hw:/plughw:/hdmi:/dmix:/iec958:/surround*: ve pipewire/pulse/default ile
///   eklenti takma adları (lavrate, speex, upmix…) gizlenir.
///
/// `id` gerçek ALSA PCM adı olarak kalır; aygıtı açan kod değişmez.
pub fn curate_output_devices(names: &[String], cards: &[AlsaCard]) -> Vec<AudioOutputDevice> {
    let mut card_order: Vec<&str> = Vec::new();
    for name in names {
        if let Some(card) = pcm_card_id(name)
            && !card_order.contains(&card)
        {
            card_order.push(card);
        }
    }

    let mut out = Vec::new();
    for card in card_order {
        let info = cards.iter().find(|c| c.id == card);
        let usb = info.is_some_and(|c| c.usb);
        let find = |prefix: &str| {
            names.iter().find(|n| {
                n.starts_with(prefix)
                    && pcm_card_id(n) == Some(card)
                    && (!n.contains("DEV=") || n.contains("DEV=0"))
            })
        };
        let pick = find("front:")
            .or_else(|| find("sysdefault:"))
            .or_else(|| if usb { find("plughw:") } else { None });
        if let Some(pcm) = pick {
            let base = info
                .map(|c| c.long_name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| card.to_string());
            out.push(AudioOutputDevice {
                id: pcm.clone(),
                name: if usb { format!("{base} (USB)") } else { base },
                is_default: false,
            });
        }
    }

    for name in names.iter().filter(|n| n.starts_with("bluealsa")) {
        let label = name
            .split_once("DEV=")
            .map(|(_, rest)| rest.split(',').next().unwrap_or(rest).to_string())
            .map(|addr| format!("Bluetooth ({addr})"))
            .unwrap_or_else(|| "Bluetooth".to_string());
        out.push(AudioOutputDevice {
            id: name.clone(),
            name: label,
            is_default: false,
        });
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDiagnostics {
    pub device_name: String,
    pub active_device_name: String,
    pub sample_rate: u32,
    pub bit_depth: u16,
    /// Ortak biçim etiketi (akış yoksa boş).
    pub format_label: String,
    pub channels: u16,
    pub badge: String,
    pub status_detail: String,
    pub active_mode: OutputShareMode,
    pub exclusive_verified: bool,
    pub eq_active: bool,
    /// Takılı ses kartları her değiştiğinde artar; arayüz aygıt listesini yeniler.
    pub device_generation: u64,
}

impl Default for AudioDiagnostics {
    /// Henüz akış açılmadı: hız, bit derinliği ve kanal sayısı 0 = bilinmiyor.
    fn default() -> Self {
        Self {
            device_name: "Varsayılan Çıkış Aygıtı".to_string(),
            active_device_name: "Varsayılan Çıkış Aygıtı".to_string(),
            sample_rate: 0,
            bit_depth: 0,
            format_label: String::new(),
            channels: 0,
            badge: "Ses çıkışı hazırlanıyor".to_string(),
            status_detail: "Ses çıkışı henüz açılmadı".to_string(),
            active_mode: OutputShareMode::Shared,
            exclusive_verified: false,
            eq_active: false,
            device_generation: 0,
        }
    }
}

/// cpal örnek biçiminin kap genişliği.
fn sample_format_bits(format: SampleFormat) -> u16 {
    (format.sample_size() * 8) as u16
}

fn sample_format_label(format: SampleFormat) -> String {
    let bits = sample_format_bits(format);
    OutputFormat {
        valid_bits: bits,
        container_bits: bits,
        float: matches!(format, SampleFormat::F32 | SampleFormat::F64),
    }
    .label()
}

/// Seçilen çıkış biçimi ile açılan akış arasındaki ilişki (ayarlar ekranı notu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputRequestStatus {
    /// Açık akış yok ya da istek aynen karşılandı.
    AsRequested,
    /// 24-bit istendi; cpal'de 24-bit biçim olmadığından 32-bit akış açıldı.
    CarriedIn32Bit,
    /// İstenen hız ya da biçim açılamadı.
    Unmet,
}

pub fn output_request_status(
    rate: LinuxSampleRate,
    bits: LinuxBitDepth,
    diag: &AudioDiagnostics,
) -> OutputRequestStatus {
    if diag.sample_rate == 0 {
        return OutputRequestStatus::AsRequested;
    }
    let rate_ok = rate.hz().is_none_or(|hz| hz == diag.sample_rate);
    let bits_ok = match bits {
        LinuxBitDepth::Auto => true,
        LinuxBitDepth::Bit16 => diag.bit_depth == 16,
        LinuxBitDepth::Bit24 => diag.bit_depth >= 24,
        LinuxBitDepth::Bit32 => diag.format_label == "32-bit float",
    };
    if !rate_ok || !bits_ok {
        OutputRequestStatus::Unmet
    } else if bits == LinuxBitDepth::Bit24 && diag.bit_depth == 32 {
        OutputRequestStatus::CarriedIn32Bit
    } else {
        OutputRequestStatus::AsRequested
    }
}

/// Aygıtın desteklediği bir yapılandırma aralığı.
#[derive(Debug, Clone, Copy)]
struct ConfigRange {
    format: SampleFormat,
    channels: u16,
    min_rate: u32,
    max_rate: u32,
}

/// Tercihe en uygun (hız, biçim, kanal) üçlüsü. İstenen hızın tam karşılanması bit
/// derinliğinden önce gelir. Uygun aday yoksa `None`.
fn pick_output_format(
    ranges: impl IntoIterator<Item = ConfigRange>,
    pref_sr: LinuxSampleRate,
    pref_bits: LinuxBitDepth,
) -> Option<(u32, SampleFormat, u16)> {
    let target_sr = pref_sr.hz().unwrap_or(192_000);
    let desired_bits = pref_bits.bits();
    let mut best = None;
    let mut best_score: i64 = -1;

    for range in ranges {
        let (min_sr, max_sr) = (range.min_rate, range.max_rate);
        let candidate_sr = target_sr.min(max_sr).max(min_sr);
        let channels = if range.channels >= 2 {
            2
        } else {
            range.channels.max(1)
        };
        let sr_match_bonus: i64 = match pref_sr.hz() {
            Some(exact) if candidate_sr == exact => 1_000_000,
            Some(exact) => -((candidate_sr as i64 - exact as i64).abs()),
            None => candidate_sr as i64,
        };
        let channel_bonus: i64 = if channels == 2 { 50_000 } else { 0 };
        let score = sr_match_bonus + format_score(range.format, desired_bits) + channel_bonus;

        if score > best_score {
            best_score = score;
            best = Some((candidate_sr, range.format, channels));
        }
    }
    best
}

/// Bit derinliği tercihine göre aday biçimin puanı. cpal 0.15'te 24-bit biçim yoktur;
/// "24-bit" tercihi 32-bit bir kap açar ve tanılama da bunu 32-bit olarak bildirir.
fn format_score(format: SampleFormat, desired_bits: Option<u16>) -> i64 {
    use SampleFormat::{F32, I16, I32, U16, U32};
    match (desired_bits, format) {
        (Some(16), I16) | (Some(24), I32) | (Some(32), F32) => 500_000,
        (Some(16), U16) | (Some(24), U32) | (Some(32), I32) => 490_000,
        (Some(24), F32) | (Some(32), U32) => 480_000,
        (Some(_), _) => 100_000,
        (None, F32) => 450_000,
        (None, I32 | U32) => 420_000,
        (None, I16) => 200_000,
        (None, _) => 150_000,
    }
}

/// Bu düzeyin altı hiç değişmez; üstü eğimi koruyarak 1.0'a yaklaşır.
const LIMITER_THRESHOLD: f32 = 0.9;

/// Belleksiz yumuşak sınırlayıcı (eşikte değer ve eğim süreklidir).
#[inline]
fn soft_limit(sample: f32) -> f32 {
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

#[derive(Debug, Clone, Default)]
pub struct PlaybackSnapshot {
    pub track_id: u64,
    pub is_playing: bool,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub volume: f32,
}

struct DspState {
    eq_enabled: bool,
    preamp_db: f32,
    gains_db: [f32; 10],
    filters_l: Vec<DirectForm1<f32>>,
    filters_r: Vec<DirectForm1<f32>>,
    spatial_engine: SpatialDspEngine,
    spatial_ctrl: SpatialAudioController,
    sample_rate: f32,
}

impl DspState {
    fn new(sample_rate: u32, spatial_ctrl: SpatialAudioController) -> Self {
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

    fn rebuild_filters(&mut self) {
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
    fn process_frame(&mut self, mut l: f32, mut r: f32) -> (f32, f32) {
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

/// Çalan parçanın, akışın kendisinden algılanan biçimi (rozet ve tanılama günlüğü için).
/// `None` = akış bu bilgiyi vermiyor; tahmini bir değer yazılmaz.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SourceInfo {
    codec: &'static str,
    bits: Option<u32>,
    sample_rate: Option<u32>,
}

const UNKNOWN: &str = "unknown";

impl SourceInfo {
    fn detect(params: &CodecParameters) -> Self {
        let codec = match params.codec {
            CODEC_TYPE_FLAC => "FLAC",
            CODEC_TYPE_MP3 => "MP3",
            _ => UNKNOWN,
        };
        Self {
            codec,
            bits: params.bits_per_sample.filter(|bits| *bits > 0),
            sample_rate: params.sample_rate.filter(|rate| *rate > 0),
        }
    }

    fn bits_label(&self) -> String {
        self.bits
            .map_or_else(|| UNKNOWN.to_string(), |bits| format!("{bits}-bit"))
    }
}

/// Tanılama günlüğü satırı. Yalnızca sayısal kimlikler ve sabit etiketler alır; akış
/// adresi ya da belirteç bu işleve hiç verilmez, Deezer'ın serbest metni de yazılmaz.
fn source_diagnostic_line(
    track_id: u64,
    source: &SourceInfo,
    used_fallback: Option<bool>,
    deezer_format: &str,
) -> String {
    let rate = source
        .sample_rate
        .map_or_else(|| UNKNOWN.to_string(), |rate| format!("{rate} Hz"));
    let fallback = match used_fallback {
        Some(true) => "yes",
        Some(false) => "no",
        None => UNKNOWN,
    };
    let label = match deezer_format {
        "FLAC" => "FLAC",
        "MP3_320" => "MP3_320",
        "MP3_128" => "MP3_128",
        _ => UNKNOWN,
    };
    format!(
        "[AudioEngine Linux] Kaynak teşhisi: track={track_id} codec={} bit_depth={} \
         sample_rate={rate} fallback={fallback} deezer_label={label}",
        source.codec,
        source.bits_label()
    )
}

struct RingBufferState {
    samples: VecDeque<f32>,
    /// Tampondaki örneklerin, `played_frames` ve `total_frames` değerlerinin hızı.
    /// Yalnızca bu kilit altında değişir; çıkış hızının tek doğruluk kaynağıdır.
    buffer_sample_rate: u32,
    active_track_id: u64,
    total_frames: u64,
    played_frames: u64,
    decoding_finished: bool,
    track_generation: u64,
    source: Option<SourceInfo>,
    /// Açık akışın örnek biçimi (akış yoksa `None`).
    output_format: Option<SampleFormat>,
    /// Akış çözümleniyor/indiriliyor; ses henüz hazır değil.
    loading: bool,
    /// Kullanıcının niyeti: parça hazır olduğunda duraklatılmış mı kalmalı.
    pause_requested: bool,
    /// Geçerli parça bir hatayla durdu; yeniden seçilene kadar çalınamaz.
    failed: bool,
    /// Kesintisiz geçiş için hazırlanan sıradaki parça.
    next: Option<StagedTrack>,
    /// Çalan ve hazırlanan parçaların çözücü kimlikleri bu sayaçtan gelir.
    last_generation: u64,
    /// Geri çağırmanın yaptığı, henüz okunmamış parça geçişi.
    transition: Option<TrackTransition>,
}

/// Sıradaki parçanın ayrı tamponu. Çalan parçanın tamponundan ayrı durduğundan
/// seek ya da iptal onu etkilemeden atabilir ya da koruyabilir. Örnekler her
/// zaman `buffer_sample_rate` hızındadır; hız değişirse tümü atılır.
struct StagedTrack {
    generation: u64,
    track_id: u64,
    samples: VecDeque<f32>,
    total_frames: u64,
    decoding_finished: bool,
    source: Option<SourceInfo>,
}

/// Sesin bir parçadan sıradakine geçtiği an.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackTransition {
    pub from_track_id: u64,
    pub to_track_id: u64,
}

/// Tek kilit altında okunan, kendi içinde tutarlı oynatma durumu.
#[derive(Debug, Clone, Default)]
pub struct PlaybackPoll {
    pub snapshot: PlaybackSnapshot,
    /// Son yoklamadan beri sıradaki parçaya geçildiyse.
    pub transition: Option<TrackTransition>,
    /// Hazırlanmakta olan parça.
    pub staged_track_id: Option<u64>,
    /// Çalan parça yüklü ve hatasız: sıradaki hazırlanabilir.
    pub ready_for_next: bool,
}

impl RingBufferState {
    fn new(output_sr: u32) -> Self {
        Self {
            samples: VecDeque::with_capacity(output_sr as usize * 2 * 10),
            buffer_sample_rate: output_sr,
            active_track_id: 0,
            total_frames: 0,
            played_frames: 0,
            decoding_finished: true,
            track_generation: 0,
            source: None,
            output_format: None,
            loading: false,
            pause_requested: false,
            failed: false,
            next: None,
            last_generation: 0,
            transition: None,
        }
    }

    fn new_generation(&mut self) -> u64 {
        self.last_generation += 1;
        self.last_generation
    }

    /// Bu çözücünün parçası hâlâ çalınıyor ya da hazırlanıyor mu.
    fn owns(&self, generation: u64) -> bool {
        self.track_generation == generation || self.is_staged(generation)
    }

    /// Bu çözücünün tamponundaki örnek sayısı; parçası artık yoksa `None`.
    fn buffered_len(&self, generation: u64) -> Option<usize> {
        if self.track_generation == generation {
            return Some(self.samples.len());
        }
        self.next
            .as_ref()
            .filter(|next| next.generation == generation)
            .map(|next| next.samples.len())
    }

    fn is_staged(&self, generation: u64) -> bool {
        self.next
            .as_ref()
            .is_some_and(|next| next.generation == generation)
    }

    /// Sıradaki parça için boş bir tampon açar; çalan parça yoksa `None`.
    fn stage(&mut self, track_id: u64, fallback_duration_sec: f64) -> Option<u64> {
        if self.loading || self.failed || self.active_track_id == 0 {
            return None;
        }
        let generation = self.new_generation();
        let rate = self.buffer_sample_rate.max(1) as f64;
        self.next = Some(StagedTrack {
            generation,
            track_id,
            samples: VecDeque::new(),
            total_frames: (fallback_duration_sec.max(0.0) * rate) as u64,
            decoding_finished: false,
            source: None,
        });
        Some(generation)
    }

    /// Çözücünün okuduğu kaynak bilgisini kendi parçasına yazar ve
    /// `(kaynak hızı, çıkış hızı)` döndürür. Parça artık yoksa `None`.
    fn set_source(
        &mut self,
        generation: u64,
        source: SourceInfo,
        total_src_frames: u64,
    ) -> Option<(u32, u32)> {
        let out_sr = self.buffer_sample_rate.max(1);
        // Hız bildirilmemişse yalnızca yeniden örnekleme için çıkış hızı varsayılır.
        let src_sr = source.sample_rate.unwrap_or(out_sr);
        let total =
            (total_src_frames > 0).then(|| rescale_frames(total_src_frames, src_sr, out_sr));
        let (total_slot, source_slot) = if self.track_generation == generation {
            (&mut self.total_frames, &mut self.source)
        } else {
            let next = self.next.as_mut().filter(|n| n.generation == generation)?;
            (&mut next.total_frames, &mut next.source)
        };
        if let Some(total) = total {
            *total_slot = total;
        }
        *source_slot = Some(source);
        Some((src_sr, out_sr))
    }

    /// Hazırlanan parça başarısız oldu; çalan parça etkilenmez.
    fn drop_staged(&mut self, generation: u64) -> bool {
        let staged = self.is_staged(generation);
        if staged {
            self.next = None;
        }
        staged
    }

    fn pop_current(&mut self) -> Option<(f32, f32)> {
        if self.samples.len() < 2 {
            return None;
        }
        let frame = (self.samples.pop_front()?, self.samples.pop_front()?);
        self.played_frames += 1;
        Some(frame)
    }

    /// Çalınacak sıradaki kare. Çalan parça tamamen tükendiyse ve sıradaki
    /// hazırsa **aynı karede** ona geçer; araya sessizlik girmez. `None`, çalınacak
    /// ses olmadığını bildirir.
    fn next_frame(&mut self, seek_pending: bool) -> Option<(f32, f32)> {
        if let Some(frame) = self.pop_current() {
            return Some(frame);
        }
        if !self.decoding_finished || seek_pending || !self.promote_staged() {
            return None;
        }
        self.pop_current()
    }

    fn promote_staged(&mut self) -> bool {
        // Henüz sesi olmayan parçaya geçilmez; parça sonu olağan yoldan işlenir.
        if !self.next.as_ref().is_some_and(|n| n.samples.len() >= 2) {
            return false;
        }
        let Some(next) = self.next.take() else {
            return false;
        };
        self.transition = Some(TrackTransition {
            from_track_id: self.active_track_id,
            to_track_id: next.track_id,
        });
        self.active_track_id = next.track_id;
        self.samples = next.samples;
        self.total_frames = next.total_frames;
        self.played_frames = 0;
        self.decoding_finished = next.decoding_finished;
        self.source = next.source;
        // Eski parçanın çözücüsü bundan sonra kendini geçersiz görür.
        self.track_generation = next.generation;
        true
    }

    /// Tamponu boşaltır ve eski çözücüyü geçersizleştirir. Duraklatma niyetine dokunmaz.
    fn discard_track(&mut self, is_playing: &AtomicBool) {
        is_playing.store(false, Ordering::SeqCst);
        self.samples.clear();
        self.played_frames = 0;
        self.decoding_finished = true;
        self.loading = false;
        self.failed = false;
        self.next = None;
        self.transition = None;
        self.track_generation = self.new_generation();
    }

    fn set_paused(&mut self, paused: bool, is_playing: &AtomicBool) {
        self.pause_requested = paused;
        if !self.loading && !self.failed {
            is_playing.store(!paused, Ordering::SeqCst);
        }
    }

    /// Çalıyor görünen durumu tersine çevirir; yeni durumu döndürür.
    fn toggle_pause(&mut self, is_playing: &AtomicBool) -> bool {
        if self.failed {
            return false;
        }
        let playing = self.reports_playing(is_playing);
        self.set_paused(playing, is_playing);
        !playing
    }

    /// Yükleme sırasında arayüze kullanıcının niyeti bildirilir; böylece oynat/duraklat
    /// düğmesi, basıldığında ne olacağıyla tutarlı kalır.
    fn reports_playing(&self, is_playing: &AtomicBool) -> bool {
        if self.loading {
            !self.pause_requested
        } else {
            is_playing.load(Ordering::SeqCst)
        }
    }

    /// Çözücü hazır: kullanıcı yükleme sırasında duraklattıysa duraklatılmış kalır.
    fn finish_loading(&mut self, is_playing: &AtomicBool) {
        self.loading = false;
        is_playing.store(!self.pause_requested, Ordering::SeqCst);
    }

    /// Akış adresi hiç gelmeden yükleme başarısız oldu. Yalnızca hâlâ o parça
    /// bekleniyorsa uygulanır.
    fn fail_pending_load(&mut self, track_id: u64, is_playing: &AtomicBool) -> bool {
        if !self.loading || self.active_track_id != track_id {
            return false;
        }
        self.fail_track(self.track_generation, is_playing)
    }

    /// Parçayı hata durumuna alır. `decoding_finished` bilerek `false` kalır ki boşalan
    /// tampon "parça bitti" sayılıp sıradakine geçilmesin. Parça artık güncel değilse
    /// `false` döner (eski bir çözücünün hatası bildirilmemeli).
    fn fail_track(&mut self, generation: u64, is_playing: &AtomicBool) -> bool {
        if self.track_generation != generation {
            return false;
        }
        is_playing.store(false, Ordering::SeqCst);
        self.samples.clear();
        self.next = None;
        self.decoding_finished = false;
        self.loading = false;
        self.failed = true;
        true
    }
}

/// Açık olan cpal akışının aygıtı ve biçimi.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveOutput {
    device_name: String,
    config: StreamConfig,
    sample_format: SampleFormat,
}

#[derive(Default)]
struct OutputSlot {
    stream: Option<cpal::Stream>,
    /// `stream` alanındaki akışın dönemi.
    epoch: u64,
    active: Option<ActiveOutput>,
    epoch_counter: u64,
    /// Açık akış kurulurken kullanılan hız ve bit derinliği tercihi.
    format_request: Option<(LinuxSampleRate, LinuxBitDepth)>,
    /// `stream` kapatılmak istendiğinde işaretlenir (bkz. `CLOSING_ERROR_LIMIT`).
    closing: Arc<AtomicBool>,
}

struct OpenedStream {
    stream: cpal::Stream,
    epoch: u64,
    closing: Arc<AtomicBool>,
}

/// Uygulamaya iletilen motor hatası. Parçayla ilgisizse `track_id` 0'dır.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioEngineError {
    pub track_id: u64,
    pub message: String,
}

type ErrorCallback = Box<dyn Fn(AudioEngineError) + Send + Sync>;

/// Çözücü ve cpal iş parçacıklarından da kullanılabilen hata bildiricisi.
#[derive(Clone, Default)]
struct ErrorReporter(Arc<Mutex<Option<ErrorCallback>>>);

impl ErrorReporter {
    fn report(&self, track_id: u64, message: String) {
        eprintln!("[AudioEngine Linux] {message}");
        if let Ok(guard) = self.0.lock()
            && let Some(cb) = guard.as_ref()
        {
            cb(AudioEngineError { track_id, message });
        }
    }

    fn set(&self, callback: ErrorCallback) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = Some(callback);
        }
    }
}

/// Arada tek bir başarılı veri geri çağırması olmadan bu kadar hata gelirse akış ölü sayılır.
const MAX_CONSECUTIVE_STREAM_ERRORS: u32 = 20;
/// cpal'in ALSA döngüsü hatadan hemen sonra yeniden dener; işlemciyi tüketmesin.
const STREAM_ERROR_BACKOFF: Duration = Duration::from_millis(10);
const STREAM_CLOSE_TIMEOUT: Duration = Duration::from_millis(750);
/// cpal 0.15'te ALSA yazma hatası (ör. çıkarılan USB DAC), kapatma isteğine hiç
/// bakmayan bir döngüde yinelenir. Kapatılan akış bu kadar hata daha üretirse iş
/// parçacığı sonlandırılır; yoksa PCM açık kalır ve yeniden takılan aygıt başka
/// bir kart adı alabilir. Süre `STREAM_CLOSE_TIMEOUT`'tan kısadır.
const CLOSING_ERROR_LIMIT: u32 = 40;
/// Bu süre boyunca veri istemeyen akış, hata bildirmese de ölü sayılır. Akış
/// duraklatmada da sessizlik yazdığından sağlıklıyken hiç susmaz.
const STREAM_STALL_TIMEOUT: Duration = Duration::from_secs(3);

fn stream_error_is_fatal(err: &cpal::StreamError, consecutive: u32) -> bool {
    matches!(err, cpal::StreamError::DeviceNotAvailable)
        || consecutive >= MAX_CONSECUTIVE_STREAM_ERRORS
}

struct RetiredStream(cpal::Stream);

// SAFETY: akış yalnızca bırakılmak üzere taşınır; başka hiçbir yerden erişilmez.
unsafe impl Send for RetiredStream {}

impl RetiredStream {
    fn close(self) {
        let _ = self.0.pause();
        // İş parçacığı `CLOSING_ERROR_LIMIT` ile sonlandırıldıysa cpal'in `Drop`'u
        // panikler; akışın alanları (PCM dahil) yine de bırakılır.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.0)));
    }
}

pub struct AudioEngine {
    dsp: Arc<Mutex<DspState>>,
    spatial_ctrl: SpatialAudioController,
    ring: Arc<Mutex<RingBufferState>>,
    diagnostics: Arc<Mutex<AudioDiagnostics>>,
    diagnostics_revision: Arc<AtomicU64>,
    is_playing: Arc<AtomicBool>,
    stop_signal: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU32>,
    seek_target_ms: Arc<AtomicU64>,
    has_seek: Arc<AtomicBool>,
    on_track_ended: Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>,
    errors: ErrorReporter,
    /// Ölümcül hata veren akışın dönemi (0 = yok); `service_output` onu kapatır.
    failed_stream_epoch: Arc<AtomicU64>,
    output_sample_rate: Arc<AtomicU32>,
    share_mode: Mutex<OutputShareMode>,
    selected_device: Mutex<Option<String>>,
    /// Tak-çıkar kurtarma durumu. `output` kilidinden önce alınır.
    recovery: Mutex<Supervisor>,
    /// Ses geri çağırmasının son çalışması (`started_at`'ten beri ms).
    heartbeat_ms: Arc<AtomicU64>,
    started_at: Instant,
    preferred_sample_rate: Mutex<LinuxSampleRate>,
    preferred_bit_depth: Mutex<LinuxBitDepth>,
    /// Akışı ve etkin biçimi tutar; yeniden kurulumlar bu kilitle sıraya girer.
    output: Mutex<OutputSlot>,
    /// Halka tampondan okumaya yetkili akışın dönemi (0 = hiçbiri). Doğrulanmamış
    /// ya da kapatılmakta olan bir akışın geri çağırması tampona dokunmaz.
    active_stream_epoch: Arc<AtomicU64>,
}

unsafe impl Send for AudioEngine {}
unsafe impl Sync for AudioEngine {}

impl AudioEngine {
    pub fn start(
        mode: OutputShareMode,
        eq_enabled: bool,
        eq_bands: [f32; 10],
        eq_preamp_db: f32,
        preferred_device: Option<String>,
    ) -> Arc<Self> {
        let spatial_ctrl = SpatialAudioController::new(false, SpatialMode::Off);
        let dsp = Arc::new(Mutex::new(DspState::new(192_000, spatial_ctrl.clone())));
        let ring = Arc::new(Mutex::new(RingBufferState::new(192_000)));
        let diagnostics = Arc::new(Mutex::new(AudioDiagnostics::default()));
        let diagnostics_revision = Arc::new(AtomicU64::new(0));
        let is_playing = Arc::new(AtomicBool::new(false));
        let stop_signal = Arc::new(AtomicBool::new(false));
        let volume_bits = Arc::new(AtomicU32::new(1.0_f32.to_bits()));
        let seek_target_ms = Arc::new(AtomicU64::new(0));
        let has_seek = Arc::new(AtomicBool::new(false));
        let on_track_ended = Arc::new(Mutex::new(None));
        let output_sample_rate = Arc::new(AtomicU32::new(192_000));

        let engine = Arc::new(Self {
            dsp,
            spatial_ctrl,
            ring,
            diagnostics,
            diagnostics_revision,
            is_playing,
            stop_signal,
            volume_bits,
            seek_target_ms,
            has_seek,
            on_track_ended,
            errors: ErrorReporter::default(),
            failed_stream_epoch: Arc::new(AtomicU64::new(0)),
            output_sample_rate,
            share_mode: Mutex::new(mode),
            selected_device: Mutex::new(preferred_device),
            recovery: Mutex::new(Supervisor::default()),
            heartbeat_ms: Arc::new(AtomicU64::new(0)),
            started_at: Instant::now(),
            preferred_sample_rate: Mutex::new(LinuxSampleRate::Auto),
            preferred_bit_depth: Mutex::new(LinuxBitDepth::Auto),
            output: Mutex::new(OutputSlot::default()),
            active_stream_epoch: Arc::new(AtomicU64::new(0)),
        });

        engine.set_eq(eq_enabled, eq_bands, eq_preamp_db);
        if let Err(err) = engine.rebuild_current_stream() {
            engine.report_error(format!("İlk ses akışı başlatılamadı: {err}"));
        }

        engine
    }

    fn report_error(&self, message: String) {
        self.errors.report(0, message);
    }

    pub fn set_on_error<F>(&self, callback: F)
    where
        F: Fn(AudioEngineError) + Send + Sync + 'static,
    {
        self.errors.set(Box::new(callback));
    }

    fn compose_badge(source: Option<&SourceInfo>, out_sr: u32, out_format: &str) -> String {
        let out_khz = Self::format_khz(out_sr);
        match source {
            Some(src) => format!(
                "{} • {} / {} → {out_format} / {out_khz}",
                src.codec,
                src.bits_label(),
                src.sample_rate
                    .map_or_else(|| UNKNOWN.to_string(), Self::format_khz)
            ),
            None => format!("{out_format} / {out_khz}"),
        }
    }

    fn format_khz(sample_rate: u32) -> String {
        if sample_rate % 1000 == 0 {
            format!("{} kHz", sample_rate / 1000)
        } else {
            format!("{:.1} kHz", sample_rate as f32 / 1000.0)
        }
    }

    fn select_best_output_config(
        device: &cpal::Device,
        default_cfg: &SupportedStreamConfig,
        pref_sr: LinuxSampleRate,
        pref_bits: LinuxBitDepth,
    ) -> (StreamConfig, SampleFormat) {
        let ranges: Vec<ConfigRange> = device
            .supported_output_configs()
            .map(|ranges| {
                ranges
                    .map(|range| ConfigRange {
                        format: range.sample_format(),
                        channels: range.channels(),
                        min_rate: range.min_sample_rate().0,
                        max_rate: range.max_sample_rate().0,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (chosen_sr, chosen_format, chosen_channels) =
            pick_output_format(ranges, pref_sr, pref_bits).unwrap_or((
                default_cfg.sample_rate().0,
                default_cfg.sample_format(),
                default_cfg.channels(),
            ));

        let stream_cfg = StreamConfig {
            channels: chosen_channels,
            sample_rate: SampleRate(chosen_sr),
            buffer_size: cpal::BufferSize::Default,
        };

        (stream_cfg, chosen_format)
    }

    fn selected_device_name(&self) -> Option<String> {
        self.selected_device.lock().ok().and_then(|d| d.clone())
    }

    /// Seçili aygıtı, takılı değilse ya da açılamıyorsa sistem varsayılanını açar.
    fn rebuild_current_stream(&self) -> Result<(), String> {
        let preferred = self.selected_device_name();
        let cards = present_card_ids();
        let presence = preferred.as_deref().map_or(Presence::Unknown, |name| {
            card_presence(name, cards.as_deref())
        });
        match resolve_device(preferred.as_deref(), presence) {
            DeviceTarget::Preferred(name) => {
                let Err(error) = self.rebuild_with(Some(name), false) else {
                    return Ok(());
                };
                // Yalnızca yeni biçim açılamadıysa aygıtın önceki akışı geri
                // yüklenmiştir; o durumda varsayılana geçilmez.
                if self.is_streaming_to(name) {
                    return Err(error);
                }
                eprintln!("[AudioEngine Linux] {name} açılamadı: {error}");
                self.rebuild_with(None, true)
            }
            DeviceTarget::Default => self.rebuild_with(None, true),
        }
    }

    fn is_streaming_to(&self, name: &str) -> bool {
        self.output.lock().is_ok_and(|slot| {
            slot.stream.is_some()
                && self.failed_stream_epoch.load(Ordering::SeqCst) != slot.epoch
                && slot.active.as_ref().is_some_and(|a| a.device_name == name)
        })
    }

    /// `device == None` sistem varsayılanıdır. `fallback` kapalıyken adı verilen
    /// aygıt bulunamazsa açık akışa dokunulmadan hata döner.
    fn rebuild_with(&self, device: Option<&str>, fallback: bool) -> Result<(), String> {
        let mode = self
            .share_mode
            .lock()
            .map(|m| *m)
            .unwrap_or(OutputShareMode::Shared);
        let pref_sr = self
            .preferred_sample_rate
            .lock()
            .map(|s| *s)
            .unwrap_or(LinuxSampleRate::Auto);
        let pref_bits = self
            .preferred_bit_depth
            .lock()
            .map(|b| *b)
            .unwrap_or(LinuxBitDepth::Auto);

        self.rebuild_stream(mode, device, fallback, pref_sr, pref_bits)
    }

    fn rebuild_stream(
        &self,
        mode: OutputShareMode,
        wanted: Option<&str>,
        fallback: bool,
        pref_sr: LinuxSampleRate,
        pref_bits: LinuxBitDepth,
    ) -> Result<(), String> {
        // Yeniden kurulumları sıraya sokar. Ses geri çağırması bu kilidi hiç kullanmaz.
        let mut slot = self
            .output
            .lock()
            .map_err(|_| "Ses çıkışı durumu kilitlenemedi".to_string())?;

        let healthy =
            slot.stream.is_some() && self.failed_stream_epoch.load(Ordering::SeqCst) != slot.epoch;
        let holds_wanted = slot.stream.is_some()
            && wanted.is_some()
            && slot.active.as_ref().map(|a| a.device_name.as_str()) == wanted;
        if holds_wanted && wanted.and_then(pcm_card_id).is_some() {
            if healthy
                && slot.format_request == Some((pref_sr, pref_bits))
                && let Some(active) = &slot.active
            {
                self.publish_output_diagnostics(active, mode);
                return Ok(());
            }
            // Açık tuttuğumuz donanım PCM'i listede görünmez; önce bırakılmalı.
            Self::close_stream(&mut slot);
        }

        // Buraya kadar olan hatalarda eski akış hiç kapatılmadan çalmaya devam eder.
        let host = cpal::default_host();
        let device = Self::find_output_device(&host, wanted, fallback)
            .ok_or_else(|| "Linux ses çıkış aygıtı bulunamadı".to_string())?;
        let device_name = device
            .name()
            .unwrap_or_else(|_| "PipeWire / ALSA".to_string());
        let default_supported = device
            .default_output_config()
            .map_err(|e| format!("Varsayılan ses yapılandırması alınamadı: {e}"))?;
        let (config, sample_format) =
            Self::select_best_output_config(&device, &default_supported, pref_sr, pref_bits);
        let target = ActiveOutput {
            device_name,
            config,
            sample_format,
        };

        if healthy && slot.stream.is_some() && slot.active.as_ref() == Some(&target) {
            // Aygıt ve biçim aynı: akışı yeniden açmak yalnızca boşluk yaratır.
            slot.format_request = Some((pref_sr, pref_bits));
            self.publish_output_diagnostics(&target, mode);
            return Ok(());
        }

        // Doğrudan ALSA donanım aygıtları aynı anda tek akışa izin verir (EBUSY);
        // yenisini açmadan önce eskisini temiz biçimde kapat.
        Self::close_stream(&mut slot);
        let previous_request = slot.format_request;

        let open_err = match self.open_stream(&mut slot, &device, &target) {
            Ok(opened) => {
                slot.format_request = Some((pref_sr, pref_bits));
                self.commit_output(&mut slot, opened, target, mode);
                return Ok(());
            }
            Err(err) => err,
        };

        // Yeni akış açılamadı: çalışan son yapılandırmayı geri yüklemeyi dene.
        if let Some(prev) = slot.active.clone()
            && let Some(prev_device) =
                Self::find_output_device(&host, Some(&prev.device_name), false)
        {
            match self.open_stream(&mut slot, &prev_device, &prev) {
                Ok(opened) => {
                    let restored_sr = prev.config.sample_rate.0;
                    slot.format_request = previous_request;
                    self.commit_output(&mut slot, opened, prev, mode);
                    return Err(format!(
                        "{open_err}; önceki çıkış ({} Hz) geri yüklendi",
                        restored_sr
                    ));
                }
                Err(restore_err) => {
                    eprintln!("[AudioEngine Linux] Önceki çıkış geri yüklenemedi: {restore_err}");
                }
            }
        }

        slot.active = None;
        self.active_stream_epoch.store(0, Ordering::Release);
        self.publish_output_failure(&open_err);
        Err(open_err)
    }

    fn find_output_device(
        host: &cpal::Host,
        name: Option<&str>,
        fallback_to_default: bool,
    ) -> Option<cpal::Device> {
        let Some(name) = name else {
            return host.default_output_device();
        };
        let matches = |d: &cpal::Device| d.name().map(|n| n == name).unwrap_or(false);
        host.output_devices()
            .ok()
            .and_then(|mut devs| devs.find(|d| matches(d)))
            .or_else(|| host.default_output_device().filter(|d| matches(d)))
            .or_else(|| {
                if fallback_to_default {
                    host.default_output_device()
                } else {
                    None
                }
            })
    }

    /// Akışı yardımcı iş parçacığında kapatır ve kısa süre bekler. cpal 0.15'in ALSA
    /// `Drop`'u iş parçacığını bekler; kaybolan bir aygıtta yazma döngüsü hiç çıkmayabilir
    /// ve bu, çağıranı (arayüzü) dondurmamalı.
    fn close_stream(slot: &mut OutputSlot) {
        let Some(stream) = slot.stream.take() else {
            return;
        };
        slot.closing.store(true, Ordering::SeqCst);
        let retired = RetiredStream(stream);
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        thread::spawn(move || {
            retired.close();
            let _ = done_tx.send(());
        });
        if done_rx.recv_timeout(STREAM_CLOSE_TIMEOUT).is_err() {
            eprintln!("[AudioEngine Linux] Eski ses akışı zamanında kapanmadı.");
        }
    }

    /// Köprü döngüsünden düzenli çağrılır: ölen akışı kapatır, gerekirse yeni
    /// akış açar ve tercih edilen aygıt geri gelince ona döner. Kararlar
    /// [`Supervisor`] içindedir. Parça konumu, çalma/duraklatma durumu, ses
    /// düzeyi, EQ ve uzamsal ayarlar akıştan bağımsız olduğundan korunur.
    /// (cpal hata geri çağırması kendi akışını kapatamaz.)
    pub fn service_output(&self) {
        let Ok(mut recovery) = self.recovery.try_lock() else {
            return;
        };
        let now = Instant::now();
        if recovery.poll_due(now)
            && recovery.update_cards(now, present_card_ids())
            && let Ok(mut diag) = self.diagnostics.lock()
        {
            diag.device_generation += 1;
            self.diagnostics_revision.fetch_add(1, Ordering::Release);
        }

        let preferred = self.selected_device_name();
        let stream = {
            let Ok(mut slot) = self.output.try_lock() else {
                return;
            };
            if slot.stream.is_some()
                && let Some(reason) = self.stream_loss_reason(&slot, recovery.cards())
            {
                eprintln!("[AudioEngine Linux] Ses çıkışı yeniden kurulacak: {reason}");
                Self::close_stream(&mut slot);
                // Ölen aygıta "önceki çıkış" olarak geri dönülmez.
                slot.active = None;
                self.active_stream_epoch.store(0, Ordering::Release);
                self.publish_output_failure(reason);
                recovery.stream_lost(now);
            }
            match &slot.active {
                Some(active) if slot.stream.is_some() => StreamState::Open {
                    on_preferred: preferred.as_deref() == Some(active.device_name.as_str()),
                },
                _ => StreamState::Closed,
            }
        };

        let presence = preferred
            .as_deref()
            .map(|name| card_presence(name, recovery.cards()));
        match recovery.next_action(now, stream, presence) {
            Action::Wait => {}
            Action::Reopen => {
                let result = self.rebuild_current_stream();
                if let Err(error) = &result {
                    eprintln!("[AudioEngine Linux] Ses çıkışı açılamadı: {error}");
                }
                if recovery.reopen_finished(Instant::now(), result.is_ok()) {
                    self.report_error(NO_OUTPUT_MESSAGE.to_string());
                }
            }
            Action::SwitchToPreferred => {
                let switched = self.rebuild_with(preferred.as_deref(), false).is_ok();
                recovery.switch_finished(Instant::now(), switched);
            }
            Action::ReleaseFallback => {
                eprintln!(
                    "[AudioEngine Linux] Seçili aygıt meşgul; boşalması için yedek akış kapatılıyor."
                );
                if let Ok(mut slot) = self.output.lock() {
                    Self::close_stream(&mut slot);
                    slot.active = None;
                    self.active_stream_epoch.store(0, Ordering::Release);
                    self.publish_output_failure("Seçili aygıtın boşalması bekleniyor");
                }
            }
            Action::ReclaimPreferred => {
                let opened = self.rebuild_with(preferred.as_deref(), false).is_ok();
                recovery.reclaim_finished(opened);
            }
        }
    }

    /// Açık akışın neden ölü sayılması gerektiği; sağlıklıysa `None`.
    fn stream_loss_reason(
        &self,
        slot: &OutputSlot,
        cards: Option<&[String]>,
    ) -> Option<&'static str> {
        if self.failed_stream_epoch.load(Ordering::SeqCst) == slot.epoch {
            return Some("Ses aygıtı yanıt vermiyor");
        }
        let active = slot.active.as_ref()?;
        // Önbellekteki liste, az önce takılıp seçilen bir kartı henüz içermeyebilir.
        if card_presence(&active.device_name, cards) == Presence::Absent
            && card_presence(&active.device_name, present_card_ids().as_deref()) == Presence::Absent
        {
            return Some("Ses aygıtı çıkarıldı");
        }
        let silent_ms = (self.started_at.elapsed().as_millis() as u64)
            .saturating_sub(self.heartbeat_ms.load(Ordering::Relaxed));
        (silent_ms > STREAM_STALL_TIMEOUT.as_millis() as u64).then_some("Ses akışı veri istemiyor")
    }

    /// Akışı kurar ve başlatır. Dönemi henüz etkin olmadığından geri çağırması
    /// `commit_output` çağrılana kadar yalnızca sessizlik üretir.
    fn open_stream(
        &self,
        slot: &mut OutputSlot,
        device: &cpal::Device,
        target: &ActiveOutput,
    ) -> Result<OpenedStream, String> {
        slot.epoch_counter += 1;
        let epoch = slot.epoch_counter;
        let config = &target.config;
        let channels = config.channels as usize;
        let closing = Arc::new(AtomicBool::new(false));
        let stream = match target.sample_format {
            SampleFormat::I8 => {
                self.build_typed_stream::<i8>(device, config, channels, epoch, &closing)?
            }
            SampleFormat::I16 => {
                self.build_typed_stream::<i16>(device, config, channels, epoch, &closing)?
            }
            SampleFormat::I32 => {
                self.build_typed_stream::<i32>(device, config, channels, epoch, &closing)?
            }
            SampleFormat::I64 => {
                self.build_typed_stream::<i64>(device, config, channels, epoch, &closing)?
            }
            SampleFormat::U8 => {
                self.build_typed_stream::<u8>(device, config, channels, epoch, &closing)?
            }
            SampleFormat::U16 => {
                self.build_typed_stream::<u16>(device, config, channels, epoch, &closing)?
            }
            SampleFormat::U32 => {
                self.build_typed_stream::<u32>(device, config, channels, epoch, &closing)?
            }
            SampleFormat::U64 => {
                self.build_typed_stream::<u64>(device, config, channels, epoch, &closing)?
            }
            SampleFormat::F32 => {
                self.build_typed_stream::<f32>(device, config, channels, epoch, &closing)?
            }
            SampleFormat::F64 => {
                self.build_typed_stream::<f64>(device, config, channels, epoch, &closing)?
            }
            other => return Err(format!("Desteklenmeyen örnek biçimi: {other}")),
        };
        stream
            .play()
            .map_err(|e| format!("Ses akışı başlatılamadı: {e}"))?;
        Ok(OpenedStream {
            stream,
            epoch,
            closing,
        })
    }

    /// Doğrulanmış akışı etkinleştirir; hız, DSP ve tanılama ancak burada güncellenir.
    fn commit_output(
        &self,
        slot: &mut OutputSlot,
        opened: OpenedStream,
        target: ActiveOutput,
        mode: OutputShareMode,
    ) {
        let new_sr = target.config.sample_rate.0;

        if let Ok(mut rb) = self.ring.lock() {
            retarget_ring(&mut rb, new_sr, &self.has_seek, &self.seek_target_ms);
            rb.output_format = Some(target.sample_format);
            self.output_sample_rate.store(new_sr, Ordering::SeqCst);
        }

        if let Ok(mut dsp) = self.dsp.lock()
            && dsp.sample_rate != new_sr as f32
        {
            dsp.sample_rate = new_sr as f32;
            dsp.spatial_engine.set_sample_rate(new_sr);
            dsp.rebuild_filters();
        }

        self.publish_output_diagnostics(&target, mode);
        self.heartbeat_ms.store(
            self.started_at.elapsed().as_millis() as u64,
            Ordering::Relaxed,
        );
        self.active_stream_epoch
            .store(opened.epoch, Ordering::Release);
        slot.closing = opened.closing;
        slot.stream = Some(opened.stream);
        slot.epoch = opened.epoch;
        slot.active = Some(target);
    }

    fn publish_output_diagnostics(&self, target: &ActiveOutput, mode: OutputShareMode) {
        let source = self.ring.lock().ok().and_then(|rb| rb.source);
        let eq_active = self.dsp.lock().map(|d| d.eq_enabled).unwrap_or(false);
        let sample_rate = target.config.sample_rate.0;
        let channels = target.config.channels;
        let bits = sample_format_bits(target.sample_format);
        let format_label = sample_format_label(target.sample_format);
        // Linux'ta ayrı bir özel (exclusive) yol yok; her iki mod da aynı akışı açar.
        let mode_label = match mode {
            OutputShareMode::Shared => "Paylaşımlı akış",
            OutputShareMode::Exclusive => "Özel mod uygulanmıyor, paylaşımlı akış",
        };

        if let Ok(mut diag) = self.diagnostics.lock() {
            diag.device_name = target.device_name.clone();
            diag.active_device_name = target.device_name.clone();
            diag.sample_rate = sample_rate;
            diag.bit_depth = bits;
            diag.format_label = format_label.clone();
            diag.channels = channels;
            diag.badge = Self::compose_badge(source.as_ref(), sample_rate, &format_label);
            diag.status_detail =
                format!("{mode_label} • {sample_rate} Hz / {format_label} • {channels} kanal");
            diag.active_mode = mode;
            diag.exclusive_verified = false;
            diag.eq_active = eq_active;
            self.diagnostics_revision.fetch_add(1, Ordering::Release);
        }
    }

    fn publish_output_failure(&self, message: &str) {
        if let Ok(mut diag) = self.diagnostics.lock() {
            // Açık akış yok: artık kullanılmayan aygıtın adı gösterilmez.
            diag.device_name = "—".to_string();
            diag.active_device_name = "—".to_string();
            diag.sample_rate = 0;
            diag.bit_depth = 0;
            diag.format_label = String::new();
            diag.channels = 0;
            diag.badge = "Ses çıkışı yok".to_string();
            diag.status_detail = format!("Ses çıkışı açılamadı: {message}");
            diag.exclusive_verified = false;
            self.diagnostics_revision.fetch_add(1, Ordering::Release);
        }
    }

    fn build_typed_stream<T>(
        &self,
        device: &cpal::Device,
        config: &StreamConfig,
        channels: usize,
        epoch: u64,
        closing: &Arc<AtomicBool>,
    ) -> Result<cpal::Stream, String>
    where
        T: cpal::SizedSample + cpal::FromSample<f32>,
    {
        let dsp_cb = Arc::clone(&self.dsp);
        let ring_cb = Arc::clone(&self.ring);
        let playing_cb = Arc::clone(&self.is_playing);
        let vol_cb = Arc::clone(&self.volume_bits);
        let ended_cb = Arc::clone(&self.on_track_ended);
        let active_epoch_cb = Arc::clone(&self.active_stream_epoch);
        let has_seek_cb = Arc::clone(&self.has_seek);
        let error_streak = Arc::new(AtomicU32::new(0));
        let data_error_streak = Arc::clone(&error_streak);
        let active_epoch_err = Arc::clone(&self.active_stream_epoch);
        let failed_epoch_err = Arc::clone(&self.failed_stream_epoch);
        let closing_err = Arc::clone(closing);
        let mut errors_while_closing = 0u32;
        let heartbeat_cb = Arc::clone(&self.heartbeat_ms);
        let started_at = self.started_at;

        device
            .build_output_stream(
                config,
                move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                    data_error_streak.store(0, Ordering::Relaxed);
                    // Etkinleştirilmemiş ya da yerini yenisine bırakmış akış tampona dokunmaz.
                    if active_epoch_cb.load(Ordering::Acquire) != epoch {
                        data.fill(T::EQUILIBRIUM);
                        return;
                    }
                    heartbeat_cb.store(started_at.elapsed().as_millis() as u64, Ordering::Relaxed);

                    let playing = playing_cb.load(Ordering::Relaxed);
                    let vol = f32::from_bits(vol_cb.load(Ordering::Relaxed));

                    if !playing {
                        data.fill(T::EQUILIBRIUM);
                        return;
                    }

                    let ch_stride = channels.max(1);
                    let frame_count = data.len() / ch_stride;
                    let mut track_finished = false;
                    let mut raw_pairs = Vec::with_capacity(frame_count);

                    if let Ok(mut rb) = ring_cb.lock() {
                        let seek_pending = has_seek_cb.load(Ordering::SeqCst);
                        for _ in 0..frame_count {
                            if let Some(frame) = rb.next_frame(seek_pending) {
                                raw_pairs.push(frame);
                            } else {
                                raw_pairs.push((0.0, 0.0));
                                if rb.decoding_finished && rb.played_frames > 0 {
                                    track_finished = true;
                                }
                            }
                        }
                    }

                    if let Ok(mut dsp_guard) = dsp_cb.lock() {
                        for (frame_idx, (l, r)) in raw_pairs.into_iter().enumerate() {
                            let (pl, pr) = dsp_guard.process_frame(l * vol, r * vol);
                            let base = frame_idx * ch_stride;
                            if base < data.len() {
                                data[base] = T::from_sample(pl);
                            }
                            if ch_stride > 1 && base + 1 < data.len() {
                                data[base + 1] = T::from_sample(pr);
                            }
                            for ch in 2..ch_stride {
                                if base + ch < data.len() {
                                    data[base + ch] = T::EQUILIBRIUM;
                                }
                            }
                        }
                    }

                    if track_finished {
                        playing_cb.store(false, Ordering::SeqCst);
                        if let Ok(cb_guard) = ended_cb.lock() {
                            if let Some(ref cb) = *cb_guard {
                                cb();
                            }
                        }
                    }
                },
                move |err: cpal::StreamError| {
                    thread::sleep(STREAM_ERROR_BACKOFF);
                    if closing_err.load(Ordering::SeqCst) {
                        errors_while_closing += 1;
                        if errors_while_closing > CLOSING_ERROR_LIMIT {
                            // cpal'in yazma döngüsünden çıkmanın tek yolu; panik
                            // iletisi basmadan yalnızca bu iş parçacığını sonlandırır.
                            std::panic::resume_unwind(Box::new("ses akışı kapatılıyor"));
                        }
                    }
                    // Değiştirilmiş ya da zaten ölü sayılmış akışın hataları yok sayılır.
                    if active_epoch_err.load(Ordering::SeqCst) != epoch {
                        return;
                    }
                    let streak = error_streak.fetch_add(1, Ordering::Relaxed) + 1;
                    if streak == 1 {
                        eprintln!("[AudioEngine Linux] cpal akış hatası: {err}");
                    }
                    if !stream_error_is_fatal(&err, streak)
                        || active_epoch_err
                            .compare_exchange(epoch, 0, Ordering::SeqCst, Ordering::SeqCst)
                            .is_err()
                    {
                        return;
                    }
                    // Kurtarmayı `service_output` yapar. Çalma/duraklatma durumuna
                    // dokunulmaz: tampon tüketilmediğinden konum olduğu yerde kalır.
                    failed_epoch_err.store(epoch, Ordering::SeqCst);
                    eprintln!("[AudioEngine Linux] Ses aygıtı hatası: {err}");
                },
                None,
            )
            .map_err(|e| format!("Ses akışı oluşturulamadı: {e}"))
    }

    pub fn set_output_format(&self, sample_rate: LinuxSampleRate, bit_depth: LinuxBitDepth) {
        if let Ok(mut sr) = self.preferred_sample_rate.lock() {
            *sr = sample_rate;
        }
        if let Ok(mut bd) = self.preferred_bit_depth.lock() {
            *bd = bit_depth;
        }
        if let Err(err) = self.rebuild_current_stream() {
            self.report_error(format!("Çıkış formatı değiştirilemedi: {err}"));
        }
    }

    pub fn set_output_device(&self, device_id: Option<String>) {
        {
            let mut recovery = self
                .recovery
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Ok(mut dev) = self.selected_device.lock() {
                *dev = device_id;
            }
            recovery.preference_changed();
        }
        if let Err(err) = self.rebuild_current_stream() {
            self.report_error(format!("Çıkış aygıtı değiştirilemedi: {err}"));
        }
    }

    pub fn set_mode(&self, mode: OutputShareMode) {
        if let Ok(mut m) = self.share_mode.lock() {
            *m = mode;
        }
        if let Err(err) = self.rebuild_current_stream() {
            self.report_error(format!("Ses modu değiştirilemedi: {err}"));
        }
    }

    pub fn set_eq(&self, enabled: bool, bands: [f32; 10], preamp_db: f32) {
        if let Ok(mut dsp) = self.dsp.lock() {
            dsp.eq_enabled = enabled;
            dsp.gains_db = bands;
            dsp.preamp_db = preamp_db;
            dsp.rebuild_filters();
        }
        if let Ok(mut diag) = self.diagnostics.lock() {
            if diag.eq_active != enabled {
                diag.eq_active = enabled;
                self.diagnostics_revision.fetch_add(1, Ordering::Release);
            }
        }
    }

    pub fn set_spatial(&self, enabled: bool, mode: SpatialMode) {
        self.spatial_ctrl.set_enabled(enabled);
        self.spatial_ctrl.set_mode(mode);
    }

    pub fn is_spatial_enabled(&self) -> bool {
        self.spatial_ctrl.is_enabled()
    }

    pub fn spatial_mode(&self) -> SpatialMode {
        self.spatial_ctrl.mode()
    }

    pub fn notify_playback_started(&self) {
        if let Ok(mut diag) = self.diagnostics.lock() {
            let eq_active = self.dsp.lock().map(|d| d.eq_enabled).unwrap_or(false);
            if diag.eq_active != eq_active {
                diag.eq_active = eq_active;
                self.diagnostics_revision.fetch_add(1, Ordering::Release);
            }
        }
    }

    pub fn set_web_eq_applied(&self, applied: bool) {
        if let Ok(mut diag) = self.diagnostics.lock() {
            let eq_active = applied || self.dsp.lock().map(|d| d.eq_enabled).unwrap_or(false);
            if diag.eq_active != eq_active {
                diag.eq_active = eq_active;
                self.diagnostics_revision.fetch_add(1, Ordering::Release);
            }
        }
    }

    pub fn get_diagnostics_if_changed(
        &self,
        last_revision: u64,
    ) -> Option<(u64, AudioDiagnostics)> {
        let revision = self.diagnostics_revision.load(Ordering::Acquire);
        if revision == last_revision {
            return None;
        }

        self.diagnostics
            .lock()
            .ok()
            .map(|diagnostics| (revision, diagnostics.clone()))
    }

    pub fn get_diagnostics(&self) -> AudioDiagnostics {
        self.diagnostics
            .lock()
            .map(|d| d.clone())
            .unwrap_or_default()
    }

    pub fn diagnostics(&self) -> AudioDiagnostics {
        self.get_diagnostics()
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume_bits
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn toggle_pause(&self) -> bool {
        self.ring
            .lock()
            .map(|mut rb| rb.toggle_pause(&self.is_playing))
            .unwrap_or(false)
    }

    pub fn set_paused(&self, paused: bool) {
        if let Ok(mut rb) = self.ring.lock() {
            rb.set_paused(paused, &self.is_playing);
        }
    }

    pub fn seek_to(&self, position_secs: f64) {
        let ms = (position_secs.max(0.0) * 1000.0) as u64;
        // Halka kilidi altında ayarlanır ki çözücü, parça sonunu işaretlerken bekleyen
        // bir seek'i kaçırmasın (bkz. `mark_decoding_finished`).
        let mut ring = self.ring.lock();
        self.seek_target_ms.store(ms, Ordering::SeqCst);
        self.has_seek.store(true, Ordering::SeqCst);
        // Çözücü yeni konuma gidene kadar parça "bitmiş" değildir; aksi halde
        // boşalan tampon sıradaki parçaya geçirirdi.
        if let Ok(rb) = ring.as_mut() {
            rb.decoding_finished = false;
        }
    }

    pub fn stop_playback(&self) {
        self.stop_signal.store(true, Ordering::SeqCst);
        if let Ok(mut rb) = self.ring.lock() {
            rb.discard_track(&self.is_playing);
            rb.pause_requested = false;
        }
    }

    /// Kullanıcı yeni bir parça istedi; akış adresi henüz çözümleniyor. Bu andan itibaren
    /// gelen duraklatma istekleri saklanır ve parça hazır olunca uygulanır.
    pub fn begin_load(&self, track_id: u64) {
        self.stop_playback();
        if let Ok(mut rb) = self.ring.lock() {
            rb.active_track_id = track_id;
            rb.total_frames = 0;
            rb.loading = true;
        }
    }

    pub fn fail_load(&self, track_id: u64) {
        if let Ok(mut rb) = self.ring.lock() {
            rb.fail_pending_load(track_id, &self.is_playing);
        }
    }

    pub fn set_on_track_ended<F>(&self, callback: F)
    where
        F: Fn() + Send + Sync + 'static,
    {
        if let Ok(mut guard) = self.on_track_ended.lock() {
            *guard = Some(Box::new(callback));
        }
    }

    /// Durumu, bekleyen geçişi ve hazırlık bilgisini tek kilit altında okur; geçiş
    /// anında yeni parça kimliği eski üst veriyle eşleşemez.
    pub fn poll_playback(&self) -> PlaybackPoll {
        let volume = f32::from_bits(self.volume_bits.load(Ordering::Relaxed));
        let Ok(mut rb) = self.ring.lock() else {
            return PlaybackPoll {
                snapshot: PlaybackSnapshot {
                    volume,
                    ..Default::default()
                },
                ..Default::default()
            };
        };
        let sr = rb.buffer_sample_rate.max(1) as f64;
        PlaybackPoll {
            snapshot: PlaybackSnapshot {
                track_id: rb.active_track_id,
                is_playing: rb.reports_playing(&self.is_playing),
                position_secs: rb.played_frames as f64 / sr,
                duration_secs: rb.total_frames as f64 / sr,
                volume,
            },
            transition: rb.transition.take(),
            staged_track_id: rb.next.as_ref().map(|next| next.track_id),
            ready_for_next: !rb.loading && !rb.failed && rb.active_track_id > 0,
        }
    }

    /// Sıradaki parçayı, çalana dokunmadan arka planda indirip çözmeye başlar.
    /// Çalan parça yoksa `false`.
    pub fn stage_next(&self, stream: StreamSource) -> bool {
        let generation = self
            .ring
            .lock()
            .ok()
            .and_then(|mut rb| rb.stage(stream.track_id, stream.duration_sec));
        let Some(generation) = generation else {
            return false;
        };
        spawn_decoder(self.decoder_handles(), generation, stream);
        true
    }

    /// Hazırlanan parçayı atar; çözücüsü kendiliğinden çıkar.
    pub fn cancel_next(&self) {
        if let Ok(mut rb) = self.ring.lock() {
            rb.next = None;
        }
    }

    /// Geçişten sonra rozetteki kaynak bilgisini yeni parçaya göre yazar.
    pub fn refresh_source_badge(&self) {
        let Some((source, format)) = self
            .ring
            .lock()
            .ok()
            .and_then(|rb| Some((rb.source?, rb.output_format?)))
        else {
            return;
        };
        publish_source_badge(
            &self.diagnostics,
            &self.diagnostics_revision,
            &source,
            format,
        );
    }

    /// Kullanıcıya gösterilecek çıkış aygıtları. ALSA her kart için onlarca
    /// ham PCM (hw:, plughw:, hdmi:, dmix:, surround…) ve eklenti takma adı
    /// döndürür; bunlar [`curate_output_devices`] ile kart başına tek, okunur
    /// bir girdiye indirilir. "Sistem Varsayılanı" ayarlarda ayrı satırdır.
    pub fn enumerate_output_devices() -> Vec<AudioOutputDevice> {
        let host = cpal::default_host();
        let names: Vec<String> = host
            .output_devices()
            .map(|devs| devs.filter_map(|d| d.name().ok()).collect())
            .unwrap_or_default();
        let cards = read_asound_cards().unwrap_or_default();
        static KNOWN_PCMS: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let names = match KNOWN_PCMS.lock() {
            Ok(mut known) => {
                *known = merge_device_names(&known, &names, &cards);
                known.clone()
            }
            Err(_) => names,
        };
        curate_output_devices(&names, &cards)
    }

    /// Verilen parçayı çalanın yerine yükler. `stream.track_id` arayüzün istediği
    /// parçadır; `stream_track_id` ise akışın ait olduğu parçadır (Deezer FALLBACK
    /// durumunda farklıdır) ve yalnızca şifre çözmede kullanılır.
    pub fn play_stream(&self, stream: StreamSource) -> Result<(), String> {
        self.stop_signal.store(false, Ordering::SeqCst);

        let generation = {
            let mut rb = self
                .ring
                .lock()
                .map_err(|_| "Ses tamponu kilitlenemedi".to_string())?;
            // Duraklatma niyeti korunur: kullanıcı hazırlık sırasında duraklatmış olabilir.
            rb.discard_track(&self.is_playing);
            self.has_seek.store(false, Ordering::SeqCst);
            let out_sr = rb.buffer_sample_rate.max(1);
            rb.active_track_id = stream.track_id;
            rb.loading = true;
            rb.decoding_finished = false;
            rb.total_frames = (stream.duration_sec.max(0.0) * out_sr as f64) as u64;
            rb.source = None;
            rb.track_generation
        };

        spawn_decoder(self.decoder_handles(), generation, stream);

        Ok(())
    }

    fn decoder_handles(&self) -> DecoderHandles {
        DecoderHandles {
            ring: Arc::clone(&self.ring),
            is_playing: Arc::clone(&self.is_playing),
            stop_signal: Arc::clone(&self.stop_signal),
            has_seek: Arc::clone(&self.has_seek),
            seek_target_ms: Arc::clone(&self.seek_target_ms),
            diagnostics: Arc::clone(&self.diagnostics),
            diagnostics_revision: Arc::clone(&self.diagnostics_revision),
            errors: self.errors.clone(),
        }
    }
}

/// Çözücü iş parçacığının motorla paylaştığı durum.
struct DecoderHandles {
    ring: Arc<Mutex<RingBufferState>>,
    is_playing: Arc<AtomicBool>,
    stop_signal: Arc<AtomicBool>,
    has_seek: Arc<AtomicBool>,
    seek_target_ms: Arc<AtomicU64>,
    diagnostics: Arc<Mutex<AudioDiagnostics>>,
    diagnostics_revision: Arc<AtomicU64>,
    errors: ErrorReporter,
}

/// `generation` kimlikli parçayı (çalan ya da hazırlanan) arka planda indirip
/// çözer. Parça artık o kimlikle yaşamıyorsa iş parçacığı çıkar.
fn spawn_decoder(handles: DecoderHandles, generation: u64, stream: StreamSource) {
    let StreamSource {
        track_id,
        stream_track_id,
        input,
        format_hint,
        used_fallback,
        duration_sec,
        ..
    } = stream;
    let DecoderHandles {
        ring,
        is_playing,
        stop_signal,
        has_seek,
        seek_target_ms,
        diagnostics,
        diagnostics_revision,
        errors,
    } = handles;
    let failure_ring = Arc::clone(&ring);
    let failure_playing = Arc::clone(&is_playing);

    thread::spawn(move || {
        // `Ok` = parça bitti ya da iptal edildi; `Err` = kullanıcıya bildirilecek hata.
        let run = move || -> Result<(), String> {
            // Parça değişince ya da durdurulunca indirme ve çözme hemen bırakılır.
            let cancelled: CancelFn = {
                let stop_signal = Arc::clone(&stop_signal);
                let ring = Arc::clone(&ring);
                Arc::new(move || {
                    stop_signal.load(Ordering::SeqCst)
                        || ring.lock().map(|rb| !rb.owns(generation)).unwrap_or(true)
                })
            };
            let reader: Box<dyn MediaSource> = match input {
                // Akış indirilirken çözülür: ilk şeritler gelir gelmez Symphonia okumaya başlar.
                StreamInput::Network { url, cache } => {
                    let Some(reader) = progressive_stream::open(
                        progressive_stream::shared_client()?,
                        url,
                        &derive_deezer_blowfish_key(stream_track_id),
                        duration_sec,
                        Arc::clone(&cancelled),
                        cache,
                    )?
                    else {
                        return Ok(());
                    };
                    Box::new(reader)
                }
                StreamInput::Cached(track) => Box::new(
                    track
                        .open()
                        .map_err(|e| format!("Önbellekteki parça okunamadı: {e}"))?,
                ),
            };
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

            let mut format = probed.format;
            let track = format
                .tracks()
                .iter()
                .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
                .cloned()
                .ok_or_else(|| "Akışta çalınabilir ses izi yok".to_string())?;

            let symphonia_track_id = track.id;
            let total_src_frames = track.codec_params.n_frames.unwrap_or(0);
            let source = SourceInfo::detect(&track.codec_params);
            eprintln!(
                "{}",
                source_diagnostic_line(track_id, &source, used_fallback, &format_hint)
            );

            // Çıkış hızı halka kilidi altında okunur; yeniden kurulumla yarışmaz.
            let (src_sr, initial_out_sr, output_format) = {
                let Ok(mut rb) = ring.lock() else {
                    return Ok(());
                };
                let Some((src_sr, out_sr)) = rb.set_source(generation, source, total_src_frames)
                else {
                    return Ok(());
                };
                // Hazırlanan parçanın rozeti ancak geçişte yazılır.
                let format = (rb.track_generation == generation)
                    .then_some(rb.output_format)
                    .flatten();
                (src_sr, out_sr, format)
            };

            if let Some(format) = output_format {
                publish_source_badge(&diagnostics, &diagnostics_revision, &source, format);
            }

            let mut decoder = symphonia::default::get_codecs()
                .make(&track.codec_params, &DecoderOptions::default())
                .map_err(|e| format!("Ses çözücü oluşturulamadı: {e}"))?;

            // Çalma, ilk yarım saniyelik ses tampona girince başlar (`release_preroll`).
            if !ring.lock().is_ok_and(|rb| rb.owns(generation)) {
                return Ok(());
            }

            let mut resampler = SincResampler::new(src_sr, initial_out_sr);
            let mut resampled: Vec<(f32, f32)> = Vec::new();
            // Parça sonunda çözücü çıkmaz; çıkış hızı değişirse ya da seek gelirse
            // tampondaki son saniyeleri yeniden üretebilmek için bekler.
            let mut at_eof = false;
            // Seek, hedeften önceki bir paket başına iner; aradaki kaynak kareleri atılır.
            let mut skip_src_frames: u64 = 0;
            // Kırpılmış ya da bozuk akışı olağan parça sonundan ayırmak için.
            let mut decoded_any = false;
            let mut decoded_end_ts: u64 = 0;
            let mut decode_error_streak: u32 = 0;

            loop {
                if stop_signal.load(Ordering::SeqCst) {
                    break;
                }

                // Bekleyen seek yalnızca çalan parçanın çözücüsüne aittir ve
                // sahiplikle aynı kilit altında alınır.
                let (ring_sr, buffered_len, seek_requested) = match ring.lock() {
                    Ok(rb) => {
                        let Some(buffered_len) = rb.buffered_len(generation) else {
                            break;
                        };
                        let seek = rb.track_generation == generation
                            && has_seek.swap(false, Ordering::SeqCst);
                        (rb.buffer_sample_rate, buffered_len, seek)
                    }
                    Err(_) => break,
                };
                if resampler.dst_sr() != ring_sr {
                    resampler = SincResampler::new(src_sr, ring_sr);
                }

                if seek_requested {
                    let target_ms = seek_target_ms.load(Ordering::SeqCst);
                    let target_ts = (target_ms * src_sr as u64) / 1000;
                    match format.seek(
                        symphonia::core::formats::SeekMode::Accurate,
                        symphonia::core::formats::SeekTo::TimeStamp {
                            ts: target_ts,
                            track_id: symphonia_track_id,
                        },
                    ) {
                        Ok(seeked) => {
                            decoder.reset();
                            resampler.reset();
                            at_eof = false;
                            skip_src_frames = seeked.required_ts.saturating_sub(seeked.actual_ts);
                            decoded_any = true;
                            decoded_end_ts = seeked.required_ts;
                            if let Ok(mut rb) = ring.lock()
                                && rb.track_generation == generation
                            {
                                rb.samples.clear();
                                rb.decoding_finished = false;
                                rb.played_frames =
                                    (target_ms * rb.buffer_sample_rate as u64) / 1000;
                            }
                        }
                        Err(e) => {
                            eprintln!("[AudioEngine Linux] Seek başarısız: {e}");
                            if at_eof {
                                mark_decoding_finished(&ring, generation, &has_seek);
                            }
                        }
                    }
                    continue;
                }

                if at_eof || buffered_len > (ring_sr as usize * 2 * 4) {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }

                let packet = match format.next_packet() {
                    Ok(p) => p,
                    Err(_) if cancelled() => break,
                    Err(e) if !is_end_of_stream(&e) => {
                        return Err(format!("Ses akışı okunamadı: {e}"));
                    }
                    Err(_) => {
                        if !decoded_any {
                            return Err("Akıştan hiç ses çözülemedi".to_string());
                        }
                        // FLAC üst bilgisindeki kare sayısı kesindir; MP3'te tahmin olabilir.
                        if source.codec == "FLAC"
                            && is_truncated(decoded_end_ts, total_src_frames, src_sr)
                        {
                            return Err("Ses akışı eksik: parça erken bitti".to_string());
                        }
                        // Parça sonu: filtrenin ertelediği son kareleri de çal.
                        resampled.clear();
                        resampler.flush(&mut resampled);
                        if push_frames(&ring, generation, resampler.dst_sr(), &resampled)
                            == PushOutcome::TrackChanged
                        {
                            break;
                        }
                        mark_decoding_finished(&ring, generation, &has_seek);
                        release_preroll(&ring, generation, &is_playing);
                        at_eof = true;
                        continue;
                    }
                };

                if packet.track_id() != symphonia_track_id {
                    continue;
                }

                decoded_end_ts = decoded_end_ts.max(packet.ts() + packet.dur());

                let decoded = match decoder.decode(&packet) {
                    Ok(d) => d,
                    Err(e) => {
                        decode_error_streak += 1;
                        if decode_error_is_fatal(&e, decode_error_streak) {
                            return Err(format!("Ses çözülemedi: {e}"));
                        }
                        continue;
                    }
                };
                decode_error_streak = 0;
                decoded_any = true;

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

                let skip = (skip_src_frames as usize).min(stereo_frames.len());
                skip_src_frames -= skip as u64;

                resampled.clear();
                resampler.process(&stereo_frames[skip..], &mut resampled);

                // Eski hızda üretilmiş kareler reddedilir; bekleyen seek yeni hızla devam eder.
                if push_frames(&ring, generation, resampler.dst_sr(), &resampled)
                    == PushOutcome::TrackChanged
                {
                    break;
                }
                release_preroll(&ring, generation, &is_playing);
            }
            Ok(())
        };

        if let Err(message) = run() {
            // Parça bu arada değiştiyse ya da durdurulduysa hata artık ilgisizdir.
            // Hazırlanan parçanın hatası sessizce atılır; geçiş olağan yoldan olur.
            let still_current = failure_ring
                .lock()
                .map(|mut rb| {
                    if rb.drop_staged(generation) {
                        eprintln!("[AudioEngine Linux] Sıradaki parça hazırlanamadı: {message}");
                        false
                    } else {
                        rb.fail_track(generation, &failure_playing)
                    }
                })
                .unwrap_or(false);
            if still_current {
                errors.report(track_id, message);
            }
        }
    });
}

/// Bir parçanın şifreli akışı ve onu çözmek için gerekenler.
#[derive(Debug, Clone)]
pub struct StreamSource {
    /// Arayüzün istediği parça.
    pub track_id: u64,
    /// Akışın ait olduğu parça (FALLBACK ise farklı); yalnızca şifre çözmede kullanılır.
    pub stream_track_id: u64,
    pub input: StreamInput,
    pub format_hint: String,
    pub used_fallback: Option<bool>,
    pub duration_sec: f64,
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

fn publish_source_badge(
    diagnostics: &Mutex<AudioDiagnostics>,
    revision: &AtomicU64,
    source: &SourceInfo,
    format: SampleFormat,
) {
    if let Ok(mut diag) = diagnostics.lock()
        && diag.sample_rate > 0
    {
        let badge = AudioEngine::compose_badge(
            Some(source),
            diag.sample_rate,
            &sample_format_label(format),
        );
        if diag.badge != badge {
            diag.badge = badge;
            revision.fetch_add(1, Ordering::Release);
        }
    }
}

/// Hızlı denemeler tükendiğinde bir kez gösterilir (`i18n.rs` anahtarı).
const NO_OUTPUT_MESSAGE: &str = "Ses çıkışı bulunamadı; yeniden denenmeye devam edilecek.";

const MAX_CONSECUTIVE_DECODE_ERRORS: u32 = 32;
/// Çalmaya başlamadan önce tampona girmesi beklenen ses.
const PREROLL_SECS: f64 = 0.5;

/// Symphonia olağan dosya sonunu `UnexpectedEof` G/Ç hatasıyla bildirir.
fn is_end_of_stream(err: &SymphoniaError) -> bool {
    matches!(err, SymphoniaError::IoError(e) if e.kind() == std::io::ErrorKind::UnexpectedEof)
}

/// Tek tük bozuk paket atlanabilir; art arda gelenler ya da başka hata türleri ölümcüldür.
fn decode_error_is_fatal(err: &SymphoniaError, consecutive: u32) -> bool {
    match err {
        SymphoniaError::DecodeError(_) | SymphoniaError::IoError(_) => {
            consecutive >= MAX_CONSECUTIVE_DECODE_ERRORS
        }
        _ => true,
    }
}

/// Bildirilen uzunluktan bir saniyeden fazla kısa biten akış eksiktir.
fn is_truncated(decoded_frames: u64, expected_frames: u64, sample_rate: u32) -> bool {
    expected_frames > 0 && decoded_frames.saturating_add(sample_rate as u64) < expected_frames
}

/// Deezer parça kimliğinden (track_id) 16-byte Blowfish şifre çözme anahtarını türetir.
fn derive_deezer_blowfish_key(track_id: u64) -> [u8; 16] {
    const SECRET: &[u8; 16] = b"g4el58wc0zvf9na1";
    let id_str = track_id.to_string();
    let digest = md5_digest(id_str.as_bytes());
    let hex_hash = format!("{:032x}", u128::from_be_bytes(digest));
    let h = hex_hash.as_bytes();

    let mut key = [0u8; 16];
    for i in 0..16 {
        key[i] = h[i] ^ h[i + 16] ^ SECRET[i];
    }
    key
}

/// Harici crate gerektirmeyen saf Rust RFC 1321 MD5 özeti (Deezer Blowfish anahtarı için).
fn md5_digest(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, word) in m.iter_mut().enumerate() {
            *word = u32::from_le_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }

        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(m[g])
                    .rotate_left(S[i]),
            );
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

/// Paketler arasında durum koruyan, Blackman pencereli sinc yeniden örnekleyici.
///
/// Çıkış örneği `n`, kaynakta tam olarak `n * src / dst` konumuna karşılık gelir; bu konum
/// tamsayı aritmetiğiyle hesaplandığından paket sınırlarında faz kayması ya da yuvarlama
/// birikmez. Filtrenin ihtiyaç duyduğu geçmiş örnekler bir sonraki pakete taşınır ve
/// gelecekteki örnekleri henüz gelmemiş çıkışlar bir sonraki `process` çağrısına (ya da
/// parça sonunda `flush`'a) ertelenir. Kenar örnekleri yalnızca parçanın gerçek başında
/// ve sonunda tekrarlanır, paket sınırlarında asla.
struct SincResampler {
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

    fn new(src_sr: u32, dst_sr: u32) -> Self {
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

    fn dst_sr(&self) -> u32 {
        self.dst_sr as u32
    }

    /// Seek sonrası gibi süreksiz bir noktadan yeniden başlamak için durumu temizler.
    fn reset(&mut self) {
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
    fn process(&mut self, input: &[(f32, f32)], out: &mut Vec<(f32, f32)>) {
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
    fn flush(&mut self, out: &mut Vec<(f32, f32)>) {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushOutcome {
    Pushed,
    /// Kareler, tamponun artık kullanmadığı bir hızda üretilmiş; atıldı.
    StaleRate,
    /// Parça değişti ya da durduruldu; çözücü çıkmalı.
    TrackChanged,
}

/// Yeniden örneklenmiş kareleri, parça hâlâ etkinse ve `rate` tamponun hızıyla
/// eşleşiyorsa halka tampona ekler.
fn push_frames(
    ring: &Mutex<RingBufferState>,
    generation: u64,
    rate: u32,
    frames: &[(f32, f32)],
) -> PushOutcome {
    let Ok(mut rb) = ring.lock() else {
        return PushOutcome::TrackChanged;
    };
    if !rb.owns(generation) {
        return PushOutcome::TrackChanged;
    }
    if rb.buffer_sample_rate != rate {
        return PushOutcome::StaleRate;
    }
    let rb = &mut *rb;
    let samples = if rb.track_generation == generation {
        &mut rb.samples
    } else {
        match rb.next.as_mut() {
            Some(next) => &mut next.samples,
            None => return PushOutcome::TrackChanged,
        }
    };
    for &(l, r) in frames {
        samples.push_back(l);
        samples.push_back(r);
    }
    PushOutcome::Pushed
}

/// Çözücü parça sonuna ulaştığında çağrılır. Bekleyen bir seek varsa (kullanıcı ya da
/// çıkış hızı değişimi) parça bitmiş sayılmaz; aksi hâlde boş tampon parçayı sonlandırırdı.
/// `has_seek` her yerde halka kilidi altında ayarlandığından bu kontrol yarışsızdır.
fn mark_decoding_finished(ring: &Mutex<RingBufferState>, generation: u64, has_seek: &AtomicBool) {
    let Ok(mut rb) = ring.lock() else {
        return;
    };
    if rb.track_generation == generation {
        if !has_seek.load(Ordering::SeqCst) {
            rb.decoding_finished = true;
        }
    } else if let Some(next) = rb.next.as_mut().filter(|n| n.generation == generation) {
        next.decoding_finished = true;
    }
}

/// Çalan parçanın tamponunda [`PREROLL_SECS`] kadar ses birikince (ya da parça
/// bundan kısaysa sonu çözülünce) yüklemeyi bitirir. Böylece çalma boş tamponla
/// başlayıp ilk saniyede takılmaz; hazırlanan parçaya dokunmaz.
fn release_preroll(ring: &Mutex<RingBufferState>, generation: u64, is_playing: &AtomicBool) {
    let Ok(mut rb) = ring.lock() else {
        return;
    };
    if rb.track_generation != generation || !rb.loading {
        return;
    }
    let needed = (rb.buffer_sample_rate as f64 * PREROLL_SECS) as usize * 2;
    if rb.samples.len() >= needed || rb.decoding_finished {
        rb.finish_loading(is_playing);
    }
}

fn rescale_frames(frames: u64, from_sr: u32, to_sr: u32) -> u64 {
    (frames as u128 * to_sr as u128 / from_sr.max(1) as u128) as u64
}

/// Halka tamponu yeni çıkış hızına taşır. Eski hızdaki örnekler yeni akışta yanlış
/// perde/hızda çalacağından atılır; çözücüden dinleyicinin duyduğu konumdan yeni hızla
/// yeniden üretmesi istenir. Konum ve süre yeni hıza ölçeklenir. Hız değiştiyse `true`.
fn retarget_ring(
    rb: &mut RingBufferState,
    new_sr: u32,
    has_seek: &AtomicBool,
    seek_target_ms: &AtomicU64,
) -> bool {
    let old_sr = rb.buffer_sample_rate.max(1);
    let new_sr = new_sr.max(1);
    if old_sr == new_sr {
        return false;
    }

    let decoding_active = !rb.samples.is_empty() || !rb.decoding_finished;
    if decoding_active {
        // Kullanıcının bekleyen seek'i öncelikli; onun hedefi zaten doğru konum.
        if !has_seek.load(Ordering::SeqCst) {
            seek_target_ms.store(rb.played_frames * 1000 / old_sr as u64, Ordering::SeqCst);
        }
        rb.samples.clear();
        rb.decoding_finished = false;
        has_seek.store(true, Ordering::SeqCst);
    }

    // Eski hızda hazırlanan parça kullanılamaz; gerekirse yeniden istenir.
    rb.next = None;

    rb.played_frames = rescale_frames(rb.played_frames, old_sr, new_sr);
    rb.total_frames = rescale_frames(rb.total_frames, old_sr, new_sr);
    rb.buffer_sample_rate = new_sr;
    true
}

#[cfg(test)]
mod tests {
    use super::{
        AudioDiagnostics, AudioEngine, CODEC_TYPE_FLAC, CODEC_TYPE_MP3, CodecParameters, DspState,
        LIMITER_THRESHOLD, MAX_CONSECUTIVE_DECODE_ERRORS, MAX_CONSECUTIVE_STREAM_ERRORS,
        PushOutcome, RingBufferState, SampleFormat, SincResampler, SourceInfo,
        SpatialAudioController, SpatialMode, SymphoniaError, decode_error_is_fatal, format_score,
        is_end_of_stream, is_truncated, mark_decoding_finished, push_frames, retarget_ring,
        sample_format_bits, sample_format_label, soft_limit, source_diagnostic_line,
        stream_error_is_fatal,
    };
    use super::{
        ConfigRange, LinuxBitDepth, LinuxSampleRate, OutputRequestStatus, output_request_status,
        pick_output_format,
    };
    use super::{
        DecoderHandles, ErrorReporter, StreamInput, StreamSource, TrackTransition, spawn_decoder,
    };
    use super::{curate_output_devices, parse_asound_cards};
    use crate::audio_cache::tests::TempCache;
    use crate::audio_cache::{AudioFormat, TrackInfo};
    use crate::progressive_stream::test_server::{ServerOptions, serve};
    use crate::webview_bridge::AudioQuality;
    use std::io::{Cursor, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};
    use symphonia::core::io::MediaSourceStream;

    fn loading_ring() -> RingBufferState {
        let mut rb = RingBufferState::new(48_000);
        rb.loading = true;
        rb.decoding_finished = false;
        rb
    }

    #[test]
    fn pause_during_loading_survives_until_the_track_is_ready() {
        let playing = AtomicBool::new(false);
        let mut rb = loading_ring();
        assert!(rb.reports_playing(&playing), "yükleme oynayacak görünür");

        assert!(!rb.toggle_pause(&playing));
        assert!(!rb.reports_playing(&playing));
        // Akış adresi geldiğinde tampon sıfırlanır; niyet korunmalı.
        rb.discard_track(&playing);
        rb.loading = true;
        rb.finish_loading(&playing);

        assert!(!playing.load(Ordering::SeqCst));
        assert!(!rb.reports_playing(&playing));
        assert!(rb.toggle_pause(&playing));
        assert!(playing.load(Ordering::SeqCst));
    }

    #[test]
    fn loading_without_pause_or_with_resume_starts_playing() {
        let playing = AtomicBool::new(false);
        let mut rb = loading_ring();
        rb.finish_loading(&playing);
        assert!(playing.load(Ordering::SeqCst));

        let playing = AtomicBool::new(false);
        let mut rb = loading_ring();
        rb.set_paused(true, &playing);
        rb.set_paused(false, &playing);
        assert!(
            !playing.load(Ordering::SeqCst),
            "hazır olmadan ses başlamamalı"
        );
        rb.finish_loading(&playing);
        assert!(playing.load(Ordering::SeqCst));
    }

    #[test]
    fn failed_track_stops_without_ending_and_ignores_stale_failures() {
        let playing = AtomicBool::new(true);
        let mut rb = ring_mid_track(48_000, 10, 2);
        let generation = rb.track_generation;

        assert!(!rb.fail_track(generation.wrapping_sub(1), &playing));
        assert!(playing.load(Ordering::SeqCst));
        assert!(!rb.samples.is_empty());

        assert!(rb.fail_track(generation, &playing));
        assert!(!playing.load(Ordering::SeqCst));
        assert!(rb.samples.is_empty());
        assert!(!rb.decoding_finished, "hata, parça sonu sayılmamalı");
        assert!(!rb.toggle_pause(&playing));
        assert!(!playing.load(Ordering::SeqCst));
    }

    // ---------------------------------------------------------- kesintisiz geçiş

    const BLOCKS: u8 = 3;
    const TRACK_FRAMES: usize = BLOCKS as usize * FLAC_BLOCK;

    /// Hiçbir karesi sıfır olmayan iki farklı parça: araya giren sessizlik görünür.
    fn first_sample(i: usize) -> i16 {
        (i % 997) as i16 + 1
    }

    fn second_sample(i: usize) -> i16 {
        -((i % 991) as i16) - 1
    }

    fn expected_frames(sample: fn(usize) -> i16) -> impl Iterator<Item = (f32, f32)> {
        (0..TRACK_FRAMES).map(move |i| {
            let value = sample(i) as f32 / 32_768.0;
            (value, value)
        })
    }

    /// Deezer şeması: her üçüncü 2048 baytlık blok Blowfish-CBC ile şifrelidir.
    fn encrypt_like_deezer(mut data: Vec<u8>, track_id: u64) -> Vec<u8> {
        use cbc::cipher::{BlockEncryptMut, KeyIvInit, block_padding::NoPadding};
        let key = super::derive_deezer_blowfish_key(track_id);
        for (index, chunk) in data.chunks_mut(2048).enumerate() {
            if index % 3 == 0 && chunk.len() == 2048 {
                cbc::Encryptor::<blowfish::Blowfish>::new_from_slices(
                    &key,
                    &[0, 1, 2, 3, 4, 5, 6, 7],
                )
                .unwrap()
                .encrypt_padded_mut::<NoPadding>(chunk, 2048)
                .unwrap();
            }
        }
        data
    }

    fn serve_body(body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/track", listener.local_addr().unwrap());
        thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let _ = socket.read(&mut [0u8; 4096]);
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(&body);
        });
        url
    }

    fn flac_stream(track_id: u64, sample: fn(usize) -> i16) -> StreamSource {
        StreamSource {
            track_id,
            stream_track_id: track_id,
            input: StreamInput::Network {
                url: serve_body(encrypt_like_deezer(
                    flac_with(BLOCKS, BLOCKS, sample),
                    track_id,
                )),
                cache: None,
            },
            format_hint: "FLAC".to_string(),
            used_fallback: None,
            duration_sec: 0.0,
        }
    }

    fn handles(ring: &Arc<Mutex<RingBufferState>>) -> DecoderHandles {
        DecoderHandles {
            ring: Arc::clone(ring),
            is_playing: Arc::new(AtomicBool::new(false)),
            stop_signal: Arc::new(AtomicBool::new(false)),
            has_seek: Arc::new(AtomicBool::new(false)),
            seek_target_ms: Arc::new(AtomicU64::new(0)),
            diagnostics: Arc::new(Mutex::new(AudioDiagnostics::default())),
            diagnostics_revision: Arc::new(AtomicU64::new(0)),
            errors: ErrorReporter::default(),
        }
    }

    fn wait_for(
        ring: &Mutex<RingBufferState>,
        what: &str,
        done: impl Fn(&RingBufferState) -> bool,
    ) {
        let started = Instant::now();
        while !done(&ring.lock().unwrap()) {
            assert!(started.elapsed() < Duration::from_secs(10), "{what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// İki parçayı gerçek indirme + şifre çözme + FLAC çözme yolundan geçirir ve
    /// ses geri çağırması gibi `chunk` karelik dilimlerle tüketir.
    /// `(kareler, geçişin olduğu kare dizini, geçiş)`
    fn play_two_tracks(
        output_rate: u32,
        chunk: usize,
    ) -> (Vec<(f32, f32)>, usize, TrackTransition) {
        let ring = Arc::new(Mutex::new(RingBufferState::new(output_rate)));
        let first = {
            let mut rb = ring.lock().unwrap();
            rb.active_track_id = 1;
            rb.loading = true;
            rb.decoding_finished = false;
            rb.track_generation = rb.new_generation();
            rb.track_generation
        };
        spawn_decoder(handles(&ring), first, flac_stream(1, first_sample));
        wait_for(&ring, "ilk parça", |rb| rb.decoding_finished);
        let buffered_first = ring.lock().unwrap().samples.len();

        let second = ring.lock().unwrap().stage(2, 0.0).unwrap();
        spawn_decoder(handles(&ring), second, flac_stream(2, second_sample));
        wait_for(&ring, "sıradaki parça", |rb| {
            rb.next.as_ref().is_some_and(|next| next.decoding_finished)
        });
        {
            // Hazırlık çalan parçaya dokunmaz.
            let rb = ring.lock().unwrap();
            assert_eq!(rb.samples.len(), buffered_first);
            assert_eq!(rb.active_track_id, 1);
            assert_eq!(rb.transition, None);
        }

        let mut out = Vec::new();
        let mut boundary = None;
        'playback: loop {
            let mut rb = ring.lock().unwrap();
            for _ in 0..chunk {
                let Some(frame) = rb.next_frame(false) else {
                    break 'playback;
                };
                if let Some(transition) = rb.transition.take() {
                    assert!(boundary.is_none(), "tek geçiş olmalı");
                    assert_eq!(rb.played_frames, 1, "konum yeni parçada baştan sayılır");
                    boundary = Some((out.len(), transition));
                }
                out.push(frame);
            }
        }
        let mut rb = ring.lock().unwrap();
        assert_eq!(rb.active_track_id, 2);
        assert!(rb.decoding_finished && rb.next.is_none());
        // Uzunluk aşağı, yeniden örnekleyici yukarı yuvarlar: en çok bir kare.
        assert!(rb.played_frames.abs_diff(rb.total_frames) <= 1);
        // Parça sonunda bekleyen çözücü çıksın.
        rb.discard_track(&AtomicBool::new(false));
        let (index, transition) = boundary.expect("geçiş olmadı");
        (out, index, transition)
    }

    #[test]
    fn consecutive_tracks_hand_off_with_no_dropped_or_inserted_frames() {
        // Dilim boyları: sınırı ortadan bölen, tam denk gelen ve tek kare.
        for chunk in [1000, TRACK_FRAMES, 1] {
            let (out, boundary, transition) = play_two_tracks(44_100, chunk);
            let expected: Vec<_> = expected_frames(first_sample)
                .chain(expected_frames(second_sample))
                .collect();
            assert_eq!(out.len(), expected.len(), "dilim {chunk}");
            assert!(out == expected, "örnekler birebir değil (dilim {chunk})");
            assert_eq!(boundary, TRACK_FRAMES, "geçiş ilk yeni karede bildirilir");
            assert_eq!(
                transition,
                TrackTransition {
                    from_track_id: 1,
                    to_track_id: 2
                }
            );
        }
    }

    /// Uzun bir FLAC'ı şifreleyip yerel sunucudan sunar.
    fn streamed_flac(
        track_id: u64,
        blocks: u8,
        options: ServerOptions,
    ) -> (
        StreamSource,
        crate::progressive_stream::test_server::TestServer,
    ) {
        let server = serve(
            encrypt_like_deezer(flac_with(blocks, blocks, first_sample), track_id),
            options,
        );
        let stream = StreamSource {
            track_id,
            stream_track_id: track_id,
            input: StreamInput::Network {
                url: server.url.clone(),
                cache: None,
            },
            format_hint: "FLAC".to_string(),
            used_fallback: None,
            duration_sec: blocks as f64 * FLAC_BLOCK as f64 / 44_100.0,
        };
        (stream, server)
    }

    /// Yüklenmekte olan bir parça için halka ve çözücü tutamakları.
    fn loading_track(output_rate: u32) -> (Arc<Mutex<RingBufferState>>, DecoderHandles, u64) {
        let ring = Arc::new(Mutex::new(RingBufferState::new(output_rate)));
        let generation = {
            let mut rb = ring.lock().unwrap();
            rb.active_track_id = 1;
            rb.loading = true;
            rb.decoding_finished = false;
            rb.track_generation = rb.new_generation();
            rb.track_generation
        };
        let handles = handles(&ring);
        (ring, handles, generation)
    }

    #[test]
    fn playback_starts_before_the_download_finishes() {
        // 40 blok ≈ 3,7 s, ≈ 655 KB; sunucu ilk 200 KB'tan (≈ 1,1 s) sonra bekler.
        const HELD: usize = 200 * 1024;
        let (stream, server) = streamed_flac(
            1,
            40,
            ServerOptions {
                hold_after: Some(HELD),
                ..ServerOptions::default()
            },
        );
        let (ring, handles, generation) = loading_track(44_100);
        let is_playing = Arc::clone(&handles.is_playing);
        spawn_decoder(handles, generation, stream);

        // Ön tampon dolunca çalma başlar; dosyanın çoğu henüz gönderilmedi.
        wait_for(&ring, "ilk PCM kareleri", |rb| !rb.loading);
        {
            let rb = ring.lock().unwrap();
            assert!(rb.samples.len() >= 44_100, "en az 0,5 s ses beklenir");
            assert!(!rb.decoding_finished);
        }
        assert!(is_playing.load(Ordering::SeqCst));
        assert!(*server.sent.lock().unwrap() <= HELD as u64);

        server.gate.store(true, Ordering::SeqCst);
        wait_for(&ring, "parça sonu", |rb| rb.decoding_finished);
        let mut rb = ring.lock().unwrap();
        let frames: Vec<_> = std::iter::from_fn(|| rb.next_frame(false)).collect();
        let expected: Vec<_> = (0..40 * FLAC_BLOCK)
            .map(|i| {
                let value = first_sample(i) as f32 / 32_768.0;
                (value, value)
            })
            .collect();
        assert!(frames == expected, "akıştan çözülen kareler birebir olmalı");
        rb.discard_track(&AtomicBool::new(false));
    }

    #[test]
    fn seek_beyond_the_downloaded_range_lands_on_the_exact_frame() {
        // ≈ 130 KB/s: sıralı indirme 3 saniyeye ancak ~4 s'de ulaşırdı.
        let (stream, server) = streamed_flac(
            1,
            40,
            ServerOptions {
                chunk: 4096,
                gap: Duration::from_millis(30),
                ..ServerOptions::default()
            },
        );
        let (ring, handles, generation) = loading_track(44_100);
        let has_seek = Arc::clone(&handles.has_seek);
        let seek_target_ms = Arc::clone(&handles.seek_target_ms);
        spawn_decoder(handles, generation, stream);
        wait_for(&ring, "çalma başladı", |rb| !rb.loading);

        let started = Instant::now();
        {
            // `AudioEngine::seek_to` ile aynı sıra: hedef, bayrak, halka kilidi altında.
            let mut rb = ring.lock().unwrap();
            seek_target_ms.store(3_000, Ordering::SeqCst);
            has_seek.store(true, Ordering::SeqCst);
            rb.decoding_finished = false;
        }
        wait_for(&ring, "seek sonrası ses", |rb| {
            !has_seek.load(Ordering::SeqCst) && rb.played_frames == 132_300 && rb.samples.len() >= 8
        });
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "seek aralık isteğiyle yapılmalı: {:?}",
            started.elapsed()
        );
        assert!(
            server.requests.lock().unwrap().len() > 1,
            "aralık isteği yok"
        );

        let mut rb = ring.lock().unwrap();
        for i in 132_300..132_304 {
            let value = first_sample(i) as f32 / 32_768.0;
            assert_eq!(rb.next_frame(false), Some((value, value)), "kare {i}");
        }
        rb.discard_track(&AtomicBool::new(false));
    }

    #[test]
    fn a_cached_track_decodes_and_seeks_without_the_network() {
        let temp = TempCache::new(64 * 1024 * 1024);
        let flac = flac_with(40, 40, first_sample);
        let pending = temp.cache.pending(
            1,
            AudioFormat::Flac,
            AudioQuality::HiFi,
            TrackInfo::default(),
        );
        let mut writer = pending.unwrap().begin(flac.len() as u64).unwrap();
        writer.append(&flac).unwrap();
        writer.commit().unwrap();

        let stream = StreamSource {
            track_id: 1,
            stream_track_id: 1,
            input: StreamInput::Cached(temp.cache.lookup(1, AudioQuality::HiFi).unwrap()),
            format_hint: "FLAC".to_string(),
            used_fallback: None,
            duration_sec: 0.0,
        };
        let (ring, handles, generation) = loading_track(44_100);
        let has_seek = Arc::clone(&handles.has_seek);
        let seek_target_ms = Arc::clone(&handles.seek_target_ms);
        spawn_decoder(handles, generation, stream);
        wait_for(&ring, "çalma başladı", |rb| !rb.loading);
        {
            let mut rb = ring.lock().unwrap();
            seek_target_ms.store(3_000, Ordering::SeqCst);
            has_seek.store(true, Ordering::SeqCst);
            rb.decoding_finished = false;
        }
        wait_for(&ring, "seek sonrası ses", |rb| {
            !has_seek.load(Ordering::SeqCst) && rb.played_frames == 132_300 && rb.samples.len() >= 8
        });
        let mut rb = ring.lock().unwrap();
        for i in 132_300..132_304 {
            let value = first_sample(i) as f32 / 32_768.0;
            assert_eq!(rb.next_frame(false), Some((value, value)), "kare {i}");
        }
        rb.discard_track(&AtomicBool::new(false));
    }

    #[test]
    fn handoff_stays_gapless_when_resampling_to_the_output_rate() {
        let (out, boundary, _) = play_two_tracks(48_000, 512);
        let per_track = (TRACK_FRAMES * 48_000).div_ceil(44_100);
        assert_eq!(out.len(), per_track * 2);
        assert_eq!(boundary, per_track);
        // Sınırda sessizlik yok: iki yanda kaynak işaretleri korunur.
        assert!(out[boundary - 64..boundary].iter().all(|f| f.0 > 0.0));
        assert!(out[boundary..boundary + 64].iter().all(|f| f.0 < 0.0));
    }

    /// Çalan parçada 4 kare, hazırlanan parçada 4 kare olan tampon.
    fn ring_with_staged() -> (Mutex<RingBufferState>, u64, u64) {
        let mut rb = RingBufferState::new(48_000);
        rb.active_track_id = 1;
        rb.decoding_finished = false;
        rb.track_generation = rb.new_generation();
        let current = rb.track_generation;
        let staged = rb.stage(2, 3.0).unwrap();
        let ring = Mutex::new(rb);
        for generation in [current, staged] {
            assert_eq!(
                push_frames(&ring, generation, 48_000, &[(0.5, 0.5); 4]),
                PushOutcome::Pushed
            );
        }
        (ring, current, staged)
    }

    fn drain(rb: &mut RingBufferState, seek_pending: bool) -> usize {
        std::iter::from_fn(|| rb.next_frame(seek_pending)).count()
    }

    #[test]
    fn handoff_waits_for_the_real_end_of_the_current_track() {
        let (ring, current, staged) = ring_with_staged();
        let has_seek = AtomicBool::new(false);
        // Çalan parça hâlâ çözülüyor: boşalan tampon geçiş değildir.
        assert_eq!(drain(&mut ring.lock().unwrap(), false), 4);
        assert_eq!(ring.lock().unwrap().active_track_id, 1);

        mark_decoding_finished(&ring, current, &has_seek);
        // Bekleyen seek de geçişi engeller.
        assert_eq!(drain(&mut ring.lock().unwrap(), true), 0);
        assert_eq!(drain(&mut ring.lock().unwrap(), false), 4);
        let rb = ring.lock().unwrap();
        assert_eq!(rb.active_track_id, 2);
        assert_eq!(rb.total_frames, 3 * 48_000);
        assert_eq!(rb.track_generation, staged);
        assert!(!rb.owns(current), "eski çözücü çıkmalı");
        drop(rb);
        assert_eq!(
            push_frames(&ring, current, 48_000, &[(0.1, 0.1)]),
            PushOutcome::TrackChanged
        );
    }

    #[test]
    fn an_unready_or_cancelled_next_track_is_never_played() {
        let has_seek = AtomicBool::new(false);
        // Henüz sesi yok: olağan parça sonu.
        let (ring, current, staged) = ring_with_staged();
        ring.lock().unwrap().next.as_mut().unwrap().samples.clear();
        mark_decoding_finished(&ring, current, &has_seek);
        assert_eq!(drain(&mut ring.lock().unwrap(), false), 4);
        assert_eq!(ring.lock().unwrap().active_track_id, 1);
        assert!(ring.lock().unwrap().is_staged(staged));

        // İptal edilen, durdurulan ya da hızı değişen hazırlık atılır.
        let cancel: [fn(&mut RingBufferState); 3] = [
            |rb| rb.next = None,
            |rb| rb.discard_track(&AtomicBool::new(false)),
            |rb| {
                let seek = AtomicBool::new(false);
                retarget_ring(rb, 96_000, &seek, &AtomicU64::new(0));
            },
        ];
        for cancel in cancel {
            let (ring, _, staged) = ring_with_staged();
            cancel(&mut ring.lock().unwrap());
            assert!(!ring.lock().unwrap().owns(staged));
            assert_eq!(
                push_frames(&ring, staged, 48_000, &[(0.9, 0.9)]),
                PushOutcome::TrackChanged,
                "eski çözücü yazamaz"
            );
            let mut rb = ring.lock().unwrap();
            rb.decoding_finished = true;
            drain(&mut rb, false);
            assert_ne!(rb.active_track_id, 2);
            assert_eq!(rb.transition, None);
        }
    }

    #[test]
    fn a_failed_next_track_leaves_the_current_one_playing() {
        let (ring, current, staged) = ring_with_staged();
        let is_playing = AtomicBool::new(true);
        let mut rb = ring.lock().unwrap();
        assert!(rb.drop_staged(staged));
        assert!(!rb.drop_staged(current), "çalan parça hazırlık sayılmaz");
        assert!(!rb.failed && is_playing.load(Ordering::SeqCst));
        assert_eq!(rb.samples.len(), 8);
    }

    #[test]
    fn nothing_is_staged_while_the_current_track_is_loading_or_failed() {
        let mut rb = RingBufferState::new(48_000);
        assert_eq!(rb.stage(2, 1.0), None, "çalan parça yok");
        rb.active_track_id = 1;
        rb.loading = true;
        assert_eq!(rb.stage(2, 1.0), None);
        rb.loading = false;
        rb.failed = true;
        assert_eq!(rb.stage(2, 1.0), None);
    }

    #[test]
    fn device_errors_are_fatal_when_disconnected_or_repeated() {
        let backend = cpal::StreamError::BackendSpecific {
            err: cpal::BackendSpecificError {
                description: "POLLERR".to_string(),
            },
        };
        assert!(!stream_error_is_fatal(&backend, 1));
        assert!(stream_error_is_fatal(
            &backend,
            MAX_CONSECUTIVE_STREAM_ERRORS
        ));
        assert!(stream_error_is_fatal(
            &cpal::StreamError::DeviceNotAvailable,
            1
        ));
    }

    #[test]
    fn only_isolated_decode_errors_are_skipped() {
        let bad_packet = SymphoniaError::DecodeError("bozuk");
        assert!(!decode_error_is_fatal(&bad_packet, 1));
        assert!(decode_error_is_fatal(
            &bad_packet,
            MAX_CONSECUTIVE_DECODE_ERRORS
        ));
        assert!(decode_error_is_fatal(&SymphoniaError::Unsupported("x"), 1));

        let broken = SymphoniaError::IoError(std::io::ErrorKind::InvalidData.into());
        assert!(!is_end_of_stream(&broken));
        assert!(!is_end_of_stream(&bad_packet));
    }

    /// Sıkıştırmasız (verbatim) alt çerçeveli, geçerli bir 16-bit stereo FLAC üretir.
    fn test_flac(declared_blocks: u8, written_blocks: u8) -> Vec<u8> {
        flac_with(declared_blocks, written_blocks, |i| {
            (i % FLAC_BLOCK % 100) as i16 * 100
        })
    }

    const FLAC_BLOCK: usize = 4096;

    /// 44,1 kHz / 16 bit stereo FLAC; `sample(i)` dosyanın `i`. karesidir (iki kanal aynı).
    fn flac_with(
        declared_blocks: u8,
        written_blocks: u8,
        sample: impl Fn(usize) -> i16,
    ) -> Vec<u8> {
        const BLOCK: u16 = 4096;
        fn crc(data: &[u8], width: u32, poly: u32) -> u32 {
            let mut crc = 0u32;
            for &byte in data {
                crc ^= (byte as u32) << (width - 8);
                for _ in 0..8 {
                    let high = crc & (1 << (width - 1)) != 0;
                    crc = (crc << 1) ^ if high { poly } else { 0 };
                }
            }
            crc & ((1 << width) - 1)
        }

        let mut out = b"fLaC".to_vec();
        out.extend_from_slice(&[0x80, 0, 0, 34]);
        out.extend_from_slice(&BLOCK.to_be_bytes());
        out.extend_from_slice(&BLOCK.to_be_bytes());
        out.extend_from_slice(&[0; 6]);
        let total = declared_blocks as u64 * BLOCK as u64;
        let packed: u64 = (44_100u64 << 44) | (1 << 41) | (15 << 36) | total;
        out.extend_from_slice(&packed.to_be_bytes());
        out.extend_from_slice(&[0; 16]);

        for number in 0..written_blocks {
            let mut frame = vec![0xFF, 0xF8, 0x79, 0x18, number];
            frame.extend_from_slice(&(BLOCK - 1).to_be_bytes());
            frame.push(crc(&frame, 8, 0x07) as u8);
            for _channel in 0..2 {
                frame.push(0x02);
                for i in 0..BLOCK as usize {
                    let index = number as usize * BLOCK as usize + i;
                    frame.extend_from_slice(&sample(index).to_be_bytes());
                }
            }
            let footer = crc(&frame, 16, 0x8005) as u16;
            frame.extend_from_slice(&footer.to_be_bytes());
            out.extend_from_slice(&frame);
        }
        out
    }

    /// (bildirilen kare, okunan son kare, sonlandıran hata)
    fn read_to_end(data: Vec<u8>) -> (u64, u64, SymphoniaError) {
        let stream = MediaSourceStream::new(Box::new(Cursor::new(data)), Default::default());
        let mut format = symphonia::default::get_probe()
            .format(
                &Default::default(),
                stream,
                &Default::default(),
                &Default::default(),
            )
            .expect("probe")
            .format;
        let declared = format.tracks()[0].codec_params.n_frames.unwrap();
        let mut end = 0;
        loop {
            match format.next_packet() {
                Ok(packet) => end = packet.ts() + packet.dur(),
                Err(err) => return (declared, end, err),
            }
        }
    }

    #[test]
    fn complete_and_short_flac_streams_are_told_apart() {
        let (declared, end, err) = read_to_end(test_flac(30, 30));
        assert!(is_end_of_stream(&err), "olağan dosya sonu: {err}");
        assert_eq!(end, declared);
        assert!(!is_truncated(end, declared, 44_100));

        let (declared, end, err) = read_to_end(test_flac(30, 8));
        assert!(is_end_of_stream(&err), "{err}");
        assert!(is_truncated(end, declared, 44_100), "{end} / {declared}");

        assert!(!is_truncated(1_000, 0, 44_100), "uzunluk bilinmiyorsa");
    }

    #[test]
    fn soft_limiter_is_transparent_below_threshold_and_smooth_above() {
        for sample in [0.0, 0.5, -0.75, LIMITER_THRESHOLD, -LIMITER_THRESHOLD] {
            assert_eq!(soft_limit(sample), sample);
        }
        let mut previous = soft_limit(0.0);
        for i in 1..=4_000 {
            let input = i as f32 * 0.001;
            let output = soft_limit(input);
            assert!(output >= previous && output <= 1.0, "{input} -> {output}");
            // Eğim hiçbir yerde 1'i aşmaz: eşikte sıçrama yok.
            assert!(output - previous <= 0.001 + 1e-6);
            assert_eq!(soft_limit(-input), -output);
            previous = output;
        }
        assert!(soft_limit(1.2) < soft_limit(1.6), "tepeler düzleşmemeli");
        assert_eq!(soft_limit(f32::NAN), 0.0);
        assert_eq!(soft_limit(f32::INFINITY), 0.0);
    }

    fn dsp_peaks(dsp: &mut DspState, amplitude: f32) -> Vec<f32> {
        (0..48_000)
            .map(|i| {
                let phase = 2.0 * std::f32::consts::PI * 1_000.0 * i as f32 / 48_000.0;
                let s = amplitude * phase.sin();
                dsp.process_frame(s, s).0
            })
            .skip(24_000)
            .collect()
    }

    #[test]
    fn untouched_full_scale_audio_bypasses_the_limiter() {
        let ctrl = SpatialAudioController::new(false, SpatialMode::Off);
        let mut dsp = DspState::new(48_000, ctrl);
        for sample in [1.0, -1.0, 0.97, -0.93, 0.2] {
            assert_eq!(dsp.process_frame(sample, -sample), (sample, -sample));
        }
    }

    #[test]
    fn eq_boost_and_spatial_output_are_limited_without_flat_tops() {
        let ctrl = SpatialAudioController::new(false, SpatialMode::Off);
        let mut boosted = DspState::new(48_000, ctrl.clone());
        boosted.eq_enabled = true;
        boosted.preamp_db = 3.0;
        let output = dsp_peaks(&mut boosted, 0.9);
        let peak = output.iter().fold(0.0_f32, |m, s| m.max(s.abs()));
        assert!(peak > LIMITER_THRESHOLD && peak < 1.0, "{peak}");
        assert!(output.iter().all(|s| s.abs() < 1.0));

        let spatial = SpatialAudioController::new(true, SpatialMode::ConcertHall);
        let mut wide = DspState::new(48_000, spatial);
        let output = dsp_peaks(&mut wide, 1.0);
        assert!(output.iter().all(|s| s.abs() < 1.0));
    }

    #[test]
    fn reported_format_follows_the_opened_sample_format() {
        assert_eq!(sample_format_label(SampleFormat::I16), "16-bit");
        assert_eq!(sample_format_label(SampleFormat::I32), "32-bit");
        assert_eq!(sample_format_label(SampleFormat::F32), "32-bit float");
        assert_eq!(sample_format_bits(SampleFormat::F32), 32);

        let best = |bits| {
            [SampleFormat::I16, SampleFormat::I32, SampleFormat::F32]
                .into_iter()
                .max_by_key(|f| format_score(*f, bits))
                .unwrap()
        };
        assert_eq!(best(Some(16)), SampleFormat::I16);
        assert_eq!(best(Some(24)), SampleFormat::I32);
        assert_eq!(best(Some(32)), SampleFormat::F32);
        assert_eq!(best(None), SampleFormat::F32);
    }

    #[test]
    fn diagnostics_claim_no_format_before_a_stream_opens() {
        let diag = AudioDiagnostics::default();
        assert_eq!((diag.sample_rate, diag.bit_depth, diag.channels), (0, 0, 0));
        assert!(!diag.badge.contains("192"));
        assert!(!diag.exclusive_verified);
    }

    #[test]
    fn pending_load_failure_only_applies_to_the_awaited_track() {
        let playing = AtomicBool::new(false);
        let mut rb = loading_ring();
        rb.active_track_id = 3;

        assert!(!rb.fail_pending_load(2, &playing));
        assert!(rb.loading);
        assert!(rb.fail_pending_load(3, &playing));
        assert!(!rb.loading && !rb.reports_playing(&playing));
        assert!(!rb.decoding_finished);
        assert!(!rb.fail_pending_load(3, &playing));
    }

    fn flac_source(bits: Option<u32>, sample_rate: Option<u32>) -> SourceInfo {
        let mut params = CodecParameters::new();
        params.for_codec(CODEC_TYPE_FLAC);
        params.bits_per_sample = bits;
        params.sample_rate = sample_rate;
        SourceInfo::detect(&params)
    }

    #[test]
    fn missing_source_properties_are_reported_as_unknown() {
        let mut params = CodecParameters::new();
        params.for_codec(CODEC_TYPE_MP3).with_sample_rate(44_100);
        let mp3 = SourceInfo::detect(&params);
        assert_eq!((mp3.codec, mp3.bits), ("MP3", None));
        assert_eq!(
            AudioEngine::compose_badge(Some(&mp3), 48_000, "32-bit float"),
            "MP3 • unknown / 44.1 kHz → 32-bit float / 48 kHz"
        );

        let bare = SourceInfo::detect(&CodecParameters::new());
        assert_eq!(
            AudioEngine::compose_badge(Some(&bare), 48_000, "16-bit"),
            "unknown • unknown / unknown → 16-bit / 48 kHz"
        );
        let line = source_diagnostic_line(1, &bare, None, "");
        assert!(line.contains(
            "codec=unknown bit_depth=unknown sample_rate=unknown fallback=unknown \
             deezer_label=unknown"
        ));
        assert_eq!(flac_source(Some(0), Some(0)), flac_source(None, None));
    }

    #[test]
    fn diagnostic_line_reports_source_and_never_echoes_free_text() {
        let source = flac_source(Some(24), Some(96_000));
        assert_eq!(
            source_diagnostic_line(42, &source, Some(true), "FLAC"),
            "[AudioEngine Linux] Kaynak teşhisi: track=42 codec=FLAC bit_depth=24-bit \
             sample_rate=96000 Hz fallback=yes deezer_label=FLAC"
        );
        let line = source_diagnostic_line(
            42,
            &source,
            Some(false),
            "https://cdn.example/stream?token=gizli",
        );
        assert!(line.contains("fallback=no deezer_label=unknown"));
        assert!(!line.contains("http") && !line.contains("gizli"));
    }

    #[test]
    fn codec_comes_from_the_stream_even_when_the_label_says_otherwise() {
        let stream =
            MediaSourceStream::new(Box::new(Cursor::new(test_flac(3, 3))), Default::default());
        let mut hint = symphonia::core::probe::Hint::new();
        hint.with_extension("mp3");
        let probed = symphonia::default::get_probe()
            .format(&hint, stream, &Default::default(), &Default::default())
            .expect("probe");

        let source = SourceInfo::detect(&probed.format.tracks()[0].codec_params);
        assert_eq!(source, flac_source(Some(16), Some(44_100)));
    }

    fn ranges(entries: &[(SampleFormat, u32, u32)]) -> Vec<ConfigRange> {
        entries
            .iter()
            .map(|&(format, min_rate, max_rate)| ConfigRange {
                format,
                channels: 2,
                min_rate,
                max_rate,
            })
            .collect()
    }

    fn opened(rate: u32, format: SampleFormat) -> AudioDiagnostics {
        AudioDiagnostics {
            sample_rate: rate,
            bit_depth: sample_format_bits(format),
            format_label: sample_format_label(format),
            ..Default::default()
        }
    }

    #[test]
    fn requesting_24_bit_192_khz_selects_and_reports_consistently() {
        use SampleFormat::{F32, I16, I32};
        let (rate, bits) = (LinuxSampleRate::Hz192000, LinuxBitDepth::Bit24);
        let check = |entries: &[(SampleFormat, u32, u32)]| {
            let (sr, format, channels) =
                pick_output_format(ranges(entries), rate, bits).expect("aday");
            assert_eq!(channels, 2);
            let status = output_request_status(rate, bits, &opened(sr, format));
            (sr, format, status)
        };

        // Tam destek: 24-bit, 32-bit akış içinde taşınır.
        assert_eq!(
            check(&[
                (I16, 44_100, 192_000),
                (I32, 44_100, 192_000),
                (F32, 44_100, 192_000)
            ]),
            (192_000, I32, OutputRequestStatus::CarriedIn32Bit)
        );
        // Aygıt 48 kHz ile sınırlı: istek karşılanmadı.
        assert_eq!(
            check(&[(I16, 44_100, 48_000), (I32, 44_100, 48_000)]),
            (48_000, I32, OutputRequestStatus::Unmet)
        );
        // Hız önceliklidir; yalnız 16-bit 192 kHz varsa bit isteği karşılanmaz.
        assert_eq!(
            check(&[(I16, 192_000, 192_000), (I32, 48_000, 48_000)]),
            (192_000, I16, OutputRequestStatus::Unmet)
        );
    }

    #[test]
    fn request_status_covers_float_auto_and_closed_output() {
        use LinuxBitDepth as Bits;
        use LinuxSampleRate as Rate;
        use OutputRequestStatus::{AsRequested, Unmet};
        let status =
            |rate, bits, format| output_request_status(rate, bits, &opened(48_000, format));

        assert_eq!(
            status(Rate::Auto, Bits::Auto, SampleFormat::I16),
            AsRequested
        );
        assert_eq!(
            status(Rate::Hz48000, Bits::Bit16, SampleFormat::I16),
            AsRequested
        );
        assert_eq!(status(Rate::Auto, Bits::Bit16, SampleFormat::I32), Unmet);
        assert_eq!(
            status(Rate::Auto, Bits::Bit32, SampleFormat::F32),
            AsRequested
        );
        assert_eq!(status(Rate::Auto, Bits::Bit32, SampleFormat::I32), Unmet);
        assert_eq!(
            output_request_status(Rate::Hz192000, Bits::Bit24, &AudioDiagnostics::default()),
            AsRequested
        );
    }

    fn ring_mid_track(sr: u32, played_secs: u64, buffered_secs: u64) -> RingBufferState {
        let mut rb = RingBufferState::new(sr);
        rb.active_track_id = 7;
        rb.decoding_finished = false;
        rb.played_frames = sr as u64 * played_secs;
        rb.total_frames = sr as u64 * 180;
        rb.samples.extend(std::iter::repeat_n(
            0.1,
            sr as usize * 2 * buffered_secs as usize,
        ));
        rb
    }

    #[test]
    fn rate_change_flushes_stale_audio_and_keeps_position_in_seconds() {
        let has_seek = AtomicBool::new(false);
        let seek_ms = AtomicU64::new(0);
        let mut rb = ring_mid_track(192_000, 10, 4);

        assert!(retarget_ring(&mut rb, 48_000, &has_seek, &seek_ms));

        assert!(rb.samples.is_empty(), "eski hızdaki örnekler atılmalı");
        assert_eq!(rb.buffer_sample_rate, 48_000);
        assert_eq!(rb.played_frames, 48_000 * 10);
        assert_eq!(rb.total_frames, 48_000 * 180);
        assert!(
            !rb.decoding_finished,
            "tampon boşken parça bitmiş sayılmamalı"
        );
        assert!(has_seek.load(Ordering::SeqCst));
        assert_eq!(seek_ms.load(Ordering::SeqCst), 10_000);
    }

    #[test]
    fn rate_change_keeps_pending_user_seek_target() {
        let has_seek = AtomicBool::new(true);
        let seek_ms = AtomicU64::new(42_000);
        let mut rb = ring_mid_track(44_100, 3, 2);

        assert!(retarget_ring(&mut rb, 96_000, &has_seek, &seek_ms));
        assert_eq!(seek_ms.load(Ordering::SeqCst), 42_000);
        assert!(has_seek.load(Ordering::SeqCst));
    }

    #[test]
    fn rate_change_while_idle_or_unchanged_requests_no_resync() {
        let has_seek = AtomicBool::new(false);
        let seek_ms = AtomicU64::new(0);

        let mut idle = RingBufferState::new(192_000);
        assert!(retarget_ring(&mut idle, 48_000, &has_seek, &seek_ms));
        assert_eq!(idle.buffer_sample_rate, 48_000);
        assert!(idle.decoding_finished);
        assert!(!has_seek.load(Ordering::SeqCst));

        let mut same = ring_mid_track(48_000, 5, 1);
        let buffered = same.samples.len();
        assert!(!retarget_ring(&mut same, 48_000, &has_seek, &seek_ms));
        assert_eq!(same.samples.len(), buffered);
        assert_eq!(same.played_frames, 48_000 * 5);
        assert!(!has_seek.load(Ordering::SeqCst));
    }

    #[test]
    fn push_rejects_frames_from_old_rate_or_old_track() {
        let ring = Mutex::new(ring_mid_track(48_000, 0, 0));
        let generation = ring.lock().unwrap().track_generation;
        let frames = [(0.5, -0.5); 4];

        assert_eq!(
            push_frames(&ring, generation, 192_000, &frames),
            PushOutcome::StaleRate
        );
        assert!(ring.lock().unwrap().samples.is_empty());

        assert_eq!(
            push_frames(&ring, generation, 48_000, &frames),
            PushOutcome::Pushed
        );
        assert_eq!(ring.lock().unwrap().samples.len(), 8);

        assert_eq!(
            push_frames(&ring, generation + 1, 48_000, &frames),
            PushOutcome::TrackChanged
        );
    }

    #[test]
    fn end_of_track_is_not_marked_while_a_seek_is_pending() {
        let ring = Mutex::new(ring_mid_track(48_000, 0, 0));
        let generation = ring.lock().unwrap().track_generation;

        let pending = AtomicBool::new(true);
        mark_decoding_finished(&ring, generation, &pending);
        assert!(!ring.lock().unwrap().decoding_finished);

        let none = AtomicBool::new(false);
        mark_decoding_finished(&ring, generation, &none);
        assert!(ring.lock().unwrap().decoding_finished);
    }

    fn resample_whole(input: &[(f32, f32)], src: u32, dst: u32) -> Vec<(f32, f32)> {
        let mut resampler = SincResampler::new(src, dst);
        let mut out = Vec::new();
        resampler.process(input, &mut out);
        resampler.flush(&mut out);
        out
    }

    fn resample_packets(
        input: &[(f32, f32)],
        src: u32,
        dst: u32,
        packet: usize,
    ) -> Vec<(f32, f32)> {
        let mut resampler = SincResampler::new(src, dst);
        let mut out = Vec::new();
        for chunk in input.chunks(packet) {
            resampler.process(chunk, &mut out);
        }
        resampler.flush(&mut out);
        out
    }

    #[test]
    fn sinc_resampler_preserves_constant_stereo_and_resamples_frame_count() {
        let input = vec![(0.25, -0.5); 441];
        let output = resample_whole(&input, 44_100, 88_200);

        assert_eq!(output.len(), 882);
        assert!(
            output
                .iter()
                .all(|(left, right)| (left - 0.25).abs() < 1e-5 && (right + 0.5).abs() < 1e-5)
        );
    }

    #[test]
    fn packetized_resampling_matches_whole_signal_and_stays_continuous() {
        const SRC: u32 = 44_100;
        const FREQ: f64 = 1_000.0;
        const AMP: f64 = 0.5;
        let two_pi = 2.0 * std::f64::consts::PI;

        let n = SRC as usize; // 1 saniye
        let input: Vec<(f32, f32)> = (0..n)
            .map(|i| {
                let s = (AMP * (two_pi * FREQ * i as f64 / SRC as f64).sin()) as f32;
                (s, -s)
            })
            .collect();

        for dst in [48_000u32, 88_200, 96_000, 192_000] {
            let whole = resample_whole(&input, SRC, dst);
            let expected_len = (n as u64 * dst as u64).div_ceil(SRC as u64) as usize;
            assert_eq!(whole.len(), expected_len, "{SRC}->{dst} uzunluk");

            for packet in [1152usize, 4096, 333, 1] {
                let packetized = resample_packets(&input, SRC, dst, packet);
                assert_eq!(
                    packetized, whole,
                    "{SRC}->{dst} paket={packet}: paketli çıkış tüm sinyalle aynı değil"
                );
            }

            // Süreklilik: kenarlar dışında ideal sinüse yakın ve ani sıçrama yok.
            let edge = 64;
            let w = two_pi * FREQ / dst as f64;
            let max_clean_jump = AMP * w * w;
            let mut max_err: f64 = 0.0;
            let mut max_jump: f64 = 0.0;
            for i in edge..whole.len() - edge {
                let ideal = AMP * (w * i as f64).sin();
                max_err = max_err.max((whole[i].0 as f64 - ideal).abs());
                max_err = max_err.max((whole[i].1 as f64 + ideal).abs());
                let jump = (whole[i + 1].0 - 2.0 * whole[i].0 + whole[i - 1].0).abs() as f64;
                max_jump = max_jump.max(jump);
            }
            assert!(
                max_err < 1e-3,
                "{SRC}->{dst}: ideal sinüsten sapma {max_err}"
            );
            assert!(
                max_jump < max_clean_jump * 1.05 + 1e-4,
                "{SRC}->{dst}: süreksizlik {max_jump} > {max_clean_jump}"
            );
        }
    }

    #[test]
    fn passthrough_and_reset_keep_frame_accounting() {
        let input: Vec<(f32, f32)> = (0..1000).map(|i| (i as f32, -(i as f32))).collect();
        assert_eq!(resample_packets(&input, 48_000, 48_000, 128), input);

        let mut resampler = SincResampler::new(44_100, 48_000);
        let mut first = Vec::new();
        resampler.process(&input, &mut first);
        resampler.reset();
        let mut after_reset = Vec::new();
        resampler.process(&input, &mut after_reset);
        assert_eq!(first, after_reset);
    }

    /// Bu makinede cpal'in döndürdüğü gerçek liste (49 girdi).
    const REAL_DEVICES: &[&str] = &[
        "lavrate",
        "samplerate",
        "speexrate",
        "pipewire",
        "pulse",
        "speex",
        "upmix",
        "vdownmix",
        "default",
        "hw:CARD=PCH,DEV=0",
        "hw:CARD=PCH,DEV=3",
        "hw:CARD=PCH,DEV=7",
        "hw:CARD=PCH,DEV=8",
        "hw:CARD=PCH,DEV=9",
        "plughw:CARD=PCH,DEV=0",
        "plughw:CARD=PCH,DEV=3",
        "plughw:CARD=PCH,DEV=7",
        "plughw:CARD=PCH,DEV=8",
        "plughw:CARD=PCH,DEV=9",
        "sysdefault:CARD=PCH",
        "front:CARD=PCH,DEV=0",
        "surround40:CARD=PCH,DEV=0",
        "surround51:CARD=PCH,DEV=0",
        "surround71:CARD=PCH,DEV=0",
        "hdmi:CARD=PCH,DEV=0",
        "hdmi:CARD=PCH,DEV=1",
        "hdmi:CARD=PCH,DEV=2",
        "hdmi:CARD=PCH,DEV=3",
        "dmix:CARD=PCH,DEV=0",
        "dmix:CARD=PCH,DEV=3",
        "dmix:CARD=PCH,DEV=7",
        "dmix:CARD=PCH,DEV=8",
        "dmix:CARD=PCH,DEV=9",
        "hw:CARD=NVidia,DEV=3",
        "hw:CARD=NVidia,DEV=7",
        "hw:CARD=NVidia,DEV=8",
        "hw:CARD=NVidia,DEV=9",
        "plughw:CARD=NVidia,DEV=3",
        "plughw:CARD=NVidia,DEV=7",
        "plughw:CARD=NVidia,DEV=8",
        "plughw:CARD=NVidia,DEV=9",
        "hdmi:CARD=NVidia,DEV=0",
        "hdmi:CARD=NVidia,DEV=1",
        "hdmi:CARD=NVidia,DEV=2",
        "hdmi:CARD=NVidia,DEV=3",
        "dmix:CARD=NVidia,DEV=3",
        "dmix:CARD=NVidia,DEV=7",
        "dmix:CARD=NVidia,DEV=8",
        "dmix:CARD=NVidia,DEV=9",
    ];

    const REAL_CARDS: &str = " 0 [PCH            ]: HDA-Intel - HDA Intel PCH
                      HDA Intel PCH at 0x6203130000 irq 167
 1 [NVidia         ]: HDA-Intel - HDA NVidia
                      HDA NVidia at 0x48000000 irq 17
";

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_proc_asound_cards() {
        let cards = parse_asound_cards(REAL_CARDS);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].id, "PCH");
        assert_eq!(cards[0].long_name, "HDA Intel PCH");
        assert!(!cards[0].usb);
        assert_eq!(cards[1].id, "NVidia");
        let usb = parse_asound_cards(" 2 [Device         ]: USB-Audio - USB Audio Device\n");
        assert!(usb[0].usb);
        assert_eq!(usb[0].long_name, "USB Audio Device");
    }

    #[test]
    fn curates_real_device_list_to_one_speaker_entry() {
        let out = curate_output_devices(&names(REAL_DEVICES), &parse_asound_cards(REAL_CARDS));
        // 49 ham girdiden yalnızca dahili kartın hoparlör/kulaklık çıkışı kalır;
        // NVidia kartında yalnızca HDMI/ham çıkış var, gizlenir.
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].id, "front:CARD=PCH,DEV=0");
        assert_eq!(out[0].name, "HDA Intel PCH");
        for d in &out {
            for hidden in ["hw:", "plughw:", "hdmi:", "dmix:", "surround"] {
                assert!(!d.id.starts_with(hidden), "{}", d.id);
            }
            assert!(!["pipewire", "pulse", "default"].contains(&d.id.as_str()));
        }
    }

    #[test]
    fn keeps_usb_and_bluetooth_outputs() {
        let raw = names(&[
            "pipewire",
            "default",
            "hw:CARD=PCH,DEV=0",
            "front:CARD=PCH,DEV=0",
            "hw:CARD=Device,DEV=0",
            "plughw:CARD=Device,DEV=0",
            "sysdefault:CARD=Device",
            "front:CARD=Device,DEV=0",
            "iec958:CARD=Device,DEV=0",
            "hw:CARD=Dac,DEV=0",
            "plughw:CARD=Dac,DEV=0",
            "bluealsa:DEV=00:1B:66:AA:BB:CC,PROFILE=a2dp",
        ]);
        let cards = parse_asound_cards(
            " 0 [PCH            ]: HDA-Intel - HDA Intel PCH
 2 [Device         ]: USB-Audio - USB Audio Device
 3 [Dac            ]: USB-Audio - Topping D10
",
        );
        let out = curate_output_devices(&raw, &cards);
        let ids: Vec<&str> = out.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "front:CARD=PCH,DEV=0",
                "front:CARD=Device,DEV=0",
                // Yalnız hw/plughw sunan USB DAC: son çare plughw.
                "plughw:CARD=Dac,DEV=0",
                "bluealsa:DEV=00:1B:66:AA:BB:CC,PROFILE=a2dp",
            ]
        );
        assert_eq!(out[1].name, "USB Audio Device (USB)");
        assert_eq!(out[2].name, "Topping D10 (USB)");
        assert_eq!(out[3].name, "Bluetooth (00:1B:66:AA:BB:CC)");
    }

    #[test]
    fn busy_devices_stay_listed_while_their_card_is_plugged_in() {
        let cards = parse_asound_cards(REAL_CARDS);
        let known = names(&["default", "front:CARD=PCH,DEV=0", "bluealsa:DEV=AA"]);
        // PCH meşgul olduğu için cpal onu atladı; Bluetooth gerçekten gitti.
        let fresh = names(&["default", "sysdefault:CARD=New"]);
        assert_eq!(
            super::merge_device_names(&known, &fresh, &cards),
            names(&["default", "front:CARD=PCH,DEV=0", "sysdefault:CARD=New"])
        );
        // Kart çıkarılınca adı da düşer.
        assert_eq!(super::merge_device_names(&known, &fresh, &[]), fresh);
    }

    #[test]
    fn falls_back_to_card_id_without_proc_info() {
        let out = curate_output_devices(&names(&["sysdefault:CARD=Generic"]), &[]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "sysdefault:CARD=Generic");
        assert_eq!(out[0].name, "Generic");
    }
}

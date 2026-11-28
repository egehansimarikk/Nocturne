use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum SpatialMode {
    #[default]
    Off = 0,
    Subtle = 1,
    Studio = 2,
    FrontStage = 3,
    WideStage = 4,
    ConcertHall = 5,
}

impl SpatialMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Subtle,
            2 => Self::Studio,
            3 => Self::FrontStage,
            4 => Self::WideStage,
            5 => Self::ConcertHall,
            _ => Self::Off,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Subtle => "Subtle Crossfeed",
            Self::Studio => "Studio Monitor",
            Self::FrontStage => "Front Stage (IEM)",
            Self::WideStage => "3D Wide Stage",
            Self::ConcertHall => "3D Concert Hall",
        }
    }
}

#[derive(Clone)]
pub struct SpatialAudioController {
    enabled: Arc<AtomicBool>,
    mode: Arc<AtomicU8>,
}

impl SpatialAudioController {
    pub fn new(enabled: bool, mode: SpatialMode) -> Self {
        let initial_mode = if mode == SpatialMode::Off {
            SpatialMode::Studio
        } else {
            mode
        };
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
            mode: Arc::new(AtomicU8::new(initial_mode as u8)),
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn set_mode(&self, mode: SpatialMode) {
        if mode == SpatialMode::Off {
            self.enabled.store(false, Ordering::SeqCst);
        } else {
            self.mode.store(mode as u8, Ordering::SeqCst);
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn mode(&self) -> SpatialMode {
        SpatialMode::from_u8(self.mode.load(Ordering::Relaxed))
    }

    pub fn active_mode(&self) -> SpatialMode {
        if !self.is_enabled() {
            SpatialMode::Off
        } else {
            let m = self.mode();
            if m == SpatialMode::Off {
                SpatialMode::Studio
            } else {
                m
            }
        }
    }
}

const MAX_DELAY_SAMPLES: usize = 16384; // ~340ms @ 48kHz

pub struct SpatialDspEngine {
    sample_rate: f32,
    delay_l: Vec<f32>,
    delay_r: Vec<f32>,
    write_idx: usize,
    // Crossfeed low-pass durumları
    cf_lp_l: f32,
    cf_lp_r: f32,
    // Hava / yansıma sönümleme filtreleri
    air_lp_l: f32,
    air_lp_r: f32,
    // Yumuşak mod geçişi için wet/dry zarfı
    wet_smooth: f32,
}

impl SpatialDspEngine {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(8000) as f32,
            delay_l: vec![0.0; MAX_DELAY_SAMPLES],
            delay_r: vec![0.0; MAX_DELAY_SAMPLES],
            write_idx: 0,
            cf_lp_l: 0.0,
            cf_lp_r: 0.0,
            air_lp_l: 0.0,
            air_lp_r: 0.0,
            wet_smooth: 0.0,
        }
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        self.sample_rate = sample_rate.max(8000) as f32;
        self.reset();
    }

    /// Gecikme hatlarını ve filtre durumunu temizler (süreksiz akıştan sonra).
    pub fn reset(&mut self) {
        self.delay_l.fill(0.0);
        self.delay_r.fill(0.0);
        self.write_idx = 0;
        self.cf_lp_l = 0.0;
        self.cf_lp_r = 0.0;
        self.air_lp_l = 0.0;
        self.air_lp_r = 0.0;
    }

    #[inline]
    fn read_delay(&self, buf: &[f32], delay_ms: f32) -> f32 {
        let delay_samples =
            ((delay_ms * 0.001 * self.sample_rate) as usize).clamp(1, MAX_DELAY_SAMPLES - 2);
        let idx = (self.write_idx + MAX_DELAY_SAMPLES - delay_samples) % MAX_DELAY_SAMPLES;
        buf[idx]
    }

    #[inline]
    pub fn process_frame(&mut self, l: f32, r: f32, mode: SpatialMode) -> (f32, f32) {
        let target_wet = if mode == SpatialMode::Off { 0.0 } else { 1.0 };
        self.wet_smooth += (target_wet - self.wet_smooth) * 0.002;

        // Mevcut örneği gecikme hattına yaz
        self.delay_l[self.write_idx] = l;
        self.delay_r[self.write_idx] = r;

        if self.wet_smooth < 0.0005 && mode == SpatialMode::Off {
            self.write_idx = (self.write_idx + 1) % MAX_DELAY_SAMPLES;
            return (l, r);
        }

        // Mod parametreleri:
        // (width, crossfeed_gain, cf_delay_ms, early1_ms, early2_ms, early_gain, air_damp)
        let (width, cf_gain, cf_delay_ms, er1_ms, er2_ms, er_gain, air_coeff) = match mode {
            SpatialMode::Off => (1.0, 0.0, 0.3, 12.0, 22.0, 0.0, 0.45),
            SpatialMode::Subtle => (1.12, 0.22, 0.32, 11.0, 19.0, 0.07, 0.42),
            SpatialMode::Studio => (1.24, 0.28, 0.38, 14.5, 26.0, 0.14, 0.36),
            SpatialMode::FrontStage => (1.36, 0.34, 0.45, 18.0, 31.0, 0.19, 0.32),
            SpatialMode::WideStage => (1.58, 0.20, 0.55, 24.0, 43.0, 0.24, 0.28),
            SpatialMode::ConcertHall => (1.72, 0.24, 0.65, 36.0, 68.0, 0.34, 0.22),
        };

        // 1. Mid / Side Sahne Genişletme
        let mid = 0.5 * (l + r);
        let side = 0.5 * (l - r) * width;
        let wide_l = mid + side;
        let wide_r = mid - side;

        // 2. HRTF / BS2B Kulak Arası Gecikmeli Low-Pass Crossfeed
        let delayed_l_for_r = self.read_delay(&self.delay_l, cf_delay_ms);
        let delayed_r_for_l = self.read_delay(&self.delay_r, cf_delay_ms);
        let cf_alpha = (2.0 * std::f32::consts::PI * 720.0 / self.sample_rate).clamp(0.01, 0.95);
        self.cf_lp_l += cf_alpha * (delayed_r_for_l - self.cf_lp_l);
        self.cf_lp_r += cf_alpha * (delayed_l_for_r - self.cf_lp_r);

        // 3. Oda / Salon Erken Yansımaları (Çapraz + Aynı Kanal)
        let er_l = self.read_delay(&self.delay_l, er1_ms) * 0.65
            + self.read_delay(&self.delay_r, er2_ms) * 0.55;
        let er_r = self.read_delay(&self.delay_r, er1_ms * 1.07) * 0.65
            + self.read_delay(&self.delay_l, er2_ms * 1.05) * 0.55;

        self.air_lp_l += air_coeff * (er_l - self.air_lp_l);
        self.air_lp_r += air_coeff * (er_r - self.air_lp_r);

        // 4. Birleştirme ve kazanç dengeleme (clipping önleme)
        let wet_l = (wide_l + self.cf_lp_l * cf_gain + self.air_lp_l * er_gain) * 0.90;
        let wet_r = (wide_r + self.cf_lp_r * cf_gain + self.air_lp_r * er_gain) * 0.90;

        self.write_idx = (self.write_idx + 1) % MAX_DELAY_SAMPLES;

        let w = self.wet_smooth;
        let out_l = l * (1.0 - w) + wet_l * w;
        let out_r = r * (1.0 - w) + wet_r * w;
        (out_l, out_r)
    }
}

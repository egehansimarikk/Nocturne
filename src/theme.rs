use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ThemeId {
    #[default]
    Obsidian,
    Amoled,
    Nebula,
    WarmVinyl,
    NordicSlate,
}

/// Bir temanın tüm renkleri.
///
/// Yüzeyler Material benzeri bir ton hiyerarşisi izler: her seviye bir
/// öncekinden belirgin biçimde daha açıktır (bkz. [`SURFACE_STEPS`]).
/// `bg_*` / `border_*` / `modal_bg` alanları eski çağrı noktaları için
/// korunur ve yeni ton alanlarından doldurulur.
#[derive(Debug, Clone, Copy)]
pub struct ThemePalette {
    // --- Ton hiyerarşisi (koyudan açığa) ---------------------------------
    /// Uygulama zemini; yüzen panellerin arasındaki boşluk.
    pub surface: u32,
    /// Kenar çubuğu, sağ panel, üst ve alt çubuk gibi büyük bölmeler.
    pub surface_low: u32,
    /// Bölmelerin içindeki kartlar ve satırlar.
    pub surface_container: u32,
    /// Çipler, düğmeler ve üzerine gelinen satırlar.
    pub surface_high: u32,
    /// Basılı/üstte kalan öğeler.
    pub surface_highest: u32,

    // --- Vurgu ----------------------------------------------------------
    /// Seçili hap, çalan parça gibi etkin öğelerin zemini.
    pub primary_container: u32,
    /// `primary_container` üzerindeki metin/ikon.
    pub on_primary_container: u32,
    /// Dolu vurgu düğmesi (`accent`) üzerindeki metin/ikon.
    pub on_accent: u32,

    // --- Çizgiler -------------------------------------------------------
    /// Kartlar üzerindeki ince ayraç.
    pub outline_variant: u32,
    /// Odak ve çerçeveli düğmeler için belirgin çizgi.
    pub outline: u32,

    // --- Durum renkleri -------------------------------------------------
    pub danger: u32,
    pub danger_container: u32,
    pub on_danger_container: u32,
    pub success: u32,
    pub success_container: u32,
    pub on_success_container: u32,
    /// Bekleyen/uyarı durumu (onay bekleniyor, indiriliyor).
    pub warning: u32,
    pub warning_container: u32,
    pub on_warning_container: u32,

    // --- Eski adlar (yeni tonlardan türetilir) --------------------------
    pub bg_root: u32,
    pub bg_topbar: u32,
    pub bg_sidebar: u32,
    pub bg_panel: u32,
    pub bg_row: u32,
    pub bg_row_hover: u32,
    pub bg_row_active: u32,
    pub bg_chip: u32,
    pub bg_chip_hover: u32,
    pub border_subtle: u32,
    pub border_strong: u32,
    pub accent: u32,
    pub accent_bright: u32,
    pub accent_soft_text: u32,
    pub text_primary: u32,
    pub text_secondary: u32,
    pub text_muted: u32,
    pub modal_bg: u32,
}

/// Bir temanın elle seçilen tohum renkleri; geri kalan her şey bunlardan türetilir.
#[derive(Debug, Clone, Copy)]
struct ThemeSeed {
    bg_root: u32,
    accent: u32,
    accent_bright: u32,
    accent_soft_text: u32,
    text_primary: u32,
    text_secondary: u32,
    text_muted: u32,
}

/// Zeminin CIE L* değerine eklenen adımlar:
/// low, container, high, highest.
const SURFACE_STEPS: [f32; 4] = [3.5, 7.0, 11.0, 15.0];
/// Etkin hap zemini, zeminin bu kadar üstünde (vurgu tonunda).
const PRIMARY_CONTAINER_STEP: f32 = 17.0;
/// İnce ayraç ve belirgin çizgi seviyeleri.
const OUTLINE_VARIANT_STEP: f32 = 13.0;
const OUTLINE_STEP: f32 = 24.0;
/// Yüzey "kaldırma" rengine katılan vurgu oranı (Material ton renklendirmesi).
const SURFACE_TINT: f32 = 0.12;

const DANGER: u32 = 0xF87171;
const DANGER_SOURCE: u32 = 0xDC2626;
const ON_DANGER_CONTAINER: u32 = 0xFECACA;
const SUCCESS: u32 = 0x4ADE80;
const SUCCESS_SOURCE: u32 = 0x16A34A;
const ON_SUCCESS_CONTAINER: u32 = 0xBBF7D0;
const WARNING: u32 = 0xFBBF24;
const WARNING_SOURCE: u32 = 0xD97706;
const ON_WARNING_CONTAINER: u32 = 0xFEF3C7;

impl ThemeId {
    pub const ALL: [ThemeId; 5] = [
        ThemeId::Obsidian,
        ThemeId::Amoled,
        ThemeId::Nebula,
        ThemeId::WarmVinyl,
        ThemeId::NordicSlate,
    ];

    pub fn next(self) -> Self {
        match self {
            ThemeId::Obsidian => ThemeId::Amoled,
            ThemeId::Amoled => ThemeId::Nebula,
            ThemeId::Nebula => ThemeId::WarmVinyl,
            ThemeId::WarmVinyl => ThemeId::NordicSlate,
            ThemeId::NordicSlate => ThemeId::Obsidian,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemeId::Obsidian => "Obsidian",
            ThemeId::Amoled => "AMOLED",
            ThemeId::Nebula => "Nebula",
            ThemeId::WarmVinyl => "Vinyl",
            ThemeId::NordicSlate => "Nordic",
        }
    }

    pub fn full_name(self) -> &'static str {
        match self {
            ThemeId::Obsidian => "Nocturne Obsidian",
            ThemeId::Amoled => "AMOLED Pure Black",
            ThemeId::Nebula => "Midnight Nebula",
            ThemeId::WarmVinyl => "Studio Warm Vinyl",
            ThemeId::NordicSlate => "Nordic Slate",
        }
    }

    fn index(self) -> usize {
        match self {
            ThemeId::Obsidian => 0,
            ThemeId::Amoled => 1,
            ThemeId::Nebula => 2,
            ThemeId::WarmVinyl => 3,
            ThemeId::NordicSlate => 4,
        }
    }

    fn seed(self) -> ThemeSeed {
        match self {
            ThemeId::Obsidian => ThemeSeed {
                bg_root: 0x09090E,
                accent: 0x9333EA,
                accent_bright: 0xC084FC,
                accent_soft_text: 0xE9D5FF,
                text_primary: 0xF4F4F8,
                text_secondary: 0xA1A1B8,
                text_muted: 0x7A7A93,
            },
            ThemeId::Amoled => ThemeSeed {
                bg_root: 0x000000,
                accent: 0xA855F7,
                accent_bright: 0xD8B4FE,
                accent_soft_text: 0xF3E8FF,
                text_primary: 0xFFFFFF,
                text_secondary: 0xA3A3B2,
                text_muted: 0x74748A,
            },
            ThemeId::Nebula => ThemeSeed {
                bg_root: 0x0A0B1A,
                accent: 0x7C3AED,
                accent_bright: 0xA78BFA,
                accent_soft_text: 0xEDE9FE,
                text_primary: 0xF1F5F9,
                text_secondary: 0x94A3B8,
                text_muted: 0x71809A,
            },
            ThemeId::WarmVinyl => ThemeSeed {
                bg_root: 0x0F0C0A,
                accent: 0xD97706,
                accent_bright: 0xFBBF24,
                accent_soft_text: 0xFEF3C7,
                text_primary: 0xFAF5F0,
                text_secondary: 0xB8ABA0,
                text_muted: 0x8A7D72,
            },
            ThemeId::NordicSlate => ThemeSeed {
                bg_root: 0x0B111A,
                accent: 0x0284C7,
                accent_bright: 0x38BDF8,
                accent_soft_text: 0xE0F2FE,
                text_primary: 0xF1F5F9,
                text_secondary: 0x94A3B8,
                text_muted: 0x71809A,
            },
        }
    }

    /// Temanın paleti. Her render'da çağrıldığı için ilk çağrıda hesaplanıp önbelleğe alınır.
    pub fn palette(self) -> ThemePalette {
        static CACHE: OnceLock<[ThemePalette; 5]> = OnceLock::new();
        CACHE.get_or_init(|| ThemeId::ALL.map(|id| derive_palette(id.seed())))[self.index()]
    }
}

fn derive_palette(seed: ThemeSeed) -> ThemePalette {
    let base_l = lightness(seed.bg_root);
    // Yüzeyler zemin renginden, hafif vurgu katılmış açık bir renge doğru kaldırılır.
    let lift = mix(seed.text_primary, seed.accent, SURFACE_TINT);
    let surface_at = |step: f32| tone_toward(seed.bg_root, lift, base_l + step);

    let surface = seed.bg_root;
    let surface_low = surface_at(SURFACE_STEPS[0]);
    let surface_container = surface_at(SURFACE_STEPS[1]);
    let surface_high = surface_at(SURFACE_STEPS[2]);
    let surface_highest = surface_at(SURFACE_STEPS[3]);

    let primary_container = tone_toward(seed.bg_root, seed.accent, base_l + PRIMARY_CONTAINER_STEP);
    let outline_variant = surface_at(OUTLINE_VARIANT_STEP);
    let outline = surface_at(OUTLINE_STEP);

    let on_accent = best_contrast(seed.accent, &[0xFFFFFF, 0x0B0B10]);

    // Durum kapları zemin tonunda, durum rengine doğru karıştırılır.
    let danger_container = tone_toward(seed.bg_root, DANGER_SOURCE, base_l + 14.0);
    let success_container = tone_toward(seed.bg_root, SUCCESS_SOURCE, base_l + 14.0);
    let warning_container = tone_toward(seed.bg_root, WARNING_SOURCE, base_l + 14.0);

    ThemePalette {
        surface,
        surface_low,
        surface_container,
        surface_high,
        surface_highest,
        primary_container,
        on_primary_container: seed.accent_soft_text,
        on_accent,
        outline_variant,
        outline,
        danger: DANGER,
        danger_container,
        on_danger_container: ON_DANGER_CONTAINER,
        success: SUCCESS,
        success_container,
        on_success_container: ON_SUCCESS_CONTAINER,
        warning: WARNING,
        warning_container,
        on_warning_container: ON_WARNING_CONTAINER,

        bg_root: surface,
        bg_topbar: surface_low,
        bg_sidebar: surface_low,
        bg_panel: surface_container,
        bg_row: surface_container,
        bg_row_hover: surface_high,
        bg_row_active: primary_container,
        bg_chip: surface_high,
        bg_chip_hover: surface_highest,
        border_subtle: outline_variant,
        border_strong: outline,
        accent: seed.accent,
        accent_bright: seed.accent_bright,
        accent_soft_text: seed.accent_soft_text,
        text_primary: seed.text_primary,
        text_secondary: seed.text_secondary,
        text_muted: seed.text_muted,
        modal_bg: surface_low,
    }
}

// --- Renk matematiği -------------------------------------------------------

fn channels(hex: u32) -> [f32; 3] {
    [
        ((hex >> 16) & 0xFF) as f32 / 255.0,
        ((hex >> 8) & 0xFF) as f32 / 255.0,
        (hex & 0xFF) as f32 / 255.0,
    ]
}

fn pack(c: [f32; 3]) -> u32 {
    let to_u8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    (to_u8(c[0]) << 16) | (to_u8(c[1]) << 8) | to_u8(c[2])
}

/// `a`'dan `b`'ye `t` oranında sRGB karışımı.
pub(crate) fn mix(a: u32, b: u32, t: f32) -> u32 {
    let (ca, cb) = (channels(a), channels(b));
    pack([
        ca[0] + (cb[0] - ca[0]) * t,
        ca[1] + (cb[1] - ca[1]) * t,
        ca[2] + (cb[2] - ca[2]) * t,
    ])
}

/// WCAG göreli parlaklığı (0..1).
fn relative_luminance(hex: u32) -> f32 {
    let lin = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let [r, g, b] = channels(hex);
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// CIE L* algısal açıklık (0..100).
pub(crate) fn lightness(hex: u32) -> f32 {
    let y = relative_luminance(hex);
    if y > 216.0 / 24389.0 {
        116.0 * y.cbrt() - 16.0
    } else {
        y * 24389.0 / 27.0
    }
}

/// WCAG kontrast oranı (1..21).
pub(crate) fn contrast(a: u32, b: u32) -> f32 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// `from`'dan `toward`'a karıştırarak L* değeri `target_l`'ye en yakın rengi bulur.
/// `toward` ulaşılabilir en açık tondur; hedef ondan açıksa `toward` döner.
fn tone_toward(from: u32, toward: u32, target_l: f32) -> u32 {
    if lightness(toward) <= target_l {
        return toward;
    }
    let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
    for _ in 0..24 {
        let mid = (lo + hi) * 0.5;
        if lightness(mix(from, toward, mid)) < target_l {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    mix(from, toward, hi)
}

fn best_contrast(bg: u32, candidates: &[u32]) -> u32 {
    candidates
        .iter()
        .copied()
        .max_by(|&a, &b| contrast(bg, a).total_cmp(&contrast(bg, b)))
        .unwrap_or(0xFFFFFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Aynı yüzeyler arasında gözle ayırt edilebilir asgari L* farkı.
    const MIN_STEP: f32 = 3.0;

    #[test]
    fn surfaces_are_strictly_ordered_with_visible_steps() {
        for id in ThemeId::ALL {
            let p = id.palette();
            let ladder = [
                p.surface,
                p.surface_low,
                p.surface_container,
                p.surface_high,
                p.surface_highest,
            ];
            for pair in ladder.windows(2) {
                let step = lightness(pair[1]) - lightness(pair[0]);
                assert!(
                    step >= MIN_STEP,
                    "{}: surface step {step:.2} < {MIN_STEP} ({:06X} -> {:06X})",
                    id.label(),
                    pair[0],
                    pair[1]
                );
            }
        }
    }

    #[test]
    fn active_pill_stands_out_from_chips_and_hover() {
        for id in ThemeId::ALL {
            let p = id.palette();
            // Etkin hap, çip/hover yüzeyinden hem daha açık hem de renkli olmalı.
            assert!(
                lightness(p.primary_container) >= lightness(p.surface_high) + MIN_STEP,
                "{}: primary_container not lighter than surface_high",
                id.label()
            );
            assert_ne!(p.bg_row_active, p.bg_chip, "{}", id.label());
            assert_ne!(p.bg_row_active, p.bg_row_hover, "{}", id.label());
        }
    }

    #[test]
    fn outlines_sit_above_cards() {
        for id in ThemeId::ALL {
            let p = id.palette();
            assert!(lightness(p.outline_variant) > lightness(p.surface_container));
            assert!(lightness(p.outline) > lightness(p.outline_variant));
        }
    }

    #[test]
    fn text_contrast_meets_targets() {
        for id in ThemeId::ALL {
            let p = id.palette();
            let name = id.label();
            // Birincil metin, en açık yüzeyde bile 7:1 (AAA).
            for bg in [
                p.surface,
                p.surface_low,
                p.surface_container,
                p.surface_highest,
            ] {
                let c = contrast(p.text_primary, bg);
                assert!(c >= 7.0, "{name}: text_primary on {bg:06X} = {c:.2}");
            }
            // İkincil metin, kart ve çiplerde 4.5:1 (AA).
            for bg in [p.surface_low, p.surface_container, p.surface_high] {
                let c = contrast(p.text_secondary, bg);
                assert!(c >= 4.5, "{name}: text_secondary on {bg:06X} = {c:.2}");
            }
            // Soluk metin (süre, sayaç, etiket) kart ve bölmelerde 3:1.
            for bg in [p.surface_low, p.surface_container] {
                let c = contrast(p.text_muted, bg);
                assert!(c >= 3.0, "{name}: text_muted on {bg:06X} = {c:.2}");
            }
            let c = contrast(p.on_primary_container, p.primary_container);
            assert!(c >= 4.5, "{name}: on_primary_container = {c:.2}");
            let c = contrast(p.on_accent, p.accent);
            assert!(c >= 4.5, "{name}: on_accent = {c:.2}");
            let c = contrast(p.on_danger_container, p.danger_container);
            assert!(c >= 4.5, "{name}: on_danger_container = {c:.2}");
            let c = contrast(p.on_success_container, p.success_container);
            assert!(c >= 4.5, "{name}: on_success_container = {c:.2}");
            let c = contrast(p.on_warning_container, p.warning_container);
            assert!(c >= 4.5, "{name}: on_warning_container = {c:.2}");
            // Durum renkleri, ayarlar kartlarında metin/nokta olarak okunur.
            for (label, color) in [
                ("success", p.success),
                ("warning", p.warning),
                ("danger", p.danger),
            ] {
                let c = contrast(color, p.surface_container);
                assert!(c >= 4.5, "{name}: {label} on card = {c:.2}");
            }
            // Ayarlardaki "Açık" anahtarları: başarı kabı üzerinde birincil metin.
            let c = contrast(p.text_primary, p.success_container);
            assert!(
                c >= 4.5,
                "{name}: text_primary on success_container = {c:.2}"
            );
        }
    }

    #[test]
    fn legacy_aliases_follow_new_tones() {
        for id in ThemeId::ALL {
            let p = id.palette();
            assert_eq!(p.bg_root, p.surface);
            assert_eq!(p.bg_sidebar, p.surface_low);
            assert_eq!(p.bg_panel, p.surface_container);
            assert_eq!(p.bg_row_active, p.primary_container);
            assert_eq!(p.border_subtle, p.outline_variant);
        }
    }

    #[test]
    fn color_math_sanity() {
        assert_eq!(mix(0x000000, 0xFFFFFF, 0.0), 0x000000);
        assert_eq!(mix(0x000000, 0xFFFFFF, 1.0), 0xFFFFFF);
        assert!((contrast(0x000000, 0xFFFFFF) - 21.0).abs() < 0.01);
        assert!(lightness(0x000000) < 0.01);
        assert!((lightness(0xFFFFFF) - 100.0).abs() < 0.1);
        let t = tone_toward(0x101010, 0xFFFFFF, 30.0);
        assert!((lightness(t) - 30.0).abs() < 0.5);
    }
}

//! Ortak arayüz ölçüleri ve küçük yapı taşları.
//!
//! Ana sayfa, liste görünümü ve kenar çubuğu aynı tipografi/boşluk ölçeğini
//! buradan okur; böylece satırlar ve kartlar görünümler arasında hizalı kalır.

use std::sync::Arc;

use gpui::{
    Div, ElementId, FontFeatures, FontWeight, InteractiveElement, IntoElement, ParentElement, Rgba,
    SharedString, Stateful, StatefulInteractiveElement, Styled, div, px, rgb, rgba,
};

use crate::icons::lucide_icon;
use crate::theme::ThemePalette;

// --- Boşluk ölçeği -------------------------------------------------------

/// Ana sayfadaki bölümler arası dikey boşluk.
pub const SECTION_GAP: f32 = 24.0;
/// Bölüm başlığı ile içeriği arasındaki boşluk.
pub const SECTION_HEADER_GAP: f32 = 10.0;
/// Kart ızgaralarında hücreler arası boşluk.
pub const CARD_GAP: f32 = 10.0;

// --- Tipografi ölçeği ----------------------------------------------------

/// Bölüm başlıkları ("Hızlı Erişim", "Öne Çıkan Parçalar" ...).
pub const TEXT_SECTION: f32 = 17.0;
/// Parça satırı başlığı.
pub const TEXT_TITLE: f32 = 13.0;
/// Parça satırı alt satırı (sanatçı • albüm).
pub const TEXT_SUBTITLE: f32 = 11.5;
/// Süre ve sayaç gibi sayısal meta bilgiler.
pub const TEXT_META: f32 = 12.0;
/// Kart başlıkları (çalma listesi / tür kartı).
pub const TEXT_CARD_TITLE: f32 = 13.0;
/// Kart açıklamaları.
pub const TEXT_CARD_SUBTITLE: f32 = 11.0;

// --- Parça satırı ve kapak ölçüleri --------------------------------------

/// Parça satırı yüksekliği. Liste görünümündeki `uniform_list` satırları da
/// bu yüksekliği (+5 px alt boşluk) kullanır; değiştirmeden önce kaydırma
/// çubuğu hesaplarını kontrol et.
pub const TRACK_ROW_HEIGHT: f32 = 54.0;
/// `uniform_list` içinde satırlar arası alt boşluk.
pub const TRACK_ROW_GAP: f32 = 5.0;
/// `uniform_list` satır yuvası (satır + alt boşluk = 59 px). Listedeki her
/// öğe — "Daha Fazla Yükle" satırı dahil — tam olarak bu yükseklikte olmalı;
/// `uniform_list` tüm öğelerin ilk öğe kadar yüksek olduğunu varsayar.
pub const TRACK_ROW_SLOT: f32 = TRACK_ROW_HEIGHT + TRACK_ROW_GAP;
/// Liste görünümündeki sıra numarası sütunu.
pub const TRACK_INDEX_WIDTH: f32 = 22.0;
/// Parça satırı yatay iç boşluğu.
pub const TRACK_ROW_PAD_X: f32 = 13.0;
/// Kapak ile metin bloğu arasındaki boşluk.
pub const TRACK_ROW_INNER_GAP: f32 = 11.0;
/// Parça satırındaki küçük kapak.
pub const COVER_ROW: f32 = 38.0;
/// Hızlı erişim kartlarındaki ikon kutusu.
pub const COVER_TILE: f32 = 38.0;
/// Süre sütununun sabit genişliği; "10:42" gibi değerler sağa hizalanır.
pub const DURATION_WIDTH: f32 = 44.0;

// --- Kenar çubuğu --------------------------------------------------------

/// Kenar çubuğu satırı yazı boyutu.
pub const TEXT_NAV: f32 = 12.5;
/// Kenar çubuğu satır ikonu.
pub const NAV_ICON: f32 = 14.0;

/// Kenar çubuğu hap satırı yüksekliği.
pub const NAV_ROW_H: f32 = 36.0;

/// Kenar çubuğu hap kabuğu: 36 px, tam yuvarlak; etkinken ton kabında,
/// değilken saydam ve üzerine gelince bir ton açılır. Gezinme satırları ve
/// çalma listesi satırları bunu paylaşır; içerik ve tıklama çağırandan gelir.
pub fn nav_pill(id: impl Into<ElementId>, is_active: bool, pal: ThemePalette) -> Stateful<Div> {
    let (bg, hover, pressed) = if is_active {
        (
            kit::solid(pal.primary_container),
            kit::legible_state_layer(
                pal.primary_container,
                pal.on_primary_container,
                kit::STATE_HOVER,
            ),
            kit::legible_state_layer(
                pal.primary_container,
                pal.on_primary_container,
                kit::STATE_PRESSED,
            ),
        )
    } else {
        (
            kit::TRANSPARENT,
            kit::solid(pal.surface_container),
            kit::solid(pal.surface_high),
        )
    };
    div()
        .id(id)
        .h(px(NAV_ROW_H))
        .pl(px(12.0))
        .pr(px(8.0))
        .rounded(px(kit::RADIUS_FULL))
        .bg(rgba(bg))
        .hover(move |s| s.bg(rgba(hover)))
        .active(move |s| s.bg(rgba(pressed)))
        .cursor_pointer()
        .flex()
        .items_center()
        .gap(px(10.0))
        // overflow_hidden bir flex öğesinin asgari yüksekliğini 0 yapar; kenar
        // çubuğu sütunu dolunca satırlar ezilmesin diye küçülmeyi kapat.
        .flex_shrink_0()
        .overflow_hidden()
        .text_size(px(TEXT_NAV))
        .font_weight(if is_active {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::NORMAL
        })
        .text_color(rgb(nav_text_color(is_active, &pal)))
}

/// Hap satırı metin rengi.
pub fn nav_text_color(is_active: bool, pal: &ThemePalette) -> u32 {
    if is_active {
        pal.on_primary_container
    } else {
        pal.text_secondary
    }
}

/// Kenar çubuğundaki gezinme satırı (Ana Sayfa, Beğenilenler, hızlı
/// kategoriler). Tıklama davranışını çağıran ekler; burada yalnızca görünüm var.
///
/// `icon_color` verilmezse ikon metinle aynı rengi alır.
pub fn nav_row(
    id: impl Into<ElementId>,
    icon: &'static str,
    icon_color: Option<Rgba>,
    label: impl Into<SharedString>,
    is_active: bool,
    pal: ThemePalette,
) -> Stateful<Div> {
    let text_color = rgb(nav_text_color(is_active, &pal));
    nav_pill(id, is_active, pal)
        .child(lucide_icon(icon, NAV_ICON, icon_color.unwrap_or(text_color)).flex_shrink_0())
        .child(div().flex_1().min_w(px(0.0)).truncate().child(label.into()))
}

// --- Uygulama çerçevesi --------------------------------------------------

/// Yüzen paneller arasındaki ve çevresindeki zemin boşluğu.
pub const PANE_GAP: f32 = 8.0;
/// Sol kenar çubuğu paneli genişliği.
pub const SIDEBAR_W: f32 = 225.0;
/// Sağ "şimdi çalıyor" paneli genişliği.
pub const NOW_PLAYING_W: f32 = 285.0;
/// Sağ paneldeki büyük kapak.
pub const NOW_PLAYING_COVER: f32 = 216.0;
/// Çalma sırası (`uniform_list`) satır yüksekliği; tüm öğeler aynı olmalı.
pub const QUEUE_ROW_H: f32 = 44.0;
/// Orta panelin üstündeki kapak renkli ortam ışığı yüksekliği.
pub const AMBIENT_BAND_H: f32 = 210.0;
/// Bu pencere genişliğinin altında üst çubuktaki panel düğmeleri yalnızca
/// simge olarak gösterilir; arama kutusu da yer kazanır.
pub const TOPBAR_COMPACT_BELOW: f32 = 1180.0;
/// Üst çubuk yüksekliği.
pub const TOPBAR_H: f32 = 56.0;
/// Ana sayfa içerik iç boşluğu (kaydırma kabı, her kenar).
pub const HOME_CONTENT_PAD: f32 = 20.0;
/// Ana sayfa kart ızgarasında bir sütunun okunur kalması için asgari genişlik.
pub const HOME_CARD_MIN_W: f32 = 200.0;

/// Pencere genişliğinden orta panelin içerik genişliği (kenar çubuğu, sağ
/// panel, panel boşlukları, iç boşluk ve 5 px kaydırma çubuğu düşülür).
pub fn centre_content_width(win_width: f32) -> f32 {
    win_width - SIDEBAR_W - NOW_PLAYING_W - 4.0 * PANE_GAP - 2.0 * HOME_CONTENT_PAD - 5.0
}

/// Orta içerik bu genişliğin altındaysa sayfa başlığındaki ikincil eylem
/// ("Karışık Çal") yalnızca simge olur; başlığa yer kalır.
pub const PAGE_ACTIONS_COMPACT_BELOW: f32 = 560.0;

/// Ana sayfa ızgaraları için sütun sayısı: her sütun en az HOME_CARD_MIN_W.
pub fn home_grid_columns(win_width: f32) -> u16 {
    let width = centre_content_width(win_width);
    // n sütun + (n-1) boşluk sığmalı.
    if width >= 3.0 * HOME_CARD_MIN_W + 2.0 * CARD_GAP {
        3
    } else {
        2
    }
}

// --- Alt oynatma çubuğu --------------------------------------------------
//
// Seek ve ses çubuğu tıklamaları fare X konumundan oran hesaplar; bu yüzden
// çubuğun yatay düzeni aşağıdaki sabitlerden türetilir. Görsel düzeni
// değiştirirken bu sabitleri güncelle, isabet hesapları otomatik uyar.

/// Alt çubuğun yatay iç boşluğu (sol ve sağ).
pub const PLAYER_BAR_PAD_X: f32 = 24.0;
/// Seek çubuğunun iki yanındaki zaman etiketlerinin genişliği.
pub const PLAYER_TIME_LABEL_W: f32 = 40.0;
/// Zaman etiketi ile seek çubuğu arasındaki boşluk.
pub const PLAYER_SEEK_GAP: f32 = 10.0;
/// Zaman etiketi yazı boyutu.
pub const TEXT_PLAYER_TIME: f32 = 11.0;
/// Seek çubuğunun hiçbir zaman bundan dar hesaplanmaması.
pub const PLAYER_SEEK_MIN_W: f32 = 200.0;

/// Seek çubuğunun pencereye göre sol kenarı: iç boşluk + etiket + boşluk (74 px).
pub const fn seek_bar_left() -> f32 {
    PLAYER_BAR_PAD_X + PLAYER_TIME_LABEL_W + PLAYER_SEEK_GAP
}

/// Seek çubuğunun genişliği: pencere eksi iki yandaki düzen (148 px).
pub fn seek_bar_width(win_width: f32) -> f32 {
    (win_width - 2.0 * seek_bar_left()).max(PLAYER_SEEK_MIN_W)
}

/// Fare X konumunun seek çubuğundaki oranı (0..1, çubuk sınırlarına kısıtlı).
/// Tıklama, sürükleme önizlemesi ve bırakma aynı hesabı kullanır.
pub fn seek_ratio_at(mouse_x: f32, win_width: f32) -> f32 {
    ((mouse_x - seek_bar_left()) / seek_bar_width(win_width)).clamp(0.0, 1.0)
}

/// Ses çubuğunun sağ kenarı: ses grubu sağdaki iç boşluğa yaslanır.
pub fn volume_slider_right(win_width: f32) -> f32 {
    win_width - PLAYER_BAR_PAD_X
}

/// Alt çubuktaki sabit genişlikli, eş aralıklı rakamlı zaman etiketi.
pub fn player_time_label(sec: f64, color: Rgba) -> Div {
    div()
        .flex_shrink_0()
        .w(px(PLAYER_TIME_LABEL_W))
        .whitespace_nowrap()
        .text_size(px(TEXT_PLAYER_TIME))
        .font_features(tabular_nums())
        .text_color(color)
        .child(format_duration(sec))
}

/// Rakamları eş genişlikte çizer (OpenType `tnum`), böylece alt alta gelen
/// süreler titremez ve sağ kenarda hizalı kalır.
pub fn tabular_nums() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

/// Saniyeyi `m:ss` biçimine çevirir; geçersiz veya negatif değerler `0:00` olur.
pub fn format_duration(sec: f64) -> String {
    if !sec.is_finite() || sec <= 0.0 {
        return "0:00".to_string();
    }
    let total = sec as u64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// Sağa hizalı, sabit genişlikli, eş aralıklı rakamlarla süre etiketi.
pub fn duration_label(sec: f64, color: Rgba) -> Div {
    div()
        .flex_shrink_0()
        .w(px(DURATION_WIDTH))
        .text_right()
        .whitespace_nowrap()
        .text_size(px(TEXT_META))
        .font_features(tabular_nums())
        .text_color(color)
        .child(format_duration(sec))
}

/// Parça başlığı + alt satırdan oluşan, taşan metni "…" ile kesen blok.
///
/// `subtitle` düz metin olabileceği gibi tıklanabilir sanatçı/albüm
/// bağlantılarından oluşan bir öğe de olabilir.
pub fn track_text_block(
    title: impl IntoElement,
    subtitle: impl IntoElement,
    title_color: Rgba,
    subtitle_color: Rgba,
) -> Div {
    div()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .w_full()
                .truncate()
                .text_size(px(TEXT_TITLE))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(title_color)
                .child(title),
        )
        .child(
            div()
                .w_full()
                .truncate()
                .text_size(px(TEXT_SUBTITLE))
                .text_color(subtitle_color)
                .child(subtitle),
        )
}

// --- Material tarzı bileşen seti -------------------------------------------
//
// Faz 3–4'te görünümler bu yardımcılara taşınacak. Hepsi yalnızca görünüm
// üretir: kimlik (`id`) çağıran tarafından verilir, tıklama davranışı
// (`on_click`, `stop_propagation`) çağıran tarafından eklenir.
pub mod kit {
    use gpui::prelude::FluentBuilder;
    use gpui::{
        BoxShadow, Div, ElementId, FontWeight, InteractiveElement, ParentElement, SharedString,
        Stateful, StatefulInteractiveElement, Styled, div, hsla, px, rgba,
    };

    use super::truncate_label;
    use crate::icons::lucide_icon;
    use crate::theme::{ThemePalette, mix};

    // --- Köşe yarıçapları (4 adım) ------------------------------------------

    /// Küçük öğeler: çipler, satır içi düğmeler, kapak küçük resimleri.
    pub const RADIUS_SM: f32 = 8.0;
    /// Kartlar, satırlar, giriş alanları.
    pub const RADIUS_MD: f32 = 12.0;
    /// Yüzen paneller, büyük kapak, iletişim kutuları.
    pub const RADIUS_LG: f32 = 16.0;
    /// Haplar ve yuvarlak düğmeler; yüksekliğin yarısından büyük her değer tam yuvarlar.
    pub const RADIUS_FULL: f32 = 9999.0;

    // --- Kontrol boyutları --------------------------------------------------

    /// Çok sıkışık yerler (kenar çubuğu bölüm başlığı eylemleri).
    pub const CONTROL_XS: f32 = 26.0;
    /// Yoğun alanlar (üst çubuk, kart içi eylemler).
    pub const CONTROL_SM: f32 = 32.0;
    /// Birincil eylemler (sayfa başlığı düğmeleri).
    pub const CONTROL_MD: f32 = 36.0;
    /// Büyük simge düğmesi (alt çubuk önceki/sonraki).
    pub const ICON_BUTTON_LG: f32 = 40.0;
    /// Ana oynat/duraklat düğmesi.
    pub const PLAY_BUTTON: f32 = 48.0;
    /// Seek/ses çubuğu ray kalınlığı ve tutamaç çapı.
    pub const SLIDER_TRACK_H: f32 = 4.0;
    pub const SLIDER_THUMB: f32 = 12.0;

    /// Material durum katmanı yoğunlukları.
    pub const STATE_HOVER: f32 = 0.08;
    pub const STATE_PRESSED: f32 = 0.12;

    /// 0xRRGGBBAA biçiminde renk; `gpui::rgba` ile doğrudan kullanılır.
    pub type Rgba32 = u32;

    pub const TRANSPARENT: Rgba32 = 0x0000_0000;

    pub const fn solid(rgb: u32) -> Rgba32 {
        (rgb << 8) | 0xFF
    }

    /// `rgb` renginin `amount` (0..1) opaklıkta hali; saydam zeminli durum katmanı için.
    pub fn tint(rgb: u32, amount: f32) -> Rgba32 {
        (rgb << 8) | (amount.clamp(0.0, 1.0) * 255.0).round() as u32
    }

    /// Opak zemin üstüne içerik renginden `amount` kadar karıştırılmış durum katmanı.
    pub fn state_layer(base_rgb: u32, on_rgb: u32, amount: f32) -> Rgba32 {
        solid(mix(base_rgb, on_rgb, amount))
    }

    /// Etiket kontrastının altına düşmeyen asgari oran (WCAG AA).
    pub const MIN_LABEL_CONTRAST: f32 = 4.5;

    /// Dolu zeminler için durum katmanı: Material gibi içerik rengine doğru
    /// açar; bu etiketi okunmaz yapacaksa (ör. beyaz yazılı mor düğme) aynı
    /// oranda koyulaştırır. Böylece hover/basılı hali hem görünür hem okunur kalır.
    pub fn legible_state_layer(base_rgb: u32, on_rgb: u32, amount: f32) -> Rgba32 {
        let toward_content = state_layer(base_rgb, on_rgb, amount);
        if crate::theme::contrast(on_rgb, toward_content >> 8) >= MIN_LABEL_CONTRAST {
            return toward_content;
        }
        // İçerik açıksa zemini koyulaştır, koyuysa aç.
        let away = if crate::theme::lightness(on_rgb) > 50.0 {
            0x000000
        } else {
            0xFFFFFF
        };
        solid(mix(base_rgb, away, amount))
    }

    // --- Yüzeyler -----------------------------------------------------------

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Surface {
        Low,
        Container,
        High,
        Highest,
    }

    impl Surface {
        pub fn color(self, pal: &ThemePalette) -> u32 {
            match self {
                Surface::Low => pal.surface_low,
                Surface::Container => pal.surface_container,
                Surface::High => pal.surface_high,
                Surface::Highest => pal.surface_highest,
            }
        }

        /// Üzerine gelindiğinde bir üst ton.
        pub fn raised(self) -> Surface {
            match self {
                Surface::Low => Surface::Container,
                Surface::Container => Surface::High,
                Surface::High | Surface::Highest => Surface::Highest,
            }
        }
    }

    /// Koyu temada yükseltiyi belli eden gölgeler (0 = yok, 3 = iletişim kutusu).
    pub fn elevation(level: u8) -> Vec<BoxShadow> {
        let shadow = |y: f32, blur: f32, alpha: f32| {
            BoxShadow::new(px(0.0), px(y), hsla(0.0, 0.0, 0.0, alpha)).blur_radius(px(blur))
        };
        match level {
            0 => Vec::new(),
            1 => vec![shadow(1.0, 3.0, 0.30)],
            2 => vec![shadow(2.0, 6.0, 0.32), shadow(1.0, 2.0, 0.24)],
            _ => vec![shadow(8.0, 24.0, 0.45), shadow(2.0, 6.0, 0.30)],
        }
    }

    /// Statik kart/bölüm zemini.
    pub fn card(surface: Surface, pal: &ThemePalette) -> Div {
        div()
            .bg(gpui::rgb(surface.color(pal)))
            .rounded(px(RADIUS_MD))
    }

    /// Tıklanabilir kart: üzerine gelince bir üst tona çıkar, basılıyken bir daha.
    pub fn interactive_card(
        id: impl Into<ElementId>,
        surface: Surface,
        pal: &ThemePalette,
    ) -> Stateful<Div> {
        let hover = surface.raised().color(pal);
        let pressed = surface.raised().raised().color(pal);
        card(surface, pal)
            .id(id)
            .cursor_pointer()
            .hover(move |s| s.bg(gpui::rgb(hover)))
            .active(move |s| s.bg(gpui::rgb(pressed)))
    }

    /// Yüzen panel (kenar çubuğu, orta görünüm, sağ panel).
    pub fn pane(pal: &ThemePalette) -> Div {
        div()
            .bg(gpui::rgb(Surface::Low.color(pal)))
            .rounded(px(RADIUS_LG))
            .overflow_hidden()
            .shadow(elevation(1))
    }

    /// Bölüm başlığı: solda kesilebilen başlık, sağda isteğe bağlı soluk etiket.
    pub fn section_header(
        title: impl Into<SharedString>,
        trailing: Option<SharedString>,
        pal: &ThemePalette,
    ) -> Div {
        div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                truncate_label(title)
                    .text_size(px(super::TEXT_SECTION))
                    .font_weight(FontWeight::BOLD)
                    .text_color(gpui::rgb(pal.text_primary)),
            )
            .when_some(trailing, |row, label| {
                row.child(
                    div()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_size(px(11.0))
                        .text_color(gpui::rgb(pal.text_muted))
                        .child(label),
                )
            })
    }

    /// Başlık + içerik dikey grubu (başlık ile içerik arasında SECTION_HEADER_GAP).
    pub fn section() -> Div {
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(super::SECTION_HEADER_GAP))
    }

    /// Kenar çubuğundaki küçük, soluk bölüm etiketi ("KİTAPLIĞIM").
    pub fn overline(label: impl Into<SharedString>, pal: &ThemePalette) -> Div {
        div()
            .px(px(12.0))
            .pt(px(4.0))
            .pb(px(2.0))
            .flex_shrink_0()
            .whitespace_nowrap()
            .text_size(px(10.5))
            .font_weight(FontWeight::BOLD)
            .text_color(gpui::rgb(pal.text_muted))
            .child(label.into())
    }

    // --- Düğmeler -----------------------------------------------------------

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ButtonVariant {
        /// En güçlü eylem ("Tümünü Çal").
        Filled,
        /// İkincil ama vurgulu eylem ("Karışık Çal").
        Tonal,
        /// Düşük öncelikli eylem.
        Text,
        /// Olumlu durum eylemi (güncelleme, doğrulanmış özel mod).
        Success,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum ControlSize {
        /// 32 px.
        Small,
        /// 36 px.
        Medium,
    }

    impl ControlSize {
        pub fn height(self) -> f32 {
            match self {
                ControlSize::Small => CONTROL_SM,
                ControlSize::Medium => CONTROL_MD,
            }
        }

        fn text_size(self) -> f32 {
            match self {
                ControlSize::Small => 12.0,
                ControlSize::Medium => 13.0,
            }
        }

        fn icon_size(self) -> f32 {
            match self {
                ControlSize::Small => 14.0,
                ControlSize::Medium => 16.0,
            }
        }

        /// (simgesiz, simgeli) yatay iç boşluk; Material simge tarafını daraltır.
        fn padding_x(self) -> (f32, f32) {
            match self {
                ControlSize::Small => (14.0, 10.0),
                ControlSize::Medium => (18.0, 14.0),
            }
        }
    }

    /// Bir düğme türünün renkleri (0xRRGGBBAA).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct ButtonColors {
        pub bg: Rgba32,
        pub fg: u32,
        pub border: Option<Rgba32>,
        pub hover_bg: Rgba32,
        pub pressed_bg: Rgba32,
    }

    pub fn button_colors(variant: ButtonVariant, pal: &ThemePalette) -> ButtonColors {
        match variant {
            ButtonVariant::Filled => ButtonColors {
                bg: solid(pal.accent),
                fg: pal.on_accent,
                border: None,
                hover_bg: legible_state_layer(pal.accent, pal.on_accent, STATE_HOVER),
                pressed_bg: legible_state_layer(pal.accent, pal.on_accent, STATE_PRESSED),
            },
            ButtonVariant::Tonal => ButtonColors {
                bg: solid(pal.primary_container),
                fg: pal.on_primary_container,
                border: None,
                hover_bg: legible_state_layer(
                    pal.primary_container,
                    pal.on_primary_container,
                    STATE_HOVER,
                ),
                pressed_bg: legible_state_layer(
                    pal.primary_container,
                    pal.on_primary_container,
                    STATE_PRESSED,
                ),
            },
            ButtonVariant::Text => ButtonColors {
                bg: TRANSPARENT,
                fg: pal.accent_bright,
                border: None,
                hover_bg: tint(pal.accent_bright, STATE_HOVER),
                pressed_bg: tint(pal.accent_bright, STATE_PRESSED),
            },
            ButtonVariant::Success => ButtonColors {
                bg: solid(pal.success_container),
                fg: pal.on_success_container,
                border: None,
                hover_bg: legible_state_layer(
                    pal.success_container,
                    pal.on_success_container,
                    STATE_HOVER,
                ),
                pressed_bg: legible_state_layer(
                    pal.success_container,
                    pal.on_success_container,
                    STATE_PRESSED,
                ),
            },
        }
    }

    // --- Panel geçiş düğmesi ------------------------------------------------

    /// (zemin, içerik, hover, basılı): kapalıyken nötr ve saydam, açıkken ton kabında.
    pub fn toggle_colors(selected: bool, pal: &ThemePalette) -> (Rgba32, u32, Rgba32, Rgba32) {
        if selected {
            let c = button_colors(ButtonVariant::Tonal, pal);
            (c.bg, c.fg, c.hover_bg, c.pressed_bg)
        } else {
            (
                TRANSPARENT,
                pal.text_secondary,
                tint(pal.text_primary, STATE_HOVER),
                tint(pal.text_primary, STATE_PRESSED),
            )
        }
    }

    /// 32 px hap: üst çubuktaki panel/oturum geçişleri. `label` yoksa (dar
    /// pencere) yalnızca simgeli yuvarlak düğme olur.
    pub fn toggle_button(
        id: impl Into<ElementId>,
        icon: &'static str,
        label: Option<SharedString>,
        selected: bool,
        pal: &ThemePalette,
    ) -> Stateful<Div> {
        let (bg, fg, hover, pressed) = toggle_colors(selected, pal);
        let fg = gpui::rgb(fg);
        let has_label = label.is_some();
        div()
            .id(id)
            .h(px(CONTROL_SM))
            .flex_shrink_0()
            .when(has_label, |b| b.pl(px(10.0)).pr(px(14.0)))
            .when(!has_label, |b| b.w(px(CONTROL_SM)))
            .rounded(px(RADIUS_FULL))
            .bg(rgba(bg))
            .hover(move |s| s.bg(rgba(hover)))
            .active(move |s| s.bg(rgba(pressed)))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .text_size(px(12.0))
            .font_weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(fg)
            .child(lucide_icon(icon, 15.0, fg).flex_shrink_0())
            .when_some(label, |b, l| b.child(div().whitespace_nowrap().child(l)))
    }

    // --- Bölümlü kontrol (sekmeler) -------------------------------------------

    /// Bölümlü kontrolün kabı: kart tonunda hap ray.
    pub fn segmented(pal: &ThemePalette) -> Div {
        div()
            .w_full()
            .flex_shrink_0()
            .p(px(4.0))
            .rounded(px(RADIUS_FULL))
            .bg(gpui::rgb(pal.surface_container))
            .flex()
            .items_center()
            .gap(px(4.0))
    }

    /// Bölümlü kontrolün tek bölümü: seçiliyken ton kabında, değilken saydam.
    /// Eşit genişlikte paylaşılır; dar pencerede etiket "…" ile kesilir.
    pub fn segment(
        id: impl Into<ElementId>,
        icon: &'static str,
        label: impl Into<SharedString>,
        selected: bool,
        pal: &ThemePalette,
    ) -> Stateful<Div> {
        let (bg, fg, hover, pressed) = toggle_colors(selected, pal);
        let fg = gpui::rgb(fg);
        div()
            .id(id)
            .flex_1()
            .min_w(px(0.0))
            .h(px(CONTROL_SM))
            .px(px(10.0))
            .rounded(px(RADIUS_FULL))
            .bg(rgba(bg))
            .hover(move |s| s.bg(rgba(hover)))
            .active(move |s| s.bg(rgba(pressed)))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .text_size(px(12.5))
            .font_weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(fg)
            .child(lucide_icon(icon, 15.0, fg).flex_shrink_0())
            .child(super::truncate_label(label))
    }

    // --- Kart süsleri -------------------------------------------------------

    /// Kartın başındaki kare simge kutusu.
    pub fn icon_tile(size: f32, bg_rgb: u32, icon: &'static str, icon_rgb: u32) -> Div {
        div()
            .w(px(size))
            .h(px(size))
            .flex_shrink_0()
            .rounded(px(RADIUS_SM))
            .bg(gpui::rgb(bg_rgb))
            .flex()
            .items_center()
            .justify_center()
            .child(lucide_icon(
                icon,
                (size * 0.46).round(),
                gpui::rgb(icon_rgb),
            ))
    }

    /// Kartın sonundaki yuvarlak, dolu "oynat" işareti (tıklama kartın kendisinde).
    pub fn play_badge(diameter: f32, pal: &ThemePalette) -> Div {
        div()
            .w(px(diameter))
            .h(px(diameter))
            .flex_shrink_0()
            .rounded(px(RADIUS_FULL))
            .bg(gpui::rgb(pal.accent))
            .shadow(elevation(1))
            .flex()
            .items_center()
            .justify_center()
            .child(lucide_icon(
                "play-filled",
                (diameter * 0.42).round(),
                gpui::rgb(pal.on_accent),
            ))
    }

    /// Hap biçimli düğme. Varsayılan olarak küçülmez; dar başlıklarda çağıran
    /// `.flex_shrink_1()` ekleyebilir, etiket o zaman "…" ile kesilir.
    pub fn button(
        id: impl Into<ElementId>,
        variant: ButtonVariant,
        size: ControlSize,
        icon: Option<&'static str>,
        label: impl Into<SharedString>,
        pal: &ThemePalette,
    ) -> Stateful<Div> {
        let colors = button_colors(variant, pal);
        let (pad_plain, pad_icon) = size.padding_x();
        let fg = gpui::rgb(colors.fg);
        div()
            .id(id)
            .h(px(size.height()))
            .flex_shrink_0()
            .min_w(px(0.0))
            .pl(px(if icon.is_some() { pad_icon } else { pad_plain }))
            .pr(px(pad_plain))
            .rounded(px(RADIUS_FULL))
            .bg(rgba(colors.bg))
            .when_some(colors.border, |b, border| {
                b.border_1().border_color(rgba(border))
            })
            .hover(move |s| s.bg(rgba(colors.hover_bg)))
            .active(move |s| s.bg(rgba(colors.pressed_bg)))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .text_size(px(size.text_size()))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(fg)
            .when_some(icon, |b, name| {
                b.child(lucide_icon(name, size.icon_size(), fg).flex_shrink_0())
            })
            .child(truncate_label(label))
    }

    // --- Simge düğmeleri ----------------------------------------------------

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum IconButtonStyle {
        /// Saydam; yalnızca üzerine gelince hafif ton.
        Standard,
        /// Vurgu renginde dolu (oynat/duraklat).
        Filled,
        /// Ton kabında (ikincil vurgulu).
        Tonal,
        /// Yıkıcı eylem (listeden çıkar): kırmızı simge, üzerine gelince kırmızı ton.
        Danger,
    }

    /// (zemin, simge rengi, hover, basılı) — 0xRRGGBBAA / RGB.
    pub fn icon_button_colors(
        style: IconButtonStyle,
        pal: &ThemePalette,
    ) -> (Rgba32, u32, Rgba32, Rgba32) {
        match style {
            IconButtonStyle::Standard => (
                TRANSPARENT,
                pal.text_secondary,
                tint(pal.text_primary, STATE_HOVER),
                tint(pal.text_primary, STATE_PRESSED),
            ),
            IconButtonStyle::Tonal => {
                let c = button_colors(ButtonVariant::Tonal, pal);
                (c.bg, c.fg, c.hover_bg, c.pressed_bg)
            }
            IconButtonStyle::Filled => {
                let c = button_colors(ButtonVariant::Filled, pal);
                (c.bg, c.fg, c.hover_bg, c.pressed_bg)
            }
            IconButtonStyle::Danger => (
                TRANSPARENT,
                pal.danger,
                solid(pal.danger_container),
                legible_state_layer(pal.danger_container, pal.danger, STATE_PRESSED),
            ),
        }
    }

    /// Yuvarlak simge düğmesi; `diameter` genelde [`CONTROL_SM`] (32) veya
    /// [`ICON_BUTTON_LG`] (40). Simge çapın yaklaşık yarısıdır.
    pub fn icon_button(
        id: impl Into<ElementId>,
        icon: &'static str,
        diameter: f32,
        style: IconButtonStyle,
        pal: &ThemePalette,
    ) -> Stateful<Div> {
        let (bg, fg, hover, pressed) = icon_button_colors(style, pal);
        let icon_size = (diameter * 0.45).round().clamp(14.0, 22.0);
        div()
            .id(id)
            .w(px(diameter))
            .h(px(diameter))
            .flex_shrink_0()
            .rounded(px(RADIUS_FULL))
            .bg(rgba(bg))
            .hover(move |s| s.bg(rgba(hover)))
            .active(move |s| s.bg(rgba(pressed)))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .child(lucide_icon(icon, icon_size, gpui::rgb(fg)))
    }

    /// Simge rengi çağırandan gelen standart simge düğmesi (ör. beğenilmiş kalp).
    pub fn icon_button_tinted(
        id: impl Into<ElementId>,
        icon: &'static str,
        diameter: f32,
        icon_rgb: u32,
        pal: &ThemePalette,
    ) -> Stateful<Div> {
        let (_, _, hover, pressed) = icon_button_colors(IconButtonStyle::Standard, pal);
        let icon_size = (diameter * 0.45).round().clamp(14.0, 22.0);
        div()
            .id(id)
            .w(px(diameter))
            .h(px(diameter))
            .flex_shrink_0()
            .rounded(px(RADIUS_FULL))
            .hover(move |s| s.bg(rgba(hover)))
            .active(move |s| s.bg(rgba(pressed)))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .child(lucide_icon(icon, icon_size, gpui::rgb(icon_rgb)))
    }

    /// Devre dışı simge düğmesi: hover/imleç yok, soluk simge.
    pub fn icon_button_disabled(
        id: impl Into<ElementId>,
        icon: &'static str,
        diameter: f32,
        pal: &ThemePalette,
    ) -> Stateful<Div> {
        let icon_size = (diameter * 0.45).round().clamp(14.0, 22.0);
        div()
            .id(id)
            .w(px(diameter))
            .h(px(diameter))
            .flex_shrink_0()
            .rounded(px(RADIUS_FULL))
            .flex()
            .items_center()
            .justify_center()
            .opacity(0.45)
            .child(lucide_icon(icon, icon_size, gpui::rgb(pal.text_muted)))
    }

    /// (zemin, içerik, hover, basılı): dinlenmede soluk çöp kutusu, onay
    /// beklerken kırmızı kapta "Sil?". Hepsi tema tehlike tonlarından.
    pub fn delete_confirm_colors(
        confirming: bool,
        pal: &ThemePalette,
    ) -> (Rgba32, u32, Rgba32, Rgba32) {
        if confirming {
            (
                solid(pal.danger_container),
                pal.on_danger_container,
                legible_state_layer(pal.danger_container, pal.on_danger_container, STATE_HOVER),
                legible_state_layer(pal.danger_container, pal.on_danger_container, STATE_PRESSED),
            )
        } else {
            (
                TRANSPARENT,
                pal.text_muted,
                solid(pal.danger_container),
                legible_state_layer(pal.danger_container, pal.danger, STATE_PRESSED),
            )
        }
    }

    /// İki aşamalı silme düğmesi: önce çöp kutusu simgesi, onayda "Sil?" hapı.
    pub fn delete_confirm_button(
        id: impl Into<ElementId>,
        confirming: bool,
        confirm_label: impl Into<SharedString>,
        pal: &ThemePalette,
    ) -> Stateful<Div> {
        let (bg, fg, hover, pressed) = delete_confirm_colors(confirming, pal);
        let fg = gpui::rgb(fg);
        div()
            .id(id)
            .h(px(24.0))
            .flex_shrink_0()
            .when(confirming, |b| b.px(px(10.0)))
            .when(!confirming, |b| b.w(px(24.0)))
            .rounded(px(RADIUS_FULL))
            .bg(rgba(bg))
            .hover(move |s| s.bg(rgba(hover)))
            .active(move |s| s.bg(rgba(pressed)))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(fg)
            .when(confirming, |b| {
                b.child(div().whitespace_nowrap().child(confirm_label.into()))
            })
            .when(!confirming, |b| b.child(lucide_icon("trash-2", 13.0, fg)))
    }

    // --- Sessiz yıkıcı eylemler -----------------------------------------------

    /// (zemin, içerik, hover zemin, hover içerik, basılı): dinlenmede nötr,
    /// üzerine gelince kırmızı kap. Sık görünen satır eylemleri (sıradan çıkar,
    /// sırayı temizle) her satırda kırmızı bağırmasın diye.
    pub fn quiet_danger_colors(pal: &ThemePalette) -> (Rgba32, u32, Rgba32, u32, Rgba32) {
        (
            TRANSPARENT,
            pal.text_secondary,
            solid(pal.danger_container),
            pal.on_danger_container,
            legible_state_layer(pal.danger_container, pal.on_danger_container, STATE_PRESSED),
        )
    }

    /// Simgeli sessiz yıkıcı düğme (ör. kuyruk satırındaki ✕).
    pub fn quiet_danger_icon_button(
        id: impl Into<ElementId>,
        icon: &'static str,
        diameter: f32,
        pal: &ThemePalette,
    ) -> Stateful<Div> {
        let (bg, fg, hover, _, pressed) = quiet_danger_colors(pal);
        let icon_size = (diameter * 0.45).round().clamp(13.0, 22.0);
        div()
            .id(id)
            .w(px(diameter))
            .h(px(diameter))
            .flex_shrink_0()
            .rounded(px(RADIUS_FULL))
            .bg(rgba(bg))
            .hover(move |s| s.bg(rgba(hover)))
            .active(move |s| s.bg(rgba(pressed)))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .child(lucide_icon(icon, icon_size, gpui::rgb(fg)))
    }

    /// Etiketli sessiz yıkıcı hap (ör. "Temizle"); hover'da etiket de okunur tona geçer.
    pub fn quiet_danger_button(
        id: impl Into<ElementId>,
        icon: &'static str,
        label: impl Into<SharedString>,
        pal: &ThemePalette,
    ) -> Stateful<Div> {
        let (bg, fg, hover, hover_fg, pressed) = quiet_danger_colors(pal);
        let fg = gpui::rgb(fg);
        div()
            .id(id)
            .h(px(CONTROL_SM))
            .flex_shrink_0()
            .pl(px(10.0))
            .pr(px(12.0))
            .rounded(px(RADIUS_FULL))
            .bg(rgba(bg))
            .hover(move |s| s.bg(rgba(hover)).text_color(gpui::rgb(hover_fg)))
            .active(move |s| s.bg(rgba(pressed)))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .child(lucide_icon(icon, 14.0, fg).flex_shrink_0())
            .child(div().whitespace_nowrap().child(label.into()))
    }

    // --- Panel başlığı ------------------------------------------------------

    /// Yan panel başlığı: solda kesilebilen başlık (+ isteğe bağlı soluk sayı),
    /// sağda eylemler. Eylemler küçülmez.
    pub fn panel_header(
        title: impl Into<SharedString>,
        count: Option<usize>,
        actions: Div,
        pal: &ThemePalette,
    ) -> Div {
        div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_baseline()
                    .gap(px(6.0))
                    .child(
                        super::truncate_label(title)
                            .text_size(px(14.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(gpui::rgb(pal.text_primary)),
                    )
                    .when_some(count, |row, n| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(12.0))
                                .font_features(super::tabular_nums())
                                .text_color(gpui::rgb(pal.text_muted))
                                .child(format!("{n}")),
                        )
                    }),
            )
            .child(actions.flex().flex_shrink_0().items_center().gap(px(2.0)))
    }

    /// Seek/ses çubuğunun görseli: tam yuvarlak ray, vurgu dolgusu ve
    /// `ratio` konumunda yuvarlak tutamaç. Hiç tıklama işleyicisi yoktur;
    /// tıklamalar kapsayıcıdaki (ör. `seek-bar-track`) işleyiciye gider.
    /// Tutamaç mutlak konumludur, kapsayıcının düzenini değiştirmez.
    pub fn slider_visual(ratio: f32, show_thumb: bool, pal: &ThemePalette) -> Div {
        let ratio = ratio.clamp(0.0, 1.0);
        div()
            .relative()
            .w_full()
            .h(px(SLIDER_TRACK_H))
            .rounded(px(RADIUS_FULL))
            .bg(gpui::rgb(pal.surface_highest))
            .child(
                div()
                    .h_full()
                    .w(gpui::relative(ratio))
                    .rounded(px(RADIUS_FULL))
                    .bg(gpui::rgb(pal.accent_bright)),
            )
            .when(show_thumb, |track| {
                track.child(
                    div()
                        .absolute()
                        .top(px((SLIDER_TRACK_H - SLIDER_THUMB) / 2.0))
                        .left(gpui::relative(ratio))
                        .ml(px(-SLIDER_THUMB / 2.0))
                        .w(px(SLIDER_THUMB))
                        .h(px(SLIDER_THUMB))
                        .rounded(px(RADIUS_FULL))
                        .bg(gpui::rgb(pal.accent_bright))
                        .shadow(elevation(1)),
                )
            })
    }

    /// Kapak rengiyle renklendirilmiş yumuşak parıltı + derinlik gölgesi.
    pub fn glow_shadow(rgb: u32) -> Vec<BoxShadow> {
        let glow: gpui::Hsla = gpui::rgba((rgb << 8) | 0x59).into();
        vec![
            BoxShadow::new(px(0.0), px(14.0), glow).blur_radius(px(36.0)),
            BoxShadow::new(px(0.0), px(4.0), hsla(0.0, 0.0, 0.0, 0.40)).blur_radius(px(12.0)),
        ]
    }

    // --- Çipler -------------------------------------------------------------

    /// (zemin, metin, çerçeve, hover) — seçili çip ton kabında ve çerçevesiz.
    pub fn chip_colors(
        selected: bool,
        pal: &ThemePalette,
    ) -> (Rgba32, u32, Option<Rgba32>, Rgba32) {
        if selected {
            (
                solid(pal.primary_container),
                pal.on_primary_container,
                None,
                legible_state_layer(pal.primary_container, pal.on_primary_container, STATE_HOVER),
            )
        } else {
            (
                TRANSPARENT,
                pal.text_secondary,
                Some(solid(pal.outline_variant)),
                tint(pal.text_primary, STATE_HOVER),
            )
        }
    }

    /// 32 px süzgeç çipi. Seçiliyken başta ✓ gösterir (simge verilmemişse).
    pub fn chip(
        id: impl Into<ElementId>,
        icon: Option<&'static str>,
        label: impl Into<SharedString>,
        selected: bool,
        pal: &ThemePalette,
    ) -> Stateful<Div> {
        let (bg, fg, border, hover) = chip_colors(selected, pal);
        let fg = gpui::rgb(fg);
        let leading = icon.or(if selected { Some("check") } else { None });
        div()
            .id(id)
            .h(px(CONTROL_SM))
            .flex_shrink_0()
            .min_w(px(0.0))
            .pl(px(if leading.is_some() { 8.0 } else { 12.0 }))
            .pr(px(12.0))
            .rounded(px(RADIUS_SM))
            .bg(rgba(bg))
            .when_some(border, |c, b| c.border_1().border_color(rgba(b)))
            .hover(move |s| s.bg(rgba(hover)))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(px(12.0))
            .font_weight(if selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .text_color(fg)
            .when_some(leading, |c, name| {
                c.child(lucide_icon(name, 14.0, fg).flex_shrink_0())
            })
            .child(truncate_label(label))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::theme::{ThemeId, contrast};

        fn rgb_of(c: Rgba32) -> u32 {
            c >> 8
        }

        fn alpha_of(c: Rgba32) -> u32 {
            c & 0xFF
        }

        #[test]
        fn radius_and_size_scale() {
            assert!(RADIUS_SM < RADIUS_MD && RADIUS_MD < RADIUS_LG && RADIUS_LG < RADIUS_FULL);
            assert_eq!(ControlSize::Small.height(), 32.0);
            assert_eq!(ControlSize::Medium.height(), 36.0);
            assert_eq!(CONTROL_SM, 32.0);
            assert_eq!(ICON_BUTTON_LG, 40.0);
            assert_eq!(PLAY_BUTTON, 48.0);
            // Tutamaç rayı taşar ama alt çubuğa (88 px) ve seek satırına (14 px) sığar.
            assert!(SLIDER_THUMB <= 14.0 && SLIDER_TRACK_H < SLIDER_THUMB);
            // Hap: yarıçap her kontrol yüksekliğinin yarısından büyük.
            assert!(RADIUS_FULL > ICON_BUTTON_LG / 2.0);
        }

        #[test]
        fn rgba_helpers() {
            assert_eq!(solid(0x123456), 0x123456FF);
            assert_eq!(tint(0xFFFFFF, 0.08), 0xFFFFFF14);
            assert_eq!(tint(0xFFFFFF, 2.0), 0xFFFFFFFF);
            assert_eq!(state_layer(0x000000, 0xFFFFFF, 0.0), 0x000000FF);
        }

        #[test]
        fn legible_state_layer_darkens_when_lightening_hurts_contrast() {
            // Obsidian dolu düğmesi: beyaz yazı, mor zemin. Açmak kontrastı
            // 4.5'in altına iter; katman bunun yerine koyulaşmalı.
            let (accent, white) = (0x9333EA, 0xFFFFFF);
            assert!(contrast(white, rgb_of(state_layer(accent, white, STATE_PRESSED))) < 4.5);
            let layer = rgb_of(legible_state_layer(accent, white, STATE_PRESSED));
            assert_ne!(layer, accent);
            assert!(contrast(white, layer) >= MIN_LABEL_CONTRAST);
            assert!(crate::theme::lightness(layer) < crate::theme::lightness(accent));
            // Kontrast zaten yeterliyse Material gibi içerik rengine doğru açar.
            let dark = 0x1F1F2A;
            assert_eq!(
                legible_state_layer(dark, white, STATE_HOVER),
                state_layer(dark, white, STATE_HOVER)
            );
        }

        #[test]
        fn filled_and_tonal_buttons_are_legible_in_every_theme() {
            for id in ThemeId::ALL {
                let pal = id.palette();
                for variant in [
                    ButtonVariant::Filled,
                    ButtonVariant::Tonal,
                    ButtonVariant::Success,
                ] {
                    let c = button_colors(variant, &pal);
                    assert_eq!(alpha_of(c.bg), 0xFF);
                    for bg in [c.bg, c.hover_bg, c.pressed_bg] {
                        let ratio = contrast(c.fg, rgb_of(bg));
                        assert!(
                            ratio >= 4.5,
                            "{} {variant:?}: label contrast {ratio:.2} on {:08X}",
                            id.label(),
                            bg
                        );
                    }
                }
            }
        }

        #[test]
        fn transparent_buttons_are_legible_on_panels() {
            for id in ThemeId::ALL {
                let pal = id.palette();
                for variant in [ButtonVariant::Text] {
                    let c = button_colors(variant, &pal);
                    assert_eq!(c.bg, TRANSPARENT);
                    for surface in [pal.surface_low, pal.surface_container] {
                        let ratio = contrast(c.fg, surface);
                        assert!(ratio >= 4.5, "{} {variant:?}: {ratio:.2}", id.label());
                    }
                }
            }
        }

        #[test]
        fn every_state_is_distinct() {
            for id in ThemeId::ALL {
                let pal = id.palette();
                for variant in [
                    ButtonVariant::Filled,
                    ButtonVariant::Tonal,
                    ButtonVariant::Text,
                    ButtonVariant::Success,
                ] {
                    let c = button_colors(variant, &pal);
                    assert_ne!(c.bg, c.hover_bg, "{variant:?}");
                    assert_ne!(c.hover_bg, c.pressed_bg, "{variant:?}");
                }
                for style in [
                    IconButtonStyle::Standard,
                    IconButtonStyle::Filled,
                    IconButtonStyle::Tonal,
                    IconButtonStyle::Danger,
                ] {
                    let (bg, _, hover, pressed) = icon_button_colors(style, &pal);
                    assert_ne!(bg, hover, "{style:?}");
                    assert_ne!(hover, pressed, "{style:?}");
                }
                let (sel_bg, _, _, _) = chip_colors(true, &pal);
                let (off_bg, _, _, _) = chip_colors(false, &pal);
                assert_ne!(sel_bg, off_bg);
            }
        }

        #[test]
        fn selected_chip_and_icons_are_legible() {
            for id in ThemeId::ALL {
                let pal = id.palette();
                let (bg, fg, border, _) = chip_colors(true, &pal);
                assert!(border.is_none());
                assert!(contrast(fg, rgb_of(bg)) >= 4.5, "{}", id.label());
                let (_, fg, border, _) = chip_colors(false, &pal);
                assert!(border.is_some());
                assert!(contrast(fg, pal.surface_container) >= 4.5, "{}", id.label());
                let (_, fg, _, _) = icon_button_colors(IconButtonStyle::Standard, &pal);
                assert!(contrast(fg, pal.surface_low) >= 4.5, "{}", id.label());
            }
        }

        #[test]
        fn danger_icon_is_visible_at_rest_and_on_hover() {
            for id in ThemeId::ALL {
                let pal = id.palette();
                let (_, fg, hover, pressed) = icon_button_colors(IconButtonStyle::Danger, &pal);
                // Simge (metin değil) için WCAG 3:1; dinlenmede satır/panel zemininde
                // 4.5:1, üzerine gelince ve basılıyken kırmızı tonda 3:1.
                for bg in [pal.surface_low, pal.surface_container] {
                    let c = contrast(fg, bg);
                    assert!(c >= 4.5, "{}: danger on {bg:06X} = {c:.2}", id.label());
                }
                // Çalan satırın ton kabında: simge için WCAG 1.4.11 (3:1).
                let c = contrast(fg, pal.primary_container);
                assert!(c >= 3.0, "{}: danger on current row = {c:.2}", id.label());
                for bg in [hover, pressed] {
                    let c = contrast(fg, rgb_of(bg));
                    assert!(c >= 3.0, "{}: danger on {bg:08X} = {c:.2}", id.label());
                }
            }
        }

        #[test]
        fn delete_confirm_is_legible_and_distinct() {
            for id in ThemeId::ALL {
                let pal = id.palette();
                let (on_bg, on_fg, on_hover, on_pressed) = delete_confirm_colors(true, &pal);
                let (off_bg, off_fg, off_hover, _) = delete_confirm_colors(false, &pal);
                assert_ne!(on_bg, off_bg);
                assert_ne!(on_bg, on_hover);
                assert_ne!(off_bg, off_hover);
                for bg in [on_bg, on_hover, on_pressed] {
                    let c = contrast(on_fg, rgb_of(bg));
                    assert!(c >= 4.5, "{}: Sil? on {bg:08X} = {c:.2}", id.label());
                }
                // Dinlenmedeki çöp kutusu: kenar çubuğu zemininde ve kırmızı hover'da simge (3:1).
                for bg in [pal.surface_low, rgb_of(off_hover)] {
                    let c = contrast(off_fg, bg);
                    assert!(c >= 3.0, "{}: trash on {bg:06X} = {c:.2}", id.label());
                }
            }
        }

        #[test]
        fn quiet_danger_is_legible_at_rest_and_on_hover() {
            for id in ThemeId::ALL {
                let pal = id.palette();
                let (bg, fg, hover, hover_fg, pressed) = quiet_danger_colors(&pal);
                assert_eq!(bg, TRANSPARENT);
                assert_ne!(hover, pressed);
                // Dinlenmede yan panel zemininde ve çalan satırda okunur.
                for surface in [pal.surface_low, pal.primary_container] {
                    let c = contrast(fg, surface);
                    assert!(c >= 4.5, "{}: rest on {surface:06X} = {c:.2}", id.label());
                }
                // Hover/basılı: etiket on_danger_container ile 4.5:1.
                for b in [hover, pressed] {
                    let c = contrast(hover_fg, rgb_of(b));
                    assert!(c >= 4.5, "{}: hover label = {c:.2}", id.label());
                }
                // Simge rengi hover'da değişmez; simge olarak 3:1 yeter.
                let c = contrast(fg, rgb_of(hover));
                assert!(c >= 3.0, "{}: hover icon = {c:.2}", id.label());
            }
        }

        #[test]
        fn toggle_buttons_are_legible_and_distinct() {
            for id in ThemeId::ALL {
                let pal = id.palette();
                let (on_bg, on_fg, on_hover, _) = toggle_colors(true, &pal);
                let (off_bg, off_fg, off_hover, _) = toggle_colors(false, &pal);
                assert_ne!(on_bg, off_bg);
                assert_ne!(on_bg, on_hover);
                assert_ne!(off_bg, off_hover);
                assert!(contrast(on_fg, rgb_of(on_bg)) >= 4.5, "{}", id.label());
                // Kapalı geçiş saydam: üst çubuk sayfa zeminine oturur.
                assert!(contrast(off_fg, pal.surface) >= 4.5, "{}", id.label());
            }
        }

        #[test]
        fn surfaces_raise_one_step() {
            let pal = ThemeId::NordicSlate.palette();
            assert_eq!(Surface::Container.raised(), Surface::High);
            assert_eq!(Surface::Highest.raised(), Surface::Highest);
            assert_eq!(Surface::Low.color(&pal), pal.surface_low);
            assert_eq!(elevation(0).len(), 0);
            assert!(elevation(3).len() >= elevation(1).len());
        }
    }
}

/// Tek satır, taşarsa "…" ile kesilen etiket (flex içinde küçülebilir).
pub fn truncate_label(label: impl Into<SharedString>) -> Div {
    div().min_w(px(0.0)).truncate().child(label.into())
}

#[cfg(test)]
mod tests {
    use super::{
        format_duration, home_grid_columns, seek_bar_left, seek_bar_width, volume_slider_right,
    };

    #[test]
    fn seek_ratio_maps_bar_edges_and_clamps() {
        use super::seek_ratio_at;
        // 1400 px pencere: çubuk x=74'ten başlar, 1252 px genişliktedir.
        assert_eq!(seek_ratio_at(74.0, 1400.0), 0.0);
        assert_eq!(seek_ratio_at(74.0 + 1252.0, 1400.0), 1.0);
        assert!((seek_ratio_at(74.0 + 626.0, 1400.0) - 0.5).abs() < 1e-6);
        // Sürükleme çubuğun dışına taşsa da oran sınırlarda kalır.
        assert_eq!(seek_ratio_at(-50.0, 1400.0), 0.0);
        assert_eq!(seek_ratio_at(5000.0, 1400.0), 1.0);
    }

    #[test]
    fn page_actions_compact_only_in_narrow_centre() {
        use super::{PAGE_ACTIONS_COMPACT_BELOW, centre_content_width};
        assert!(centre_content_width(1000.0) < PAGE_ACTIONS_COMPACT_BELOW);
        assert!(centre_content_width(1400.0) >= PAGE_ACTIONS_COMPACT_BELOW);
    }

    #[test]
    fn home_grid_drops_to_two_columns_when_centre_is_narrow() {
        // 1400 px: orta içerik ~813 px -> 3 sütun.
        assert_eq!(home_grid_columns(1400.0), 3);
        // 1000 px: orta içerik ~413 px -> 2 sütun.
        assert_eq!(home_grid_columns(1000.0), 2);
        // Eşik: 3*200 + 2*10 = 620 px içerik.
        assert_eq!(home_grid_columns(1207.0), 3);
        assert_eq!(home_grid_columns(1206.0), 2);
    }

    #[test]
    fn player_bar_geometry_matches_previous_literals() {
        // Eski sabit değerler: bar_left = 74, seek genişliği = win - 148,
        // ses sağ kenarı = win - 24, en dar seek = 200.
        assert_eq!(seek_bar_left(), 74.0);
        assert_eq!(seek_bar_width(1280.0), 1280.0 - 148.0);
        assert_eq!(seek_bar_width(300.0), 200.0);
        assert_eq!(volume_slider_right(1280.0), 1256.0);
    }

    #[test]
    fn format_duration_handles_edges() {
        assert_eq!(format_duration(0.0), "0:00");
        assert_eq!(format_duration(-3.0), "0:00");
        assert_eq!(format_duration(f64::NAN), "0:00");
        assert_eq!(format_duration(f64::INFINITY), "0:00");
        assert_eq!(format_duration(5.9), "0:05");
        assert_eq!(format_duration(185.0), "3:05");
        assert_eq!(format_duration(642.0), "10:42");
    }
}

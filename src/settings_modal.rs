use crate::NocturneApp;
#[cfg(target_os = "linux")]
use crate::audio_cache::{LIMIT_CHOICES_MB, MIB};
use crate::audio_engine::OutputShareMode;
#[cfg(target_os = "linux")]
use crate::audio_engine::{
    LinuxBitDepth, LinuxSampleRate, OutputRequestStatus, output_request_status,
};
use crate::i18n::{LanguageSetting, text};
use crate::icons::lucide_icon;
use crate::integrations::{
    LastFmAuthStatus, SUPPORT_URL, UpdateCheckState, open_url_in_background,
};
use crate::spatial_audio::SpatialMode;
use crate::theme::{ThemeId, ThemePalette};
use crate::ui;
use crate::webview_bridge::AudioQuality;
use gpui::{
    Context, ElementId, InteractiveElement, IntoElement, ParentElement, Styled, div, prelude::*,
    px, rgb, rgba,
};

const EQ_FREQS: [&str; 10] = [
    "32", "64", "125", "250", "500", "1K", "2K", "4K", "8K", "16K",
];

const SPATIAL_MODES: [(SpatialMode, &str); 5] = [
    (
        SpatialMode::Subtle,
        "Doğal stereo sahneyi bozmadan hafif kanal çapraz beslemesi (Crossfeed)",
    ),
    (
        SpatialMode::Studio,
        "Yakın alan referans monitörü ve dengeli oda akustiği simülasyonu",
    ),
    (
        SpatialMode::FrontStage,
        "Vokal ve enstrümanları başın içinden ön sahneye taşır (IEM önerilir)",
    ),
    (
        SpatialMode::WideStage,
        "Genişletilmiş çevresel sahne ve derinlik algısı",
    ),
    (
        SpatialMode::ConcertHall,
        "Büyük konser salonu yansımaları ve geniş akustik hacim",
    ),
];

/// Ayarlar kartının en geniş hali; daha dar pencerelerde pencereye sığar.
const MODAL_MAX_W: f32 = 860.0;
/// Ayarlar kartının en yüksek hali.
const MODAL_MAX_H: f32 = 740.0;
/// Arka plan ile kart arasındaki boşluk (her kenar).
const MODAL_MARGIN: f32 = 24.0;
/// Başlık + sekmeler + bir miktar içerik görünsün diye alt sınır.
const MODAL_MIN_H: f32 = 240.0;

/// Pencere yüksekliğine göre kartın azami yüksekliği. İçerik bundan uzunsa
/// kart içindeki `settings-modal-scroll` alanı kayar.
fn modal_max_height(viewport_height: f32) -> f32 {
    (viewport_height - 2.0 * MODAL_MARGIN).clamp(MODAL_MIN_H, MODAL_MAX_H)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    Appearance,
    Audio,
    Equalizer,
    Connections,
}

impl SettingsTab {
    const ALL: [Self; 4] = [
        Self::Appearance,
        Self::Audio,
        Self::Equalizer,
        Self::Connections,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Appearance => "Görünüm",
            Self::Audio => "Ses",
            Self::Equalizer => "Ekolayzer",
            Self::Connections => "Bağlantılar",
        }
    }

    fn icon_name(self) -> &'static str {
        match self {
            Self::Appearance => "palette",
            Self::Audio => "headphones",
            Self::Equalizer => "sliders-horizontal",
            Self::Connections => "share-2",
        }
    }
}

impl NocturneApp {
    pub fn render_settings_modal(
        &mut self,
        pal: ThemePalette,
        viewport_height: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let max_height = modal_max_height(viewport_height);
        div()
            .id("settings-modal-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x040408D8))
            .flex()
            .items_center()
            .justify_center()
            .p(px(MODAL_MARGIN))
            .on_scroll_wheel(cx.listener(|_, _, _, cx| {
                cx.stop_propagation();
            }))
            .on_click(cx.listener(|this, _, _, cx| {
                this.settings_modal_open = false;
                cx.notify();
            }))
            .child(
                div()
                    .id("settings-modal-card")
                    .occlude()
                    // Geniş pencerede 860 px, dar pencerede kenar boşluğu kadar içeride.
                    .w_full()
                    .max_w(px(MODAL_MAX_W))
                    .max_h(px(max_height))
                    // Yükseltilmiş iletişim kutusu: "high" yüzey + gölge, kenarlıksız.
                    .p(px(20.0))
                    .rounded(px(ui::kit::RADIUS_LG + 4.0))
                    .bg(rgb(pal.surface_high))
                    .shadow(ui::kit::elevation(3))
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    .on_scroll_wheel(cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                    }))
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                    }))
                    .child(self.render_modal_header(pal, cx))
                    .child(self.render_settings_tabs(pal, cx))
                    .child(
                        div()
                            .id("settings-modal-scroll")
                            .flex_1()
                            .min_h(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(14.0))
                            .overflow_y_scroll()
                            .when(self.settings_tab == SettingsTab::Appearance, |body| {
                                body.child(self.render_theme_section(pal, cx))
                                    .child(self.render_language_section(pal, cx))
                            })
                            .when(self.settings_tab == SettingsTab::Audio, |body| {
                                let body = body
                                    .child(self.render_device_section(pal, cx))
                                    .child(self.render_wasapi_section(pal, cx));
                                #[cfg(target_os = "linux")]
                                let body =
                                    body.child(self.render_linux_output_format_section(pal, cx));
                                body.child(self.render_stream_quality_section(pal, cx))
                                    .child(self.render_audio_cache_section(pal, cx))
                            })
                            .when(self.settings_tab == SettingsTab::Equalizer, |body| {
                                body.child(self.render_spatial_section(pal, cx))
                                    .child(self.render_eq_section(pal, cx))
                            })
                            .when(self.settings_tab == SettingsTab::Connections, |body| {
                                body.child(self.render_integrations_section(pal, cx))
                                    .child(self.render_support_section(pal, cx))
                                    .child(self.render_license_notice(pal))
                            }),
                    ),
            )
    }

    fn render_modal_header(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active_rate = if self.audio_diag.sample_rate % 1000 == 0 {
            format!("{} kHz", self.audio_diag.sample_rate / 1000)
        } else {
            format!("{:.1} kHz", self.audio_diag.sample_rate as f32 / 1000.0)
        };
        let active_mode = text(
            self.language,
            match self.audio_diag.active_mode {
                // Linux'ta özel mod uygulanmıyor; başlık gerçek çıkışı gösterir.
                OutputShareMode::Exclusive if cfg!(windows) => "Exclusive",
                _ => "Shared",
            },
        );
        // 0 = açık akış yok.
        let active_format = if self.audio_diag.sample_rate == 0 {
            "—".to_string()
        } else {
            format!("{active_rate} / {}", self.audio_diag.format_label)
        };

        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div().flex_shrink_0().flex().flex_col().gap(px(2.0)).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(ui::kit::icon_tile(
                            ui::kit::CONTROL_SM,
                            pal.primary_container,
                            "settings",
                            pal.on_primary_container,
                        ))
                        .child(
                            div()
                                .text_size(px(18.0))
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(text(self.language, "Ayarlar")),
                        ),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(0.0))
                    .justify_end()
                    .items_center()
                    .gap(px(8.0))
                    // Etkin çıkış özeti: dar pencerede "…" ile kesilir, "Kapat" hep görünür.
                    .child(
                        div()
                            .flex_shrink_1()
                            .min_w(px(0.0))
                            .h(px(ui::kit::CONTROL_SM))
                            .px(px(12.0))
                            .rounded(px(ui::kit::RADIUS_FULL))
                            .bg(rgb(pal.surface_container))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(rgb(pal.text_secondary))
                            .child(
                                lucide_icon(
                                    "headphones",
                                    13.0,
                                    rgb(
                                        if cfg!(windows)
                                            && self.audio_diag.active_mode
                                                == OutputShareMode::Exclusive
                                        {
                                            pal.success
                                        } else {
                                            pal.accent_bright
                                        },
                                    ),
                                )
                                .flex_shrink_0(),
                            )
                            .child(ui::truncate_label(format!(
                                "{} • {} • {}",
                                self.audio_diag.active_device_name, active_format, active_mode
                            ))),
                    )
                    .child(
                        ui::kit::toggle_button(
                            "close-settings-modal",
                            "x",
                            Some(text(self.language, "Kapat").into()),
                            false,
                            &pal,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.settings_modal_open = false;
                            cx.notify();
                        })),
                    ),
            )
    }

    fn render_settings_tabs(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active_tab = self.settings_tab;
        // Bölümlü kontrol: seçili sekme ton kabında.
        ui::kit::segmented(&pal).children(SettingsTab::ALL.iter().enumerate().map(|(idx, &tab)| {
            ui::kit::segment(
                ElementId::Name(format!("settings-tab-{idx}").into()),
                tab.icon_name(),
                text(self.language, tab.key()),
                tab == active_tab,
                &pal,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.settings_tab = tab;
                this.preset_name_focused = false;
                if tab == SettingsTab::Audio {
                    Self::spawn_device_scan(this.bg_tx.clone());
                }
                cx.notify();
            }))
        }))
    }

    fn render_theme_section(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        ui::kit::card(ui::kit::Surface::Container, &pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(11.0))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(pal.text_muted))
                    .child(lucide_icon("palette", 13.0, rgb(pal.text_muted)))
                    .child(text(self.language, "GÖRÜNÜM VE RENK TEMASI")),
            )
            .child(div().flex().flex_wrap().gap(px(8.0)).children(
                ThemeId::ALL.iter().enumerate().map(|(i, &tid)| {
                    let t_pal = tid.palette();
                    let active = self.theme_id == tid;
                    div()
                        .id(ElementId::Name(format!("theme-opt-{i}").into()))
                        .px(px(11.0))
                        .py(px(7.0))
                        .rounded(px(8.0))
                        .bg(if active {
                            rgb(pal.bg_row_active)
                        } else {
                            rgb(pal.bg_chip)
                        })
                        .border_1()
                        .border_color(if active {
                            rgb(t_pal.accent_bright)
                        } else {
                            rgb(pal.border_strong)
                        })
                        .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(7.0))
                        .text_size(px(11.5))
                        .text_color(rgb(pal.text_primary))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.theme_id = tid;
                            this.save_config();
                            cx.notify();
                        }))
                        .child(
                            div()
                                .w(px(34.0))
                                .h(px(24.0))
                                .rounded(px(5.0))
                                .bg(rgb(t_pal.bg_root))
                                .border_1()
                                .border_color(rgb(t_pal.border_strong))
                                .flex()
                                .flex_col()
                                .justify_between()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .w(px(12.0))
                                        .h(px(12.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(t_pal.accent_bright)),
                                )
                                .child(div().w_full().h(px(5.0)).bg(rgb(t_pal.accent))),
                        )
                        .child(tid.label())
                }),
            ))
    }

    fn render_language_section(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        ui::kit::card(ui::kit::Surface::Container, &pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(pal.text_muted))
                            .child(lucide_icon("languages", 13.0, rgb(pal.text_muted)))
                            .child(text(self.language, "UYGULAMA DİLİ")),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(pal.text_secondary))
                            .child(text(self.language, self.language.label())),
                    ),
            )
            .child(div().flex().flex_wrap().gap(px(7.0)).children(
                LanguageSetting::ALL.iter().enumerate().map(|(i, &lang)| {
                    let active = self.language == lang;
                    div()
                        .id(ElementId::Name(format!("lang-opt-{i}").into()))
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .bg(if active {
                            rgb(pal.bg_row_active)
                        } else {
                            rgb(pal.bg_chip)
                        })
                        .border_1()
                        .border_color(if active {
                            rgb(pal.accent_bright)
                        } else {
                            rgb(pal.border_strong)
                        })
                        .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(rgb(pal.text_primary))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.language = lang;
                            this.save_config();
                            cx.notify();
                        }))
                        .child(text(self.language, lang.label()))
                }),
            ))
    }

    /// Projeyi destekleme kartı: göze batmayan tek satır, tarayıcıda Kreosus açar.
    fn render_support_section(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        ui::kit::card(ui::kit::Surface::Container, &pal)
            .p(px(16.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(ui::kit::icon_tile(
                ui::kit::CONTROL_SM,
                pal.primary_container,
                "heart",
                pal.on_primary_container,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_primary))
                            .child(text(self.language, "Nocturne'ü Destekle")),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(pal.text_secondary))
                            .child(text(
                                self.language,
                                "Nocturne'ü beğendiysen Kreosus üzerinden geliştirmeye destek olabilirsin.",
                            )),
                    ),
            )
            .child(
                ui::kit::button(
                    "support-kreosus-btn",
                    ui::kit::ButtonVariant::Tonal,
                    ui::kit::ControlSize::Small,
                    Some("heart"),
                    text(self.language, "Destek Ol"),
                    &pal,
                )
                .flex_shrink_0()
                .on_click(cx.listener(|_, _, _, cx| {
                    open_url_in_background(SUPPORT_URL);
                    cx.stop_propagation();
                })),
            )
    }

    /// Sürüm, lisans ve garanti bildirimi.
    fn render_license_notice(&self, pal: ThemePalette) -> impl IntoElement {
        div()
            .px(px(4.0))
            .flex()
            .flex_col()
            .gap(px(2.0))
            .text_size(px(10.5))
            .text_color(rgb(pal.text_muted))
            .child(concat!(
                "Nocturne ",
                env!("CARGO_PKG_VERSION"),
                " • GNU GPL-3.0-or-later • © Egehan Şımarık"
            ))
            .child(text(
                self.language,
                "Bu program özgür yazılımdır ve hiçbir garanti verilmez.",
            ))
    }

    fn render_integrations_section(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let discord_on = self.discord_rpc.is_enabled();
        let discord_connected = self.discord_rpc.is_connected();
        let lastfm_on = self.lastfm.is_enabled();
        let lastfm_session = self.lastfm.username();
        let lastfm_status = self.lastfm.status();
        let lastfm_auth_pending =
            matches!(lastfm_status, LastFmAuthStatus::WaitingForBrowserApproval);
        let discord_status_color = if discord_connected {
            pal.success
        } else if discord_on {
            pal.warning
        } else {
            pal.text_muted
        };
        let lastfm_status_color = if lastfm_session.is_some() && lastfm_on {
            pal.success
        } else if lastfm_auth_pending || matches!(lastfm_status, LastFmAuthStatus::Error(_)) {
            pal.warning
        } else {
            pal.text_muted
        };
        let lastfm_status_text = match &lastfm_status {
            LastFmAuthStatus::LoggedOut => text(self.language, "Bağlı değil"),
            LastFmAuthStatus::WaitingForBrowserApproval => {
                text(self.language, "Tarayıcıda onay bekleniyor")
            }
            LastFmAuthStatus::LoggedIn { .. } => text(self.language, "Bağlı"),
            LastFmAuthStatus::Error(error) => {
                format!("{} {error}", text(self.language, "Hata:"))
            }
        };
        let update_state = self.updater.state();
        let update_status_color = match &update_state {
            UpdateCheckState::UpToDate => pal.success,
            UpdateCheckState::Checking
            | UpdateCheckState::Available(_)
            | UpdateCheckState::Downloading { .. } => pal.warning,
            UpdateCheckState::Downloaded { .. } => pal.success,
            #[cfg(target_os = "linux")]
            UpdateCheckState::Installing { .. } | UpdateCheckState::InstallFailed { .. } => {
                pal.warning
            }
            #[cfg(target_os = "linux")]
            UpdateCheckState::Installed { .. } => pal.success,
            UpdateCheckState::Idle | UpdateCheckState::Error(_) => pal.text_muted,
        };
        let update_action_label = self.update_action_label(&update_state);

        ui::kit::card(ui::kit::Surface::Container, &pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(11.0))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(pal.text_muted))
                    .child(lucide_icon("share-2", 13.0, rgb(pal.text_muted)))
                    .child(text(self.language, "BAĞLANTILAR VE GÜNCELLEMELER")),
            )
            // Discord Rich Presence Kartı
            .child(
                div()
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.bg_row))
                    .border_1()
                    .border_color(rgb(pal.border_subtle))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(px(12.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(lucide_icon("discord", 13.5, rgb(pal.accent_bright)))
                                    .child(
                                        div()
                                            .w(px(7.0))
                                            .h(px(7.0))
                                            .rounded(px(4.0))
                                            .bg(rgb(discord_status_color)),
                                    )
                                    .child(text(self.language, "Discord Rich Presence")),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(if !discord_on {
                                        text(self.language, "Kapalı — Discord profilinde şarkı gösterilmez")
                                    } else if discord_connected {
                                        text(self.language, "Bağlı — Çalan şarkı Discord profilinde canlı görünüyor")
                                    } else {
                                        text(self.language, "Etkin — Masaüstü Discord istemcisi bekleniyor")
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .id("toggle-discord-rpc")
                            .px(px(11.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(if discord_on {
                                rgb(pal.success_container)
                            } else {
                                rgb(pal.bg_chip)
                            })
                            .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_primary))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_discord_rpc();
                                cx.notify();
                            }))
                            .child(if discord_on {
                                text(self.language, "Açık")
                            } else {
                                text(self.language, "Kapalı")
                            }),
                    ),
            )
            // Last.fm Scrobble Kartı
            .child(
                div()
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.bg_row))
                    .border_1()
                    .border_color(rgb(pal.border_subtle))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(px(12.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(lucide_icon("music", 13.0, rgb(pal.accent_bright)))
                                    .child(
                                        div()
                                            .w(px(7.0))
                                            .h(px(7.0))
                                            .rounded(px(4.0))
                                            .bg(rgb(lastfm_status_color)),
                                    )
                                    .child("Last.fm Scrobbler"),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(if let Some(ref user) = lastfm_session {
                                        format!(
                                            "{} @{user} ({lastfm_status_text})",
                                            text(self.language, "Bağlı hesap:")
                                        )
                                    } else {
                                        lastfm_status_text
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when(lastfm_session.is_none() && !lastfm_auth_pending, |bar| {
                                bar.child(
                                    div()
                                        .id("lastfm-connect-btn")
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.accent))
                                        .hover(|s| s.bg(rgb(pal.accent_bright)))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.text_primary))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.lastfm.start_auth();
                                            cx.notify();
                                        }))
                                        .child(text(self.language, "Bağlan")),
                                )
                            })
                            .when(lastfm_auth_pending, |bar| {
                                bar.child(
                                    div()
                                        .id("lastfm-pending-indicator")
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.warning_container))
                                        .text_size(px(11.0))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.on_warning_container))
                                        .child(text(self.language, "Tarayıcıda onay bekleniyor")),
                                )
                            })
                            .when(lastfm_session.is_some(), |bar| {
                                bar.child(
                                    div()
                                        .id("lastfm-toggle-btn")
                                        .px(px(9.0))
                                        .py(px(5.0))
                                        .rounded(px(6.0))
                                        .bg(if lastfm_on {
                                            rgb(pal.success_container)
                                        } else {
                                            rgb(pal.bg_chip)
                                        })
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_primary))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_lastfm_enabled();
                                            cx.notify();
                                        }))
                                        .child(if lastfm_on {
                                            text(self.language, "Açık")
                                        } else {
                                            text(self.language, "Kapalı")
                                        }),
                                )
                                .child(
                                    div()
                                        .id("lastfm-disconnect-btn")
                                        .px(px(9.0))
                                        .py(px(5.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.bg_chip))
                                        .hover(|s| s.bg(rgb(pal.danger_container)))
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .text_color(rgb(pal.text_secondary))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.lastfm.logout();
                                            cx.notify();
                                        }))
                                        .child(text(self.language, "Çıkış")),
                                )
                            }),
                    ),
            )
            // GitHub Sürüm Güncelleme Kartı
            .child(
                div()
                    .p(px(10.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.bg_row))
                    .border_1()
                    .border_color(rgb(pal.border_subtle))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(px(12.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(lucide_icon(
                                        "github-update",
                                        13.5,
                                        rgb(pal.accent_bright),
                                    ))
                                    .child(
                                        div()
                                            .w(px(7.0))
                                            .h(px(7.0))
                                            .rounded(px(4.0))
                                            .bg(rgb(update_status_color)),
                                    )
                                    .child(format!(
                                        "{} (v{})",
                                        text(self.language, "Uygulama Güncellemeleri"),
                                        self.updater.current_version()
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(match &update_state {
                                        UpdateCheckState::Idle => text(
                                            self.language,
                                            "GitHub Releases üzerinden yeni sürüm kontrolü",
                                        ),
                                        UpdateCheckState::Checking => {
                                            text(self.language, "Güncellemeler denetleniyor...")
                                        }
                                        UpdateCheckState::UpToDate => text(
                                            self.language,
                                            "En güncel Nocturne sürümünü kullanıyorsun.",
                                        ),
                                        #[cfg(target_os = "linux")]
                                        UpdateCheckState::Available(info)
                                            if info.system_managed =>
                                        {
                                            format!(
                                                "{} v{}\n{}",
                                                text(self.language, "Yeni sürüm mevcut:"),
                                                info.latest_version,
                                                text(self.language, crate::RPM_OSTREE_UPDATE_HINT)
                                            )
                                        }
                                        UpdateCheckState::Available(info) => format!(
                                            "{} v{} — {}",
                                            text(self.language, "Yeni sürüm mevcut:"),
                                            info.latest_version,
                                            text(self.language, "İndirmek için tıkla")
                                        ),
                                        UpdateCheckState::Downloading { progress_pct, .. } => {
                                            format!(
                                                "{} %{progress_pct}",
                                                text(self.language, "İndiriliyor...")
                                            )
                                        }
                                        UpdateCheckState::Downloaded { file_path, .. } => {
                                            format!(
                                                "{}: {}",
                                                text(self.language, "İndirme tamamlandı"),
                                                file_path.display()
                                            )
                                        }
                                        #[cfg(target_os = "linux")]
                                        UpdateCheckState::Installing { version } => format!(
                                            "{} (v{version})",
                                            text(self.language, "Kuruluyor...")
                                        ),
                                        #[cfg(target_os = "linux")]
                                        UpdateCheckState::Installed { version, .. } => format!(
                                            "{} (v{version})",
                                            text(
                                                self.language,
                                                "Güncelleme kuruldu; yeniden başlatın."
                                            )
                                        ),
                                        #[cfg(target_os = "linux")]
                                        UpdateCheckState::InstallFailed {
                                            error,
                                            file_path,
                                            ..
                                        } => format!(
                                            "{}\n{}",
                                            self.install_error_message(error),
                                            file_path.display()
                                        ),
                                        UpdateCheckState::Error(err) => {
                                            format!(
                                                "{} {err}",
                                                text(self.language, "Denetim tamamlanamadı:")
                                            )
                                        }
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when_some(update_action_label, |bar, label| {
                                bar.child(
                                    div()
                                        .id("modal-download-update-btn")
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(pal.success_container))
                                        .hover(|s| {
                                            s.bg(gpui::rgba(ui::kit::legible_state_layer(
                                                pal.success_container,
                                                pal.on_success_container,
                                                ui::kit::STATE_HOVER,
                                            )))
                                        })
                                        .cursor_pointer()
                                        .text_size(px(11.0))
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(pal.on_success_container))
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.activate_update_action(cx);
                                            cx.notify();
                                        }))
                                        .when(
                                            matches!(&update_state, UpdateCheckState::Available(_)),
                                            |button| {
                                                button.child(lucide_icon(
                                                    "download",
                                                    12.5,
                                                    rgb(pal.on_success_container),
                                                ))
                                            },
                                        )
                                        .child(label),
                                )
                            })
                            .child(
                                div()
                                    .id("check-updates-now-btn")
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(pal.bg_chip))
                                    .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .text_color(rgb(pal.accent_soft_text))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.updater.check_now();
                                        cx.notify();
                                    }))
                                    .child(text(self.language, "Denetle")),
                            ),
                    ),
            )
    }

    fn render_device_section(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_default_sel = self.selected_device_id.is_none();
        // Linux'ta seçim ile gerçekte açık olan aygıt ayrışabilir (yedeğe geçiş).
        #[cfg(target_os = "linux")]
        let active_output =
            (self.audio_diag.sample_rate > 0).then(|| self.audio_diag.active_device_name.clone());
        #[cfg(target_os = "linux")]
        let default_in_use = active_output.as_deref() == Some("default");
        #[cfg(windows)]
        let default_in_use = is_default_sel;

        ui::kit::card(ui::kit::Surface::Container, &pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(pal.text_muted))
                            .child(lucide_icon("speaker", 13.0, rgb(pal.text_muted)))
                            .child(text(self.language, "ÇIKIŞ SES AYGITI")),
                    )
                    .child(
                        div()
                            .id("refresh-audio-devices")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(rgb(pal.bg_chip))
                            .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .text_size(px(10.5))
                            .text_color(rgb(pal.accent_soft_text))
                            .on_click(cx.listener(|this, _, _, _| {
                                Self::spawn_device_scan(this.bg_tx.clone());
                            }))
                            .child(lucide_icon("refresh-cw", 11.0, rgb(pal.accent_soft_text)))
                            .child(text(self.language, "Aygıtları Yenile")),
                    ),
            )
            .child(
                div()
                    .id("dev-opt-default")
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(7.0))
                    .bg(if is_default_sel {
                        rgb(pal.bg_row_active)
                    } else {
                        rgb(pal.bg_row)
                    })
                    .border_1()
                    .border_color(if is_default_sel {
                        rgb(pal.accent)
                    } else {
                        rgb(pal.border_subtle)
                    })
                    .hover(|s| s.bg(rgb(pal.bg_row_hover)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .text_size(px(12.0))
                    .text_color(rgb(pal.text_primary))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.selected_device_id = None;
                        this.audio.set_output_device(None);
                        this.save_config();
                        cx.notify();
                    }))
                    .child(lucide_icon("speaker", 13.5, rgb(pal.accent_bright)))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.5))
                            .child(text(self.language, "Sistem Varsayılan Çıkış Aygıtı")),
                    )
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(if default_in_use {
                                rgb(pal.accent)
                            } else {
                                rgb(pal.bg_chip)
                            })
                            .text_size(px(9.5))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_primary))
                            .child(if default_in_use {
                                text(self.language, "Aktif")
                            } else {
                                text(self.language, "Varsayılan")
                            }),
                    ),
            )
            .children(self.output_devices.iter().enumerate().map(|(i, dev)| {
                let dev_id = dev.id.clone();
                let is_sel = self.selected_device_id.as_deref() == Some(dev.id.as_str());
                #[cfg(target_os = "linux")]
                let in_use = active_output.as_deref() == Some(dev.id.as_str());
                #[cfg(windows)]
                let in_use = is_sel;
                let icon = if dev.name.to_ascii_lowercase().contains("headphone")
                    || dev.name.to_ascii_lowercase().contains("headset")
                    || dev.name.to_ascii_lowercase().contains("kulak")
                {
                    "headphones"
                } else if dev.name.to_ascii_lowercase().contains("dac") {
                    "disc-3"
                } else {
                    "speaker"
                };
                div()
                    .id(ElementId::Name(format!("dev-opt-{i}").into()))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(7.0))
                    .bg(if is_sel {
                        rgb(pal.bg_row_active)
                    } else {
                        rgb(pal.bg_row)
                    })
                    .border_1()
                    .border_color(if is_sel {
                        rgb(pal.accent)
                    } else {
                        rgb(pal.border_subtle)
                    })
                    .hover(|s| s.bg(rgb(pal.bg_row_hover)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(11.5))
                    .text_color(rgb(pal.text_primary))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected_device_id = Some(dev_id.clone());
                        this.audio.set_output_device(Some(dev_id.clone()));
                        this.save_config();
                        cx.notify();
                    }))
                    .child(lucide_icon(icon, 13.5, rgb(pal.accent_bright)))
                    .child(
                        div()
                            .flex_1()
                            .text_color(rgb(pal.text_primary))
                            .child(dev.name.clone()),
                    )
                    .when(dev.is_default || is_sel || in_use, |row| {
                        row.child(
                            div()
                                .px(px(7.0))
                                .py(px(3.0))
                                .rounded(px(5.0))
                                .bg(if in_use {
                                    rgb(pal.accent)
                                } else {
                                    rgb(pal.bg_chip)
                                })
                                .text_size(px(9.5))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(rgb(pal.text_primary))
                                .child(if in_use {
                                    text(self.language, "Aktif")
                                } else if is_sel {
                                    text(self.language, "Bekleniyor")
                                } else {
                                    text(self.language, "Varsayılan")
                                }),
                        )
                    })
            }))
    }

    fn render_wasapi_section(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        #[cfg(windows)]
        let (title_text, shared_title, shared_sub, excl_title, excl_sub) = (
            "WINDOWS WASAPI ÇIKIŞ MODU",
            "WASAPI Shared (Önerilen)",
            "WebView2 direkt donanım mikserine bağlanır; 10-bant EQ Web Audio üzerinde kusursuz çalışır",
            "WASAPI Exclusive (Deneysel)",
            "Donanım kilidi; WebView2 Loopback gecikmesi nedeniyle ses kesilebilir",
        );

        #[cfg(target_os = "linux")]
        let (title_text, shared_title, shared_sub, excl_title, excl_sub) = (
            "LİNUX PIPEWIRE / ALSA ÇIKIŞ MODU",
            "PipeWire / PulseAudio Shared (Önerilen)",
            "Doğrudan Symphonia FLAC/MP3 çözümü + Native 10-bant Biquad EQ + Spatial DSP",
            "ALSA / PipeWire Direct",
            "Düşük gecikmeli doğrudan donanım tamponu ve yerel DSP zinciri",
        );

        #[cfg(not(any(windows, target_os = "linux")))]
        let (title_text, shared_title, shared_sub, excl_title, excl_sub) = (
            "SES ÇIKIŞ MODU",
            "Shared (Önerilen)",
            "Standart sistem mikseri üzerinden ses çıkışı",
            "Exclusive",
            "Doğrudan donanım çıkışı",
        );

        ui::kit::card(ui::kit::Surface::Container, &pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(11.0))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(pal.text_muted))
                    .child(lucide_icon("headphones", 13.0, rgb(pal.text_muted)))
                    .child(text(self.language, title_text)),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("mode-shared-btn")
                            .flex_1()
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .bg(if self.share_mode == OutputShareMode::Shared {
                                rgb(pal.bg_row_active)
                            } else {
                                rgb(pal.bg_row)
                            })
                            .border_1()
                            .border_color(if self.share_mode == OutputShareMode::Shared {
                                rgb(pal.accent)
                            } else {
                                rgb(pal.border_subtle)
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.share_mode = OutputShareMode::Shared;
                                this.audio.set_mode(OutputShareMode::Shared);
                                this.sync_eq();
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(text(self.language, shared_title)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(text(self.language, shared_sub)),
                            ),
                    )
                    .child(
                        div()
                            .id("mode-exclusive-btn")
                            .flex_1()
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .bg(if self.share_mode == OutputShareMode::Exclusive {
                                rgb(pal.bg_row_active)
                            } else {
                                rgb(pal.bg_row)
                            })
                            .border_1()
                            .border_color(if self.share_mode == OutputShareMode::Exclusive {
                                rgb(pal.accent_bright)
                            } else {
                                rgb(pal.border_subtle)
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.share_mode = OutputShareMode::Exclusive;
                                this.audio.set_mode(OutputShareMode::Exclusive);
                                this.sync_eq();
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .child(text(self.language, excl_title)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(text(self.language, excl_sub)),
                            ),
                    ),
            )
    }

    #[cfg(target_os = "linux")]
    fn render_linux_output_format_section(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active_sr = self.linux_sample_rate;
        let active_bits = self.linux_bit_depth;

        ui::kit::card(ui::kit::Surface::Container, &pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(pal.text_muted))
                            .child(lucide_icon("sliders-horizontal", 13.0, rgb(pal.text_muted)))
                            .child(text(self.language, "PIPEWIRE / ALSA ÇIKIŞ FORMATI")),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(pal.accent_bright))
                            .child(if self.audio_diag.sample_rate == 0 {
                                format!("{}: —", text(self.language, "Aktif"))
                            } else {
                                format!(
                                    "{}: {} Hz / {}",
                                    text(self.language, "Aktif"),
                                    self.audio_diag.sample_rate,
                                    self.audio_diag.format_label
                                )
                            }),
                    ),
            )
            .children(
                match output_request_status(active_sr, active_bits, &self.audio_diag) {
                    OutputRequestStatus::AsRequested => None,
                    OutputRequestStatus::CarriedIn32Bit => {
                        Some("24-bit seçimi 32-bit akış olarak açıldı.")
                    }
                    OutputRequestStatus::Unmet => {
                        Some("Seçilen çıkış biçimi açılamadı; etkin biçim gösteriliyor.")
                    }
                }
                .map(|note| {
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(text(self.language, note))
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_secondary))
                            .child(text(self.language, "Örnekleme Hızı (Sample Rate)")),
                    )
                    .child(div().flex().flex_wrap().gap(px(6.0)).children(
                        LinuxSampleRate::ALL.iter().enumerate().map(|(i, &sr)| {
                            let is_sel = active_sr == sr;
                            div()
                                .id(ElementId::Name(format!("linux-sr-{i}").into()))
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(7.0))
                                .bg(if is_sel {
                                    rgb(pal.bg_row_active)
                                } else {
                                    rgb(pal.bg_row)
                                })
                                .border_1()
                                .border_color(if is_sel {
                                    rgb(pal.accent)
                                } else {
                                    rgb(pal.border_subtle)
                                })
                                .hover(|s| s.bg(rgb(pal.bg_row_hover)))
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(if is_sel {
                                    gpui::FontWeight::SEMIBOLD
                                } else {
                                    gpui::FontWeight::NORMAL
                                })
                                .text_color(if is_sel {
                                    rgb(pal.accent_soft_text)
                                } else {
                                    rgb(pal.text_primary)
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.linux_sample_rate = sr;
                                    this.audio.set_output_format(sr, this.linux_bit_depth);
                                    this.save_config();
                                    cx.notify();
                                }))
                                .child(text(self.language, sr.label()))
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_secondary))
                            .child(text(self.language, "Bit Derinliği (Bit Depth)")),
                    )
                    .child(div().flex().flex_wrap().gap(px(6.0)).children(
                        LinuxBitDepth::ALL.iter().enumerate().map(|(i, &bd)| {
                            let is_sel = active_bits == bd;
                            div()
                                .id(ElementId::Name(format!("linux-bd-{i}").into()))
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(7.0))
                                .bg(if is_sel {
                                    rgb(pal.bg_row_active)
                                } else {
                                    rgb(pal.bg_row)
                                })
                                .border_1()
                                .border_color(if is_sel {
                                    rgb(pal.accent)
                                } else {
                                    rgb(pal.border_subtle)
                                })
                                .hover(|s| s.bg(rgb(pal.bg_row_hover)))
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_weight(if is_sel {
                                    gpui::FontWeight::SEMIBOLD
                                } else {
                                    gpui::FontWeight::NORMAL
                                })
                                .text_color(if is_sel {
                                    rgb(pal.accent_soft_text)
                                } else {
                                    rgb(pal.text_primary)
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.linux_bit_depth = bd;
                                    this.audio.set_output_format(this.linux_sample_rate, bd);
                                    this.save_config();
                                    cx.notify();
                                }))
                                .child(text(self.language, bd.label()))
                        }),
                    )),
            )
    }

    fn render_stream_quality_section(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active_q = self.audio_quality;
        let norm_on = self.normalize_volume;

        ui::kit::card(ui::kit::Surface::Container, &pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(pal.text_muted))
                            .child(lucide_icon("radio", 13.0, rgb(pal.text_muted)))
                            .child(text(self.language, "DEEZER AKIŞ KALİTESİ")),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(rgb(pal.accent_bright))
                            .child(format!(
                                "{} • {}",
                                text(self.language, active_q.badge()),
                                text(self.language, &self.audio_diag.badge)
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.0))
                    .children(AudioQuality::ALL.iter().enumerate().map(|(i, &q)| {
                        let is_sel = active_q == q;
                        div()
                            .id(ElementId::Name(format!("stream-quality-{i}").into()))
                            .w(px(350.0))
                            .p(px(12.0))
                            .rounded(px(9.0))
                            .bg(if is_sel {
                                rgb(pal.bg_row_active)
                            } else {
                                rgb(pal.bg_row)
                            })
                            .border_1()
                            .border_color(if is_sel {
                                rgb(pal.accent)
                            } else {
                                rgb(pal.border_subtle)
                            })
                            .hover(|s| s.bg(rgb(pal.bg_row_hover)))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.audio_quality = q;
                                #[cfg(target_os = "linux")]
                                if q == AudioQuality::Master {
                                    this.linux_sample_rate = LinuxSampleRate::Hz192000;
                                    this.linux_bit_depth = LinuxBitDepth::Bit24;
                                    this.audio.set_output_format(
                                        LinuxSampleRate::Hz192000,
                                        LinuxBitDepth::Bit24,
                                    );
                                }
                                this.engine.set_audio_quality(q, this.normalize_volume);
                                this.save_config();
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_weight(gpui::FontWeight::BOLD)
                                            .text_color(if is_sel {
                                                rgb(pal.accent_soft_text)
                                            } else {
                                                rgb(pal.text_primary)
                                            })
                                            .child(text(self.language, q.title())),
                                    )
                                    .child(lucide_icon(
                                        if is_sel { "check-circle-2" } else { "circle" },
                                        13.0,
                                        rgb(if is_sel {
                                            pal.accent_bright
                                        } else {
                                            pal.text_muted
                                        }),
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .line_height(px(15.0))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(text(self.language, q.subtitle())),
                            )
                    })),
            )
            .child(
                div()
                    .id("normalize-volume-toggle")
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(if norm_on {
                        rgb(pal.bg_row_active)
                    } else {
                        rgb(pal.bg_row)
                    })
                    .border_1()
                    .border_color(if norm_on {
                        rgb(pal.accent)
                    } else {
                        rgb(pal.border_subtle)
                    })
                    .hover(|s| s.bg(rgb(pal.bg_row_hover)))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.normalize_volume = !this.normalize_volume;
                        this.engine
                            .set_audio_quality(this.audio_quality, this.normalize_volume);
                        this.save_config();
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(text(self.language, "Ses Seviyesini Normalize Et")),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .child(text(
                                        self.language,
                                        "Parçalar arasındaki ani ses yüksekliği farklarını dengeler",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .w(px(38.0))
                            .h(px(22.0))
                            .px(px(3.0))
                            .rounded(px(11.0))
                            .bg(if norm_on {
                                rgb(pal.success_container)
                            } else {
                                rgb(pal.bg_chip_hover)
                            })
                            .flex()
                            .items_center()
                            .justify_start()
                            .when(norm_on, |track| track.justify_end())
                            .child(
                                div()
                                    .w(px(16.0))
                                    .h(px(16.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.text_primary)),
                            ),
                    ),
            )
    }

    /// Ses önbelleği yalnızca akışı Nocturne'ün kendisinin indirdiği Linux'ta var.
    #[cfg(not(target_os = "linux"))]
    fn render_audio_cache_section(
        &mut self,
        pal: ThemePalette,
        _: &mut Context<Self>,
    ) -> impl IntoElement {
        audio_cache_card(self.language, pal).child(
            div()
                .text_size(px(10.5))
                .text_color(rgb(pal.text_secondary))
                .child(text(
                    self.language,
                    "Windows'ta ses Deezer web oynatıcısından geldiği için ses önbelleği ve çevrimdışı mod kullanılamaz.",
                )),
        )
    }

    #[cfg(target_os = "linux")]
    fn render_audio_cache_section(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cache = &self.audio_cache;
        let enabled = cache.is_enabled();
        let offline_mode = cache.offline_mode();
        let unavailable = cache.is_unavailable();
        let network_down = cache.is_network_down();
        let max_bytes = cache.max_bytes();
        let usage = format!(
            "{} / {}",
            format_size(cache.usage_bytes()),
            format_size(max_bytes)
        );
        let warning = |message: String| {
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(10.5))
                .text_color(rgb(pal.warning))
                .child(lucide_icon("triangle-alert", 12.0, rgb(pal.warning)).flex_shrink_0())
                .child(message)
        };

        audio_cache_card(self.language, pal)
            .when(unavailable, |card| {
                card.child(warning(text(
                    self.language,
                    "Şifreleme anahtarına erişilemiyor; ses önbelleği bu oturumda kullanılamaz.",
                )))
            })
            .child(
                switch_row(
                    "audio-cache-toggle",
                    text(self.language, "Ses Önbelleği"),
                    text(
                        self.language,
                        if enabled {
                            "Çalınan parçalar şifrelenip diske kaydedilir ve sonraki çalışta indirilmeden açılır"
                        } else {
                            "Kapalıyken yeni parça kaydedilmez; kayıtlı parçalar çalınmaya devam eder"
                        },
                    ),
                    enabled,
                    pal,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.audio_cache
                        .set_enabled(!this.audio_cache.is_enabled());
                    this.save_config();
                    cx.notify();
                })),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(rgb(pal.text_secondary))
                    .child(text(self.language, "En Büyük Önbellek Boyutu")),
            )
            .child(
                div().flex().flex_wrap().gap(px(6.0)).children(
                    LIMIT_CHOICES_MB.iter().map(|&megabytes| {
                        let bytes = u64::from(megabytes) * MIB;
                        let selected = max_bytes == bytes;
                        div()
                            .id(ElementId::Name(format!("cache-limit-{megabytes}").into()))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(rgb(if selected { pal.accent } else { pal.bg_chip }))
                            .border_1()
                            .border_color(rgb(if selected {
                                pal.accent_bright
                            } else {
                                pal.border_strong
                            }))
                            .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(rgb(pal.text_primary))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.audio_cache.set_max_bytes(bytes);
                                this.save_config();
                                cx.notify();
                            }))
                            .child(format_size_choice(megabytes))
                    }),
                ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(pal.text_secondary))
                            .child(format!("{}: {usage}", text(self.language, "Kullanılan Alan"))),
                    )
                    .child(
                        ui::kit::button(
                            "clear-audio-cache",
                            ui::kit::ButtonVariant::Tonal,
                            ui::kit::ControlSize::Small,
                            Some("trash-2"),
                            text(self.language, "Ses Önbelleğini Temizle"),
                            &pal,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.audio_cache.clear();
                            this.action_notice = Some((
                                text(this.language, "Ses önbelleği temizlendi."),
                                std::time::Instant::now(),
                            ));
                            cx.notify();
                        })),
                    ),
            )
            .child(
                switch_row(
                    "offline-mode-toggle",
                    text(self.language, "Çevrimdışı Mod"),
                    text(
                        self.language,
                        "Yalnızca önbellekteki parçalar çalınır; diğerleri atlanır",
                    ),
                    offline_mode,
                    pal,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.audio_cache
                        .set_offline_mode(!this.audio_cache.offline_mode());
                    this.save_config();
                    cx.notify();
                })),
            )
            .when(cache.verification_required(), |card| {
                card.child(warning(text(
                    self.language,
                    crate::audio_cache::VERIFICATION_REQUIRED_MESSAGE,
                )))
            })
            .when(network_down, |card| {
                card.child(warning(text(
                    self.language,
                    "Ağ bağlantısı yok; yalnızca önbellekteki parçalar çalınabilir",
                )))
            })
    }

    fn render_spatial_section(
        &mut self,
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let spatial_on = self.audio.is_spatial_enabled();
        let active_mode = self.audio.spatial_mode();
        let active_desc = SPATIAL_MODES
            .iter()
            .find(|(m, _)| *m == active_mode)
            .map(|(_, d)| *d)
            .unwrap_or("Doğal stereo sahneyi bozmadan hafif kanal çapraz beslemesi (Crossfeed)");

        ui::kit::card(ui::kit::Surface::Container, &pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(9.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(pal.text_muted))
                            .child(lucide_icon("orbit", 13.0, rgb(pal.text_muted)))
                            .child(text(
                                self.language,
                                "UZAMSAL SES & HRTF KULAKLIK SAHNESİ",
                            )),
                    )
                    .child(
                        div()
                            .id("spatial-master-toggle")
                            .px(px(11.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(if spatial_on {
                                rgb(pal.success_container)
                            } else {
                                rgb(pal.bg_chip)
                            })
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_primary))
                            .on_click(cx.listener(|this, _, _, cx| {
                                let next_on = !this.audio.is_spatial_enabled();
                                let cur_mode = this.audio.spatial_mode();
                                let target_mode = if next_on && cur_mode == SpatialMode::Off {
                                    SpatialMode::Studio
                                } else {
                                    cur_mode
                                };
                                this.audio.set_spatial(next_on, target_mode);
                                this.save_config();
                                cx.notify();
                            }))
                            .child(if spatial_on {
                                text(self.language, "Açık")
                            } else {
                                text(self.language, "Kapalı (Bypass)")
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.0))
                    .children(SPATIAL_MODES.iter().enumerate().map(|(i, (mode, _))| {
                        let m = *mode;
                        let selected = spatial_on && active_mode == m;
                        div()
                            .id(ElementId::Name(format!("spatial-mode-{i}").into()))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(if selected {
                                rgb(pal.accent)
                            } else {
                                rgb(pal.bg_chip)
                            })
                            .border_1()
                            .border_color(if selected {
                                rgb(pal.accent_bright)
                            } else {
                                rgb(pal.border_strong)
                            })
                            .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .font_weight(if selected {
                                gpui::FontWeight::SEMIBOLD
                            } else {
                                gpui::FontWeight::NORMAL
                            })
                            .text_color(rgb(pal.text_primary))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.audio.set_spatial(true, m);
                                this.save_config();
                                cx.notify();
                            }))
                            .child(text(self.language, m.display_name()))
                    })),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(rgb(pal.text_secondary))
                    .child(if spatial_on {
                        text(self.language, active_desc)
                    } else {
                        text(
                            self.language,
                            "HRTF zaman gecikmesi, akustik kafa gölgesi ve erken oda yansımaları kapalı.",
                        )
                    }),
            )
    }

    fn render_eq_section(&mut self, pal: ThemePalette, cx: &mut Context<Self>) -> impl IntoElement {
        let preamp_val = self.eq_preamp_db;
        let preamp_label = if preamp_val > 0.05 {
            format!("+{preamp_val:.1} dB")
        } else {
            format!("{preamp_val:.1} dB")
        };
        let preset_input_empty = self.eq_preset_input.is_empty();
        let preset_input_display = if preset_input_empty {
            if self.preset_name_focused {
                "|".to_string()
            } else {
                text(self.language, "Yeni preset adı...")
            }
        } else if self.preset_name_focused {
            format!("{}|", self.eq_preset_input)
        } else {
            self.eq_preset_input.clone()
        };

        ui::kit::card(ui::kit::Surface::Container, &pal)
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(pal.text_muted))
                            .child(lucide_icon(
                                "sliders-horizontal",
                                13.0,
                                rgb(pal.text_muted),
                            ))
                            .child(format!(
                                "{} • {}",
                                text(self.language, "10-BANT PARAMETRİK EQ"),
                                self.eq_preset_name
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.0))
                            .child(
                                div()
                                    .id("eq-reset-bands")
                                    .px(px(9.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(pal.bg_chip))
                                    .border_1()
                                    .border_color(rgb(pal.border_subtle))
                                    .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
                                    .cursor_pointer()
                                    .text_size(px(10.5))
                                    .text_color(rgb(pal.text_secondary))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.eq_bands = [0.0; 10];
                                        this.eq_preamp_db = 0.0;
                                        this.eq_preset_name = "Flat".into();
                                        this.sync_eq();
                                        cx.notify();
                                    }))
                                    .child(text(self.language, "Tümünü Sıfırla")),
                            )
                            .child(
                                div()
                                    .id("eq-master-toggle")
                                    .px(px(11.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(if self.eq_enabled {
                                        rgb(pal.success_container)
                                    } else {
                                        rgb(pal.bg_chip)
                                    })
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.eq_enabled = !this.eq_enabled;
                                        this.sync_eq();
                                        cx.notify();
                                    }))
                                    .child(if self.eq_enabled {
                                        text(self.language, "Açık")
                                    } else {
                                        text(self.language, "Kapalı (Bypass)")
                                    }),
                            ),
                    ),
            )
            // Ön Kazanç (Preamp -12 dB .. +6 dB)
            .child(
                div()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.bg_row))
                    .border_1()
                    .border_color(rgb(pal.border_subtle))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .child(text(self.language, "Ön Kazanç (Preamp)")),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(rgb(pal.text_muted))
                                    .child(text(
                                        self.language,
                                        "Bas yükseltmede kırpılmayı önlemek için -12 dB ile +6 dB arası ayarlanır",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("eq-preamp-down")
                                    .w(px(26.0))
                                    .h(px(24.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(pal.bg_chip))
                                    .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(13.0))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.eq_preamp_db = (this.eq_preamp_db - 0.5).max(-12.0);
                                        this.sync_eq();
                                        cx.notify();
                                    }))
                                    .child("-"),
                            )
                            .child(
                                div()
                                    .id("eq-preamp-reset")
                                    .min_w(px(64.0))
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(pal.bg_chip))
                                    .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(if preamp_val.abs() > 0.05 {
                                        rgb(pal.accent_bright)
                                    } else {
                                        rgb(pal.text_secondary)
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.eq_preamp_db = 0.0;
                                        this.sync_eq();
                                        cx.notify();
                                    }))
                                    .child(preamp_label),
                            )
                            .child(
                                div()
                                    .id("eq-preamp-up")
                                    .w(px(26.0))
                                    .h(px(24.0))
                                    .rounded(px(6.0))
                                    .bg(rgb(pal.bg_chip))
                                    .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(13.0))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(pal.text_primary))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.eq_preamp_db = (this.eq_preamp_db + 0.5).min(6.0);
                                        this.sync_eq();
                                        cx.notify();
                                    }))
                                    .child("+"),
                            ),
                    ),
            )
            // 10-Bant Sütun Kaydırıcılar
            .child(
                div()
                    .h(px(176.0))
                    .px(px(6.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(rgb(pal.bg_row))
                    .flex()
                    .items_end()
                    .justify_between()
                    .gap(px(6.0))
                    .children((0..10).map(|i| {
                        let gain = self.eq_bands[i];
                        let positive_pct = (gain.max(0.0) / 12.0).clamp(0.0, 1.0);
                        let negative_pct = ((-gain).max(0.0) / 12.0).clamp(0.0, 1.0);
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(rgb(pal.accent_soft_text))
                                    .child(format!("{:+.1}", gain)),
                            )
                            .child(
                                div()
                                    .id(ElementId::Name(format!("eq-band-up-{i}").into()))
                                    .w(px(24.0))
                                    .h(px(18.0))
                                    .rounded(px(4.0))
                                    .bg(rgb(pal.bg_chip))
                                    .hover(|s| s.bg(rgb(pal.accent)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.eq_preset_name = "Custom".into();
                                        this.eq_bands[i] = (this.eq_bands[i] + 1.0).min(12.0);
                                        this.sync_eq();
                                        cx.notify();
                                    }))
                                    .child("+"),
                            )
                            .child(
                                div()
                                    .w(px(16.0))
                                    .h(px(76.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(pal.bg_chip))
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(36.0))
                                            .flex()
                                            .flex_col()
                                            .items_center()
                                            .justify_end()
                                            .child(
                                                div()
                                                    .w(px(12.0))
                                                    .h(gpui::relative(positive_pct))
                                                    .rounded(px(6.0))
                                                    .bg(rgb(pal.accent_bright)),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(2.0))
                                            .bg(rgb(pal.text_secondary)),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(36.0))
                                            .flex()
                                            .flex_col()
                                            .items_center()
                                            .justify_start()
                                            .child(
                                                div()
                                                    .w(px(12.0))
                                                    .h(gpui::relative(negative_pct))
                                                    .rounded(px(6.0))
                                                    .bg(rgb(pal.accent_bright)),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .id(ElementId::Name(format!("eq-band-dn-{i}").into()))
                                    .w(px(24.0))
                                    .h(px(18.0))
                                    .rounded(px(4.0))
                                    .bg(rgb(pal.bg_chip))
                                    .hover(|s| s.bg(rgb(pal.accent)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(11.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.eq_preset_name = "Custom".into();
                                        this.eq_bands[i] = (this.eq_bands[i] - 1.0).max(-12.0);
                                        this.sync_eq();
                                        cx.notify();
                                    }))
                                    .child("-"),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(rgb(pal.text_muted))
                                    .child(EQ_FREQS[i]),
                            )
                    })),
            )
            // Hazır Profiller + Kullanıcı Kayıtlı Presetleri
            .child(
                div()
                    .text_size(px(10.5))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(pal.text_muted))
                    .child(text(self.language, "Hazır Profiller")),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(self.preset_chip("Flat", [0.0; 10], pal, cx))
                    .child(self.preset_chip(
                        "Harman Over-Ear",
                        [3.2, 2.5, 0.8, -0.5, 0.0, 0.5, 1.5, 2.2, 1.8, 1.0],
                        pal,
                        cx,
                    ))
                    .child(self.preset_chip(
                        "Sub-Bass Phonk",
                        [6.5, 5.0, 2.5, 0.0, -1.0, 0.0, 1.2, 2.0, 2.5, 1.5],
                        pal,
                        cx,
                    ))
                    .child(self.preset_chip(
                        "Vocal & Acoustic",
                        [-1.5, -0.5, 0.5, 1.5, 2.5, 3.0, 2.5, 1.5, 0.5, 0.0],
                        pal,
                        cx,
                    ))
                    .child(self.preset_chip(
                        "V-Shape Club",
                        [5.0, 3.8, 1.5, -1.5, -2.5, -1.5, 1.0, 3.0, 4.5, 4.0],
                        pal,
                        cx,
                    ))
            )
            .when(!self.eq_presets.is_empty(), |body| {
                body.child(
                    div()
                        .text_size(px(10.5))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(pal.text_muted))
                        .child(text(self.language, "Kayıtlı Presetlerim")),
                )
                .child(
                    div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .children(self.eq_presets.iter().enumerate().map(|(idx, preset)| {
                        let name = preset.name.clone();
                        let is_active = self.eq_preset_name.as_ref() == name;
                        div()
                            .id(ElementId::Name(format!("user-preset-{idx}").into()))
                            .px(px(9.0))
                            .py(px(4.5))
                            .rounded(px(6.0))
                            .bg(if is_active {
                                rgb(pal.accent)
                            } else {
                                rgb(pal.bg_chip)
                            })
                            .border_1()
                            .border_color(if is_active {
                                rgb(pal.accent_bright)
                            } else {
                                rgb(pal.border_strong)
                            })
                            .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .text_color(rgb(pal.text_primary))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.apply_saved_preset(idx);
                                cx.notify();
                            }))
                            .child(name)
                            .child(
                                div()
                                    .id(ElementId::Name(format!("del-user-preset-{idx}").into()))
                                    .px(px(3.0))
                                    .rounded(px(3.0))
                                    .hover(|s| s.bg(rgb(pal.danger_container)))
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.delete_saved_preset(idx);
                                        cx.notify();
                                    }))
                                    .child(lucide_icon("x", 11.0, rgb(pal.text_secondary))),
                            )
                    })),
                )
            })
            // Yeni Preset Kaydetme Çubuğu
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("preset-name-input")
                            .flex_1()
                            .h(px(30.0))
                            .px(px(10.0))
                            .rounded(px(7.0))
                            .bg(rgb(pal.bg_row))
                            .border_1()
                            .border_color(if self.preset_name_focused {
                                rgb(pal.accent)
                            } else {
                                rgb(pal.border_strong)
                            })
                            .flex()
                            .items_center()
                            .cursor_text()
                            .text_size(px(11.5))
                            .text_color(if preset_input_empty {
                                rgb(pal.text_muted)
                            } else {
                                rgb(pal.text_primary)
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.preset_name_focused = true;
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }))
                            .child(preset_input_display),
                    )
                    .child(
                        div()
                            .id("save-preset-btn")
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .bg(rgb(pal.accent))
                            .hover(|s| s.bg(rgb(pal.accent_bright)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(11.5))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(pal.text_primary))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_preset_from_input();
                                cx.notify();
                            }))
                            .child(lucide_icon("save", 12.5, rgb(pal.text_primary)))
                            .child(text(self.language, "Preset Kaydet")),
                    ),
            )
    }

    fn preset_chip(
        &self,
        name: &'static str,
        bands: [f32; 10],
        pal: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.eq_preset_name.as_ref() == name;
        div()
            .id(ElementId::Name(format!("eq-preset-{name}").into()))
            .px(px(10.0))
            .py(px(4.5))
            .rounded(px(6.0))
            .bg(if active {
                rgb(pal.accent)
            } else {
                rgb(pal.bg_chip)
            })
            .hover(|s| s.bg(rgb(pal.bg_chip_hover)))
            .cursor_pointer()
            .text_size(px(11.0))
            .text_color(rgb(pal.text_primary))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.apply_preset(name, bands);
                cx.notify();
            }))
            .child(name)
    }
}

/// "Ses önbelleği" kartının başlığı.
fn audio_cache_card(language: LanguageSetting, pal: ThemePalette) -> gpui::Div {
    ui::kit::card(ui::kit::Surface::Container, &pal)
        .p(px(16.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(11.0))
                .font_weight(gpui::FontWeight::BOLD)
                .text_color(rgb(pal.text_muted))
                .child(lucide_icon("hard-drive", 13.0, rgb(pal.text_muted)))
                .child(text(language, "SES ÖNBELLEĞİ VE ÇEVRİMDIŞI")),
        )
}

/// Başlık, açıklama ve sağda anahtar içeren tıklanabilir satır.
#[cfg(target_os = "linux")]
fn switch_row(
    id: &'static str,
    title: String,
    description: String,
    on: bool,
    pal: ThemePalette,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(8.0))
        .bg(rgb(if on { pal.bg_row_active } else { pal.bg_row }))
        .border_1()
        .border_color(rgb(if on { pal.accent } else { pal.border_subtle }))
        .hover(|s| s.bg(rgb(pal.bg_row_hover)))
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(rgb(pal.text_primary))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(rgb(pal.text_secondary))
                        .child(description),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .w(px(38.0))
                .h(px(22.0))
                .px(px(3.0))
                .rounded(px(11.0))
                .bg(rgb(if on {
                    pal.success_container
                } else {
                    pal.bg_chip_hover
                }))
                .flex()
                .items_center()
                .justify_start()
                .when(on, |track| track.justify_end())
                .child(
                    div()
                        .w(px(16.0))
                        .h(px(16.0))
                        .rounded(px(8.0))
                        .bg(rgb(pal.text_primary)),
                ),
        )
}

/// `512 MB`, `2 GB`.
#[cfg(target_os = "linux")]
fn format_size_choice(megabytes: u32) -> String {
    if megabytes < 1024 {
        format!("{megabytes} MB")
    } else {
        format!("{} GB", megabytes / 1024)
    }
}

/// `412 MB`, `2.0 GB`.
#[cfg(target_os = "linux")]
fn format_size(bytes: u64) -> String {
    let megabytes = bytes as f64 / MIB as f64;
    if megabytes < 1024.0 {
        format!("{} MB", megabytes.round())
    } else {
        format!("{:.1} GB", megabytes / 1024.0)
    }
}

#[cfg(test)]
mod tests {
    use super::modal_max_height;

    #[test]
    fn modal_height_follows_viewport_within_bounds() {
        // Büyük pencere: eski sabit üst sınır korunur.
        assert_eq!(modal_max_height(1080.0), 740.0);
        // Orta pencere: kenar boşlukları kadar küçülür.
        assert_eq!(modal_max_height(600.0), 552.0);
        // Çok küçük pencere: alt sınır.
        assert_eq!(modal_max_height(200.0), 240.0);
    }
}

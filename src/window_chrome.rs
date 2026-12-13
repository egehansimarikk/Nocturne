//! İstemci taraflı pencere süslemeleri (Linux). Sistem başlık çubuğu olmayan
//! ortamlarda (GNOME Wayland) başlık çubuğunun işlevlerini üst çubuk üstlenir.
//! Hangi ortamda ekleneceğine [`should_use_client_chrome`] karar verir.

use std::sync::OnceLock;

use gpui::{
    Context, CursorStyle, Decorations, Div, InteractiveElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, ParentElement, ResizeEdge, StatefulInteractiveElement, Styled, Tiling, Window,
    WindowControls, div, prelude::*, px,
};

use crate::NocturneApp;
use crate::theme::ThemePalette;
use crate::ui;

const BUTTON_SIZE: f32 = 28.0;
const BUTTON_GAP: f32 = 4.0;
/// Düğmelerin üst çubukta kapladığı yaklaşık genişlik (sıkışık düzen eşiği için).
pub const CONTROLS_WIDTH: f32 = 3.0 * BUTTON_SIZE + 2.0 * BUTTON_GAP + 12.0;
const RESIZE_EDGE: f32 = 5.0;
const RESIZE_CORNER: f32 = 10.0;

/// Wayland'da sistem başlık çubuğu çizdiği bilinen masaüstleri. `PLASMA`, yalnız
/// `DESKTOP_SESSION=plasma` tanımlı KDE oturumları içindir.
const SSD_DESKTOPS: [&str; 8] = [
    "KDE", "PLASMA", "HYPRLAND", "SWAY", "XFCE", "LXQT", "CINNAMON", "MATE",
];

/// Başlık çubuğunu uygulamanın çizip çizmeyeceği. GPUI `Server` bildirse de
/// GNOME gibi sistem başlık çubuğu beklenmeyen ortamlarda `true` döner.
/// `xdg_current_desktop`, [`desktop_names`] ile birleştirilmiş masaüstü adlarıdır.
pub fn should_use_client_chrome(
    decorations: Decorations,
    xdg_current_desktop: Option<&str>,
    wayland_display: Option<&str>,
) -> bool {
    if matches!(decorations, Decorations::Client { .. }) {
        return true;
    }
    let desktop = xdg_current_desktop.unwrap_or_default().to_ascii_uppercase();
    // KDE önce gelir: sistem başlık çubuğunun yanına ikinci düğme takımı eklenmez.
    if desktop.contains("KDE") {
        return false;
    }
    if desktop.contains("GNOME") {
        return true;
    }
    wayland_display.is_some_and(|display| !display.is_empty())
        && !SSD_DESKTOPS.iter().any(|name| desktop.contains(name))
}

/// `XDG_CURRENT_DESKTOP` ile `DESKTOP_SESSION` değerlerini birlikte sınanacak
/// tek metne çevirir; biri eksik ya da genel bir ad olabilir.
fn desktop_names(xdg_current_desktop: Option<&str>, desktop_session: Option<&str>) -> String {
    [xdg_current_desktop, desktop_session]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(":")
}

/// (masaüstü adları, `WAYLAND_DISPLAY`). Her karede okunmaması için saklanır.
fn session_environment() -> &'static (String, Option<String>) {
    static ENVIRONMENT: OnceLock<(String, Option<String>)> = OnceLock::new();
    ENVIRONMENT.get_or_init(|| {
        let var = |name: &str| std::env::var(name).ok();
        (
            desktop_names(
                var("XDG_CURRENT_DESKTOP").as_deref(),
                var("DESKTOP_SESSION").as_deref(),
            ),
            var("WAYLAND_DISPLAY"),
        )
    })
}

/// Süslemeleri uygulama çizmeliyse pencerenin kenara yaslanma durumu.
pub fn client_tiling(window: &Window) -> Option<Tiling> {
    let decorations = window.window_decorations();
    let (desktop, wayland_display) = session_environment();
    if !should_use_client_chrome(decorations, Some(desktop), wayland_display.as_deref()) {
        return None;
    }
    Some(match decorations {
        Decorations::Client { tiling } => tiling,
        // Ortam kuralıyla açıldı: GPUI kenar bilgisi vermez. Ekranı kaplayan
        // pencere kenarlarından boyutlandırılmamalı.
        Decorations::Server if window.is_maximized() => Tiling::tiled(),
        Decorations::Server => Tiling::default(),
    })
}

/// Küçült, ekranı kapla / geri al ve kapat düğmeleri. Birleştiricinin
/// desteklemediğini bildirdiği işlemler için düğme eklenmez.
pub fn window_controls(window: &Window, pal: &ThemePalette) -> Div {
    let supported: WindowControls = window.window_controls();
    let button = |id: &'static str, icon: &'static str| {
        ui::kit::icon_button(
            id,
            icon,
            BUTTON_SIZE,
            ui::kit::IconButtonStyle::Standard,
            pal,
        )
    };
    swallow_titlebar_press(div())
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(BUTTON_GAP))
        .when(supported.minimize, |row| {
            row.child(
                button("window-minimize", "minus")
                    .on_click(|_, window, _| window.minimize_window()),
            )
        })
        .when(supported.maximize, |row| {
            let icon = if window.is_maximized() {
                "copy"
            } else {
                "square"
            };
            row.child(button("window-maximize", icon).on_click(|_, window, _| window.zoom_window()))
        })
        // Sistem kapat düğmesiyle aynı yol: `on_window_closed` ayarları kaydedip çıkar.
        .child(button("window-close", "x").on_click(|_, window, _| window.remove_window()))
}

/// Üst çubuktaki etkileşimli bir grubu işaretler: buradaki basışlar pencereyi
/// sürüklemez, çift tıklama ekranı kaplatmaz.
pub fn swallow_titlebar_press<E: InteractiveElement>(element: E) -> E {
    element
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

/// Üst çubuğun boş alanı: sürükle (taşı), çift tıkla (ekranı kapla), sağ tıkla
/// (pencere menüsü).
pub fn titlebar_gestures<E: InteractiveElement + StatefulInteractiveElement>(
    bar: E,
    cx: &mut Context<NocturneApp>,
) -> E {
    bar.on_mouse_down(
        MouseButton::Left,
        cx.listener(|this, event: &MouseDownEvent, window, _| {
            let double_click = event.click_count == 2;
            // Taşıma ilk harekette başlar; hemen başlatmak çift tıklamayı yutar.
            this.titlebar_drag_armed = !double_click;
            if double_click && window.window_controls().maximize {
                window.zoom_window();
            }
        }),
    )
    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, _| {
        if this.titlebar_drag_armed {
            this.titlebar_drag_armed = false;
            if event.pressed_button == Some(MouseButton::Left) {
                window.start_window_move();
            }
        }
    }))
    .on_mouse_up(
        MouseButton::Left,
        cx.listener(|this, _, _, _| this.titlebar_drag_armed = false),
    )
    .on_mouse_down(MouseButton::Right, |event, window, _| {
        window.show_window_menu(event.position);
    })
}

/// Pencerenin kenar ve köşelerindeki yeniden boyutlandırma şeritleri. Yaslanmış
/// (ya da ekranı kaplayan) kenarlar boyutlandırılmaz.
pub fn resize_handles(tiling: Tiling) -> Vec<Div> {
    use CursorStyle::{
        ResizeLeftRight, ResizeUpDown, ResizeUpLeftDownRight, ResizeUpRightDownLeft,
    };

    let edge = px(RESIZE_EDGE);
    let corner = px(RESIZE_CORNER);
    let handle = |resize: ResizeEdge, cursor: CursorStyle| {
        div()
            .absolute()
            .cursor(cursor)
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                window.start_window_resize(resize);
            })
    };
    let top = !tiling.top;
    let bottom = !tiling.bottom;
    let left = !tiling.left;
    let right = !tiling.right;

    // Köşeler sonda: üst üste binen yerde kenarlardan önce gelirler.
    [
        top.then(|| {
            handle(ResizeEdge::Top, ResizeUpDown)
                .top_0()
                .left_0()
                .right_0()
                .h(edge)
        }),
        bottom.then(|| {
            handle(ResizeEdge::Bottom, ResizeUpDown)
                .bottom_0()
                .left_0()
                .right_0()
                .h(edge)
        }),
        left.then(|| {
            handle(ResizeEdge::Left, ResizeLeftRight)
                .left_0()
                .top_0()
                .bottom_0()
                .w(edge)
        }),
        right.then(|| {
            handle(ResizeEdge::Right, ResizeLeftRight)
                .right_0()
                .top_0()
                .bottom_0()
                .w(edge)
        }),
        (top && left).then(|| {
            handle(ResizeEdge::TopLeft, ResizeUpLeftDownRight)
                .top_0()
                .left_0()
                .size(corner)
        }),
        (top && right).then(|| {
            handle(ResizeEdge::TopRight, ResizeUpRightDownLeft)
                .top_0()
                .right_0()
                .size(corner)
        }),
        (bottom && left).then(|| {
            handle(ResizeEdge::BottomLeft, ResizeUpRightDownLeft)
                .bottom_0()
                .left_0()
                .size(corner)
        }),
        (bottom && right).then(|| {
            handle(ResizeEdge::BottomRight, ResizeUpLeftDownRight)
                .bottom_0()
                .right_0()
                .size(corner)
        }),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAYLAND: Option<&str> = Some("wayland-0");

    fn server(desktop: Option<&str>, wayland_display: Option<&str>) -> bool {
        should_use_client_chrome(Decorations::Server, desktop, wayland_display)
    }

    #[test]
    fn gnome_sessions_get_client_chrome_even_when_server_is_reported() {
        for desktop in [
            "GNOME",
            "ubuntu:GNOME",
            "pop:GNOME",
            "GNOME-Classic:GNOME",
            "gnome",
        ] {
            assert!(server(Some(desktop), WAYLAND), "{desktop}");
        }
        // GNOME kuralı Wayland değişkenine bağlı değildir.
        assert!(server(Some("GNOME"), None));
    }

    #[test]
    fn kde_keeps_its_native_titlebar() {
        for desktop in ["KDE", "kde", "KDE:plasma", ":plasma"] {
            assert!(!server(Some(desktop), WAYLAND), "{desktop}");
            assert!(!server(Some(desktop), None), "{desktop}");
        }
    }

    #[test]
    fn explicit_client_decorations_always_get_client_chrome() {
        let client = Decorations::Client {
            tiling: Tiling::default(),
        };
        for desktop in [None, Some("GNOME"), Some("KDE"), Some("sway")] {
            for wayland in [None, WAYLAND] {
                assert!(
                    should_use_client_chrome(client, desktop, wayland),
                    "{desktop:?} {wayland:?}"
                );
            }
        }
    }

    #[test]
    fn unknown_wayland_sessions_get_client_chrome() {
        for desktop in [None, Some(""), Some("niri"), Some("river")] {
            assert!(server(desktop, WAYLAND), "{desktop:?}");
            // Wayland dışında GPUI'nin bildirdiğine güvenilir.
            assert!(!server(desktop, None), "{desktop:?}");
            assert!(!server(desktop, Some("")), "{desktop:?}");
        }
    }

    #[test]
    fn known_server_decorating_desktops_are_left_alone() {
        for desktop in ["Hyprland", "sway", "XFCE", "LXQt", "X-Cinnamon", "MATE"] {
            assert!(!server(Some(desktop), WAYLAND), "{desktop}");
        }
    }

    #[test]
    fn desktop_session_counts_alongside_xdg_current_desktop() {
        let check = |xdg, session| server(Some(&desktop_names(xdg, session)), WAYLAND);
        assert!(check(None, Some("gnome")));
        assert!(check(Some("Unity"), Some("ubuntu-gnome")));
        assert!(!check(None, Some("plasma")));
        assert!(!check(Some("KDE"), Some("plasma")));
        assert!(!check(None, Some("xfce")));
        assert_eq!(desktop_names(None, None), "");
    }
}

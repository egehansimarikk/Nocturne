//! İstemci taraflı pencere süslemeleri (Linux). Sunucu taraflı süsleme sunmayan
//! birleştiricilerde (GNOME Wayland) başlık çubuğunun işlevlerini üst çubuk
//! üstlenir. Sistem başlık çubuğu varken (KDE Plasma, X11) hiçbiri eklenmez.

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

/// Süslemeleri uygulama çizmeliyse pencerenin kenara yaslanma durumu.
pub fn client_tiling(window: &Window) -> Option<Tiling> {
    match window.window_decorations() {
        Decorations::Server => None,
        Decorations::Client { tiling } => Some(tiling),
    }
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

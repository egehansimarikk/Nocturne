use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, PropMode};

pub const ICON_PNG: &[u8] = include_bytes!("../assets/nocturne.png");

pub fn apply_window_icon(window: &Window) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };

    let xid = match handle.as_raw() {
        RawWindowHandle::Xlib(h) => h.window as u32,
        RawWindowHandle::Xcb(h) => h.window.get(),
        _ => return,
    };

    let Ok(img) = image::load_from_memory(ICON_PNG) else {
        return;
    };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();

    let mut data = Vec::with_capacity((w * h + 2) as usize);
    data.push(w);
    data.push(h);
    for px in rgba.pixels() {
        let [r, g, b, a] = px.0;
        let argb = ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
        data.push(argb);
    }

    let bytes: Vec<u8> = data.iter().flat_map(|v| v.to_ne_bytes()).collect();

    if let Ok((conn, _)) = x11rb::connect(None) {
        if let Ok(atom_cookie) = conn.intern_atom(false, b"_NET_WM_ICON") {
            if let Ok(atom_reply) = atom_cookie.reply() {
                let _ = conn.change_property(
                    PropMode::REPLACE,
                    xid,
                    atom_reply.atom,
                    AtomEnum::CARDINAL,
                    32,
                    data.len() as u32,
                    &bytes,
                );
                let _ = conn.flush();
            }
        }
    }
}

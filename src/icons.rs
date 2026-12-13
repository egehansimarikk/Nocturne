use gpui::{AssetSource, Result, Rgba, SharedString, Styled, Svg, svg};
use std::borrow::Cow;

pub struct NocturneAssets;

macro_rules! embed_lucide {
    ($path:expr, [ $( $file:literal ),* $(,)? ]) => {
        match $path {
            $(
                concat!("icons/lucide/", $file) => Some(Cow::Borrowed(include_bytes!(concat!(
                    "../assets/icons/lucide/",
                    $file
                )))),
            )*
            _ => None,
        }
    };
}

impl AssetSource for NocturneAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(embed_lucide!(
            path,
            [
                "check.svg",
                "copy.svg",
                "square.svg",
                "chevron-down.svg",
                "chevron-left.svg",
                "chevron-right.svg",
                "circle-user-round.svg",
                "discord.svg",
                "disc-3.svg",
                "download.svg",
                "github-update.svg",
                "headphones.svg",
                "heart-filled.svg",
                "heart.svg",
                "home.svg",
                "list-music.svg",
                "list-plus.svg",
                "log-out.svg",
                "minus.svg",
                "music.svg",
                "palette.svg",
                "pause-filled.svg",
                "play-filled.svg",
                "play.svg",
                "plus.svg",
                "radio.svg",
                "refresh-cw.svg",
                "repeat-one.svg",
                "repeat.svg",
                "search.svg",
                "settings.svg",
                "share-2.svg",
                "shuffle.svg",
                "skip-back.svg",
                "skip-forward.svg",
                "sliders-horizontal.svg",
                "speaker.svg",
                "trash-2.svg",
                "volume-1.svg",
                "volume-2.svg",
                "volume-x.svg",
                "x.svg",
                "orbit.svg",
                "languages.svg",
                "triangle-alert.svg",
                "loader-circle.svg",
                "hard-drive.svg",
                "wifi-off.svg",
            ]
        ))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let all = [
            "icons/lucide/hard-drive.svg",
            "icons/lucide/wifi-off.svg",
            "icons/lucide/chevron-left.svg",
            "icons/lucide/chevron-right.svg",
            "icons/lucide/circle-user-round.svg",
            "icons/lucide/copy.svg",
            "icons/lucide/square.svg",
            "icons/lucide/discord.svg",
            "icons/lucide/disc-3.svg",
            "icons/lucide/download.svg",
            "icons/lucide/github-update.svg",
            "icons/lucide/headphones.svg",
            "icons/lucide/heart-filled.svg",
            "icons/lucide/heart.svg",
            "icons/lucide/home.svg",
            "icons/lucide/list-music.svg",
            "icons/lucide/list-plus.svg",
            "icons/lucide/log-out.svg",
            "icons/lucide/minus.svg",
            "icons/lucide/music.svg",
            "icons/lucide/palette.svg",
            "icons/lucide/pause-filled.svg",
            "icons/lucide/play-filled.svg",
            "icons/lucide/play.svg",
            "icons/lucide/plus.svg",
            "icons/lucide/radio.svg",
            "icons/lucide/refresh-cw.svg",
            "icons/lucide/repeat-one.svg",
            "icons/lucide/repeat.svg",
            "icons/lucide/search.svg",
            "icons/lucide/settings.svg",
            "icons/lucide/share-2.svg",
            "icons/lucide/shuffle.svg",
            "icons/lucide/skip-back.svg",
            "icons/lucide/skip-forward.svg",
            "icons/lucide/sliders-horizontal.svg",
            "icons/lucide/speaker.svg",
            "icons/lucide/trash-2.svg",
            "icons/lucide/volume-1.svg",
            "icons/lucide/volume-2.svg",
            "icons/lucide/volume-x.svg",
            "icons/lucide/x.svg",
            "icons/lucide/orbit.svg",
            "icons/lucide/languages.svg",
            "icons/lucide/triangle-alert.svg",
            "icons/lucide/loader-circle.svg",
        ];

        Ok(all
            .iter()
            .filter(|entry| entry.starts_with(path))
            .map(|&entry| SharedString::from(entry))
            .collect())
    }
}

pub fn lucide_icon(name: &'static str, size_px: f32, color: Rgba) -> Svg {
    let path = match name {
        "chevron-left" => SharedString::new_static("icons/lucide/chevron-left.svg"),
        "chevron-right" => SharedString::new_static("icons/lucide/chevron-right.svg"),
        "circle-user-round" => SharedString::new_static("icons/lucide/circle-user-round.svg"),
        "discord" => SharedString::new_static("icons/lucide/discord.svg"),
        "disc-3" => SharedString::new_static("icons/lucide/disc-3.svg"),
        "download" => SharedString::new_static("icons/lucide/download.svg"),
        "github-update" => SharedString::new_static("icons/lucide/github-update.svg"),
        "headphones" => SharedString::new_static("icons/lucide/headphones.svg"),
        "heart-filled" => SharedString::new_static("icons/lucide/heart-filled.svg"),
        "heart" => SharedString::new_static("icons/lucide/heart.svg"),
        "home" => SharedString::new_static("icons/lucide/home.svg"),
        "list-music" => SharedString::new_static("icons/lucide/list-music.svg"),
        "list-plus" => SharedString::new_static("icons/lucide/list-plus.svg"),
        "log-out" => SharedString::new_static("icons/lucide/log-out.svg"),
        "minus" => SharedString::new_static("icons/lucide/minus.svg"),
        "music" => SharedString::new_static("icons/lucide/music.svg"),
        "palette" => SharedString::new_static("icons/lucide/palette.svg"),
        "pause-filled" => SharedString::new_static("icons/lucide/pause-filled.svg"),
        "play-filled" => SharedString::new_static("icons/lucide/play-filled.svg"),
        "play" => SharedString::new_static("icons/lucide/play.svg"),
        "plus" => SharedString::new_static("icons/lucide/plus.svg"),
        "radio" => SharedString::new_static("icons/lucide/radio.svg"),
        "refresh-cw" => SharedString::new_static("icons/lucide/refresh-cw.svg"),
        "repeat-one" => SharedString::new_static("icons/lucide/repeat-one.svg"),
        "repeat" => SharedString::new_static("icons/lucide/repeat.svg"),
        "search" => SharedString::new_static("icons/lucide/search.svg"),
        "settings" => SharedString::new_static("icons/lucide/settings.svg"),
        "share-2" => SharedString::new_static("icons/lucide/share-2.svg"),
        "shuffle" => SharedString::new_static("icons/lucide/shuffle.svg"),
        "skip-back" => SharedString::new_static("icons/lucide/skip-back.svg"),
        "skip-forward" => SharedString::new_static("icons/lucide/skip-forward.svg"),
        "sliders-horizontal" => SharedString::new_static("icons/lucide/sliders-horizontal.svg"),
        "speaker" => SharedString::new_static("icons/lucide/speaker.svg"),
        "trash-2" => SharedString::new_static("icons/lucide/trash-2.svg"),
        "volume-1" => SharedString::new_static("icons/lucide/volume-1.svg"),
        "volume-2" => SharedString::new_static("icons/lucide/volume-2.svg"),
        "volume-x" => SharedString::new_static("icons/lucide/volume-x.svg"),
        "orbit" => SharedString::new_static("icons/lucide/orbit.svg"),
        "languages" => SharedString::new_static("icons/lucide/languages.svg"),
        "triangle-alert" => SharedString::new_static("icons/lucide/triangle-alert.svg"),
        "loader-circle" => SharedString::new_static("icons/lucide/loader-circle.svg"),
        "x" => SharedString::new_static("icons/lucide/x.svg"),
        _ => SharedString::new(format!("icons/lucide/{name}.svg")),
    };

    svg()
        .path(path)
        .size(gpui::px(size_px))
        .text_color(color)
        .flex_shrink_0()
}

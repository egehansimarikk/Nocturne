use crate::webview_bridge::{BridgeCommand, PlaybackState};
use std::collections::HashMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use zbus::blocking::connection::Builder;
use zbus::interface;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

#[derive(Debug, Clone, Default)]
pub struct MprisSharedState {
    pub playback: PlaybackState,
}

struct MprisRoot;

#[interface(name = "org.mpris.MediaPlayer2")]
impl MprisRoot {
    fn raise(&self) {}

    fn quit(&self) {
        std::process::exit(0);
    }

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn identity(&self) -> String {
        "Nocturne".to_string()
    }

    #[zbus(property)]
    fn desktop_entry(&self) -> String {
        "nocturne-deezer".to_string()
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        vec!["audio/flac".to_string(), "audio/mpeg".to_string()]
    }
}

struct MprisPlayer {
    state: Arc<Mutex<MprisSharedState>>,
    cmd_tx: Sender<BridgeCommand>,
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl MprisPlayer {
    fn next(&self) {
        let _ = self
            .cmd_tx
            .send(BridgeCommand::SendCommand("next".to_string()));
    }

    fn previous(&self) {
        let _ = self
            .cmd_tx
            .send(BridgeCommand::SendCommand("restart".to_string()));
    }

    fn pause(&self) {
        let _ = self
            .cmd_tx
            .send(BridgeCommand::SendCommand("pause".to_string()));
    }

    fn play_pause(&self) {
        let _ = self
            .cmd_tx
            .send(BridgeCommand::SendCommand("toggle".to_string()));
    }

    fn stop(&self) {
        let _ = self
            .cmd_tx
            .send(BridgeCommand::SendCommand("stop".to_string()));
    }

    fn play(&self) {
        let _ = self
            .cmd_tx
            .send(BridgeCommand::SendCommand("play".to_string()));
    }

    fn seek(&self, offset_us: i64) {
        let current_sec = self
            .state
            .lock()
            .map(|s| s.playback.current_time)
            .unwrap_or(0.0);
        let target_sec = (current_sec + (offset_us as f64 / 1_000_000.0)).max(0.0);
        let _ = self.cmd_tx.send(BridgeCommand::SeekTo(target_sec));
    }

    fn set_position(&self, _track_id: ObjectPath<'_>, position_us: i64) {
        let target_sec = (position_us as f64 / 1_000_000.0).max(0.0);
        let _ = self.cmd_tx.send(BridgeCommand::SeekTo(target_sec));
    }

    fn open_uri(&self, _uri: String) {}

    #[zbus(property)]
    fn playback_status(&self) -> String {
        let pb = self
            .state
            .lock()
            .map(|s| s.playback.clone())
            .unwrap_or_default();
        if pb.track_id == 0 && pb.title.is_empty() {
            "Stopped".to_string()
        } else if pb.is_playing {
            "Playing".to_string()
        } else {
            "Paused".to_string()
        }
    }

    #[zbus(property)]
    fn loop_status(&self) -> String {
        "None".to_string()
    }

    #[zbus(property)]
    fn set_loop_status(&self, _status: String) {}

    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn set_rate(&self, _rate: f64) {}

    #[zbus(property)]
    fn shuffle(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn set_shuffle(&self, _shuffle: bool) {}

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let pb = self
            .state
            .lock()
            .map(|s| s.playback.clone())
            .unwrap_or_default();
        let mut map = HashMap::new();

        let track_path = format!("/org/nocturne/track/{}", pb.track_id.max(1));
        if let Ok(obj_path) = ObjectPath::try_from(track_path)
            && let Ok(val) = OwnedValue::try_from(Value::from(obj_path))
        {
            map.insert("mpris:trackid".to_string(), val);
        }

        let length_us = (pb.duration.max(0.0) * 1_000_000.0) as i64;
        if let Ok(val) = OwnedValue::try_from(Value::from(length_us)) {
            map.insert("mpris:length".to_string(), val);
        }

        if !pb.artwork.trim().is_empty()
            && let Ok(val) = OwnedValue::try_from(Value::from(pb.artwork))
        {
            map.insert("mpris:artUrl".to_string(), val);
        }

        let title = if pb.title.trim().is_empty() {
            "Nocturne".to_string()
        } else {
            pb.title
        };
        if let Ok(val) = OwnedValue::try_from(Value::from(title)) {
            map.insert("xesam:title".to_string(), val);
        }

        let artists = if pb.artist.trim().is_empty() {
            vec!["Deezer Hi-Fi".to_string()]
        } else {
            vec![pb.artist]
        };
        if let Ok(val) = OwnedValue::try_from(Value::from(artists)) {
            map.insert("xesam:artist".to_string(), val);
        }

        map
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.state
            .lock()
            .map(|s| s.playback.volume as f64)
            .unwrap_or(0.85)
    }

    #[zbus(property)]
    fn set_volume(&self, vol: f64) {
        let clamped = vol.clamp(0.0, 1.0) as f32;
        let _ = self.cmd_tx.send(BridgeCommand::SetVolume(clamped));
    }

    #[zbus(property)]
    fn position(&self) -> i64 {
        self.state
            .lock()
            .map(|s| (s.playback.current_time.max(0.0) * 1_000_000.0) as i64)
            .unwrap_or(0)
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
}

pub struct MprisHandle {
    shared: Arc<Mutex<MprisSharedState>>,
    conn: zbus::blocking::Connection,
    last_track_id: u64,
    last_is_playing: bool,
    last_title: String,
}

impl MprisHandle {
    pub fn start(cmd_tx: Sender<BridgeCommand>) -> Option<Self> {
        let shared = Arc::new(Mutex::new(MprisSharedState::default()));
        let player = MprisPlayer {
            state: Arc::clone(&shared),
            cmd_tx,
        };

        let conn = Builder::session()
            .ok()?
            .name("org.mpris.MediaPlayer2.nocturne")
            .ok()?
            .serve_at("/org/mpris/MediaPlayer2", MprisRoot)
            .ok()?
            .serve_at("/org/mpris/MediaPlayer2", player)
            .ok()?
            .build()
            .ok()?;

        eprintln!("[Nocturne MPRIS2] D-Bus servisi aktif: org.mpris.MediaPlayer2.nocturne");

        Some(Self {
            shared,
            conn,
            last_track_id: 0,
            last_is_playing: false,
            last_title: String::new(),
        })
    }

    pub fn sync_state(&mut self, pb: &PlaybackState) {
        if let Ok(mut guard) = self.shared.lock() {
            guard.playback = pb.clone();
        }

        let track_changed = self.last_track_id != pb.track_id || self.last_title != pb.title;
        let status_changed = self.last_is_playing != pb.is_playing || track_changed;

        if !track_changed && !status_changed {
            return;
        }

        self.last_track_id = pb.track_id;
        self.last_is_playing = pb.is_playing;
        self.last_title = pb.title.clone();

        if let Ok(iface_ref) = self
            .conn
            .object_server()
            .interface::<_, MprisPlayer>("/org/mpris/MediaPlayer2")
            && let Ok(emitter) = SignalEmitter::new(self.conn.inner(), "/org/mpris/MediaPlayer2")
        {
            let iface = iface_ref.get();
            if status_changed {
                let _ = zbus::block_on(iface.playback_status_changed(&emitter));
            }
            if track_changed {
                let _ = zbus::block_on(iface.metadata_changed(&emitter));
            }
        }
    }
}

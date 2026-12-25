//! WebView2 STA iş parçacığında yaşayan oynatma yönlendiricisinin ([`Router`]) ses
//! motoruna ve köprüye bağlantısı. Kararların tümü `native_session.rs`'tedir.
use super::*;
use crate::audio_cache::AudioCache;
use crate::audio_engine::{AudioEngine, PlaybackBackend};
use crate::native_player::{NativeTrack, TrackSpec};
use crate::native_session::{NativeOutput, Router, Status};
use std::cell::RefCell;
use std::time::Instant;

struct EngineOutput(Arc<AudioEngine>);

impl NativeOutput for EngineOutput {
    fn play(&self, spec: TrackSpec) -> Arc<NativeTrack> {
        self.0.play_native(spec)
    }
    fn stop(&self) {
        self.0.stop_native();
    }
    fn stage(&self, spec: TrackSpec) -> Option<Arc<NativeTrack>> {
        self.0.stage_native(spec)
    }
    fn use_webview(&self) {
        self.0.use_webview();
    }
}

struct Host {
    router: Router<EngineOutput>,
    audio: Arc<AudioEngine>,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

pub(super) fn init(
    audio: Arc<AudioEngine>,
    cache: Arc<AudioCache>,
    quality: AudioQuality,
    volume: f32,
) {
    let router = Router::new(
        EngineOutput(Arc::clone(&audio)),
        cache,
        audio.backend == PlaybackBackend::Native,
        quality,
        volume,
    );
    HOST.set(Some(Host { router, audio }));
}

/// Yönlendiriciyi çalıştırır, sonra biriken iletilerini sayfaya yollar.
fn with_router<T>(run: impl FnOnce(&mut Router<EngineOutput>) -> T) -> Option<T> {
    let (result, outbox) = HOST.with_borrow_mut(|host| {
        let router = &mut host.as_mut()?.router;
        let result = run(router);
        Some((result, router.take_outbox()))
    })?;
    for message in outbox {
        post_msg_to_webview(&message);
    }
    Some(result)
}

pub(super) fn active() -> bool {
    HOST.with_borrow(|host| host.as_ref().is_some_and(|host| host.router.active()))
}

pub(super) fn command(raw: String) -> Option<String> {
    let quality = WEBVIEW_SHARED
        .get()
        .and_then(|shared| shared.0.lock().ok().map(|sh| sh.stream_quality.quality));
    with_router(|router| {
        if let Some(quality) = quality {
            router.set_quality(quality);
        }
        router.command(raw)
    })?
}

pub(super) fn resolved(json: &str) {
    with_router(|router| router.resolved(json));
}

pub(super) fn tick(tx: &Sender<EngineEvent>) {
    // COM çağrıları ileti döngüsünü çalıştırıp `resolved`'a geri girebilir; bu yüzden
    // yönlendirici ödünç alınmışken yapılmaz.
    if let Some(audio) = HOST.with_borrow(|host| host.as_ref().map(|h| Arc::clone(&h.audio))) {
        audio.service_native();
    }
    let Some(tick) = with_router(|router| router.tick(Instant::now())) else {
        return;
    };
    // Durumdan önce gönderilir ki arayüz yeni parçayı tanısın.
    if let Some((track_id, play_sequence)) = tick.advanced {
        let _ = tx.send(EngineEvent::TrackAdvanced {
            track_id,
            play_sequence,
        });
    }
    if tick.ended {
        let _ = tx.send(EngineEvent::TrackEnded);
    }
    if let Some(status) = tick.status {
        let state = playback_state(status);
        update_native_smtc(&state);
        let _ = tx.send(EngineEvent::State(state));
    }
}

fn playback_state(status: Status) -> PlaybackState {
    PlaybackState {
        track_id: status.track_id,
        title: status.info.title,
        artist: status.info.artist,
        artwork: status.info.artwork,
        is_playing: status.playing,
        current_time: status.position,
        duration: status.info.duration_sec,
        volume: f64::from(status.volume),
        pending_switch: false,
        native: true,
    }
}

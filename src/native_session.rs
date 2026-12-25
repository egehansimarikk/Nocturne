//! Windows oynatma yönlendiricisi: arayüz komutlarını yerel oynatıcıya ya da WebView2
//! sayfasına verir. WebView2'ye ve WASAPI'ye dokunmaz; bu yüzden testleri Linux'ta da
//! çalışır. Bağlantılarını `windows_playback.rs` kurar.
//!
//! Bir parça önce önbellekten, sonra sayfanın çözdüğü **şifresiz** akıştan çalınır.
//! İkisi de olmazsa aynı konumdan sayfanın kendi oynatıcısına dönülür; korumalı medya
//! yalnızca orada çalınır.

use crate::audio_cache::{AudioCache, TrackInfo};
use crate::audio_core::StreamInput;
use crate::gapless::{Action, Playback, Prebuffer};
use crate::native_player::{NativeTrack, TrackSpec};
use crate::webview_bridge::AudioQuality;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Sayfa bu sürede yanıt vermezse parça web oynatıcısına bırakılır.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(12);
/// Süresi bilinmeyen parçada seek için üst sınır.
const MAX_SEEK_SECS: f64 = 86_400.0;

/// Yönlendiricinin ses motorundan istedikleri.
pub(crate) trait NativeOutput {
    fn play(&self, spec: TrackSpec) -> Arc<NativeTrack>;
    fn stop(&self);
    fn stage(&self, spec: TrackSpec) -> Option<Arc<NativeTrack>>;
    fn use_webview(&self);
}

#[derive(Deserialize)]
struct Source {
    url: String,
    format: String,
    title: String,
    artist: String,
    artwork: String,
    duration: f64,
}

impl Source {
    /// Sayfadan gelen adrese ancak Deezer'ın kendi sunucusuysa gidilir.
    fn is_allowed(&self) -> bool {
        matches!(self.format.as_str(), "FLAC" | "MP3_320" | "MP3_128")
            && reqwest::Url::parse(&self.url).is_ok_and(|url| {
                url.scheme() == "https"
                    && url.host_str().is_some_and(|host| {
                        host.ends_with(".dzcdn.net") || host.ends_with(".deezer.com")
                    })
            })
    }
}

/// Sayfanın `resolve_native` / `prefetch_native` yanıtı.
#[derive(Deserialize)]
struct Reply {
    token: u64,
    #[serde(default)]
    prefetch: bool,
    /// Deezer oturumu bu istekte doğrulandı (açık akış olmasa da).
    #[serde(default)]
    verified: bool,
    source: Option<Source>,
}

struct Session {
    token: u64,
    track_id: u64,
    info: TrackInfo,
    playing: bool,
    /// Parça yüklenene kadarki başlangıç konumu; sonra duyulan konum.
    position: f64,
    deadline: Instant,
    track: Option<Arc<NativeTrack>>,
}

/// Arayüze bildirilecek anlık durum.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Status {
    pub track_id: u64,
    pub info: TrackInfo,
    pub position: f64,
    pub playing: bool,
    pub volume: f32,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Tick {
    /// Ses sıradaki parçaya geçti: (parça, arayüzün istek sırası).
    pub advanced: Option<(u64, u64)>,
    pub ended: bool,
    pub status: Option<Status>,
}

pub(crate) struct Router<O> {
    output: O,
    cache: Arc<AudioCache>,
    /// `false`: her şey WebView2'de çalınır.
    native: bool,
    quality: AudioQuality,
    volume: f32,
    session: Option<Session>,
    staged: Option<Arc<NativeTrack>>,
    prebuffer: Prebuffer<TrackInfo>,
    ui_sequence: u64,
    generation: u64,
    outbox: Vec<String>,
}

impl<O: NativeOutput> Router<O> {
    pub fn new(
        output: O,
        cache: Arc<AudioCache>,
        native: bool,
        quality: AudioQuality,
        volume: f32,
    ) -> Self {
        Self {
            output,
            cache,
            native,
            quality,
            volume,
            session: None,
            staged: None,
            prebuffer: Prebuffer::default(),
            ui_sequence: 0,
            generation: 0,
            outbox: Vec::new(),
        }
    }

    /// Parça yerel oynatıcıda (ya da onun için çözülüyor): sayfanın durum ve parça
    /// sonu iletileri geçersizdir.
    pub fn active(&self) -> bool {
        self.session.is_some()
    }

    /// Sayfaya gönderilecek, birikmiş iletiler.
    pub fn take_outbox(&mut self) -> Vec<String> {
        std::mem::take(&mut self.outbox)
    }

    /// Eski kalitede hazırlanan sıradaki parça atılır; çalan parça sürer.
    pub fn set_quality(&mut self, quality: AudioQuality) {
        if self.quality != quality {
            self.quality = quality;
            if self.prebuffer.reset() {
                self.cancel_next();
            }
        }
    }

    /// Arayüz komutunu işler. `Some`: ileti sayfaya da gitmelidir.
    pub fn command(&mut self, raw: String) -> Option<String> {
        let Ok(data) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return Some(raw);
        };
        match data["type"].as_str() {
            Some("next_track") => {
                if self.prebuffer.set_next(data["id"].as_u64()) {
                    self.cancel_next();
                }
                None
            }
            Some("ui_sequence") => {
                self.ui_sequence = data["sequence"].as_u64().unwrap_or_default();
                None
            }
            _ if !self.native => Some(raw),
            Some("play_track") => self.play_track(data["id"].as_u64()?),
            // Bu arada başka parça istendiyse eski dönüş geçersizdir.
            Some("web_play") => (data["token"].as_u64() == Some(self.generation)
                && self.session.is_none())
            .then_some(raw),
            Some("cmd") => {
                let forward = self.control(data["val"].as_str()?);
                forward.then_some(raw)
            }
            _ => Some(raw),
        }
    }

    fn play_track(&mut self, track_id: u64) -> Option<String> {
        self.prebuffer.clear();
        self.cancel_next();
        self.generation += 1;
        let token = self.generation;
        let mut session = Session {
            token,
            track_id,
            info: TrackInfo::default(),
            playing: true,
            position: 0.0,
            deadline: Instant::now() + RESOLVE_TIMEOUT,
            track: None,
        };
        let message = if let Some(copy) = self.cache.playable_copy(track_id, self.quality) {
            session.info = copy.info.clone();
            let format = copy.format().deezer_name().to_string();
            session.track = Some(self.output.play(spec(
                &session,
                StreamInput::Cached(copy),
                format,
                self.volume,
            )));
            // Sayfa çalıyorsa sussun; çözmesi gereken bir şey yok.
            json!({ "type": "native_hold" })
        } else {
            self.output.stop();
            json!({ "type": "resolve_native", "id": track_id, "token": token })
        };
        self.session = Some(session);
        Some(message.to_string())
    }

    /// `true`: komut sayfaya da gitmelidir.
    fn control(&mut self, command: &str) -> bool {
        if command == "stop" {
            self.generation += 1;
            self.stop();
            return true;
        }
        if let Some(volume) = command.strip_prefix("vol:") {
            if let Ok(volume) = volume.parse::<f32>() {
                self.volume = volume;
                for track in self.tracks() {
                    track.set_volume(volume);
                }
            }
            return true;
        }
        let Some(session) = self.session.as_mut() else {
            return true;
        };
        match command {
            "toggle" => session.playing = !session.playing,
            "restart" => {
                session.playing = true;
                session.seek(0.0);
            }
            "prev" => session.seek(0.0),
            _ => {
                let Some(seconds) = command.strip_prefix("seek:") else {
                    return true;
                };
                if let Ok(seconds) = seconds.parse::<f64>() {
                    session.seek(seconds);
                }
            }
        }
        let paused = !session.playing;
        for track in self.tracks() {
            track.set_paused(paused);
        }
        false
    }

    /// Çalan ve hazırlanan parça: geçiş her an olabileceğinden denetimler ikisine de
    /// uygulanır.
    fn tracks(&self) -> impl Iterator<Item = &Arc<NativeTrack>> {
        self.session
            .iter()
            .filter_map(|session| session.track.as_ref())
            .chain(&self.staged)
    }

    fn stop(&mut self) {
        self.prebuffer.reset();
        self.cancel_next();
        self.staged = None;
        if self.session.take().is_some_and(|s| s.track.is_some()) {
            self.output.stop();
        }
    }

    /// Hazırlığı iptal eder. Ses o parçaya çoktan geçtiyse `staged` kalır ve geçiş
    /// sıradaki `tick`'te bildirilir.
    fn cancel_next(&mut self) {
        if self
            .staged
            .as_ref()
            .is_some_and(|track| track.cancel_staged())
        {
            self.staged = None;
        }
    }

    /// Parçayı duyulan konumdan sayfanın oynatıcısına bırakır.
    fn fallback(&mut self) {
        self.prebuffer.reset();
        self.cancel_next();
        self.staged = None;
        let Some(session) = self.session.take() else {
            return;
        };
        self.output.use_webview();
        self.outbox.push(
            json!({
                "type": "web_play",
                "token": session.token,
                "id": session.track_id,
                "position": session.position,
                "paused": !session.playing,
            })
            .to_string(),
        );
    }

    /// Sayfanın akış yanıtı.
    pub fn resolved(&mut self, message: &str) {
        let Ok(reply) = serde_json::from_str::<Reply>(message) else {
            return;
        };
        if reply.verified {
            self.cache.mark_verified();
        } else {
            self.cache.check_connectivity();
        }
        let source = reply.source.filter(Source::is_allowed);
        if reply.prefetch {
            self.prefetched(reply.token, source);
            return;
        }
        let Some(session) = self
            .session
            .as_mut()
            .filter(|session| session.token == reply.token && session.track.is_none())
        else {
            return;
        };
        let Some(source) = source else {
            return self.fallback();
        };
        let (input, info, format) =
            network_input(&self.cache, self.quality, session.track_id, source);
        session.info = info;
        let spec = spec(session, input, format, self.volume);
        session.track = Some(self.output.play(spec));
    }

    fn prefetched(&mut self, token: u64, source: Option<Source>) {
        let Some(track_id) = self.prebuffer.resolved(token) else {
            return;
        };
        match source {
            Some(source) => {
                let (input, info, format) =
                    network_input(&self.cache, self.quality, track_id, source);
                self.stage(track_id, token, input, info, format);
            }
            // Parça sonunda olağan yoldan (gerekirse web oynatıcısıyla) çalınır.
            None => {
                self.prebuffer.failed(token);
            }
        }
    }

    fn stage(
        &mut self,
        track_id: u64,
        token: u64,
        input: StreamInput,
        info: TrackInfo,
        format: String,
    ) {
        let spec = TrackSpec {
            id: track_id,
            input,
            format,
            duration: info.duration_sec,
            start_secs: 0.0,
            paused: self.session.as_ref().is_some_and(|s| !s.playing),
            volume: self.volume,
        };
        self.staged = self.output.stage(spec);
        if self.staged.is_some() {
            self.prebuffer.staged(track_id, info);
        } else {
            self.prebuffer.failed(token);
        }
    }

    /// Köprü döngüsünden düzenli çağrılır.
    pub fn tick(&mut self, now: Instant) -> Tick {
        let mut tick = Tick::default();
        let Some(session) = self.session.as_mut() else {
            return tick;
        };
        let Some(track) = &session.track else {
            if now >= session.deadline {
                self.cache.check_connectivity();
                self.fallback();
            }
            return tick;
        };
        // Önce okunur: geçişte eski parça, yenisi çalmaya başladıktan sonra "bitti" olur.
        let ended = track.ended();
        if let Some(next) = self.staged.take_if(|next| next.is_playing()) {
            session.track_id = next.id;
            session.info = self.prebuffer.advance(next.id).unwrap_or_default();
            session.track = Some(next);
            tick.advanced = Some((session.track_id, self.ui_sequence));
        } else if ended {
            self.stop();
            tick.ended = true;
            return tick;
        }
        let Some(track) = &session.track else {
            return tick;
        };
        session.position = track.position_secs();
        if track.failed() {
            self.fallback();
            return tick;
        }
        let playback = Playback {
            track_id: session.track_id,
            position: session.position,
            duration: session.info.duration_sec,
            ready: true,
        };
        tick.status = Some(Status {
            track_id: session.track_id,
            info: session.info.clone(),
            position: session.position,
            playing: session.playing,
            volume: self.volume,
        });
        self.service_next(now, playback);
        tick
    }

    /// Kesintisiz geçiş: sıradaki parçayı zamanı gelince hazırlar ya da atar.
    fn service_next(&mut self, now: Instant, playback: Playback) {
        let staged = self
            .staged
            .as_ref()
            .filter(|next| !next.failed())
            .map(|next| next.id);
        match self.prebuffer.tick(now, playback, staged) {
            Action::None => {}
            Action::Discard => self.cancel_next(),
            Action::Resolve { track_id, token } => {
                self.cancel_next();
                if let Some(copy) = self.cache.playable_copy(track_id, self.quality) {
                    let (info, format) = (copy.info.clone(), copy.format().deezer_name());
                    self.stage(
                        track_id,
                        token,
                        StreamInput::Cached(copy),
                        info,
                        format.to_string(),
                    );
                } else {
                    self.outbox.push(
                        json!({ "type": "prefetch_native", "id": track_id, "token": token })
                            .to_string(),
                    );
                }
            }
        }
    }
}

impl Session {
    fn seek(&mut self, seconds: f64) {
        let end = if self.info.duration_sec > 0.0 {
            self.info.duration_sec
        } else {
            MAX_SEEK_SECS
        };
        // NaN `clamp`'ten geçer.
        self.position = if seconds.is_finite() {
            seconds.clamp(0.0, end)
        } else {
            0.0
        };
        if let Some(track) = &self.track {
            track.seek(self.position);
        }
    }
}

fn spec(session: &Session, input: StreamInput, format: String, volume: f32) -> TrackSpec {
    TrackSpec {
        id: session.track_id,
        input,
        format,
        duration: session.info.duration_sec,
        start_secs: session.position,
        paused: !session.playing,
        volume,
    }
}

fn network_input(
    cache: &Arc<AudioCache>,
    quality: AudioQuality,
    track_id: u64,
    source: Source,
) -> (StreamInput, TrackInfo, String) {
    let info = TrackInfo {
        title: source.title,
        artist: source.artist,
        artwork: source.artwork,
        duration_sec: source.duration,
    };
    let input = StreamInput::resolved(
        cache,
        quality,
        track_id,
        &source.format,
        source.url,
        info.clone(),
    );
    (input, info, source.format)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::audio_cache::{AudioFormat, MIB, tests::TempCache};
    use crate::audio_core::DspState;
    use crate::audio_engine::tests::{FLAC_BLOCK, flac_with};
    use crate::native_player::{Deck, Player, Progress, Stage};
    use crate::output_format::OutputFormat;
    use crate::progressive_stream::test_server::{ServerOptions, TestServer, serve};
    use crate::spatial_audio::{SpatialAudioController, SpatialMode};
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::AtomicU32;
    use std::thread;

    const RATE: u32 = 44_100;
    const CDN: &str = "https://cdnt-stream.dzcdn.net/parca";

    /// Aygıt yerine elle yürütülen ses motoru.
    struct FakeOutput {
        player: RefCell<Player>,
        stage: RefCell<Stage>,
        dsp: RefCell<DspState>,
        rate: Arc<AtomicU32>,
        /// CDN adresi yerine gidilecek yerel sunucu.
        server: Option<TestServer>,
        route: Cell<&'static str>,
    }

    impl FakeOutput {
        fn new(server: Option<TestServer>) -> Self {
            let (player, stage) = Player::new();
            Self {
                player: RefCell::new(player),
                stage: RefCell::new(stage),
                dsp: RefCell::new(DspState::new(
                    RATE,
                    SpatialAudioController::new(false, SpatialMode::Off),
                )),
                rate: Arc::new(AtomicU32::new(RATE)),
                server,
                route: Cell::new("idle"),
            }
        }

        fn deck(&self, mut spec: TrackSpec) -> Deck {
            if let (StreamInput::Network { url, .. }, Some(server)) =
                (&mut spec.input, &self.server)
            {
                assert_eq!(url, CDN);
                url.clone_from(&server.url);
            }
            Deck::load(spec, Arc::clone(&self.rate))
        }

        /// 10 ms'lik bir aygıt tamponu çalar.
        fn render(&self) -> Progress {
            let format = OutputFormat {
                valid_bits: 16,
                container_bits: 16,
                float: false,
            };
            self.player.borrow_mut().render(
                &mut [0; 441 * 4],
                format,
                2,
                RATE,
                &mut self.dsp.borrow_mut(),
            )
        }
    }

    impl NativeOutput for FakeOutput {
        fn play(&self, spec: TrackSpec) -> Arc<NativeTrack> {
            let deck = self.deck(spec);
            let track = Arc::clone(deck.track());
            self.player.borrow_mut().load(deck);
            self.route.set("native");
            track
        }
        fn stop(&self) {
            self.player.borrow_mut().clear();
            self.route.set("idle");
        }
        fn stage(&self, spec: TrackSpec) -> Option<Arc<NativeTrack>> {
            let deck = self.deck(spec);
            let track = Arc::clone(deck.track());
            self.stage.borrow_mut().push(deck).then_some(track)
        }
        fn use_webview(&self) {
            self.player.borrow_mut().clear();
            self.route.set("webview");
        }
    }

    struct Rig {
        router: Router<FakeOutput>,
        temp: TempCache,
    }

    impl Rig {
        fn new(native: bool, server: Option<TestServer>) -> Self {
            let temp = TempCache::new(100 * MIB);
            temp.never_probe();
            let router = Router::new(
                FakeOutput::new(server),
                Arc::clone(&temp.cache),
                native,
                AudioQuality::HiFi,
                1.0,
            );
            Self { router, temp }
        }

        fn store(&self, track_id: u64, blocks: u8) {
            let data = flac_with(blocks, blocks, |i| (i % 9_973) as i16 + 1);
            let mut writer = self
                .temp
                .cache
                .pending(
                    track_id,
                    AudioFormat::Flac,
                    AudioQuality::HiFi,
                    info(track_id, blocks),
                )
                .unwrap()
                .begin(data.len() as u64)
                .unwrap();
            writer.append(&data).unwrap();
            writer.commit().unwrap();
        }

        fn send(&mut self, message: serde_json::Value) -> Option<serde_json::Value> {
            self.router
                .command(message.to_string())
                .map(|reply| serde_json::from_str(&reply).unwrap())
        }

        fn cmd(&mut self, value: &str) -> bool {
            self.send(json!({ "type": "cmd", "val": value })).is_some()
        }

        fn play(&mut self, track_id: u64) -> serde_json::Value {
            self.send(json!({ "type": "play_track", "id": track_id }))
                .unwrap()
        }

        fn reply(&mut self, token: &serde_json::Value, prefetch: bool, url: Option<&str>) {
            let source = url.map(|url| {
                json!({ "url": url, "format": "FLAC", "title": "ağdan", "artist": "a",
                        "artwork": "", "duration": 3.7 })
            });
            self.router.resolved(
                &json!({ "token": token, "prefetch": prefetch, "verified": true,
                         "source": source })
                .to_string(),
            );
        }

        fn outbox(&mut self) -> Vec<serde_json::Value> {
            self.router
                .take_outbox()
                .iter()
                .map(|message| serde_json::from_str(message).unwrap())
                .collect()
        }

        /// Ses ilerlerken `done` olana kadar köprüyü çalıştırır.
        fn run_until(
            &mut self,
            what: &str,
            done: impl Fn(&Tick, &Router<FakeOutput>) -> bool,
        ) -> Tick {
            let started = Instant::now();
            loop {
                self.router.output.render();
                let tick = self.router.tick(Instant::now());
                if done(&tick, &self.router) {
                    return tick;
                }
                assert!(started.elapsed() < Duration::from_secs(10), "{what}");
                thread::sleep(Duration::from_micros(200));
            }
        }
    }

    fn info(track_id: u64, blocks: u8) -> TrackInfo {
        TrackInfo {
            title: format!("parça {track_id}"),
            duration_sec: blocks as f64 * FLAC_BLOCK as f64 / f64::from(RATE),
            ..TrackInfo::default()
        }
    }

    fn position(tick: &Tick) -> f64 {
        tick.status.as_ref().map_or(0.0, |status| status.position)
    }

    #[test]
    fn the_webview_backend_forwards_everything_to_the_page() {
        let mut rig = Rig::new(false, None);
        rig.store(1, 4);
        assert_eq!(rig.play(1)["type"], "play_track");
        for command in ["toggle", "seek:3", "vol:0.5", "stop", "prev"] {
            assert!(rig.cmd(command), "{command}");
        }
        assert!(!rig.router.active());
        assert_eq!(rig.send(json!({ "type": "next_track", "id": 2 })), None);
        assert_eq!(rig.router.tick(Instant::now()), Tick::default());
        assert_eq!(rig.router.output.route.get(), "idle");
    }

    #[test]
    fn protected_media_falls_back_to_the_page_with_the_latest_state() {
        let mut rig = Rig::new(true, None);
        let request = rig.play(7);
        assert_eq!(request["type"], "resolve_native");
        // Çözüm beklenirken verilen komutlar kaybolmaz.
        assert!(!rig.cmd("seek:42.5"));
        assert!(!rig.cmd("toggle"));
        rig.reply(&request["token"], false, None);
        assert_eq!(rig.router.output.route.get(), "webview");
        assert!(!rig.router.active());

        let messages = rig.outbox();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["type"], "web_play");
        assert_eq!(messages[0]["id"], 7);
        assert_eq!(messages[0]["position"], 42.5);
        assert_eq!(messages[0]["paused"], true);
        assert!(rig.send(messages[0].clone()).is_some());
        // Yeni istekten ya da durdurmadan sonra eski dönüş sayfaya ulaşmaz.
        rig.play(8);
        assert_eq!(rig.send(messages[0].clone()), None);
        assert!(rig.cmd("stop"));
        assert_eq!(rig.send(messages[0].clone()), None);
    }

    #[test]
    fn only_deezer_hosts_over_https_are_played_natively() {
        for url in [
            "http://cdnt-stream.dzcdn.net/parca",
            "https://dzcdn.net.example.com/parca",
            "https://example.com/.dzcdn.net",
            "file:///etc/passwd",
        ] {
            let mut rig = Rig::new(true, None);
            let request = rig.play(7);
            rig.reply(&request["token"], false, Some(url));
            assert_eq!(rig.router.output.route.get(), "webview", "{url}");
        }
    }

    #[test]
    fn late_replies_are_ignored_and_a_silent_page_times_out() {
        let mut rig = Rig::new(true, None);
        let old = rig.play(7)["token"].clone();
        rig.play(8);
        rig.reply(&old, false, None);
        assert!(rig.router.active(), "eski yanıt yeni isteği düşürmez");

        rig.router.tick(Instant::now());
        assert!(rig.router.active());
        rig.router.tick(Instant::now() + RESOLVE_TIMEOUT);
        assert_eq!(rig.outbox()[0]["id"], 8);
        assert!(!rig.router.active());
    }

    #[test]
    fn a_clear_stream_plays_and_a_broken_one_continues_on_the_page() {
        let server = serve(
            flac_with(40, 15, |i| (i % 9_973) as i16 + 1),
            ServerOptions::default(),
        );
        let mut rig = Rig::new(true, Some(server));
        let request = rig.play(7);
        rig.reply(&request["token"], false, Some(CDN));
        let tick = rig.run_until("başlangıç", |tick, _| position(tick) > 0.3);
        assert_eq!(tick.status.unwrap().info.title, "ağdan");

        let heard = Cell::new(0.0);
        rig.run_until("kopma", |tick, router| {
            heard.set(position(tick).max(heard.get()));
            !tick.ended && !router.active()
        });
        let message = rig.outbox().remove(0);
        assert_eq!(message["type"], "web_play");
        assert!((message["position"].as_f64().unwrap() - heard.get()).abs() < 0.05);
        assert_eq!(message["paused"], false);
    }

    #[test]
    fn cached_tracks_play_without_the_page_and_hand_off_gaplessly() {
        let mut rig = Rig::new(true, None);
        rig.store(1, 30);
        rig.store(2, 20);
        rig.send(json!({ "type": "ui_sequence", "sequence": 5 }));
        assert_eq!(rig.play(1)["type"], "native_hold");
        rig.send(json!({ "type": "next_track", "id": 2 }));
        assert!(rig.cmd("vol:0.4"));

        let tick = rig.run_until("geçiş", |tick, _| tick.advanced.is_some());
        assert_eq!(tick.advanced, Some((2, 5)));
        assert!(!tick.ended);
        let status = tick.status.unwrap();
        assert_eq!((status.track_id, status.volume), (2, 0.4));
        assert_eq!(status.info.title, "parça 2");
        assert!(rig.outbox().is_empty(), "ağa gidilmez");

        // Sırada parça yok: olağan parça sonu bildirilir.
        let tick = rig.run_until("son", |_, router| {
            if router.output.render() == Progress::Drained
                && let Some(track) = router.output.player.borrow().track()
            {
                track.mark_ended();
            }
            !router.active()
        });
        assert!(tick.ended && tick.advanced.is_none());
    }

    #[test]
    fn the_next_track_is_resolved_near_the_end_and_dropped_when_plans_change() {
        let mut rig = Rig::new(true, None);
        rig.store(1, 30);
        rig.play(1);
        rig.send(json!({ "type": "next_track", "id": 2 }));
        rig.run_until("başlangıç", |tick, _| position(tick) > 0.1);
        assert!(rig.outbox().is_empty(), "erken hazırlanmaz");
        rig.cmd("seek:2.6");
        rig.router.tick(Instant::now());
        let request = rig.outbox().remove(0);
        assert_eq!(
            (&request["type"], &request["id"]),
            (&json!("prefetch_native"), &json!(2))
        );
        assert!(rig.send(request.clone()).is_some(), "istek sayfaya ulaşır");

        // Sıradaki değişti: eski yanıt hazırlanmaz. Çalan parça etkilenmez.
        rig.send(json!({ "type": "next_track", "id": 3 }));
        rig.reply(&request["token"], true, Some(CDN));
        assert!(rig.router.staged.is_none());
        rig.store(3, 10);
        rig.router.tick(Instant::now());
        let staged = Arc::clone(rig.router.staged.as_ref().expect("önbellekten hazırlanır"));
        rig.router.set_quality(AudioQuality::Standard);
        assert!(rig.router.staged.is_none());
        assert!(!staged.is_playing() && rig.router.active());
    }
}

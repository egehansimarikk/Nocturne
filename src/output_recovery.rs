//! Ses çıkışı tak-çıkar kurtarmasının karar mantığı. Aygıtlara dokunmaz ve saati
//! dışarıdan alır; akışları `audio_engine_linux.rs` açıp kapatır.
//!
//! * Ölen ya da hiç açılamayan akış, üstel ve üst sınırlı bekleme ile yeniden
//!   kurulur: tercih edilen aygıt, olmazsa sistem varsayılanı.
//! * Tercih edilen aygıt geri gelince önce yedek akış kapatılmadan geçiş denenir.
//! * PipeWire, varsayılan akış o karta yönlenmişse kartı meşgul tutar ve akış
//!   kapandıktan birkaç saniye sonra bırakır. Bu yüzden geçiş iki kez başarısız
//!   olursa yedek akış bir kereliğine kapatılıp aygıtın boşalması beklenir.

use std::time::{Duration, Instant};

/// Kart listesinin yoklanma aralığı.
pub const POLL_INTERVAL: Duration = Duration::from_millis(1500);
const RETRY_BASE_DELAY: Duration = Duration::from_millis(500);
const RETRY_MAX_DELAY: Duration = Duration::from_secs(8);
/// Bu kadar ardışık hatadan sonra hızlı denemeler biter.
pub const MAX_FAST_ATTEMPTS: u32 = 6;
/// Hızlı denemeler bittikten sonraki aralık; aygıt listesi değişirse beklenmez.
const SLOW_RETRY_DELAY: Duration = Duration::from_secs(30);
/// Akış bu kadar yaşamadan ölürse açılması başarı sayılmaz; aç-öl döngüsü de
/// beklemeyi büyütür.
const STABLE_AFTER: Duration = Duration::from_secs(5);
const SWITCH_BASE_DELAY: Duration = Duration::from_secs(2);
const SWITCH_ATTEMPTS_BEFORE_RELEASE: u32 = 2;
/// PipeWire boşta kalan aygıtı yaklaşık 5 saniye sonra bırakır.
const RECLAIM_TIMEOUT: Duration = Duration::from_secs(8);
const RECLAIM_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Present,
    Absent,
    /// Kart listesinden anlaşılamıyor (ör. Bluetooth PCM'i).
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceTarget<'a> {
    Preferred(&'a str),
    Default,
}

/// Açılması gereken aygıt. `preferred == None`, "Sistem Varsayılanı" seçimidir.
pub fn resolve_device(preferred: Option<&str>, presence: Presence) -> DeviceTarget<'_> {
    match preferred {
        Some(name) if presence != Presence::Absent => DeviceTarget::Preferred(name),
        _ => DeviceTarget::Default,
    }
}

/// PCM adındaki `CARD=` değeri (ör. "front:CARD=PCH,DEV=0" → "PCH").
pub fn pcm_card_id(name: &str) -> Option<&str> {
    let start = name.find("CARD=")? + "CARD=".len();
    let rest = &name[start..];
    Some(rest.split(',').next().unwrap_or(rest))
}

/// `cards`, takılı kartların kimlikleri; okunamadıysa `None`.
pub fn card_presence(device: &str, cards: Option<&[String]>) -> Presence {
    match (pcm_card_id(device), cards) {
        (Some(card), Some(cards)) => {
            if cards.iter().any(|present| present == card) {
                Presence::Present
            } else {
                Presence::Absent
            }
        }
        _ => Presence::Unknown,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamState {
    Closed,
    Open { on_preferred: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Wait,
    /// Akış yok: tercih edilen aygıtı, olmazsa varsayılanı aç.
    Reopen,
    /// Yedek çalarken tercih edilen aygıta geç; olmazsa yedek kalır.
    SwitchToPreferred,
    /// Tercih edilen aygıt boşalsın diye yedek akışı kapat.
    ReleaseFallback,
    /// Yedek kapalıyken yalnızca tercih edilen aygıtı dene.
    ReclaimPreferred,
}

/// Ardışık hata sayacı ve sonraki denemenin en erken zamanı.
#[derive(Debug, Default)]
struct Backoff {
    failures: u32,
    not_before: Option<Instant>,
}

impl Backoff {
    fn ready(&self, now: Instant) -> bool {
        self.not_before.is_none_or(|at| now >= at)
    }

    fn fail(&mut self, now: Instant, base: Duration, max: Duration) {
        self.failures = self.failures.saturating_add(1);
        let delay = if self.failures >= MAX_FAST_ATTEMPTS {
            SLOW_RETRY_DELAY
        } else {
            base.saturating_mul(1 << (self.failures - 1)).min(max)
        };
        self.not_before = Some(now + delay);
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Clone, Copy)]
struct Reclaim {
    deadline: Instant,
    next_attempt: Instant,
}

#[derive(Debug, Default)]
pub struct Supervisor {
    reopen: Backoff,
    switch: Backoff,
    /// Akışın açık görüldüğü ilk an.
    open_since: Option<Instant>,
    reclaim: Option<Reclaim>,
    /// Yedek akış tercih edilen aygıtın bu takılışında zaten bir kez bırakıldı.
    released: bool,
    next_poll: Option<Instant>,
    cards: Option<Vec<String>>,
}

impl Supervisor {
    pub fn poll_due(&self, now: Instant) -> bool {
        self.next_poll.is_none_or(|at| now >= at)
    }

    pub fn cards(&self) -> Option<&[String]> {
        self.cards.as_deref()
    }

    /// Yeni kart listesini kaydeder. Bilinen bir liste değiştiyse `true` döner ve
    /// bekleyen yeniden kurulum hemen denenir.
    pub fn update_cards(&mut self, now: Instant, cards: Option<Vec<String>>) -> bool {
        self.next_poll = Some(now + POLL_INTERVAL);
        let changed = self.cards.is_some() && cards.is_some() && self.cards != cards;
        if cards.is_some() {
            self.cards = cards;
        }
        if changed {
            self.reopen.not_before = None;
        }
        changed
    }

    /// Kullanıcı aygıt seçti: eski denemelerin geçmişi geçersiz.
    pub fn preference_changed(&mut self) {
        self.switch.reset();
        self.reopen.reset();
        self.reclaim = None;
        self.released = false;
    }

    /// Açık akış öldü.
    pub fn stream_lost(&mut self, now: Instant) {
        let was_stable = self
            .open_since
            .is_some_and(|since| now.duration_since(since) >= STABLE_AFTER);
        self.open_since = None;
        self.reclaim = None;
        if was_stable {
            self.reopen.reset();
            // Ses sunucusu ve udev yerleşsin diye ilk deneme kısa süre bekler.
            self.reopen.not_before = Some(now + RETRY_BASE_DELAY);
        } else {
            self.reopen.fail(now, RETRY_BASE_DELAY, RETRY_MAX_DELAY);
        }
    }

    /// `preferred`, kullanıcının seçtiği aygıtın durumu; varsayılan seçiliyse `None`.
    pub fn next_action(
        &mut self,
        now: Instant,
        stream: StreamState,
        preferred: Option<Presence>,
    ) -> Action {
        if matches!(preferred, None | Some(Presence::Absent)) {
            self.switch.reset();
            self.released = false;
        }

        if let Some(mut reclaim) = self.reclaim {
            if stream == StreamState::Closed
                && preferred == Some(Presence::Present)
                && now < reclaim.deadline
            {
                if now < reclaim.next_attempt {
                    return Action::Wait;
                }
                reclaim.next_attempt = now + RECLAIM_INTERVAL;
                self.reclaim = Some(reclaim);
                return Action::ReclaimPreferred;
            }
            // Süre doldu, aygıt çıkarıldı ya da akış başka yoldan açıldı.
            self.reclaim = None;
        }

        let StreamState::Open { on_preferred } = stream else {
            self.open_since = None;
            return if self.reopen.ready(now) {
                Action::Reopen
            } else {
                Action::Wait
            };
        };

        let since = *self.open_since.get_or_insert(now);
        if now.duration_since(since) >= STABLE_AFTER {
            self.reopen.reset();
        }
        if on_preferred {
            self.switch.reset();
            self.released = false;
            return Action::Wait;
        }
        let Some(presence @ (Presence::Present | Presence::Unknown)) = preferred else {
            return Action::Wait;
        };
        if !self.switch.ready(now) {
            return Action::Wait;
        }
        if presence == Presence::Present
            && !self.released
            && self.switch.failures >= SWITCH_ATTEMPTS_BEFORE_RELEASE
        {
            self.released = true;
            self.open_since = None;
            self.reopen.reset();
            self.reclaim = Some(Reclaim {
                deadline: now + RECLAIM_TIMEOUT,
                next_attempt: now,
            });
            return Action::ReleaseFallback;
        }
        Action::SwitchToPreferred
    }

    /// `Reopen` sonucu. Hızlı denemeler bu hatayla tükendiyse `true` (bir kez).
    pub fn reopen_finished(&mut self, now: Instant, opened: bool) -> bool {
        if opened {
            return false;
        }
        self.reopen.fail(now, RETRY_BASE_DELAY, RETRY_MAX_DELAY);
        self.reopen.failures == MAX_FAST_ATTEMPTS
    }

    pub fn switch_finished(&mut self, now: Instant, switched: bool) {
        if switched {
            self.switch.reset();
        } else {
            self.switch.fail(now, SWITCH_BASE_DELAY, SLOW_RETRY_DELAY);
        }
    }

    pub fn reclaim_finished(&mut self, opened: bool) {
        if opened {
            self.reclaim = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAC: &str = "front:CARD=Pro,DEV=0";
    const ON_DAC: StreamState = StreamState::Open { on_preferred: true };
    const ON_FALLBACK: StreamState = StreamState::Open {
        on_preferred: false,
    };
    const PRESENT: Option<Presence> = Some(Presence::Present);
    const ABSENT: Option<Presence> = Some(Presence::Absent);

    fn cards(ids: &[&str]) -> Option<Vec<String>> {
        Some(ids.iter().map(|id| id.to_string()).collect())
    }

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    fn resolve(preferred: Option<&'static str>, ids: &[&str]) -> DeviceTarget<'static> {
        let list = cards(ids);
        let presence = preferred.map_or(Presence::Unknown, |name| {
            card_presence(name, list.as_deref())
        });
        resolve_device(preferred, presence)
    }

    #[test]
    fn resolution_follows_the_preferred_device_as_it_comes_and_goes() {
        // Takılı → tercih edilen; çıkarıldı → varsayılan; geri takıldı → tercih edilen.
        assert_eq!(
            resolve(Some(DAC), &["PCH", "Pro"]),
            DeviceTarget::Preferred(DAC)
        );
        assert_eq!(resolve(Some(DAC), &["PCH"]), DeviceTarget::Default);
        assert_eq!(
            resolve(Some(DAC), &["PCH", "Pro"]),
            DeviceTarget::Preferred(DAC)
        );
        // Benzer adlı başka kart aynı aygıt değildir.
        assert_eq!(resolve(Some(DAC), &["Pro_1"]), DeviceTarget::Default);
    }

    #[test]
    fn explicit_default_selection_always_follows_the_default() {
        for ids in [&["PCH"][..], &["PCH", "Pro"], &[]] {
            assert_eq!(resolve(None, ids), DeviceTarget::Default);
        }
        let mut sup = Supervisor::default();
        let start = Instant::now();
        for second in 0..120 {
            let now = start + Duration::from_secs(second);
            assert_eq!(sup.next_action(now, ON_FALLBACK, None), Action::Wait);
        }
        sup.stream_lost(start + Duration::from_secs(200));
        assert_eq!(
            sup.next_action(start + Duration::from_secs(201), StreamState::Closed, None),
            Action::Reopen
        );
    }

    #[test]
    fn presence_is_unknown_without_a_card_name_or_list() {
        let list = cards(&["PCH"]);
        assert_eq!(
            card_presence("bluealsa:DEV=AA:BB", list.as_deref()),
            Presence::Unknown
        );
        assert_eq!(card_presence(DAC, None), Presence::Unknown);
        assert_eq!(
            resolve_device(Some(DAC), Presence::Unknown),
            DeviceTarget::Preferred(DAC)
        );
    }

    #[test]
    fn unplugged_dac_falls_back_and_replug_switches_back() {
        let mut sup = Supervisor::default();
        let start = Instant::now();
        assert_eq!(sup.next_action(start, ON_DAC, PRESENT), Action::Wait);

        let lost = start + Duration::from_secs(60);
        sup.stream_lost(lost);
        assert_eq!(
            sup.next_action(lost, StreamState::Closed, ABSENT),
            Action::Wait
        );
        assert_eq!(
            sup.next_action(lost + ms(500), StreamState::Closed, ABSENT),
            Action::Reopen
        );
        assert!(!sup.reopen_finished(lost + ms(500), true));

        for second in 1..30 {
            let now = lost + Duration::from_secs(second);
            assert_eq!(sup.next_action(now, ON_FALLBACK, ABSENT), Action::Wait);
        }
        let replugged = lost + Duration::from_secs(30);
        assert_eq!(
            sup.next_action(replugged, ON_FALLBACK, PRESENT),
            Action::SwitchToPreferred
        );
        sup.switch_finished(replugged, true);
        assert_eq!(
            sup.next_action(replugged + ms(25), ON_DAC, PRESENT),
            Action::Wait
        );
    }

    #[test]
    fn repeated_reopen_failures_back_off_and_stay_bounded() {
        let mut sup = Supervisor::default();
        let mut now = Instant::now();
        let mut delays = Vec::new();
        let mut exhausted_reports = 0;

        for _ in 0..10 {
            assert_eq!(
                sup.next_action(now, StreamState::Closed, None),
                Action::Reopen
            );
            exhausted_reports += u32::from(sup.reopen_finished(now, false));
            let failed_at = now;
            while sup.next_action(now, StreamState::Closed, None) == Action::Wait {
                now += ms(100);
            }
            delays.push(now.duration_since(failed_at).as_millis());
        }

        assert_eq!(
            delays,
            [
                500, 1000, 2000, 4000, 8000, 30000, 30000, 30000, 30000, 30000
            ]
        );
        assert_eq!(exhausted_reports, 1);
    }

    #[test]
    fn device_list_change_retries_immediately_after_exhaustion() {
        let mut sup = Supervisor::default();
        let now = Instant::now();
        assert!(!sup.update_cards(now, cards(&["PCH"])));
        for _ in 0..MAX_FAST_ATTEMPTS {
            sup.reopen_finished(now, false);
        }
        assert_eq!(
            sup.next_action(now, StreamState::Closed, None),
            Action::Wait
        );

        assert!(!sup.poll_due(now + ms(1499)));
        assert!(sup.poll_due(now + POLL_INTERVAL));
        assert!(!sup.update_cards(now, cards(&["PCH"])));
        // Okunamayan liste değişiklik sayılmaz ve eskisi korunur.
        assert!(!sup.update_cards(now, None));
        assert_eq!(sup.cards().map(<[String]>::len), Some(1));

        assert!(sup.update_cards(now, cards(&["PCH", "Pro"])));
        assert_eq!(
            sup.next_action(now, StreamState::Closed, None),
            Action::Reopen
        );
    }

    #[test]
    fn stream_that_dies_right_after_opening_does_not_loop_tightly() {
        let mut sup = Supervisor::default();
        let mut now = Instant::now();
        let mut waits = Vec::new();
        for _ in 0..7 {
            // Açılıyor, bir saniye sonra ölüyor.
            sup.next_action(now, ON_FALLBACK, None);
            now += Duration::from_secs(1);
            sup.stream_lost(now);
            let lost = now;
            while sup.next_action(now, StreamState::Closed, None) == Action::Wait {
                now += ms(100);
            }
            waits.push(now.duration_since(lost).as_millis());
            sup.reopen_finished(now, true);
        }
        assert_eq!(waits, [500, 1000, 2000, 4000, 8000, 30000, 30000]);

        // Yeterince uzun yaşayan akış sayacı sıfırlar.
        sup.next_action(now, ON_FALLBACK, None);
        sup.next_action(now + STABLE_AFTER, ON_FALLBACK, None);
        let lost = now + STABLE_AFTER * 2;
        sup.stream_lost(lost);
        assert_eq!(
            sup.next_action(lost + ms(500), StreamState::Closed, None),
            Action::Reopen
        );
    }

    /// Yedek açıkken geçiş hep başarısız olur; `ReleaseFallback` gelene kadar yürür.
    fn run_until_release(sup: &mut Supervisor, mut now: Instant) -> (Instant, u32) {
        let mut failed_switches = 0;
        loop {
            match sup.next_action(now, ON_FALLBACK, PRESENT) {
                Action::SwitchToPreferred => {
                    failed_switches += 1;
                    sup.switch_finished(now, false);
                }
                Action::ReleaseFallback => return (now, failed_switches),
                Action::Wait => {}
                other => panic!("beklenmeyen eylem: {other:?}"),
            }
            now += ms(100);
            assert!(failed_switches < 5);
        }
    }

    #[test]
    fn busy_preferred_device_releases_the_fallback_only_once() {
        let mut sup = Supervisor::default();
        let (released_at, failed_switches) = run_until_release(&mut sup, Instant::now());
        assert_eq!(failed_switches, SWITCH_ATTEMPTS_BEFORE_RELEASE);

        // Aygıt hiç boşalmıyor: süre dolana kadar dene, sonra yedeği geri aç.
        let mut now = released_at;
        let mut attempts = 0;
        loop {
            match sup.next_action(now, StreamState::Closed, PRESENT) {
                Action::ReclaimPreferred => {
                    attempts += 1;
                    sup.reclaim_finished(false);
                }
                Action::Reopen => break,
                Action::Wait => {}
                other => panic!("beklenmeyen eylem: {other:?}"),
            }
            now += ms(100);
        }
        assert_eq!(now.duration_since(released_at), RECLAIM_TIMEOUT);
        assert_eq!(attempts, 16);

        // Yedek geri geldikten sonra yalnızca seyrekleşen sessiz denemeler yapılır.
        let mut switches = 0;
        for tenth in 0..3000u64 {
            match sup.next_action(now + ms(tenth * 100), ON_FALLBACK, PRESENT) {
                Action::SwitchToPreferred => {
                    switches += 1;
                    sup.switch_finished(now + ms(tenth * 100), false);
                }
                Action::Wait => {}
                other => panic!("beklenmeyen eylem: {other:?}"),
            }
        }
        assert!((5..=14).contains(&switches), "{switches}");
    }

    #[test]
    fn reclaim_ends_on_success_unplug_or_new_selection() {
        let mut sup = Supervisor::default();
        let (now, _) = run_until_release(&mut sup, Instant::now());
        assert_eq!(
            sup.next_action(now, StreamState::Closed, PRESENT),
            Action::ReclaimPreferred
        );
        sup.reclaim_finished(true);
        assert_eq!(sup.next_action(now, ON_DAC, PRESENT), Action::Wait);

        let mut sup = Supervisor::default();
        let (now, _) = run_until_release(&mut sup, Instant::now());
        assert_eq!(
            sup.next_action(now, StreamState::Closed, ABSENT),
            Action::Reopen
        );

        // Aygıt çıkıp yeniden takılınca bırakma hakkı yenilenir.
        run_until_release(&mut sup, now + ms(100));

        sup.preference_changed();
        assert_eq!(
            sup.next_action(now, StreamState::Closed, None),
            Action::Reopen
        );
    }

    #[test]
    fn unknown_presence_never_releases_the_fallback() {
        let mut sup = Supervisor::default();
        let start = Instant::now();
        for second in 0..600 {
            let now = start + Duration::from_secs(second);
            match sup.next_action(now, ON_FALLBACK, Some(Presence::Unknown)) {
                Action::SwitchToPreferred => sup.switch_finished(now, false),
                Action::Wait => {}
                other => panic!("beklenmeyen eylem: {other:?}"),
            }
        }
    }
}

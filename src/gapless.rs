//! Kesintisiz geçişin karar mantığı: sıradaki parçanın ne zaman hazırlanacağı,
//! ne zaman vazgeçileceği ve üst verinin ne zaman ilerleyeceği. Ağa ya da sese
//! dokunmaz; saati dışarıdan alır.
//!
//! Sırayı arayüz bilir ([`next_queue_index`]) ve adayı köprüye bildirir. Aday
//! her değiştiğinde (atlama, sıra düzeni, karışık, tekrar) hazırlık geçersizdir.
//! Hazır parçaya geçişi ses geri çağırması yapar; üst veri ancak o geçiş
//! bildirildiğinde [`Prebuffer::advance`] ile ilerler.

use crate::RepeatMode;
use std::time::{Duration, Instant};

/// Parçanın bitimine bu kadar kala sıradaki hazırlanır.
const LEAD_SECS: f64 = 12.0;
/// Bundan kısa parçalarda hazırlık parçanın %85'inde başlar.
const SHORT_TRACK_SECS: f64 = 45.0;
const SHORT_TRACK_LEAD_FRACTION: f64 = 0.15;
/// Eşiğin hemen çevresindeki küçük geri sarmalar hazırlığı iptal etmez.
const REWIND_MARGIN_SECS: f64 = 1.0;
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(20);
/// Hazır parça çıkış hızı değişince düşer; bir kez daha denenir.
const MAX_ATTEMPTS: u32 = 2;

/// Parça kendiliğinden bitince çalınacak kuyruk konumu. Arayüzün parça sonu
/// davranışıyla (`handle_track_ended` / `play_next`) aynı olmalıdır.
pub fn next_queue_index(len: usize, current: Option<usize>, repeat: RepeatMode) -> Option<usize> {
    let current = current.filter(|index| *index < len)?;
    match repeat {
        RepeatMode::One => Some(current),
        _ if current + 1 < len => Some(current + 1),
        RepeatMode::All => Some(0),
        RepeatMode::Off => None,
    }
}

fn lead_secs(duration: f64) -> f64 {
    if duration < SHORT_TRACK_SECS {
        duration * SHORT_TRACK_LEAD_FRACTION
    } else {
        LEAD_SECS
    }
}

/// Çalan parçanın o anki durumu.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Playback {
    pub track_id: u64,
    pub position: f64,
    pub duration: f64,
    /// Parça yüklenmiş ve hatasız (duraklatılmış olabilir).
    pub ready: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    /// Parçanın akış adresi istenmeli; yanıt `token` ile gelir.
    Resolve {
        track_id: u64,
        token: u64,
    },
    /// Motorda hazırlanan parça atılmalı.
    Discard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Resolving {
        token: u64,
        since: Instant,
    },
    /// Motora verildi: indiriliyor, çözülüyor ya da hazır bekliyor.
    Staged,
}

pub struct Prebuffer<M> {
    next: Option<u64>,
    phase: Phase,
    last_token: u64,
    attempts: u32,
    current: u64,
    /// Motora verilen son parçanın üst verisi. İptalde silinmez: geçiş, iptalden
    /// hemen önce gerçekleşmiş olabilir.
    staged_meta: Option<(u64, M)>,
}

impl<M> Default for Prebuffer<M> {
    fn default() -> Self {
        Self {
            next: None,
            phase: Phase::Idle,
            last_token: 0,
            attempts: 0,
            current: 0,
            staged_meta: None,
        }
    }
}

impl<M> Prebuffer<M> {
    /// Hazırlığı iptal eder, adayı korur. Motorda atılacak bir şey varsa `true`.
    pub fn reset(&mut self) -> bool {
        let discard = self.phase == Phase::Staged;
        self.phase = Phase::Idle;
        self.attempts = 0;
        discard
    }

    /// Hazırlığı iptal eder ve adayı unutur (yeni parça istendi).
    pub fn clear(&mut self) -> bool {
        self.next = None;
        self.reset()
    }

    /// Sıradaki aday. Değiştiyse eski hazırlık geçersizdir; motorda atılacak bir
    /// şey varsa `true`.
    pub fn set_next(&mut self, next: Option<u64>) -> bool {
        if self.next == next {
            return false;
        }
        self.next = next;
        self.reset()
    }

    /// `staged`, motorda o an hazırlanan parça.
    pub fn tick(&mut self, now: Instant, playback: Playback, staged: Option<u64>) -> Action {
        let changed_track = playback.track_id != self.current;
        self.current = playback.track_id;
        if changed_track || !playback.ready || playback.duration <= 0.0 {
            return if self.reset() {
                Action::Discard
            } else {
                Action::None
            };
        }

        let remaining = playback.duration - playback.position;
        let lead = lead_secs(playback.duration);
        if self.phase != Phase::Idle && remaining > lead + REWIND_MARGIN_SECS {
            // Eşiğin gerisine sarıldı.
            return if self.reset() {
                Action::Discard
            } else {
                Action::None
            };
        }

        match self.phase {
            Phase::Idle => match self.next {
                Some(track_id) if remaining <= lead && self.attempts < MAX_ATTEMPTS => {
                    self.attempts += 1;
                    self.last_token += 1;
                    self.phase = Phase::Resolving {
                        token: self.last_token,
                        since: now,
                    };
                    Action::Resolve {
                        track_id,
                        token: self.last_token,
                    }
                }
                _ => Action::None,
            },
            Phase::Resolving { since, .. } => {
                if now.duration_since(since) >= RESOLVE_TIMEOUT {
                    self.give_up();
                }
                Action::None
            }
            Phase::Staged => {
                if staged != self.next {
                    // Motor hazır parçayı bıraktı (çıkış hızı değişti ya da hata).
                    self.phase = Phase::Idle;
                }
                Action::None
            }
        }
    }

    /// Bu geçişte bir daha denenmez; parça sonu olağan yoldan işlenir.
    fn give_up(&mut self) {
        self.phase = Phase::Idle;
        self.attempts = MAX_ATTEMPTS;
    }

    /// Akış adresi geldi. Hâlâ bekleniyorsa parça kimliğini döndürür.
    pub fn resolved(&self, token: u64) -> Option<u64> {
        match self.phase {
            Phase::Resolving { token: pending, .. } if pending == token => self.next,
            _ => None,
        }
    }

    /// [`Self::resolved`] ile kabul edilen parça motora verildi.
    pub fn staged(&mut self, track_id: u64, meta: M) {
        self.phase = Phase::Staged;
        self.staged_meta = Some((track_id, meta));
    }

    /// Hazırlık başarısız. Beklenen isteğe aitse `true`.
    pub fn failed(&mut self, token: u64) -> bool {
        if self.resolved(token).is_none() {
            return false;
        }
        self.give_up();
        true
    }

    /// Ses `track_id` parçasına geçti. O parçanın üst verisini döndürür.
    pub fn advance(&mut self, track_id: u64) -> Option<M> {
        self.next = None;
        self.current = track_id;
        self.reset();
        self.staged_meta
            .take()
            .and_then(|(id, meta)| (id == track_id).then_some(meta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEXT: u64 = 20;

    fn at(position: f64) -> Playback {
        Playback {
            track_id: 10,
            position,
            duration: 200.0,
            ready: true,
        }
    }

    fn with_next() -> Prebuffer<&'static str> {
        let mut pre = Prebuffer::default();
        assert!(!pre.set_next(Some(NEXT)));
        // İlk gözlem: çalan parça tanınır.
        assert_eq!(pre.tick(Instant::now(), at(0.0), None), Action::None);
        pre
    }

    fn resolve_at(pre: &mut Prebuffer<&'static str>, position: f64) -> u64 {
        match pre.tick(Instant::now(), at(position), None) {
            Action::Resolve {
                track_id: NEXT,
                token,
            } => token,
            other => panic!("hazırlık beklenirken: {other:?}"),
        }
    }

    fn staged() -> Prebuffer<&'static str> {
        let mut pre = with_next();
        let token = resolve_at(&mut pre, 190.0);
        assert_eq!(pre.resolved(token), Some(NEXT));
        pre.staged(NEXT, "sıradaki");
        pre
    }

    #[test]
    fn next_index_follows_repeat_and_queue_order() {
        use RepeatMode::{All, Off, One};
        assert_eq!(next_queue_index(3, Some(0), Off), Some(1));
        assert_eq!(next_queue_index(3, Some(2), Off), None);
        assert_eq!(next_queue_index(3, Some(2), All), Some(0));
        assert_eq!(next_queue_index(3, Some(1), One), Some(1));
        assert_eq!(next_queue_index(1, Some(0), All), Some(0));
        assert_eq!(next_queue_index(0, Some(0), All), None);
        assert_eq!(next_queue_index(3, None, All), None);
        assert_eq!(next_queue_index(3, Some(3), One), None);
    }

    #[test]
    fn triggers_twelve_seconds_before_the_end_once() {
        let mut pre = with_next();
        let now = Instant::now();
        assert_eq!(pre.tick(now, at(187.9), None), Action::None);
        resolve_at(&mut pre, 188.0);
        assert_eq!(pre.tick(now, at(188.5), None), Action::None);
    }

    #[test]
    fn short_tracks_trigger_at_eighty_five_percent() {
        let short = |position| Playback {
            track_id: 10,
            position,
            duration: 40.0,
            ready: true,
        };
        let mut pre = with_next();
        let now = Instant::now();
        assert_eq!(pre.tick(now, short(33.9), None), Action::None);
        assert!(matches!(
            pre.tick(now, short(34.1), None),
            Action::Resolve { .. }
        ));
    }

    #[test]
    fn nothing_is_prepared_without_a_next_track_or_a_ready_one() {
        let mut pre: Prebuffer<()> = Prebuffer::default();
        let now = Instant::now();
        for _ in 0..3 {
            assert_eq!(pre.tick(now, at(199.0), None), Action::None);
        }
        pre.set_next(Some(NEXT));
        let loading = Playback {
            ready: false,
            ..at(199.0)
        };
        assert_eq!(pre.tick(now, loading, None), Action::None);
        let unknown_length = Playback {
            duration: 0.0,
            ..at(5.0)
        };
        assert_eq!(pre.tick(now, unknown_length, None), Action::None);
    }

    #[test]
    fn skip_stop_and_queue_changes_discard_the_prepared_track() {
        // Sıra düzeni, karışık ya da tekrar değişimi adayı değiştirir.
        for changed in [Some(99), None, Some(10)] {
            let mut pre = staged();
            assert!(!pre.set_next(Some(NEXT)), "aynı aday iptal etmez");
            assert!(pre.set_next(changed));
            assert!(!pre.set_next(changed));
        }
        // Atlama (yeni parça) ve kalite değişimi.
        assert!(staged().clear());
        let mut pre = staged();
        assert!(pre.reset());
        // Kalite değişiminde aday korunur ve yeniden hazırlanır.
        resolve_at(&mut pre, 190.0);
        // Durdurma ya da yeni yükleme.
        let mut pre = staged();
        let stopped = Playback {
            ready: false,
            ..at(190.0)
        };
        assert_eq!(pre.tick(Instant::now(), stopped, None), Action::Discard);
        // Motor başka parçaya geçmiş.
        let mut pre = staged();
        let other = Playback {
            track_id: 77,
            ..at(1.0)
        };
        assert_eq!(pre.tick(Instant::now(), other, None), Action::Discard);
    }

    #[test]
    fn rewinding_past_the_threshold_discards_and_rearms() {
        let mut pre = staged();
        let now = Instant::now();
        // Pay içindeki geri sarma korunur.
        assert_eq!(pre.tick(now, at(187.2), Some(NEXT)), Action::None);
        assert_eq!(pre.tick(now, at(100.0), Some(NEXT)), Action::Discard);
        assert_eq!(pre.tick(now, at(100.0), None), Action::None);
        resolve_at(&mut pre, 189.0);
    }

    #[test]
    fn late_answers_for_cancelled_requests_are_ignored() {
        let mut pre = with_next();
        let old = resolve_at(&mut pre, 190.0);
        pre.set_next(Some(30));
        assert_eq!(pre.resolved(old), None);
        assert!(!pre.failed(old));
    }

    #[test]
    fn failure_or_timeout_falls_back_to_the_normal_transition() {
        let mut pre = with_next();
        let token = resolve_at(&mut pre, 190.0);
        assert!(pre.failed(token));
        for position in [191.0, 195.0, 199.9] {
            assert_eq!(pre.tick(Instant::now(), at(position), None), Action::None);
        }

        let mut pre = with_next();
        let token = resolve_at(&mut pre, 188.0);
        let late = Instant::now() + RESOLVE_TIMEOUT;
        assert_eq!(pre.tick(late, at(189.0), None), Action::None);
        assert_eq!(pre.resolved(token), None);
        assert_eq!(pre.tick(late, at(190.0), None), Action::None);
    }

    #[test]
    fn a_track_dropped_by_the_engine_is_retried_only_once() {
        let mut pre = staged();
        let now = Instant::now();
        assert_eq!(pre.tick(now, at(190.0), Some(NEXT)), Action::None);
        assert_eq!(pre.tick(now, at(190.5), None), Action::None);
        let token = resolve_at(&mut pre, 191.0);
        assert_eq!(pre.resolved(token), Some(NEXT));
        pre.staged(NEXT, "yine");
        assert_eq!(pre.tick(now, at(192.0), None), Action::None);
        assert_eq!(pre.tick(now, at(193.0), None), Action::None);
    }

    #[test]
    fn metadata_advances_only_when_the_audio_does() {
        let mut pre = staged();
        // Hazırlık sürerken ve parça sonuna kadar üst veri ilerlemez; tek yolu
        // `advance` çağrısıdır.
        for position in [190.0, 195.0, 199.99] {
            assert_eq!(
                pre.tick(Instant::now(), at(position), Some(NEXT)),
                Action::None
            );
        }
        assert_eq!(pre.advance(NEXT), Some("sıradaki"));
        assert_eq!(pre.advance(NEXT), None);
        // Yeni parçada arayüz aday bildirene kadar hazırlık başlamaz.
        let new_track = Playback {
            track_id: NEXT,
            ..at(195.0)
        };
        assert_eq!(pre.tick(Instant::now(), new_track, None), Action::None);
    }

    #[test]
    fn metadata_survives_a_cancel_that_lost_the_race_with_the_boundary() {
        let mut pre = staged();
        assert!(pre.set_next(Some(30)));
        assert_eq!(pre.advance(NEXT), Some("sıradaki"));

        let mut pre = staged();
        assert_eq!(pre.advance(31), None, "başka parçanın üst verisi verilmez");
    }

    #[test]
    fn repeat_one_prepares_the_same_track_again_after_each_pass() {
        let mut pre: Prebuffer<u32> = Prebuffer::default();
        let now = Instant::now();
        for pass in 0..3 {
            pre.set_next(Some(10));
            pre.tick(now, at(0.0), None);
            let Action::Resolve { track_id: 10, .. } = pre.tick(now, at(190.0), None) else {
                panic!("{pass}. turda hazırlık yok");
            };
            pre.staged(10, pass);
            assert_eq!(pre.advance(10), Some(pass));
        }
    }
}

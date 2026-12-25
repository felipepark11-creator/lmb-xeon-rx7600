//! Pace lightweight startup presents through the loading screen. The pipeline pool
//! works independently and is at full width while that hold is active.
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 30);
const MAX_DRAWS: u64 = 32;

#[derive(Default)]
struct Pacer {
    last: Option<(Instant, u64)>,
}

impl Pacer {
    fn delay(&mut self, now: Instant, total: u64) -> Duration {
        let Some((previous, before)) = self.last.replace((now, total)) else {
            return Duration::ZERO;
        };
        if total.wrapping_sub(before) > MAX_DRAWS {
            return Duration::ZERO;
        }
        let wait = INTERVAL.saturating_sub(now.saturating_duration_since(previous));
        // Charge only unused time. Never accumulate debt across slow frames.
        self.last = Some((now + wait, total));
        wait
    }
}

#[inline]
pub(super) fn after_present() {
    // The loading screen can keep drawing after the compile hold ends.
    // World entry latches, so an in-game menu can never reactivate the cap.
    if !crate::host::world_entered()
        && (crate::pipeline::make::is_startup_held() || crate::overlay::ingame::on_loading_screen())
    {
        pace_loading();
    }
}

#[cold]
fn pace_loading() {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static PACER: Mutex<Pacer> = Mutex::new(Pacer { last: None });
    if !crate::perf_flags::env_bool_default_on(&ENABLED, "LARP_LOADING_FPS_CAP", "30 fps startup cap") {
        return;
    }
    let wait = PACER.lock().unwrap_or_else(|e| e.into_inner())
        .delay(Instant::now(), crate::draw::drawn());
    if !wait.is_zero() {
        std::thread::sleep(wait);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_presents_pay_only_the_remaining_interval() {
        let mut pacer = Pacer::default();
        let start = Instant::now();
        let work = Duration::from_millis(2);
        assert_eq!(pacer.delay(start, 100), Duration::ZERO);
        for n in 0..300 {
            let now = start + INTERVAL * n + work;
            assert_eq!(pacer.delay(now, 100 + 11 * (n as u64 + 1)), INTERVAL - work);
        }
    }

    #[test]
    fn neither_slow_frames_nor_world_draws_wait_or_create_debt() {
        let mut pacer = Pacer::default();
        let start = Instant::now();
        pacer.delay(start, 0);
        let late = start + Duration::from_secs(3);
        assert_eq!(pacer.delay(late, 8), Duration::ZERO);
        assert_eq!(pacer.delay(late + INTERVAL, 16), Duration::ZERO);
        let next = late + INTERVAL + Duration::from_millis(1);
        assert_eq!(pacer.delay(next, 16 + MAX_DRAWS + 1), Duration::ZERO);
        assert_eq!(pacer.delay(next, 9000), Duration::ZERO);
        assert_eq!(pacer.delay(next, 1), Duration::ZERO);
    }
}

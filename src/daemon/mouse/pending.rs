//! Keep state transitions ordered and collapse movement while the peer is busy.
use super::{
    wire::{Packet, MAX_SCROLL_STEPS},
    Duration, Instant,
};
use std::collections::VecDeque;

const MAX_PENDING: usize = 24;
const MAX_MOTION_AGE: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct Pending {
    events: VecDeque<(Packet, Instant)>,
}

impl Pending {
    pub fn push(&mut self, packet: Packet, now: Instant) -> bool {
        if let Packet::Motion(dx, dy) = packet {
            if let Some((Packet::Motion(x, y), first)) = self.events.back_mut() {
                if now.duration_since(*first) >= MAX_MOTION_AGE {
                    (*x, *y, *first) = (dx, dy, now);
                } else {
                    *x = x.saturating_add(dx);
                    *y = y.saturating_add(dy);
                }
                return true;
            }
        }
        if let Packet::Scroll(horizontal, vertical) = packet {
            if let Some((Packet::Scroll(x, y), _)) = self.events.back_mut() {
                *x = x
                    .saturating_add(horizontal)
                    .clamp(-MAX_SCROLL_STEPS, MAX_SCROLL_STEPS);
                *y = y
                    .saturating_add(vertical)
                    .clamp(-MAX_SCROLL_STEPS, MAX_SCROLL_STEPS);
                return true;
            }
        }
        if self.events.len() >= MAX_PENDING {
            // Mouse movement and wheel bursts can overrun a slow link.
            // Drop old deltas before sacrificing a click transition.
            let Some(index) = self
                .events
                .iter()
                .position(|(packet, _)| matches!(packet, Packet::Motion(..) | Packet::Scroll(..)))
            else {
                return false;
            };
            self.events.remove(index);
        }
        self.events.push_back((packet, now));
        true
    }

    pub fn pop(&mut self, now: Instant) -> Option<Packet> {
        while let Some((packet, queued)) = self.events.pop_front() {
            if packet == Packet::Scroll(0, 0) {
                continue;
            }
            if !matches!(packet, Packet::Motion(..)) || now.duration_since(queued) < MAX_MOTION_AGE
            {
                return Some(packet);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_motion_on_either_side_of_a_click() {
        let now = Instant::now();
        let mut pending = Pending::default();
        for packet in [
            Packet::Motion(2, 1),
            Packet::Motion(3, -1),
            Packet::Button(1, true),
            Packet::Motion(-4, 2),
            Packet::Motion(-1, 0),
            Packet::Button(1, false),
        ] {
            assert!(pending.push(packet, now));
        }
        assert_eq!(pending.pop(now), Some(Packet::Motion(5, 0)));
        assert_eq!(pending.pop(now), Some(Packet::Button(1, true)));
        assert_eq!(pending.pop(now), Some(Packet::Motion(-5, 2)));
        assert_eq!(pending.pop(now), Some(Packet::Button(1, false)));
        assert_eq!(pending.pop(now), None);
    }

    #[test]
    fn drops_stale_motion_but_keeps_buttons_and_recent_motion() {
        let now = Instant::now();
        let later = now + MAX_MOTION_AGE;
        let mut pending = Pending::default();
        assert!(pending.push(Packet::Motion(40, 0), now));
        assert!(pending.push(Packet::Button(1, true), now));
        for _ in 0..1000 {
            assert!(pending.push(Packet::Motion(1, 0), now));
        }
        assert!(pending.push(Packet::Motion(5, 0), later));
        assert_eq!(pending.pop(later), Some(Packet::Button(1, true)));
        assert_eq!(pending.pop(later), Some(Packet::Motion(5, 0)));
        assert_eq!(pending.pop(later), None);
    }

    #[test]
    fn continuous_scrolling_stays_bounded_without_cancelling_sharing() {
        let now = Instant::now();
        let mut pending = Pending::default();
        for _ in 0..1000 {
            assert!(pending.push(Packet::Scroll(0, 1), now));
        }
        assert!(pending.push(Packet::Button(1, true), now));
        assert!(pending.push(Packet::Scroll(-2, 0), now));
        assert!(pending.push(Packet::Scroll(-3, 0), now));
        assert!(pending.push(Packet::Button(1, false), now));
        assert_eq!(pending.pop(now), Some(Packet::Scroll(0, MAX_SCROLL_STEPS)));
        assert_eq!(pending.pop(now), Some(Packet::Button(1, true)));
        assert_eq!(pending.pop(now), Some(Packet::Scroll(-5, 0)));
        assert_eq!(pending.pop(now), Some(Packet::Button(1, false)));
        assert_eq!(pending.pop(now), None);
    }

    #[test]
    fn motion_and_wheel_overrun_preserves_button_transitions() {
        let now = Instant::now();
        let mut pending = Pending::default();
        assert!(pending.push(Packet::Button(1, true), now));
        for _ in 0..1000 {
            assert!(pending.push(Packet::Motion(1, 0), now));
            assert!(pending.push(Packet::Scroll(0, 1), now));
        }
        assert!(pending.push(Packet::Button(1, false), now));
        assert_eq!(pending.pop(now), Some(Packet::Button(1, true)));
        assert_eq!(
            std::iter::from_fn(|| pending.pop(now)).last(),
            Some(Packet::Button(1, false))
        );
    }
}

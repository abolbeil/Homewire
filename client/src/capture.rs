//! Notices when a game takes the mouse.
//!
//! A game hides the pointer and keeps putting it back to the middle, to
//! measure movement. Sending places in that situation makes the view fly to
//! the edges: the laptop then has to send movement only. The pointer being
//! hidden is the sign that every such program gives.

use std::time::{Duration, Instant};

/// Shorter gaps happen while programs change the pointer.
pub const SETTLE: Duration = Duration::from_millis(80);

#[derive(Default)]
pub struct AutoMouse {
    hidden: Option<Instant>,
    /// Captured by us, not by the user.
    pub on: bool,
    /// The user ended it by hand; wait until the pointer has been seen again.
    declined: bool,
}

impl AutoMouse {
    /// `at_edge`: the desktop reports a pointer on another screen as hidden
    /// at the edge of this one, which is no game. `captured`: movement is
    /// being sent already. Answers whether to start or stop.
    pub fn see(&mut self, visible: bool, at_edge: bool, captured: bool, may: bool, now: Instant) -> Option<bool> {
        if visible {
            self.hidden = None;
            self.declined = false;
            return std::mem::take(&mut self.on).then_some(false);
        }
        if captured {
            return None;
        }
        if at_edge {
            self.hidden = None;
            return None;
        }
        let since = *self.hidden.get_or_insert(now);
        if may && !self.declined && now.saturating_duration_since(since) >= SETTLE {
            self.on = true;
            return Some(true);
        }
        None
    }

    /// When to look again, if a decision is pending.
    pub fn due(&self) -> Option<Instant> {
        self.hidden.filter(|_| !self.on && !self.declined).map(|t| t + SETTLE)
    }

    /// The user switched it by hand.
    pub fn by_hand(&mut self, on: bool) {
        self.on = false;
        self.declined = !on;
    }

    /// The window lost the focus, which lets go of the mouse.
    pub fn lost_focus(&mut self) {
        self.on = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_a_game() {
        let (mut a, t) = (AutoMouse::default(), Instant::now());
        let ms = |n| t + Duration::from_millis(n);
        assert_eq!(a.see(true, false, false, true, ms(0)), None);
        assert_eq!(a.see(false, false, false, true, ms(10)), None, "may be a flicker");
        assert_eq!(a.see(true, false, false, true, ms(40)), None);
        assert_eq!(a.see(false, false, false, true, ms(50)), None);
        assert_eq!(a.due(), Some(ms(130)));
        assert_eq!(a.see(false, false, false, true, ms(130)), Some(true));
        assert_eq!(a.see(false, false, true, true, ms(500)), None);
        // Its menu shows the pointer.
        assert_eq!(a.see(true, false, true, true, ms(900)), Some(false));
        assert_eq!(a.see(true, false, false, true, ms(910)), None);
    }

    #[test]
    fn respects_the_user_and_other_screens() {
        let (mut a, t) = (AutoMouse::default(), Instant::now());
        let ms = |n| t + Duration::from_millis(n);
        a.see(false, true, false, true, ms(0));
        assert_eq!(a.see(false, true, false, true, ms(500)), None, "on another screen");
        a.see(false, false, false, true, ms(600));
        assert_eq!(a.see(false, false, false, false, ms(700)), None, "switched off or no focus");
        assert_eq!(a.see(false, false, false, true, ms(710)), Some(true));
        a.by_hand(false);
        assert_eq!(a.see(false, false, false, true, ms(900)), None, "the user ended it");
        a.see(true, false, false, true, ms(1000));
        a.see(false, false, false, true, ms(1100));
        assert_eq!(a.see(false, false, false, true, ms(1200)), Some(true), "a new game");
        // Captured by hand: a visible pointer does not end it.
        a.by_hand(true);
        assert_eq!(a.see(true, false, true, true, ms(1300)), None);
    }
}

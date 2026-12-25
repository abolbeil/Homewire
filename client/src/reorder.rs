//! Puts frames, which arrive on independent streams, back into order.

use std::collections::BTreeMap;

use homewire_proto::wire::FrameHeader;

pub type Frame = (FrameHeader, Vec<u8>);

#[derive(Default)]
pub struct Reorder {
    next: Option<u64>,
    held: BTreeMap<u64, Frame>,
    /// Frames that were given up.
    pub dropped: u64,
}

const MAX_HELD: usize = 32;

impl Reorder {
    /// Returns the frames that can be decoded now. While `waiting` stays true,
    /// only the missing frame or a keyframe helps.
    pub fn push(&mut self, f: Frame) -> Vec<Frame> {
        let id = f.0.id;
        let Some(next) = self.next else {
            if !f.0.key {
                // A small frame can overtake the large keyframe before it, so
                // keep it.
                self.held.insert(id, f);
                if self.held.len() > MAX_HELD {
                    self.dropped += 1;
                    self.held.pop_first();
                }
                return Vec::new();
            }
            self.held = self.held.split_off(&id);
            self.next = Some(id + 1);
            let mut out = vec![f];
            self.drain(&mut out);
            return out;
        };
        if id < next {
            self.dropped += 1;
            return Vec::new();
        }
        self.held.insert(id, f);
        // A keyframe needs nothing before it, so it ends any wait. Jump only
        // when something is actually missing.
        if let Some(k) = self.held.iter().rev().find(|(_, f)| f.0.key).map(|(k, _)| *k) {
            let have = self.held.range(next..k).count() as u64;
            if have != k - next {
                self.dropped += k - next;
                self.held = self.held.split_off(&k);
                self.next = Some(k);
            }
        }
        let mut out = Vec::new();
        self.drain(&mut out);
        if self.held.len() > MAX_HELD {
            self.dropped += self.held.len() as u64;
            self.held.clear();
            self.next = None;
        }
        out
    }
    fn drain(&mut self, out: &mut Vec<Frame>) {
        while let Some(f) = self.next.and_then(|n| self.held.remove(&n)) {
            self.next = Some(f.0.id + 1);
            out.push(f);
        }
    }
    pub fn waiting(&self) -> bool {
        !self.held.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(id: u64, key: bool) -> Frame {
        (
            FrameHeader {
                id,
                key,
                width: 2,
                height: 2,
                tier: 0,
                capture_us: 0,
                encode_us: 0,
            },
            vec![],
        )
    }
    fn ids(r: Vec<Frame>) -> Vec<u64> {
        r.iter().map(|f| f.0.id).collect()
    }

    #[test]
    fn orders_and_waits() {
        let mut r = Reorder::default();
        assert_eq!(ids(r.push(f(9, false))), Vec::<u64>::new());
        assert_eq!(ids(r.push(f(10, true))), vec![10]);
        assert_eq!(ids(r.push(f(12, false))), Vec::<u64>::new());
        assert!(r.waiting());
        assert_eq!(ids(r.push(f(11, false))), vec![11, 12]);
        assert_eq!(ids(r.push(f(11, false))), Vec::<u64>::new());
    }

    #[test]
    fn frames_that_overtake_the_first_keyframe_are_kept() {
        let mut r = Reorder::default();
        assert_eq!(ids(r.push(f(7, false))), Vec::<u64>::new()); // older than the key
        assert_eq!(ids(r.push(f(10, false))), Vec::<u64>::new());
        assert_eq!(ids(r.push(f(9, true))), vec![9, 10]);
        assert_eq!(ids(r.push(f(11, false))), vec![11]);
        assert!(!r.waiting());
        assert_eq!(r.dropped, 0);
    }

    #[test]
    fn a_keyframe_ends_a_gap() {
        let mut r = Reorder::default();
        r.push(f(1, true));
        r.push(f(4, false));
        assert_eq!(ids(r.push(f(6, true))), vec![6]);
        assert_eq!(r.dropped, 4);
        // Late frames from before the jump are not shown.
        assert_eq!(ids(r.push(f(2, false))), Vec::<u64>::new());
        assert_eq!(ids(r.push(f(7, false))), vec![7]);
    }

    #[test]
    fn a_keyframe_in_sequence_does_not_drop_its_predecessors() {
        let mut r = Reorder::default();
        r.push(f(1, true));
        r.push(f(3, true)); // jumps: 2 is missing
        assert_eq!(r.dropped, 1);
        let mut r = Reorder::default();
        r.push(f(1, true));
        assert_eq!(ids(r.push(f(2, false))), vec![2]);
        assert_eq!(ids(r.push(f(3, true))), vec![3]);
        assert_eq!(r.dropped, 0);
    }

    #[test]
    fn memory_is_bounded() {
        let mut r = Reorder::default();
        r.push(f(1, true));
        for i in 3..60 {
            r.push(f(i, false));
            assert!(r.waiting() || r.next.is_none());
        }
        assert!(r.held.len() <= MAX_HELD);
    }
}

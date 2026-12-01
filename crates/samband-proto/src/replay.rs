//! Counter reconstruction and anti-replay window (PROTOCOL.md section 5.3).

/// Number of counters below the highest one that are still accepted.
pub const WINDOW: u64 = 128;

#[derive(Debug, Clone, Default)]
pub struct ReplayWindow {
    highest: Option<u64>,
    /// Bit `i` set means counter `highest - i` has been accepted.
    seen: u128,
}

impl ReplayWindow {
    pub fn highest(&self) -> Option<u64> {
        self.highest
    }

    /// Full 64-bit counter closest to the next expected one whose low 16 bits
    /// equal `low`.
    pub fn reconstruct(&self, low: u16) -> u64 {
        let expected = self.highest.map_or(0, |h| h + 1);
        let c = (expected & !0xffff) | u64::from(low);
        if c + 0x8000 < expected {
            c + 0x1_0000
        } else if c > expected + 0x8000 && c >= 0x1_0000 {
            c - 0x1_0000
        } else {
            c
        }
    }

    /// Whether `counter` is new and inside the window. Call before
    /// decrypting; call [`accept`](Self::accept) only after the packet
    /// authenticated.
    pub fn check(&self, counter: u64) -> bool {
        match self.highest {
            None => true,
            Some(h) if counter > h => true,
            Some(h) => {
                let age = h - counter;
                age < WINDOW && self.seen & (1 << age) == 0
            }
        }
    }

    pub fn accept(&mut self, counter: u64) {
        match self.highest {
            Some(h) if counter <= h => self.seen |= 1 << (h - counter),
            Some(h) => {
                let shift = counter - h;
                self.seen = if shift >= WINDOW { 0 } else { self.seen << shift };
                self.seen |= 1;
                self.highest = Some(counter);
            }
            None => {
                self.seen = 1;
                self.highest = Some(counter);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_duplicates_and_old() {
        let mut w = ReplayWindow::default();
        for c in [0, 1, 3, 2] {
            assert!(w.check(c));
            w.accept(c);
        }
        for c in [0, 1, 2, 3] {
            assert!(!w.check(c), "{c} replayed");
        }
        w.accept(500);
        assert!(w.check(499));
        assert!(w.check(500 - WINDOW + 1));
        assert!(!w.check(500 - WINDOW));
        assert!(!w.check(3));
    }

    #[test]
    fn window_survives_big_jump() {
        let mut w = ReplayWindow::default();
        w.accept(5);
        w.accept(5 + WINDOW * 10);
        assert!(!w.check(5));
        assert!(w.check(5 + WINDOW * 10 - 1));
    }

    #[test]
    fn reconstructs_across_wrap() {
        let mut w = ReplayWindow::default();
        assert_eq!(w.reconstruct(7), 7);
        w.accept(0xffef);
        assert_eq!(w.reconstruct(0xfff0), 0xfff0);
        assert_eq!(w.reconstruct(0x0003), 0x1_0003);
        w.accept(0x1_0004);
        assert_eq!(w.reconstruct(0xfff0), 0xfff0, "late packet from before the wrap");
        assert_eq!(w.reconstruct(0x0005), 0x1_0005);
        w.accept(0x2_8000);
        assert_eq!(w.reconstruct(0x7fff), 0x2_7fff);
        assert_eq!(w.reconstruct(0x0000), 0x3_0000);
    }
}

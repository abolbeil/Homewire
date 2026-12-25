//! Bilinear scaling of single-byte planes, tuned for enlarging on a CPU: every
//! source row is stretched once and kept, and output rows blend two of them.

#[derive(Default)]
pub struct Scaler {
    /// Source index and weight of the right neighbour (0..=256) per column.
    columns: Vec<(u32, u16)>,
    rows: [Vec<u8>; 2],
}

/// Position of output sample `i` in the source, in 1/256, centre-aligned.
fn map(i: u32, from: u32, to: u32) -> (u32, u16) {
    let p = (i64::from(2 * i + 1) * i64::from(from) * 128 / i64::from(to) - 128).max(0) as u32;
    let (x, f) = (p >> 8, (p & 255) as u16);
    if x + 1 >= from {
        (from.saturating_sub(2), if from > 1 { 256 } else { 0 })
    } else {
        (x, f)
    }
}

fn stretch(src: &[u8], columns: &[(u32, u16)], out: &mut [u8]) {
    for (o, &(x, f)) in out.iter_mut().zip(columns) {
        let x = x as usize;
        let (a, b) = (u16::from(src[x]), u16::from(src[(x + 1).min(src.len() - 1)]));
        *o = ((u32::from(a) * u32::from(256 - f) + u32::from(b) * u32::from(f) + 128) >> 8) as u8;
    }
}

impl Scaler {
    /// `src` is `from.1` rows of at least `from.0` bytes, `stride` apart.
    pub fn plane(&mut self, (src, stride): (&[u8], u32), from: (u32, u32), dst: &mut Vec<u8>, to: (u32, u32)) {
        let (sw, tw) = (from.0 as usize, to.0 as usize);
        dst.resize(tw * to.1 as usize, 0);
        self.columns.clear();
        self.columns.extend((0..to.0).map(|i| map(i, from.0, to.0)));
        for r in &mut self.rows {
            r.resize(tw, 0);
        }
        let row = |y: u32| {
            let o = y as usize * stride as usize;
            &src[o..o + sw]
        };
        // Which source rows the two buffers hold.
        let mut held = [u32::MAX; 2];
        for (i, out) in dst.chunks_exact_mut(tw).enumerate() {
            let (y, f) = map(i as u32, from.1, to.1);
            let y1 = (y + 1).min(from.1 - 1);
            if held[1] == y {
                self.rows.swap(0, 1);
                held.swap(0, 1);
            }
            if held[0] != y {
                stretch(row(y), &self.columns, &mut self.rows[0]);
                held[0] = y;
            }
            if held[1] != y1 {
                stretch(row(y1), &self.columns, &mut self.rows[1]);
                held[1] = y1;
            }
            let (a, b) = (&self.rows[0][..], &self.rows[1][..]);
            let (wa, wb) = (256 - f, f);
            for ((o, a), b) in out.iter_mut().zip(a).zip(b) {
                // At most 255 * 256 + 128, which fits 16 bits.
                *o = ((u16::from(*a) * wa + u16::from(*b) * wb + 128) >> 8) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(src: &[u8], stride: u32, from: (u32, u32), to: (u32, u32)) -> Vec<u8> {
        let mut d = Vec::new();
        Scaler::default().plane((src, stride), from, &mut d, to);
        d
    }

    #[test]
    fn same_size_is_exact_and_padding_is_ignored() {
        let src: Vec<u8> = (0..6 * 4).map(|i| if i % 6 >= 4 { 255 } else { i as u8 * 3 }).collect();
        let want: Vec<u8> = src.chunks(6).flat_map(|r| &r[..4]).copied().collect();
        assert_eq!(run(&src, 6, (4, 4), (4, 4)), want);
        // The last row may lack its padding.
        assert_eq!(run(&src[..22], 6, (4, 4), (4, 4)), want);
    }

    #[test]
    fn flat_stays_flat_and_ramps_stay_monotonic() {
        for to in [(1, 1), (3, 2), (17, 31), (640, 360)] {
            assert!(run(&[255; 64], 8, (8, 8), to).iter().all(|v| *v == 255), "{to:?}");
        }
        let ramp: Vec<u8> = (0..8).flat_map(|_| (0..8).map(|x| x * 36)).collect();
        for r in run(&ramp, 8, (8, 8), (50, 20)).chunks(50) {
            assert!(r.windows(2).all(|w| w[0] <= w[1]));
            assert_eq!((r[0], r[49]), (0, 252));
        }
    }

    #[test]
    fn single_pixel_source() {
        assert!(run(&[7], 1, (1, 1), (5, 5)).iter().all(|v| *v == 7));
    }
}

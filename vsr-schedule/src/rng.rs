//! A small seeded generator, so a schedule is reproducible from its seed.
//!
//! Both ports are deliberately dependency-free, and this crate keeps that
//! property: a failing seed has to be quotable in a bug report and
//! re-runnable months later, which rules out `std`'s `RandomState` (seeded
//! per process) and would otherwise mean taking `rand` as a dependency for
//! sixty lines of arithmetic.
//!
//! This is `xoshiro256**`, chosen because it is short, has no rejected
//! seeds once `SplitMix64` has spread the input, and passes the statistical
//! tests that matter here. Schedule generation needs "spread out and not
//! obviously patterned", not cryptographic strength.

/// A seeded pseudo-random source. Identical seeds produce identical
/// sequences, on every platform and every run.
#[derive(Clone, Debug)]
pub struct Rng {
    state: [u64; 4],
}

impl Rng {
    /// Seeds from a single `u64`, spreading it with `SplitMix64` first so
    /// that adjacent seeds (0, 1, 2 — exactly what a soak run uses) give
    /// unrelated sequences rather than correlated ones.
    pub fn seed(seed: u64) -> Rng {
        let mut z = seed;
        let mut next = || {
            z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut x = z;
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            x ^ (x >> 31)
        };
        Rng {
            state: [next(), next(), next(), next()],
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        let s = &mut self.state;
        let result = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        result
    }

    /// Uniform in `0..n`. Returns 0 for `n == 0` so callers can use it as
    /// an index into a possibly-empty list without a branch of their own.
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        (self.next_u64() % n as u64) as usize
    }

    /// True with probability `numerator / denominator`.
    pub fn chance(&mut self, numerator: u32, denominator: u32) -> bool {
        debug_assert!(denominator > 0);
        self.below(denominator as usize) < numerator as usize
    }

    /// One of the slice's elements, or `None` if it is empty.
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        if items.is_empty() {
            None
        } else {
            let i = self.below(items.len());
            Some(&items[i])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The whole point: a seed in a failure report has to reproduce.
    #[test]
    fn a_seed_reproduces_its_sequence() {
        let a: Vec<u64> = (0..16).map(|_| Rng::seed(42).next_u64()).collect();
        let mut r = Rng::seed(42);
        let b: Vec<u64> = (0..16).map(|_| r.next_u64()).collect();
        assert_eq!(a[0], b[0]);
        let mut again = Rng::seed(42);
        assert_eq!(b, (0..16).map(|_| again.next_u64()).collect::<Vec<_>>());
    }

    /// Adjacent seeds must not give correlated runs — a soak sweeps
    /// 0..10000 and would otherwise be exploring one neighbourhood.
    #[test]
    fn adjacent_seeds_are_uncorrelated() {
        let first: Vec<u64> = (0..8).map(|s| Rng::seed(s).next_u64()).collect();
        for (i, a) in first.iter().enumerate() {
            for b in &first[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn below_stays_in_range_and_tolerates_zero() {
        let mut r = Rng::seed(7);
        assert_eq!(r.below(0), 0);
        for _ in 0..1000 {
            assert!(r.below(5) < 5);
        }
    }

    #[test]
    fn chance_is_roughly_the_stated_proportion() {
        let mut r = Rng::seed(9);
        let hits = (0..10_000).filter(|_| r.chance(1, 4)).count();
        assert!((2000..3000).contains(&hits), "got {hits}/10000 for 1-in-4");
    }
}

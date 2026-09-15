//! Delta debugging: cut a failing schedule down to a minimal one that
//! still fails.
//!
//! # Why this has to be real
//!
//! "Steps to the minimal counterexample" is one of the axes the comparison
//! in `COMPARISON.md` measures, and a randomly generated schedule that
//! trips an invariant is typically a few hundred steps of which four or
//! five matter. Reporting the raw length would say nothing about the
//! method and everything about the generator's step budget.
//!
//! It also decides whether a failure is *usable*. A five-step sequence is
//! something you read, understand, and turn into a regression test; a
//! three-hundred-step one is something you file and ignore.
//!
//! # Why removing a step is always meaningful
//!
//! This is the [ddmin] algorithm, and it works here only because
//! [`crate::Schedule`] steps are self-describing rather than positional. A
//! step naming "the 2nd message pending for replica 3" still means
//! something after earlier steps are deleted — it may now find a different
//! message, or none at all, in which case it is a no-op. A representation
//! that indexed into a global in-flight list would be invalidated by every
//! deletion and could not be shrunk this way.
//!
//! The consequence is that shrinking is a *search*, not a simplification:
//! a candidate is kept only when re-running it still fails, so the result
//! is always a genuine counterexample rather than a plausible-looking
//! reconstruction.
//!
//! [ddmin]: https://www.st.cs.uni-saarland.de/papers/tse2002/

/// Shrinks `schedule` to a locally minimal subsequence that `still_fails`
/// accepts.
///
/// Starts by removing large chunks and halves the granularity when a pass
/// makes no progress, which is what keeps this near-linear instead of
/// quadratic on the common case where most steps are irrelevant.
///
/// `budget` caps the number of re-runs; shrinking a schedule is strictly
/// optional work and must never be the reason a soak run takes all night.
/// Hitting the budget just means a longer counterexample, not a wrong one.
pub fn shrink<S: Clone>(
    schedule: &[S],
    budget: usize,
    mut still_fails: impl FnMut(&[S]) -> bool,
) -> Vec<S> {
    let mut best: Vec<S> = schedule.to_vec();
    let mut attempts = 0;
    let mut chunk = best.len().max(1) / 2;

    while chunk >= 1 {
        let mut progressed = false;
        let mut start = 0;
        while start < best.len() {
            if attempts >= budget {
                return best;
            }
            let end = (start + chunk).min(best.len());
            let mut candidate = Vec::with_capacity(best.len() - (end - start));
            candidate.extend_from_slice(&best[..start]);
            candidate.extend_from_slice(&best[end..]);

            attempts += 1;
            if !candidate.is_empty() && still_fails(&candidate) {
                best = candidate;
                progressed = true;
                // Do not advance `start`: the window now covers steps that
                // used to follow the removed chunk, and they may go too.
            } else {
                start = end;
            }
        }
        if !progressed || chunk == 1 {
            if chunk == 1 {
                break;
            }
            chunk /= 2;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The canonical case: one step in the middle is what matters, and
    /// everything around it is noise the generator happened to emit.
    #[test]
    fn removes_everything_that_is_not_needed() {
        let schedule: Vec<u32> = (0..200).collect();
        let minimal = shrink(&schedule, 10_000, |c| c.contains(&137));
        assert_eq!(minimal, vec![137]);
    }

    /// A failure that needs two steps together shrinks to exactly those.
    #[test]
    fn keeps_a_combination_that_is_jointly_required() {
        let schedule: Vec<u32> = (0..100).collect();
        let minimal = shrink(&schedule, 10_000, |c| c.contains(&10) && c.contains(&90));
        assert_eq!(minimal, vec![10, 90]);
    }

    /// The budget bounds the work; the result is still a real failure, just
    /// not necessarily the shortest one.
    #[test]
    fn respects_the_budget_and_still_returns_a_failing_schedule() {
        let schedule: Vec<u32> = (0..500).collect();
        let mut calls = 0;
        let minimal = shrink(&schedule, 5, |c| {
            calls += 1;
            c.contains(&499)
        });
        assert!(calls <= 5, "budget exceeded: {calls}");
        assert!(minimal.contains(&499), "result must still fail");
    }

    /// A schedule that cannot be shrunk comes back unchanged rather than
    /// empty — an empty schedule is never a counterexample.
    #[test]
    fn an_irreducible_schedule_survives() {
        let schedule = vec![1u32, 2, 3];
        let minimal = shrink(&schedule, 1000, |c| c.len() == 3);
        assert_eq!(minimal, schedule);
    }
}

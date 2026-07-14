//! Phase B: Poisson arrival stream sampling for entity-arrival simulation.
//!
//! When `ParameterSet.simulation_window_minutes` is `Some(w)`, the graph executor
//! samples per-run arrival timestamps using `sample_arrival_stream`. Each timestamp
//! becomes a new process instance with a unique `case_id`.

use crate::sim_engine::DeterministicRng;

/// Sample a Poisson stream of arrival timestamps over `[0, window_minutes)`.
/// Deterministic on the seeded RNG. Returns empty Vec if rate or window is 0.
/// Does NOT do any single-token fallback — that's the caller's job when
/// simulation_window_minutes is None.
pub(crate) fn sample_arrival_stream(
    rate_per_min: f64,
    window_minutes: f64,
    rng: &mut DeterministicRng,
) -> Vec<f64> {
    if rate_per_min <= 0.0 || window_minutes <= 0.0 {
        return Vec::new();
    }
    let mut arrivals = Vec::new();
    let mut t = 0.0_f64;
    loop {
        // Inverse-CDF sampling for exponential: t' = t - ln(1 - U) / rate
        let u = rng.next_f64();
        // Guard against u==0 producing ln(1)==0 → no progress; and u==1 producing ln(0)==-inf.
        let u_safe = u.clamp(f64::MIN_POSITIVE, 1.0 - f64::MIN_POSITIVE);
        let interarrival = -((1.0 - u_safe).ln()) / rate_per_min;
        t += interarrival;
        if t >= window_minutes {
            break;
        }
        arrivals.push(t);
    }
    arrivals
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim_engine::DeterministicRng;

    #[test]
    fn empty_stream_when_rate_is_zero() {
        let mut rng = DeterministicRng::new(42);
        assert_eq!(
            sample_arrival_stream(0.0, 100.0, &mut rng),
            Vec::<f64>::new()
        );
    }

    #[test]
    fn empty_stream_when_window_is_zero() {
        let mut rng = DeterministicRng::new(42);
        assert_eq!(
            sample_arrival_stream(1.0, 0.0, &mut rng),
            Vec::<f64>::new()
        );
    }

    #[test]
    fn deterministic_for_fixed_seed() {
        let mut rng_a = DeterministicRng::new(42);
        let mut rng_b = DeterministicRng::new(42);
        let a = sample_arrival_stream(1.0, 10.0, &mut rng_a);
        let b = sample_arrival_stream(1.0, 10.0, &mut rng_b);
        assert_eq!(a, b);
        assert!(!a.is_empty());
    }

    #[test]
    fn arrival_times_within_window_and_sorted() {
        let mut rng = DeterministicRng::new(7);
        let arrivals = sample_arrival_stream(2.0, 5.0, &mut rng);
        for w in arrivals.windows(2) {
            assert!(w[0] < w[1], "arrivals must be strictly sorted");
        }
        for t in &arrivals {
            assert!(*t >= 0.0 && *t < 5.0);
        }
    }
}

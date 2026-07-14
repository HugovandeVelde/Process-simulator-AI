//! Pure-math scoring helpers.
//!
//! Lives in `simulator-domain` so callers on both sides of the future port
//! boundary (app adapters, domain logic) can reach it without crossing an
//! infrastructure dependency.

/// Cosine similarity between two vectors.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let dot: f64 = a.iter().zip(b.iter()).map(|(x, y)| (*x as f64) * (*y as f64)).sum();
    let norm_a = a.iter().map(|x| {
        let x = *x as f64;
        x * x
    }).sum::<f64>().sqrt();
    let norm_b = b.iter().map(|x| {
        let x = *x as f64;
        x * x
    }).sum::<f64>().sqrt();
    if norm_a <= f64::EPSILON || norm_b <= f64::EPSILON {
        return 0.0;
    }
    (dot / (norm_a * norm_b)).clamp(-1.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── cosine_similarity unit tests ────────────────────────────────────────

    #[test]
    fn cosine_similarity_identical_unit_vectors_returns_one() {
        // Use exact f32 unit vector; f32 arithmetic means we can't demand 1e-9 precision.
        let v: Vec<f32> = vec![1.0_f32, 0.0_f32]; // Already unit length.
        let result = cosine_similarity(&v, &v);
        assert!((result - 1.0).abs() < 1e-6, "expected ~1.0, got {result}");
    }

    #[test]
    fn cosine_similarity_orthogonal_vectors_returns_zero() {
        let a = vec![1.0_f32, 0.0];
        let b = vec![0.0_f32, 1.0];
        let result = cosine_similarity(&a, &b);
        assert!((result - 0.0).abs() < 1e-9, "expected 0.0, got {result}");
    }

    #[test]
    fn cosine_similarity_non_unit_vectors_uses_norms() {
        let a = vec![2.0_f32, 0.0];
        let b = vec![2.0_f32, 0.0];
        let result = cosine_similarity(&a, &b);
        assert!((result - 1.0).abs() < 1e-9, "expected true cosine 1.0, got {result}");
    }

    #[test]
    fn cosine_similarity_zero_norm_returns_zero() {
        let a = vec![0.0_f32, 0.0];
        let b = vec![1.0_f32, 0.0];
        let result = cosine_similarity(&a, &b);
        assert_eq!(result, 0.0);
    }

    #[test]
    fn cosine_similarity_mismatched_dims_returns_zero() {
        let a = vec![1.0_f32, 0.0, 0.0];
        let b = vec![1.0_f32, 0.0];
        let result = cosine_similarity(&a, &b);
        assert_eq!(result, 0.0);
    }

    #[test]
    fn cosine_similarity_empty_vectors_returns_zero() {
        let result = cosine_similarity(&[], &[]);
        assert_eq!(result, 0.0);
    }
}

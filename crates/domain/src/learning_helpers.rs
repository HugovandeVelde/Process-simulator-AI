//! Pure-text/pure-math helpers for learning data.
//!
//! Lives in `simulator-domain` so callers on both sides of the port boundary
//! (app, adapters, domain logic) can reach these without crossing an
//! infrastructure dependency. `LearningEntry` itself lives next door in
//! `crates/domain/src/learning.rs`.

/// Compute confidence score based on the nature of the change.
/// Large explicit changes = high confidence. Tiny nudges = low.
pub fn compute_confidence(ai_value: &str, user_value: &str) -> f64 {
    let ai_num = ai_value.trim().parse::<f64>();
    let user_num = user_value.trim().parse::<f64>();

    match (ai_num, user_num) {
        (Ok(ai), Ok(usr)) => {
            if ai == 0.0 && usr == 0.0 {
                return 0.1;
            }
            let denominator = ai.abs().max(usr.abs()).max(1.0);
            let relative_change = (usr - ai).abs() / denominator;
            // Map relative change to 0.1–1.0
            (relative_change * 2.0).clamp(0.1, 1.0)
        }
        _ => {
            // Non-numeric: type change or text edit
            if ai_value.trim().eq_ignore_ascii_case(user_value.trim()) {
                0.1
            } else {
                0.8 // explicit text change = high confidence
            }
        }
    }
}

/// Classify the kind of change between AI and user values.
pub fn classify_change(ai_value: &str, user_value: &str) -> String {
    let ai_num = ai_value.trim().parse::<f64>();
    let user_num = user_value.trim().parse::<f64>();

    match (ai_num, user_num) {
        (Ok(ai), Ok(usr)) => {
            if usr > ai {
                "magnitude_increase".to_string()
            } else if usr < ai {
                "magnitude_decrease".to_string()
            } else {
                "no_change".to_string()
            }
        }
        _ => {
            // Check if it's a distribution type change etc.
            if ai_value.trim().eq_ignore_ascii_case(user_value.trim()) {
                "no_change".to_string()
            } else {
                "type_change".to_string()
            }
        }
    }
}

/// Compute absolute magnitude of change (0.0 for non-numeric).
pub fn change_magnitude(ai_value: &str, user_value: &str) -> f64 {
    let ai_num = ai_value.trim().parse::<f64>();
    let user_num = user_value.trim().parse::<f64>();
    match (ai_num, user_num) {
        (Ok(ai), Ok(usr)) => (usr - ai).abs(),
        _ => 0.0,
    }
}

#[allow(dead_code)]
pub fn normalize_entity_name(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_space = false;

    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_space = false;
        } else if !prev_space && !out.is_empty() {
            out.push(' ');
            prev_space = true;
        }
    }

    out.trim().to_string()
}

pub fn build_match_key(entity_type: &str, entity_name: &str, field_kind: &str) -> String {
    let normalized_type = entity_type.trim().to_ascii_lowercase();
    let normalized_name = normalize_entity_name(entity_name);
    let normalized_field = field_kind.trim().to_ascii_lowercase();
    format!("{normalized_type}:{normalized_name}:{normalized_field}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_confidence_numeric_uses_relative_change() {
        // 10 → 20 is a doubling: large explicit change, high confidence.
        assert!(compute_confidence("10", "20") >= 0.5);
        // 10 → 10.01 is tiny: near-minimum confidence.
        assert!(compute_confidence("10", "10.01") < 0.3);
        // Both zero: minimum.
        assert!((compute_confidence("0", "0") - 0.1).abs() < f64::EPSILON);
    }

    #[test]
    fn compute_confidence_text_changes_return_zero_point_eight() {
        assert!((compute_confidence("Normal", "Uniform") - 0.8).abs() < f64::EPSILON);
    }

    #[test]
    fn compute_confidence_identical_text_returns_zero_point_one() {
        assert!((compute_confidence("normal", "NORMAL") - 0.1).abs() < f64::EPSILON);
    }

    #[test]
    fn classify_change_labels_numeric_and_text() {
        assert_eq!(classify_change("10", "20"), "magnitude_increase");
        assert_eq!(classify_change("20", "10"), "magnitude_decrease");
        assert_eq!(classify_change("10", "10"), "no_change");
        assert_eq!(classify_change("Normal", "Uniform"), "type_change");
        assert_eq!(classify_change("normal", "NORMAL"), "no_change");
    }

    #[test]
    fn change_magnitude_is_absolute_for_numbers_and_zero_for_text() {
        assert!((change_magnitude("10", "20") - 10.0).abs() < f64::EPSILON);
        assert!((change_magnitude("20", "10") - 10.0).abs() < f64::EPSILON);
        assert!((change_magnitude("Normal", "Uniform")).abs() < f64::EPSILON);
    }

    #[test]
    fn normalize_entity_name_collapses_whitespace_and_case() {
        assert_eq!(normalize_entity_name("  Take  Order  "), "take order");
        assert_eq!(normalize_entity_name("Take\torder"), "take order");
        assert_eq!(normalize_entity_name(""), "");
    }

    #[test]
    fn build_match_key_is_deterministic_and_lowercase() {
        let key1 = build_match_key("TASK", "Take Order", "duration");
        let key2 = build_match_key("task", "  take  order  ", "DURATION");
        assert_eq!(key1, key2);
        assert!(key1.contains("task"));
        assert!(key1.contains("take order"));
        assert!(key1.contains("duration"));
    }
}

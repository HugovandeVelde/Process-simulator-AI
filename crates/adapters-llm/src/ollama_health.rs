//! Ollama `/api/version` probe for the header status pill.
//!
//! Mirrors the shape of `simulator-adapters-learning::heartbeat`: a single
//! `OnceLock<reqwest::Client>` shared across the process so that 5 s polls
//! reuse one connection pool. Three URLs may be probed (default, plus the
//! two Mode A/B env vars) — they run in parallel via
//! `futures::future::join_all` so total latency is `max(per-probe)`.
//!
//! IO (env reads) is separated from logic. `resolve_ollama_urls` is a pure
//! function that's easy to unit-test without env mutation races. The
//! `probe_ollama_health(default_url)` caller is responsible for passing the
//! effective default URL — typically `state.config.load().ollama_url`, so
//! that the CLI `--ollama-url` override is honoured. Mode A/B URLs are
//! still read from env (no CLI flag exists for those).

use serde::Serialize;
use std::sync::OnceLock;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OllamaUrlStatus {
    pub url: String,
    pub role: &'static str, // "default" | "mode_a" | "mode_b"
    pub reachable: bool,
    pub version: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OllamaHealthReport {
    /// True iff every configured URL responded 2xx.
    pub overall_reachable: bool,
    /// True iff at least one configured URL responded 2xx.
    pub any_reachable: bool,
    pub urls: Vec<OllamaUrlStatus>,
    pub notes: Vec<String>,
}

/// Strip trailing slashes so `http://x/` and `http://x` dedup correctly.
/// The probe also strips trailing slashes before appending `/api/version`,
/// so both layers must agree on what counts as "same URL".
fn canonicalize(url: &str) -> String {
    url.trim_end_matches('/').to_string()
}

/// Pure URL-resolution logic. The default URL is always present (after
/// canonicalisation); Mode A/B URLs are appended when set, non-empty, and
/// not duplicates of an already-listed canonical URL.
pub fn resolve_ollama_urls(
    default: &str,
    mode_a: Option<&str>,
    mode_b: Option<&str>,
) -> Vec<(String, &'static str)> {
    let default_canon = canonicalize(default);
    let mut out: Vec<(String, &'static str)> = vec![(default_canon, "default")];
    if let Some(a) = mode_a {
        let a_canon = canonicalize(a);
        if !a_canon.is_empty() && !out.iter().any(|(u, _)| u == &a_canon) {
            out.push((a_canon, "mode_a"));
        }
    }
    if let Some(b) = mode_b {
        let b_canon = canonicalize(b);
        if !b_canon.is_empty() && !out.iter().any(|(u, _)| u == &b_canon) {
            out.push((b_canon, "mode_b"));
        }
    }
    out
}

/// Long-lived `reqwest::Client` shared by every Ollama health probe.
/// Mirrors `simulator-adapters-learning::heartbeat::shared_chroma_probe_client`.
fn shared_ollama_probe_client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(Duration::from_millis(500))
                .timeout(Duration::from_secs(2))
                .build()
                .ok()
        })
        .as_ref()
}

async fn probe_one(url: String, role: &'static str) -> OllamaUrlStatus {
    let Some(client) = shared_ollama_probe_client() else {
        return OllamaUrlStatus {
            url,
            role,
            reachable: false,
            version: None,
            error: Some("probe client unavailable".into()),
        };
    };
    let endpoint = format!("{}/api/version", url.trim_end_matches('/'));
    match client.get(&endpoint).send().await {
        Ok(resp) if resp.status().is_success() => {
            let version = resp
                .json::<serde_json::Value>()
                .await
                .ok()
                .and_then(|v| {
                    v.get("version")
                        .and_then(|x| x.as_str())
                        .map(|s| s.to_string())
                });
            OllamaUrlStatus {
                url,
                role,
                reachable: true,
                version,
                error: None,
            }
        }
        Ok(resp) => OllamaUrlStatus {
            url,
            role,
            reachable: false,
            version: None,
            error: Some(format!("HTTP {}", resp.status().as_u16())),
        },
        Err(e) => OllamaUrlStatus {
            url,
            role,
            reachable: false,
            version: None,
            error: Some(e.to_string()),
        },
    }
}

/// Probe every configured Ollama URL in parallel. Returns a populated
/// `OllamaHealthReport`; never panics or errors — unreachability is
/// reflected in the `reachable: false` / `error: Some(...)` fields.
///
/// `default_url` is the effective default Ollama instance: usually
/// `state.config.load().ollama_url` so the CLI `--ollama-url` override
/// is honoured. The Mode A/B URLs are still pulled from env vars.
pub async fn probe_ollama_health(default_url: &str) -> OllamaHealthReport {
    let mode_a = std::env::var("PS_AGENTIC_MODE_A_OLLAMA_URL").ok();
    let mode_b = std::env::var("PS_AGENTIC_MODE_B_OLLAMA_URL").ok();
    let configured = resolve_ollama_urls(default_url, mode_a.as_deref(), mode_b.as_deref());
    let urls: Vec<OllamaUrlStatus> =
        futures::future::join_all(configured.into_iter().map(|(u, r)| probe_one(u, r))).await;

    let overall_reachable = !urls.is_empty() && urls.iter().all(|u| u.reachable);
    let any_reachable = urls.iter().any(|u| u.reachable);
    let mut notes = Vec::new();
    if urls.is_empty() {
        notes.push("No Ollama URLs configured.".into());
    } else if !any_reachable {
        notes.push("All configured Ollama instances are unreachable.".into());
    } else if !overall_reachable {
        let down: Vec<&str> = urls
            .iter()
            .filter(|u| !u.reachable)
            .map(|u| u.role)
            .collect();
        notes.push(format!("Degraded: {} unreachable.", down.join(", ")));
    }
    OllamaHealthReport {
        overall_reachable,
        any_reachable,
        urls,
        notes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_default_only() {
        let urls = resolve_ollama_urls("http://localhost:11434", None, None);
        assert_eq!(urls, vec![("http://localhost:11434".into(), "default")]);
    }

    #[test]
    fn resolve_dedups_mode_a_equal_to_default() {
        let urls = resolve_ollama_urls(
            "http://localhost:11434",
            Some("http://localhost:11434"),
            None,
        );
        assert_eq!(urls.len(), 1, "mode_a duplicating default should be dropped");
    }

    #[test]
    fn resolve_includes_mode_b_when_distinct() {
        let urls = resolve_ollama_urls(
            "http://localhost:11434",
            None,
            Some("http://localhost:11435"),
        );
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[1], ("http://localhost:11435".into(), "mode_b"));
    }

    #[test]
    fn resolve_dedups_mode_b_when_equal_to_mode_a() {
        let urls = resolve_ollama_urls(
            "http://localhost:11434",
            Some("http://localhost:11435"),
            Some("http://localhost:11435"),
        );
        assert_eq!(
            urls.len(),
            2,
            "mode_b duplicating mode_a should be dropped"
        );
        assert_eq!(urls[1].1, "mode_a");
    }

    #[test]
    fn resolve_ignores_empty_strings() {
        let urls = resolve_ollama_urls("http://localhost:11434", Some(""), Some(""));
        assert_eq!(urls.len(), 1);
    }

    /// Operator typo: trailing slash on Mode A. Should still dedup against
    /// the default, since `probe_one` strips trailing slashes anyway.
    #[test]
    fn resolve_dedups_trailing_slash_variant() {
        let urls = resolve_ollama_urls(
            "http://localhost:11434",
            Some("http://localhost:11434/"),
            None,
        );
        assert_eq!(urls.len(), 1, "trailing-slash variant should dedup");
        assert_eq!(urls[0].0, "http://localhost:11434", "stored URL is canonical");
    }

    /// Trailing slash on the default URL — canonicalisation should still
    /// produce the trimmed form so downstream code never sees the slash.
    #[test]
    fn resolve_canonicalises_default_trailing_slash() {
        let urls = resolve_ollama_urls("http://localhost:11434/", None, None);
        assert_eq!(urls[0].0, "http://localhost:11434");
    }

    /// Probe against a port that refuses connections. Verifies the
    /// graceful-degradation contract: unreachable URLs return `reachable:
    /// false` with an `error` populated, not a panic. Bypasses
    /// `configured_ollama_urls` (which reads process env) to keep this test
    /// parallel-safe.
    #[tokio::test]
    async fn probe_one_reports_unreachable_for_refused_connection() {
        let status = probe_one("http://127.0.0.1:1".into(), "default").await;
        assert!(!status.reachable);
        assert!(status.error.is_some(), "error should be populated on connection refused");
        assert_eq!(status.role, "default");
        assert_eq!(status.url, "http://127.0.0.1:1");
        assert!(status.version.is_none());
    }

    /// Positive-path test via an in-process mock server (mirrors
    /// `heartbeat::probe_chroma_heartbeat_returns_true_for_2xx_and_false_for_5xx`).
    #[tokio::test]
    async fn probe_one_extracts_version_from_2xx_response() {
        use axum::routing::get;
        use axum::Router;
        use tokio::net::TcpListener;

        let app = Router::new().route(
            "/api/version",
            get(|| async { axum::Json(serde_json::json!({"version": "0.1.42"})) }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let status = probe_one(format!("http://{addr}"), "mode_a").await;
        assert!(status.reachable);
        assert_eq!(status.version.as_deref(), Some("0.1.42"));
        assert_eq!(status.role, "mode_a");
        assert!(status.error.is_none());
    }

    /// 5xx response → reachable: false with `HTTP 503` error string.
    #[tokio::test]
    async fn probe_one_treats_5xx_as_unreachable() {
        use axum::routing::get;
        use axum::Router;
        use tokio::net::TcpListener;

        let app = Router::new().route(
            "/api/version",
            get(|| async { (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down") }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let status = probe_one(format!("http://{addr}"), "default").await;
        assert!(!status.reachable);
        assert_eq!(status.error.as_deref(), Some("HTTP 503"));
    }

    // ── probe_ollama_health: report-assembly branches ──
    //
    // These read PS_AGENTIC_MODE_A/B_OLLAMA_URL, so serialize them.
    static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[tokio::test]
    async fn probe_ollama_health_reports_all_unreachable() {
        let _guard = ENV_MUTEX.lock().unwrap();
        unsafe {
            std::env::remove_var("PS_AGENTIC_MODE_A_OLLAMA_URL");
            std::env::remove_var("PS_AGENTIC_MODE_B_OLLAMA_URL");
        }
        let report = probe_ollama_health("http://127.0.0.1:1").await;
        assert!(!report.overall_reachable);
        assert!(!report.any_reachable);
        assert!(report.notes.iter().any(|n| n.contains("unreachable")));
    }

    #[tokio::test]
    async fn probe_ollama_health_reports_degraded_when_one_url_down() {
        use axum::routing::get;
        use axum::Router;
        use tokio::net::TcpListener;

        // A reachable default instance.
        let app = Router::new().route(
            "/api/version",
            get(|| async { axum::Json(serde_json::json!({"version": "1.2.3"})) }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let _guard = ENV_MUTEX.lock().unwrap();
        // Mode A points at a dead port → one reachable, one not → "Degraded".
        unsafe {
            std::env::set_var("PS_AGENTIC_MODE_A_OLLAMA_URL", "http://127.0.0.1:1");
            std::env::remove_var("PS_AGENTIC_MODE_B_OLLAMA_URL");
        }
        let report = probe_ollama_health(&format!("http://{addr}")).await;
        unsafe { std::env::remove_var("PS_AGENTIC_MODE_A_OLLAMA_URL") };

        assert!(report.any_reachable);
        assert!(!report.overall_reachable);
        assert!(
            report.notes.iter().any(|n| n.contains("Degraded")),
            "expected a Degraded note; got {:?}",
            report.notes
        );
    }
}

//! /api/v2/heartbeat probe for ChromaDB reachability.
//!
//! Moved from crates/app/src/web.rs in Task 4.3.

use std::sync::OnceLock;

/// Lazily-initialised `reqwest::Client` shared by every call to
/// `probe_chroma_heartbeat`. Built once per process so status polls reuse
/// one connection pool instead of churning a new one every 5 s. Returns
/// `None` (not a panic) on build failure — `reqwest::Client::builder()`
/// only fails on genuine platform-level TLS misconfiguration, and the
/// caller's existing "offline" path handles that gracefully.
fn shared_chroma_probe_client() -> Option<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .connect_timeout(std::time::Duration::from_millis(500))
                .timeout(std::time::Duration::from_secs(2))
                .build()
                .ok()
        })
        .as_ref()
}

/// Probe the ChromaDB `/api/v2/heartbeat` endpoint. Returns `true` if the
/// server is reachable and returns a 2xx response, `false` otherwise.
pub async fn probe_chroma_heartbeat(chroma_url: &str) -> bool {
    let Some(client) = shared_chroma_probe_client() else {
        return false;
    };
    let endpoint = format!("{}/api/v2/heartbeat", chroma_url.trim_end_matches('/'));
    matches!(client.get(&endpoint).send().await, Ok(resp) if resp.status().is_success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn probe_chroma_heartbeat_returns_true_for_2xx_and_false_for_5xx() {
        use axum::routing::get;
        use axum::Router;
        use tokio::net::TcpListener;

        // Spawn a tiny mock chroma server with a healthy /api/v2/heartbeat.
        let healthy = Router::new().route("/api/v2/heartbeat", get(|| async { "ok" }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, healthy).await;
        });
        let url = format!("http://{addr}");
        assert!(probe_chroma_heartbeat(&url).await);

        // Spawn a second mock that returns 503 → probe should report false.
        let sick = Router::new().route(
            "/api/v2/heartbeat",
            get(|| async {
                (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, sick).await;
        });
        let sick_url = format!("http://{addr}");
        assert!(!probe_chroma_heartbeat(&sick_url).await);
    }

    #[tokio::test]
    async fn probe_chroma_heartbeat_returns_false_when_server_unreachable() {
        // Hits the `.send().await` Err arm — port :1 won't accept connections.
        assert!(!probe_chroma_heartbeat("http://127.0.0.1:1").await);
    }
}

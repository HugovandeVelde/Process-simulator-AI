//! Composition root: builds the dependency graph (LLM client, Chroma store,
//! setup outcome) that AppState consumes. Keeps main.rs as a thin
//! orchestrator and gives integration tests a single place to wire up the
//! production composition for in-process testing.

use std::sync::Arc;

use simulator_adapters_learning::ChromaConfigSnapshot;
use simulator_adapters_llm::{LlmConfigSnapshot, LlmConfigSource, OllamaClient, OllamaDecisionPolicy};
use simulator_domain::engine_kind::SimulationEngineKind;
use simulator_domain::parameter_set::SelectionPolicy;
use simulator_domain::ports::learning::LearningStore;
use simulator_domain::ports::llm::LlmClient;
use simulator_domain::ports::{DecisionCache, DecisionPolicy};
use simulator_engines::{CachingDecisionPolicy, FallbackDecisionPolicy};

use crate::config::Config;

/// Everything AppState needs to be constructed in run_server.
///
/// `chroma_store_concrete` is the typed handle that CLI branches
/// (--migrate-learnings / --export-learnings) consume directly; `learning`
/// is the trait-erased view that run_server passes into AppState.
pub struct AppDependencies {
    pub llm: Arc<dyn LlmClient>,
    pub chroma_store_concrete: Option<Arc<simulator_adapters_learning::ChromaStore>>,
    pub learning: Option<Arc<dyn LearningStore>>,
    pub setup_outcome: simulator_adapters_learning::SetupOutcome,
    /// Phase G: the inner LLM decision chain (Caching(Ollama) or just Ollama).
    /// The FallbackDecisionPolicy wrapper is NOT included here; it is built
    /// per-request in `build_fallback_for_request` so the SelectionPolicy
    /// from the ParameterSet can be threaded in at request time.
    pub inner_decision_policy: Arc<dyn DecisionPolicy>,
    /// The raw Ollama decision policy WITHOUT the caching layer. Used when a
    /// request opts out of the decision cache (`agentic_cache_enabled: false`,
    /// surfaced as a settings-page toggle) so every decision is a real LLM
    /// call. When the cache is disabled server-side (`PS_AGENTIC_CACHE_DIR=off`)
    /// this is the same Arc as `inner_decision_policy` and the toggle is a no-op.
    pub uncached_decision_policy: Arc<dyn DecisionPolicy>,
}

/// Build the full dependency graph from a Config snapshot.
///
/// `llm` is constructed first because chroma setup needs to make an embedding
/// probe call. The Chroma adapter degrades gracefully if Chroma is
/// unreachable — the resulting `learning` field is `None`.
pub async fn build_dependencies(config: &Config) -> AppDependencies {
    let llm = build_startup_llm(config);
    let chroma_snapshot = chroma_snapshot_from_config(config);
    let (chroma_store, setup_outcome) =
        simulator_adapters_learning::setup(&chroma_snapshot, llm.as_ref()).await;
    let learning: Option<Arc<dyn LearningStore>> =
        chroma_store.clone().map(|s| s as Arc<dyn LearningStore>);
    // Phase G: build the INNER chain only (Caching(Ollama) or Ollama).
    // The FallbackDecisionPolicy wrapper is built per-request so the
    // SelectionPolicy from the ParameterSet can be threaded in at request time.
    // The raw Ollama policy is kept separately so a request can bypass the
    // cache layer (settings toggle) without rebuilding the chain or restarting.
    // Seed the agentic decision policy with the SAME resolved Ollama URL the
    // embedding client and health pill use (`config.ollama_url`, which already
    // honours the `--ollama-url` CLI flag > `OLLAMA_URL` env > default). Using
    // `from_env()` here would re-read `OLLAMA_URL` directly and ignore the CLI
    // flag, so a `--ollama-url` deployment would 100%-fall back while the pill
    // showed green.
    let uncached_decision_policy: Arc<dyn DecisionPolicy> = Arc::new(
        OllamaDecisionPolicy::from_env_with_default_url(config.ollama_url.clone()),
    );
    let inner_decision_policy: Arc<dyn DecisionPolicy> = {
        let ollama: Arc<dyn DecisionPolicy> = Arc::clone(&uncached_decision_policy);
        // The decision cache (Caching(Ollama)) is now ON BY DEFAULT. The agentic
        // engine makes one LLM call per task-start and per-task-completion; across
        // the many process instances (cases) in a run, those decisions repeat at
        // the same context buckets, so caching turns most of them into ~free hits
        // (the fingerprint is case-independent). This is the difference between a
        // run taking many minutes of serial LLM calls and completing quickly.
        //
        // Resolution: `PS_AGENTIC_CACHE_DIR` if set; else a default under the
        // user's home (`~/.process-simulator/agentic-decision-cache`), falling
        // back to the system temp dir. Set `PS_AGENTIC_CACHE_DIR=off` to disable
        // (e.g. if the LLM is non-deterministic on your hardware — see the
        // determinism precondition in the cache-quality harness).
        let cache_dir: Option<String> = match std::env::var("PS_AGENTIC_CACHE_DIR").ok() {
            Some(v) if matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "none" | "disabled") => {
                None
            }
            Some(v) if !v.trim().is_empty() => Some(v),
            _ => Some(default_agentic_cache_dir()),
        };
        match cache_dir {
            Some(dir) => match simulator_adapters_learning::FileDecisionCache::open(&dir) {
                Ok(cache) => {
                    eprintln!("[decision-cache] enabled at {dir}");
                    let cache_arc: Arc<dyn DecisionCache> = Arc::new(cache);
                    Arc::new(CachingDecisionPolicy::new(ollama, cache_arc))
                }
                Err(e) => {
                    eprintln!(
                        "[decision-cache] failed to open cache dir {dir:?}: {e} — running without cache"
                    );
                    ollama
                }
            },
            None => {
                eprintln!("[decision-cache] disabled (PS_AGENTIC_CACHE_DIR=off)");
                ollama
            }
        }
    };

    AppDependencies {
        llm,
        chroma_store_concrete: chroma_store,
        learning,
        setup_outcome,
        inner_decision_policy,
        uncached_decision_policy,
    }
}

/// Default on-disk location for the agentic decision cache when
/// `PS_AGENTIC_CACHE_DIR` is unset. Prefers `~/.process-simulator/
/// agentic-decision-cache` (matching the project's other state under
/// `~/.process-simulator`); falls back to the system temp dir if the home
/// directory cannot be determined.
fn default_agentic_cache_dir() -> String {
    let base = std::env::var("HOME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .map(|h| format!("{h}/.process-simulator"))
        .unwrap_or_else(|| {
            std::env::temp_dir()
                .join("process-simulator")
                .to_string_lossy()
                .into_owned()
        });
    format!("{base}/agentic-decision-cache")
}

/// Build a `ChromaConfigSnapshot` from the app `Config`. Collection names
/// are derived here — the adapter consumes the computed names rather than
/// re-deriving them internally.
pub(crate) fn chroma_snapshot_from_config(config: &Config) -> ChromaConfigSnapshot {
    ChromaConfigSnapshot {
        url: config.chroma_url.clone(),
        embedding_model: config.embedding_model.clone(),
        events_collection: config
            .chroma_events_collection_name()
            .unwrap_or_default(),
        preferences_collection: config
            .chroma_preferences_collection_name()
            .unwrap_or_default(),
        embedding_dim: config.embedding_dim,
    }
}

/// Build a startup-only LLM client used for the embedding probe during
/// `simulator_adapters_learning::setup` and for CLI migrate/export. The web
/// server builds its own client with an `ArcSwap<Config>` source so runtime
/// model changes take effect without restart.
fn build_startup_llm(config: &Config) -> Arc<dyn LlmClient> {
    struct StaticLlmConfigSource(LlmConfigSnapshot);

    impl LlmConfigSource for StaticLlmConfigSource {
        fn snapshot(&self) -> LlmConfigSnapshot {
            self.0.clone()
        }
    }

    let snap = LlmConfigSnapshot {
        url: config.ollama_url.clone(),
        model: config.model.clone(),
        embedding_model: config.embedding_model.clone(),
        embedding_dim: config.embedding_dim,
    };
    Arc::new(OllamaClient::new(Arc::new(StaticLlmConfigSource(snap))))
}

/// Phase G: build a request-scoped FallbackDecisionPolicy wrapping the global
/// inner LLM chain. Resolves the SelectionPolicy from the ParameterSet,
/// demoting RoundRobin → Random for the agentic engine because the policy Arc
/// is shared across parallel runs, making a mutable RR counter non-deterministic.
pub fn build_fallback_for_request(
    inner: Arc<dyn DecisionPolicy>,
    requested: Option<SelectionPolicy>,
    engine_kind: SimulationEngineKind,
) -> Arc<dyn DecisionPolicy> {
    let (effective, demoted_from) = resolve_fallback_policy(requested, engine_kind);
    Arc::new(FallbackDecisionPolicy::new_with_demotion(inner, effective, demoted_from))
}

/// Phase G: pure resolver for the effective SelectionPolicy and optional
/// demotion record. Extracted so tests can verify the decision logic without
/// needing to downcast `Arc<dyn DecisionPolicy>`.
///
/// Returns `(effective_policy, demoted_from)`.
pub(crate) fn resolve_fallback_policy(
    requested: Option<SelectionPolicy>,
    engine_kind: SimulationEngineKind,
) -> (SelectionPolicy, Option<SelectionPolicy>) {
    let requested = requested.unwrap_or_default();
    match (engine_kind, requested) {
        (SimulationEngineKind::Agentic, SelectionPolicy::RoundRobin) => {
            eprintln!(
                "[fallback-policy] RoundRobin not safe for agentic parallel fallback; using Random"
            );
            (SelectionPolicy::Random, Some(SelectionPolicy::RoundRobin))
        }
        (_, p) => (p, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -------------------------------------------------------------------------
    // Phase G: resolve_fallback_policy demotion tests
    // -------------------------------------------------------------------------

    /// Five cases for the pure resolver:
    ///
    /// 1. None + DES        → (LeastLoaded, None)
    /// 2. None + Agentic    → (LeastLoaded, None)
    /// 3. RoundRobin + DES  → (RoundRobin, None)
    /// 4. RoundRobin + Ag.  → (Random, Some(RoundRobin))
    /// 5. Random + Agentic  → (Random, None)
    #[test]
    fn build_fallback_for_request_demotes_only_for_agentic() {
        use SimulationEngineKind::{Agentic, Des};

        let cases: &[(Option<SelectionPolicy>, SimulationEngineKind, SelectionPolicy, Option<SelectionPolicy>)] = &[
            (None,                               Des,     SelectionPolicy::LeastLoaded, None),
            (None,                               Agentic, SelectionPolicy::LeastLoaded, None),
            (Some(SelectionPolicy::RoundRobin),  Des,     SelectionPolicy::RoundRobin,  None),
            (Some(SelectionPolicy::RoundRobin),  Agentic, SelectionPolicy::Random,      Some(SelectionPolicy::RoundRobin)),
            (Some(SelectionPolicy::Random),      Agentic, SelectionPolicy::Random,      None),
        ];

        for (i, (requested, engine, expected_policy, expected_demotion)) in cases.iter().enumerate() {
            let (eff, dem) = resolve_fallback_policy(*requested, *engine);
            assert_eq!(eff, *expected_policy, "case {i}: effective policy mismatch");
            assert_eq!(dem, *expected_demotion, "case {i}: demoted_from mismatch");
        }
    }

    // Pin the collection-name prefixes explicitly in tests. `Config::from_env`
    // reads PS_CHROMA_EVENT_COLLECTION_PREFIX / PS_CHROMA_PREFERENCE_COLLECTION_PREFIX
    // from the environment, which would make the derived-name assertions
    // env-dependent (and silently fail on any developer who sets those vars
    // for a side project). The collection-name suffix logic is what we're
    // exercising, so pinning the prefix removes the only env-dependent input.
    #[test]
    fn chroma_snapshot_derives_collection_names_from_config() {
        let config = Config {
            chroma_url: "http://localhost:8080".to_string(),
            embedding_model: Some("qwen3-embedding:4b".to_string()),
            chroma_event_collection_prefix: "simulator-learning-events".to_string(),
            chroma_preference_collection_prefix: "simulator-learning-preferences".to_string(),
            ..Config::from_env()
        };
        let snapshot = chroma_snapshot_from_config(&config);
        assert_eq!(snapshot.url, "http://localhost:8080");
        assert_eq!(snapshot.embedding_model.as_deref(), Some("qwen3-embedding:4b"));
        assert_eq!(
            snapshot.events_collection,
            "simulator-learning-events-qwen3-embedding-4b"
        );
        assert_eq!(
            snapshot.preferences_collection,
            "simulator-learning-preferences-qwen3-embedding-4b"
        );
    }

    #[test]
    fn chroma_snapshot_has_empty_collection_names_when_no_embedding_model() {
        let config = Config {
            chroma_url: "http://localhost:8080".to_string(),
            embedding_model: None,
            chroma_event_collection_prefix: "simulator-learning-events".to_string(),
            chroma_preference_collection_prefix: "simulator-learning-preferences".to_string(),
            ..Config::from_env()
        };
        let snapshot = chroma_snapshot_from_config(&config);
        assert!(snapshot.events_collection.is_empty());
        assert!(snapshot.preferences_collection.is_empty());
    }

    // -------------------------------------------------------------------------
    // default_agentic_cache_dir + build_dependencies degradation
    // -------------------------------------------------------------------------
    //
    // These tests mutate HOME / PS_AGENTIC_CACHE_DIR. Serialize them behind one
    // mutex so the parallel harness can't race on shared process env. (Distinct
    // from config.rs's mutex: those touch different vars, so no cross-file lock
    // is needed.)
    static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn with_env_var(key: &str, value: Option<&str>, body: impl FnOnce()) {
        let prev = std::env::var(key).ok();
        match value {
            Some(v) => unsafe { std::env::set_var(key, v) },
            None => unsafe { std::env::remove_var(key) },
        }
        body();
        match prev {
            Some(v) => unsafe { std::env::set_var(key, v) },
            None => unsafe { std::env::remove_var(key) },
        }
    }

    #[test]
    fn default_cache_dir_uses_home_when_set() {
        let _guard = ENV_MUTEX.lock().unwrap();
        with_env_var("HOME", Some("/home/tester"), || {
            assert_eq!(
                default_agentic_cache_dir(),
                "/home/tester/.process-simulator/agentic-decision-cache"
            );
        });
    }

    #[test]
    fn default_cache_dir_falls_back_to_temp_without_home() {
        let _guard = ENV_MUTEX.lock().unwrap();
        with_env_var("HOME", None, || {
            let dir = default_agentic_cache_dir();
            // Falls back under the system temp dir, never under a home path.
            assert!(dir.contains("process-simulator"));
            assert!(dir.ends_with("agentic-decision-cache"));
        });
        // Also exercise the empty-HOME branch (filter rejects "").
        with_env_var("HOME", Some("   "), || {
            assert!(default_agentic_cache_dir().contains("process-simulator"));
        });
    }

    /// A Config whose Chroma + Ollama URLs point at a dead local port so
    /// `setup` fails fast at the heartbeat (connection refused) and the
    /// dependency graph degrades gracefully — no live service is touched.
    fn dead_config() -> Config {
        Config {
            ollama_url: "http://127.0.0.1:1".to_string(),
            chroma_url: "http://127.0.0.1:1".to_string(),
            embedding_model: Some("qwen3-embedding:4b".to_string()),
            chroma_event_collection_prefix: "ev".to_string(),
            chroma_preference_collection_prefix: "pref".to_string(),
            ..Config::from_env()
        }
    }

    fn unique_tmp_cache_dir() -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .join(format!("ps-comp-test-{}-{nanos}", std::process::id()))
            .to_string_lossy()
            .into_owned()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn build_dependencies_degrades_without_chroma_and_builds_cache() {
        let _guard = ENV_MUTEX.lock().unwrap();
        let cache_dir = unique_tmp_cache_dir();
        // Set inside the lock and run the async body, then clean up. (Can't use
        // the with_env_var closure helper here because the body is async.)
        unsafe { std::env::set_var("PS_AGENTIC_CACHE_DIR", &cache_dir) };
        let deps = build_dependencies(&dead_config()).await;
        unsafe { std::env::remove_var("PS_AGENTIC_CACHE_DIR") };

        // Chroma unreachable → learning store disabled, but the rest is built.
        assert!(deps.learning.is_none());
        assert!(deps.chroma_store_concrete.is_none());
        assert!(!deps.setup_outcome.heartbeat_ok);
        // The cache directory was created on the "open Ok" arm.
        assert!(std::path::Path::new(&cache_dir).exists());
        let _ = std::fs::remove_dir_all(&cache_dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn build_dependencies_falls_back_when_cache_dir_unopenable() {
        let _guard = ENV_MUTEX.lock().unwrap();
        // Create a regular file, then point the cache dir at a path UNDER it.
        // `create_dir_all` can't make a directory beneath a file → open() errors,
        // exercising the "failed to open cache dir" fallback arm.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let blocker = std::env::temp_dir().join(format!("ps-comp-blocker-{nanos}"));
        std::fs::write(&blocker, b"x").unwrap();
        let bad_cache_dir = blocker.join("cache").to_string_lossy().into_owned();

        unsafe { std::env::set_var("PS_AGENTIC_CACHE_DIR", &bad_cache_dir) };
        let deps = build_dependencies(&dead_config()).await;
        unsafe { std::env::remove_var("PS_AGENTIC_CACHE_DIR") };
        let _ = std::fs::remove_file(&blocker);

        // Degrades to a plain (uncached) inner policy — still usable.
        assert!(deps.learning.is_none());
        let _ = deps.inner_decision_policy;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn build_dependencies_uses_default_cache_dir_when_env_unset() {
        let _guard = ENV_MUTEX.lock().unwrap();
        // Unset PS_AGENTIC_CACHE_DIR but redirect HOME to a temp dir so the
        // `_ => default_agentic_cache_dir()` arm computes an isolated path
        // (never touching the real ~/.process-simulator).
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let fake_home = std::env::temp_dir().join(format!("ps-comp-home-{nanos}"));
        std::fs::create_dir_all(&fake_home).unwrap();
        let prev_home = std::env::var("HOME").ok();

        unsafe {
            std::env::remove_var("PS_AGENTIC_CACHE_DIR");
            std::env::set_var("HOME", &fake_home);
        }
        let deps = build_dependencies(&dead_config()).await;
        unsafe {
            match &prev_home {
                Some(h) => std::env::set_var("HOME", h),
                None => std::env::remove_var("HOME"),
            }
        }

        assert!(deps.learning.is_none());
        // Default arm builds the cache under <fake_home>/.process-simulator/...
        let expected = fake_home.join(".process-simulator").join("agentic-decision-cache");
        assert!(expected.exists(), "default cache dir should have been created");
        let _ = std::fs::remove_dir_all(&fake_home);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn build_dependencies_honors_cache_off() {
        let _guard = ENV_MUTEX.lock().unwrap();
        unsafe { std::env::set_var("PS_AGENTIC_CACHE_DIR", "off") };
        let deps = build_dependencies(&dead_config()).await;
        unsafe { std::env::remove_var("PS_AGENTIC_CACHE_DIR") };

        // Cache disabled arm: still produces a usable inner policy (plain Ollama).
        assert!(deps.learning.is_none());
        // Arc<dyn DecisionPolicy> is always present regardless of cache state.
        let _ = deps.inner_decision_policy;
    }
}

use std::env;

use simulator_domain::sim_io::SchedulingMode;
use simulator_domain::ports::SimulationEngineKind;
use simulator_domain::EMBEDDING_DIMENSIONS;

// `EMBEDDING_DIMENSIONS` (from domain) is the default embedding dimension and
// single source of truth for the Chroma schema. `Config.embedding_dim` holds
// the runtime-overridable value, defaulting to this constant.

/// Hard bounds for `embedding_dim`. Below 32 retrieval quality collapses; above
/// 4096 exceeds any embedding model this project targets. Out-of-range values
/// from env / API are clamped to this range.
pub const MIN_EMBEDDING_DIM: usize = 32;
pub const MAX_EMBEDDING_DIM: usize = 4096;

/// Runtime configuration for the simulator.
/// Precedence: CLI flag > environment variable > built-in default.
#[derive(Debug, Clone)]
pub struct Config {
    /// Base URL of the running Ollama instance, e.g. `http://localhost:11434`.
    pub ollama_url: String,
    /// Ollama inference model tag to use, e.g. `qwen3:14b`.
    pub model: String,
    /// Ollama embedding model tag, e.g. `qwen3-embedding:4b`. Optional — when
    /// `None`, Chroma-backed semantic retrieval is disabled.
    pub embedding_model: Option<String>,
    /// Target dimension embeddings are truncated to and ChromaDB collections
    /// are created with. Defaults to `EMBEDDING_DIMENSIONS` (1024). Lower it to
    /// use a smaller embedding model whose native output is below 1024 dims.
    /// Changing it at runtime rebuilds the learning store. Clamped to
    /// `[MIN_EMBEDDING_DIM, MAX_EMBEDDING_DIM]`.
    pub embedding_dim: usize,
    /// Scheduling strategy for Monte Carlo runs.
    pub scheduling_mode: SchedulingMode,
    /// Base URL of the ChromaDB instance, e.g. `http://localhost:8080`.
    pub chroma_url: String,
    /// Prefix used to build the Chroma collection name for raw learning events.
    /// The embedding model is appended as a sanitized suffix at startup.
    pub chroma_event_collection_prefix: String,
    /// Prefix used to build the Chroma collection name for preference records.
    pub chroma_preference_collection_prefix: String,
    /// Recency half-life (days) used in the preference scoring formula.
    pub learning_recency_half_life_days: f64,
    /// Default simulation engine. Can be overridden per-request via the
    /// `engine` field of `SimulateRequestV2`. Loaded from `PS_SIM_ENGINE`.
    pub sim_engine: SimulationEngineKind,
}

impl Config {
    /// Build a `Config` from environment variables (or built-in defaults).
    pub fn from_env() -> Self {
        let scheduling_mode = env::var("PS_SCHEDULING_MODE")
            .ok()
            .and_then(|raw| match raw.parse::<SchedulingMode>() {
                Ok(mode) => Some(mode),
                Err(e) => {
                    eprintln!("[config] WARNING: {e} — falling back to resource-aware");
                    None
                }
            })
            .unwrap_or_default();

        let half_life = env::var("PS_LEARNING_RECENCY_HALF_LIFE_DAYS")
            .ok()
            .and_then(|raw| raw.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(30.0);

        let embedding_dim = env::var("PS_EMBEDDING_DIM")
            .ok()
            .and_then(|raw| match raw.trim().parse::<usize>() {
                Ok(v) => Some(v),
                Err(_) => {
                    eprintln!(
                        "[config] WARNING: PS_EMBEDDING_DIM='{raw}' is not a positive integer — using default {EMBEDDING_DIMENSIONS}"
                    );
                    None
                }
            })
            .map(Self::clamp_embedding_dim)
            .unwrap_or(EMBEDDING_DIMENSIONS);

        let sim_engine = env::var("PS_SIM_ENGINE")
            .ok()
            .map(|raw| {
                let kind = SimulationEngineKind::from_str(&raw);
                // Once-per-startup warnings. Centralised here (rather than in
                // SimulationEngineKind::from_str) so the parser stays pure and
                // the env-var path is the only place that emits stderr.
                let normalised = raw.trim().to_ascii_lowercase();
                if normalised == "abs" {
                    eprintln!(
                        "[config] WARNING: PS_SIM_ENGINE=\"abs\" is deprecated; using \"agentic\". Update PS_SIM_ENGINE or your config."
                    );
                } else if normalised != "des" && normalised != "agentic" {
                    eprintln!(
                        "[config] WARNING: unknown PS_SIM_ENGINE '{raw}' — falling back to des"
                    );
                }
                kind
            })
            .unwrap_or_default();

        Config {
            ollama_url: env::var("OLLAMA_URL")
                .unwrap_or_else(|_| "http://localhost:11434".to_string()),
            model: env::var("OLLAMA_MODEL").unwrap_or_else(|_| "gemma4:e4b".to_string()),
            embedding_model: Some(
                env::var("OLLAMA_EMBEDDING_MODEL")
                    .unwrap_or_else(|_| "qwen3-embedding:4b".to_string()),
            ),
            embedding_dim,
            scheduling_mode,
            chroma_url: env::var("CHROMA_URL")
                .unwrap_or_else(|_| "http://localhost:8080".to_string()),
            chroma_event_collection_prefix: env::var("PS_CHROMA_EVENT_COLLECTION_PREFIX")
                .unwrap_or_else(|_| "simulator-learning-events".to_string()),
            chroma_preference_collection_prefix: env::var("PS_CHROMA_PREFERENCE_COLLECTION_PREFIX")
                .unwrap_or_else(|_| "simulator-learning-preferences".to_string()),
            learning_recency_half_life_days: half_life,
            sim_engine,
        }
    }

    /// Override the Ollama URL if the caller supplied one.
    pub fn with_url(mut self, url: Option<String>) -> Self {
        if let Some(u) = url {
            self.ollama_url = u;
        }
        self
    }

    /// Override the model if the caller supplied one.
    pub fn with_model(mut self, model: Option<String>) -> Self {
        if let Some(m) = model {
            self.model = m;
        }
        self
    }

    /// Override the embedding model if the caller supplied one.
    pub fn with_embedding_model(mut self, model: Option<String>) -> Self {
        if model.is_some() {
            self.embedding_model = model;
        }
        self
    }

    /// Clamp a requested embedding dimension into the supported range.
    pub fn clamp_embedding_dim(dim: usize) -> usize {
        dim.clamp(MIN_EMBEDDING_DIM, MAX_EMBEDDING_DIM)
    }

    /// Override the embedding dimension if the caller supplied one. The value is
    /// clamped to `[MIN_EMBEDDING_DIM, MAX_EMBEDDING_DIM]`.
    pub fn with_embedding_dim(mut self, dim: Option<usize>) -> Self {
        if let Some(d) = dim {
            self.embedding_dim = Self::clamp_embedding_dim(d);
        }
        self
    }

    /// Override the ChromaDB URL if the caller supplied one.
    pub fn with_chroma_url(mut self, url: Option<String>) -> Self {
        if let Some(u) = url {
            self.chroma_url = u;
        }
        self
    }

    /// Override the scheduling mode if the caller supplied one.
    pub fn with_scheduling_mode(mut self, mode: Option<SchedulingMode>) -> Self {
        if let Some(m) = mode {
            self.scheduling_mode = m;
        }
        self
    }

    /// Full chat endpoint.
    pub fn chat_endpoint(&self) -> String {
        format!("{}/api/chat", self.ollama_url.trim_end_matches('/'))
    }

    /// Full tags endpoint for listing installed Ollama models.
    pub fn tags_endpoint(&self) -> String {
        format!("{}/api/tags", self.ollama_url.trim_end_matches('/'))
    }

    /// Full show endpoint for querying model capabilities.
    pub fn show_endpoint(&self) -> String {
        format!("{}/api/show", self.ollama_url.trim_end_matches('/'))
    }

    /// Full embed endpoint for Ollama `/api/embed`.
    pub fn embed_endpoint(&self) -> String {
        format!("{}/api/embed", self.ollama_url.trim_end_matches('/'))
    }

    /// Sanitize an embedding-model name for use as a Chroma collection suffix.
    /// Lowercases and replaces any character outside `[a-z0-9._-]` with `-`.
    pub fn sanitize_model_suffix(model: &str) -> String {
        let lower = model.to_ascii_lowercase();
        let mut out = String::with_capacity(lower.len());
        for ch in lower.chars() {
            if ch.is_ascii_alphanumeric() || ch == '.' || ch == '_' || ch == '-' {
                out.push(ch);
            } else {
                out.push('-');
            }
        }
        out
    }

    /// Full Chroma collection name for raw learning events, or `None` when no
    /// embedding model is configured.
    pub fn chroma_events_collection_name(&self) -> Option<String> {
        let suffix = Self::sanitize_model_suffix(self.embedding_model.as_deref()?);
        Some(format!("{}-{suffix}", self.chroma_event_collection_prefix))
    }

    /// Full Chroma collection name for aggregated preference records.
    pub fn chroma_preferences_collection_name(&self) -> Option<String> {
        let suffix = Self::sanitize_model_suffix(self.embedding_model.as_deref()?);
        Some(format!("{}-{suffix}", self.chroma_preference_collection_prefix))
    }
}

#[cfg(test)]
mod tests {
    use super::Config;
    use simulator_domain::EMBEDDING_DIMENSIONS;

    #[test]
    fn endpoints_trim_trailing_slash() {
        let config = Config::from_env();
        let config = Config {
            ollama_url: "http://localhost:11434/".to_string(),
            ..config
        };

        assert_eq!(config.chat_endpoint(), "http://localhost:11434/api/chat");
        assert_eq!(config.tags_endpoint(), "http://localhost:11434/api/tags");
        assert_eq!(config.show_endpoint(), "http://localhost:11434/api/show");
        assert_eq!(config.embed_endpoint(), "http://localhost:11434/api/embed");
    }

    #[test]
    fn sanitize_model_suffix_lowercases_and_replaces_specials() {
        assert_eq!(
            Config::sanitize_model_suffix("qwen3-embedding:4b"),
            "qwen3-embedding-4b"
        );
        assert_eq!(
            Config::sanitize_model_suffix("Qwen3-Embedding:0.6B"),
            "qwen3-embedding-0.6b"
        );
        assert_eq!(
            Config::sanitize_model_suffix("weird/model name"),
            "weird-model-name"
        );
    }

    #[test]
    fn collection_names_combine_prefix_and_sanitized_model() {
        let config = Config {
            embedding_model: Some("qwen3-embedding:4b".to_string()),
            ..Config::from_env()
        };

        assert_eq!(
            config.chroma_events_collection_name().as_deref(),
            Some("simulator-learning-events-qwen3-embedding-4b")
        );
        assert_eq!(
            config.chroma_preferences_collection_name().as_deref(),
            Some("simulator-learning-preferences-qwen3-embedding-4b")
        );
    }

    #[test]
    fn collection_names_none_when_embedding_model_unset() {
        let config = Config {
            embedding_model: None,
            ..Config::from_env()
        };
        assert!(config.chroma_events_collection_name().is_none());
        assert!(config.chroma_preferences_collection_name().is_none());
    }

    #[test]
    fn embedding_dimension_constant_is_1024() {
        assert_eq!(EMBEDDING_DIMENSIONS, 1024);
    }

    // ─────────────────── builder overrides (pure) ───────────────────

    #[test]
    fn with_url_overrides_only_when_some() {
        let base = Config::from_env();
        let original = base.ollama_url.clone();
        let set = base.clone().with_url(Some("http://example:9".into()));
        assert_eq!(set.ollama_url, "http://example:9");
        // None leaves the value untouched.
        let unchanged = base.with_url(None);
        assert_eq!(unchanged.ollama_url, original);
    }

    #[test]
    fn with_model_overrides_only_when_some() {
        let base = Config::from_env();
        let original = base.model.clone();
        assert_eq!(
            base.clone().with_model(Some("llama9".into())).model,
            "llama9"
        );
        assert_eq!(base.with_model(None).model, original);
    }

    #[test]
    fn with_embedding_model_overrides_only_when_some() {
        let base = Config {
            embedding_model: Some("orig".into()),
            ..Config::from_env()
        };
        assert_eq!(
            base.clone()
                .with_embedding_model(Some("new-embed".into()))
                .embedding_model
                .as_deref(),
            Some("new-embed")
        );
        // None is a no-op (does NOT clear the existing model).
        assert_eq!(
            base.with_embedding_model(None).embedding_model.as_deref(),
            Some("orig")
        );
    }

    #[test]
    fn with_chroma_url_overrides_only_when_some() {
        let base = Config::from_env();
        let original = base.chroma_url.clone();
        assert_eq!(
            base.clone().with_chroma_url(Some("http://c:1".into())).chroma_url,
            "http://c:1"
        );
        assert_eq!(base.with_chroma_url(None).chroma_url, original);
    }

    #[test]
    fn with_scheduling_mode_overrides_only_when_some() {
        use simulator_domain::sim_io::SchedulingMode;
        let base = Config::from_env();
        let original = base.scheduling_mode;
        let set = base
            .clone()
            .with_scheduling_mode(Some(SchedulingMode::Legacy));
        assert_eq!(set.scheduling_mode, SchedulingMode::Legacy);
        // None leaves it as the default.
        assert_eq!(base.with_scheduling_mode(None).scheduling_mode, original);
    }

    // ─────────────────── from_env env-var branches ───────────────────
    //
    // from_env reads many process env vars; serialize all env-mutating tests
    // behind one mutex so the parallel test harness can't race on shared state.
    static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Run `body` with `key` set to `value` (or removed when `None`), restoring
    /// the previous value afterward. Caller must already hold `ENV_MUTEX`.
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
    fn from_env_invalid_scheduling_mode_falls_back_to_default() {
        use simulator_domain::sim_io::SchedulingMode;
        let _guard = ENV_MUTEX.lock().unwrap();
        with_env_var("PS_SCHEDULING_MODE", Some("not-a-mode"), || {
            let config = Config::from_env();
            assert_eq!(config.scheduling_mode, SchedulingMode::default());
        });
    }

    #[test]
    fn from_env_half_life_rejects_non_positive_and_non_finite() {
        let _guard = ENV_MUTEX.lock().unwrap();
        // Negative → rejected → default 30.0
        with_env_var("PS_LEARNING_RECENCY_HALF_LIFE_DAYS", Some("-1"), || {
            assert_eq!(Config::from_env().learning_recency_half_life_days, 30.0);
        });
        // Unparseable → default 30.0
        with_env_var("PS_LEARNING_RECENCY_HALF_LIFE_DAYS", Some("abc"), || {
            assert_eq!(Config::from_env().learning_recency_half_life_days, 30.0);
        });
        // Valid positive → honored
        with_env_var("PS_LEARNING_RECENCY_HALF_LIFE_DAYS", Some("7.5"), || {
            assert_eq!(Config::from_env().learning_recency_half_life_days, 7.5);
        });
    }

    #[test]
    fn from_env_sim_engine_parses_known_and_falls_back_on_unknown() {
        use simulator_domain::ports::SimulationEngineKind;
        let _guard = ENV_MUTEX.lock().unwrap();

        with_env_var("PS_SIM_ENGINE", Some("agentic"), || {
            assert_eq!(Config::from_env().sim_engine, SimulationEngineKind::Agentic);
        });
        // "abs" is deprecated → coerced to Agentic (with a stderr warning).
        with_env_var("PS_SIM_ENGINE", Some("abs"), || {
            assert_eq!(Config::from_env().sim_engine, SimulationEngineKind::Agentic);
        });
        // Unknown → falls back to the parser's default.
        with_env_var("PS_SIM_ENGINE", Some("bogus"), || {
            assert_eq!(
                Config::from_env().sim_engine,
                SimulationEngineKind::default()
            );
        });
        // Unset → default.
        with_env_var("PS_SIM_ENGINE", None, || {
            assert_eq!(
                Config::from_env().sim_engine,
                SimulationEngineKind::default()
            );
        });
    }
}

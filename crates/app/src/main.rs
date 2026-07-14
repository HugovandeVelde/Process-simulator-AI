// Both binary and library targets compile the same module tree; per-target
// dead-code analysis flags items only used by the OTHER target. The binary
// has its own `mod foo;` declarations and runs its own dead-code pass, which
// produces noise on items that the lib re-exports for integration tests but
// the binary never calls. Suppress at the bin root; the lib also suppresses
// at its root (src/lib.rs).
#![allow(dead_code)]

mod analyser;
mod api_types;
mod config;
mod composition;
mod param_agents;
mod parser;
mod web;

use anyhow::Result;
use clap::Parser;

use config::Config;
use simulator_domain::sim_io::SchedulingMode;

fn parse_scheduling_mode(s: &str) -> Result<SchedulingMode, String> {
    s.parse()
}

/// AI-powered business process simulator.
///
/// Starts the web UI server. Open http://localhost:<port> in your browser,
/// upload a process report, and use the interface to set parameters, run the
/// AI parameter agent, and stream simulation results.
#[derive(Parser, Debug)]
#[command(name = "process-simulator", version, author, about, long_about = None)]
struct Cli {
    /// TCP port to listen on.
    #[arg(short = 'p', long, default_value_t = 3001)]
    port: u16,

    /// Override the Ollama model (also overrides OLLAMA_MODEL env var).
    #[arg(short = 'm', long)]
    model: Option<String>,

    /// Override the Ollama base URL (also overrides OLLAMA_URL env var).
    #[arg(short = 'u', long = "ollama-url")]
    ollama_url: Option<String>,

    /// Override the Ollama embedding model (also overrides OLLAMA_EMBEDDING_MODEL env var).
    #[arg(long = "embedding-model")]
    embedding_model: Option<String>,

    /// Override the embedding dimension (also overrides PS_EMBEDDING_DIM env var).
    /// Clamped to [32, 4096]. Lower it to use a smaller embedding model.
    #[arg(long = "embedding-dim")]
    embedding_dim: Option<usize>,

    /// Scheduling strategy: "resource-aware" (default) or "legacy".
    #[arg(short = 's', long = "scheduling-mode", value_parser = parse_scheduling_mode)]
    scheduling_mode: Option<SchedulingMode>,

    /// Override the ChromaDB base URL (also overrides CHROMA_URL env var).
    #[arg(long = "chroma-url")]
    chroma_url: Option<String>,

    /// Migrate learnings from `~/.process-simulator/learnings.json` into Chroma
    /// and exit.
    #[arg(long = "migrate-learnings", default_value_t = false)]
    migrate_learnings: bool,

    /// Export all raw events from Chroma to a timestamped JSON backup and exit.
    /// Mutually exclusive with `--migrate-learnings`: passing both is
    /// rejected at parse time by clap.
    #[arg(
        long = "export-learnings",
        default_value_t = false,
        conflicts_with = "migrate_learnings"
    )]
    export_learnings: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    let config = Config::from_env()
        .with_url(cli.ollama_url)
        .with_model(cli.model)
        .with_embedding_model(cli.embedding_model)
        .with_embedding_dim(cli.embedding_dim)
        .with_scheduling_mode(cli.scheduling_mode)
        .with_chroma_url(cli.chroma_url);

    println!("Process Simulator  ·  http://localhost:{}", cli.port);
    println!("  Model:   {}", config.model);
    println!("  Ollama:  {}", config.ollama_url);
    println!(
        "  Embedding model: {}",
        config.embedding_model.as_deref().unwrap_or("<none>")
    );
    println!("  Scheduling: {}", config.scheduling_mode);
    println!("  ChromaDB: {}", config.chroma_url);
    println!();

    let deps = composition::build_dependencies(&config).await;
    print_setup_outcome(&deps.setup_outcome);
    println!();

    if cli.export_learnings {
        let Some(store) = deps.chroma_store_concrete.clone() else {
            eprintln!("[export] Chroma store is unavailable — cannot export.");
            std::process::exit(1);
        };
        simulator_adapters_learning::export_events_to_json(&store).await?;
        return Ok(());
    }

    if cli.migrate_learnings {
        let Some(store) = deps.chroma_store_concrete.clone() else {
            eprintln!("[migrate] Chroma store is unavailable — cannot migrate.");
            std::process::exit(1);
        };
        simulator_adapters_learning::migrate_json_to_chroma(&store, deps.llm.as_ref()).await?;
        return Ok(());
    }

    web::run_server(
        config,
        cli.port,
        deps.learning,
        deps.inner_decision_policy.clone(),
        deps.uncached_decision_policy.clone(),
        deps.setup_outcome,
    )
    .await?;

    Ok(())
}

fn print_setup_outcome(outcome: &simulator_adapters_learning::SetupOutcome) {
    let status = if outcome.collections_ready && outcome.diagnostics_probe_ok {
        "ready"
    } else if outcome.heartbeat_ok {
        "degraded"
    } else {
        "unavailable"
    };
    println!("  ChromaDB status: {status}");
    println!(
        "    heartbeat={} embedding_probe={} diagnostics_probe={} collections_ready={}",
        outcome.heartbeat_ok,
        outcome.embedding_probe_ok,
        outcome.diagnostics_probe_ok,
        outcome.collections_ready
    );
    if let Some(dim) = outcome.embedding_native_dim {
        println!(
            "    embedding dims: native={} target={}",
            dim, outcome.embedding_target_dim
        );
    }
    if let (Some(events), Some(prefs)) = (
        outcome.events_collection.as_ref(),
        outcome.preferences_collection.as_ref(),
    ) {
        println!("    collections: {events} / {prefs}");
    }
    for note in &outcome.notes {
        println!("    note: {note}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::sync::{Mutex, OnceLock};

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[test]
    fn parse_scheduling_mode_accepts_known_values() {
        assert_eq!(
            parse_scheduling_mode("resource-aware").unwrap(),
            SchedulingMode::ResourceAware
        );
        assert_eq!(parse_scheduling_mode("legacy").unwrap(), SchedulingMode::Legacy);
    }

    #[test]
    fn parse_scheduling_mode_rejects_unknown_value() {
        assert!(parse_scheduling_mode("mystery").is_err());
    }

    #[test]
    fn default_startup_parses_with_no_args() {
        Cli::try_parse_from(["process-simulator"]).unwrap();
    }

    #[test]
    fn port_flag_parses_correctly() {
        let cli = Cli::try_parse_from(["process-simulator", "--port", "4000"]).unwrap();
        assert_eq!(cli.port, 4000);
    }

    #[test]
    fn scheduling_mode_flag_parses_correctly() {
        let cli =
            Cli::try_parse_from(["process-simulator", "--scheduling-mode", "legacy"]).unwrap();
        assert_eq!(cli.scheduling_mode, Some(SchedulingMode::Legacy));
    }

    #[test]
    fn removed_simulate_subcommand_is_rejected() {
        assert!(
            Cli::try_parse_from(["process-simulator", "simulate", "pizza.md"]).is_err()
        );
    }

    #[test]
    fn removed_interactive_subcommand_is_rejected() {
        assert!(
            Cli::try_parse_from(["process-simulator", "interactive", "pizza.md"]).is_err()
        );
    }

    #[test]
    fn migrate_and_export_flags_parse() {
        let cli =
            Cli::try_parse_from(["process-simulator", "--migrate-learnings"]).unwrap();
        assert!(cli.migrate_learnings);
        let cli = Cli::try_parse_from(["process-simulator", "--export-learnings"]).unwrap();
        assert!(cli.export_learnings);

        // Mutual exclusivity: passing both must be a parse error so the CLI
        // never silently runs export and skips migrate (or vice versa).
        let err = Cli::try_parse_from([
            "process-simulator",
            "--migrate-learnings",
            "--export-learnings",
        ])
        .unwrap_err();
        assert_eq!(err.kind(), clap::error::ErrorKind::ArgumentConflict);
    }

    #[test]
    fn config_builder_preserves_cli_precedence() {
        let _guard = env_lock().lock().unwrap();
        let original_model = env::var("OLLAMA_MODEL").ok();
        let original_url = env::var("OLLAMA_URL").ok();
        let original_sched = env::var("PS_SCHEDULING_MODE").ok();

        // SAFETY: edition-2024 marks env::set_var/remove_var as unsafe. The test holds
        // env_lock() so no concurrent reader/writer can race with these mutations.
        unsafe {
            env::set_var("OLLAMA_MODEL", "env-model");
            env::set_var("OLLAMA_URL", "http://env.example");
            env::set_var("PS_SCHEDULING_MODE", "legacy");
        }

        let config = Config::from_env()
            .with_model(Some("cli-model".to_string()))
            .with_url(Some("http://cli.example".to_string()))
            .with_scheduling_mode(Some(SchedulingMode::ResourceAware));

        assert_eq!(config.model, "cli-model");
        assert_eq!(config.ollama_url, "http://cli.example");
        assert_eq!(config.scheduling_mode, SchedulingMode::ResourceAware);

        // SAFETY: still under env_lock(); no concurrent env access.
        unsafe {
            match original_model {
                Some(value) => env::set_var("OLLAMA_MODEL", value),
                None => env::remove_var("OLLAMA_MODEL"),
            }
            match original_url {
                Some(value) => env::set_var("OLLAMA_URL", value),
                None => env::remove_var("OLLAMA_URL"),
            }
            match original_sched {
                Some(value) => env::set_var("PS_SCHEDULING_MODE", value),
                None => env::remove_var("PS_SCHEDULING_MODE"),
            }
        }
    }

    // ─────────────── print_setup_outcome branch coverage ───────────────
    //
    // print_setup_outcome only writes to stdout, so these tests assert it runs
    // without panicking across every status / optional-field combination —
    // that's enough to exercise each branch.
    use simulator_adapters_learning::SetupOutcome;

    /// A baseline "unavailable" outcome with all optional fields empty.
    fn base_outcome() -> SetupOutcome {
        SetupOutcome {
            chroma_url: "http://localhost:8080".to_string(),
            tenant: "default".to_string(),
            database: "default".to_string(),
            embedding_model: None,
            embedding_native_dim: None,
            embedding_target_dim: 1024,
            events_collection: None,
            preferences_collection: None,
            heartbeat_ok: false,
            embedding_probe_ok: false,
            diagnostics_probe_ok: false,
            collections_ready: false,
            notes: Vec::new(),
        }
    }

    #[test]
    fn print_setup_outcome_handles_ready_status_with_all_fields() {
        let outcome = SetupOutcome {
            embedding_native_dim: Some(2048),
            events_collection: Some("ev".to_string()),
            preferences_collection: Some("pref".to_string()),
            heartbeat_ok: true,
            embedding_probe_ok: true,
            diagnostics_probe_ok: true,
            collections_ready: true,
            notes: vec!["all good".to_string()],
            ..base_outcome()
        };
        // "ready" branch + embedding-dims branch + collections branch + notes loop.
        print_setup_outcome(&outcome);
    }

    #[test]
    fn print_setup_outcome_handles_degraded_status() {
        // heartbeat_ok but not collections_ready → "degraded".
        let outcome = SetupOutcome {
            heartbeat_ok: true,
            ..base_outcome()
        };
        print_setup_outcome(&outcome);
    }

    #[test]
    fn print_setup_outcome_handles_unavailable_status() {
        // No heartbeat, no optional fields → "unavailable", all Option branches false.
        print_setup_outcome(&base_outcome());
    }

    #[test]
    fn print_setup_outcome_skips_collections_when_only_one_present() {
        // events Some but prefs None → the (Some, Some) tuple branch is NOT taken.
        let outcome = SetupOutcome {
            events_collection: Some("ev".to_string()),
            preferences_collection: None,
            ..base_outcome()
        };
        print_setup_outcome(&outcome);
    }
}

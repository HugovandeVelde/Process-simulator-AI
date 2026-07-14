# Project structure

The Rust source is a Cargo workspace under `crates/`, organised as a Hexagonal Monolith: a pure domain crate at the centre, with infrastructure adapters and the HTTP/CLI app composed around it.

```
Simulator/
├── Cargo.toml                          # Workspace root (members + shared deps)
├── README.md
├── ARCHITECTURE.md                     # This file
├── analyser/                           # Runtime analyser settings and report template
│   ├── settings.json
│   └── template.md
├── scripts/
│   ├── rust_coverage_table.py          # Per-file Rust coverage table for SonarQube exports
│   └── lcov_merge.py                   # Merges per-package LCOV files into one rust-lcov.info
├── static/                             # Browser-side JS (no bundler)
│   ├── index.html, settings.html, database.html, styles.css
│   ├── main.js, state.js, upload.js
│   ├── timetables.js, resources.js, tasks.js
│   ├── simulation.js                   # AI Decide + Run Simulation SSE streaming
│   ├── ai-parser-v2.js                 # Applies JSON ParameterSet payloads to the form
│   ├── distribution-ui.js              # Shared distribution field rendering helpers
│   ├── overview.js                     # Live BPMN flow diagram + lane layout
│   ├── model-picker.js                 # Active Ollama model picker
│   ├── learning.js                     # Correction capture, retry queue, persistence
│   ├── database.js                     # Chroma learning database dashboard
│   ├── health-pill.js                  # Header status pills (Chroma + Ollama reachability)
│   ├── settings.js                     # Model and analyser settings UI
│   ├── bpmn-viewer.js                  # bpmn-js diagram rendering
│   └── utils.js, __tests__/            # Vitest suites
└── crates/
    ├── domain/                         # Pure types + port traits; no transport deps
    │   └── src/
    │       ├── model.rs                # ProcessModel
    │       ├── parameter_set.rs        # JSON ParameterSet schema, validation, defaults
    │       ├── topology.rs             # BPMN graph extraction (collaboration + messageFlows)
    │       ├── prompts.rs              # LLM prompt builders
    │       ├── learning.rs             # LearningEntry, Preference, rebuild helpers
    │       ├── learning_helpers.rs     # Pure scoring/text helpers (confidence, match keys)
    │       ├── scoring.rs              # cosine_similarity and friends
    │       ├── sim_io.rs               # SimulationInput / SimulationOutput
    │       ├── sim_render.rs           # Markdown + plain-text result formatters
    │       ├── engine_kind.rs          # SimulationEngineKind enum (DES / Agentic)
    │       └── ports/                  # LlmClient, LearningStore, SimulationEngine traits
    ├── engines/                        # Simulation engines; depends only on domain
    │   └── src/{sim_engine,abs_engine,graph_executor}.rs
    ├── adapters-llm/                   # Ollama-flavoured LlmClient implementation
    │   └── src/{client,ollama,embedding}.rs
    ├── adapters-learning/              # ChromaDB-backed LearningStore implementation
    │   └── src/{chroma_store,heartbeat,migration}.rs
    └── app/                            # Axum HTTP, CLI, composition root
        └── src/
            ├── main.rs, composition.rs # Entry + dependency wiring
            ├── config.rs               # Config struct (env vars + CLI overrides)
            ├── api_types.rs            # Serialisable DTOs for the web API
            ├── web.rs                  # Axum server + SSE handlers
            ├── param_agents.rs         # Generator/validator orchestration
            ├── analyser/               # Source analyser agents, parsers, routes
            └── parser.rs               # Markdown (+ XML) parser
```

The dependency direction is strict: `app` → adapters → `domain` ← `engines`. The domain crate has no `reqwest`/`axum`/`chroma`/`tokio` runtime deps (only narrow `tokio::sync` + `futures` for object-safe async trait signatures), so it stays unit-testable in isolation.

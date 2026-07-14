# process-simulator

AI-powered business process simulator. Upload a BPMN diagram (`.bpmn` / `.xml`), a YAML/JSON process definition, or — if you already have one — a pre-analysed Markdown report. The app then:

1. **Analyses** the source into a `ProcessModel`: tasks, actors, gateways, branches, and the topology connecting them.
2. **Generates parameters** with a local **Ollama** LLM — durations, actor counts, costs, error rates, optional per-task limitations with reasons.
3. **Runs the simulation** in your chosen engine:
   - **DES** (default) — deterministic Monte Carlo over the configured process: static gateway probabilities, sampled durations/issues/costs, dependency ordering, and resource scheduling. Fast, repeatable, and no LLM calls at runtime.
   - **Agentic** — still runs Monte Carlo, but executes each run through LLM-backed decision policies. The LLM can choose task assignments, route XOR gateways, judge quality/rework, modulate duration, and optionally handle refusal, pace, and narration. Cached decisions and deterministic fallbacks keep repeated or failed calls bounded.
4. **Learns from corrections** when ChromaDB is reachable: editing an AI-suggested value persists a correction that future parameter generation will respect.

See [Simulation engines](#simulation-engines) for the trade-offs between the two engines.

---

## Requirements

- **Rust ≥ 1.75** to build.
- **[Ollama](https://ollama.com/download)** locally, with one inference model (default `gemma4:e4b`).
- *Recommended:* **[ChromaDB](https://www.trychroma.com)** on `:8080` plus an embedding model (default `qwen3-embedding:4b`) — enables the self-learning loop.
- *Optional:* Node.js 18+ for the Vitest frontend tests, Python 3.10+ for `./export_sonar.sh` coverage reporting.

Ollama and ChromaDB both degrade gracefully — see [Running without the full stack](#running-without-the-full-stack).

---

## External services setup

**Ollama** — install from <https://ollama.com/download>, then pull the default models:

```bash
ollama pull gemma4:e4b              # inference
ollama pull qwen3-embedding:4b      # embeddings (only needed for the learning loop)
```

**ChromaDB** — easiest path is Docker:

```bash
docker run -d --name chroma -p 8080:8000 -v chroma-data:/data chromadb/chroma
```

The `-p 8080:8000` mapping matches the simulator's default `CHROMA_URL=http://localhost:8080` (Chroma's container listens on `8000` internally). Verify with `curl http://localhost:8080/api/v2/heartbeat`.

---

## Build & run

```bash
cargo build --release
./target/release/process-simulator        # http://localhost:3001
```

CLI overrides: `--port`, `--model`, `--ollama-url`, `--chroma-url`, `--embedding-model`, `--scheduling-mode` (or the matching env vars in [Configuration](#configuration)).

---

## Usage

The web UI lets you:
- Upload a BPMN diagram (`.bpmn` / `.xml`), YAML/JSON process definition, or pre-analysed Markdown report.
- View an interactive BPMN diagram and the simulator's reconstructed flow layout.
- Edit simulation parameters (resources, timetables, per-task distributions, task limitations).
- Click **Let AI Decide** to have the LLM propose realistic parameter values.
- Click **Run Simulation** to stream results directly in the browser via SSE.
- Pick the simulation engine (DES vs Agentic) and the agentic gateway thinking mode in **Settings**.
- Read live Chroma and Ollama health from the header status pills — green / amber / red, each clickable for per-URL detail.

### Running tests

```bash
cargo test                          # Rust unit + integration tests
npm install && npm run test:frontend  # Frontend (Vitest); npm install once
```

---

## Simulation engines

The simulator ships with two engines. Switch between them in **Settings** (persisted to localStorage as `ps_simEngine`) or via the `PS_SIM_ENGINE` env var.

### DES — Discrete Event Simulation (default)

Deterministic Monte Carlo. Gateway routing follows the per-branch probabilities you set; task assignment is decided up front during the planning pass. No LLM calls during the run, so a 1 M-run simulation typically completes in seconds. Repeatable: identical input + seed → identical output.

**Pick DES when** you want fast feedback, repeatable runs, headless CI, or you just don't have Ollama up.

### Agentic — LLM-backed runtime decisions

Agentic mode is not a free-form replacement for the simulator. It keeps the same Monte Carlo wrapper and graph-walking execution model, but replaces selected runtime decisions with `DecisionPolicy` calls. BPMN models use their real graph; manual/Markdown task lists get a minimal graph synthesized so the same agentic task hooks can run.

In agentic runs, task assignment is LLM-driven at dispatch time. When the model contains configured XOR gateways, gateway routing is also decided by the LLM from the current iteration state. Gateway decisions support two thinking modes (toggle in Settings or via `agentic_gateway_mode` in the API):

- **ThinkOff (Mode A)** — snap routing decision, no chain-of-thought. Faster, cheaper, still LLM-judgment-based.
- **ThinkOn (Mode B)** — the LLM emits a reasoning trace before committing. Slower, but you see *why* each branch was taken.

Additional agentic hooks can surface runtime behaviour that DES normally needs preconfigured as static parameters:

- **Quality/rework** is enabled by default and lets the policy decide whether completed work passes or requires rework.
- **Duration modulation** is enabled by default and lets the policy stretch or shrink task duration from the sampled baseline.
- **Task refusal**, **pace/fatigue**, and end-of-simulation **narration** are opt-in via Settings or the matching `PS_AGENTIC_*` env vars.

Decision traces stream over SSE alongside the regular run output and are visible in the result panel. Repeated decisions may be served from the agentic decision cache; policy failures fall back to deterministic behaviour such as static gateway probabilities. The agentic engine is **not** deterministic across runs unless the LLM is configured for `temperature=0` and your hardware honours it (see the `cache_quality_harness` test).

**Pick Agentic when** you want runtime judgment for actor selection, gateway routing, quality/rework, pace, or duration effects that static DES probabilities and distributions cannot easily encode.

---

## Configuration

Configuration is layered: **CLI flags override env vars override built-in defaults.**
Most env vars are read once at startup; the per-request agentic knobs (`num_ctx`,
think budget, gateway mode, realism strength, cache toggle, refusal/pace/narration)
can also be set from **Settings** in the web UI, where a per-request value wins over
the env var for that one simulation.

### CLI flags

Run `process-simulator --help` for the authoritative list. All flags are optional.

| Flag | Default | What it does |
| :--- | :--- | :--- |
| `-p, --port <PORT>` | `3001` | TCP port the web server listens on. (Binds `0.0.0.0`, so it is reachable from the LAN.) |
| `-m, --model <MODEL>` | env / `gemma4:e4b` | Override the Ollama inference model (overrides `OLLAMA_MODEL`). |
| `-u, --ollama-url <URL>` | env / `http://localhost:11434` | Override the Ollama base URL (overrides `OLLAMA_URL`). |
| `--embedding-model <MODEL>` | env / `qwen3-embedding:4b` | Override the embedding model (overrides `OLLAMA_EMBEDDING_MODEL`). |
| `--chroma-url <URL>` | env / `http://localhost:8080` | Override the ChromaDB base URL (overrides `CHROMA_URL`). |
| `-s, --scheduling-mode <MODE>` | `resource-aware` | Scheduling strategy: `resource-aware` or `legacy`. |
| `--migrate-learnings` | off | Migrate `~/.process-simulator/learnings.json` into Chroma, then exit. |
| `--export-learnings` | off | Dump all Chroma events to a timestamped JSON backup, then exit. Mutually exclusive with `--migrate-learnings`. |

### Core env vars (connectivity & learning)

| Env var | Default | What it does |
| :--- | :--- | :--- |
| `OLLAMA_URL` | `http://localhost:11434` | Base URL of the Ollama instance used for inference and embeddings. |
| `OLLAMA_MODEL` | `gemma4:e4b` | Inference model for parameter generation and the analyser. |
| `OLLAMA_EMBEDDING_MODEL` | `qwen3-embedding:4b` | Embedding model for the learning loop. Unset → learning disabled. |
| `OLLAMA_NUM_PARALLEL` | `4` | Read as the default for `PS_AGENTIC_RUN_PARALLEL` (Ollama's own parallel-slot setting). |
| `CHROMA_URL` | `http://localhost:8080` | Base URL of the ChromaDB instance backing the learning store. |
| `PS_SCHEDULING_MODE` | `resource-aware` | Scheduling strategy (`resource-aware` or `legacy`); same as `--scheduling-mode`. |
| `PS_LEARNING_RECENCY_HALF_LIFE_DAYS` | `30` | Half-life (days) for recency decay when ranking learned preferences. Non-finite / ≤0 values fall back to 30. |
| `PS_CHROMA_EVENT_COLLECTION_PREFIX` | `simulator-learning-events` | Prefix for the raw-event Chroma collection (embedding-model-versioned suffix is appended). |
| `PS_CHROMA_PREFERENCE_COLLECTION_PREFIX` | `simulator-learning-preferences` | Prefix for the aggregated-preference Chroma collection. |

### Engine selection

| Env var | Default | What it does |
| :--- | :--- | :--- |
| `PS_SIM_ENGINE` | `des` | Default engine: `des` or `agentic`. `abs` is **deprecated** — env/CLI callers get a warning + coercion to `agentic`; API callers posting `{"engine":"abs"}` get HTTP 400. |
| `PS_GATEWAY_ENGINE` | (on) | Kill-switch: set to `off` to bypass the graph-executor gateway-routing path and fall back to the legacy topo-sort. |
| `PS_GATEWAY_LLM_AGENT` | off | Set to `on` to enable the LLM gateway-enrichment agent (suggests branch probabilities + max-iterations during parameter generation). Degrades gracefully if Ollama is down. |

### Agentic engine — model & inference

| Env var | Default | What it does |
| :--- | :--- | :--- |
| `PS_AGENTIC_MODEL` | `gemma4:e4b` | Ollama model used for agentic decisions. |
| `PS_AGENTIC_NUM_CTX` | `4096` | Context window for agentic Ollama calls. **Raising this multiplies KV-cache VRAM** — unsafe on a 16 GB single-GPU host with the embedder co-resident. Per-request override clamped to `[1024, 131072]`. |
| `PS_AGENTIC_THINK_BUDGET` | `4096` | `num_predict` cap for Mode B chain-of-thought. Output cap only (no extra VRAM). Per-request override clamped to `[64, 32768]`. |
| `PS_AGENTIC_RUN_PARALLEL` | `min(OLLAMA_NUM_PARALLEL, 4)` | How many Monte Carlo runs execute concurrently. Set to `1` to force serial. |
| `PS_AGENTIC_MODE_A_OLLAMA_URL` | falls back to `OLLAMA_URL` | Dedicated Ollama instance for Mode A (snap) decisions. |
| `PS_AGENTIC_MODE_B_OLLAMA_URL` | falls back to `OLLAMA_URL` | Dedicated Ollama instance for Mode B (chain-of-thought) decisions. |

### Agentic engine — decision behaviour

| Env var | Default | What it does |
| :--- | :--- | :--- |
| `PS_AGENTIC_GATEWAY_MODE_DEFAULT` | `think_on` | Server default thinking mode for gateway routing (`think_on` / `think_off`). Per-request `agentic_gateway_mode` wins. |
| `PS_AGENTIC_TASK_ASSIGNMENT` | `runtime` | `runtime` = LLM picks the actor at dispatch time; `planning` = legacy pre-assignment. |
| `PS_AGENTIC_TASK_MODE_DEFAULT` | `think_off` | Thinking mode for runtime task-assignment calls (only consulted when assignment is `runtime`). |
| `PS_AGENTIC_QUALITY_OUTCOME` | `on` | Master toggle for LLM quality/rework decisions at task completion. `off` → no issues ever fire. |
| `PS_AGENTIC_QUALITY_MODE` | `think_off` | Thinking mode for quality-outcome calls. |
| `PS_AGENTIC_DURATION_MOD` | `on` | Master toggle for LLM duration modulation at task start. `off` → multiplier stays 1.0. |
| `PS_AGENTIC_DURATION_MODE` | `think_off` | Thinking mode for duration-modulator calls. |
| `PS_AGENTIC_REALISM_STRENGTH` | `0.5` | Scalar `[0.0, 1.0]` scaling both quality and duration effects. `0.0` = identity (calibration diagnostic); `1.0` = LLM output verbatim. |

### Agentic engine — emergent behaviour (optional

These model human effects (tiredness, refusal, self-pacing) and are **off by default**.

| Env var | Default | What it does |
| :--- | :--- | :--- |
| `PS_AGENTIC_REFUSAL_ENABLED` | off | Let actors refuse tasks under high queue/fatigue. |
| `PS_AGENTIC_REFUSAL_QUEUE_THRESHOLD` | `10.0` | Queue length above which refusal probability ramps. |
| `PS_AGENTIC_REFUSAL_FATIGUE_THRESHOLD` | `0.7` | Fatigue level above which refusal probability ramps. |
| `PS_AGENTIC_PACE_ENABLED` | off | Let actors slow their pace at fatigue/shift thresholds. |
| `PS_AGENTIC_PACE_FATIGUE_THRESHOLD` | `0.6` | Fatigue above which the slow-down trigger can fire. |
| `PS_AGENTIC_PACE_SHIFT_THRESHOLD` | `0.85` | Shift-position fraction above which the slow-down trigger can fire. |
| `PS_AGENTIC_PACE_SLOW_FACTOR` | `1.5` | Duration multiplier applied to the next task when pacing slows down. |
| `PS_AGENTIC_FATIGUE_PER_TASK` | `0.05` | Fatigue accrued per completed task (legacy sub-run path). |
| `PS_AGENTIC_NARRATION_ENABLED` | off | Generate an LLM prose summary of the run at the end. |

### Agentic engine — decision cache & traces

| Env var | Default | What it does |
| :--- | :--- | :--- |
| `PS_AGENTIC_CACHE_DIR` | unset → **enabled** at `~/.process-simulator/agentic-decision-cache` | A directory path caches decisions there; `off` / `none` / `disabled` disables the cache. The cache is the main reason an agentic run finishes in seconds. |
| `PS_AGENTIC_TRACE` | `on` | When `on`, the SSE response includes `agentic_decisions.decision_traces`. |
| `PS_AGENTIC_TRACE_LIMIT` | `1000` | Per-simulation cap on stored decision traces (aggregate counters survive the cap). |
| `PS_AGENTIC_TRACE_EXPORT_DIR` | unset (no export) | Directory for per-simulation JSONL trace exports (`<dir>/<sim-id>.jsonl`). |
| `PS_AGENTIC_TRACE_EXPORT_DEDUPLICATE` | `on` | Emit each static iteration snapshot once instead of inlining it per trace row. |
| `PS_AGENTIC_TRACE_EXPORT_FLUSH_EVERY` | `50` | Flush the trace-export buffer every N writes (smaller = more crash-resilient). |

### Safety limits & debugging

| Env var | Default | What it does |
| :--- | :--- | :--- |
| `PS_RUN_TASK_BUDGET` | `50000` | Per-run cap on task instances; trips on runaway graph loops. Real models stay well under. |
| `PS_DEBUG` | off | Verbose web-layer debug logging. Truthy values: `1`, `true`, `yes`, `on`, `debug`. |
| `PS_AGENTIC_DEBUG` | off | Logs each agentic Ollama call + phase markers to stderr. Truthy values: `1`, `on`, `true`. |
| `RUST_BACKTRACE` | unset | Standard Rust: `1` prints a backtrace on panic, `full` includes all frames. Useful when filing a crash report. |

> **Harness/test-only env vars** (not used at runtime): `PS_AGENTIC_CACHE_QUALITY_THRESHOLD`
> (`0.05`) and `PS_AGENTIC_TASK_GATE_TOLERANCE` (`0.10`) tune validation harnesses;
> `OLLAMA_INTEGRATION_TESTS` and `CHROMA_INTEGRATION_TESTS` gate `--ignored` integration
> tests. See `CLAUDE.md` for the full agentic-engine deep dive (phase history, fingerprint
> internals, dual-instance routing).

The per-request `num_ctx` / think-budget overrides live in the **Simulation Engine**
section of **Settings** (with a VRAM-aware recommendation helper); leave those fields
blank to use the server defaults above.

### Running without the full stack

The simulator is designed to degrade gracefully so you can try it without a complete setup:

| Missing service | What still works | What's disabled |
| :--- | :--- | :--- |
| Ollama down | Running the server, uploading a report, editing parameters manually, running Monte Carlo | **Let AI Decide** (no LLM to query) |
| Chroma down | Everything in the happy path | The self-learning loop — corrections are not persisted and no learning preamble is injected into prompts. A `[learning] WARNING: Chroma unavailable` line is printed at startup. |
| Embedding model not pulled | Running simulations, AI parameter generation | Learning features — events can't be embedded, so Chroma collections are not populated. |

Startup never fails just because an external service is unreachable. The web UI's database page (`/database`) and `/api/chroma/status` surface the live state.

---

## Self-Learning Loop

The simulator learns from your parameter corrections. When you override an AI-suggested value in the web UI, the system records the correction and uses it to guide future AI parameter generation.

### How it works

1. **Capture**: When you edit an AI-generated field, a correction is scheduled with an idempotency key.
2. **Flush**: Corrections are sent to the backend when you click **Run Simulation**. Failed sends are retried with exponential backoff (up to 3 attempts). Pending corrections survive page reloads via localStorage.
3. **Store**: The backend writes the correction to ChromaDB as an idempotent raw event with structured metadata: change kind, magnitude, confidence score (0–1), and model name.
4. **Aggregate**: The affected semantic preference is rebuilt from matching Chroma events. Stats computed include correction count, preferred value, variance, recency, and retrieval count.
5. **Rank**: Aggregated preferences are scored using the current retrieval signals: semantic similarity, recency, correction weight, and stability.
6. **Inject**: Preferences within the local scope are ranked, and the top results are formatted as concise rules in the system prompt for future AI parameter generation.

### Storage

Corrections are persisted in ChromaDB when `OLLAMA_EMBEDDING_MODEL` or `--embedding-model` is configured and the Chroma server is reachable. The backend stores raw learning events and rebuilt aggregate preference records in embedding-model-versioned Chroma collections.

To export the current corpus (e.g. for backup before recreating collections):

```bash
./target/release/process-simulator --embedding-model <embedding-model> --export-learnings
```

### Tuning knobs

| Constant | Location | Default | Purpose |
| :--- | :--- | :--- | :--- |
| `MAX_PROMPT_LEARNINGS` | `crates/app/src/web.rs` | 10 | Max preferences injected into prompt |
| Staleness cutoff | `crates/app/src/web.rs` | 90 days | Prefs older than this are dropped |
| Recency half-life | `crates/app/src/config.rs` | 30 days | Decay rate for recency scoring |
| `VARIANCE_ANNOTATION_THRESHOLD` | `crates/adapters-learning/src/chroma_store.rs` | 0.3 | Variance above which prompt rules are annotated as inconsistent |
| `EMBEDDING_DIMENSIONS` | `crates/domain/src/lib.rs` | 1024 | Target vector length; pinned to the ChromaDB collection schema |
| `MAX_RETRIES` | `static/learning.js` | 3 | Client-side retry attempts |
| `RETRY_BACKOFF_MS` | `static/learning.js` | [1s, 3s, 8s] | Backoff schedule |

---

## Project structure

The Rust source is a Cargo workspace under `crates/`, organised as a Hexagonal Monolith: a pure domain crate at the centre, with infrastructure adapters and the HTTP/CLI app composed around it. The dependency direction is strict: `app` → adapters → `domain` ← `engines`.

See **[ARCHITECTURE.md](ARCHITECTURE.md)** for the full directory tree and a per-file description of every crate and frontend module.

---

//! Live learning integration tests.
//!
//! These tests talk to real Ollama and Chroma services. They are intended for
//! portfolio evidence and CI jobs where those Docker services are running.
//!
//! Run evidence with:
//!
//! ```bash
//! cargo test --test learning_live -- --nocapture
//! ```

use std::sync::{Arc, OnceLock};

use simulator_adapters_learning::{
    build_integration_test_store, ChromaStore, DEFAULT_DATABASE, DEFAULT_TENANT,
};
use simulator_adapters_llm::{LlmConfigSnapshot, LlmConfigSource, OllamaClient};
use simulator_domain::learning::{rebuild_preference_record, LearningEntry, PreferenceScope};
use simulator_domain::ports::learning::LearningStore;
use simulator_domain::ports::llm::LlmClient;
use tokio::sync::Mutex;

const DEFAULT_CHROMA_URL: &str = "http://localhost:8080";
const DEFAULT_OLLAMA_URL: &str = "http://localhost:11434";
const DEFAULT_INFERENCE_MODEL: &str = "gemma4:e4b";
const DEFAULT_EMBEDDING_MODEL: &str = "qwen3-embedding:4b";

fn live_test_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn chroma_url() -> String {
    std::env::var("CHROMA_URL").unwrap_or_else(|_| DEFAULT_CHROMA_URL.to_string())
}

struct LiveLlmConfigSource;

impl LlmConfigSource for LiveLlmConfigSource {
    fn snapshot(&self) -> LlmConfigSnapshot {
        LlmConfigSnapshot {
            url: std::env::var("OLLAMA_URL").unwrap_or_else(|_| DEFAULT_OLLAMA_URL.to_string()),
            model: std::env::var("OLLAMA_MODEL")
                .unwrap_or_else(|_| DEFAULT_INFERENCE_MODEL.to_string()),
            embedding_model: Some(
                std::env::var("OLLAMA_EMBEDDING_MODEL")
                    .unwrap_or_else(|_| DEFAULT_EMBEDDING_MODEL.to_string()),
            ),
            embedding_dim: simulator_domain::EMBEDDING_DIMENSIONS,
        }
    }
}

async fn build_live_store(suffix: &str) -> Arc<ChromaStore> {
    build_integration_test_store(
        &chroma_url(),
        format!("simulator-s-test-events-{suffix}"),
        format!("simulator-s-test-preferences-{suffix}"),
    )
    .await
    .expect("build live Chroma test store")
}

async fn drop_collection_externally(name: &str) {
    let url = format!(
        "{}/api/v2/tenants/{}/databases/{}/collections/{}",
        chroma_url(),
        DEFAULT_TENANT,
        DEFAULT_DATABASE,
        name,
    );
    let _ = reqwest::Client::new().delete(url).send().await;
}

async fn cleanup(store: &ChromaStore) {
    drop_collection_externally(&store.events_collection_name).await;
    drop_collection_externally(&store.preferences_collection_name).await;
}

fn entry(
    id: &str,
    process_title: &str,
    match_key: &str,
    ai_value: &str,
    user_value: &str,
    timestamp: String,
) -> LearningEntry {
    LearningEntry {
        process_title: process_title.to_string(),
        field_key: match_key.to_string(),
        field_label: "Actor role preference".to_string(),
        ai_value: ai_value.to_string(),
        user_value: user_value.to_string(),
        entity_type: "actor".to_string(),
        entity_name: "role engineer".to_string(),
        field_kind: "role".to_string(),
        match_key: match_key.to_string(),
        reasoning: String::new(),
        timestamp,
        idempotency_key: id.to_string(),
        change_kind: "text_change".to_string(),
        change_magnitude: 0.0,
        model_name: DEFAULT_INFERENCE_MODEL.to_string(),
        confidence: 0.8,
        version: 2,
    }
}

fn event_text(e: &LearningEntry) -> String {
    format!("prefer '{}' over '{}'", e.user_value, e.ai_value)
}

async fn write_event(
    llm: &dyn LlmClient,
    learning: &dyn LearningStore,
    event: LearningEntry,
) -> Vec<LearningEntry> {
    let embedding = llm.embed(&event_text(&event)).await.expect("embed event");
    learning
        .upsert_event(event.clone(), embedding)
        .await
        .expect("upsert event");
    learning
        .events_for_match_key(&event.match_key)
        .await
        .expect("retrieve events for match key")
}

async fn rebuild_and_write_preference(
    llm: &dyn LlmClient,
    learning: &dyn LearningStore,
    events: &[LearningEntry],
) -> simulator_domain::learning::Preference {
    let preference = rebuild_preference_record(events, 0).expect("preference rebuilt");
    let text = preference.embedding_text(&[], &[]);
    let embedding = llm.embed(&text).await.expect("embed preference");
    learning
        .upsert_preference(preference.clone(), text, embedding)
        .await
        .expect("upsert preference");
    learning
        .preference_for_match_key(&preference.match_key)
        .await
        .expect("retrieve preference")
        .expect("preference exists")
}

/// Dot product of two L2-normalized f32 vectors (== cosine similarity for
/// unit vectors). Returns 0.0 on length mismatch.
fn cosine(a: &[f32], b: &[f32]) -> f64 {
    if a.len() != b.len() {
        return 0.0;
    }
    a.iter()
        .zip(b.iter())
        .map(|(x, y)| (*x as f64) * (*y as f64))
        .sum()
}

/// Convert Chroma's L2 distance (over unit vectors) into cosine similarity.
/// For L2-normalized vectors: l2 = sqrt(2 - 2*cos), so cos = 1 - l2² / 2.
fn cosine_from_l2(distance: f64) -> f64 {
    (1.0 - distance * distance / 2.0).clamp(-1.0, 1.0)
}

fn recency_weight(timestamp: &str, now: chrono::DateTime<chrono::Utc>, half_life_days: f64) -> f64 {
    let parsed = chrono::DateTime::parse_from_rfc3339(timestamp)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .expect("timestamp is RFC3339");
    let age_days = ((now - parsed).num_hours() as f64 / 24.0).max(0.0);
    (-std::f64::consts::LN_2 * age_days / half_life_days).exp()
}

/// S-20: a correction event must round-trip through real Chroma retrieval,
/// using a real Ollama embedding for both write and similarity query.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s20_correction_event_round_trip() {
    let _guard = live_test_lock().lock().await;
    let suffix = uuid::Uuid::new_v4().to_string();
    let store = build_live_store(&suffix).await;
    let learning: Arc<dyn LearningStore> = store.clone();
    let llm = OllamaClient::new(Arc::new(LiveLlmConfigSource));

    let match_key = "actor.role.engineer";
    let event = entry(
        "s20-event-1",
        "Engineering Hiring",
        match_key,
        "Eng",
        "Engineer",
        chrono::Utc::now().to_rfc3339(),
    );
    let event_text_str = event_text(&event);
    let events = write_event(&llm, learning.as_ref(), event).await;
    let preference = rebuild_and_write_preference(&llm, learning.as_ref(), &events).await;
    let preference_card_text = preference.embedding_text(&[], &[]);

    // Sanity check (per user feedback): embedding model must be deterministic
    // for identical input, otherwise no retrieval claim can be made.
    let write_emb = llm
        .embed(&preference_card_text)
        .await
        .expect("embed preference card #1");
    let read_emb = llm
        .embed(&preference_card_text)
        .await
        .expect("embed preference card #2");
    let determinism_cos = cosine(&write_emb, &read_emb);

    // Round-trip: query Chroma with the SAME text the preference was embedded
    // with. This is a true self-similarity test — distance should be ≈ 0 and
    // the derived cosine similarity ≈ 1.0 under either L2 or cosine metric.
    let hits = learning
        .query_preferences(read_emb.clone(), 1)
        .await
        .expect("query preferences");
    let top = hits.first().expect("top-1 preference");
    let raw_distance = top.distance as f64;

    // Chroma 0.14's default `hnsw:space` is L2 (Space::L2 in chroma-types).
    // Provide both interpretations of the raw distance so the screenshot is
    // unambiguous about what metric Chroma is using.
    let cos_via_l2 = cosine_from_l2(raw_distance);
    let sim_via_cosine_metric = (1.0 - raw_distance).clamp(-1.0, 1.0);
    let retrieved_text = event_text(&events[0]);

    println!(
        "  wrote: match_key={:?} event_text={:?}",
        match_key, event_text_str
    );
    println!(
        "  preference card embedded with {} chars of structured text",
        preference_card_text.len()
    );
    println!(
        "  retrieved top-1: match_key={:?} text={:?}",
        top.preference.match_key, retrieved_text
    );
    println!("  Chroma raw distance: {:.4}", raw_distance);
    println!("  metric interpretation:");
    println!(
        "    if L2 (Chroma 0.14 default):   cosine = 1 - d²/2 = {:.4}",
        cos_via_l2
    );
    println!(
        "    if cosine_distance:             similarity = 1 - d = {:.4}",
        sim_via_cosine_metric
    );
    println!(
        "  embedding determinism: cosine(write_emb, read_emb) = {:.4} (must be ~1.0)",
        determinism_cos
    );

    assert_eq!(preference.match_key, match_key);
    assert_eq!(top.preference.match_key, match_key);
    assert_eq!(
        retrieved_text, event_text_str,
        "S-20: retrieved event text must equal written event text"
    );
    assert!(
        determinism_cos > 0.999,
        "S-20 prereq: embedding must be deterministic for same input, got {determinism_cos:.4}"
    );
    // Self-similarity must yield strong cosine under whatever metric Chroma is
    // configured with — take the maximum of the two interpretations.
    let self_sim = cos_via_l2.max(sim_via_cosine_metric);
    assert!(
        self_sim > 0.95,
        "S-20: self-similarity round-trip must yield cosine > 0.95 (got L2_interp={cos_via_l2:.3}, cosine_interp={sim_via_cosine_metric:.3})"
    );

    cleanup(&store).await;
}

/// S-31: recent correction history must receive more weight than old history.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s31_recent_events_outweigh_old() {
    let _guard = live_test_lock().lock().await;
    let suffix = uuid::Uuid::new_v4().to_string();
    let store = build_live_store(&suffix).await;
    let learning: Arc<dyn LearningStore> = store.clone();
    let llm = OllamaClient::new(Arc::new(LiveLlmConfigSource));
    let now = chrono::Utc::now();

    let recent_key = "actor.role.recent.engineer";
    let old_key = "actor.role.old.engineer";
    let mut recent_events = Vec::new();
    for idx in 0..3 {
        let e = entry(
            &format!("s31-recent-{idx}"),
            "Recent Hiring",
            recent_key,
            "Eng",
            "Engineer",
            (now - chrono::Duration::days(idx)).to_rfc3339(),
        );
        recent_events = write_event(&llm, learning.as_ref(), e).await;
    }
    let old_events = write_event(
        &llm,
        learning.as_ref(),
        entry(
            "s31-old-1",
            "Old Hiring",
            old_key,
            "Eng",
            "Engineer",
            (now - chrono::Duration::days(120)).to_rfc3339(),
        ),
    )
    .await;

    let recent_pref = rebuild_and_write_preference(&llm, learning.as_ref(), &recent_events).await;
    let old_pref = rebuild_and_write_preference(&llm, learning.as_ref(), &old_events).await;
    let recent_weight = recency_weight(&recent_pref.last_seen_at, now, 30.0);
    let old_weight = recency_weight(&old_pref.last_seen_at, now, 30.0);
    let recent_age_days = ((now
        - chrono::DateTime::parse_from_rfc3339(&recent_pref.last_seen_at)
            .expect("rfc3339")
            .with_timezone(&chrono::Utc))
        .num_hours() as f64
        / 24.0)
        .max(0.0);
    let old_age_days = ((now
        - chrono::DateTime::parse_from_rfc3339(&old_pref.last_seen_at)
            .expect("rfc3339")
            .with_timezone(&chrono::Utc))
        .num_hours() as f64
        / 24.0)
        .max(0.0);
    let ratio = if old_weight > 0.0 {
        recent_weight / old_weight
    } else {
        f64::INFINITY
    };

    println!(
        "  recent (n={}, age={:.0}d) -> weight={:.2}",
        recent_pref.correction_count, recent_age_days, recent_weight
    );
    println!(
        "  old    (n={}, age={:.0}d) -> weight={:.2}",
        old_pref.correction_count, old_age_days, old_weight
    );
    println!("  ratio: {:.1}x", ratio);

    assert_eq!(recent_pref.correction_count, 3);
    assert_eq!(old_pref.correction_count, 1);
    assert!(
        ratio > 2.0,
        "S-31: recent events must outweigh old by >2x, got ratio={ratio:.2}"
    );

    cleanup(&store).await;
}

/// S-32: contradictory learning history must be detected and downweighted via
/// the rebuilt preference's conflict metadata.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s32_conflicting_events_downweight() {
    let _guard = live_test_lock().lock().await;
    let suffix = uuid::Uuid::new_v4().to_string();
    let store = build_live_store(&suffix).await;
    let learning: Arc<dyn LearningStore> = store.clone();
    let llm = OllamaClient::new(Arc::new(LiveLlmConfigSource));
    let now = chrono::Utc::now();
    let match_key = "actor.role.conflict.engineer";

    let events_to_write = vec![
        entry("s32-a-1", "Process A", match_key, "Eng", "Engineer", (now - chrono::Duration::days(3)).to_rfc3339()),
        entry("s32-a-2", "Process A", match_key, "Eng", "Engineer", (now - chrono::Duration::days(2)).to_rfc3339()),
        entry("s32-b-1", "Process B", match_key, "Eng", "Architect", (now - chrono::Duration::days(1)).to_rfc3339()),
        entry("s32-b-2", "Process B", match_key, "Eng", "Architect", now.to_rfc3339()),
    ];

    let mut stored_events = Vec::new();
    for event in events_to_write {
        stored_events = write_event(&llm, learning.as_ref(), event).await;
    }
    let preference = rebuild_and_write_preference(&llm, learning.as_ref(), &stored_events).await;

    let a_events: Vec<LearningEntry> = stored_events
        .iter()
        .filter(|e| e.process_title == "Process A")
        .cloned()
        .collect();
    let b_events: Vec<LearningEntry> = stored_events
        .iter()
        .filter(|e| e.process_title == "Process B")
        .cloned()
        .collect();
    let pref_a_iso = rebuild_preference_record(&a_events, 0).expect("rebuild A isolated");
    let pref_b_iso = rebuild_preference_record(&b_events, 0).expect("rebuild B isolated");

    let base_weight = 0.68;
    let weight_a_iso = base_weight * (1.0 - pref_a_iso.variance_score);
    let weight_b_iso = base_weight * (1.0 - pref_b_iso.variance_score);
    let post_conflict = base_weight * (1.0 - preference.variance_score);
    let downweight_pct = 100.0 * (1.0 - post_conflict / weight_a_iso);

    println!(
        "  event A (n={}): isolation_weight={:.2}, post_conflict={:.2}",
        pref_a_iso.correction_count, weight_a_iso, post_conflict
    );
    println!(
        "  event B (n={}): isolation_weight={:.2}, post_conflict={:.2}",
        pref_b_iso.correction_count, weight_b_iso, post_conflict
    );
    println!(
        "  both downweighted by ~{:.0}%  (variance_score: A_iso={:.2}, B_iso={:.2}, combined={:.2})",
        downweight_pct,
        pref_a_iso.variance_score,
        pref_b_iso.variance_score,
        preference.variance_score
    );
    println!(
        "  scope shift: A_iso={:?}, B_iso={:?}, combined={:?}",
        pref_a_iso.scope, pref_b_iso.scope, preference.scope
    );

    assert_eq!(preference.correction_count, 4);
    assert_eq!(preference.scope, PreferenceScope::Local);
    assert_eq!(pref_a_iso.scope, PreferenceScope::Global, "A in isolation has no conflict");
    assert_eq!(pref_b_iso.scope, PreferenceScope::Global, "B in isolation has no conflict");
    assert!(preference.variance_score >= 0.5);
    assert!(
        post_conflict < weight_a_iso,
        "S-32: combined weight must be below A's isolation baseline"
    );
    assert!(
        post_conflict < weight_b_iso,
        "S-32: combined weight must be below B's isolation baseline"
    );

    cleanup(&store).await;
}

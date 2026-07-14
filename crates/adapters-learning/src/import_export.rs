//! Backup/restore round-trip between ChromaDB and JSON files on disk.
//!
//! `--export-learnings` dumps all Chroma events into a timestamped
//! `ExportEnvelope` JSON file; `--migrate-learnings` reads an envelope from
//! `~/.process-simulator/learnings.json` and upserts it back into Chroma.
//! (The flag name is historical — it originally imported the legacy
//! field-level `learnings.json` store, which no longer exists.)

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use simulator_domain::learning::LearningEntry;
use simulator_domain::ports::llm::LlmClient;

use crate::chroma_store::{
    rebuild_preference_record, ChromaEventRecord, ChromaStore, EMBEDDING_DIMENSIONS,
};

// ─────────────────────────────────────────────────────
// Export envelope
// ─────────────────────────────────────────────────────

/// Export envelope written by `--export-learnings` and read by
/// `--migrate-learnings`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ExportEnvelope {
    pub schema_version: u32,
    pub exported_at: String,
    pub embedding_model: Option<String>,
    pub events_collection: Option<String>,
    pub preferences_collection: Option<String>,
    pub embedding_target_dim: usize,
    pub events: Vec<LearningEntry>,
}

// ─────────────────────────────────────────────────────
// Import / export entry points
// ─────────────────────────────────────────────────────

/// Import an `ExportEnvelope` produced by `--export-learnings` into Chroma,
/// so backup round-trips work without manual file surgery.
pub async fn migrate_json_to_chroma(
    store: &Arc<ChromaStore>,
    llm: &dyn LlmClient,
) -> Result<()> {
    let entries = load_learnings_file_with_envelope().unwrap_or_else(|e| {
        eprintln!(
            "[migrate] could not read learnings file ({e}); continuing with empty input"
        );
        Vec::new()
    });
    migrate_entries(store, entries, llm).await
}

fn load_learnings_file_with_envelope() -> Result<Vec<LearningEntry>> {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    let path = PathBuf::from(home)
        .join(".process-simulator")
        .join("learnings.json");
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = std::fs::read_to_string(&path)?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let envelope = serde_json::from_str::<ExportEnvelope>(&raw)?;
    println!(
        "[migrate] detected export envelope (schema v{}, {} events, embedding_model={:?})",
        envelope.schema_version,
        envelope.events.len(),
        envelope.embedding_model
    );
    Ok(envelope.events)
}

/// Export all raw events in Chroma to a timestamped JSON file under
/// `~/.process-simulator/`.
pub async fn export_events_to_json(store: &Arc<ChromaStore>) -> Result<()> {
    let events = store.list_all_events().await?;
    let mut out_entries: Vec<LearningEntry> = events
        .iter()
        .map(|e| LearningEntry {
            process_title: e.process_title.clone(),
            field_key: e.field_key.clone(),
            field_label: e.field_label.clone(),
            ai_value: e.ai_value.clone(),
            user_value: e.user_value.clone(),
            entity_type: e.entity_type.clone(),
            entity_name: e.entity_name.clone(),
            field_kind: e.field_kind.clone(),
            match_key: e.match_key.clone(),
            reasoning: e.reasoning.clone(),
            timestamp: e.timestamp.clone(),
            idempotency_key: e.idempotency_key.clone(),
            change_kind: e.change_kind.clone(),
            change_magnitude: e.change_magnitude,
            model_name: e.model_name.clone(),
            confidence: e.confidence,
            version: 2,
        })
        .collect();
    out_entries.sort_by(|a, b| a.timestamp.cmp(&b.timestamp));

    let envelope = ExportEnvelope {
        schema_version: 1,
        exported_at: chrono::Utc::now().to_rfc3339(),
        embedding_model: Some(store.embedding_model.clone()),
        events_collection: Some(store.events_collection_name.clone()),
        preferences_collection: Some(store.preferences_collection_name.clone()),
        embedding_target_dim: EMBEDDING_DIMENSIONS,
        events: out_entries,
    };

    let date = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let path = export_path(&format!("learnings-backup-{date}.json"));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(&envelope)?;
    std::fs::write(&path, json)?;
    println!(
        "[export] Wrote {} events to {}",
        envelope.events.len(),
        path.display()
    );
    Ok(())
}

async fn migrate_entries(
    store: &Arc<ChromaStore>,
    entries: Vec<LearningEntry>,
    llm: &dyn LlmClient,
) -> Result<()> {
    if entries.is_empty() {
        println!("[migrate] No entries in local learning store; nothing to do.");
        return Ok(());
    }

    let events = prepare_migration_events(&entries);
    println!(
        "[migrate] Scanning {} semantic entries from local JSON store",
        events.len()
    );

    let (migrated_events, failed, per_match) = upsert_events(store, events, llm).await;
    let (preference_count, skipped) = upsert_preferences(store, per_match, llm).await;

    println!(
        "[migrate] done: events={migrated_events} preferences={preference_count} skipped={skipped} failed={failed}"
    );
    Ok(())
}

/// Convert raw learning entries into the Chroma event records that
/// `migrate_entries` will upsert: filter to semantic entries and dedupe by
/// event ID so migration stays idempotent across reruns.
fn prepare_migration_events(entries: &[LearningEntry]) -> Vec<ChromaEventRecord> {
    let mut events: Vec<ChromaEventRecord> = entries
        .iter()
        .filter(|e| e.is_semantic())
        .map(ChromaEventRecord::from_learning_entry)
        .collect();
    events.sort_by(|a, b| a.timestamp.cmp(&b.timestamp));

    let mut seen = std::collections::HashSet::new();
    events.retain(|e| seen.insert(e.event_id.clone()));
    events
}

/// Embed + upsert every event. Returns `(migrated, failed, per_match_key_events)`.
/// The per-match map groups successfully-upserted events so the caller
/// can rebuild preference records from them.
async fn upsert_events(
    store: &Arc<ChromaStore>,
    events: Vec<ChromaEventRecord>,
    llm: &dyn LlmClient,
) -> (usize, usize, HashMap<String, Vec<ChromaEventRecord>>) {
    let mut migrated_events = 0usize;
    let mut failed = 0usize;
    let mut per_match: HashMap<String, Vec<ChromaEventRecord>> = HashMap::new();

    for event in events {
        let embed_text = event_embedding_text(&event);
        let embed_vec = match llm.embed(&embed_text).await {
            Ok(v) => v,
            Err(e) => {
                eprintln!(
                    "[migrate] embedding failed for event {}: {e}; skipping event record",
                    event.event_id
                );
                failed += 1;
                continue;
            }
        };

        if let Err(e) = store.upsert_event(&event, embed_vec).await {
            eprintln!(
                "[migrate] upsert failed for event {}: {e}",
                event.event_id
            );
            failed += 1;
            continue;
        }
        migrated_events += 1;
        per_match.entry(event.match_key.clone()).or_default().push(event);

        if migrated_events % 25 == 0 {
            println!("[migrate] migrated {migrated_events} events so far");
        }
    }

    (migrated_events, failed, per_match)
}

/// Rebuild a preference record per match_key group and upsert it into
/// Chroma. Returns `(succeeded, skipped)`.
async fn upsert_preferences(
    store: &Arc<ChromaStore>,
    per_match: HashMap<String, Vec<ChromaEventRecord>>,
    llm: &dyn LlmClient,
) -> (usize, usize) {
    let mut preference_count = 0usize;
    let mut skipped = 0usize;

    for (match_key, events) in per_match {
        let Some(record) = rebuild_preference_record(&events, 0) else {
            continue;
        };
        let text = record.embedding_text(&[], &[]);
        let embed_vec = match llm.embed(&text).await {
            Ok(v) => v,
            Err(e) => {
                eprintln!(
                    "[migrate] preference embedding failed for match_key={match_key}: {e}"
                );
                skipped += 1;
                continue;
            }
        };
        if let Err(e) = store.upsert_preference(&record, &text, embed_vec).await {
            eprintln!("[migrate] preference upsert failed for match_key={match_key}: {e}");
            skipped += 1;
            continue;
        }
        preference_count += 1;
    }

    (preference_count, skipped)
}

fn event_embedding_text(event: &ChromaEventRecord) -> String {
    format!(
        "Learning event in process '{}' for slot '{}' on {} '{}': AI '{}' → user '{}'.",
        event.process_title,
        event.field_kind,
        event.entity_type,
        event.entity_name,
        event.ai_value,
        event.user_value
    )
}

fn export_path(filename: &str) -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home).join(".process-simulator").join(filename)
}

// ─────────────────────────────────────────────────────
// Tests for pure-logic helpers
// ─────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use simulator_domain::learning_helpers::build_match_key;

    fn sample_entry(entity_type: &str, entity_name: &str, field_kind: &str) -> LearningEntry {
        LearningEntry {
            process_title: "P".into(),
            field_key: "k".into(),
            field_label: "l".into(),
            ai_value: "a".into(),
            user_value: "u".into(),
            entity_type: entity_type.into(),
            entity_name: entity_name.into(),
            field_kind: field_kind.into(),
            match_key: build_match_key(entity_type, entity_name, field_kind),
            reasoning: String::new(),
            timestamp: "2026-01-01T00:00:00Z".into(),
            idempotency_key: String::new(),
            change_kind: String::new(),
            change_magnitude: 0.0,
            model_name: String::new(),
            confidence: 0.0,
            version: 2,
        }
    }

    // ─────────────────── prepare_migration_events ───────────────────

    #[test]
    fn prepare_migration_events_filters_non_semantic_and_dedups() {
        // Non-semantic entry (blank identity fields) must be filtered out.
        let mut non_semantic = sample_entry("", "", "");
        non_semantic.match_key = String::new();
        // Two identical semantic entries → same event_id → deduped to one.
        let mut a = sample_entry("task", "Take Order", "duration");
        a.idempotency_key = "dup-key".into();
        let b = a.clone();

        let events = prepare_migration_events(&[non_semantic, a, b]);
        // Only the single deduped semantic event survives.
        assert_eq!(events.len(), 1);
    }

    // ─────────────────── event_embedding_text ───────────────────

    #[test]
    fn event_embedding_text_includes_identity_and_values() {
        let mut entry = sample_entry("task", "Take Order", "duration");
        entry.process_title = "Pizza".into();
        entry.ai_value = "Normal".into();
        entry.user_value = "Fixed".into();
        let record = ChromaEventRecord::from_learning_entry(&entry);
        let text = event_embedding_text(&record);
        assert!(text.contains("process 'Pizza'"));
        assert!(text.contains("task 'Take Order'"));
        assert!(text.contains("AI 'Normal' → user 'Fixed'"));
    }

    // ─────────────────── HOME-dependent helpers ───────────────────
    //
    // export_path and load_learnings_file_with_envelope read $HOME. Serialize
    // them so the parallel harness can't race on the process-wide env var.
    static ENV_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn with_home(value: Option<&str>, body: impl FnOnce()) {
        let prev = std::env::var("HOME").ok();
        match value {
            Some(v) => unsafe { std::env::set_var("HOME", v) },
            None => unsafe { std::env::remove_var("HOME") },
        }
        body();
        match prev {
            Some(v) => unsafe { std::env::set_var("HOME", v) },
            None => unsafe { std::env::remove_var("HOME") },
        }
    }

    #[test]
    fn export_path_uses_home_then_falls_back_to_cwd() {
        let _guard = ENV_MUTEX.lock().unwrap();
        with_home(Some("/home/tester"), || {
            assert_eq!(
                export_path("backup.json"),
                PathBuf::from("/home/tester/.process-simulator/backup.json")
            );
        });
        with_home(None, || {
            assert_eq!(
                export_path("backup.json"),
                PathBuf::from("./.process-simulator/backup.json")
            );
        });
    }

    #[test]
    fn load_learnings_handles_missing_empty_envelope_and_rejects_bare_array() {
        let _guard = ENV_MUTEX.lock().unwrap();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let home = std::env::temp_dir().join(format!("ps-migration-home-{nanos}"));
        let dir = home.join(".process-simulator");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("learnings.json");
        let home_str = home.to_string_lossy().into_owned();

        with_home(Some(&home_str), || {
            // (1) No file → empty.
            let _ = std::fs::remove_file(&file);
            assert!(load_learnings_file_with_envelope().unwrap().is_empty());

            // (2) Empty file → empty.
            std::fs::write(&file, "   ").unwrap();
            assert!(load_learnings_file_with_envelope().unwrap().is_empty());

            // (3) Legacy bare array → error (support removed together with
            // the legacy learnings.json store; only envelopes import now).
            std::fs::write(
                &file,
                r#"[{"process_title":"P","field_key":"k","field_label":"l","ai_value":"a","user_value":"b","reasoning":"","timestamp":"2026-01-01T00:00:00Z"}]"#,
            )
            .unwrap();
            assert!(load_learnings_file_with_envelope().is_err());

            // (4) Export envelope → its events.
            std::fs::write(
                &file,
                r#"{"schema_version":1,"exported_at":"2026-01-01T00:00:00Z","embedding_model":null,"events_collection":null,"preferences_collection":null,"embedding_target_dim":1024,"events":[{"process_title":"Q","field_key":"k","field_label":"l","ai_value":"a","user_value":"b","reasoning":"","timestamp":"2026-01-01T00:00:00Z"}]}"#,
            )
            .unwrap();
            let env = load_learnings_file_with_envelope().unwrap();
            assert_eq!(env.len(), 1);
            assert_eq!(env[0].process_title, "Q");
        });

        let _ = std::fs::remove_dir_all(&home);
    }
}

//! Chroma adapter for the LearningStore port.
//!
//! ChromaStore wraps the chroma crate, exposes CRUD methods for learning events
//! and aggregated preference records, and translates between the adapter-private
//! ChromaEventRecord shape and the domain's LearningEntry / Preference.
//!
//! Modules are intentionally private: the public surface is ChromaStore +
//! ChromaConfigSnapshot + the import/export entry points used by the CLI,
//! plus the heartbeat probe used by the status endpoint.

mod chroma_store;
mod file_decision_cache;
mod heartbeat;
mod import_export;

pub use chroma_store::{
    ChromaConfigSnapshot,
    ChromaEventRecord,
    ChromaPreferenceRecord,
    ChromaStore,
    ClearOutcome,
    DEFAULT_DATABASE,
    DEFAULT_TENANT,
    EMBEDDING_DIMENSIONS,
    PreferenceScope,
    SetupOutcome,
    VARIANCE_ANNOTATION_THRESHOLD,
    build_integration_test_store,
    rebuild_preference_record,
    setup,
};
pub use file_decision_cache::FileDecisionCache;
pub use heartbeat::probe_chroma_heartbeat;
pub use import_export::{export_events_to_json, migrate_json_to_chroma};

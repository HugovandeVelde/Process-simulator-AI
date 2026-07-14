//! File-backed `DecisionCache` impl. Persists to `<dir>/decisions.jsonl`
//! (append-only JSON Lines). Loaded into an in-memory `HashMap` on `open()`;
//! subsequent `lookup()` calls hit memory only (no IO). `store()` updates
//! memory synchronously and appends to the file via `spawn_blocking` so the
//! caller (the sync `CachingDecisionPolicy::decide`) doesn't block on disk IO.
//!
//! Pivoted from ChromaDB to file-based per Phase 2B spec pass-2:
//! `ChromaStore::upsert_preference` requires an embedding per write
//! (~50ms cost), which defeats the cache's wall-clock value for
//! exact-key lookup. The file backend has zero IO cost on lookup and
//! ~microseconds on store.

use serde::{Deserialize, Serialize};
use simulator_domain::ports::{CachedDecision, DecisionCache};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// File-backed implementation of `DecisionCache`. See module docstring.
pub struct FileDecisionCache {
    path: PathBuf,
    entries: Mutex<HashMap<String, CachedDecision>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedEntry {
    fingerprint: String,
    decision: CachedDecision,
}

impl FileDecisionCache {
    /// Opens (or initializes) the cache file at `<dir>/decisions.jsonl`.
    /// Missing file = cold start. Corrupted lines are skipped with a
    /// stderr warning rather than failing — a single bad line should not
    /// brick the cache. Returns Err only on permission / IO failures
    /// opening or creating the directory.
    pub fn open(dir: impl AsRef<Path>) -> std::io::Result<Self> {
        let dir = dir.as_ref();
        std::fs::create_dir_all(dir)?;
        let path = dir.join("decisions.jsonl");
        let mut map = HashMap::new();
        if path.exists() {
            let file = std::fs::File::open(&path)?;
            for (lineno, line) in BufReader::new(file).lines().enumerate() {
                let line = match line {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("[decision-cache] skipping line {}: {}", lineno + 1, e);
                        continue;
                    }
                };
                if line.trim().is_empty() {
                    continue;
                }
                match serde_json::from_str::<PersistedEntry>(&line) {
                    Ok(entry) => {
                        map.insert(entry.fingerprint, entry.decision);
                    }
                    Err(e) => {
                        eprintln!(
                            "[decision-cache] skipping malformed line {}: {}",
                            lineno + 1,
                            e
                        );
                    }
                }
            }
        }
        Ok(Self {
            path,
            entries: Mutex::new(map),
        })
    }

    /// Returns the on-disk path (for tests + observability).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// In-memory entry count (for tests + observability).
    pub fn len(&self) -> usize {
        self.entries.lock().expect("cache mutex").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait::async_trait]
impl DecisionCache for FileDecisionCache {
    async fn lookup(&self, fingerprint: &str) -> Option<CachedDecision> {
        self.entries
            .lock()
            .expect("cache mutex")
            .get(fingerprint)
            .cloned()
    }

    async fn store(&self, fingerprint: String, decision: CachedDecision) {
        // Update memory FIRST so subsequent lookups (even from the same caller)
        // see the entry even if the disk append is still in flight. The
        // in-memory copy keeps the LLM's full `reason` text — only the
        // persisted line is truncated (see disk-write block below).
        self.entries
            .lock()
            .expect("cache mutex")
            .insert(fingerprint.clone(), decision.clone());

        // Append to disk via spawn_blocking. IO failure must NOT break the
        // simulation — log to stderr and move on. Worst case: the entry
        // survives in memory for this process but gets re-written next time
        // the same fingerprint is computed.
        //
        // Concurrent stores rely on OS-level atomic appends, guaranteed for
        // writes < PIPE_BUF (~4 KB on Linux). We cap the *persisted* `reason`
        // at 2 KB (envelope + fingerprint + numerics still leave headroom)
        // so the line stays well under PIPE_BUF even for verbose LLM output.
        // If this assumption is ever violated — e.g. a Chinese reason hits
        // 4× the byte count of its char count — the load path still tolerates
        // torn writes (malformed lines are skipped on open).
        let path = self.path.clone();
        let mut persisted_decision = decision;
        const MAX_PERSISTED_REASON_BYTES: usize = 2048;
        if persisted_decision.reason.len() > MAX_PERSISTED_REASON_BYTES {
            // Truncate on a UTF-8 boundary so serde_json doesn't emit garbage.
            let mut cut = MAX_PERSISTED_REASON_BYTES;
            while !persisted_decision.reason.is_char_boundary(cut) {
                cut -= 1;
            }
            persisted_decision.reason.truncate(cut);
            persisted_decision.reason.push_str("…[truncated]");
        }
        let entry = PersistedEntry {
            fingerprint,
            decision: persisted_decision,
        };
        let line = match serde_json::to_string(&entry) {
            Ok(s) => s + "\n",
            Err(e) => {
                eprintln!("[decision-cache] serialize failed: {}", e);
                return;
            }
        };
        let _ = tokio::task::spawn_blocking(move || {
            match std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                Ok(mut f) => {
                    if let Err(e) = f.write_all(line.as_bytes()) {
                        eprintln!("[decision-cache] write failed at {:?}: {}", path, e);
                    }
                }
                Err(e) => eprintln!("[decision-cache] open failed at {:?}: {}", path, e),
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn sample_entry(chosen: &str) -> CachedDecision {
        CachedDecision {
            chosen: chosen.into(),
            reason: "test".into(),
            original_latency_ms: 3200,
            cached_at: 1_700_000_000,
            schema_version: 1,
            input_tokens: None,
            output_tokens: None,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn open_missing_file_returns_empty_cache() {
        let tmp = TempDir::new().unwrap();
        let cache = FileDecisionCache::open(tmp.path()).unwrap();
        assert!(cache.is_empty());
        assert!(cache.path().ends_with("decisions.jsonl"));
        // File doesn't exist yet (open() shouldn't create it until first store).
        assert!(!cache.path().exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn store_then_lookup_roundtrips_in_memory() {
        let tmp = TempDir::new().unwrap();
        let cache = FileDecisionCache::open(tmp.path()).unwrap();
        cache.store("fp-1".into(), sample_entry("Yes")).await;
        let got = cache.lookup("fp-1").await.expect("should hit");
        assert_eq!(got.chosen, "Yes");
        assert_eq!(got.original_latency_ms, 3200);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn store_persists_across_reopen() {
        let tmp = TempDir::new().unwrap();
        {
            let cache = FileDecisionCache::open(tmp.path()).unwrap();
            cache.store("fp-1".into(), sample_entry("Yes")).await;
            cache.store("fp-2".into(), sample_entry("No")).await;
            // Drop the cache; reopen below.
        }
        // Give spawn_blocking tasks a moment to flush before we reopen.
        tokio::task::yield_now().await;
        // Re-open the SAME directory — both entries should be present.
        let cache2 = FileDecisionCache::open(tmp.path()).unwrap();
        assert_eq!(cache2.len(), 2);
        assert_eq!(cache2.lookup("fp-1").await.unwrap().chosen, "Yes");
        assert_eq!(cache2.lookup("fp-2").await.unwrap().chosen, "No");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn corrupted_lines_are_skipped_on_load() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("decisions.jsonl");
        std::fs::create_dir_all(tmp.path()).unwrap();
        std::fs::write(
            &path,
            r#"{"fingerprint":"good-1","decision":{"chosen":"A","reason":"r","original_latency_ms":100,"cached_at":1,"schema_version":1}}
not-json-at-all
{"fingerprint":"good-2","decision":{"chosen":"B","reason":"r","original_latency_ms":200,"cached_at":2,"schema_version":1}}
"#,
        )
        .unwrap();
        let cache = FileDecisionCache::open(tmp.path()).unwrap();
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.lookup("good-1").await.unwrap().chosen, "A");
        assert_eq!(cache.lookup("good-2").await.unwrap().chosen, "B");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_stores_do_not_lose_entries() {
        let tmp = TempDir::new().unwrap();
        let cache = std::sync::Arc::new(FileDecisionCache::open(tmp.path()).unwrap());
        let mut handles = Vec::new();
        for i in 0..20 {
            let cache_ref = cache.clone();
            handles.push(tokio::spawn(async move {
                cache_ref
                    .store(format!("fp-{}", i), sample_entry(&format!("v{}", i)))
                    .await;
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        assert_eq!(cache.len(), 20);
        // Reopen to verify all 20 hit disk.
        let path = cache.path().parent().unwrap().to_owned();
        drop(cache);
        let cache2 = FileDecisionCache::open(&path).unwrap();
        assert_eq!(cache2.len(), 20);
    }

}

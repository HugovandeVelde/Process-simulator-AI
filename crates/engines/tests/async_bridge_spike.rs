//! Phase 2A pre-implementation spike (spec §4.5 mandate).
//!
//! Validates the load-bearing technical risk of Phase 2A: whether
//! `block_in_place + buffer_unordered + spawn_blocking + inner block_in_place`
//! composes without deadlock. If this test fails, Phase 2A's chosen design
//! must change — see spec §4.5 for the rejected alternatives.
//!
//! KEEP this test as a regression net even after Phase 2A ships, so any
//! future tokio version bump that breaks the composition surfaces here.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::stream::StreamExt;

/// Async work the inner block_on will drive — simulates Ollama call cost.
async fn mock_inner_async_work(work_id: usize) -> usize {
    tokio::time::sleep(Duration::from_millis(50)).await;
    work_id * 2
}

/// Sync function that bridges to async via the inner block_in_place
/// pattern — mirrors `OllamaDecisionPolicy::decide` from Phase 1.
fn sync_function_that_bridges_to_async(work_id: usize) -> usize {
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(mock_inner_async_work(work_id))
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn async_bridge_composition_does_not_deadlock() {
    const N_WORKERS: usize = 10;
    const MAX_CONCURRENCY: usize = 4;

    let completed = Arc::new(AtomicUsize::new(0));

    // OUTER: block_in_place + block_on (engine-entry pattern).
    // We're already inside #[tokio::test(multi_thread)], so block_in_place is valid.
    let results: Vec<usize> = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            // MIDDLE: futures::stream::buffer_unordered for concurrent iteration.
            futures::stream::iter(0..N_WORKERS)
                .map(|i| {
                    let completed = completed.clone();
                    async move {
                        // INNER WRAPPER: spawn_blocking gives the sync work
                        // its own tokio blocking-pool thread.
                        let result = tokio::task::spawn_blocking(move || {
                            // INNER BRIDGE: sync_function_that_bridges_to_async
                            // does block_in_place + block_on internally —
                            // this is the second nested block_in_place call.
                            sync_function_that_bridges_to_async(i)
                        })
                        .await
                        .expect("spawn_blocking joined");
                        completed.fetch_add(1, Ordering::Relaxed);
                        result
                    }
                })
                .buffer_unordered(MAX_CONCURRENCY)
                .collect()
                .await
        })
    });

    assert_eq!(
        completed.load(Ordering::Relaxed),
        N_WORKERS,
        "expected all {} workers to complete, got {}",
        N_WORKERS,
        completed.load(Ordering::Relaxed)
    );
    assert_eq!(results.len(), N_WORKERS);

    // Results may complete out of order; sort then compare.
    let mut sorted = results.clone();
    sorted.sort();
    let expected: Vec<usize> = (0..N_WORKERS).map(|i| i * 2).collect();
    assert_eq!(sorted, expected, "results don't match expected outputs");
}

/// Smoke check that buffer_unordered actually limits concurrency.
/// If buffer_unordered is broken or our usage is wrong, max_in_flight
/// would exceed MAX_CONCURRENCY.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn buffer_unordered_respects_concurrency_limit() {
    const N_WORKERS: usize = 20;
    const MAX_CONCURRENCY: usize = 3;

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_observed = Arc::new(AtomicUsize::new(0));

    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            futures::stream::iter(0..N_WORKERS)
                .map(|_i| {
                    let in_flight = in_flight.clone();
                    let max_observed = max_observed.clone();
                    async move {
                        let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        max_observed.fetch_max(now, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                    }
                })
                .buffer_unordered(MAX_CONCURRENCY)
                .collect::<Vec<_>>()
                .await;
        })
    });

    let max = max_observed.load(Ordering::SeqCst);
    assert!(
        max <= MAX_CONCURRENCY,
        "max_in_flight {} exceeded MAX_CONCURRENCY {}",
        max,
        MAX_CONCURRENCY
    );
    // Also confirm we actually achieved parallelism (not always 1).
    assert!(
        max >= 2,
        "max_in_flight only reached {}; expected >=2 to confirm parallelism",
        max
    );
}

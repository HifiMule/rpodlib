// SPDX-License-Identifier: LGPL-2.1-or-later
//
// Copyright (C) 2026 rpodlib contributors.
// Ported from the gtkpod libgpod library (LGPL-2.1-or-later).
//
// This file is free software; you can redistribute it and/or modify it
// under the terms of the GNU Lesser General Public License as published
// by the Free Software Foundation; either version 2.1 of the License,
// or (at your option) any later version.
//
// This file is distributed in the hope that it will be useful, but
// WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU
// Lesser General Public License for more details.
//
// You should have received a copy of the GNU Lesser General Public
// License along with this code; if not, see <https://www.gnu.org/licenses/>.

//! Bounded, ordered batch retrieval using the database's shared pixel cache.

use super::ItunesDb;
use crate::image::OwnedThumbnailPixels;
use crate::Result;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

/// One track preview request, with the same bounds as the scalar getter.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackThumbnailRequest {
    pub track_id: u32,
    pub width: i32,
    pub height: i32,
}

/// A successful shared RGB snapshot, absent artwork, or a request-specific error.
pub type TrackThumbnailResult = Result<Option<Arc<OwnedThumbnailPixels>>>;

impl ItunesDb {
    /// Retrieve previews in input order, including duplicates and failures.
    ///
    /// Each request has the same semantics as [Self::track_thumbnail_shared].
    /// The caller participates in the work; at most `max_workers` requests
    /// execute at once, capped by the available CPUs and request count.
    /// A limit of one runs inline, and an empty batch does no work.
    /// If a worker cannot be spawned, the remaining workers finish the batch.
    ///
    /// Results share this database's normal cache. The limit applies to this
    /// batch alone, not other concurrent callers. With a configured database
    /// byte budget, collected results retain shared reservations until return.
    /// Matching outputs reuse admission; an already admitted flight may finish
    /// without needing any more capacity. Distinct cold requests that cannot
    /// be admitted report a budget error rather than
    /// waiting on reservations the collector itself may hold. Use streaming
    /// retrieval for backpressure without accumulating a complete result vector.
    /// Returned snapshots are not tracked after the call.
    pub fn track_thumbnails_shared(
        &self,
        requests: &[TrackThumbnailRequest],
        max_workers: NonZeroUsize,
    ) -> Vec<TrackThumbnailResult> {
        let workers = worker_count(requests.len(), max_workers);
        if self.artwork_cache.memory_limit().is_none() {
            return ordered_map(requests, workers, |request| {
                self.track_thumbnail_shared(request.track_id, request.width, request.height)
            });
        }
        // Never wait while earlier results in this or another collector may
        // occupy the shared budget. Hold successful reservations until the
        // complete ordered output has been assembled.
        let (results, permits): (Vec<_>, Vec<_>) = ordered_map(requests, workers, |request| {
            self.track_thumbnail_shared_reserved(
                request.track_id,
                request.width,
                request.height,
                false,
            )
        })
        .into_iter()
        .unzip();
        drop(permits);
        results
    }
}

pub(super) fn worker_count(count: usize, max_workers: NonZeroUsize) -> usize {
    max_workers
        .get()
        .min(std::thread::available_parallelism().map_or(1, NonZeroUsize::get))
        .min(count)
}

/// Dynamically claim individual indices rather than statically partitioning
/// work: expensive resizes, cache hits and missing tracks have unequal costs.
fn ordered_map<T: Sync, R: Send + Sync>(
    requests: &[T],
    workers: usize,
    run: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    if requests.is_empty() || workers <= 1 {
        return requests.iter().map(run).collect();
    }
    let next = AtomicUsize::new(0);
    let results: Vec<OnceLock<R>> = (0..requests.len()).map(|_| OnceLock::new()).collect();
    let work = || {
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(request) = requests.get(index) else {
                break;
            };
            // Each index is claimed once. The result is published only to its
            // own slot; no lock is held during the operation.
            assert!(results[index].set(run(request)).is_ok());
        }
    };
    std::thread::scope(|scope| {
        // Count the calling thread toward the limit. On OS resource exhaustion
        // stop spawning and use the workers that already started.
        for _ in 1..workers {
            if std::thread::Builder::new()
                .spawn_scoped(scope, &work)
                .is_err()
            {
                break;
            }
        }
        work();
    });
    results
        .into_iter()
        .map(|slot| slot.into_inner().expect("each request has a result"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn thumbnail_batch_worker_bound_and_input_order() {
        let requests: Vec<_> = (0..32).collect();
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let calls: Vec<_> = (0..requests.len()).map(|_| AtomicUsize::new(0)).collect();
        let (ready, entered) = mpsc::channel();
        let gates: Vec<_> = (0..2).map(|_| mpsc::channel()).collect();
        let (release, proceed): (Vec<_>, Vec<_>) = gates.into_iter().unzip();
        let proceed: Vec<_> = proceed.into_iter().map(std::sync::Mutex::new).collect();
        std::thread::scope(|scope| {
            let job = scope.spawn(|| {
                ordered_map(&requests, 2, |&i| {
                    calls[i].fetch_add(1, Ordering::Relaxed);
                    let n = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(n, Ordering::SeqCst);
                    ready.send(i).unwrap();
                    if i < 2 {
                        proceed[i]
                            .lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(10))
                            .unwrap();
                    }
                    active.fetch_sub(1, Ordering::SeqCst);
                    i * 7
                })
            });
            // Hold the first two tasks open to prove actual overlap and ensure
            // the bound is tested without relying on workload timings.
            let mut first = [
                entered.recv_timeout(Duration::from_secs(10)).unwrap(),
                entered.recv_timeout(Duration::from_secs(10)).unwrap(),
            ];
            first.sort_unstable();
            assert_eq!(first, [0, 1]);
            assert_eq!(active.load(Ordering::SeqCst), 2);
            // Let request 1 finish while request 0 is still blocked. Its
            // worker must claim every remaining task rather than waiting
            // for a static partition or the earlier result.
            release[1].send(()).unwrap();
            for expected in 2..requests.len() {
                assert_eq!(
                    entered.recv_timeout(Duration::from_secs(10)).unwrap(),
                    expected
                );
            }
            release[0].send(()).unwrap();
            assert_eq!(
                job.join().unwrap(),
                requests.iter().map(|i| i * 7).collect::<Vec<_>>()
            );
        });
        assert_eq!(peak.load(Ordering::SeqCst), 2);
        assert!(calls.iter().all(|count| count.load(Ordering::Relaxed) == 1));
    }

    #[test]
    fn thumbnail_batch_empty_and_single_worker_run_inline() {
        let caller = std::thread::current().id();
        assert!(ordered_map::<u32, u32>(&[], 0, |_| panic!("empty work")).is_empty());
        assert_eq!(
            ordered_map(&[2, 1, 2], 1, |i| {
                assert_eq!(std::thread::current().id(), caller);
                *i
            }),
            [2, 1, 2]
        );
        let db = ItunesDb::new();
        assert!(db
            .track_thumbnails_shared(&[], NonZeroUsize::MAX)
            .is_empty());
        let results = db.track_thumbnails_shared(
            &[TrackThumbnailRequest {
                track_id: 1,
                width: 0,
                height: 0,
            }],
            NonZeroUsize::MAX,
        );
        assert!(matches!(results.as_slice(), [Ok(None)]));
    }
}

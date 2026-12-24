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

//! Byte-budgeted thumbnail delivery with scoped workers and backpressure.

use super::{itunes_err, ItunesDb, TrackThumbnailRequest, TrackThumbnailResult};
use crate::Result;
use std::num::NonZeroUsize;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Condvar, Mutex};

/// Output size known from a stored record, bounded by encoded-image request
/// dimensions, or unknown until an encoded image is decoded.
#[derive(Clone, Copy)]
pub(super) enum OutputSize {
    /// Native output and extra peak working bytes; the per-batch allowance
    /// covers only output, while the database reserves both atomically.
    Native {
        output: usize,
        working: usize,
    },
    AtMost(usize),
    Unknown,
}

struct Budget<'a> {
    database: Option<&'a super::ArtworkCache>,
    limit: usize,
    state: Mutex<BudgetState>,
    changed: Condvar,
}

struct BudgetState {
    remaining: usize,
    cancelled: bool,
}

impl<'a> Budget<'a> {
    fn new(limit: usize) -> Self {
        Self {
            database: None,
            limit,
            state: Mutex::new(BudgetState {
                remaining: limit,
                cancelled: false,
            }),
            changed: Condvar::new(),
        }
    }

    fn for_database(limit: usize, database: &'a super::ArtworkCache) -> Self {
        Self {
            database: Some(database),
            ..Self::new(limit)
        }
    }

    fn reserve(&self, size: OutputSize) -> Result<Permit<'_>> {
        let bytes = match size {
            OutputSize::Native { output: bytes, .. } if bytes > self.limit => {
                return Err(itunes_err("thumbnail exceeds batch RGB byte budget"));
            }
            OutputSize::Native { output: bytes, .. } => bytes,
            OutputSize::AtMost(bytes) => bytes.min(self.limit),
            OutputSize::Unknown => self.limit,
        };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !state.cancelled && state.remaining < bytes {
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if state.cancelled {
            return Err(itunes_err("thumbnail batch cancelled"));
        }
        state.remaining -= bytes;
        Ok(Permit {
            budget: self,
            bytes,
        })
    }

    fn cancelled(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancelled
    }

    fn cancel(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancelled = true;
        self.changed.notify_all();
        if let Some(database) = self.database {
            database.wake_budget_waiters();
        }
    }
}

struct Permit<'a> {
    budget: &'a Budget<'a>,
    bytes: usize,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut state = self.budget.state.lock().unwrap_or_else(|e| e.into_inner());
        state.remaining += self.bytes;
        self.budget.changed.notify_all();
    }
}

// Also wake reservation waiters if the visitor unwinds. The receiver is
// dropped before the scope joins workers, releasing blocked channel sends.
struct CancelOnDrop<'a>(&'a Budget<'a>);
impl Drop for CancelOnDrop<'_> {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl ItunesDb {
    /// Deliver individual results on the calling thread, in completion order.
    /// The index identifies the original request, including duplicates.
    /// Return `ControlFlow::Break(())` to stop; the return value is the number
    /// of delivered results. Already running decodes may finish before return.
    ///
    /// The nonzero byte budget bounds the sum of reserved logical output RGB
    /// bytes for active retrievals and results waiting for or inside the
    /// visitor. Known oversized stored previews fail before decoding. Encoded
    /// images reserve up to their requested bounds, or the whole budget for
    /// native-size requests; the RGB copy is checked against that reservation.
    /// A slow visitor applies backpressure. No complete result vector is built.
    ///
    /// This per-call limit excludes the LRU, decoder scratch, and snapshots
    /// cloned by the visitor. A configured database-wide budget is enforced
    /// additionally, including native working buffers, retained LRU bytes and
    /// other concurrent calls. Matching results share their database-wide
    /// charge, but each request still reserves its own per-call RGB allowance.
    /// The visitor must not synchronously re-enter thumbnail retrieval on the
    /// same budgeted database: its reservation is held until it returns.
    /// Worker count is capped by available CPUs and request count; one worker
    /// runs inline. Worker creation failure reduces concurrency.
    pub fn stream_track_thumbnails(
        &self,
        requests: &[TrackThumbnailRequest],
        max_workers: NonZeroUsize,
        max_rgb_bytes: NonZeroUsize,
        mut visitor: impl FnMut(usize, &TrackThumbnailResult) -> ControlFlow<()>,
    ) -> usize {
        let workers = super::thumbnail_batch::worker_count(requests.len(), max_workers);
        let budget = Budget::for_database(max_rgb_bytes.get(), &self.artwork_cache);
        stream_map(
            requests.len(),
            workers,
            &budget,
            |index, reserve| {
                let request = requests[index];
                Self::split_leased(self.track_thumbnail_shared_budgeted(
                    request.track_id,
                    request.width,
                    request.height,
                    Some(reserve),
                    true,
                    &|| budget.cancelled(),
                ))
            },
            |index, (result, _global)| visitor(index, result),
        )
    }
}

/// Each worker carries its reservation along with its result until the visitor
/// returns. A rendezvous channel prevents any unbounded queue of completions.
fn stream_map<R: Send>(
    count: usize,
    workers: usize,
    budget: &Budget,
    run: impl Fn(usize, &mut dyn FnMut(OutputSize) -> Result<usize>) -> R + Sync,
    mut visitor: impl FnMut(usize, &R) -> ControlFlow<()>,
) -> usize {
    if count == 0 {
        return 0;
    }
    let retrieve = |index| {
        let mut permit = None;
        let result = run(index, &mut |size| {
            assert!(permit.is_none(), "one RGB reservation per request");
            let reserved = budget.reserve(size)?;
            let bytes = reserved.bytes;
            permit = Some(reserved);
            Ok(bytes)
        });
        (index, result, permit)
    };
    let mut delivered = 0;
    let mut emit = |(index, result, permit)| {
        // Keep the reservation until the callback and result are finished.
        delivered += 1;
        let flow = visitor(index, &result);
        if flow.is_break() {
            budget.cancel();
        }
        drop(result);
        drop(permit);
        flow
    };
    if workers <= 1 {
        for index in 0..count {
            if emit(retrieve(index)).is_break() {
                break;
            }
        }
    } else {
        let next = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let (send, receive) = mpsc::sync_channel(0);
            let _cancel = CancelOnDrop(budget);
            let mut spawned = 0;
            for _ in 0..workers {
                let send = send.clone();
                let next = &next;
                let retrieve = &retrieve;
                if std::thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        while !budget.cancelled() {
                            let index = next.fetch_add(1, Ordering::Relaxed);
                            if index >= count {
                                break;
                            }
                            if send.send(retrieve(index)).is_err() {
                                break;
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
                spawned += 1;
            }
            drop(send);
            if spawned == 0 {
                // No worker could start; process on the calling thread.
                for index in 0..count {
                    if emit(retrieve(index)).is_break() {
                        break;
                    }
                }
            } else {
                for result in receive.iter() {
                    if emit(result).is_break() {
                        break;
                    }
                }
            }
        });
    }
    delivered
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn database_thumbnail_budget_cancel_wakes_waiter_without_other_permit_release() {
        let mut artwork = super::super::ArtworkCache::default();
        artwork.set_memory_limit(NonZeroUsize::new(6));
        let held = artwork
            .test_reservation(
                1,
                OutputSize::Native {
                    output: 6,
                    working: 0,
                },
                None,
                true,
                &|| false,
            )
            .unwrap()
            .unwrap();
        let budget = Budget::for_database(12, &artwork);
        let (waiting, arrived) = mpsc::channel();
        let arrived = Mutex::new(arrived);
        let delivered = stream_map(
            2,
            2,
            &budget,
            |index, reserve| -> Result<_> {
                if index == 0 {
                    let local = reserve(OutputSize::Native {
                        output: 2,
                        working: 4,
                    })?;
                    artwork.test_reservation(
                        2,
                        OutputSize::Native {
                            output: 2,
                            working: 4,
                        },
                        Some(local),
                        true,
                        &|| {
                            let cancelled = budget.cancelled();
                            let _ = waiting.send(());
                            cancelled
                        },
                    )
                } else {
                    arrived
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap();
                    Ok(None)
                }
            },
            |index, result| {
                assert_eq!(index, 1);
                assert!(matches!(result, Ok(None)));
                ControlFlow::Break(())
            },
        );
        assert_eq!(delivered, 1);
        assert_eq!(artwork.memory_usage().active_rgb_bytes, 6);
        drop(held);
        assert_eq!(artwork.memory_usage().active_rgb_bytes, 0);
    }

    #[test]
    fn thumbnail_stream_budget_backpressures_before_work_and_releases_after_visit() {
        let budget = Budget::new(10);
        let started = AtomicUsize::new(0);
        let mut visited = Vec::new();
        let caller = std::thread::current().id();
        let delivered = stream_map(
            32,
            4,
            &budget,
            |index, reserve| -> Result<_> {
                let allowed = reserve(OutputSize::Native {
                    output: 6,
                    working: 0,
                })?;
                assert_eq!(allowed, 6);
                started.fetch_add(1, Ordering::SeqCst);
                Ok(vec![index as u8; 6])
            },
            |index, result| {
                assert_eq!(std::thread::current().id(), caller);
                assert_eq!(result.as_ref().unwrap(), &vec![index as u8; 6]);
                assert_eq!(budget.state.lock().unwrap().remaining, 4);
                // No second six-byte allocation can begin until this
                // visitor finishes and releases the current reservation.
                assert_eq!(started.load(Ordering::SeqCst), visited.len() + 1);
                visited.push(index);
                ControlFlow::Continue(())
            },
        );
        assert_eq!(delivered, 32);
        visited.sort_unstable();
        assert_eq!(visited, (0..32).collect::<Vec<_>>());
        assert_eq!(budget.state.lock().unwrap().remaining, 10);
    }

    #[test]
    fn thumbnail_stream_delivers_completed_work_before_earlier_slow_request() {
        let budget = Budget::new(12);
        let (slow_started, slow_ready) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        let slow_ready = Mutex::new(slow_ready);
        let proceed = Mutex::new(proceed);
        let mut order = Vec::new();
        let delivered = stream_map(
            2,
            2,
            &budget,
            |index, reserve| -> Result<_> {
                reserve(OutputSize::Native {
                    output: 6,
                    working: 0,
                })?;
                if index == 0 {
                    slow_started.send(()).unwrap();
                    proceed
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap();
                } else {
                    slow_ready
                        .lock()
                        .unwrap()
                        .recv_timeout(Duration::from_secs(10))
                        .unwrap();
                }
                Ok(index)
            },
            |index, result| {
                assert_eq!(*result.as_ref().unwrap(), index);
                order.push(index);
                if index == 1 {
                    assert_eq!(budget.state.lock().unwrap().remaining, 0);
                    release.send(()).unwrap();
                }
                ControlFlow::Continue(())
            },
        );
        assert_eq!(delivered, 2);
        assert_eq!(order, [1, 0]);
        assert_eq!(budget.state.lock().unwrap().remaining, 12);
    }

    #[test]
    fn thumbnail_stream_stop_and_panic_wake_budget_waiters() {
        let budget = Budget::new(6);
        let started = AtomicUsize::new(0);
        let delivered = stream_map(
            20,
            4,
            &budget,
            |_, reserve| -> Result<_> {
                reserve(OutputSize::Native {
                    output: 6,
                    working: 0,
                })?;
                started.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            |_, result| {
                assert!(result.is_ok());
                ControlFlow::Break(())
            },
        );
        assert_eq!(delivered, 1);
        assert_eq!(started.load(Ordering::SeqCst), 1);
        assert_eq!(budget.state.lock().unwrap().remaining, 6);

        let budget = Budget::new(6);
        let panic = std::panic::catch_unwind(|| {
            stream_map(
                20,
                4,
                &budget,
                |_, reserve| {
                    reserve(OutputSize::Native {
                        output: 6,
                        working: 0,
                    })
                },
                |_, _| panic!("visitor panicked"),
            );
        });
        assert!(panic.is_err());
        assert_eq!(budget.state.lock().unwrap().remaining, 6);
    }

    #[test]
    fn thumbnail_stream_reservations_reject_exact_oversize_and_bound_unknown() {
        let budget = Budget::new(12);
        assert!(budget
            .reserve(OutputSize::Native {
                output: 13,
                working: 0
            })
            .is_err());
        assert_eq!(budget.state.lock().unwrap().remaining, 12);
        assert_eq!(budget.reserve(OutputSize::AtMost(5)).unwrap().bytes, 5);
        assert_eq!(budget.reserve(OutputSize::AtMost(20)).unwrap().bytes, 12);
        assert_eq!(budget.reserve(OutputSize::Unknown).unwrap().bytes, 12);
        assert_eq!(budget.state.lock().unwrap().remaining, 12);
        let mut visited = 0;
        assert_eq!(
            stream_map(0, 0, &budget, |_, _| (), |_, _| { panic!("empty visitor") }),
            0
        );
        assert_eq!(
            stream_map(
                2,
                1,
                &budget,
                |i, reserve| {
                    reserve(OutputSize::Native {
                        output: 13,
                        working: 0,
                    })
                    .map(|_| i)
                },
                |_, result| {
                    assert!(result.is_err());
                    visited += 1;
                    ControlFlow::Continue(())
                }
            ),
            2
        );
        assert_eq!(visited, 2);
    }
}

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

//! Bounded LRU shared by decoded track images and their scaled previews.
use super::{ArtworkCache, Stamp, ThumbnailMemoryUsage};
use crate::image::preview::{preview_path, resize, PreviewRequest};
use crate::image::{IpodImageItem, OwnedThumbnailPixels};
use crate::itunesdb::thumbnail_stream::OutputSize;
use crate::{Result, Thumb};
use std::borrow::Cow;
use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};

const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 128;
type Pixels = Arc<OwnedThumbnailPixels>;
type Target = Option<(usize, usize)>;

struct ResizeInput<'a> {
    rgb: usize,
    packed: usize,
    decode: &'a dyn Fn() -> Result<Pixels>,
}

#[derive(PartialEq)]
enum Source<'a> {
    Stored(Stamp, IpodImageItem),
    File(Stamp),
    Memory(Cow<'a, [u8]>),
    Pixbuf(PixbufSource),
}

#[derive(Clone)]
struct PixbufSource(Weak<OwnedThumbnailPixels>);

impl PartialEq for PixbufSource {
    fn eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

impl Source<'_> {
    fn stamp(&self) -> Option<&Stamp> {
        match self {
            Self::Stored(stamp, _) | Self::File(stamp) => Some(stamp),
            Self::Memory(_) | Self::Pixbuf(_) => None,
        }
    }

    fn key(&self) -> Arc<Source<'static>> {
        Arc::new(match self {
            Self::Stored(s, record) => Source::Stored(s.clone(), record.clone()),
            Self::File(s) => Source::File(s.clone()),
            Self::Memory(data) => Source::Memory(Cow::Owned(data.to_vec())),
            Self::Pixbuf(source) => Source::Pixbuf(source.clone()),
        })
    }

    fn cost(&self) -> usize {
        match self {
            Self::Memory(data) => data.len(),
            Self::Stored(s, _) | Self::File(s) => s.path.as_os_str().len(),
            // The track owns these immutable pixels. A weak identity key
            // prevents address reuse without retaining the source buffer.
            Self::Pixbuf(_) => 0,
        }
    }

    fn validate_stamp(&self) -> Result<()> {
        if let Some(stamp) = self.stamp() {
            if Stamp::read(&stamp.path)? != *stamp {
                return Err(super::itunes_err("thumbnail source changed while decoding"));
            }
        }
        Ok(())
    }
}

struct Entry {
    source: Arc<Source<'static>>,
    target: Target,
    pixels: Pixels,
}

// Only active callers own a flight. A completed or unwound flight leaves no
// retained source or pixel buffer in the registry.
struct Flight {
    source: Arc<Source<'static>>,
    target: Target,
    result: Mutex<Option<Pixels>>,
}

#[derive(Default)]
pub(super) struct PixelCache {
    limit: Option<NonZeroUsize>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    generation: Arc<()>,
    active: usize,
    claims: Vec<Claim>,
    flights: Vec<Weak<Flight>>,
    entries: VecDeque<Entry>,
    bytes: usize,
}

// A single database charge for an admitted output (or its cold working
// peak). The leader publishes pixels; all consumers own a reference to the
// claim until delivery. Generation is part of the key, even after clear.
struct Claim {
    id: Arc<()>,
    generation: Arc<()>,
    source: Arc<Source<'static>>,
    target: Target,
    charge: usize,
    users: usize,
    pixels: Option<Pixels>,
}

impl Claim {
    fn join<'a>(&mut self, cache: &'a PixelCache) -> SharedOutputPermit<'a> {
        self.users += 1;
        SharedOutputPermit {
            cache,
            id: self.id.clone(),
            leader: false,
        }
    }
}

/// Retain an admitted shared result until the final delivery finishes.
pub(in crate::itunesdb) struct SharedOutputPermit<'a> {
    cache: &'a PixelCache,
    id: Arc<()>,
    leader: bool,
}

impl Drop for SharedOutputPermit<'_> {
    fn drop(&mut self) {
        let mut state = self.cache.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pos) = state
            .claims
            .iter()
            .position(|c| Arc::ptr_eq(&c.id, &self.id))
        else {
            return; // the failed leader already removed this claim
        };
        let claim = &mut state.claims[pos];
        claim.users -= 1;
        if claim.users == 0 || (self.leader && claim.pixels.is_none()) {
            let claim = state.claims.swap_remove(pos);
            state.active -= claim.charge;
            if Arc::ptr_eq(&claim.generation, &state.generation) {
                if let Some(pixels) = claim.pixels {
                    let cap = (self.cache.limit.unwrap().get() - state.active).min(MAX_BYTES);
                    state.insert(&claim.source, claim.target, &pixels, cap);
                }
            }
        }
        self.cache.changed.notify_all();
    }
}

pub(in crate::itunesdb) type LeasedPixels<'a> = (Pixels, Option<SharedOutputPermit<'a>>);

impl State {
    fn claim_index(
        &self,
        generation: &Arc<()>,
        source: &Source<'_>,
        target: Target,
    ) -> Option<usize> {
        self.claims.iter().position(|claim| {
            Arc::ptr_eq(generation, &claim.generation)
                && claim.target == target
                && claim.source.as_ref() == source
        })
    }

    fn begin_claim<'a>(
        &mut self,
        cache: &'a PixelCache,
        generation: &Arc<()>,
        source: Arc<Source<'static>>,
        target: Target,
        charge: usize,
        pixels: Option<Pixels>,
    ) -> SharedOutputPermit<'a> {
        let id = Arc::new(());
        let leader = pixels.is_none();
        self.active += charge;
        self.claims.push(Claim {
            id: id.clone(),
            generation: generation.clone(),
            source,
            target,
            charge,
            users: 1,
            pixels,
        });
        SharedOutputPermit { cache, id, leader }
    }

    fn set_charge(&mut self, permit: &SharedOutputPermit<'_>, charge: usize) -> &mut Claim {
        let claim = self
            .claims
            .iter_mut()
            .find(|c| Arc::ptr_eq(&c.id, &permit.id))
            .unwrap();
        self.active = self.active - claim.charge + charge;
        claim.charge = charge;
        claim
    }

    fn take(&mut self, source: &Source<'_>, target: Target) -> Option<Entry> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.target == target && e.source.as_ref() == source)?;
        let entry = self.entries.remove(pos)?;
        self.bytes -= entry.source.cost() + entry.pixels.pixels.capacity();
        Some(entry)
    }

    fn get(&mut self, source: &Source<'_>, target: Target) -> Option<Pixels> {
        let pos = self
            .entries
            .iter()
            .position(|e| e.target == target && e.source.as_ref() == source)?;
        let entry = self.entries.remove(pos)?;
        let result = Arc::clone(&entry.pixels);
        self.entries.push_front(entry);
        Some(result)
    }

    fn evict_one(&mut self) {
        let evicted = self
            .entries
            .pop_back()
            .expect("nonempty cache over capacity");
        self.bytes -= evicted.source.cost() + evicted.pixels.pixels.capacity();
    }

    fn evict_to(&mut self, max_bytes: usize) {
        while self.bytes > max_bytes {
            self.evict_one();
        }
    }

    fn insert(
        &mut self,
        source: &Arc<Source<'static>>,
        target: Target,
        pixels: &Pixels,
        cap: usize,
    ) {
        let cost = source.cost().saturating_add(pixels.pixels.capacity());
        if cost > cap || source.stamp().is_some_and(|s| s.modified.is_none()) {
            return;
        }
        self.take(source, target);
        self.evict_to(cap - cost);
        while self.entries.len() >= MAX_ENTRIES {
            self.evict_one();
        }
        self.entries.push_front(Entry {
            source: Arc::clone(source),
            target,
            pixels: Arc::clone(pixels),
        });
        self.bytes += cost;
    }
}

impl PixelCache {
    pub(super) fn with_limit(limit: Option<NonZeroUsize>) -> Self {
        Self {
            limit,
            ..Default::default()
        }
    }

    pub(super) fn limit(&self) -> Option<NonZeroUsize> {
        self.limit
    }

    pub(super) fn set_limit(&mut self, limit: Option<NonZeroUsize>) {
        self.limit = limit;
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        // Exclusive access excludes outstanding retrieval permits.
        debug_assert_eq!(state.active, 0);
        state.evict_to(limit.map_or(MAX_BYTES, |limit| limit.get().min(MAX_BYTES)));
    }

    pub(super) fn usage(&self) -> ThumbnailMemoryUsage {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        ThumbnailMemoryUsage {
            limit_bytes: self.limit,
            active_rgb_bytes: state.active,
            cached_bytes: state.bytes,
        }
    }

    fn allocation(
        size: OutputSize,
        local_cap: Option<usize>,
        limit: usize,
    ) -> Result<(usize, usize)> {
        let cap = limit.min(local_cap.unwrap_or(usize::MAX));
        let bytes = match size {
            OutputSize::Native { output: bytes, .. } if bytes > cap => {
                return Err(super::itunes_err(
                    "thumbnail exceeds database RGB byte budget",
                ));
            }
            OutputSize::Native { output: bytes, .. } => bytes,
            OutputSize::AtMost(bytes) => bytes.min(cap),
            OutputSize::Unknown => cap,
        };
        let working = match size {
            OutputSize::Native { working, .. } => working,
            _ => 0,
        };
        bytes
            .checked_add(working)
            .filter(|&total| total <= limit)
            .ok_or_else(|| super::itunes_err("thumbnail exceeds database working byte budget"))?;
        Ok((bytes, working))
    }

    fn wait_for_claim(
        &self,
        mut state: MutexGuard<'_, State>,
        permit: &SharedOutputPermit<'_>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Pixels>> {
        loop {
            if cancelled() {
                return Err(super::itunes_err("thumbnail batch cancelled"));
            }
            match state.claims.iter().find(|c| Arc::ptr_eq(&c.id, &permit.id)) {
                Some(claim) => {
                    if let Some(pixels) = &claim.pixels {
                        return Ok(Some(pixels.clone()));
                    }
                }
                None => return Ok(None), // failed leader: retry normal admission
            }
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn load_leased<'a>(
        &'a self,
        generation: &Arc<()>,
        source: &Source<'_>,
        target: Target,
        size: OutputSize,
        local_cap: Option<usize>,
        wait: bool,
        cancelled: &dyn Fn() -> bool,
        decode: impl FnOnce(Option<usize>, Option<Pixels>) -> Result<Pixels>,
    ) -> Result<LeasedPixels<'a>> {
        self.load_claim(
            generation, source, target, size, local_cap, wait, cancelled, None, decode,
        )
    }

    /// Admit the output and any new native work together. An existing native
    /// claim pays for its own RGB while a resize holds a reference to it.
    fn load_claim<'a>(
        &'a self,
        generation: &Arc<()>,
        source: &Source<'_>,
        target: Target,
        size: OutputSize,
        local_cap: Option<usize>,
        wait: bool,
        cancelled: &dyn Fn() -> bool,
        input: Option<ResizeInput<'_>>,
        decode: impl FnOnce(Option<usize>, Option<Pixels>) -> Result<Pixels>,
    ) -> Result<LeasedPixels<'a>> {
        let Some(limit) = self.limit.map(NonZeroUsize::get) else {
            return Ok((decode(local_cap, None)?, None));
        };
        let output_cap = local_cap.unwrap_or(usize::MAX).min(limit);
        let mut native_waiter = None;
        loop {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if cancelled() {
                return Err(super::itunes_err("thumbnail batch cancelled"));
            }
            if let Some(index) = state.claim_index(generation, source, target) {
                let permit = state.claims[index].join(self);
                if let Some(pixels) = self.wait_for_claim(state, &permit, cancelled)? {
                    if pixels.pixels.len() > output_cap {
                        return Err(super::itunes_err("thumbnail exceeds batch RGB byte budget"));
                    }
                    return Ok((pixels, Some(permit)));
                }
                continue;
            }

            let current = Arc::ptr_eq(generation, &state.generation);
            if current {
                if let Some(hit) = state
                    .entries
                    .iter()
                    .find(|e| e.target == target && e.source.as_ref() == source)
                {
                    if hit.pixels.pixels.len() > output_cap {
                        return Err(super::itunes_err("thumbnail exceeds batch RGB byte budget"));
                    }
                    let hit = state.take(source, target).unwrap();
                    let pixels = hit.pixels.clone();
                    let permit = state.begin_claim(
                        self,
                        generation,
                        hit.source,
                        target,
                        pixels.pixels.len(),
                        Some(hit.pixels),
                    );
                    return Ok((pixels, Some(permit)));
                }
            }

            let mut native_index = None;
            let mut cached_native = false;
            let (output, working) =
                if let (Some(input), OutputSize::Native { output, .. }) = (&input, size) {
                    // Both buffers must fit during resizing, even when the native
                    // bytes are already charged to another caller.
                    Self::allocation(
                        OutputSize::Native {
                            output,
                            working: input.rgb,
                        },
                        local_cap,
                        limit,
                    )?;
                    native_index = state.claim_index(generation, source, None);
                    if let Some(index) = native_index {
                        let claim = &mut state.claims[index];
                        if claim.pixels.is_none() {
                            let permit = claim.join(self);
                            if self.wait_for_claim(state, &permit, cancelled)?.is_some() {
                                native_waiter = Some(permit);
                            }
                            continue;
                        }
                        (output, 0)
                    } else {
                        cached_native = current
                            && state
                                .entries
                                .iter()
                                .any(|e| e.target.is_none() && e.source.as_ref() == source);
                        if cached_native {
                            (output, input.rgb)
                        } else {
                            Self::allocation(size, local_cap, limit)?
                        }
                    }
                } else {
                    Self::allocation(size, local_cap, limit)?
                };
            let charge = output + working;
            if state.active > limit - charge {
                if !wait {
                    return Err(super::itunes_err(
                        "database thumbnail RGB byte budget is occupied; use streaming retrieval",
                    ));
                }
                // Do not hold a native input while waiting for capacity. Two
                // resizes could otherwise pin each other's available bytes.
                if let Some(permit) = native_waiter.take() {
                    drop(state);
                    drop(permit);
                    continue;
                }
                drop(self.changed.wait(state).unwrap_or_else(|e| e.into_inner()));
                continue;
            }

            let key = source.key();
            let mut output_charge = charge;
            let mut native = if let Some(index) = native_index {
                let claim = &mut state.claims[index];
                let permit = native_waiter.take().unwrap_or_else(|| claim.join(self));
                Some((claim.pixels.clone(), permit))
            } else if cached_native {
                let hit = state.take(source, None).unwrap();
                let pixels = hit.pixels.clone();
                let bytes = pixels.pixels.len();
                output_charge -= bytes;
                let permit =
                    state.begin_claim(self, generation, hit.source, None, bytes, Some(hit.pixels));
                Some((Some(pixels), permit))
            } else if let Some(input) = &input {
                // During decoding the packed bytes and RGB overlap. Only the
                // portion of the output beyond the packed charge is reserved
                // separately until decoding finishes.
                let bytes = input.rgb + input.packed;
                output_charge -= bytes;
                let permit = state.begin_claim(self, generation, key.clone(), None, bytes, None);
                Some((None, permit))
            } else {
                None
            };
            let cache_cap = limit - state.active - output_charge;
            state.evict_to(cache_cap);
            let permit = state.begin_claim(self, generation, key, target, output_charge, None);
            drop(state);

            if let Some((slot, native_permit)) = &mut native {
                if slot.is_none() {
                    let pixels = (input.as_ref().unwrap().decode)()?;
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.set_charge(native_permit, pixels.pixels.len()).pixels =
                        Some(pixels.clone());
                    state.set_charge(&permit, output);
                    *slot = Some(pixels);
                    self.changed.notify_all();
                }
            }
            let native_pixels = native.as_mut().and_then(|(pixels, _)| pixels.take());
            let pixels = decode(Some(output), native_pixels)?;
            drop(native);
            let actual = pixels.pixels.len();
            if actual > output {
                return Err(super::itunes_err("thumbnail exceeds batch RGB byte budget"));
            }
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if Arc::ptr_eq(generation, &state.generation) {
                state.take(source, target);
            }
            state.set_charge(&permit, actual).pixels = Some(pixels.clone());
            self.changed.notify_all();
            drop(state);
            return Ok((pixels, Some(permit)));
        }
    }

    pub(super) fn wake_waiters(&self) {
        // Pair cancellation notification with the same mutex used by admission.
        let _state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.changed.notify_all();
    }

    fn generation(&self) -> Arc<()> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .generation
            .clone()
    }

    fn clear(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.generation = Arc::new(());
        state.entries.clear();
        state.bytes = 0;
        state.flights.clear();
        // Keep active reservations charged even if their cache was cleared.
    }

    #[cfg(test)]
    fn load(
        &self,
        source: &Source<'_>,
        target: Target,
        decode: impl FnOnce() -> Result<(Pixels, bool)>,
    ) -> Result<Pixels> {
        self.load_in(&self.generation(), source, target, decode)
    }

    // The global mutex protects just LRU bookkeeping and flight registration.
    // Wait for this key, not unrelated thumbnails; work never holds state.
    // The loader returns whether to retain the result (false for a native alias).
    fn load_in(
        &self,
        generation: &Arc<()>,
        source: &Source<'_>,
        target: Target,
        decode: impl FnOnce() -> Result<(Pixels, bool)>,
    ) -> Result<Pixels> {
        let flight = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let current = Arc::ptr_eq(generation, &state.generation);
            if current {
                if let Some(hit) = state.get(source, target) {
                    return Ok(hit);
                }
            }
            let mut matching = None;
            state.flights.retain(|weak| {
                let Some(flight) = weak.upgrade() else {
                    return false;
                };
                if current && flight.target == target && flight.source.as_ref() == source {
                    matching = Some(flight);
                }
                true
            });
            matching.unwrap_or_else(|| {
                let flight = Arc::new(Flight {
                    source: source.key(),
                    target,
                    result: Mutex::default(),
                });
                if current {
                    state.flights.push(Arc::downgrade(&flight));
                }
                flight
            })
        };
        // A failure or panic leaves the slot empty, so a waiter can retry.
        let mut result = flight.result.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = result.as_ref() {
            return Ok(Arc::clone(hit));
        }
        let (pixels, retain) = decode()?;
        source.validate_stamp()?;
        if retain {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if Arc::ptr_eq(generation, &state.generation) {
                let cap = self.limit.map_or(MAX_BYTES, |limit| {
                    (limit.get() - state.active).min(MAX_BYTES)
                });
                state.insert(&flight.source, target, &pixels, cap);
            }
        }
        *result = Some(Arc::clone(&pixels));
        Ok(pixels)
    }
}

impl ArtworkCache {
    #[cfg(test)]
    pub(in crate::itunesdb) fn test_reservation(
        &self,
        key: u8,
        size: OutputSize,
        local_cap: Option<usize>,
        wait: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<SharedOutputPermit<'_>>> {
        let source = Source::Memory(Cow::Owned(vec![key]));
        self.pixels
            .load_leased(
                &self.pixels.generation(),
                &source,
                None,
                size,
                local_cap,
                wait,
                cancelled,
                |allowed, _| {
                    let bytes = allowed.unwrap();
                    Ok(Arc::new(OwnedThumbnailPixels {
                        width: bytes / 3,
                        height: 1,
                        pixels: vec![0; bytes],
                        layout: crate::image::PixelLayout::Rgb,
                    }))
                },
            )
            .map(|(_, permit)| permit)
    }

    pub(super) fn clear_pixels(&self) {
        self.pixels.clear();
    }

    pub(in crate::itunesdb) fn stored_preview(
        &self,
        root: &Path,
        request: PreviewRequest<'_>,
        local_cap: Option<usize>,
        wait: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<LeasedPixels<'_>> {
        let cache = &self.pixels;
        let generation = cache.generation();
        let path = preview_path(root, request.item)?;
        let source = Source::Stored(Stamp::read(&path)?, request.record.clone());
        let plan = request.memory_plan()?;
        let target = request.target.filter(|&target| target != plan.native_dims);
        let read = || -> Result<Pixels> {
            let pixels = request
                .record
                .read_ithmb(&mut std::fs::File::open(&path)?)?;
            Ok(Arc::new(pixels))
        };
        let checked_read = || {
            let pixels = read()?;
            source.validate_stamp()?;
            Ok(pixels)
        };
        let size = OutputSize::Native {
            output: plan.output,
            working: plan.working,
        };
        if cache.limit().is_none() {
            let native = || cache.load_in(&generation, &source, None, || Ok((read()?, true)));
            let pixels = match target {
                Some((w, h)) => cache.load_in(&generation, &source, target, || {
                    Ok((Arc::new(resize(native()?.as_ref(), w, h)?), true))
                })?,
                None => native()?,
            };
            return Ok((pixels, None));
        }
        let input = target.map(|_| ResizeInput {
            rgb: plan.native,
            packed: plan.packed,
            decode: &checked_read,
        });
        cache.load_claim(
            &generation,
            &source,
            target,
            size,
            local_cap,
            wait,
            cancelled,
            input,
            |_, native| {
                let Some((w, h)) = target else {
                    return checked_read();
                };
                let pixels = resize(native.as_ref().unwrap(), w, h)?;
                source.validate_stamp()?;
                Ok(Arc::new(pixels))
            },
        )
    }

    pub(in crate::itunesdb) fn pending_preview(
        &self,
        thumb: &Thumb,
        width: i32,
        height: i32,
        size: OutputSize,
        local_cap: Option<usize>,
        wait: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<LeasedPixels<'_>> {
        let cache = &self.pixels;
        let generation = cache.generation();
        let source = match thumb {
            Thumb::File { filename, .. } => Source::File(Stamp::read(&filename.canonicalize()?)?),
            Thumb::Memory { data, .. } => Source::Memory(Cow::Borrowed(data)),
            Thumb::Pixbuf { .. } => Source::Pixbuf(PixbufSource(Arc::downgrade(
                &thumb.pixbuf_preview().unwrap(),
            ))),
            Thumb::Ipod { .. } => return Err(super::itunes_err("expected a pending image")),
        };
        let target = (width > 0 && height > 0).then_some((width as usize, height as usize));
        cache.load_leased(
            &generation,
            &source,
            target,
            size,
            local_cap,
            wait,
            cancelled,
            |max_rgb_bytes, _| {
                let rgb = cache.load_in(&generation, &source, target, || {
                    let pixels = thumb.pending_rgb_preview(width, height, max_rgb_bytes)?;
                    Ok((pixels, cache.limit().is_none()))
                })?;
                if max_rgb_bytes.is_some_and(|max| rgb.pixels.len() > max) {
                    return Err(super::itunes_err("thumbnail exceeds batch RGB byte budget"));
                }
                Ok(rgb)
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::PixelLayout;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn database_thumbnail_budget_shares_native_lease_across_sizes() {
        // The cold decode peak and the combined resize peak both fit exactly.
        // Charging the second resize for its native input would exceed the limit.
        let cache = PixelCache::with_limit(NonZeroUsize::new(21));
        let generation = cache.generation();
        let source = Source::Memory(Cow::Borrowed(&[7]));
        let original = pixel(7);
        let load = |width, height, read: &dyn Fn() -> Result<Pixels>, hold: &dyn Fn()| {
            let output = width * height * 3;
            cache.load_claim(
                &generation,
                &source,
                Some((width, height)),
                OutputSize::Native {
                    output,
                    working: 21 - output,
                },
                Some(output),
                false,
                &|| false,
                Some(ResizeInput {
                    rgb: 3,
                    packed: 18,
                    decode: read,
                }),
                |_, native| {
                    let native = native.unwrap();
                    assert!(Arc::ptr_eq(&native, &original));
                    hold();
                    Ok(Arc::new(resize(&native, width, height)?))
                },
            )
        };
        let (decoding, decode_started) = mpsc::channel();
        let (decode, decode_allowed) = mpsc::channel();
        let (resizing, resize_started) = mpsc::channel();
        let (finish_first, first_allowed) = mpsc::channel();
        let (finish_second, second_allowed) = mpsc::channel();
        std::thread::scope(|scope| {
            let load = &load;
            let original = &original;
            let resizing_first = resizing.clone();
            let first = scope.spawn(move || {
                load(
                    2,
                    2,
                    &|| {
                        decoding.send(()).unwrap();
                        decode_allowed.recv_timeout(TIMEOUT).unwrap();
                        Ok(original.clone())
                    },
                    &|| {
                        resizing_first.send(1).unwrap();
                        first_allowed.recv_timeout(TIMEOUT).unwrap();
                    },
                )
            });
            decode_started.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(cache.usage().active_rgb_bytes, 21);
            let second = scope.spawn(move || {
                load(2, 1, &|| panic!("duplicate packed record read"), &|| {
                    resizing.send(2).unwrap();
                    second_allowed.recv_timeout(TIMEOUT).unwrap();
                })
            });
            let deadline = Instant::now() + TIMEOUT;
            while cache.state.lock().unwrap().claims[0].users != 2 {
                assert!(
                    Instant::now() < deadline,
                    "second resize did not join the native decode"
                );
                std::thread::yield_now();
            }
            decode.send(()).unwrap();
            let mut started = [
                resize_started.recv_timeout(TIMEOUT).unwrap(),
                resize_started.recv_timeout(TIMEOUT).unwrap(),
            ];
            started.sort_unstable();
            assert_eq!(started, [1, 2]);
            assert_eq!(cache.usage().active_rgb_bytes, 3 + 12 + 6);

            cache.clear();
            finish_first.send(()).unwrap();
            let (first_pixels, first_lease) = first.join().unwrap().unwrap();
            assert_eq!(first_pixels.pixels, [7; 12]);
            drop(first_lease);
            assert_eq!(cache.usage().active_rgb_bytes, 3 + 6);
            finish_second.send(()).unwrap();
            let (second_pixels, second_lease) = second.join().unwrap().unwrap();
            assert_eq!(second_pixels.pixels, [7; 6]);
            assert_eq!(cache.usage().active_rgb_bytes, 6);
            drop(second_lease);
        });
        assert_eq!(cache.usage().active_rgb_bytes, 0);
        assert_eq!(cache.usage().cached_bytes, 0);
    }

    const TIMEOUT: Duration = Duration::from_secs(10);

    fn pixel(value: u8) -> Pixels {
        Arc::new(OwnedThumbnailPixels {
            width: 1,
            height: 1,
            layout: PixelLayout::Rgb,
            pixels: vec![value; 3],
        })
    }

    #[test]
    fn database_thumbnail_budget_cache_transfer_and_shared_claim() {
        let cache = PixelCache::with_limit(NonZeroUsize::new(12));
        let source = Source::Memory(Cow::Borrowed(&[1]));
        let gen = cache.generation();
        let size = OutputSize::Native {
            output: 3,
            working: 9,
        };
        let (first, lease) = cache
            .load_leased(
                &gen,
                &source,
                None,
                size,
                Some(3),
                false,
                &|| false,
                |_, _| Ok(pixel(1)),
            )
            .unwrap();
        assert_eq!(cache.usage().active_rgb_bytes, 3);
        assert_eq!(cache.usage().cached_bytes, 0);
        let (second, other) = cache
            .load_leased(
                &gen,
                &source,
                None,
                size,
                Some(3),
                false,
                &|| false,
                |_, _| panic!("duplicate decode"),
            )
            .unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(cache.usage().active_rgb_bytes, 3);
        drop(lease);
        assert_eq!(cache.usage().active_rgb_bytes, 3);
        drop(other);
        assert_eq!(cache.usage().active_rgb_bytes, 0);
        assert_eq!(cache.usage().cached_bytes, 4);
        // Even a cold peak larger than the database may hit this key.
        let impossible = OutputSize::Native {
            output: 3,
            working: 100,
        };
        let (warm, permit) = cache
            .load_leased(
                &gen,
                &source,
                None,
                impossible,
                Some(3),
                false,
                &|| false,
                |_, _| panic!("warm decode"),
            )
            .unwrap();
        assert!(Arc::ptr_eq(&first, &warm));
        assert_eq!(cache.usage().cached_bytes, 0);
        assert_eq!(cache.usage().active_rgb_bytes, 3);
        assert!(cache
            .load_leased(
                &gen,
                &source,
                None,
                size,
                Some(2),
                false,
                &|| false,
                |_, _| panic!("oversized local result")
            )
            .is_err());
        cache.clear();
        assert_eq!(cache.usage().active_rgb_bytes, 3);
        drop(permit);
        assert_eq!(cache.usage().cached_bytes, 0);
        assert_eq!(cache.usage().active_rgb_bytes, 0);
    }

    #[test]
    fn database_thumbnail_budget_joins_pending_work_and_cancels_follower() {
        use std::sync::atomic::AtomicBool;
        let cache = PixelCache::with_limit(NonZeroUsize::new(12));
        let source = Source::Memory(Cow::Borrowed(&[1]));
        let gen = cache.generation();
        let size = OutputSize::Native {
            output: 3,
            working: 9,
        };
        let (started, ready) = mpsc::channel();
        let (finish, proceed) = mpsc::channel();
        let (joining, joined) = mpsc::channel();
        let (cancelling, waiting) = mpsc::channel();
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let cache = &cache;
            let source = &source;
            let gen = &gen;
            let leader = scope.spawn(move || {
                cache
                    .load_leased(gen, source, None, size, None, true, &|| false, |_, _| {
                        started.send(()).unwrap();
                        proceed.recv_timeout(TIMEOUT).unwrap();
                        Ok(pixel(7))
                    })
                    .unwrap()
            });
            ready.recv_timeout(TIMEOUT).unwrap();
            let follower = scope.spawn(move || {
                cache
                    .load_leased(
                        gen,
                        source,
                        None,
                        size,
                        Some(3),
                        false,
                        &|| {
                            let _ = joining.send(());
                            false
                        },
                        |_, _| panic!("second decode"),
                    )
                    .unwrap()
            });
            // Cancellation predicates run under the claim mutex, first at
            // entry and again after joining the pending claim.
            joined.recv_timeout(TIMEOUT).unwrap();
            joined.recv_timeout(TIMEOUT).unwrap();
            let cancel = &cancel;
            let cancelled = scope.spawn(move || {
                cache
                    .load_leased(
                        gen,
                        source,
                        None,
                        size,
                        None,
                        true,
                        &|| {
                            let _ = cancelling.send(());
                            cancel.load(Ordering::SeqCst)
                        },
                        |_, _| panic!("cancelled follower decoded"),
                    )
                    .is_err()
            });
            waiting.recv_timeout(TIMEOUT).unwrap();
            waiting.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(cache.usage().active_rgb_bytes, 12);
            cancel.store(true, Ordering::SeqCst);
            cache.wake_waiters();
            assert!(cancelled.join().unwrap());
            assert_eq!(cache.usage().active_rgb_bytes, 12);
            finish.send(()).unwrap();
            let (a, pa) = leader.join().unwrap();
            let (b, pb) = follower.join().unwrap();
            assert!(Arc::ptr_eq(&a, &b));
            assert_eq!(cache.usage().active_rgb_bytes, 3);
            drop(pa);
            assert_eq!(cache.usage().active_rgb_bytes, 3);
            drop(pb);
        });
        assert_eq!(cache.usage().active_rgb_bytes, 0);
        assert_eq!(cache.usage().cached_bytes, 4);
    }

    #[test]
    fn database_thumbnail_budget_failed_leader_allows_joiner_retry() {
        let cache = PixelCache::with_limit(NonZeroUsize::new(12));
        let source = Source::Memory(Cow::Borrowed(&[1]));
        let gen = cache.generation();
        let size = OutputSize::Native {
            output: 3,
            working: 9,
        };
        let (entered, ready) = mpsc::channel();
        let (fail, proceed) = mpsc::channel();
        let (joining, joined) = mpsc::channel();
        std::thread::scope(|scope| {
            let cache = &cache;
            let source = &source;
            let gen = &gen;
            let leader = scope.spawn(move || {
                cache
                    .load_leased(gen, source, None, size, None, true, &|| false, |_, _| {
                        entered.send(()).unwrap();
                        proceed.recv_timeout(TIMEOUT).unwrap();
                        Err(super::super::itunes_err("failed decode"))
                    })
                    .is_err()
            });
            ready.recv_timeout(TIMEOUT).unwrap();
            let follower = scope.spawn(move || {
                cache
                    .load_leased(
                        gen,
                        source,
                        None,
                        size,
                        None,
                        false,
                        &|| {
                            let _ = joining.send(());
                            false
                        },
                        |_, _| Ok(pixel(8)),
                    )
                    .unwrap()
            });
            joined.recv_timeout(TIMEOUT).unwrap();
            joined.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(cache.usage().active_rgb_bytes, 12);
            fail.send(()).unwrap();
            assert!(leader.join().unwrap());
            let (rgb, lease) = follower.join().unwrap();
            assert_eq!(rgb.pixels, [8; 3]);
            assert_eq!(cache.usage().active_rgb_bytes, 3);
            drop(lease);
        });
        assert_eq!(cache.usage().active_rgb_bytes, 0);
        assert_eq!(cache.usage().cached_bytes, 4);
    }

    #[test]
    fn database_thumbnail_budget_failed_claim_releases_peak() {
        let cache = PixelCache::with_limit(NonZeroUsize::new(12));
        let source = Source::Memory(Cow::Borrowed(&[1]));
        let gen = cache.generation();
        let size = OutputSize::Native {
            output: 3,
            working: 9,
        };
        assert!(cache
            .load_leased(&gen, &source, None, size, None, false, &|| false, |_, _| {
                Err(super::super::itunes_err("failed decode"))
            })
            .is_err());
        assert_eq!(cache.usage().active_rgb_bytes, 0);
        let unwind = std::panic::catch_unwind(|| {
            cache.load_leased(&gen, &source, None, size, None, false, &|| false, |_, _| {
                panic!("decode panic")
            })
        });
        assert!(unwind.is_err());
        assert_eq!(cache.usage().active_rgb_bytes, 0);
        assert!(cache.state.lock().unwrap().claims.is_empty());
        let (result, permit) = cache
            .load_leased(&gen, &source, None, size, None, false, &|| false, |_, _| {
                Ok(pixel(9))
            })
            .unwrap();
        assert_eq!(result.pixels, [9; 3]);
        drop(permit);
    }

    #[test]
    fn database_thumbnail_budget_reserves_native_peak_atomically() {
        let cache = PixelCache::with_limit(NonZeroUsize::new(20));
        let gen = cache.generation();
        let key = |n| Source::Memory(Cow::Owned(vec![n]));
        cache.load(&key(0), None, || Ok((pixel(0), true))).unwrap();
        let size = OutputSize::Native {
            output: 3,
            working: 15,
        };
        let (_, lease) = cache
            .load_leased(
                &gen,
                &key(1),
                None,
                size,
                Some(3),
                true,
                &|| false,
                |cap, _| {
                    assert_eq!(cap, Some(3));
                    assert_eq!(cache.usage().active_rgb_bytes, 18);
                    assert_eq!(cache.usage().cached_bytes, 0);
                    assert!(cache
                        .load_leased(
                            &gen,
                            &key(2),
                            None,
                            size,
                            Some(3),
                            false,
                            &|| false,
                            |_, _| panic!("occupied budget admitted")
                        )
                        .is_err());
                    Ok(pixel(1))
                },
            )
            .unwrap();
        assert_eq!(cache.usage().active_rgb_bytes, 3);
        assert!(cache
            .load_leased(
                &gen,
                &key(2),
                None,
                OutputSize::Native {
                    output: 3,
                    working: 18
                },
                Some(3),
                true,
                &|| false,
                |_, _| panic!("oversized peak")
            )
            .is_err());
        let (_, other) = cache
            .load_leased(
                &gen,
                &key(2),
                None,
                OutputSize::Native {
                    output: 3,
                    working: 14,
                },
                Some(3),
                false,
                &|| false,
                |_, _| Ok(pixel(2)),
            )
            .unwrap();
        assert_eq!(cache.usage().active_rgb_bytes, 6);
        cache.clear();
        assert_eq!(cache.usage().active_rgb_bytes, 6);
        drop((lease, other));
        assert_eq!(cache.usage().active_rgb_bytes, 0);
    }

    #[test]
    fn database_thumbnail_budget_evicts_lru_and_preserves_active_charge_on_clear() {
        let cache = PixelCache::with_limit(NonZeroUsize::new(12));
        let gen = cache.generation();
        let key = |i| Source::Memory(Cow::Owned(vec![i]));
        for i in 0..3 {
            cache.load(&key(i), None, || Ok((pixel(i), true))).unwrap();
        }
        let hot = cache.load(&key(0), None, || panic!("cache miss")).unwrap();
        let (_, lease) = cache
            .load_leased(
                &gen,
                &key(3),
                None,
                OutputSize::Native {
                    output: 8,
                    working: 0,
                },
                None,
                true,
                &|| false,
                |_, _| {
                    assert_eq!(cache.usage().active_rgb_bytes, 8);
                    assert_eq!(cache.usage().cached_bytes, 4);
                    assert!(Arc::ptr_eq(
                        &hot,
                        &cache
                            .load(&key(0), None, || panic!("evicted hot entry"))
                            .unwrap()
                    ));
                    assert!(cache
                        .load_leased(
                            &gen,
                            &key(4),
                            None,
                            OutputSize::Native {
                                output: 5,
                                working: 0
                            },
                            None,
                            false,
                            &|| false,
                            |_, _| panic!("busy budget")
                        )
                        .is_err());
                    Ok(pixel(3))
                },
            )
            .unwrap();
        cache.clear();
        assert_eq!(cache.usage().cached_bytes, 0);
        assert_eq!(cache.usage().active_rgb_bytes, 3);
        drop(lease);
        assert_eq!(cache.usage().active_rgb_bytes, 0);
        assert_eq!(hot.pixels, [0; 3]);
    }

    #[test]
    fn database_thumbnail_budget_waits_for_other_calls_and_respects_local_cap() {
        let cache = PixelCache::with_limit(NonZeroUsize::new(12));
        let gen = cache.generation();
        let key = |i| Source::Memory(Cow::Owned(vec![i]));
        let (_, held) = cache
            .load_leased(
                &gen,
                &key(1),
                None,
                OutputSize::Native {
                    output: 10,
                    working: 0,
                },
                None,
                true,
                &|| false,
                |_, _| {
                    Ok(Arc::new(OwnedThumbnailPixels {
                        width: 10,
                        height: 1,
                        layout: PixelLayout::Rgb,
                        pixels: vec![0; 10],
                    }))
                },
            )
            .unwrap();
        let (waiting, arrived) = mpsc::channel();
        let (admitted, result) = mpsc::channel();
        std::thread::scope(|scope| {
            let job = scope.spawn(|| {
                let (_, permit) = cache
                    .load_leased(
                        &gen,
                        &key(2),
                        None,
                        OutputSize::Unknown,
                        Some(4),
                        true,
                        &|| {
                            waiting.send(()).unwrap();
                            false
                        },
                        |cap, _| {
                            admitted.send(cap.unwrap()).unwrap();
                            Ok(pixel(2))
                        },
                    )
                    .unwrap();
                drop(permit);
            });
            arrived.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(cache.usage().active_rgb_bytes, 10);
            assert!(result.try_recv().is_err());
            drop(held);
            assert_eq!(result.recv_timeout(TIMEOUT).unwrap(), 4);
            job.join().unwrap();
        });
        assert_eq!(cache.usage().active_rgb_bytes, 0);
    }

    #[test]
    fn pixel_cache_distinct_decoders_do_not_block_each_other_or_hits() {
        let cache = PixelCache::default();
        let hot = Source::Memory(Cow::Borrowed(&[0]));
        let expected = cache.load(&hot, None, || Ok((pixel(0), true))).unwrap();
        let (ready, received) = mpsc::channel();
        std::thread::scope(|scope| {
            let jobs: Vec<_> = [1, 2]
                .into_iter()
                .map(|id| {
                    let (release, proceed) = mpsc::channel();
                    let ready = ready.clone();
                    let cache = &cache;
                    let job = scope.spawn(move || {
                        let source = Source::Memory(Cow::Owned(vec![id]));
                        cache
                            .load(&source, None, || {
                                ready.send(id).unwrap();
                                proceed.recv_timeout(TIMEOUT).unwrap();
                                Ok((pixel(id), true))
                            })
                            .unwrap()
                    });
                    (release, job)
                })
                .collect();
            let mut started = [
                received.recv_timeout(TIMEOUT).unwrap(),
                received.recv_timeout(TIMEOUT).unwrap(),
            ];
            started.sort_unstable();
            assert_eq!(started, [1, 2]);
            assert!(Arc::ptr_eq(
                &expected,
                &cache
                    .load(&hot, None, || panic!("missed hot entry"))
                    .unwrap()
            ));
            for (release, _) in &jobs {
                release.send(()).unwrap();
            }
            for ((_, job), id) in jobs.into_iter().zip([1, 2]) {
                assert_eq!(job.join().unwrap().pixels, [id; 3]);
            }
        });
    }

    #[test]
    fn pixel_cache_distinct_sources_and_targets_run_concurrently() {
        let cache = PixelCache::default();
        let decodes = AtomicUsize::new(0);
        let (ready, received) = mpsc::channel();
        std::thread::scope(|scope| {
            let jobs: Vec<_> = [(1, 2), (1, 3), (2, 2)]
                .into_iter()
                .map(|(id, size)| {
                    let (release, proceed) = mpsc::channel();
                    let ready = ready.clone();
                    let cache = &cache;
                    let decodes = &decodes;
                    let job = scope.spawn(move || {
                        let source = Source::Memory(Cow::Owned(vec![id]));
                        cache
                            .load(&source, Some((size, size)), || {
                                let native = cache.load(&source, None, || {
                                    decodes.fetch_add(1, Ordering::Relaxed);
                                    Ok((pixel(id), true))
                                })?;
                                ready.send((id, size)).unwrap();
                                proceed.recv_timeout(TIMEOUT).unwrap();
                                Ok((Arc::new(resize(&native, size, size)?), true))
                            })
                            .unwrap()
                    });
                    (release, job)
                })
                .collect();
            // All three resize closures must enter before any can finish.
            let mut started = Vec::new();
            for _ in 0..jobs.len() {
                started.push(received.recv_timeout(TIMEOUT).unwrap());
            }
            started.sort_unstable();
            assert_eq!(started, [(1, 2), (1, 3), (2, 2)]);
            assert_eq!(decodes.load(Ordering::Relaxed), 2);
            for (release, _) in &jobs {
                release.send(()).unwrap();
            }
            for ((_, job), (id, size)) in jobs.into_iter().zip([(1, 2), (1, 3), (2, 2)]) {
                let rgb = job.join().unwrap();
                assert_eq!((rgb.width, rgb.height), (size, size));
                assert_eq!(rgb.pixels, vec![id; size * size * 3]);
            }
        });
    }

    #[test]
    fn pixel_cache_coalesces_overlapping_uncached_requests() {
        let cache = PixelCache::default();
        let source = Source::Memory(Cow::Borrowed(&[7]));
        let (ready, received) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                cache
                    .load(&source, None, move || {
                        ready.send(()).unwrap();
                        proceed.recv_timeout(TIMEOUT).unwrap();
                        // Simulate a result too large for the persistent LRU.
                        Ok((pixel(7), false))
                    })
                    .unwrap()
            });
            received.recv_timeout(TIMEOUT).unwrap();
            let second = scope.spawn(|| {
                cache
                    .load(&source, None, || panic!("duplicate decode"))
                    .unwrap()
            });
            // Wait until the second caller has actually joined the flight.
            let deadline = Instant::now() + TIMEOUT;
            loop {
                let joined = cache.state.lock().unwrap().flights[0].strong_count() == 2;
                if joined {
                    break;
                }
                assert!(Instant::now() < deadline, "waiter did not join flight");
                std::thread::yield_now();
            }
            release.send(()).unwrap();
            assert!(Arc::ptr_eq(&first.join().unwrap(), &second.join().unwrap()));
        });
        assert!(cache.state.lock().unwrap().entries.is_empty());
        assert_eq!(cache.state.lock().unwrap().flights[0].strong_count(), 0);
        assert_eq!(
            cache
                .load(&source, None, || Ok((pixel(8), true)))
                .unwrap()
                .pixels,
            [8; 3]
        );
    }

    #[test]
    fn pixel_cache_clear_detaches_in_flight_work() {
        let artwork = ArtworkCache::default();
        let cache = &artwork.pixels;
        let old = cache.generation();
        let source = Source::Memory(Cow::Borrowed(&[1]));
        let target = Some((2, 2));
        let (ready, received) = mpsc::channel();
        let (release, proceed) = mpsc::channel();
        std::thread::scope(|scope| {
            let job = scope.spawn(|| {
                cache
                    .load_in(&old, &source, target, move || {
                        ready.send(()).unwrap();
                        proceed.recv_timeout(TIMEOUT).unwrap();
                        Ok((pixel(1), true))
                    })
                    .unwrap()
            });
            received.recv_timeout(TIMEOUT).unwrap();
            artwork.clear();
            let fresh = cache.generation();
            let new = cache
                .load_in(&fresh, &source, target, || Ok((pixel(2), true)))
                .unwrap();
            release.send(()).unwrap();
            let finished = job.join().unwrap();
            assert_eq!(finished.pixels, [1; 3]);
            assert_eq!(new.pixels, [2; 3]);
            assert!(Arc::ptr_eq(
                &new,
                &cache
                    .load_in(&fresh, &source, target, || panic!("lost fresh entry"))
                    .unwrap()
            ));
        });
    }

    #[test]
    fn pixel_cache_retries_after_panicking_loader() {
        let cache = PixelCache::default();
        let source = Source::Memory(Cow::Borrowed(&[1]));
        let failure = std::panic::catch_unwind(|| {
            let _ = cache.load(&source, None, || panic!("decoder panicked"));
        });
        assert!(failure.is_err());
        assert_eq!(
            cache
                .load(&source, None, || Ok((pixel(2), true)))
                .unwrap()
                .pixels,
            [2; 3]
        );
    }

    #[test]
    fn pixel_cache_evicts_least_recently_used_and_bypasses_oversized_results() {
        let mut cache = State::default();
        let key = |i: u8| Arc::new(Source::Memory(Cow::Owned(vec![i])));
        for i in 0..MAX_ENTRIES as u8 {
            cache.insert(&key(i), None, &pixel(i), MAX_BYTES);
        }
        let held = cache.get(&key(0), None).unwrap();
        cache.insert(&key(255), None, &pixel(255), MAX_BYTES);
        assert!(cache.get(&key(1), None).is_none());
        assert!(Arc::ptr_eq(&held, &cache.get(&key(0), None).unwrap()));
        assert_eq!(cache.bytes, MAX_ENTRIES * 4);

        // Reserve capacity without filling it. Accounting includes the allocation
        // and the retained encoded source, even for a short visible buffer.
        let mut large = pixel(10);
        Arc::get_mut(&mut large)
            .unwrap()
            .pixels
            .reserve_exact(MAX_BYTES - 4);
        cache.insert(&key(5), Some((2, 2)), &large, MAX_BYTES);
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.bytes, MAX_BYTES);
        assert_eq!(held.pixels, [0; 3]);
        let oversized = Arc::new(Source::Memory(Cow::Borrowed(&[1, 2])));
        cache.insert(&oversized, None, &large, MAX_BYTES);
        assert!(cache.get(&oversized, None).is_none());
        assert_eq!(cache.entries.len(), 1);
        cache.insert(&key(0), None, &held, MAX_BYTES);
        assert_eq!(cache.bytes, 4);
    }

    #[test]
    fn pixel_cache_compares_source_bytes_and_retries_failed_decodes() {
        let cache = PixelCache::default();
        let mut bytes = [1, 2, 3];
        let first = Source::Memory(Cow::Borrowed(&bytes));
        let result = cache.load(&first, None, || Ok((pixel(7), true))).unwrap();
        let hit = cache
            .load(&first, None, || panic!("decoded a second time"))
            .unwrap();
        assert!(Arc::ptr_eq(&result, &hit));
        bytes[1] = 0;
        let changed = Source::Memory(Cow::Borrowed(&bytes));
        assert!(cache
            .load(&changed, None, || Err(super::super::itunes_err("bad data")))
            .is_err());
        let next = cache.load(&changed, None, || Ok((pixel(9), true))).unwrap();
        assert_eq!(next.pixels, [9; 3]);
        assert_eq!(result.pixels, [7; 3]);
    }
}

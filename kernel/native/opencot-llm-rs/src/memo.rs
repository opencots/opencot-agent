// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! Identity-keyed memoization primitives.
//!
//! A [`SnapshotCache<T>`] holds a derived value `T` keyed by the
//! pointer identity of an `Arc<S>`. When the source arc pointer
//! changes (because the caller rebuilt a config and reassigned the
//! Arc), the next [`SnapshotCache::get`] call re-derives `T` from the
//! new source. Otherwise the cached value is returned unchanged.
//!
//! This is the "identity-stable memoization" pattern from
//! `dsh-llm-pi-ai`: a settings document merely reordering its keys
//! does not invalidate downstream caches, because the rebuilt config
//! arc still compares equal to the cached one. Only the raw pointer
//! changes; only that drives a rebuild.

use std::sync::Arc;

/// Pointer-identity memoizer.
///
/// Stores a derived value together with the `Arc::as_ptr()` of the
/// source it was derived from. Two consecutive `get` calls with the
/// same source pointer return the same derived value; a different
/// source pointer re-runs `derive`.
pub struct SnapshotCache<T> {
    cached_source: Option<usize>,
    cached_value: Option<T>,
}

impl<T> SnapshotCache<T> {
    pub fn new() -> Self {
        Self {
            cached_source: None,
            cached_value: None,
        }
    }

    /// Returns the cached value if `source` is the same arc pointer as
    /// the previous call; otherwise invokes `derive(source)`,
    /// caches the result, and returns it.
    ///
    /// `derive` is taken by `&mut` reference so callers can reuse a
    /// single closure across multiple cache lookups. The borrow is
    /// released before this method returns, so it does not extend the
    /// borrow of `self`.
    pub fn get_or_compute<S, F>(&mut self, source: &Arc<S>, derive: &mut F) -> &T
    where
        S: ?Sized,
        F: FnMut(&Arc<S>) -> T,
    {
        let ptr = Arc::as_ptr(source) as *const () as usize;
        if self.cached_source != Some(ptr) {
            self.cached_value = Some(derive(source));
            self.cached_source = Some(ptr);
        }
        // SAFETY: `cached_value` is `Some` whenever `cached_source`
        // is `Some`. `get_or_compute` writes both atomically before
        // returning; we just need to keep the borrow short of `derive`.
        // unwrap is safe because we just assigned.
        self.cached_value.as_ref().expect("just-assigned value")
    }

    /// Convenience: a fresh closure per call. Use when the closure
    /// body is trivial (e.g. a field projection) and a borrow fights
    /// with surrounding logic.
    pub fn compute<S>(
        &mut self,
        source: &Arc<S>,
        derive: impl FnOnce(&Arc<S>) -> T,
    ) -> &T
    where
        S: ?Sized,
    {
        let ptr = Arc::as_ptr(source) as *const () as usize;
        if self.cached_source != Some(ptr) {
            self.cached_value = Some(derive(source));
            self.cached_source = Some(ptr);
        }
        self.cached_value.as_ref().expect("just-assigned value")
    }

    /// Drop the cached value. The next call will re-derive.
    pub fn invalidate(&mut self) {
        self.cached_source = None;
        self.cached_value = None;
    }

    /// Whether a value is currently cached.
    pub fn is_cached(&self) -> bool {
        self.cached_source.is_some()
    }
}

impl<T> Default for SnapshotCache<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Pointer-identity equality: two arcs are considered equal iff they
/// point to the same allocation. Useful for `assert_eq!` snapshots in
/// tests where structural equality would mask the desired identity
/// check.
pub fn arc_identity<S: ?Sized>(a: &Arc<S>, b: &Arc<S>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

/// Hash based on `Arc::as_ptr()`. Use when you want a `HashMap<K, V>`
/// keyed by arc identity rather than by structural equality.
pub fn arc_ptr_hash<S: ?Sized>(arc: &Arc<S>) -> usize {
    Arc::as_ptr(arc) as *const () as usize
}

// Bring `Hash` into scope for callers that want to key by
// `arc_ptr_hash`; not used internally.
#[allow(unused_imports)]
use std::hash::Hasher as _;

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Config {
        label: &'static str,
    }

    #[test]
    fn cache_returns_same_value_for_same_arc_pointer() {
        let mut cache: SnapshotCache<String> = SnapshotCache::new();
        let arc = Arc::new(Config { label: "v1" });
        let r1 = cache.compute(&arc, |c| c.label.to_string()).clone();
        let r2 = cache.compute(&arc, |c| c.label.to_string()).clone();
        assert_eq!(r1, "v1");
        assert_eq!(r2, "v1");
    }

    #[test]
    fn cache_recomputes_when_arc_pointer_changes() {
        let mut cache: SnapshotCache<String> = SnapshotCache::new();
        let arc_v1 = Arc::new(Config { label: "v1" });
        let r1 = cache.compute(&arc_v1, |c| c.label.to_string()).clone();
        let arc_v2 = Arc::new(Config { label: "v2" });
        let r2 = cache.compute(&arc_v2, |c| c.label.to_string()).clone();
        assert_eq!(r1, "v1");
        assert_eq!(r2, "v2");
    }

    #[test]
    fn derive_runs_only_once_per_arc() {
        let mut cache: SnapshotCache<usize> = SnapshotCache::new();
        let arc = Arc::new(Config { label: "x" });
        let counter = std::cell::Cell::new(0usize);
        let mut derive = |_: &Arc<Config>| {
            counter.set(counter.get() + 1);
            counter.get()
        };
        let _ = cache.get_or_compute(&arc, &mut derive);
        let _ = cache.get_or_compute(&arc, &mut derive);
        let _ = cache.get_or_compute(&arc, &mut derive);
        assert_eq!(counter.get(), 1);
    }

    #[test]
    fn derive_runs_again_after_clone_with_different_pointer() {
        let mut cache: SnapshotCache<usize> = SnapshotCache::new();
        let arc = Arc::new(Config { label: "x" });
        let counter = std::cell::Cell::new(0usize);
        let mut derive = |_: &Arc<Config>| {
            counter.set(counter.get() + 1);
            counter.get()
        };
        let _ = cache.get_or_compute(&arc, &mut derive);
        let arc_clone = Arc::clone(&arc);
        let _ = cache.get_or_compute(&arc_clone, &mut derive);
        // Same allocation, same pointer: no re-derive.
        assert_eq!(counter.get(), 1);
        let arc_fresh = Arc::new(Config { label: "y" });
        let _ = cache.get_or_compute(&arc_fresh, &mut derive);
        assert_eq!(counter.get(), 2);
    }

    #[test]
    fn invalidate_forces_recompute() {
        let mut cache: SnapshotCache<String> = SnapshotCache::new();
        let arc = Arc::new(Config { label: "v1" });
        let _ = cache.compute(&arc, |c| c.label.to_string());
        assert!(cache.is_cached());
        cache.invalidate();
        assert!(!cache.is_cached());
        let counter = std::cell::Cell::new(0usize);
        let mut derive = |_: &Arc<Config>| {
            counter.set(counter.get() + 1);
            "computed".to_string()
        };
        let _ = cache.get_or_compute(&arc, &mut derive);
        assert_eq!(counter.get(), 1);
    }

    #[test]
    fn arc_identity_compares_pointer_not_structural() {
        let a = Arc::new(Config { label: "x" });
        let b = Arc::new(Config { label: "x" });
        // Different allocations, same content: not identity-equal.
        assert!(!arc_identity(&a, &b));
        let c = Arc::clone(&a);
        // Same allocation: identity-equal.
        assert!(arc_identity(&a, &c));
    }

    #[test]
    fn arc_ptr_hash_is_stable_per_allocation() {
        let a = Arc::new(Config { label: "x" });
        let b = Arc::clone(&a);
        assert_eq!(arc_ptr_hash(&a), arc_ptr_hash(&b));
    }

    #[test]
    fn snapshot_cache_is_default_constructible() {
        let cache: SnapshotCache<()> = SnapshotCache::default();
        assert!(!cache.is_cached());
    }

    #[test]
    fn snapshot_cache_works_with_zero_sized_value() {
        let mut cache: SnapshotCache<()> = SnapshotCache::new();
        let arc = Arc::new(Config { label: "x" });
        let mut derive = |_: &Arc<Config>| ();
        let _ = cache.get_or_compute(&arc, &mut derive);
        let _ = cache.get_or_compute(&arc, &mut derive);
        assert!(cache.is_cached());
    }
}
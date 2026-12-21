// SPDX-License-Identifier: LGPL-3.0-or-later
// Copyright (C) 2026 OpenCoT contributors
//
// Part of opencot-llm-rs, a Rust port of @earendil-works/pi-ai v0.85.1.
// Upstream: Copyright (c) 2025 Mario Zechner, licensed under the MIT License.
// The full upstream notice is in the NOTICE file at the repository root.

//! Validate-then-replace atomic registry.
//!
//! A common host-side pattern: a settings update arrives describing
//! a new collection of facts (provider routes, model listings,
//! discovery results). The host must validate that the new facts
//! are internally consistent and that no fact conflicts with another
//! already-installed collection, then either swap or keep the old.
//!
//! [`AtomicRegistry::update`] runs the validation closure on the
//! proposed value first; on failure the existing collection stays
//! serving and the caller gets back the `Err` along with the
//! unchanged facts. On success the new value replaces the old
//! atomically.
//!
//! Mirrors `dsh-llm-pi-ai`'s `replace()` pattern: a `registeredFacts`
//! sentinel is only updated once the new value has actually been
//! accepted.

use std::fmt::Debug;
use std::sync::Mutex;

/// Thread-safe atomic registry for a single typed value.
///
/// Internally holds the current value behind a [`Mutex`]. The mutex
/// is uncontended in the common path (every swap is preceded by a
/// successful validation, and reading after a swap is rare); for
/// hot-path reads prefer cloning the value into an `Arc<T>` and
/// reading from there.
pub struct AtomicRegistry<T> {
    inner: Mutex<T>,
}

impl<T> AtomicRegistry<T> {
    /// Build a registry initialised with `initial`.
    pub fn new(initial: T) -> Self {
        Self {
            inner: Mutex::new(initial),
        }
    }

    /// Read the current value.
    pub fn get(&self) -> T
    where
        T: Clone,
    {
        let guard = self.inner.lock().expect("registry poisoned");
        T::clone(&*guard)
    }

    /// Read the current value by reference.
    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        let guard = self.inner.lock().expect("registry poisoned");
        f(&*guard)
    }

    /// Run `validate` on `proposed`. If it returns `Ok(())`, swap the
    /// current value for `proposed` and return `Ok(())`. If it
    /// returns `Err(e)`, leave the current value untouched and
    /// return `Err((e, current_snapshot))` so the caller can log or
    /// surface the failure alongside the still-serving value.
    pub fn update<E: Debug, V>(
        &self,
        proposed: T,
        validate: V,
    ) -> Result<T, UpdateError<T, E>>
    where
        T: Clone,
        V: FnOnce(&T) -> Result<(), E>,
    {
        // The validation closure may be expensive; do it outside the
        // lock so a slow validate does not stall readers.
        match validate(&proposed) {
            Err(error) => {
                // Read the still-serving value back to the caller.
                let current = {
                    let guard = self.inner.lock().expect("registry poisoned");
                    T::clone(&*guard)
                };
                Err(UpdateError {
                    error,
                    rejected: proposed,
                    kept: current,
                })
            }
            Ok(()) => {
                // Validation passed. Take the lock, swap, return the
                // prior value so the caller can compare.
                let mut guard = self.inner.lock().expect("registry poisoned");
                let previous = std::mem::replace(&mut *guard, proposed);
                Ok(previous)
            }
        }
    }

    /// Drop-in replacement that ignores the prior value. Useful when
    /// the caller already knows what is being replaced and wants to
    /// log only the new value.
    pub fn replace<E: Debug, V>(
        &self,
        proposed: T,
        validate: V,
    ) -> Result<(), UpdateError<T, E>>
    where
        T: Clone,
        V: FnOnce(&T) -> Result<(), E>,
    {
        self.update(proposed, validate).map(|_| ())
    }
}

/// Returned by [`AtomicRegistry::update`] when validation fails.
#[derive(Debug)]
pub struct UpdateError<T, E> {
    /// The validation error.
    pub error: E,
    /// The value the caller proposed, which was rejected.
    pub rejected: T,
    /// The value that is still serving (the value before the failed
    /// update).
    pub kept: T,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn update_succeeds_when_validate_passes() {
        let registry: AtomicRegistry<BTreeSet<String>> =
            AtomicRegistry::new(BTreeSet::new());
        let mut next = BTreeSet::new();
        next.insert("anthropic".to_string());
        next.insert("openai".to_string());
        let previous: BTreeSet<String> = registry
            .update::<&str, _>(next.clone(), |value| {
                if value.is_empty() {
                    Err("empty set rejected")
                } else {
                    Ok(())
                }
            })
            .expect("validation passes");
        assert!(previous.is_empty());
        assert_eq!(registry.get(), next);
    }

    #[test]
    fn update_keeps_previous_when_validate_fails() {
        let registry: AtomicRegistry<BTreeSet<String>> =
            AtomicRegistry::new(BTreeSet::from(["anthropic".into()]));
        let mut proposed = BTreeSet::new();
        proposed.insert("unknown".into());
        let err: UpdateError<BTreeSet<String>, &str> = registry
            .update(proposed.clone(), |value| {
                if value.contains("unknown") {
                    Err("unknown routes are not allowed")
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
        assert_eq!(err.error, "unknown routes are not allowed");
        assert_eq!(err.rejected, proposed);
        // The still-serving value is the previous one.
        assert!(err.kept.contains("anthropic"));
        assert_eq!(registry.get(), err.kept);
    }

    #[test]
    fn update_is_atomic_under_concurrent_reads() {
        let registry = std::sync::Arc::new(AtomicRegistry::new(0u32));
        let mut handles = Vec::new();
        for _ in 0..8 {
            for i in 1..=100 {
                let r = std::sync::Arc::clone(&registry);
                handles.push(std::thread::spawn(move || {
                    r.update::<&str, _>(i, |_| Ok::<(), &str>(())).ok();
                }));
            }
        }
        for h in handles {
            h.join().unwrap();
        }
        // Whatever final value the registry holds, it must be one of
        // the values a writer tried to install — not a torn read.
        let final_value = registry.get();
        assert!((1..=100).contains(&final_value));
    }

    #[test]
    fn replace_returns_unit_and_still_keeps_on_failure() {
        let registry: AtomicRegistry<Vec<i32>> = AtomicRegistry::new(vec![1, 2, 3]);
        let err: UpdateError<Vec<i32>, &str> = registry
            .replace(vec![], |_| Err("empty"))
            .unwrap_err();
        assert_eq!(err.kept, vec![1, 2, 3]);
        assert_eq!(err.rejected, Vec::<i32>::new());
        assert_eq!(registry.get(), vec![1, 2, 3]);
    }

    #[test]
    fn with_borrows_without_cloning() {
        let registry = AtomicRegistry::new(String::from("hello"));
        let len = registry.with(|value| value.len());
        assert_eq!(len, 5);
    }
}
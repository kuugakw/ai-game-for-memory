//! Effective-state map overlays shared by whole-world and actor-filtered views.
//!
//! Keeping the pending precedence and delete/upsert order in one place prevents
//! a performance-only filtered view from silently diverging from the global
//! validation / audit view.

use std::collections::{BTreeMap, BTreeSet};

/// Merge upsert-only `pending` entries over `current`, optionally retaining only
/// entries that satisfy `keep`. A pending replacement that no longer satisfies
/// `keep` must also remove a previously retained current entry under the same key.
pub(super) fn overlay_if<V: Clone>(
    current: &BTreeMap<String, V>,
    pending: Option<&BTreeMap<String, V>>,
    keep: impl Fn(&V) -> bool,
) -> BTreeMap<String, V> {
    let mut merged: BTreeMap<String, V> = current
        .iter()
        .filter(|(_, item)| keep(item))
        .map(|(key, item)| (key.clone(), item.clone()))
        .collect();
    if let Some(pending) = pending {
        for (key, item) in pending {
            if keep(item) {
                merged.insert(key.clone(), item.clone());
            } else {
                merged.remove(key);
            }
        }
    }
    merged
}

/// Unfiltered upsert overlay used by the global effective views.
pub(super) fn overlay<V: Clone>(
    current: &BTreeMap<String, V>,
    pending: Option<&BTreeMap<String, V>>,
) -> BTreeMap<String, V> {
    overlay_if(current, pending, |_| true)
}

/// Apply explicit pending deletes, then upserts, then the caller's predicate.
/// Upserts win over deletes, matching the historical `remove` + `extend` order.
pub(super) fn overlay_with_deletes_if<V: Clone>(
    current: &BTreeMap<String, V>,
    deletes: Option<&BTreeSet<String>>,
    upserts: Option<&BTreeMap<String, V>>,
    keep: impl Fn(&V) -> bool,
) -> BTreeMap<String, V> {
    let mut merged: BTreeMap<String, V> = current
        .iter()
        .filter(|(key, item)| {
            keep(item) && deletes.is_none_or(|deleted| !deleted.contains(key.as_str()))
        })
        .map(|(key, item)| (key.clone(), item.clone()))
        .collect();
    if let Some(upserts) = upserts {
        for (key, item) in upserts {
            if keep(item) {
                merged.insert(key.clone(), item.clone());
            } else {
                merged.remove(key);
            }
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn overlay_uses_pending_for_same_key_without_mutating_current() {
        let current = map(&[("a", "old"), ("b", "keep")]);
        let pending = map(&[("a", "new"), ("c", "added")]);
        let merged = overlay(&current, Some(&pending));
        assert_eq!(merged, map(&[("a", "new"), ("b", "keep"), ("c", "added")]));
        assert_eq!(current, map(&[("a", "old"), ("b", "keep")]));
    }

    #[test]
    fn filtered_overlay_adds_and_removes_by_pending_replacement() {
        let current = map(&[
            ("own_old", "alice"),
            ("own_removed", "alice"),
            ("other", "bob"),
        ]);
        let pending = map(&[
            ("own_new", "alice"),
            ("own_removed", "bob"),
            ("other", "alice"),
        ]);
        let alice = overlay_if(&current, Some(&pending), |owner| owner == "alice");
        assert_eq!(
            alice,
            map(&[
                ("other", "alice"),
                ("own_new", "alice"),
                ("own_old", "alice"),
            ])
        );
    }

    #[test]
    fn deletes_apply_before_upserts_and_keep_can_remove_an_upsert() {
        let current = map(&[
            ("deleted", "alice"),
            ("replaced", "alice"),
            ("other", "bob"),
        ]);
        let deletes: BTreeSet<String> = ["deleted", "replaced"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let upserts = map(&[("replaced", "alice"), ("hidden", "bob"), ("new", "alice")]);
        let alice = overlay_with_deletes_if(&current, Some(&deletes), Some(&upserts), |owner| {
            owner == "alice"
        });
        assert_eq!(alice, map(&[("new", "alice"), ("replaced", "alice")]));
    }
}

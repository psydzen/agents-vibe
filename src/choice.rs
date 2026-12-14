//! Choosing the account that takes over: shared by `switch --strategy`,
//! `pick` and `run --rotate`.
//!
//! An account can take over unless it is disabled, has no stored credentials,
//! or is marked limited until its reset (`limited.json` in the store, written
//! by `run --rotate` when Codex reports a usage limit). Among the rest, the
//! one with the most remaining quota wins; ties go to the earliest slot.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Local, TimeZone};
use serde_json::{Map, Value, json};

use crate::errors::{AgentsVibeError, Result};
use crate::fsutil;
use crate::model::Roster;
use crate::store::{Store, credentials};

/// Why an account cannot take over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    Disabled,
    NoCredentials,
    /// Marked limited; the Unix time its limit resets.
    Limited(i64),
}

impl Skip {
    /// The reason as `switch` warnings print it.
    pub fn reason(&self) -> String {
        match self {
            Skip::Disabled => "disabled".into(),
            Skip::NoCredentials => "no stored credentials".into(),
            Skip::Limited(until) => match Local.timestamp_opt(*until, 0).single() {
                Some(at) => format!("limited until {}", at.format("%H:%M")),
                None => "limited".into(),
            },
        }
    }
}

/// `None` when `slot` can take over, else why not.
pub fn unavailable(store: &Store, roster: &Roster, slot: u32) -> Option<Skip> {
    if roster.record(slot).is_some_and(|r| r.disabled) {
        return Some(Skip::Disabled);
    }
    if !credentials::exists(store, slot) {
        return Some(Skip::NoCredentials);
    }
    limited(store).get(&slot).map(|until| Skip::Limited(*until))
}

/// The slot with the most headroom; ties go to the earliest slot.
pub fn most_headroom(known: &[(u32, f64)]) -> Option<(u32, f64)> {
    known.iter().copied().max_by(|a, b| {
        a.1.partial_cmp(&b.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.0.cmp(&a.0))
    })
}

fn now_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn limited_file(store: &Store) -> std::path::PathBuf {
    store.paths.backup_root.join("limited.json")
}

/// Slots marked limited, with the Unix time their limit resets.
pub fn limited(store: &Store) -> BTreeMap<u32, i64> {
    let now = now_s();
    fsutil::read_json(&limited_file(store))
        .ok()
        .flatten()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(slot, until)| Some((slot.parse().ok()?, until.as_i64()?)))
        .filter(|(_, until)| *until > now)
        .collect()
}

/// Keep `slot` out of rotation until `until` (Unix seconds).
pub fn mark_limited(store: &Store, slot: u32, until: i64) -> Result<()> {
    let path = limited_file(store);
    let _lock = fsutil::FileLock::acquire(
        &store.paths.backup_root.join(".limited.lock"),
        fsutil::FileLock::DEFAULT_TIMEOUT,
    )?;
    let mut marks: Map<String, Value> = limited(store)
        .into_iter()
        .map(|(s, u)| (s.to_string(), json!(u)))
        .collect();
    let mark = marks.entry(slot.to_string()).or_insert(Value::Null);
    *mark = json!(mark.as_i64().unwrap_or_default().max(until));
    fsutil::write_json_private(&path, &Value::Object(marks))
        .map_err(|err| fsutil::io_error(AgentsVibeError::Session, &path, &err))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn most_headroom_breaks_ties_by_slot() {
        assert_eq!(
            most_headroom(&[(3, 50.0), (1, 50.0), (2, 10.0)]),
            Some((1, 50.0))
        );
        assert_eq!(most_headroom(&[]), None);
    }
}

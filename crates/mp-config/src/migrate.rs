//! Forward migrations on the raw TOML table, before typed deserialization.
//! Add one `fn vN_to_vN1(&mut toml::Table)` per schema bump, append it to `STEPS`, and bump
//! `schema::CURRENT_VERSION`. A unit test checks that `STEPS` covers every bump.
//!
//! Rules (docs/SETTINGS_SPEC.md §10):
//! - A file without `version` is version 1, the first schema ever shipped.
//! - A file newer than this build is never migrated, rewritten or downgraded. The caller keeps
//!   the file byte-for-byte and runs on defaults.
//! - Unknown keys are not touched here. Typed deserialization ignores them, and the store
//!   carries them over on rewrite.

use toml::{Table, Value};

use crate::schema::CURRENT_VERSION;

/// Migrates one version forward: `STEPS[i]` turns version `i + 1` into `i + 2`.
pub type Step = fn(&mut Table);

/// One entry per schema bump, in order. Empty while the schema is at version 1.
const STEPS: &[Step] = &[];

/// Why a raw table cannot be migrated. Every variant leaves the file untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrateError {
    /// Written by a newer MacPadify; this build must not read it as its own schema.
    NewerVersion {
        /// The file's version.
        found: i64,
    },
    /// `version` is present but is not a positive integer.
    InvalidVersion,
    /// No step is registered for the bump from `from` to `from + 1`. This is a build error
    /// (a schema bump without its `STEPS` entry), so it fails loudly instead of stamping the
    /// version over an unmigrated table.
    MissingStep {
        /// The version the missing step would migrate from.
        from: i64,
    },
}

impl std::fmt::Display for MigrateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MigrateError::NewerVersion { found } => {
                write!(
                    f,
                    "settings version {found} is newer than supported version {CURRENT_VERSION}"
                )
            }
            MigrateError::InvalidVersion => {
                f.write_str("settings version is not a positive integer")
            }
            MigrateError::MissingStep { from } => {
                write!(
                    f,
                    "no migration step registered from settings version {from}"
                )
            }
        }
    }
}

/// Migrates `table` to [`CURRENT_VERSION`]. Returns `Ok(true)` when the table changed and the
/// caller should write it back.
pub fn migrate(table: &mut Table) -> Result<bool, MigrateError> {
    migrate_with(table, STEPS, CURRENT_VERSION)
}

/// [`migrate`] with an explicit step list and target version, so tests can exercise the chain.
/// Checks that every bump has a step before running any of them, so a missing step leaves the
/// table as it was.
pub fn migrate_with(table: &mut Table, steps: &[Step], current: u32) -> Result<bool, MigrateError> {
    let found = match table.get("version") {
        None => 1,
        Some(Value::Integer(n)) if *n >= 1 => *n,
        Some(_) => return Err(MigrateError::InvalidVersion),
    };
    let current = i64::from(current);
    if found > current {
        return Err(MigrateError::NewerVersion { found });
    }
    if found == current {
        return Ok(false);
    }
    // Version `v` → `v + 1` is `steps[v - 1]`; `v >= 1` here, so the index cannot underflow.
    if let Some(v) = (found..current).find(|v| step_index(*v).is_none_or(|i| i >= steps.len())) {
        return Err(MigrateError::MissingStep { from: v });
    }
    for v in found..current {
        if let Some(step) = step_index(v).and_then(|i| steps.get(i)) {
            step(table);
        }
    }
    table.insert("version".into(), Value::Integer(current));
    Ok(true)
}

/// Index into `STEPS` of the bump from version `v`, or `None` when `v` is not a valid version.
fn step_index(v: i64) -> Option<usize> {
    usize::try_from(v - 1).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> Table {
        text.parse().unwrap()
    }

    /// v1 → v2: `dragging.release_ms` was renamed `dragging.release_delay_ms`.
    fn rename_release_ms(t: &mut Table) {
        if let Some(Value::Table(d)) = t.get_mut("dragging") {
            if let Some(v) = d.remove("release_ms") {
                d.insert("release_delay_ms".into(), v);
            }
        }
    }

    /// v2 → v3: a new top-level section was added; older files get it from the step.
    fn add_marker(t: &mut Table) {
        t.insert("marker".into(), Value::String("v3".into()));
    }

    #[test]
    fn missing_version_is_treated_as_version_one() {
        let mut t = table("[general]\nenabled = false\n");
        assert_eq!(migrate_with(&mut t, &[], 1), Ok(false));
        assert!(
            !t.contains_key("version"),
            "current files are not rewritten just to add a version"
        );
    }

    #[test]
    fn missing_version_with_pending_steps_runs_every_step() {
        let mut t = table("[dragging]\nrelease_ms = 7\n");
        assert_eq!(
            migrate_with(&mut t, &[rename_release_ms, add_marker], 3),
            Ok(true)
        );
        assert_eq!(t["dragging"]["release_delay_ms"].as_integer(), Some(7));
        assert_eq!(t["marker"].as_str(), Some("v3"));
        assert_eq!(t["version"].as_integer(), Some(3));
    }

    #[test]
    fn steps_apply_in_order_from_the_file_version() {
        // A v2 file only needs the second step.
        let mut t = table("version = 2\n[dragging]\nrelease_ms = 7\n");
        assert_eq!(
            migrate_with(&mut t, &[rename_release_ms, add_marker], 3),
            Ok(true)
        );
        assert!(!t["dragging"]
            .as_table()
            .unwrap()
            .contains_key("release_delay_ms"));
        assert_eq!(t["marker"].as_str(), Some("v3"));
        assert_eq!(t["version"].as_integer(), Some(3));
    }

    #[test]
    fn current_version_is_left_alone() {
        let mut t = table("version = 3\nmarker = \"keep\"\n");
        let before = t.clone();
        assert_eq!(
            migrate_with(&mut t, &[rename_release_ms, add_marker], 3),
            Ok(false)
        );
        assert_eq!(t, before);
    }

    #[test]
    fn newer_version_is_refused_and_not_modified() {
        let mut t = table("version = 9\nmarker = \"future\"\n");
        let before = t.clone();
        assert_eq!(
            migrate_with(&mut t, &[rename_release_ms, add_marker], 3),
            Err(MigrateError::NewerVersion { found: 9 })
        );
        assert_eq!(
            t, before,
            "a newer file must never be downgraded or edited in memory"
        );
    }

    #[test]
    fn version_one_above_current_is_refused() {
        let mut t = table("version = 4\n");
        assert_eq!(
            migrate_with(&mut t, &[rename_release_ms, add_marker], 3),
            Err(MigrateError::NewerVersion { found: 4 })
        );
    }

    #[test]
    fn zero_negative_and_non_integer_versions_are_invalid() {
        for text in [
            "version = 0\n",
            "version = -2\n",
            "version = \"2\"\n",
            "version = 1.5\n",
            "version = true\n",
        ] {
            let mut t = table(text);
            assert_eq!(
                migrate_with(&mut t, &[], 1),
                Err(MigrateError::InvalidVersion),
                "{text:?}"
            );
        }
    }

    #[test]
    fn huge_version_is_newer_not_invalid() {
        let mut t = table(&format!("version = {}\n", i64::MAX));
        assert_eq!(
            migrate_with(&mut t, &[], 1),
            Err(MigrateError::NewerVersion { found: i64::MAX })
        );
    }

    #[test]
    fn missing_step_is_an_error_and_the_table_is_left_unstamped() {
        let mut t = table("version = 1\n[dragging]\nrelease_ms = 7\n");
        let before = t.clone();
        assert_eq!(
            migrate_with(&mut t, &[rename_release_ms], 3),
            Err(MigrateError::MissingStep { from: 2 }),
            "steps cover 1→2 only; 2→3 is missing"
        );
        assert_eq!(t, before, "a failed migration must not touch the table");
        assert_eq!(
            migrate_with(&mut t, &[], 3),
            Err(MigrateError::MissingStep { from: 1 })
        );
        assert_eq!(t, before);
    }

    #[test]
    fn missing_step_error_names_the_version() {
        let msg = MigrateError::MissingStep { from: 2 }.to_string();
        assert!(msg.contains('2'), "{msg}");
    }

    #[test]
    fn steps_registry_covers_every_schema_bump() {
        assert_eq!(
            STEPS.len() as u32,
            CURRENT_VERSION - 1,
            "add one STEPS entry per CURRENT_VERSION bump"
        );
    }

    #[test]
    fn public_migrate_accepts_current_files() {
        let mut t = table("version = 1\n");
        assert_eq!(migrate(&mut t), Ok(false));
    }

    #[test]
    fn error_messages_name_the_versions() {
        let msg = MigrateError::NewerVersion { found: 9 }.to_string();
        assert!(
            msg.contains('9') && msg.contains(&CURRENT_VERSION.to_string()),
            "{msg}"
        );
    }
}

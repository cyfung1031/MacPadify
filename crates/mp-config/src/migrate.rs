//! Forward migrations on the raw TOML table, before typed deserialization.
//! Add one `fn vN_to_vN1(&mut toml::Table)` per schema bump and register it in `STEPS`.

use crate::schema::CURRENT_VERSION;

type Step = fn(&mut toml::Table);

/// `STEPS[i]` migrates version `i + 1` → `i + 2`.
const STEPS: &[Step] = &[];

/// Returns true when the table was changed (caller re-saves).
pub fn migrate(table: &mut toml::Table) -> bool {
    let from = table
        .get("version")
        .and_then(|v| v.as_integer())
        .unwrap_or(CURRENT_VERSION as i64);
    let mut changed = false;
    for v in from.max(1)..CURRENT_VERSION as i64 {
        if let Some(step) = STEPS.get((v - 1) as usize) {
            step(table);
            changed = true;
        }
    }
    if from != CURRENT_VERSION as i64 {
        table.insert(
            "version".into(),
            toml::Value::Integer(CURRENT_VERSION as i64),
        );
        changed = true;
    }
    changed
}

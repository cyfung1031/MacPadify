//! Windows touchpad settings with originals bookkeeping (WINDOWS_INTEGRATION.md §4).
//! Before MacPadify first changes a key, its value is saved in `windows-originals.toml` (data
//! folder), or the fact that the key had no value. Restoring puts those back and deletes the
//! file. The file outlives crashes, so `macpadify --restore-windows` can always undo MacPadify.
//!
//! Fail closed: a damaged file is moved aside, and no Windows setting changes until the moved
//! file is removed by hand. Guessing the originals would make MacPadify's own values permanent.
//! A file that is present but lists nothing is damaged too: MacPadify deletes the file when
//! nothing is left to restore, so it never writes an empty one.
//!
//! Each original records where it was read (live settings or registry). The key is written and
//! restored there and nowhere else, even when the live settings come or go in between: a value
//! created in the registry is deleted from the registry. While that place is unavailable the
//! original stays recorded and the operation fails, to be retried.
//!
//! The file names the Windows account whose settings it holds, because accounts can share a portable
//! data folder. For any other account it is neither used nor changed. Their agents can run at the same
//! time, so each change holds a lock between processes, from checking that the file is still the one
//! this process knows until Windows and the file are both written.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use mp_config::{atomic_write, Paths, SystemPlan, SystemTouchpadKey};
use mp_i18n::{t, tf};
use mp_platform::sid::UserSid;
use mp_platform::{Changes, Error, SystemTouchpad, TouchpadBackend};
use serde::{Deserialize, Serialize};

/// Format version written by this build. Older files still load:
/// - version 1 has no `version` key: a bare table of `key = value`, keys that had a value only;
/// - version 2 added `absent`, but not where each value was read;
/// - version 3 added that, but not whose settings they are.
const FORMAT_VERSION: u32 = 4;
/// Where a damaged originals file is moved. While it exists, MacPadify stays fail-closed.
const QUARANTINE_FILE: &str = "windows-originals.corrupt.toml";
/// Locked while an agent or a maintenance command changes the originals. It stays, empty: deleting a
/// lock file would let two processes lock two different ones.
const LOCK_FILE: &str = "windows-originals.lock";
/// How long to wait for another process that holds the lock.
const LOCK_WAIT: Duration = Duration::from_secs(2);

/// Format version 2 on disk. Both fields were always written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileV2 {
    #[allow(dead_code)]
    version: u32,
    absent: BTreeSet<SystemTouchpadKey>,
    values: BTreeMap<SystemTouchpadKey, u32>,
}

/// Format versions 3 and 4 on disk. Every field but `owner` is always written, so a missing one
/// means damage.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileV4 {
    version: u32,
    /// The SID of the account whose settings these are. Not in version 3, and left out when it is
    /// not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<String>,
    /// Keys that had no registry value before MacPadify wrote one. Restore deletes them.
    absent: BTreeSet<SystemTouchpadKey>,
    /// Values read from the registry.
    registry: BTreeMap<SystemTouchpadKey, u32>,
    /// Values read from the live settings.
    live: BTreeMap<SystemTouchpadKey, u32>,
    /// Values from a file that did not say where they were read.
    unknown: BTreeMap<SystemTouchpadKey, u32>,
}

/// What a key was before MacPadify changed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Original {
    /// The registry had no value.
    Absent,
    Registry(u32),
    Live(u32),
    /// From an older file: restored to wherever the key lives now.
    Unknown(u32),
}

type Journal = BTreeMap<SystemTouchpadKey, Original>;

/// Whether Windows does a gesture: see [`Originals::does_windows`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Does {
    Known(bool),
    /// The registry was changed, and Windows may go on with the value from `before` until the user
    /// signs out, or go by what is `set` already. `None`: whether it was changed, and from what, is
    /// not known.
    Unsettled {
        set: bool,
        before: Option<bool>,
    },
    /// It could not be read yet. `recorded`: MacPadify took charge of the key before.
    Unknown {
        recorded: bool,
    },
}

pub struct Originals {
    path: PathBuf,
    /// Per key MacPadify changed: what it was before.
    originals: Journal,
    /// This process's account, when it is known.
    me: Option<UserSid>,
    /// The account the file names. A file that names none is not claimed for this account: it may
    /// be another one's. It ends with the restore that deletes it.
    owner: Option<UserSid>,
    /// Why no Windows setting may change: the originals file is damaged, unreadable or not this
    /// account's.
    blocked: Option<String>,
    /// What the registry held when a key was first changed since the user signed in: what Windows may
    /// still go by until the user signs out.
    in_effect: BTreeMap<SystemTouchpadKey, Option<u32>>,
    /// Whether what earlier runs changed since sign-in was added to `in_effect`; an error while it
    /// cannot be read.
    recalled: Option<Result<(), ()>>,
    /// Waiting for the lock ends here even if [`LOCK_WAIT`] is longer.
    lock_until: Option<Instant>,
    /// Keys whose registry value differs from `in_effect`.
    after_signout: BTreeSet<SystemTouchpadKey>,
    /// Whether Windows does the gesture of each key, as far as was known last. See
    /// [`Originals::does_windows`].
    windows_does: BTreeMap<SystemTouchpadKey, bool>,
    /// Keys that were read from the live settings: these take effect at once.
    live: BTreeSet<SystemTouchpadKey>,
}

impl Originals {
    /// Read once at startup; kept in memory afterwards. Never fails: a problem is reported by
    /// [`Originals::blocked`] and makes every change refuse.
    pub fn load(paths: &Paths) -> Self {
        Self::load_as(paths, mp_platform::user_sid().ok())
    }

    /// [`Originals::load`] for the account `me`.
    fn load_as(paths: &Paths, me: Option<UserSid>) -> Self {
        let mut owner = me.clone();
        let path = paths.windows_originals();
        let quarantine = path.with_file_name(QUARANTINE_FILE);
        let (originals, blocked) = if quarantine.exists() {
            (BTreeMap::new(), Some(quarantined(&quarantine)))
        } else {
            match std::fs::read_to_string(&path) {
                Ok(text) => match parse(&text) {
                    Ok(file) if file.owner.is_some() && file.owner != me => {
                        (BTreeMap::new(), Some(other_account(&path)))
                    }
                    Ok(file) => {
                        owner = file.owner;
                        (file.originals, None)
                    }
                    Err(e) => {
                        // Moved, not deleted: the values it lists are the only record of what
                        // the user had before MacPadify.
                        let reason = match std::fs::rename(&path, &quarantine) {
                            Ok(()) => format!(
                                "{} is damaged ({e}) and was moved to {}, so no Windows touchpad \
                                 setting is changed: check the Windows touchpad settings by hand \
                                 (that file lists the values MacPadify had saved), then delete it",
                                path.display(),
                                quarantine.display()
                            ),
                            Err(r) => format!(
                                "{} is damaged ({e}) and could not be moved aside ({r}), so no \
                                 Windows touchpad setting is changed: fix or delete that file by hand",
                                path.display()
                            ),
                        };
                        (BTreeMap::new(), Some(reason))
                    }
                },
                Err(e) if e.kind() == io::ErrorKind::NotFound => (BTreeMap::new(), None),
                Err(e) => (
                    BTreeMap::new(),
                    Some(format!(
                        "{} cannot be read ({e}), so no Windows touchpad setting is changed: it \
                         is kept, and macpadify --restore-windows can run again once the cause \
                         is fixed",
                        path.display()
                    )),
                ),
            }
        };
        if let Some(reason) = &blocked {
            log::warn!("Windows touchpad settings will not be changed: {reason}");
        }
        Originals {
            path,
            originals,
            me,
            owner,
            blocked,
            in_effect: BTreeMap::new(),
            recalled: None,
            lock_until: None,
            after_signout: BTreeSet::new(),
            windows_does: BTreeMap::new(),
            live: BTreeSet::new(),
        }
    }

    /// Takes over what an earlier run changed since the user signed in, unless that is done. After
    /// an error every registry value may be one that waits for the sign-out.
    pub fn recall(&mut self, touchpad: &dyn SystemTouchpad) -> mp_platform::Result<()> {
        if self.recalled == Some(Ok(())) {
            return Ok(());
        }
        self.recalled = Some(Err(()));
        let earlier = touchpad.at_sign_in()?;
        self.recalled = Some(Ok(()));
        let keys: Vec<SystemTouchpadKey> = earlier.keys().copied().collect();
        if keys.is_empty() {
            return Ok(());
        }
        for (key, before) in earlier {
            self.in_effect.entry(key).or_insert(before);
            self.after_signout.insert(key);
        }
        // This settles the ones that are back at their value.
        self.does_windows(touchpad, &keys);
        Ok(())
    }

    /// Whether Windows may still go by another value of `key`, for all that is known.
    fn may_wait(&self, key: &SystemTouchpadKey) -> bool {
        self.after_signout.contains(key)
            || (self.recalled == Some(Err(())) && !self.live.contains(key))
    }

    /// What is known about Windows doing the gesture of each key. A value of 0 means that it does
    /// not; without a value it does (Windows' default). When a key cannot be read where it belongs,
    /// what was known last holds.
    pub fn does_windows(
        &mut self,
        touchpad: &dyn SystemTouchpad,
        keys: &[SystemTouchpadKey],
    ) -> BTreeMap<SystemTouchpadKey, Does> {
        let place = |o: &Original| match o {
            Original::Absent | Original::Registry(_) => Some(TouchpadBackend::Registry),
            Original::Live(_) => Some(TouchpadBackend::Live),
            Original::Unknown(_) => None,
        };
        for (key, reading) in touchpad.read(keys) {
            match reading {
                Ok(r) => {
                    let place = self.originals.get(&key).and_then(place);
                    if place.is_none_or(|p| p == r.backend) {
                        self.windows_does.insert(key, r.value != Some(0));
                        self.settle(key, r.value);
                        match r.backend {
                            TouchpadBackend::Live => self.live.insert(key),
                            TouchpadBackend::Registry => self.live.remove(&key),
                        };
                    }
                }
                Err(e) => log::warn!("the Windows setting {key:?} cannot be read: {e}"),
            }
        }
        let known = |key| match self.windows_does.get(key) {
            None => Does::Unknown {
                recorded: self.originals.contains_key(key),
            },
            Some(set) if self.may_wait(key) => Does::Unsettled {
                set: *set,
                before: self.in_effect.get(key).map(|value| *value != Some(0)),
            },
            Some(set) => Does::Known(*set),
        };
        keys.iter().map(|key| (*key, known(key))).collect()
    }

    /// Whether Windows is to do the gesture of `key`, which left the plan. `restoring`: such keys go
    /// back to their originals. One that went back is no longer recorded, but Windows may do it only
    /// after a sign-out.
    pub fn returns(&self, key: SystemTouchpadKey, restoring: bool) -> bool {
        match self.originals.get(&key) {
            Some(Original::Absent) => restoring,
            Some(Original::Registry(v) | Original::Live(v) | Original::Unknown(v)) => {
                restoring && *v != 0
            }
            None => self.may_wait(&key) && self.windows_does.get(&key) == Some(&true),
        }
    }

    /// Why Windows settings are left alone: the originals file is damaged, or not this account's.
    pub fn blocked(&self) -> Option<&str> {
        self.blocked.as_deref()
    }

    /// What to tell the user after a failed restore. Only a failed write keeps the file for a
    /// retry; a blocked file's reason already says what to do, and the file may have moved. A
    /// deleted file that could not be written again is not kept either.
    pub fn restore_retry_hint(&self) -> Option<&'static str> {
        match self.blocked {
            None if self.path.exists() => Some(t(
                "windows-originals.toml is kept; run macpadify --restore-windows again once the \
                 cause is fixed.",
            )),
            _ => None,
        }
    }

    /// Apply `plan`. A key the plan newly touches has its original written durably first, so a
    /// failure after that still leaves a way back. With `restore_removed`, keys the plan no
    /// longer mentions go back to their originals and leave the file (quit or disable).
    pub fn apply_plan(
        &mut self,
        touchpad: &mut dyn SystemTouchpad,
        plan: &SystemPlan,
        restore_removed: bool,
    ) -> mp_platform::Result<()> {
        self.check_open()?;
        if plan.0.is_empty() && (self.originals.is_empty() || !restore_removed) {
            return Ok(());
        }
        let _lock = self.lock()?;
        // Every new key is read and recorded before anything is written.
        let new: Vec<SystemTouchpadKey> = plan
            .0
            .keys()
            .filter(|k| !self.originals.contains_key(*k))
            .copied()
            .collect();
        // A key that cannot be read is left alone, and the rest goes ahead.
        let mut unread = None;
        let mut next = self.originals.clone();
        if !new.is_empty() {
            for (key, reading) in touchpad.read(&new) {
                let reading = match reading {
                    Ok(reading) => reading,
                    Err(e) => {
                        unread.get_or_insert(e);
                        continue;
                    }
                };
                let original = match (reading.backend, reading.value) {
                    (_, None) => Original::Absent,
                    (TouchpadBackend::Registry, Some(v)) => Original::Registry(v),
                    (TouchpadBackend::Live, Some(v)) => Original::Live(v),
                };
                next.insert(key, original);
            }
        }
        let gone = !self.originals.is_empty() && !plan.0.is_empty() && !self.path.exists();
        if gone {
            // Someone deleted the file. Without it a crash would lose the way back.
            log::warn!("{} is gone; writing it again", self.path.display());
        }
        if gone || next != self.originals {
            self.store(next)?;
        }
        if restore_removed {
            let leaving: Vec<SystemTouchpadKey> = self
                .originals
                .keys()
                .filter(|k| !plan.0.contains_key(*k))
                .copied()
                .collect();
            self.restore_keys(touchpad, &leaving)?;
        }
        // Never one whose original is not recorded.
        let recorded = plan.0.keys().filter(|k| self.originals.contains_key(*k));
        let keys: Vec<SystemTouchpadKey> = recorded.copied().collect();
        let mut live = SystemPlan::default();
        let mut registry = SystemPlan::default();
        for (key, backend) in self.backends(touchpad, &keys, &mut unread) {
            match backend {
                TouchpadBackend::Live => live.0.insert(key, plan.0[&key]),
                TouchpadBackend::Registry => registry.0.insert(key, plan.0[&key]),
            };
        }
        // Live first: it is the one that can be unavailable, and then nothing was written.
        for (backend, part) in [
            (TouchpadBackend::Live, live),
            (TouchpadBackend::Registry, registry),
        ] {
            if part.0.is_empty() {
                continue;
            }
            self.write(touchpad, backend, &part)?;
        }
        unread.map_or(Ok(()), Err)
    }

    /// Whether something was changed that Windows may only follow after a sign-out.
    pub fn needs_signout(&self) -> bool {
        !self.after_signout.is_empty()
    }

    /// Whether a changed key lives in the registry, so a value may need a sign-out to take effect.
    pub fn uses_registry(&self) -> bool {
        self.originals
            .values()
            .any(|o| matches!(o, Original::Absent | Original::Registry(_)))
    }

    /// Writes `part` and keeps track of what waits for a sign-out.
    fn write(
        &mut self,
        touchpad: &mut dyn SystemTouchpad,
        backend: TouchpadBackend,
        part: &SystemPlan,
    ) -> mp_platform::Result<()> {
        let mut changed = Changes::new();
        let result = touchpad.apply(backend, part, &mut changed);
        self.confirmed(touchpad, part.0.keys(), &changed);
        // Also after an error: a retry does not change these again, so it would not report them.
        self.track(changed, |key| part.0.get(&key).copied());
        if result.is_ok() {
            for (key, value) in &part.0 {
                self.windows_does.insert(*key, *value != 0);
                self.settle(*key, Some(*value));
            }
        }
        if self.needs_signout() {
            log::info!(
                "these Windows settings may apply after sign-out: {:?}",
                self.after_signout
            );
        }
        result
    }

    /// Forgets what waited for a sign-out and has been confirmed by Windows since: that is no longer
    /// recorded, and not among the `changed`.
    fn confirmed<'a>(
        &mut self,
        touchpad: &dyn SystemTouchpad,
        keys: impl Iterator<Item = &'a SystemTouchpadKey>,
        changed: &Changes,
    ) {
        if self.after_signout.is_empty() {
            return;
        }
        let Ok(waiting) = touchpad.at_sign_in() else {
            return;
        };
        for key in keys {
            if !waiting.contains_key(key) && !changed.iter().any(|(k, _)| k == key) {
                self.after_signout.remove(key);
                self.in_effect.remove(key);
            }
        }
    }

    /// Remembers what was `changed`, each key to the value `now` gives.
    fn track(&mut self, changed: Changes, now: impl Fn(SystemTouchpadKey) -> Option<u32>) {
        for (key, before) in changed {
            self.in_effect.entry(key).or_insert(before);
            self.after_signout.insert(key);
            self.settle(key, now(key));
        }
    }

    /// `key` holds `value` now: when that is what is in effect, nothing waits for a sign-out.
    fn settle(&mut self, key: SystemTouchpadKey, value: Option<u32>) {
        if self.in_effect.get(&key) == Some(&value) {
            self.after_signout.remove(&key);
        }
    }

    /// [`Originals::restore`] that gives up waiting for another process at `deadline`.
    pub fn restore_by(
        &mut self,
        touchpad: &mut dyn SystemTouchpad,
        deadline: Instant,
    ) -> mp_platform::Result<()> {
        self.lock_until = Some(deadline);
        let result = self.restore(touchpad);
        self.lock_until = None;
        result
    }

    /// Put every original back and delete the file. Originals that could not be put back stay in
    /// the file, so a later restore (`--restore-windows`, or the next quit) finishes the job.
    pub fn restore(&mut self, touchpad: &mut dyn SystemTouchpad) -> mp_platform::Result<()> {
        self.check_open()?;
        if self.originals.is_empty() {
            return Ok(());
        }
        let _lock = self.lock()?;
        // MacPadify quits or is removed: the values matter more than knowing what waits.
        touchpad.change_unrecorded();
        let keys: Vec<SystemTouchpadKey> = self.originals.keys().copied().collect();
        self.restore_keys(touchpad, &keys)
    }

    /// Where each recorded key is written: where its original was read. An original of unknown
    /// origin goes where the key lives now; one that cannot be read is left out, with the first error
    /// in `unread`.
    fn backends(
        &self,
        touchpad: &dyn SystemTouchpad,
        keys: &[SystemTouchpadKey],
        unread: &mut Option<Error>,
    ) -> BTreeMap<SystemTouchpadKey, TouchpadBackend> {
        let mut out = BTreeMap::new();
        let mut unknown = Vec::new();
        for key in keys {
            match self.originals.get(key) {
                Some(Original::Live(_)) => {
                    out.insert(*key, TouchpadBackend::Live);
                }
                Some(Original::Absent | Original::Registry(_)) => {
                    out.insert(*key, TouchpadBackend::Registry);
                }
                Some(Original::Unknown(_)) | None => unknown.push(*key),
            }
        }
        if !unknown.is_empty() {
            for (key, reading) in touchpad.read(&unknown) {
                match reading {
                    Ok(r) => {
                        out.insert(key, r.backend);
                    }
                    Err(e) => {
                        unread.get_or_insert(e);
                    }
                }
            }
        }
        out
    }

    fn check_open(&self) -> mp_platform::Result<()> {
        match &self.blocked {
            None => Ok(()),
            Some(reason) => Err(os_error("windows-originals.toml", reason)),
        }
    }

    /// Keeps other processes from changing the file until the result is dropped, and checks that it is
    /// still the one this process knows. If it is not, nothing may change any more ([`Self::blocked`]):
    /// this process would overwrite or delete what another account saved.
    fn lock(&mut self) -> mp_platform::Result<File> {
        let failed = |e: io::Error| os_error("lock windows-originals.toml", e);
        let path = self.path.with_file_name(LOCK_FILE);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(failed)?;
        }
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(failed)?;
        let deadline = Instant::now() + LOCK_WAIT;
        let deadline = self.lock_until.map_or(deadline, |d| d.min(deadline));
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(failed(e.into())),
            }
        }
        if let Some(reason) = self.changed_by_others()? {
            log::warn!("Windows touchpad settings will not be changed: {reason}");
            self.blocked = Some(reason);
        }
        self.check_open()?;
        Ok(file)
    }

    /// Why the file on disk is not the one this process loaded or wrote; `None` when it is.
    fn changed_by_others(&self) -> mp_platform::Result<Option<String>> {
        let changed = || {
            format!(
                "{} was changed by another MacPadify, so no Windows touchpad setting is changed: \
                 start MacPadify again",
                self.path.display()
            )
        };
        // Another process found the file damaged and moved it.
        let quarantine = self.path.with_file_name(QUARANTINE_FILE);
        if quarantine.exists() {
            return Ok(Some(quarantined(&quarantine)));
        }
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            // This account's own values are still right when someone deleted the file, and it is
            // written again before anything changes. Values of unknown origin may have been another account's, which has restored them.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let lost = !self.originals.is_empty() && self.owner != self.me;
                return Ok(lost.then(changed));
            }
            Err(e) => return Err(os_error("read windows-originals.toml", e)),
        };
        Ok(match parse(&text) {
            Ok(file) if file.owner.is_some() && file.owner != self.me => {
                Some(other_account(&self.path))
            }
            Ok(file) if file.owner == self.owner && file.originals == self.originals => None,
            _ => Some(changed()),
        })
    }

    /// Puts back the original of each key, deleting the ones that had no value, and drops what
    /// was put back from the file. One place failing does not stop the other; the first error
    /// is returned and its keys stay recorded. A deleted file is written again first, because
    /// what cannot be put back would otherwise be lost when this process ends.
    fn restore_keys(
        &mut self,
        touchpad: &mut dyn SystemTouchpad,
        keys: &[SystemTouchpadKey],
    ) -> mp_platform::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        if !self.path.exists() {
            log::warn!("{} is gone; writing it again", self.path.display());
            // Restoring matters more than the file: the values are still in memory.
            if let Err(e) = self.store(self.originals.clone()) {
                log::warn!("restoring without the file: {e}");
            }
        }
        let mut first_error = None;
        let backends = self.backends(touchpad, keys, &mut first_error);
        let mut live = SystemPlan::default();
        let mut registry = SystemPlan::default();
        let mut absent = Vec::new();
        for key in keys {
            let value = match self.originals[key] {
                Original::Absent => {
                    absent.push(*key);
                    continue;
                }
                Original::Registry(v) | Original::Live(v) => v,
                // An older record may be a registry 0, which the live settings do not allow.
                Original::Unknown(v) if *key == SystemTouchpadKey::CursorSpeed => v.max(1),
                Original::Unknown(v) => v,
            };
            match backends.get(key) {
                Some(TouchpadBackend::Live) => live.0.insert(*key, value),
                Some(TouchpadBackend::Registry) => registry.0.insert(*key, value),
                None => continue, // unreadable: it stays recorded
            };
        }
        let mut next = self.originals.clone();
        let mut restored =
            |result: mp_platform::Result<()>, done: &[SystemTouchpadKey]| match result {
                Ok(()) => next.retain(|k, _| !done.contains(k)),
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            };
        for (backend, part) in [
            (TouchpadBackend::Live, live),
            (TouchpadBackend::Registry, registry),
        ] {
            if !part.0.is_empty() {
                let done: Vec<SystemTouchpadKey> = part.0.keys().copied().collect();
                restored(self.write(touchpad, backend, &part), &done);
            }
        }
        if !absent.is_empty() {
            let mut changed = Changes::new();
            let removed = touchpad.remove(&absent, &mut changed);
            self.confirmed(touchpad, absent.iter(), &changed);
            self.track(changed, |_| None);
            if removed.is_ok() {
                for key in &absent {
                    self.windows_does.insert(*key, true);
                    self.settle(*key, None);
                }
            }
            restored(removed, &absent);
        }
        let stored = if next.len() == self.originals.len() {
            Ok(())
        } else {
            self.store(next)
        };
        first_error.map_or(stored, Err)
    }

    /// Make `next` the file's content, deleting the file when nothing is recorded, then keep it.
    fn store(&mut self, next: Journal) -> mp_platform::Result<()> {
        if next.is_empty() {
            match std::fs::remove_file(&self.path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(os_error("delete windows-originals.toml", e)),
            }
            // The next file is a new one, with this account's settings.
            self.owner = self.me.clone();
        } else {
            let text = serialize(&next, self.owner.as_ref())
                .map_err(|e| os_error("serialize windows-originals", e))?;
            atomic_write(&self.path, text.as_bytes())
                .map_err(|e| os_error("write windows-originals.toml", e))?;
        }
        self.originals = next;
        Ok(())
    }
}

fn os_error(api: &'static str, detail: impl std::fmt::Display) -> Error {
    Error::Os {
        api,
        detail: detail.to_string(),
    }
}

/// Why nothing changes while the moved file at `quarantine` is there.
fn quarantined(quarantine: &Path) -> String {
    format!(
        "{} is in place, so no Windows touchpad setting is changed: check the Windows touchpad \
         settings by hand, then delete that file",
        quarantine.display()
    )
}

/// Why the file at `path` is left alone by any account but its own.
fn other_account(path: &Path) -> String {
    tf(
        "{} holds the touchpad settings of another Windows account, so no Windows touchpad setting \
         is changed: run macpadify --restore-windows as that account, then start MacPadify again \
         here. If that account no longer exists, delete the file",
        &[&path.display().to_string()],
    )
}

/// Whether a maintenance command may use the saved originals. The texts are for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// They are this account's, or there are none.
    Allowed,
    /// They are another account's, so this one has nothing to restore.
    OtherAccount(String),
    /// Nobody can tell whose they are.
    Unverified(String),
}

/// Whether a maintenance command that runs as `me` may use the saved originals in `paths`.
/// `at_desktop`: `me` is known to be the user signed in to the desktop. This only reads.
///
/// A file that names its account decides by itself. One that does not (an older version, or damaged)
/// is `me`'s when the data folder is, but a portable folder can be shared; then only the user at the
/// desktop may use it.
pub fn check_owner(paths: &Paths, me: Option<&UserSid>, at_desktop: bool) -> Access {
    let path = paths.windows_originals();
    let owner = match std::fs::read_to_string(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Access::Allowed,
        Err(_) => None,
        Ok(text) => parse(&text).ok().and_then(|file| file.owner),
    };
    match owner {
        Some(owner) if Some(&owner) == me => Access::Allowed,
        Some(_) => Access::OtherAccount(other_account(&path)),
        None if at_desktop || !paths.portable => Access::Allowed,
        None => Access::Unverified(tf(
            "{} does not say whose touchpad settings it holds, and Windows did \
             not say who is signed in. Sign in to Windows as the user of MacPadify and run this \
             command from that desktop",
            &[&path.display().to_string()],
        )),
    }
}

/// What a file holds.
#[derive(Debug, PartialEq, Eq)]
struct Contents {
    originals: Journal,
    owner: Option<UserSid>,
}

/// Read any supported format. One bad entry makes the whole file unusable, and so does a file
/// that lists nothing: nothing is trusted partly.
fn parse(text: &str) -> Result<Contents, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut originals = Journal::new();
    let mut owner = None;
    let mut add = |entries: Vec<(SystemTouchpadKey, Original)>| {
        for (key, original) in entries {
            if originals.insert(key, original).is_some() {
                return Err(format!("{key:?} is recorded more than once"));
            }
        }
        Ok(())
    };
    fn values(
        map: BTreeMap<SystemTouchpadKey, u32>,
        kind: fn(u32) -> Original,
    ) -> Vec<(SystemTouchpadKey, Original)> {
        map.into_iter().map(|(k, v)| (k, kind(v))).collect()
    }
    fn absent(set: BTreeSet<SystemTouchpadKey>) -> Vec<(SystemTouchpadKey, Original)> {
        set.into_iter().map(|k| (k, Original::Absent)).collect()
    }
    match table.get("version") {
        None => {
            let map = toml::from_str(text).map_err(|e| e.to_string())?;
            add(values(map, Original::Unknown))?;
        }
        Some(toml::Value::Integer(2)) => {
            let file: FileV2 = toml::from_str(text).map_err(|e| e.to_string())?;
            // Only the registry can lack a value, so these are certain.
            add(absent(file.absent))?;
            add(values(file.values, Original::Unknown))?;
        }
        Some(toml::Value::Integer(v @ (3 | 4))) => {
            let file: FileV4 = toml::from_str(text).map_err(|e| e.to_string())?;
            if let Some(sid) = &file.owner {
                owner = UserSid::parse(sid).filter(|_| *v == 4);
                if owner.is_none() {
                    return Err("its owner is not valid".into());
                }
            }
            add(absent(file.absent))?;
            add(values(file.registry, Original::Registry))?;
            add(values(file.live, Original::Live))?;
            add(values(file.unknown, Original::Unknown))?;
        }
        Some(other) => return Err(format!("format version {other} is not supported")),
    }
    if originals.is_empty() {
        return Err("it lists no saved values".into());
    }
    Ok(Contents { originals, owner })
}

fn serialize(originals: &Journal, owner: Option<&UserSid>) -> Result<String, toml::ser::Error> {
    let mut file = FileV4 {
        version: FORMAT_VERSION,
        owner: owner.map(UserSid::to_string),
        absent: BTreeSet::new(),
        registry: BTreeMap::new(),
        live: BTreeMap::new(),
        unknown: BTreeMap::new(),
    };
    for (&key, original) in originals {
        match *original {
            Original::Absent => {
                file.absent.insert(key);
            }
            Original::Registry(v) => {
                file.registry.insert(key, v);
            }
            Original::Live(v) => {
                file.live.insert(key, v);
            }
            Original::Unknown(v) => {
                file.unknown.insert(key, v);
            }
        }
    }
    toml::to_string(&file)
}

/// A fresh data folder for one test (`Paths` with no file in it yet).
#[cfg(test)]
pub(crate) fn scratch_paths(name: &str) -> Paths {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "macpadify-agent-{name}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    Paths {
        root,
        portable: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_config::SystemTouchpadKey as K;
    use mp_platform::mock::{MemorySystemTouchpad, TouchpadCall, TouchpadState};
    use mp_platform::{Readings, SystemCapabilities};
    use std::sync::{Arc, Mutex};

    fn plan(pairs: &[(K, u32)]) -> SystemPlan {
        SystemPlan(pairs.iter().copied().collect())
    }

    /// A touchpad mock holding `values`, plus the handle that inspects and injects failures.
    fn touchpad(values: &[(K, u32)]) -> (MemorySystemTouchpad, Arc<Mutex<TouchpadState>>) {
        let mock = MemorySystemTouchpad::default();
        let state = mock.shared();
        state.lock().unwrap().values = values.iter().copied().collect();
        (mock, state)
    }

    fn value(state: &Arc<Mutex<TouchpadState>>, key: K) -> Option<u32> {
        state.lock().unwrap().values.get(&key).copied()
    }

    fn write_file(paths: &Paths, text: &str) {
        std::fs::create_dir_all(&paths.root).unwrap();
        std::fs::write(paths.windows_originals(), text).unwrap();
    }

    /// The touchpad mock, plus a record of what the originals file held on disk at each write.
    struct CheckingTouchpad {
        inner: MemorySystemTouchpad,
        file: PathBuf,
        on_disk_before_write: Vec<Option<Journal>>,
    }

    impl CheckingTouchpad {
        fn snapshot(&mut self) {
            let text = std::fs::read_to_string(&self.file).ok();
            self.on_disk_before_write
                .push(text.and_then(|t| parse(&t).ok()).map(|file| file.originals));
        }
    }

    impl SystemTouchpad for CheckingTouchpad {
        fn capabilities(&self) -> mp_platform::Result<SystemCapabilities> {
            self.inner.capabilities()
        }
        fn read(&self, keys: &[K]) -> Readings {
            self.inner.read(keys)
        }
        fn apply(
            &mut self,
            backend: TouchpadBackend,
            plan: &SystemPlan,
            changed: &mut Changes,
        ) -> mp_platform::Result<()> {
            self.snapshot();
            self.inner.apply(backend, plan, changed)
        }
        fn remove(&mut self, keys: &[K], changed: &mut Changes) -> mp_platform::Result<()> {
            self.snapshot();
            self.inner.remove(keys, changed)
        }
        fn at_sign_in(&self) -> mp_platform::Result<BTreeMap<K, Option<u32>>> {
            self.inner.at_sign_in()
        }
        fn change_unrecorded(&mut self) {
            self.inner.change_unrecorded();
        }
    }

    fn sid(text: &str) -> Option<UserSid> {
        Some(UserSid::parse(text).unwrap())
    }

    const ALICE: &str = "S-1-5-21-1-2-3-1001";
    const BOB: &str = "S-1-5-21-1-2-3-500";

    /// Two accounts share a portable data folder.
    #[test]
    fn the_originals_of_another_account_are_neither_used_nor_changed() {
        let mut paths = scratch_paths("owner");
        paths.portable = true;
        let file = paths.windows_originals();
        let (mut alices, _) = touchpad(&[(K::TapEnabled, 0)]);
        Originals::load_as(&paths, sid(ALICE))
            .apply_plan(&mut alices, &plan(&[(K::TapEnabled, 1)]), true)
            .unwrap();
        let before = std::fs::read_to_string(&file).unwrap();
        assert!(before.contains(ALICE), "{before}");

        // Bob, and an account that cannot be told.
        for me in [sid(BOB), None] {
            // Not even when the session looks right.
            let access = check_owner(&paths, me.as_ref(), true);
            assert!(matches!(access, Access::OtherAccount(_)), "{access:?}");
            let (mut bobs, state) = touchpad(&[(K::TapEnabled, 7)]);
            let mut originals = Originals::load_as(&paths, me);
            assert!(originals.blocked().is_some());
            assert!(originals.restore(&mut bobs).is_err());
            let wanted = plan(&[(K::TapEnabled, 1)]);
            assert!(originals.apply_plan(&mut bobs, &wanted, true).is_err());
            assert_eq!(value(&state, K::TapEnabled), Some(7));
            assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
        }

        // Alice needs no answer about the session. Afterwards the folder is free for Bob.
        let access = |me: &str| check_owner(&paths, sid(me).as_ref(), false);
        assert_eq!(access(ALICE), Access::Allowed);
        Originals::load_as(&paths, sid(ALICE))
            .restore(&mut alices)
            .unwrap();
        assert!(!file.exists());
        assert_eq!(access(BOB), Access::Allowed);
        assert!(Originals::load_as(&paths, sid(BOB)).blocked().is_none());
    }

    /// Two accounts start with nothing saved, and each turns MacPadify on later.
    #[test]
    fn a_file_saved_by_another_account_after_the_start_is_left_alone() {
        let paths = scratch_paths("owner-race");
        let file = paths.windows_originals();
        let on = plan(&[(K::TapEnabled, 1)]);
        let (mut alices, alice_state) = touchpad(&[(K::TapEnabled, 0)]);
        let (mut bobs, bob_state) = touchpad(&[(K::TapEnabled, 7)]);
        let mut alice = Originals::load_as(&paths, sid(ALICE));
        let mut bob = Originals::load_as(&paths, sid(BOB));

        alice.apply_plan(&mut alices, &on, true).unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(bob.apply_plan(&mut bobs, &on, true).is_err());
        assert!(bob.blocked().unwrap().contains("another Windows account"));
        assert_eq!(value(&bob_state, K::TapEnabled), Some(7));
        bob.restore(&mut bobs).unwrap_err();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);

        alice.restore(&mut alices).unwrap();
        assert_eq!(value(&alice_state, K::TapEnabled), Some(0));
        assert!(!file.exists());
    }

    /// Both loaded a file that names no account. Only the first one restores from it.
    #[test]
    fn a_file_without_an_owner_is_restored_once() {
        let paths = scratch_paths("ownerless-race");
        write_file(&paths, "tap_enabled = 0\n");
        let (mut alices, _) = touchpad(&[(K::TapEnabled, 1)]);
        let (mut bobs, bob_state) = touchpad(&[(K::TapEnabled, 7)]);
        let mut alice = Originals::load_as(&paths, sid(ALICE));
        let mut bob = Originals::load_as(&paths, sid(BOB));
        alice.restore(&mut alices).unwrap();
        assert!(bob.restore(&mut bobs).is_err());
        assert_eq!(value(&bob_state, K::TapEnabled), Some(7));
    }

    /// Someone deletes the file while the agent runs. It is back before the next change of a key it
    /// already recorded, and when it cannot be written nothing changes.
    #[test]
    fn a_deleted_file_is_written_again_before_the_next_change() {
        let paths = scratch_paths("deleted");
        let file = paths.windows_originals();
        let (inner, state) = touchpad(&[(K::TapEnabled, 0)]);
        let mut mock = CheckingTouchpad {
            inner,
            file: file.clone(),
            on_disk_before_write: Vec::new(),
        };
        let mut originals = Originals::load_as(&paths, sid(ALICE));
        let to = |v| plan(&[(K::TapEnabled, v)]);
        originals.apply_plan(&mut mock, &to(1), true).unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();

        std::fs::remove_file(&file).unwrap();
        originals.apply_plan(&mut mock, &to(2), true).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
        let expected = Journal::from([(K::TapEnabled, Original::Registry(0))]);
        assert_eq!(mock.on_disk_before_write.last(), Some(&Some(expected)));

        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap(); // It can be neither read nor written.
        assert!(originals.apply_plan(&mut mock, &to(3), true).is_err());
        assert_eq!(value(&state, K::TapEnabled), Some(2));

        std::fs::remove_dir(&file).unwrap();
        originals.restore(&mut mock).unwrap();
        assert_eq!(value(&state, K::TapEnabled), Some(0));
        assert!(!file.exists());
    }

    /// Someone deletes the file, then Windows refuses the restore (quit, or MacPadify turned off).
    /// The file is back, so the next start can finish the job.
    #[test]
    fn a_deleted_file_is_written_again_before_a_restore_that_fails() {
        type Restore = fn(&mut Originals, &mut dyn SystemTouchpad) -> mp_platform::Result<()>;
        let restore: Restore = |o, t| o.restore(t);
        let turn_off: Restore = |o, t| o.apply_plan(t, &SystemPlan::default(), true);
        for (name, put_back) in [("quit", restore), ("off", turn_off)] {
            for failed_read in [false, true] {
                let paths = scratch_paths(&format!("deleted-{name}-{failed_read}"));
                let file = paths.windows_originals();
                let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
                let mut originals = Originals::load_as(&paths, sid(ALICE));
                let on = plan(&[(K::TapEnabled, 1)]);
                originals.apply_plan(&mut mock, &on, true).unwrap();
                if failed_read {
                    // An original of unknown origin is read before it is put back.
                    let unknown = Original::Unknown(0);
                    originals.originals.insert(K::TapEnabled, unknown);
                    state.lock().unwrap().fail_reads = 1;
                } else {
                    state.lock().unwrap().fail_applies = 1;
                }

                std::fs::remove_file(&file).unwrap();
                assert!(put_back(&mut originals, &mut mock).is_err());
                assert_eq!(value(&state, K::TapEnabled), Some(1));
                assert!(originals.restore_retry_hint().is_some());

                let mut next_start = Originals::load_as(&paths, sid(ALICE));
                next_start.restore(&mut mock).unwrap();
                assert_eq!(value(&state, K::TapEnabled), Some(0));
                assert!(!file.exists());
            }
        }
    }

    /// The deleted file cannot be written again. The values in memory are still put back.
    #[test]
    fn a_restore_goes_ahead_when_the_deleted_file_cannot_be_written() {
        let paths = scratch_paths("deleted-unwritable");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
        let mut originals = Originals::load_as(&paths, sid(ALICE));
        let on = plan(&[(K::TapEnabled, 1)]);
        originals.apply_plan(&mut mock, &on, true).unwrap();
        std::fs::remove_file(paths.windows_originals()).unwrap();
        // The longest file name there is, so the longer one of its temporary file is refused.
        originals.path = paths.root.join("x".repeat(255));
        assert!(atomic_write(&originals.path, b"").is_err());

        state.lock().unwrap().fail_applies = 1;
        assert!(originals.restore(&mut mock).is_err());
        assert_eq!(originals.restore_retry_hint(), None);
        originals.restore(&mut mock).unwrap();
        assert_eq!(value(&state, K::TapEnabled), Some(0));
    }

    /// Another process moved the damaged file aside after this one had started.
    #[test]
    fn a_quarantine_that_appears_later_stops_every_change() {
        let paths = scratch_paths("late-quarantine");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
        let mut originals = Originals::load_as(&paths, sid(ALICE));
        let on = plan(&[(K::TapEnabled, 1)]);
        originals.apply_plan(&mut mock, &on, true).unwrap();
        let moved = paths.root.join(QUARANTINE_FILE);
        std::fs::rename(paths.windows_originals(), &moved).unwrap();

        let off = plan(&[(K::TapEnabled, 2)]);
        assert!(originals.apply_plan(&mut mock, &off, true).is_err());
        assert!(originals.blocked().unwrap().contains(QUARANTINE_FILE));
        assert_eq!(value(&state, K::TapEnabled), Some(1));
        assert!(!paths.windows_originals().exists());
        assert!(moved.exists());
    }

    /// A process that is changing the file is waited for, and only for a while. That is a failure to
    /// try again, not a block.
    #[test]
    fn a_held_lock_fails_the_change_and_a_later_one_works() {
        let paths = scratch_paths("lock");
        std::fs::create_dir_all(&paths.root).unwrap();
        let other = File::create(paths.root.join(LOCK_FILE)).unwrap();
        other.lock().unwrap();
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
        let mut originals = Originals::load(&paths);
        let on = plan(&[(K::TapEnabled, 1)]);
        assert!(originals.apply_plan(&mut mock, &on, true).is_err());
        assert!(originals.blocked().is_none());
        assert_eq!(value(&state, K::TapEnabled), Some(0));
        drop(other);
        originals.apply_plan(&mut mock, &on, true).unwrap();
        assert_eq!(value(&state, K::TapEnabled), Some(1));
    }

    /// Older files name no account, and a damaged one cannot be asked.
    #[test]
    fn a_shared_file_without_an_owner_needs_the_user_at_the_desktop() {
        let mut paths = scratch_paths("no-owner");
        let me = sid(ALICE);
        let v3 = "version = 3\nabsent = []\n[registry]\ntap_enabled = 1\n[live]\n[unknown]\n";
        for text in [v3, "tap_enabled = 1\n", "= damaged"] {
            write_file(&paths, text);
            for (portable, at_desktop, allowed) in [
                (true, true, true),
                (true, false, false),
                (false, false, true),
            ] {
                paths.portable = portable;
                let got = check_owner(&paths, me.as_ref(), at_desktop);
                assert_eq!(
                    got == Access::Allowed,
                    allowed,
                    "{text:?} {portable} {at_desktop}"
                );
            }
            assert_eq!(
                std::fs::read_to_string(paths.windows_originals()).unwrap(),
                text
            );
        }

        // Rewriting it does not make it Alice's; the file after it is.
        write_file(&paths, v3);
        let (mut mock, _) = touchpad(&[(K::TapEnabled, 0), (K::PanEnabled, 1)]);
        let mut originals = Originals::load_as(&paths, me);
        let wanted = plan(&[(K::TapEnabled, 0), (K::PanEnabled, 0)]);
        let text = || std::fs::read_to_string(paths.windows_originals()).unwrap();
        originals.apply_plan(&mut mock, &wanted, true).unwrap();
        assert!(!text().contains("owner"));
        originals.restore(&mut mock).unwrap();
        originals.apply_plan(&mut mock, &wanted, true).unwrap();
        assert!(text().contains(ALICE));
    }

    #[test]
    fn absent_key_is_removed_on_restore() {
        let paths = scratch_paths("absent");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
        let mut originals = Originals::load(&paths);
        originals
            .apply_plan(
                &mut mock,
                &plan(&[(K::TapEnabled, 1), (K::ThreeFingerSlideEnabled, 0)]),
                true,
            )
            .unwrap();
        assert_eq!(value(&state, K::ThreeFingerSlideEnabled), Some(0));

        originals.restore(&mut mock).unwrap();

        assert_eq!(value(&state, K::TapEnabled), Some(0));
        assert_eq!(
            value(&state, K::ThreeFingerSlideEnabled),
            None,
            "absent before, absent after"
        );
        assert!(!paths.windows_originals().exists());
    }

    /// MP-02: a file that is present but holds nothing to restore is damaged, not finished.
    #[test]
    fn a_file_without_entries_or_with_an_unknown_shape_fails_closed() {
        for (i, text) in [
            "",
            "# nothing here\n",
            "version = 2\n",
            "version = 3\n",
            "version = 3\nowner = \"S-1-5-21-1\"\nabsent = []\n[registry]\ntap_enabled = 1\n[live]\n[unknown]\n",
            "version = 4\nowner = \"me\"\nabsent = []\n[registry]\ntap_enabled = 1\n[live]\n[unknown]\n",
            "version = 2\nabsent = []\n[values]\n",
            "version = 2\nabsent = []\n[valuse]\ntap_enabled = 1\n",
            "version = 2\nabsent = [\"tap_enabled\"]\n[values]\ntap_enabled = 1\n",
            "version = 3\nabsent = []\n[registry]\ntap_enabled = 1\n[live]\ntap_enabled = 1\n[unknown]\n",
            "version = \"2\"\n",
        ]
        .into_iter()
        .enumerate()
        {
            let paths = scratch_paths(&format!("shape-{i}"));
            write_file(&paths, text);
            let (mut mock, state) = touchpad(&[(K::TapEnabled, 1)]);
            let mut originals = Originals::load(&paths);
            assert!(originals.blocked().is_some(), "{text:?}");
            assert!(originals.restore(&mut mock).is_err(), "{text:?}");
            let wanted = plan(&[(K::TapEnabled, 0)]);
            assert!(originals.apply_plan(&mut mock, &wanted, true).is_err());
            assert!(state.lock().unwrap().calls.is_empty(), "{text:?}");
            let kept = std::fs::read_to_string(paths.root.join(QUARANTINE_FILE)).unwrap();
            assert_eq!(kept, text, "the damaged file is preserved");
        }
    }

    #[test]
    fn older_files_and_absent_only_files_round_trip() {
        let journal = |text: &str| parse(text).unwrap().originals;
        let v2 = journal("version = 2\nabsent = [\"tap_enabled\"]\n[values]\n");
        assert_eq!(v2, Journal::from([(K::TapEnabled, Original::Absent)]));
        assert_eq!(journal(&serialize(&v2, None).unwrap()), v2);
        let v1 = journal("cursor_speed = 0\n");
        assert_eq!(v1, Journal::from([(K::CursorSpeed, Original::Unknown(0))]));
        let mixed = Journal::from([
            (K::TapEnabled, Original::Live(1)),
            (K::PanEnabled, Original::Registry(0)),
            (K::ZoomEnabled, Original::Unknown(1)),
            (K::FeedbackEnabled, Original::Absent),
        ]);
        assert_eq!(journal(&serialize(&mixed, None).unwrap()), mixed);
    }

    /// MP-03: a registry value MacPadify created is deleted from the registry, although the
    /// live settings became available in between.
    #[test]
    fn a_created_registry_value_is_deleted_after_the_live_settings_return() {
        let paths = scratch_paths("spi-returns");
        let (mut mock, state) = touchpad(&[(K::PanEnabled, 1)]);
        let wanted = plan(&[(K::TapEnabled, 1), (K::PanEnabled, 0)]);
        let mut originals = Originals::load(&paths);
        originals.apply_plan(&mut mock, &wanted, true).unwrap();
        let live = BTreeMap::from([(K::TapEnabled, 1), (K::PanEnabled, 0)]);
        state.lock().unwrap().live = Some(live.clone());

        // A restart in between must not change the outcome.
        let mut originals = Originals::load(&paths);
        originals.apply_plan(&mut mock, &wanted, true).unwrap();
        originals.restore(&mut mock).unwrap();

        assert_eq!(value(&state, K::TapEnabled), None, "deleted");
        assert_eq!(value(&state, K::PanEnabled), Some(1));
        assert_eq!(state.lock().unwrap().live, Some(live), "never written");
        assert!(!paths.windows_originals().exists());
        let calls = state.lock().unwrap().calls.len();
        originals.restore(&mut mock).unwrap();
        assert_eq!(state.lock().unwrap().calls.len(), calls, "nothing twice");
    }

    /// The reverse: a live original waits for the live settings instead of going elsewhere,
    /// while the rest is restored.
    #[test]
    fn a_live_original_is_kept_while_the_live_settings_are_unavailable() {
        let paths = scratch_paths("spi-leaves");
        let (mut mock, state) = touchpad(&[]);
        state.lock().unwrap().live = Some(BTreeMap::from([(K::TapEnabled, 0)]));
        let mut originals = Originals::load(&paths);
        originals
            .apply_plan(
                &mut mock,
                &plan(&[(K::TapEnabled, 1), (K::ThreeFingerSlideEnabled, 0)]),
                true,
            )
            .unwrap();
        let live = state.lock().unwrap().live.take();
        assert_eq!(live, Some(BTreeMap::from([(K::TapEnabled, 1)])));

        assert!(originals.restore(&mut mock).is_err());
        assert_eq!(value(&state, K::TapEnabled), None, "not written elsewhere");
        assert_eq!(value(&state, K::ThreeFingerSlideEnabled), None, "restored");

        state.lock().unwrap().live = live;
        let mut later = Originals::load(&paths);
        later.restore(&mut mock).unwrap();
        let live = state.lock().unwrap().live.clone();
        assert_eq!(live, Some(BTreeMap::from([(K::TapEnabled, 0)])));
        assert!(!paths.windows_originals().exists());
    }

    #[test]
    fn corrupt_originals_fail_closed() {
        let paths = scratch_paths("corrupt");
        // MacPadify's own leftover value must never be recorded as an original.
        write_file(&paths, "TapEnabled = [ broken");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 1)]);
        let wanted = plan(&[(K::TapEnabled, 0)]);

        let mut originals = Originals::load(&paths);
        assert!(originals.blocked().is_some());
        assert!(originals.apply_plan(&mut mock, &wanted, true).is_err());
        assert_eq!(value(&state, K::TapEnabled), Some(1));
        assert!(!paths.windows_originals().exists());
        assert!(paths.root.join("windows-originals.corrupt.toml").exists());

        // Still closed on the next start, when the damaged file is no longer in place.
        let mut again = Originals::load(&paths);
        assert!(again.blocked().is_some());
        assert!(again.apply_plan(&mut mock, &wanted, true).is_err());
        assert!(
            again.restore(&mut mock).is_err(),
            "restore cannot know the originals"
        );
        assert_eq!(value(&state, K::TapEnabled), Some(1));
    }

    #[test]
    fn damaged_file_error_names_the_quarantine_file() {
        let paths = scratch_paths("damaged-message");
        write_file(&paths, "TapEnabled = [ broken");
        let (mut mock, _state) = touchpad(&[(K::TapEnabled, 1)]);
        let mut originals = Originals::load(&paths);
        let quarantine = paths.root.join("windows-originals.corrupt.toml");

        let err = originals.restore(&mut mock).unwrap_err().to_string();

        assert!(err.contains(&quarantine.display().to_string()), "{err}");
        assert_eq!(
            originals.restore_retry_hint(),
            None,
            "moved aside, not kept"
        );
    }

    #[test]
    fn original_is_on_disk_before_the_first_write() {
        let paths = scratch_paths("durable-first");
        let (mock, state) = touchpad(&[(K::TapEnabled, 1)]);
        let mut probe = CheckingTouchpad {
            inner: mock,
            file: paths.windows_originals(),
            on_disk_before_write: Vec::new(),
        };
        let mut originals = Originals::load(&paths);

        originals
            .apply_plan(&mut probe, &plan(&[(K::TapEnabled, 0)]), true)
            .unwrap();

        let first = probe
            .on_disk_before_write
            .first()
            .cloned()
            .flatten()
            .expect("the original is on disk before the first write");
        assert_eq!(first.get(&K::TapEnabled), Some(&Original::Registry(1)));
        assert_eq!(value(&state, K::TapEnabled), Some(0));
        assert_eq!(
            state.lock().unwrap().calls,
            vec![
                TouchpadCall::Read(vec![K::TapEnabled]),
                TouchpadCall::Apply(vec![K::TapEnabled]),
            ],
            "the original is read before the write it guards"
        );
    }

    #[test]
    fn unknown_format_version_fails_closed() {
        let paths = scratch_paths("version");
        write_file(&paths, "version = 9\n");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 1)]);
        let mut originals = Originals::load(&paths);
        assert!(originals
            .apply_plan(&mut mock, &plan(&[(K::TapEnabled, 0)]), true)
            .is_err());
        assert_eq!(value(&state, K::TapEnabled), Some(1));
    }

    #[test]
    fn version_one_file_loads_and_is_rewritten_in_the_current_format() {
        let paths = scratch_paths("legacy");
        write_file(&paths, "tap_enabled = 0\n");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 1), (K::ThreeFingerSlideEnabled, 1)]);
        let mut originals = Originals::load(&paths);
        assert!(originals.blocked().is_none());

        originals
            .apply_plan(
                &mut mock,
                &plan(&[(K::TapEnabled, 1), (K::ThreeFingerSlideEnabled, 0)]),
                true,
            )
            .unwrap();
        let text = std::fs::read_to_string(paths.windows_originals()).unwrap();
        assert!(text.contains("version = 4"), "{text}");

        originals.restore(&mut mock).unwrap();
        assert_eq!(
            value(&state, K::TapEnabled),
            Some(0),
            "the version 1 original"
        );
        assert_eq!(value(&state, K::ThreeFingerSlideEnabled), Some(1));
    }

    #[test]
    fn keys_leaving_the_plan_are_restored_only_when_asked() {
        let paths = scratch_paths("leaving");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0), (K::PanEnabled, 1)]);
        let mut originals = Originals::load(&paths);
        originals
            .apply_plan(
                &mut mock,
                &plan(&[(K::TapEnabled, 1), (K::PanEnabled, 0)]),
                true,
            )
            .unwrap();

        originals
            .apply_plan(&mut mock, &plan(&[(K::TapEnabled, 1)]), true)
            .unwrap();
        assert_eq!(
            value(&state, K::PanEnabled),
            Some(1),
            "left the plan: restored"
        );
        assert_eq!(value(&state, K::TapEnabled), Some(1), "still managed");

        let mut kept = Originals::load(&paths);
        kept.apply_plan(&mut mock, &plan(&[]), false).unwrap();
        assert_eq!(
            value(&state, K::TapEnabled),
            Some(1),
            "not restored when not asked"
        );
        kept.restore(&mut mock).unwrap();
        assert_eq!(value(&state, K::TapEnabled), Some(0));
    }

    #[test]
    fn failed_restore_keeps_the_file_for_the_next_attempt() {
        let paths = scratch_paths("restore-fails");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
        let mut originals = Originals::load(&paths);
        originals
            .apply_plan(&mut mock, &plan(&[(K::TapEnabled, 1)]), true)
            .unwrap();
        state.lock().unwrap().fail_applies = 1;

        assert!(originals.restore(&mut mock).is_err());
        assert_eq!(value(&state, K::TapEnabled), Some(1));
        assert!(paths.windows_originals().exists());

        originals.restore(&mut mock).unwrap();
        assert_eq!(value(&state, K::TapEnabled), Some(0));
        assert!(!paths.windows_originals().exists());
    }

    /// What was written before an error waits for the sign-out as well, though the retry finds it
    /// in place and changes only the rest. Going back to the old values ends the wait.
    #[test]
    fn values_written_before_an_error_still_wait_for_the_signout() {
        let paths = scratch_paths("partial-signout");
        let (mut mock, state) = touchpad(&[(K::PanEnabled, 1), (K::ZoomEnabled, 1)]);
        let mut originals = Originals::load(&paths);
        let wanted = plan(&[(K::PanEnabled, 0), (K::ZoomEnabled, 1)]);
        {
            let mut s = state.lock().unwrap();
            s.registry_needs_signout = true;
            s.fail_after_keys = Some(1);
        }
        assert!(originals.apply_plan(&mut mock, &wanted, true).is_err());
        assert!(originals.needs_signout());
        originals.apply_plan(&mut mock, &wanted, true).unwrap();
        assert!(originals.needs_signout(), "the retry changed nothing");
        originals.restore(&mut mock).unwrap();
        assert!(!originals.needs_signout());
    }

    /// A new process knows what waits for the sign-out; after it, nothing does.
    #[test]
    fn what_waits_for_the_signout_survives_a_restart() {
        let paths = scratch_paths("signout-restart");
        let (mut mock, state) = touchpad(&[(K::PanEnabled, 1), (K::ZoomEnabled, 1)]);
        state.lock().unwrap().registry_needs_signout = true;
        let keys = [K::PanEnabled, K::ZoomEnabled];
        let wanted = plan(&[(K::PanEnabled, 0), (K::ZoomEnabled, 0)]);
        let mut first = Originals::load(&paths);
        first.apply_plan(&mut mock, &wanted, true).unwrap();
        // The user undoes one in Windows' own settings.
        state.lock().unwrap().values.insert(K::ZoomEnabled, 1);
        let mut second = Originals::load(&paths);
        second.recall(&mock).unwrap();
        assert!(second.needs_signout());
        let does = second.does_windows(&mock, &keys);
        let waiting = Does::Unsettled {
            set: false,
            before: Some(true),
        };
        assert_eq!(does[&K::PanEnabled], waiting);
        assert_eq!(does[&K::ZoomEnabled], Does::Known(true));

        state.lock().unwrap().at_sign_in.clear();
        let mut third = Originals::load(&paths);
        third.recall(&mock).unwrap();
        assert!(!third.needs_signout());
        assert_eq!(
            third.does_windows(&mock, &keys)[&K::PanEnabled],
            Does::Known(false)
        );
    }

    /// While the record cannot be read, a registry value may wait for the sign-out, whatever it is. A
    /// live setting never does.
    #[test]
    fn an_unreadable_record_makes_only_registry_values_uncertain() {
        let (mock, state) = touchpad(&[(K::ThreeFingerSlideEnabled, 1)]);
        {
            let mut s = state.lock().unwrap();
            s.live = Some([(K::PanEnabled, 0)].into());
            s.no_records = true;
        }
        let mut originals = Originals::load(&scratch_paths("unreadable-record"));
        assert!(originals.recall(&mock).is_err());
        let does = originals.does_windows(&mock, &[K::PanEnabled, K::ThreeFingerSlideEnabled]);
        assert_eq!(does[&K::PanEnabled], Does::Known(false));
        let unknown = Does::Unsettled {
            set: true,
            before: None,
        };
        assert_eq!(does[&K::ThreeFingerSlideEnabled], unknown);
    }

    /// What Windows does is read where the key belongs; elsewhere, or when nothing can be read, the
    /// last thing known holds.
    #[test]
    fn what_windows_does_is_not_guessed_from_another_place() {
        let paths = scratch_paths("windows-does");
        let (mut mock, state) = touchpad(&[]);
        let pan = |on| Some([(K::PanEnabled, on)].into_iter().collect());
        state.lock().unwrap().live = pan(1);
        let mut originals = Originals::load(&paths);
        let keys = [K::PanEnabled, K::ThreeFingerSlideEnabled];
        let does = |o: &mut Originals, mock: &MemorySystemTouchpad| {
            let does = o.does_windows(mock, &keys);
            keys.map(|k| match does[&k] {
                Does::Known(does) => does,
                other => panic!("{other:?}"),
            })
        };
        assert_eq!(does(&mut originals, &mock), [true, true]);
        let wanted = plan(&[(K::PanEnabled, 0), (K::ThreeFingerSlideEnabled, 0)]);
        originals.apply_plan(&mut mock, &wanted, true).unwrap();
        assert!(keys.iter().all(|k| originals.returns(*k, true)));
        assert!(!originals.returns(K::PanEnabled, false));
        state.lock().unwrap().live = None;
        assert_eq!(does(&mut originals, &mock), [false, false], "SPI is away");
        state.lock().unwrap().live = pan(1);
        assert_eq!(
            does(&mut originals, &mock),
            [true, false],
            "changed outside"
        );
        state.lock().unwrap().fail_reads = 1;
        assert_eq!(does(&mut originals, &mock), [true, false]);
    }

    /// One key that cannot be read is left alone, unrecorded. The others are still changed, and what
    /// Windows does is still known of them.
    #[test]
    fn an_unreadable_key_does_not_hide_the_others() {
        let paths = scratch_paths("unreadable");
        let (mut mock, state) = touchpad(&[(K::PanEnabled, 1), (K::ZoomEnabled, 1)]);
        state.lock().unwrap().unreadable.insert(K::ZoomEnabled);
        let mut originals = Originals::load(&paths);
        let keys = [K::PanEnabled, K::ZoomEnabled];
        let wanted = plan(&[(K::PanEnabled, 0), (K::ZoomEnabled, 0)]);
        assert!(originals.apply_plan(&mut mock, &wanted, true).is_err());
        assert_eq!(keys.map(|k| value(&state, k)), [Some(0), Some(1)]);
        let does = originals.does_windows(&mock, &keys);
        assert_eq!(does[&K::PanEnabled], Does::Known(false));
        assert_eq!(does[&K::ZoomEnabled], Does::Unknown { recorded: false });

        state.lock().unwrap().unreadable.clear();
        originals.apply_plan(&mut mock, &wanted, true).unwrap();
        originals.restore(&mut mock).unwrap();
        assert_eq!(keys.map(|k| value(&state, k)), [Some(1), Some(1)]);
    }

    /// A read that fails once, and then works, must not let a key be written without its original.
    #[test]
    fn nothing_is_written_without_its_original() {
        let paths = scratch_paths("late-read");
        let (mut mock, state) = touchpad(&[(K::PanEnabled, 1)]);
        let mut originals = Originals::load(&paths);
        state.lock().unwrap().fail_reads = 1;
        let wanted = plan(&[(K::PanEnabled, 0), (K::ZoomEnabled, 0)]);
        assert!(originals.apply_plan(&mut mock, &wanted, true).is_err());
        assert_eq!(value(&state, K::PanEnabled), Some(1));
        assert_eq!(value(&state, K::ZoomEnabled), None);
    }

    #[test]
    fn failed_read_changes_nothing() {
        let paths = scratch_paths("read-fails");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
        state.lock().unwrap().fail_reads = 1;
        let mut originals = Originals::load(&paths);

        assert!(originals
            .apply_plan(&mut mock, &plan(&[(K::TapEnabled, 1)]), true)
            .is_err());
        assert_eq!(value(&state, K::TapEnabled), Some(0));
        assert!(!paths.windows_originals().exists());
    }

    #[test]
    fn failed_write_keeps_the_original_for_the_retry() {
        let paths = scratch_paths("write-fails");
        let (mut mock, state) = touchpad(&[(K::TapEnabled, 0)]);
        let mut originals = Originals::load(&paths);
        state.lock().unwrap().fail_applies = 1;
        let wanted = plan(&[(K::TapEnabled, 1)]);

        assert!(originals.apply_plan(&mut mock, &wanted, true).is_err());
        assert_eq!(value(&state, K::TapEnabled), Some(0));
        originals.apply_plan(&mut mock, &wanted, true).unwrap();
        assert_eq!(value(&state, K::TapEnabled), Some(1));

        originals.restore(&mut mock).unwrap();
        assert_eq!(value(&state, K::TapEnabled), Some(0));
    }
}

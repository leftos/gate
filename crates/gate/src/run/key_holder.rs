//! Who holds a work folder's key, as the warm-up lock and record and the live claims say, and how the lines of a routed
//! run's wait for the folder name the holder.

use std::cell::Cell;
use std::path::Path;

use gate_router::warm::{RecordRead, RecordState, record_problem_text, shown_value};
use gate_state::v1;
use jiff::Timestamp;

use crate::console::Console;
use crate::durations::span_text;
use crate::slots::Survey;
use crate::wait;
use crate::warm;

/// What holds a work folder, as far as the warm-up lock and record and the live claims tell.
#[derive(Debug, PartialEq)]
pub(super) enum Holder {
    /// A warm-up runs in the folder on the builder `host`, escaped as a line shows it.
    WarmUp { host: String },
    /// No live claim names the folder's key: a run writes its claim when it takes its builder slot, so a holder still
    /// queued for one has none.
    Unclaimed,
    /// The holder's claim: the builder it names, and what the holder has left of its usual run time, in seconds, below
    /// zero once past it; `None` for a claim that carries no usual. `left_said` is that time as the first line says it
    /// ([`key_wait_left`]).
    Claimed {
        host: Option<String>,
        left: Option<f64>,
        left_said: Option<String>,
    },
    /// No readable live claim names the folder's key, and the claims, or one of them, could not be read, so the holder may
    /// have a claim all the same.
    Unread,
}

impl Holder {
    /// The builder the holder is on: a warm-up's, or the one the holder's claim names; `None` when neither names one.
    pub(super) fn host(&self) -> Option<&str> {
        match self {
            Holder::WarmUp { host } => Some(host),
            Holder::Claimed { host, .. } => host.as_deref(),
            Holder::Unclaimed | Holder::Unread => None,
        }
    }

    /// The first line of a wait for the folder.
    fn waiting_line(self) -> String {
        match self {
            Holder::WarmUp { .. } => format!("gate: waiting for this worktree's work folder{}", self.named()),
            Holder::Claimed { host, left_said, .. } => key_wait_line(host.as_deref(), left_said),
            Holder::Unclaimed | Holder::Unread => key_wait_line(None, None),
        }
    }

    /// The still-waiting line of a wait for the folder, `seconds` into it.
    pub(super) fn still_waiting_line(&self, seconds: u64) -> String {
        format!("gate: still waiting for this worktree's work folder{} ({seconds} s)", self.named())
    }

    /// How a line that says no more of the holder names it after the work folder: its builder ([`on_holder`]), and that a
    /// warm-up holds the folder when one does.
    fn named(&self) -> String {
        let on = on_holder(self.host());
        match self {
            Holder::WarmUp { .. } => format!("{on}, which a warm-up holds"),
            _ => on,
        }
    }
}

/// Which problems in reading a warm-up's lock and record a routed run has said, each said once a wait.
#[derive(Default)]
pub(super) struct WarmSaid {
    lock: Cell<bool>,
    record: Cell<bool>,
}

/// How a line about a work folder names the builder its holder runs on, by the holder's `host`: nothing when none is
/// known.
pub(super) fn on_holder(host: Option<&str>) -> String {
    host.map_or_else(String::new, |host| format!(" on {host}"))
}

/// The line a wait for the work folder says once it goes past its bound for a holder on the builder `host` with `left`
/// of its usual run time: what is left, by the gate's figure rule ([`span_text`]), while some is.
pub(super) fn past_bound_line(host: Option<&str>, left: Option<f64>) -> String {
    let head = format!("gate: waiting past the work folder wait{}", on_holder(host));
    match left.filter(|left| *left > 0.0) {
        Some(left) => format!("{head}: the run holding it usually ends in about {}", span_text(left)),
        None => format!("{head}: the run holding it is past its usual time"),
    }
}

/// The line a routed run says as it starts waiting for its worktree's work folder, which another of its runs holds on
/// the builder `host`, when its remote claim names it, with `left`, the holder's time left by that claim, when it carries
/// a usual run time.
pub(super) fn key_wait_line(host: Option<&str>, left: Option<String>) -> String {
    let line = format!(
        "gate: waiting for this worktree's work folder{}, which another of its runs holds",
        on_holder(host)
    );
    match left {
        Some(left) => format!("{line} (about {left} left)"),
        None => line,
    }
}

/// The key wait's first line for the holder of the work folder of `key` as `state` has it ([`holder_now`]): one naming no
/// builder and no time left when nothing tells of the holder.
pub(super) fn key_waiting(survey: &mut Survey, state: &Path, key: &str, said: &WarmSaid, console: &mut Console) -> String {
    holder_now(survey, state, key, said, console).waiting_line()
}

/// The live claim of the work folder of `key` among `claims` with the latest `started`, when one names it: a holder
/// that let the key go keeps its claim until its run ends, so the latest one is the run that holds it now.
pub(super) fn holder_claim<'c>(claims: &'c [v1::Claim], key: &str) -> Option<&'c v1::Claim> {
    claims
        .iter()
        .filter(|claim| claim.key.as_deref() == Some(key))
        .max_by_key(|claim| claim.started)
}

/// What the key wait's first line says of `claim` at `now`: the holder's time left by its usual run time, by the gate's
/// figure rule ([`span_text`]), or `None` when the claim carries no usual run time or that time is at or past.
pub(super) fn key_wait_left(claim: &v1::Claim, now: Timestamp) -> Option<String> {
    let left = wait::usual(claim, now)?.left;
    (left > 0.0).then(|| span_text(left))
}

/// The holder of the work folder of `key` as `state` has it now: a warm-up that runs in it ([`warm_up_on`]), looked for
/// first, since a run that let the key go keeps its claim until it ends; else the holder's claim when a readable one names
/// `key`, whatever else could not be read.
pub(super) fn holder_now(survey: &mut Survey, state: &Path, key: &str, said: &WarmSaid, console: &mut Console) -> Holder {
    if let Some(host) = warm_up_on(state, key, said, console) {
        return Holder::WarmUp { host };
    }
    let Ok(folder) = survey.said_claims_folder(state, console) else {
        return Holder::Unread;
    };
    let unread = folder.claim_unread || folder.entry_failed;
    let claims: Vec<v1::Claim> = folder.claims.into_iter().map(|(_, claim)| claim).collect();
    let now = Timestamp::now();
    match holder_claim(&claims, key) {
        Some(claim) => Holder::Claimed {
            host: claim.host.clone(),
            left: wait::usual(claim, now).map(|usual| usual.left),
            left_said: key_wait_left(claim, now),
        },
        None if unread => Holder::Unread,
        None => Holder::Unclaimed,
    }
}

/// Whether a warm-up holds the work folder of `key` under `state` ([`warm_up_on`]): a run whose holder is a warm-up
/// falls back at once rather than wait for a warm-up to end.
pub(super) fn warm_up_holds(state: &Path, key: &str, said: &WarmSaid, console: &mut Console) -> bool {
    warm_up_on(state, key, said, console).is_some()
}

/// The builder, escaped, a warm-up runs on in the work folder of `key` under `state`: its warm-up lock is held, and then
/// its record says `warming`, which a warm-up writes only once it holds the key. A held lock alone is a warm-up that waits
/// for its turn; a record alone was left by one that died. A lock that cannot be probed or a record that cannot be read
/// is no warm-up, each said once through `said`, and the wait goes on.
fn warm_up_on(state: &Path, key: &str, said: &WarmSaid, console: &mut Console) -> Option<String> {
    let path = v1::warm_lock_path(state, key);
    match warm::lock_held(&path) {
        Ok(false) => return None,
        Ok(true) => {}
        Err(error) => {
            if !said.lock.replace(true) {
                console.err(&format!(
                    "gate: cannot probe the warm-up lock {}: {}",
                    gate_router::escaped(&path.to_string_lossy()),
                    gate_router::escaped(&error.to_string())
                ));
            }
            return None;
        }
    }
    match warm::read_warm_record(&v1::warm_record_path(state, key)) {
        RecordRead::Parsed(record) if record.state == RecordState::Warming => Some(shown_value(&record.host)),
        RecordRead::Unreadable { path, error } => {
            if !said.record.replace(true) {
                console.err(&format!("gate: {}", record_problem_text(&path, &error)));
            }
            None
        }
        RecordRead::Parsed(_) | RecordRead::Absent => None,
    }
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot make its files must fail loudly")]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::PathBuf;

    use gate_args::Slot;
    use gate_state::v1::{self, WarmRecord, WarmState};
    use jiff::Timestamp;

    use super::{Holder, WarmSaid, holder_now, warm_up_holds};
    use crate::console::Console;
    use crate::slots::{Survey, ThisGate};
    use crate::wait::scratch::request;

    const KEY: &str = "app-1a2b3c4d";

    /// A state root of this test's own named `name`, its warm-up folder made.
    fn state(name: &str) -> PathBuf {
        let folder = crate::test_support::temp_dir().join(format!("gate-key-holder-{name}-{}", std::process::id()));
        if folder.exists() {
            fs::remove_dir_all(&folder).expect("a folder left by an earlier run can be removed");
        }
        fs::create_dir_all(v1::warm_dir(&folder)).expect("the warm-up folder can be made");
        folder
    }

    /// The warm-up lock of [`KEY`], held as a warm-up holds it.
    fn held_lock(state: &std::path::Path) -> fs::File {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(v1::warm_lock_path(state, KEY))
            .expect("the lock can be held")
    }

    fn write_record(root: &std::path::Path, state: WarmState, host: &str) {
        let now = Timestamp::now();
        let record = WarmRecord {
            host: host.to_owned(),
            state,
            at: now,
            hash: "0123456789abcdef".repeat(4),
            gate: "1.0.0".to_owned(),
            pid: 1,
            started: now,
            failure: None,
            reason: None,
        };
        v1::write_warm_record(&v1::warm_record_path(root, KEY), &record).expect("the record can be written");
    }

    #[test]
    fn a_warm_up_holds_the_folder_only_with_its_lock_held_and_its_record_warming() {
        let root = state("believed");
        let (said, mut console) = (WarmSaid::default(), Console::new());
        write_record(&root, WarmState::Warming, "builder");
        assert!(
            !warm_up_holds(&root, KEY, &said, &mut console),
            "a free lock: the record's writer is dead"
        );

        let lock = held_lock(&root);
        assert!(warm_up_holds(&root, KEY, &said, &mut console), "both");
        write_record(&root, WarmState::Warm, "builder");
        assert!(!warm_up_holds(&root, KEY, &said, &mut console), "queued beside an earlier record");
        fs::remove_file(v1::warm_record_path(&root, KEY)).expect("the record can be removed");
        assert!(!warm_up_holds(&root, KEY, &said, &mut console), "queued with no record");

        drop(lock);
        fs::remove_dir_all(&root).expect("the folder can be removed");
    }

    #[test]
    fn a_warm_up_s_record_that_cannot_be_read_is_no_warm_up_and_is_said_once() {
        let root = state("unread");
        let lock = held_lock(&root);
        fs::write(v1::warm_record_path(&root, KEY), "no record").expect("the record can be written");
        let (said, mut console) = (WarmSaid::default(), Console::new());

        for _ in 0..2 {
            assert!(!warm_up_holds(&root, KEY, &said, &mut console), "it counts as no warm-up");
        }

        let notes = console.take_notes();
        assert_eq!(notes.len(), 1, "said once: {notes:?}");
        assert!(notes[0].starts_with("gate: the warm-up record "), "{notes:?}");
        drop(lock);
        fs::remove_dir_all(&root).expect("the folder can be removed");
    }

    #[test]
    fn a_warm_up_s_lines_name_its_builder_escaped() {
        let root = state("lines");
        let lock = held_lock(&root);
        write_record(&root, WarmState::Warming, "build\ner");
        let mut survey = Survey::new(&ThisGate::read(&request(Slot::Heavy)).expect("this process's start can be read"));

        let holder = holder_now(&mut survey, &root, KEY, &WarmSaid::default(), &mut Console::new());

        assert_eq!(holder.host(), Some(r"build\ner"));
        assert_eq!(
            holder.still_waiting_line(30),
            r"gate: still waiting for this worktree's work folder on build\ner, which a warm-up holds (30 s)"
        );
        assert_eq!(
            holder.waiting_line(),
            r"gate: waiting for this worktree's work folder on build\ner, which a warm-up holds"
        );
        assert_eq!(
            Holder::Unclaimed.waiting_line(),
            "gate: waiting for this worktree's work folder, which another of its runs holds"
        );
        drop(lock);
        fs::remove_dir_all(&root).expect("the folder can be removed");
    }
}

//! The gate slots' state as the Gates tab shows it: each pool's counts, its slots, who holds them and who waits,
//! read from the gates' claim files, the slot counts file, the gate's `remote.json`, a process snapshot and the slot
//! mutexes. The process table,
//! the mutexes and process working directories come in through traits, so a daemon and the tests supply their own.
//! The counts and claim files are read as strict JSON: PowerShell's `ConvertFrom-Json` is more lenient, so a hand-edited
//! `{heavy: 4}` that gate.ps1 accepts shows here as a problem. The gate's journal is read into its recent runs and the
//! held times per command through a [`JournalCache`]; the gate writes its v1 lines through [`journal_line`] and
//! [`append_line`], which rolls the journal over and archives the rolled file's release lines.

mod archive;
mod claims;
mod counts;
mod cutover;
mod drain;
mod duration_family;
mod duration_rebuild;
mod duration_shards;
mod durations;
mod holds;
mod journal;
mod journal_writer;
mod model;
mod remote;
mod root;
mod state;
#[cfg(test)]
mod test_support;
pub mod v1;
mod verdict;
#[cfg(all(windows, target_pointer_width = "64"))]
mod win32;

pub use archive::{ARCHIVE_DIR, archive_rolled_journal};
pub use counts::{
    ApplyError, WriteError, apply_slot_count, read_slot_count_setting, slot_count_path, write_slot_counts, write_text_replacing,
    write_text_replacing_once, write_text_replacing_synced,
};
#[doc(hidden)]
pub use cutover::link_no_replace;
pub use cutover::{CountsCopy, copy_slot_counts_to_v1, write_cutover_flag};
pub use drain::{PowerShellGate, PowerShellGates, PowerShellHold, PowerShellSlot, powershell_gates};
#[doc(hidden)]
pub use duration_rebuild::write_store;
pub use duration_rebuild::{
    REBUILDING_FILE, RebuildOwner, RebuildReads, Rebuilt, Swap, SwapBy, Swapped, abandon_rebuild, begin_rebuild, rebuild_store, rebuilding_path,
    swap_rebuilt,
};
pub use duration_shards::{
    RebuildReason, Recorded, Shard, StoreError, StoreRead, StoreReadError, StoreWriteError, read_all_shards, read_store, record_missed_trial,
    record_run, shard_path, store_folder,
};
pub use durations::{
    Beside, DurationKey, DurationStore, Estimate, KEY_VERSION, KeyHistory, KeyInputs, KeyPlace, NormalizedCommand, RunMarks, Sample, duration_key,
    is_counted, missed_trial, normalize_for_durations, place_by_shape,
};
pub use journal::{CommandSummary, FellBack, History, HistoryRun, JournalCache, ReadWindow, RemoteTake, RunState, normalize_command, split_words};
pub use journal_writer::{
    Appended, FallbackReason, FellBackMissing, HeavyLight, Held, JOURNAL_CAP_BYTES, JOURNAL_FILE, JOURNAL_WAIT, JournalEvent, JournalIdentity,
    JournalLock, JournalNote, LockError, LowDiskFacts, LowDiskPrune, MachineSnapshot, MissingNeed, OtherClaim, ROLLED_JOURNAL_FILE, RemoteTag,
    RoutingFacts, RunFacts, RunTrace, StageFacts, StageOutcome, TracedChild, append_line, append_line_then, journal_line,
};
pub use model::{
    Behind, BuilderHold, BuilderPool, CRITICAL_BESIDE_LIGHT, CoveredRun, CriticalState, CwdReader, DashboardState, Generation, HeldBackRun,
    MutexProbe, ParseError, PoolState, QueueTicket, RemotePool, SHORT_RUN_P90_SECONDS, SHORT_RUN_SLOT, SlotCount, SlotCounts, SlotKind, SlotRow,
    SlotState, StateInputs, Waiting, beside_allowance, has_short_run_slot, known_short,
};
pub use root::{KernelObject, PoolId, StateRoot, default_root, key_hash, log_hash, normalize_root, root_hash};
pub use state::dashboard_state;
pub use verdict::Verdict;
#[cfg(all(windows, target_pointer_width = "64"))]
pub use win32::{LiveHistoryError, LiveInputsError, Win32CwdReader, Win32MutexProbe, live_history, live_history_since, live_inputs};

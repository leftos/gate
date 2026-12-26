//! The line a Windows box's preflight says of the memory its system has committed, so a run's log shows how near the
//! builder was to running out as the run started.

/// The preflight's committed memory line, `gate: remote committed memory <used> <limit>`: the bytes the system has committed and the most it
/// can commit without extending its page files, each a decimal count of bytes.
#[must_use]
pub fn commit_line(used: u64, limit: u64) -> String {
    format!("gate: remote committed memory {used} {limit}")
}

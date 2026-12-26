//! A running process's working set, how many bytes of memory it is using, as `GetProcessMemoryInfo` reports it, which
//! the diagnostics block shows for the processes of a killed job; and the system's commit charge and limit, as
//! `GetPerformanceInfo` reports them, which a box's preflight says.

use std::io;

use windows_sys::Win32::System::ProcessStatus::{GetPerformanceInfo, GetProcessMemoryInfo, PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS};

use crate::open_running;

/// The working set of the running process `pid`, in bytes; `None` when no process has that pid or the process has
/// exited, whose handle another process may still hold.
///
/// # Errors
///
/// The system's error when the process exists but cannot be opened or its memory counted.
pub fn working_set(pid: u32) -> io::Result<Option<u64>> {
    let Some(process) = open_running(pid)? else {
        return Ok(None);
    };
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = u32::try_from(std::mem::size_of_val(&counters)).map_err(io::Error::other)?;
    // SAFETY: the handle is open for the whole call with the query access the call asks for, and `counters` is a
    // writable `PROCESS_MEMORY_COUNTERS` of `size` bytes that outlives the call.
    if unsafe { GetProcessMemoryInfo(process.raw(), &raw mut counters, size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let bytes = u64::try_from(counters.WorkingSetSize).map_err(io::Error::other)?;
    Ok(Some(bytes))
}

/// The memory the system has committed and the most it can commit, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommitCharge {
    /// The bytes committed by the system now.
    pub used: u64,
    /// The most bytes the system can commit without extending its page files.
    pub limit: u64,
}

/// The system's commit charge and commit limit now.
///
/// # Errors
///
/// The system's error when they cannot be read, or an error saying a figure does not fit 64 bits.
pub fn commit_charge() -> io::Result<CommitCharge> {
    let mut information = PERFORMANCE_INFORMATION::default();
    let size = u32::try_from(std::mem::size_of_val(&information)).map_err(io::Error::other)?;
    information.cb = size;
    // SAFETY: `information` is a writable `PERFORMANCE_INFORMATION` of `size` bytes that outlives the call.
    if unsafe { GetPerformanceInfo(&raw mut information, size) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(CommitCharge {
        used: bytes_of(information.CommitTotal, information.PageSize)?,
        limit: bytes_of(information.CommitLimit, information.PageSize)?,
    })
}

/// The bytes of `pages` pages of `page_size` bytes each.
fn bytes_of(pages: usize, page_size: usize) -> io::Result<u64> {
    let bytes = pages
        .checked_mul(page_size)
        .ok_or_else(|| io::Error::other("a commit figure does not fit"))?;
    u64::try_from(bytes).map_err(io::Error::other)
}

#[cfg(test)]
#[expect(clippy::expect_used, reason = "a test that cannot read the commit charge must fail loudly")]
mod tests {
    use super::commit_charge;

    #[test]
    fn commit_charge_is_used_memory_within_its_limit_in_whole_pages() {
        let charge = commit_charge().expect("the commit charge can be read");
        assert!(charge.used > 0, "{charge:?}");
        assert!(charge.limit >= charge.used, "{charge:?}");
        assert_eq!((charge.used % 4096, charge.limit % 4096), (0, 0), "{charge:?}");
    }
}

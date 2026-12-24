//! Tests of the interrupted-command record: the start and job it reads, and the files it counts.

use std::time::{Duration, SystemTime};

use super::{INTERRUPTED_SLACK, Interrupted};

const KEY: &str = "app-1a2b3c4d";
const JOB: &str = r"Local\gate-remote-app-1a2b3c4d-0123456789ab";

/// The UTC time of the record text `2026-10-19T10:00:00.0000000Z`.
fn ten_o_clock() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_hours(497_890)
}

#[test]
fn a_record_of_a_past_start_counts_files_from_its_start_less_the_slack() {
    let text = format!("2026-10-19T10:00:00.0000000Z {JOB}");
    let read = Interrupted::read(&text, KEY, ten_o_clock() + Duration::from_hours(1));
    assert_eq!(
        read,
        Interrupted {
            since: Some(ten_o_clock() - INTERRUPTED_SLACK),
            job: Some(JOB.to_owned()),
        }
    );
}

#[test]
fn a_record_dated_in_the_future_counts_files_from_now() {
    let text = format!("2026-10-19T10:00:00.0000000Z {JOB}");
    let now = ten_o_clock() - Duration::from_hours(1);
    let read = Interrupted::read(&text, KEY, now);
    assert_eq!(read.since, Some(now - INTERRUPTED_SLACK), "the start is past now, so now is used");
    assert_eq!(read.job.as_deref(), Some(JOB));
}

#[test]
fn an_empty_or_malformed_record_counts_every_file_and_names_no_job() {
    let everything = Interrupted { since: None, job: None };
    let other_job = r"Local\gate-remote-other-1a2b3c4d-0123456789ab";
    let cases = [
        ("empty", String::new()),
        ("no-job", "2026-10-19T10:00:00.0000000Z".to_owned()),
        ("not-a-time", format!("yesterday {JOB}")),
        ("another-work-folder's-job", format!("2026-10-19T10:00:00.0000000Z {other_job}")),
        ("short-nonce", format!("2026-10-19T10:00:00.0000000Z {}", &JOB[..JOB.len() - 1])),
        ("trailing-line-end", format!("2026-10-19T10:00:00.0000000Z {JOB}\n")),
    ];
    for (name, text) in cases {
        assert_eq!(Interrupted::read(&text, KEY, ten_o_clock()), everything, "{name}");
    }
}

//! The limits, the SDK list, the search path and the log cap.

use super::*;

/// The box counts a critical run's hold as over 660 s after it admitted the run, checkout included, so a shorter
/// ceiling's own backstop would end the call before the box does.
#[test]
fn a_critical_run_s_backstop_outlasts_the_box_s_hold_however_short_its_ceiling() {
    let backstop = |timeout, critical| Limits::starting((timeout, critical), Duration::ZERO, None, Duration::ZERO).backstop;
    assert_eq!(backstop(1, true), Duration::from_mins(12), "660 s of the box and a minute");
    assert_eq!(backstop(600, true), watchdog::backstop(600), "a longer one of its ceiling's own stays");
    assert_eq!(backstop(1, false), watchdog::backstop(1), "any other run keeps its ceiling's");
}

/// A Ctrl+C before this PC's SDK list is read starts no dotnet and ends the read as interrupted: the `dotnet.cmd`
/// its `PATH` holds writes no mark.
#[test]
fn an_interrupted_sdk_list_read_starts_no_dotnet() {
    let folder = crate::test_support::temp_dir().join(format!("gate-client-dotnet-{}", std::process::id()));
    fs::create_dir_all(&folder).expect("the stub's folder can be made");
    let marker = folder.join("ran");
    let stub = format!("@echo off\r\n>\"{}\" echo ran\r\necho 9.0.100 [C:\\stub]\r\n", marker.display());
    fs::write(folder.join("dotnet.cmd"), stub).expect("the stub dotnet can be written");
    let variables = Variables::from_process().with("PATH", &folder.to_string_lossy());
    let worktree = Path::new(env!("CARGO_MANIFEST_DIR"));

    let read = local_sdk_listing(variables, &[worktree], DOTNET_LIMIT, DRAIN, Some(raised()));

    let ran = marker.exists();
    fs::remove_dir_all(&folder).expect("the stub's folder can be removed");
    assert_eq!(read, Err(GitError::Interrupted));
    assert!(!ran, "an interrupted read started dotnet");
}

#[test]
fn a_path_with_an_unmatched_quote_cannot_be_rebuilt() {
    let worktree = Path::new(env!("CARGO_MANIFEST_DIR"));
    let unmatched = Variables::from_process().with("PATH", r#"C:\gate-a;"C:\gate-b;C:\gate-c"#);
    assert_eq!(
        path_outside(&unmatched, worktree),
        Err("PATH holds an unmatched quote, so the folders after it read as one".to_owned())
    );
    let quoted = Variables::from_process().with("PATH", r#"C:\gate-a;"C:\gate-b;c";C:\gate-d"#);
    assert_eq!(path_outside(&quoted, worktree), Ok(r#"C:\gate-a;"C:\gate-b;c";C:\gate-d"#.to_owned()));
    let inside = format!(r"C:\gate-a;{}\src;C:\gate-d", worktree.display());
    let with_inside = Variables::from_process().with("PATH", &inside);
    assert_eq!(path_outside(&with_inside, worktree), Ok(r"C:\gate-a;C:\gate-d".to_owned()));
}

/// Two readers of one call whose output together passes the log cap, each on a thread of its own and let go at
/// once, say so in exactly one line between them, and log every whole line that fits under the cap and no other.
#[test]
fn two_readers_past_the_log_cap_say_it_once() {
    const CAP: u64 = 4096;
    let log = crate::test_support::temp_dir().join(format!("gate-client-log-cap-{}.log", std::process::id()));
    let file = fs::File::create(&log).expect("the log can be made");
    let shared = Arc::new(Shared::new());
    let reading = Reading {
        echo: Echo::LogOnly,
        capped: true,
        lines: None,
        log_cap: CAP,
    };
    // 100 lines of 101 bytes, line end counted, on each stream: either stream alone passes the cap.
    let input: Vec<u8> = (0..100)
        .flat_map(|number| format!("{number:03}{}\n", "x".repeat(97)).into_bytes())
        .collect();
    let start = Arc::new(std::sync::Barrier::new(2));
    let readers: Vec<thread::JoinHandle<()>> = [false, true]
        .into_iter()
        .map(|error| {
            let (shared, start, input) = (Arc::clone(&shared), Arc::clone(&start), input.clone());
            let reader = Reader::new(error, reading.clone(), Some(file.try_clone().expect("the log can be shared")));
            thread::spawn(move || {
                start.wait();
                relay(input.as_slice(), reader, &shared);
            })
        })
        .collect();
    for reader in readers {
        reader.join().expect("a reader ends");
    }
    drop(file);
    let said = crate::remote::log_texts(&log);
    fs::remove_file(&log).expect("the log can be removed");

    let cut = "gate: the builder's output passed 4 KiB; the rest is not logged";
    assert_eq!(said.lines().filter(|line| *line == cut).count(), 1, "{said}");
    let logged: Vec<&str> = said.lines().filter(|line| *line != cut).collect();
    // Each line is logged stamped `gat` on arrival, and the cap counts the bytes written, its stamp among them.
    let written = 101 + "2026-10-22T09:31:38.120001-07:00 gat ".len();
    let fit = usize::try_from(CAP).expect("the cap fits a usize") / written;
    assert_eq!(logged.len(), fit, "the whole lines that fit under the cap: {said}");
    assert!(logged.iter().all(|line| line.len() == 100), "{said}");
}

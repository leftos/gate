//! The black-box suite's helper program. It runs the steps on its command line in order:
//! `out <text>` and `err <text>` print a line on stdout or stderr; `sleep <ms>` sleeps; `wait <path>` sleeps until the
//! path exists, and exits 1 when it has not appeared after 600 s; `burn <stop-path>` prints `burning` on stdout and
//! spins on the CPU until the file at `<stop-path>` exists, checking about every 10 ms, then goes on to its next step;
//! `chatter <path>` prints `chatter <n>`, flushed, about every 50 ms until the file at `<path>` exists, then goes on,
//! so a case can hold its command's log growing, and the watch's stall clock with it, until it is ready for the command
//! to go quiet;
//! `spawn-wait <path>` starts `fake-tool wait <path>`
//! with this process's stdin, stdout and stderr, prints `spawned <its pid>` and goes on without waiting for it;
//! `spawn-orphan <path>` runs `fake-tool spawn-wait <path>` with this process's handles and waits for it to end, so the
//! helper that one starts is left with no parent and only the job this process runs in still reaches it;
//! `spawn-pid <path> <release> <program> [words]` starts the program with those words and this process's handles,
//! writes its pid to the file at the path, whole, through a file beside it moved over it, prints `spawned <its pid>`,
//! and goes on holding the program's handle until the file at the release path comes, so the program's parent outlives
//! the case's own opening of it; `spawn-pid-err <err-path> <path> <release> <program> [words]` does the same with the
//! program's stderr sent to a file it creates at the err path; `orphan-run <program> [words]` starts the program with
//! those words and no standard handles, prints `spawned <its pid>` and ends at once without waiting for it, so the
//! program is left with its parent gone, and is always the last step; `exit <n>` exits with status n, any 32-bit code,
//! negative ones as Windows reads them back;
//! `env <name>` prints the variable's value, or `fake-tool: <name> is not set`, on its own line; `env-file <name>` prints
//! the contents of the file the variable names, then a line end, or `env-file: <name> unset` when the variable is not
//! set, or `env-file: <path> missing` when the file is not there; a read refused for a moment (a sharing violation or
//! access denied, as the file is replaced) is read again 50 ms later, up to 20 times, then any read that failed prints
//! `env-file: cannot read <path>: <error>` and ends the run 2; `env-file-moved <name>` reads that file every 50 ms,
//! sleeping between reads, until its text no longer holds `"adjusted_s":0.0`, then prints it as `env-file` does, and
//! prints `env-file-moved: <path> never moved` and ends the run 1 when it has not after 300 s; `env-file-null <name>`
//! reads it the same way until its text holds `"adjusted_s":null`, and prints `env-file-null: <path> never read null`
//! and ends the run 1 when it has not after 300 s; both read a refused read again until their bound;
//! `bytes <hex>` writes the bytes the hex digits spell to stdout as they are, with no line feed added; `lines <n> <text>` prints n lines on
//! stdout, the i-th `<text><i>` counting from 1, and `err-lines <n> <text>` prints them on stderr;
//! `pid` prints `pid <its own pid>` on stdout; `session` prints
//! `session <its session id>`, `priority` prints `priority 0x<its priority class>` from `GetPriorityClass`, and
//! `cwd` prints `cwd <its working folder>`, each on stdout; `mark <path>` adds the line `run` to the file at the path,
//! creating it when missing, so a case can count how many times its command ran;
//! `free-console` leaves this process's console, as a GUI program or one that detaches early does, its standard handles
//! kept; `ctrl-c-console <pid>` leaves this process's console, joins the console the process `pid` is on, makes this
//! process ignore a Ctrl+C, raises one on that console and leaves it again, so a case can send a Ctrl+C to a console it
//! does not own, and a call that fails says on stderr which it was and ends the run 1; `ignore-ctrl-c` makes this
//! process ignore a Ctrl+C and goes on to its next step, so a command is still there when the gate's own interrupt ends
//! the run;
//! `write <path> <text>` writes the text to the file at the path, replacing it, its folders made when missing;
//! `rewrite <path> <text>` writes it so again and again until the process is ended, each time holding it open 20 ms
//! without delete sharing, and never goes on to a later step;
//! `fill <path> <bytes>` writes a file of that many `x` bytes at the path, its folders made when missing, through a
//! fixed buffer, so its size never sits in memory;
//! `noise <path> <bytes>` writes a file of that many bytes no compression shrinks at the path, the same bytes on every
//! run, from a fixed-seed generator, its folders made when missing;
//! `burn-threads <n> <ms>` spins on the CPU on n threads for ms of wall time, then goes on to its next step;
//! `spin <n> <stop-path>` spins on the CPU on n threads, n at least 1, until the file at the path exists, then goes on,
//! and exits 1 when it has not appeared after 600 s;
//! `spawn-away <pid-path> <n> <stop-path>` starts `fake-tool spin <n> <stop-path>`, or, when n is 0, `fake-tool sleep
//! 600000`, which never looks at the stop path and uses no CPU, outside this process's job
//! (`CREATE_BREAKAWAY_FROM_JOB`, which the job must allow) with no standard handles, writes the line
//! `<its pid> <its start>` to the file at the pid path, the start in 100 ns ticks since 1601, prints `spawned <its pid>`
//! and goes on without waiting for it, so a case can stand it in for a packaged app the command's descendant starts;
//! `spawn-in-job <pid-path> <n> <stop-path>` starts `fake-tool spin <n> <stop-path>`, or, when n is 0, `fake-tool sleep
//! 600000`, suspended, in a job of its own nested in this process's, that ends it when its handle closes, as Godot's
//! console wrapper starts Godot, writes `<its pid> <its start>` to the file at the pid path and waits for it to end
//! without output;
//! `token` prints what this process's token says of itself, one line each: `elevated` or `not-elevated`, its integrity
//! level's relative ID as `integrity 0x<hex>`, `owner user` when the objects it creates are owned by its user, else
//! `owner other`, and its default DACL as `dacl <sid>:0x<mask> …`, each entry's SID in its string form and the access
//! mask it allows in hex, in the DACL's order (`dacl null` for a null DACL), and how it holds the NETWORK group as
//! `network absent`, `network enabled`, `network deny-only` or `network disabled`; `token-to <path>` writes the same
//! lines to the file at the path, its folders made when missing;
//! `commit-mib <n>` commits n MiB of memory, touching none of it, holds it until this process ends and goes on to its
//! next step, so a case knows the least its command's job had committed (`commit` alone is git's word, below);
//! `echo` writes each line it reads on stdin back to stdout, flushed, until stdin ends; `swallow` reads stdin to its end
//! and writes nothing; `pid-to <path>` writes this process's pid to the file at the path, its folders made when
//! missing; `alive <path>` reads a pid from the file at the path and prints `alive <pid>` when that process runs, else
//! fails with `fake-tool: process <pid> is not running`; `run-each <n>` runs this program with no steps n times, one
//! after another, each waited for; `desktop-name-to <path>` writes the name of the desktop its thread is on to the file
//! at the path, whole, loading user32 only then, so no other step needs a desktop it can connect to;
//! `argv` prints every word after it, each on its own line, and ends, so it is always the last step;
//! `--version` adds the line `run` to the file `ran` beside this program's own file, runs the steps of the file
//! `version-steps.txt` beside it, one step or operand a line, when there is one, then prints the first line of the
//! file `version.txt` beside it, and nothing when there is no such file, so a copy named `Godot_console.exe` stands in
//! for a Godot install a case can tell the running of from what it answers, and can hold back;
//! `--hook-stage <stage>` runs the steps of the file `hook-steps.txt` beside this program, one a line, and ends with
//! their status, so a copy named `prek.exe` stands in for `prek run --hook-stage pre-commit`; `hook-impl` adds the line
//! `run` to the file `local-hooks.ran` beside this program, says `fake-tool: hook-impl ran` on stderr and ends, so the
//! same copy stands in for the hook shim's `prek hook-impl` and a case can tell that, and when, a commit's hooks ran
//! here.
//! With no `exit` step it exits 0. For example `fake-tool out hi err oops exit 3`.

#![expect(
    clippy::disallowed_methods,
    reason = "a test helper that starts copies of itself and holds no launch's handles"
)]

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;
use windows_sys::Win32::System::Console::{
    AttachConsole, CTRL_C_EVENT, FreeConsole, GenerateConsoleCtrlEvent, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_INPUT_HANDLE,
    STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetStdHandle,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, GetPriorityClass};

/// How often `wait` looks for its path.
const WAIT_STEP: Duration = Duration::from_millis(20);
/// How long `rewrite` holds its file after each write.
const REWRITE_STEP: Duration = Duration::from_millis(20);
/// How long `wait` looks for its path before it gives up: the suite's hang guard, so a loaded machine never ends a
/// helper its case still means to let go.
const WAIT_LIMIT: Duration = Duration::from_secs(600);
/// How long `burn` spins between two looks for its stop file.
const BURN_STEP: Duration = Duration::from_millis(10);
/// How long `chatter` waits between two of its lines.
const CHATTER_STEP: Duration = Duration::from_millis(50);
/// `CREATE_BREAKAWAY_FROM_JOB`: the process `spawn-away` creates is in none of this process's jobs below the one that
/// allows it, as `windows-sys` spells it under a feature this crate does not build with.
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

/// Exits through `std::process::exit`, because `ExitCode` carries 8 bits and the suite needs codes above 255 and
/// negative ones.
fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let status = match run(&args) {
        Ok(status) => status,
        Err(message) => {
            // A helper that cannot write its own error has no other stream to say so on; its status still fails.
            let _ = writeln!(io::stderr().lock(), "fake-tool: {message}");
            2
        }
    };
    std::process::exit(status);
}

fn run(args: &[OsString]) -> Result<i32, String> {
    let mut stdout = io::stdout().lock();
    let mut steps = args.iter();
    while let Some(step) = steps.next() {
        match step.to_string_lossy().as_ref() {
            "argv" => {
                for word in steps.by_ref() {
                    writeln!(stdout, "{}", word.to_string_lossy()).map_err(|error| write_failed(&error))?;
                }
                break;
            }
            // A dotnet verb that builds, which a copy named dotnet.exe takes first, as dotnet does, and then runs on.
            "test" | "run" => {}
            "out" => writeln!(stdout, "{}", operand(&mut steps, "out")?).map_err(|error| write_failed(&error))?,
            "env" => writeln!(stdout, "{}", variable(&operand(&mut steps, "env")?)).map_err(|error| write_failed(&error))?,
            step @ ("env-file" | "env-file-moved" | "env-file-null") => {
                if let Some(status) = env_file_step(step, &mut steps, &mut stdout)? {
                    return Ok(status);
                }
            }
            "bytes" => bytes(&operand(&mut steps, "bytes")?, &mut stdout)?,
            "err" => {
                stdout.flush().map_err(|error| write_failed(&error))?;
                writeln!(io::stderr().lock(), "{}", operand(&mut steps, "err")?).map_err(|error| write_failed(&error))?;
            }
            "lines" => lines("lines", &mut steps, &mut stdout)?,
            "sleep" => {
                let text = operand(&mut steps, "sleep")?;
                let ms: u64 = text.parse().map_err(|_| format!("sleep takes milliseconds, got '{text}'"))?;
                thread::sleep(Duration::from_millis(ms));
            }
            "wait" => {
                if !wait_step(&mut steps, &mut stdout)? {
                    return Ok(1);
                }
            }
            "burn" => {
                let path = operand(&mut steps, "burn")?;
                writeln!(stdout, "burning").map_err(|error| write_failed(&error))?;
                stdout.flush().map_err(|error| write_failed(&error))?;
                burn_until(&path)?;
            }
            "chatter" => chatter_until(&operand(&mut steps, "chatter")?, &mut stdout)?,
            "spawn-wait" => {
                let pid = spawn_wait(&operand(&mut steps, "spawn-wait")?)?;
                writeln!(stdout, "spawned {pid}").map_err(|error| write_failed(&error))?;
            }
            "spawn-orphan" => {
                stdout.flush().map_err(|error| write_failed(&error))?;
                spawn_orphan(&operand(&mut steps, "spawn-orphan")?)?;
            }
            "orphan-run" => orphan_run(&mut steps, &mut stdout)?,
            name @ ("spawn-pid" | "spawn-pid-err") => {
                spawn_pid(name, &mut steps, &mut stdout)?;
                break;
            }
            "exit" => {
                let text = operand(&mut steps, "exit")?;
                stdout.flush().map_err(|error| write_failed(&error))?;
                return text.parse().map_err(|_| format!("exit takes a 32-bit status, got '{text}'"));
            }
            "mark" => mark(&operand(&mut steps, "mark")?)?,
            "write" => {
                let path = operand(&mut steps, "write")?;
                write_file(&path, &operand(&mut steps, "write")?)?;
            }
            "rewrite" => rewrite(&operand(&mut steps, "rewrite")?, &operand(&mut steps, "rewrite")?)?,
            "fill" => {
                let path = operand(&mut steps, "fill")?;
                let text = operand(&mut steps, "fill")?;
                let size: u64 = text.parse().map_err(|_| format!("fill takes a byte count, got '{text}'"))?;
                fill(&path, size)?;
            }
            "noise" => noise(&mut steps)?,
            "free-console" => free_console()?,
            "ignore-ctrl-c" => ignore_ctrl_c()?,
            "ctrl-c-console" => {
                if !ctrl_c_console(&operand(&mut steps, "ctrl-c-console")?)? {
                    return Ok(1);
                }
            }
            "--version" => version_beside(&mut stdout)?,
            "pid" => pid(&mut stdout)?,
            "session" => session(&mut stdout)?,
            "priority" => priority(&mut stdout)?,
            "cwd" => cwd(&mut stdout)?,
            "burn-threads" => burn_threads(&mut steps)?,
            "spin" => {
                if !spin(&mut steps)? {
                    return Ok(1);
                }
            }
            "spawn-away" => spawn_away(&mut steps, &mut stdout)?,
            "spawn-in-job" => spawn_in_job(&mut steps)?,
            "token" => token(&mut stdout)?,
            "token-to" => token_to(&operand(&mut steps, "token-to")?)?,
            "--hook-stage" => return hook_steps(&mut steps, &mut stdout),
            other => keeper_step(other, &mut steps, &mut stdout)?,
        }
    }
    stdout.flush().map_err(|error| write_failed(&error))?;
    Ok(0)
}

/// The steps a stand-in for the box's MSYS keeper and the command watching it take: `echo`, `swallow`, `pid-to` and
/// `alive`; `commit`, which does nothing, so a copy named `git.exe` stands in for `git commit`; and `hook-impl`, which
/// marks `local-hooks.ran` beside this program and says `fake-tool: hook-impl ran` on stderr, its words after it
/// skipped; and the later steps `commit-mib`, `run-each`, `desktop-name-to` and `err-lines`; any other step is unknown.
fn keeper_step<'a>(step: &str, steps: &mut impl Iterator<Item = &'a OsString>, stdout: &mut impl Write) -> Result<(), String> {
    match step {
        "commit" => Ok(()),
        "hook-impl" => {
            for _ in steps.by_ref() {}
            mark(&own_folder()?.join(LOCAL_HOOKS_RAN).to_string_lossy())?;
            writeln!(io::stderr().lock(), "fake-tool: hook-impl ran").map_err(|error| write_failed(&error))
        }
        "echo" => echo(stdout),
        "swallow" => io::copy(&mut io::stdin().lock(), &mut io::sink())
            .map(drop)
            .map_err(|error| format!("cannot read stdin: {error}")),
        "pid-to" => pid_to(&operand(steps, "pid-to")?),
        "alive" => alive(&operand(steps, "alive")?, stdout),
        "commit-mib" => commit_mib(&operand(steps, "commit-mib")?),
        "run-each" => run_each(&operand(steps, "run-each")?),
        "desktop-name-to" => desktop_name_to(&operand(steps, "desktop-name-to")?),
        "err-lines" => lines(step, steps, &mut io::stderr().lock()),
        other => Err(format!("unknown step '{other}'")),
    }
}

/// The `commit-mib <n>` step: commits n MiB in one allocation, which the heap takes from the system committed and
/// untouched, and never frees it, so it stays committed until this process ends.
fn commit_mib(text: &str) -> Result<(), String> {
    let bytes = text
        .parse::<usize>()
        .ok()
        .and_then(|mib| mib.checked_mul(1024 * 1024))
        .ok_or_else(|| format!("commit-mib takes a count of MiB, got '{text}'"))?;
    let mut held: Vec<u8> = Vec::new();
    held.try_reserve_exact(bytes)
        .map_err(|error| format!("cannot commit {text} MiB: {error}"))?;
    // Seen by `black_box`, so an optimised build does not drop an allocation nothing reads.
    let _held = std::mem::ManuallyDrop::new(std::hint::black_box(held));
    Ok(())
}

/// The `desktop-name-to` step: writes the name of the desktop this thread is on to the file at `path`, whole, through a
/// file beside it moved over it. user32 is loaded only by this step ([`gate_win32::thread_desktop_name`]), so every
/// other step still runs on a desktop this process cannot connect to.
fn desktop_name_to(path: &str) -> Result<(), String> {
    let name = gate_win32::thread_desktop_name().map_err(|error| format!("cannot read this thread's desktop: {error}"))?;
    write_whole(path, &name)
}

/// The `pid-to` step: writes this process's pid to the file at `path`, through a file beside it moved over it, so a
/// case that arms a bound by the path never finds it there empty.
fn pid_to(path: &str) -> Result<(), String> {
    let staged = format!("{path}.tmp");
    write_file(&staged, &std::process::id().to_string())?;
    std::fs::rename(&staged, path).map_err(|error| format!("cannot move {staged} over {path}: {error}"))
}

/// The `echo` step: writes each line of stdin back to stdout as it comes, flushed, until stdin ends.
fn echo(stdout: &mut impl Write) -> Result<(), String> {
    let mut stdin = io::stdin().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        if io::BufRead::read_until(&mut stdin, b'\n', &mut line).map_err(|error| format!("cannot read stdin: {error}"))? == 0 {
            return Ok(());
        }
        stdout.write_all(&line).map_err(|error| write_failed(&error))?;
        stdout.flush().map_err(|error| write_failed(&error))?;
    }
}

/// The `alive <path>` step: prints `alive <pid>` when the process whose pid the file at `path` holds is running, else
/// fails with `process <pid> is not running`.
fn alive(path: &str, stdout: &mut impl Write) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("cannot read {path}: {error}"))?;
    let pid: u32 = text.trim().parse().map_err(|_| format!("{path} holds no pid: '{text}'"))?;
    let running = gate_win32::process_start_of(pid).map_err(|error| format!("cannot look for process {pid}: {error}"))?;
    if running.is_none() {
        return Err(format!("process {pid} is not running"));
    }
    writeln!(stdout, "alive {pid}").map_err(|error| write_failed(&error))
}

fn operand<'a>(steps: &mut impl Iterator<Item = &'a OsString>, step: &str) -> Result<String, String> {
    steps
        .next()
        .map(|word| word.to_string_lossy().into_owned())
        .ok_or_else(|| format!("{step} needs a value"))
}

/// The `wait <path>` step: whether the path came within [`WAIT_LIMIT`], saying on stderr when it did not, so the run
/// ends 1.
fn wait_step<'a>(steps: &mut impl Iterator<Item = &'a OsString>, stdout: &mut impl Write) -> Result<bool, String> {
    let path = operand(steps, "wait")?;
    if wait_for(&path)? {
        return Ok(true);
    }
    stdout.flush().map_err(|error| write_failed(&error))?;
    writeln!(io::stderr().lock(), "fake-tool: {path} did not appear within {} s", WAIT_LIMIT.as_secs()).map_err(|error| write_failed(&error))?;
    Ok(false)
}

/// Sleeps until `path` exists, or gives up after [`WAIT_LIMIT`], so a helper no case lets go (one orphaned by a case
/// that failed, which the case's own kill does not reach) never holds a case folder for ever. Whether the path came.
fn wait_for(path: &str) -> Result<bool, String> {
    let deadline = Instant::now() + WAIT_LIMIT;
    loop {
        match Path::new(path).try_exists() {
            Ok(true) => return Ok(true),
            Ok(false) if Instant::now() >= deadline => return Ok(false),
            Ok(false) => thread::sleep(WAIT_STEP),
            Err(error) => return Err(format!("cannot check {path}: {error}")),
        }
    }
}

/// Spins on the CPU until the file at `path` exists, looking about every [`BURN_STEP`], so a case has a process that
/// keeps a core busy until its stop file appears. The arithmetic between two looks is
/// kept by [`std::hint::black_box`], so an optimised build does not drop the burn.
fn burn_until(path: &str) -> Result<(), String> {
    let mut state: u64 = 1;
    loop {
        let until = Instant::now() + BURN_STEP;
        while Instant::now() < until {
            state = std::hint::black_box(state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407));
        }
        match Path::new(path).try_exists() {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(error) => return Err(format!("cannot check {path}: {error}")),
        }
    }
}

/// The `burn-threads <n> <ms>` step: spins on the CPU on n threads until ms of wall time have passed, so the command
/// keeps that many cores busy for as long as the machine gives them.
fn burn_threads<'a>(steps: &mut impl Iterator<Item = &'a OsString>) -> Result<(), String> {
    let threads = count(&operand(steps, "burn-threads")?, "burn-threads")?;
    let ms = operand(steps, "burn-threads")?;
    let ms: u64 = ms.parse().map_err(|_| format!("burn-threads takes milliseconds, got '{ms}'"))?;
    let until = Instant::now() + Duration::from_millis(ms);
    let burners: Vec<_> = (0..threads)
        .map(|_| {
            thread::spawn(move || {
                let mut state: u64 = 1;
                while Instant::now() < until {
                    state = std::hint::black_box(state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407));
                }
            })
        })
        .collect();
    for burner in burners {
        burner.join().map_err(|_| "a burning thread panicked".to_owned())?;
    }
    Ok(())
}

/// The thread count `text` spells for the step `step`.
fn count(text: &str, step: &str) -> Result<usize, String> {
    text.parse().map_err(|_| format!("{step} takes a thread count, got '{text}'"))
}

/// The `spin <n> <stop-path>` step: spins on the CPU on n threads, n at least 1, until the file at the path exists,
/// each looking about every [`BURN_STEP`]; gives up after [`WAIT_LIMIT`], so a helper no case lets go never burns for
/// ever. Whether the path came.
fn spin<'a>(steps: &mut impl Iterator<Item = &'a OsString>) -> Result<bool, String> {
    let threads = count(&operand(steps, "spin")?, "spin")?;
    let path = operand(steps, "spin")?;
    if threads == 0 {
        return Err("spin takes at least one thread".to_owned());
    }
    let deadline = Instant::now() + WAIT_LIMIT;
    let spinners: Vec<_> = (0..threads)
        .map(|_| {
            let path = path.clone();
            thread::spawn(move || spin_until(&path, deadline))
        })
        .collect();
    let mut came = true;
    for spinner in spinners {
        came &= spinner.join().map_err(|_| "a spinning thread panicked".to_owned())??;
    }
    Ok(came)
}

/// Spins on the CPU until the file at `path` exists or `deadline` has passed, looking about every [`BURN_STEP`];
/// whether the path came.
fn spin_until(path: &str, deadline: Instant) -> Result<bool, String> {
    let mut state: u64 = 1;
    loop {
        let until = Instant::now() + BURN_STEP;
        while Instant::now() < until {
            state = std::hint::black_box(state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407));
        }
        match Path::new(path).try_exists() {
            Ok(true) => return Ok(true),
            Ok(false) if Instant::now() >= deadline => return Ok(false),
            Ok(false) => {}
            Err(error) => return Err(format!("cannot check {path}: {error}")),
        }
    }
}

/// The `spawn-away <pid-path> <n> <stop-path>` step: starts `fake-tool spin <n> <stop-path>`, or `fake-tool sleep` for
/// [`WAIT_LIMIT`] when n is 0, so an idle helper neither polls its stop file nor uses CPU, outside this process's job
/// with no standard handles, writes `<its pid> <its start>` to the file at the pid path while this process still holds
/// its handle, so the start read is that process's, and prints `spawned <its pid>`.
fn spawn_away<'a>(steps: &mut impl Iterator<Item = &'a OsString>, stdout: &mut impl Write) -> Result<(), String> {
    let pid_path = operand(steps, "spawn-away")?;
    let threads = operand(steps, "spawn-away")?;
    let idle = count(&threads, "spawn-away")? == 0;
    let stop = operand(steps, "spawn-away")?;
    let me = std::env::current_exe().map_err(|error| format!("cannot find this program: {error}"))?;
    let words = if idle {
        vec!["sleep".to_owned(), WAIT_LIMIT.as_millis().to_string()]
    } else {
        vec!["spin".to_owned(), threads, stop]
    };
    let child = Command::new(me)
        .args(&words)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
        .map_err(|error| format!("cannot start the helper outside the job: {error}"))?;
    let pid = child.id();
    let times = gate_win32::process_times(pid)
        .map_err(|error| format!("cannot read the start of the helper {pid}: {error}"))?
        .ok_or_else(|| format!("the helper {pid} ended as it started"))?;
    write_file(&pid_path, &format!("{pid} {}\n", times.created))?;
    writeln!(stdout, "spawned {pid}").map_err(|error| write_failed(&error))?;
    stdout.flush().map_err(|error| write_failed(&error))
}

/// The `spawn-in-job <pid-path> <n> <stop-path>` step, as Godot's console wrapper starts Godot: creates a job of its own
/// that ends its processes when its handle closes, nested in the jobs this process is in, starts `fake-tool spin <n>
/// <stop-path>`, or `fake-tool sleep` for [`WAIT_LIMIT`] when n is 0, suspended, puts it in that job and resumes it,
/// writes `<its pid> <its start>` to the file at the pid path while this process holds its handle, the start in 100 ns
/// ticks since 1601, then waits for it to end without a byte of output.
fn spawn_in_job<'a>(steps: &mut impl Iterator<Item = &'a OsString>) -> Result<(), String> {
    let pid_path = operand(steps, "spawn-in-job")?;
    let threads = operand(steps, "spawn-in-job")?;
    let idle = count(&threads, "spawn-in-job")? == 0;
    let stop = operand(steps, "spawn-in-job")?;
    let me = std::env::current_exe().map_err(|error| format!("cannot find this program: {error}"))?;
    let words = if idle {
        vec!["sleep".to_owned(), WAIT_LIMIT.as_millis().to_string()]
    } else {
        vec!["spin".to_owned(), threads, stop]
    };
    let line = std::iter::once(me.to_string_lossy().into_owned())
        .chain(words)
        .map(|word| format!(r#""{word}""#))
        .collect::<Vec<_>>()
        .join(" ");
    let job = gate_win32::Job::anonymous_kill_on_close().map_err(|error| format!("cannot create the child's job: {error}"))?;
    let launch = gate_win32::Launch {
        application: me.clone(),
        command_line: line.encode_utf16().collect(),
        directory: std::env::current_dir().map_err(|error| format!("cannot read the working folder: {error}"))?,
        environment: gate_win32::EnvironmentBlock::new(std::env::vars_os())
            .map_err(|error| format!("cannot build the child's environment: {error}"))?,
        output: gate_win32::LaunchOutput::Pipes,
        priority: None,
    };
    let suspended = launch.start_suspended().map_err(|error| format!("cannot start the child: {error}"))?;
    let child = suspended
        .assign_and_resume(&job)
        .map_err(|error| format!("cannot put the child in its job: {error}"))?;
    let pid = child.pid();
    let times = gate_win32::process_times(pid)
        .map_err(|error| format!("cannot read the start of the child {pid}: {error}"))?
        .ok_or_else(|| format!("the child {pid} ended as it started"))?;
    write_file(&pid_path, &format!("{pid} {}\n", times.created))?;
    loop {
        match child.wait(WAIT_LIMIT) {
            Ok(Some(_)) => return Ok(()),
            Ok(None) => {}
            Err(error) => return Err(format!("cannot wait for the child {pid}: {error}")),
        }
    }
}

/// The `token` step: prints whether this process's token is elevated, its integrity level, whether the objects it
/// creates are owned by its user, its default DACL and how it holds the NETWORK group, one line each.
fn token(stdout: &mut impl Write) -> Result<(), String> {
    let facts = gate_win32::token_facts().map_err(|error| format!("cannot read this process's token: {error}"))?;
    let elevation = if facts.elevated { "elevated" } else { "not-elevated" };
    let owner = if facts.owner_is_user { "user" } else { "other" };
    let dacl = match &facts.default_dacl {
        None => "null".to_owned(),
        Some(grants) => grants
            .iter()
            .map(|grant| format!("{}:0x{:x}", grant.sid, grant.mask))
            .collect::<Vec<String>>()
            .join(" "),
    };
    let network = match facts.network {
        gate_win32::NetworkGroup::Absent => "absent",
        gate_win32::NetworkGroup::Enabled => "enabled",
        gate_win32::NetworkGroup::DenyOnly => "deny-only",
        gate_win32::NetworkGroup::Disabled => "disabled",
    };
    writeln!(
        stdout,
        "{elevation}\nintegrity 0x{:x}\nowner {owner}\ndacl {dacl}\nnetwork {network}",
        facts.integrity
    )
    .map_err(|error| write_failed(&error))
}

/// The `lines <n> <text>` step, or its twin `err-lines`, as `name` says: prints n lines on `out`, the i-th
/// `<text><i>` counting from 1.
fn lines<'a>(name: &str, steps: &mut impl Iterator<Item = &'a OsString>, out: &mut impl Write) -> Result<(), String> {
    let text = operand(steps, name)?;
    let count: u32 = text.parse().map_err(|_| format!("{name} takes a count, got '{text}'"))?;
    let line = operand(steps, name)?;
    for number in 1..=count {
        writeln!(out, "{line}{number}").map_err(|error| write_failed(&error))?;
    }
    Ok(())
}

/// The `pid` step: prints `pid <this process's pid>` on stdout, flushed.
fn pid(stdout: &mut impl Write) -> Result<(), String> {
    writeln!(stdout, "pid {}", std::process::id()).map_err(|error| write_failed(&error))?;
    stdout.flush().map_err(|error| write_failed(&error))
}

/// The `session <id>` step: the id of the session this process runs in, as `ProcessIdToSessionId` gives it.
fn session(stdout: &mut impl Write) -> Result<(), String> {
    let mut id = 0;
    // SAFETY: the call writes one `u32` through the pointer, which is this call's own and writable throughout.
    if unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &raw mut id) } == 0 {
        return Err(format!("cannot read this process's session: {}", io::Error::last_os_error()));
    }
    writeln!(stdout, "session {id}").map_err(|error| write_failed(&error))?;
    stdout.flush().map_err(|error| write_failed(&error))
}

/// The `priority 0x<class>` step: this process's priority class, as `GetPriorityClass` gives it.
fn priority(stdout: &mut impl Write) -> Result<(), String> {
    // SAFETY: the call takes no arguments and returns this process's pseudo-handle, which is never closed.
    let class = unsafe { GetPriorityClass(GetCurrentProcess()) };
    if class == 0 {
        return Err(format!("cannot read this process's priority class: {}", io::Error::last_os_error()));
    }
    writeln!(stdout, "priority 0x{class:x}").map_err(|error| write_failed(&error))?;
    stdout.flush().map_err(|error| write_failed(&error))
}

/// The `cwd <path>` step: this process's working folder.
fn cwd(stdout: &mut impl Write) -> Result<(), String> {
    let folder = std::env::current_dir().map_err(|error| format!("cannot read the working folder: {error}"))?;
    writeln!(stdout, "cwd {}", folder.display()).map_err(|error| write_failed(&error))?;
    stdout.flush().map_err(|error| write_failed(&error))
}

/// The `token-to <path>` step: writes the lines the `token` step prints to the file at the path, its folders made when
/// missing, so a stand-in the box starts can be checked for its token.
fn token_to(path: &str) -> Result<(), String> {
    let mut lines = Vec::new();
    token(&mut lines)?;
    let text = String::from_utf8(lines).map_err(|error| format!("the token facts are not UTF-8: {error}"))?;
    write_file(path, &text)
}

/// Prints a numbered line about every [`CHATTER_STEP`], flushing each, until the file at `path` exists: the log a case's
/// command keeps growing, so the watch it runs under sees progress and its stall clock cannot run.
fn chatter_until(path: &str, stdout: &mut impl Write) -> Result<(), String> {
    let mut line: u64 = 0;
    loop {
        line += 1;
        writeln!(stdout, "chatter {line}").map_err(|error| write_failed(&error))?;
        stdout.flush().map_err(|error| write_failed(&error))?;
        thread::sleep(CHATTER_STEP);
        match Path::new(path).try_exists() {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(error) => return Err(format!("cannot check {path}: {error}")),
        }
    }
}

/// Starts `fake-tool wait <path>` with this process's handles, and does not wait for it; its pid.
fn spawn_wait(path: &str) -> Result<u32, String> {
    let me = std::env::current_exe().map_err(|error| format!("cannot find this program: {error}"))?;
    Command::new(me)
        .arg("wait")
        .arg(path)
        .spawn()
        .map(|helper| helper.id())
        .map_err(|error| format!("cannot start the waiting helper: {error}"))
}

/// The `run-each <n>` step: runs this program with no steps n times, one after another, each waited for, so the job a
/// case's command runs in has held many short processes.
fn run_each(text: &str) -> Result<(), String> {
    let count: u32 = text.parse().map_err(|_| format!("run-each takes a count, got '{text}'"))?;
    let me = std::env::current_exe().map_err(|error| format!("cannot find this program: {error}"))?;
    for _ in 0..count {
        let status = Command::new(&me)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|error| format!("cannot run {}: {error}", me.display()))?;
        if !status.success() {
            return Err(format!("a run of {} ended with {status}", me.display()));
        }
    }
    Ok(())
}

/// The `spawn-pid` step: starts the program it names with the words after it and this process's handles, writes its pid
/// to the file it names, prints `spawned <its pid>`, then holds the program's handle until the release file comes. The
/// program's parent is this process until then, so its pid cannot be taken by another process before a case opens it.
/// The step is `name`; as `spawn-pid-err`, its first operand is a path where the program's stderr goes, to a file
/// created there, so a case can read what the program says on it while it runs, after this process's own stderr is gone.
fn spawn_pid<'a>(name: &str, steps: &mut impl Iterator<Item = &'a OsString>, stdout: &mut impl Write) -> Result<(), String> {
    let err_path = if name == "spawn-pid-err" { Some(operand(steps, name)?) } else { None };
    let pid_path = operand(steps, name)?;
    let release = operand(steps, name)?;
    let program = operand(steps, name)?;
    let words: Vec<OsString> = steps.by_ref().cloned().collect();
    let mut command = Command::new(program.as_str());
    command.args(&words);
    if let Some(err_path) = &err_path {
        let file = std::fs::File::create(err_path).map_err(|error| format!("cannot create {err_path}: {error}"))?;
        command.stderr(file);
    }
    let child = command.spawn().map_err(|error| format!("cannot start {program}: {error}"))?;
    let pid = child.id();
    write_whole(&pid_path, &pid.to_string())?;
    writeln!(stdout, "spawned {pid}").map_err(|error| write_failed(&error))?;
    stdout.flush().map_err(|error| write_failed(&error))?;
    if !wait_for(&release)? {
        return Err(format!("the release file {release} did not appear within {} s", WAIT_LIMIT.as_secs()));
    }
    Ok(())
}

/// Runs `fake-tool spawn-wait <path>` with this process's handles and waits for it to end, which it does as soon as
/// its helper is started, so that helper outlives its parent.
fn spawn_orphan(path: &str) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|error| format!("cannot find this program: {error}"))?;
    let status = Command::new(me)
        .arg("spawn-wait")
        .arg(path)
        .status()
        .map_err(|error| format!("cannot start the orphaning helper: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("the orphaning helper ended with {status}"))
    }
}

/// The `orphan-run <program> [words]` step: starts the program with those words and no standard handles, prints
/// `spawned <its pid>` and ends without waiting for it, so the program's parent is gone once this process exits.
fn orphan_run<'a>(steps: &mut impl Iterator<Item = &'a OsString>, stdout: &mut impl Write) -> Result<(), String> {
    let program = operand(steps, "orphan-run")?;
    let words: Vec<OsString> = steps.by_ref().cloned().collect();
    let pid = Command::new(program.as_str())
        .args(&words)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|child| child.id())
        .map_err(|error| format!("cannot start {program}: {error}"))?;
    writeln!(stdout, "spawned {pid}").map_err(|error| write_failed(&error))?;
    stdout.flush().map_err(|error| write_failed(&error))
}

/// Adds the line `run` to the file at `path`, creating it when missing.
fn mark(path: &str) -> Result<(), String> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(b"run\n"))
        .map_err(|error| format!("cannot mark {path}: {error}"))
}

/// Makes the folders above the file at `path` that are missing.
fn make_folders(path: &str) -> Result<(), String> {
    match Path::new(path).parent() {
        Some(folder) if !folder.as_os_str().is_empty() => {
            std::fs::create_dir_all(folder).map_err(|error| format!("cannot make the folders of {path}: {error}"))
        }
        _ => Ok(()),
    }
}

/// The `rewrite` step: writes `text` as the whole of the file `path` again and again, holding it [`REWRITE_STEP`] each
/// time ([`written_held`]), until the process is ended; else why a write failed.
fn rewrite(path: &str, text: &str) -> Result<(), String> {
    make_folders(path)?;
    loop {
        let held = written_held(path, text)?;
        thread::sleep(REWRITE_STEP);
        drop(held);
    }
}

/// Writes `text` as the whole of the file `path` and returns it still open, shared for reading alone, so no other
/// process may delete it while it is held.
fn written_held(path: &str, text: &str) -> Result<std::fs::File, String> {
    use std::os::windows::fs::OpenOptionsExt as _;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(|error| format!("cannot write {path}: {error}"))?;
    file.write_all(text.as_bytes()).map_err(|error| format!("cannot write {path}: {error}"))?;
    Ok(file)
}

/// Writes `text` to the file at `path`, replacing it, its folders made when missing.
fn write_file(path: &str, text: &str) -> Result<(), String> {
    make_folders(path)?;
    std::fs::write(path, text).map_err(|error| format!("cannot write {path}: {error}"))
}

/// Writes `text` to the file at `path`, replacing it, its folders made when missing, through a file beside it moved over
/// it, so a case that waits for the path to exist never reads it empty or half written.
fn write_whole(path: &str, text: &str) -> Result<(), String> {
    let staged = format!("{path}.staged");
    write_file(&staged, text)?;
    std::fs::rename(&staged, path).map_err(|error| format!("cannot move {staged} over {path}: {error}"))
}

/// Writes a file of `size` bytes, each `x`, at `path`, its folders made when missing, copied through a fixed buffer so
/// the file's size never sits in memory.
fn fill(path: &str, size: u64) -> Result<(), String> {
    make_folders(path)?;
    let failed = |error: io::Error| format!("cannot fill {path}: {error}");
    let mut file = std::fs::File::create(path).map_err(failed)?;
    let copied = io::copy(&mut io::repeat(b'x').take(size), &mut file).map_err(failed)?;
    if copied == size {
        Ok(())
    } else {
        Err(format!("cannot fill {path}: {copied} of {size} bytes were written"))
    }
}

/// The `noise <path> <bytes>` step: writes a file of that many bytes that no compression shrinks at the path, its
/// folders made when missing, the output of a splitmix64 generator of a fixed seed, so every run writes the same bytes.
fn noise<'a>(steps: &mut impl Iterator<Item = &'a OsString>) -> Result<(), String> {
    let path = operand(steps, "noise")?;
    let text = operand(steps, "noise")?;
    let size: u64 = text.parse().map_err(|_| format!("noise takes a byte count, got '{text}'"))?;
    make_folders(&path)?;
    let failed = |error: io::Error| format!("cannot write noise to {path}: {error}");
    let mut file = io::BufWriter::new(std::fs::File::create(&path).map_err(failed)?);
    let mut state: u64 = 0x5EED;
    let mut left = size;
    while left > 0 {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut word = state;
        word = (word ^ (word >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        word = (word ^ (word >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        word ^= word >> 31;
        let bytes = word.to_le_bytes();
        let step = left.min(8);
        let take = usize::try_from(step).map_err(|error| format!("cannot write noise to {path}: {error}"))?;
        file.write_all(&bytes[..take]).map_err(failed)?;
        left -= step;
    }
    file.flush().map_err(failed)
}

/// The standard handles `ctrl-c-console` puts back after it leaves the console it joined.
const STD_HANDLES: [STD_HANDLE; 3] = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];

/// The `ignore-ctrl-c` step: makes this process ignore a Ctrl+C and goes on to its next step, so a command it runs is
/// still there when the gate stops watching it.
fn ignore_ctrl_c() -> Result<(), String> {
    // SAFETY: null with 1 sets this process's ignore flag, which the call accepts.
    if unsafe { SetConsoleCtrlHandler(None, 1) } == 0 {
        return Err(format!("cannot make this process ignore a Ctrl+C: {}", io::Error::last_os_error()));
    }
    Ok(())
}

/// Leaves this process's console; its standard handles, the pipes it was given, stay as they are.
fn free_console() -> Result<(), String> {
    // SAFETY: the call takes no pointers.
    if unsafe { FreeConsole() } == 0 {
        return Err(format!("cannot leave the console: {}", io::Error::last_os_error()));
    }
    Ok(())
}

/// The `ctrl-c-console <pid>` step: leaves this process's console, joins the console the process `pid` is on, makes this
/// process ignore a Ctrl+C, raises one on that console and leaves it again, so a case can send a Ctrl+C to a console it
/// does not own. Whether every call worked; the first that did not says on stderr which one it was, and the run ends 1.
fn ctrl_c_console(pid: &str) -> Result<bool, String> {
    let pid: u32 = pid.parse().map_err(|_| format!("ctrl-c-console takes a pid, got '{pid}'"))?;
    // The standard handles are put back once this process has left every console, so a failure line reaches the pipe
    // the case gave it.
    // SAFETY: the calls take no pointer of this process's.
    let saved = STD_HANDLES.map(|id| unsafe { GetStdHandle(id) });
    // SAFETY: the console calls take no pointers, and the console the process `pid` is on stays up while this process
    // is attached to it. A first `FreeConsole` that fails because there is no console to leave counts as worked, which
    // is what it was for.
    let mut failure = unsafe {
        let left = FreeConsole();
        let left_error = io::Error::last_os_error();
        if left == 0 && left_error.raw_os_error() != Some(ERROR_INVALID_PARAMETER.cast_signed()) {
            Some(("FreeConsole", left_error))
        } else if AttachConsole(pid) == 0 {
            Some(("AttachConsole", io::Error::last_os_error()))
        } else if SetConsoleCtrlHandler(None, 1) == 0 {
            Some(("SetConsoleCtrlHandler", io::Error::last_os_error()))
        } else if GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) == 0 {
            Some(("GenerateConsoleCtrlEvent", io::Error::last_os_error()))
        } else if FreeConsole() == 0 {
            Some(("FreeConsole", io::Error::last_os_error()))
        } else {
            None
        }
    };
    for (id, handle) in STD_HANDLES.iter().zip(saved) {
        // SAFETY: `handle` was this process's standard handle, which leaving and joining a console do not close.
        if unsafe { SetStdHandle(*id, handle) } == 0 && failure.is_none() {
            failure = Some(("SetStdHandle", io::Error::last_os_error()));
        }
    }
    let Some((call, error)) = failure else {
        return Ok(true);
    };
    writeln!(io::stderr().lock(), "fake-tool: ctrl-c-console: {call} failed: {error}").map_err(|error| write_failed(&error))?;
    Ok(false)
}

/// The `--version` step: adds the line `run` to the file `ran` beside this program's own file, runs the steps of the
/// file `version-steps.txt` beside it when there is one, then prints the first line of the file `version.txt` beside it,
/// and nothing when there is no `version.txt`, so a copy named `Godot_console.exe` answers a probe as a Godot install of
/// the version a case chose does, when the case's steps let it.
fn version_beside(stdout: &mut impl Write) -> Result<(), String> {
    let folder = own_folder()?;
    mark(&folder.join("ran").to_string_lossy())?;
    version_steps(&folder)?;
    let version = folder.join("version.txt");
    let text = match std::fs::read_to_string(&version) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("cannot read {}: {error}", version.display())),
    };
    if let Some(line) = text.lines().next() {
        writeln!(stdout, "{line}").map_err(|error| write_failed(&error))?;
    }
    Ok(())
}

/// Runs the steps of the file `version-steps.txt` in `folder`, one step or operand a line; no file runs no step.
fn version_steps(folder: &Path) -> Result<(), String> {
    let file = folder.join("version-steps.txt");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("cannot read {}: {error}", file.display())),
    };
    let steps: Vec<OsString> = text.lines().map(OsString::from).collect();
    match run(&steps)? {
        0 => Ok(()),
        status => Err(format!("the steps of {} ended with status {status}", file.display())),
    }
}

/// The file beside this program that `hook-impl` adds a line to each time a commit's hooks run it here.
const LOCAL_HOOKS_RAN: &str = "local-hooks.ran";

/// The `--hook-stage <stage>` step of a copy named `prek.exe` run as `prek run --hook-stage <stage>`: runs the steps of
/// the file `hook-steps.txt` beside this program, one step or operand a line, and ends with their status; no file runs
/// no step.
fn hook_steps<'a>(steps: &mut impl Iterator<Item = &'a OsString>, stdout: &mut impl Write) -> Result<i32, String> {
    operand(steps, "--hook-stage")?;
    stdout.flush().map_err(|error| write_failed(&error))?;
    let file = own_folder()?.join("hook-steps.txt");
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(format!("cannot read {}: {error}", file.display())),
    };
    let steps: Vec<OsString> = text.lines().map(OsString::from).collect();
    run(&steps)
}

/// This program's own folder, or why it has none.
fn own_folder() -> Result<PathBuf, String> {
    let program = std::env::current_exe().map_err(|error| format!("cannot find this program: {error}"))?;
    program
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| format!("{} has no folder", program.display()))
}

/// The value of the variable `name`, or the line saying it is not set.
fn variable(name: &str) -> String {
    std::env::var_os(name).map_or_else(|| format!("fake-tool: {name} is not set"), |value| value.to_string_lossy().into_owned())
}

/// The step `step`, one of `env-file <name>`, `env-file-moved <name>` and `env-file-null <name>`: prints what it read,
/// then a line end; the status the run ends with when the step gave up, `None` to go on.
fn env_file_step<'a>(step: &str, steps: &mut impl Iterator<Item = &'a OsString>, stdout: &mut impl Write) -> Result<Option<i32>, String> {
    let name = operand(steps, step)?;
    let (line, status) = match step {
        "env-file-moved" => env_file_until(&name, Until::Moved),
        "env-file-null" => env_file_until(&name, Until::Null),
        _ => env_file_until(&name, Until::Read),
    };
    writeln!(stdout, "{line}").map_err(|error| write_failed(&error))?;
    Ok(status)
}

/// What one read of the file a variable names found.
enum EnvFile {
    /// The file's text.
    Text(String),
    /// What `env-file` prints in place of a text: the variable unset, or the file missing.
    Absent(String),
    /// The read was refused for a moment, as a read meeting the file's replacement can be (a sharing violation, or
    /// access denied while the old file is going): the line said if it lasts.
    Refused(String),
    /// The read failed otherwise: the line said at once.
    Failed(String),
}

/// `ERROR_ACCESS_DENIED` and `ERROR_SHARING_VIOLATION`, the refusals a read meeting the file's replacement can get.
const TRANSIENT_READ_ERRORS: [i32; 2] = [5, 32];

/// One read of the file the variable `name` names.
fn env_file(name: &str) -> EnvFile {
    let Some(path) = std::env::var_os(name) else {
        return EnvFile::Absent(format!("env-file: {name} unset"));
    };
    let path = PathBuf::from(path);
    match std::fs::read_to_string(&path) {
        Ok(text) => EnvFile::Text(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => EnvFile::Absent(format!("env-file: {} missing", path.display())),
        Err(error) => {
            let line = format!("env-file: cannot read {}: {error}", path.display());
            if error.raw_os_error().is_some_and(|code| TRANSIENT_READ_ERRORS.contains(&code)) {
                EnvFile::Refused(line)
            } else {
                EnvFile::Failed(line)
            }
        }
    }
}

/// How long the `env-file` steps sleep between two reads.
const ENV_FILE_STEP: Duration = Duration::from_millis(50);
/// How many times `env-file` reads again a read refused for a moment.
const ENV_FILE_RETRIES: u32 = 20;
/// How long `env-file-moved` and `env-file-null` read before they give up: a hang guard below the suite's own
/// (600 s), so a reading that never comes fails its case with the step's own line.
const READ_WAIT_LIMIT: Duration = Duration::from_secs(300);

/// What an `env-file` step reads until.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Until {
    /// One read (`env-file`), a refused one read again up to [`ENV_FILE_RETRIES`] times.
    Read,
    /// A text no longer holding `"adjusted_s":0.0` (`env-file-moved`), within [`READ_WAIT_LIMIT`].
    Moved,
    /// A text holding `"adjusted_s":null` (`env-file-null`), within [`READ_WAIT_LIMIT`].
    Null,
}

/// Reads the file the variable `name` names every [`ENV_FILE_STEP`] until `until` holds: the line to print, and the
/// status the run ends with when the step gave up. An unset variable or a missing file is said at once, as is a read
/// that failed but for a refusal ([`EnvFile::Refused`]), which is read again until the step's bound and then said with
/// status 2. Past [`READ_WAIT_LIMIT`], `env-file-moved` says `env-file-moved: <path> never moved` and `env-file-null` says
/// `env-file-null: <path> never read null`, status 1. The bounds are hang guards, not timings.
fn env_file_until(name: &str, until: Until) -> (String, Option<i32>) {
    let began = Instant::now();
    let mut reads = 0;
    loop {
        reads += 1;
        let out_of_time = match until {
            Until::Read => reads > ENV_FILE_RETRIES,
            Until::Moved | Until::Null => began.elapsed() >= READ_WAIT_LIMIT,
        };
        match env_file(name) {
            EnvFile::Absent(line) => return (line, None),
            EnvFile::Failed(line) => return (line, Some(2)),
            EnvFile::Refused(line) if out_of_time => return (line, Some(2)),
            EnvFile::Text(text) => {
                // The waiting steps: whether the text is the one waited for, and the step's give-up line's words.
                let (done, step, missed) = match until {
                    Until::Read => return (text, None),
                    Until::Moved => (!text.contains(r#""adjusted_s":0.0"#), "env-file-moved", "never moved"),
                    Until::Null => (text.contains(r#""adjusted_s":null"#), "env-file-null", "never read null"),
                };
                if done {
                    return (text, None);
                }
                if out_of_time {
                    return (format!("{step}: {} {missed}", variable(name)), Some(1));
                }
            }
            EnvFile::Refused(_) => {}
        }
        thread::sleep(ENV_FILE_STEP);
    }
}

/// The `bytes <hex>` step: writes the bytes the hex digits spell to stdout as they are, with no line feed added.
fn bytes(text: &str, stdout: &mut impl Write) -> Result<(), String> {
    stdout.write_all(&decode_hex(text)?).map_err(|error| write_failed(&error))
}

/// The bytes two hex digits each spell.
fn decode_hex(text: &str) -> Result<Vec<u8>, String> {
    if !text.len().is_multiple_of(2) {
        return Err(format!("bytes takes pairs of hex digits, got '{text}'"));
    }
    (0..text.len())
        .step_by(2)
        .map(|at| {
            text.get(at..at + 2)
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
                .ok_or_else(|| format!("bytes takes pairs of hex digits, got '{text}'"))
        })
        .collect()
}

fn write_failed(error: &io::Error) -> String {
    format!("cannot write: {error}")
}

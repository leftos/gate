//! The Unix gate box: the builder side of a routed run on a macOS builder, `gate-box box <verb> --stdin`, saying the
//! lines and statuses a Windows box's `gate box` says, so the PC's remote client reads both alike. The request is read
//! as the Windows box reads it and parsed by `gate-wire` under [`gate_wire::PathForm::Unix`].
//!
//! The modules that read no operating system state (the request, the CLI words, the lines, the console and the readers
//! that forward a program's output) build on every target, so their tests run on Windows too; the verbs and the
//! process helpers are Unix only.

pub mod cli;
pub mod console;
pub mod cpu;
pub mod cross;
pub mod forward;
pub mod heartbeat;
pub mod lines;
/// The load windows of a critical run.
#[cfg(unix)]
mod load;
pub mod packages;
pub mod request;

#[cfg(unix)]
pub mod back;
#[cfg(unix)]
pub mod beneath;
#[cfg(unix)]
pub mod boot;
#[cfg(unix)]
pub mod command;
#[cfg(unix)]
mod drain;
#[cfg(unix)]
pub mod files;
#[cfg(unix)]
pub mod git;
#[cfg(unix)]
pub mod inputs;
#[cfg(unix)]
pub mod lfs;
#[cfg(unix)]
pub mod outputs;
#[cfg(unix)]
mod pid_info;
#[cfg(unix)]
pub mod preflight;
#[cfg(unix)]
pub mod probe;
#[cfg(unix)]
pub mod process;
#[cfg(unix)]
pub mod process_lines;
#[cfg(unix)]
mod process_scan;
#[cfg(unix)]
pub mod prune;
#[cfg(unix)]
pub mod run;
#[cfg(unix)]
mod run_lock;
#[cfg(unix)]
mod slots;
#[cfg(unix)]
pub mod stop;
#[cfg(unix)]
mod tools;

//! The remote client: its snapshot, through `--test-remote-snapshot`, a routed run that stops once it has made the
//! snapshot and bridge commits of its worktree, a real git repository in the case folder, and says them; and the whole
//! client, through `--test-remote-transport local:<folder>`, whose builder is `gate box` run here on a builder root in
//! the case folder, each ssh call made through the `fake-ssh` stand-in (`--test-remote-ssh`) that a steps file drives.

mod builder_only;
mod calls;
mod channel;
mod client;
mod commit_stage;
mod cut_runs;
mod desktop;
mod drain;
mod engine_pins;
mod failure_outputs;
mod faults;
mod git_launcher;
mod godot;
mod handover;
mod history;
mod install_guards;
mod installed_files;
mod installs;
mod key_wait;
mod lanes;
mod lost;
mod manifest;
mod newer_outputs;
mod nothing_back;
mod only_reports;
mod outputs_fixtures;
mod pairs;
mod pull;
mod refused_requests;
mod repo;
mod restore_here;
mod routed_run;
mod runs;
mod sdk_parity;
mod sent_build;
mod snapshot;
mod stalls;
mod sweep;
mod sync_back;
mod timing;
mod toolchain;
mod toolchains;
mod transfers;

use crate::support::write_remote_json;
use client::{BIN, BUSY_LINE, PC_SDKS_ANSWERING, finish_with_pid, outputs_case, outputs_from, own, pending_marker, plant_outputs_from};
pub(crate) use client::{CLIENT_IGNORED, GIT_HANG_GUARDS, Tuned, client_case, client_gate, client_gate_tuned, dotnet_gate, fallbacks, key_of};
pub(crate) use faults::{MARKED_BEFORE_THE_KILL_GUARD, work_folder};
use gate_router::DROPPED_NO_BUILD_LINE;
use outputs_fixtures::{
    COMPILING_DOTNET, NO_BUILD_RELEASE_TEST, build_not_sent, built_here_record, data_glob_case, dotnet_here, two_projects_case, worktree_text,
    wrapped_dotnet,
};
pub(crate) use outputs_fixtures::{SENT_TEST, sent_build_case};
pub(crate) use repo::{HOST, write};
use runs::{KEY_WAITING_UNCLAIMED, PATIENT, base_key, git_starts, held_run, last_request, park_reached, taken_key, worktree_waiting};
pub(crate) use runs::{
    PREK_SHIM, STAGE_COMMIT, builder_drain, drain_entries, hold_box_lock, open_to_another_account, pair_case, sibling_repository, stage_case,
    stage_gate, trying_the_folder_once,
};
pub(crate) use toolchains::{fake_unreal_install, godot_csproj, godot_root, no_pin_warning};

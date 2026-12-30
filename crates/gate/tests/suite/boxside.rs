//! The hidden `gate box`, run as the builder runs it over ssh: no `--state-dir`, every path in the base64 JSON payload,
//! all of them under the case's folder. git must be on PATH; a case about dotnet sets the gate's PATH itself.

mod bun_npm;
mod calls;
mod ceiling;
mod channel_check;
mod channel_pc;
mod checkout;
mod clear;
mod desktop;
mod drain;
mod engine_fixtures;
mod fixtures;
mod git_bounds;
mod git_stops;
mod inflight;
mod inner_gate;
mod inputs;
mod launch_stop;
mod lfs;
mod load;
mod msys_keeper;
mod output_job;
mod outputs;
mod pair;
mod pair_back;
mod pnpm;
mod pre_restore;
mod preflight_engines;
mod preflight_lines;
mod preflight_needs;
mod preflight_root;
mod preflight_state;
mod preflight_trees;
mod protocol;
mod prune;
mod recorded;
mod register;
mod run_engines;
mod run_env;
mod slots;
mod stage;
mod stubs;
mod tool_restore;
mod tools;
mod volume;
mod warm;
mod work_lock;

use calls::{
    BOX_USAGE, BoxCall, Folders, ReadBack, bare_box_call, bare_box_command, box_call, ended_within, gate_box, git, git_folder, lines, passed,
    path_for_run, payload,
};
use engine_fixtures::{
    ENGINE_ENV_NAME, STALE_ENGINE_ENV, STALE_UE_ROOT, engine_env, fake_godot, fake_unreal, godot_root, path_godot, run_box_with_engine_env,
    run_box_with_godot, run_box_with_unreal, unreal_root,
};
use fixtures::{
    BARE_BEAT, ENDLESS, NO_LOCK_WAIT, PAIR_KEY, PARKED_GIT_GUARD, QUIET_CLIENT_GONE_GUARD, TOOLS_MANIFEST, TOOLS_MANIFEST_HASH, TOOLS_MANIFEST_PATH,
    WAITING_FOR_K, adjusted_pattern, adjusted_seconds, after_checkout, after_checkout_start, back_none_said, beating_call, counter_lines, field,
    has_ref, held_restore, held_work_lock, hold_lock, icacls, let_go, lines_starting, marks, pair_payload, pair_snapshot, pair_tree,
    peak_commit_said, peak_left_out, refused_line, renamed, restore_lines, run_box, run_box_with_env, run_box_with_path, run_box_with_seams,
    said_starting, sibling_bare, snapshot, start_box_with_path, started_line, status_said, stopped_line_for, stub_dotnet, stub_dotnet_running,
    stub_dotnet_words, stub_dotnet_words_doing, wait_until_gone,
};
use stubs::{
    BUN_LOCKFILE, BUN_LOCKFILE_PATH, Does, GIT_BIN_STAND_IN, IN_BOX_LINE, NODE_MODULES_IGNORED, NPM_LOCKFILE, NPM_LOCKFILE_PATH, PNPM_LOCKFILE,
    PNPM_LOCKFILE_PATH, assert_took_no_slot, bun_install_call, command_call, inner_gate, install_call, installs, npm_install_call, owned, parked_pid,
    path_for_bun, path_for_npm, path_for_pnpm, pnpm_box, pnpm_calls, run_box_with_git_bin, stub_bun, stub_git_doing, stub_npm, stub_pnpm,
};

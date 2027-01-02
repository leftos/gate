//! Which heavy commands run on the builder, over strings: the routing file `remote.json` ([`Config`]), PowerShell's
//! `-like` wildcard match its patterns use ([`Pattern`]), the in-worktree path rewrite ([`rewrite_words`]), the
//! builder's work-folder key ([`work_folder_key`]) and the decision itself ([`decide`]), which sends a first word naming
//! a program by a path outside the worktree as the program's name, drops `--no-build` from a dotnet command's words for
//! the builder and turns a bare first word naming a file of the gate's folder into `./name`, never a word it sent as a
//! program's name, and the builder warm-up's file, hash, judge and texts ([`warm`]), with the TOML key spelling and
//! parse failure text its readers share with the gate ([`spelled`], [`parse_failure`]), and the repo's desktop
//! declaration ([`desktop`]). It holds too the caller's
//! environment a routed run does not send ([`dropped_env`]) and the repo's declaration of the prefixes its commands
//! read ([`env`]), of the commands that stay on this PC ([`local`]), of the paths whose change keeps a run off a
//! macOS builder ([`windows`]) of the folders the box's clear after an interrupted command spares ([`spare`]) and of the
//! input globs a routed run sends and the patterns that route it ([`routing_file`]), with the text of that
//! file made from what the PC has for the repo ([`move_lists`]), or with one list of it edited ([`edit_own_list`]).
//! The order a run tries the builders able to run it in is a builder with room first, then the earliest expected finish ([`balance`]).
//!
//! The crate is pure: it reads no file, runs no git or other process and reads no environment or clock. The decision
//! asks the caller for each fact it needs through [`Facts`], and only at the rule that needs it, so it builds and tests
//! everywhere.

pub mod balance;
mod config;
mod decide;
pub mod desktop;
mod edit;
pub mod env;
mod escape;
mod godot;
mod governed;
mod key;
mod like;
mod list;
pub mod local;
mod rewrite;
mod routing_edit;
pub mod routing_file;
mod routing_move;
pub mod spare;
pub mod warm;
mod watch;
pub mod windows;

pub use config::{
    Builder, BuilderOs, CARGO_OUTPUTS, Config, ConfigProblem, DEFAULT_OUTPUTS, InstalledLayout, UserTool, UserToolKind, builder_id, ignored_line,
    is_home_folder, is_unix_root, is_usable_host,
};
pub use decide::{
    BuildSettings, BuildTarget, BuilderWords, CARRIED_INPUT, CONFIGURATION_ELEMENTS, CarriedSibling, CrossBlocked, CrossBuild, CrossTarget,
    DECLARED_NO_OUTPUTS_LINE, DECLARED_ONLY_REPORTS_LINE, DEFAULT_CONFIGURATION, DROPPED_NO_BUILD_LINE, DROPPED_UNSENT_LINE, Declared, DotnetTarget,
    ElsewhereRead, Facts, FolderId, FolderSends, GATE_FOLDER_MARK, GitignoredInput, Inputs, LaterCandidate, LocalReason, NO_OUTPUTS_LINE, Nested,
    OUTPUT_PROPERTIES, OtherTree, PAIR_CAPS, PROJECT_EXTENSIONS, PinRefusal, Place, RemoteRun, Route, SendPlan, SiblingFolder, Slot, Target,
    TreePath, UsedTool, build_settings, builder_words, builds_in_place, decide, dotnet_builds, dotnet_takes_solution, dotnet_target, is_cargo,
    is_dotnet, is_input_file, is_prek_naming_files, is_project_or_solution, kept_here, later_run, later_stage_run, named_tree_paths,
    names_bin_folder, names_git_or_prek, names_program, pattern_and_list_for, pattern_for, positional_target, pre_restore_words, sdk_build_target,
    sibling_root, stays_local, target, without_no_build, without_no_restore,
};
pub use edit::{BUILDER_SECTIONS, EDIT_SECTIONS, Edit, EditRefusal, EditVerb, Edited, edit_remote_json, remove_repo_lists};
pub use escape::{escaped, is_reordering_mark};
pub use godot::{GodotAhead, GodotRun, godot_run, is_godot_build, misses_godot_s_build};
pub use governed::config_at;
pub use key::{MOST_LANES, is_layout_char, is_layout_name, lane_key, repo_name, work_folder_key};
pub use like::{InvalidPattern, Pattern};
pub use rewrite::{RewritePlace, Rewritten, SiblingRoot, rewrite_words};
pub use routing_edit::{ListEdit, edit_own_list};
pub use routing_move::{ListKey, MoveRefusal, Moved, MovedKey, MovedValue, move_lists, remote_keys};
pub use warm::{parse_failure, spelled};
pub use watch::{dropped_env, dropped_env_line};

//! The black-box suite: drives the built `gate` through its command line and reads only what it writes.

#![expect(clippy::expect_used, reason = "a case that cannot start its program or read its output must fail loudly")]
#![expect(
    clippy::disallowed_methods,
    reason = "a case starts the built gate and its helpers directly, holding no launch's handles"
)]

mod boxside;
mod burn;
mod ceiling;
mod check;
mod checkout;
mod cli;
mod compat;
mod cores;
mod critical;
mod critical_builder;
mod csharp_format;
mod cutover;
mod declared_outputs;
mod desktop_hold;
mod diagnostics;
mod drain;
mod durations;
mod git_repo;
mod harness;
mod hold;
mod image;
mod install;
mod interrupt;
mod journal;
mod launch;
mod launcher;
mod local_build_record;
mod nesting;
mod orphan;
mod pause;
mod prune;
mod push;
mod remote_client;
mod remote_cmd;
mod remote_file;
mod remote_finish;
mod remote_inputs;
mod remote_lfs;
mod remote_move;
mod request;
mod routing;
mod shared_line;
mod slots;
mod ssh_guard;
mod stall;
mod stop_tree;
mod store_files;
mod support;
mod syncback_conversions;
mod syncback_quarantine;
mod warm;

//! The router's rules over strings: the routing file, the `-like` matcher, the path rewrite, the work-folder key and
//! the routing decision.

#![expect(clippy::expect_used, reason = "a fixture that does not parse must fail the test loudly")]

mod config;
mod decide;
mod declared_patterns;
mod edit;
mod godot;
mod key;
mod like;
mod pass_order;
mod pre_restore;
mod rewrite;
mod routing_edit;
mod routing_file;
mod routing_finish;
mod routing_move;
mod spare;
mod support;
mod trial;
mod warm;
mod watch;

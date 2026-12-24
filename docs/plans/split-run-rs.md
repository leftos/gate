# Splitting the three run.rs files (GATE-1267)

A pure move into submodules by responsibility: no behaviour change, no assertion edited, no path changed for a caller outside the file. Item names and line ranges are those of aca0845d; ranges go stale with the first move, so every step moves by item name.

Three lanes with disjoint files, each on its own branch, landed whole with its docs: `crates/gate/src/run.rs` (G), `crates/gate/src/boxside/run.rs` (B) and `crates/gate-box-unix/src/run.rs` (U).

## Line counts (code / inline tests / total)

- crates/gate/src/run.rs: about 7,315 / 2,298 (tests from line 7316) / 9,613.
- crates/gate-box-unix/src/run.rs: about 2,944 / 4,753 (from 2945) / 7,697.
- crates/gate/src/boxside/run.rs: about 4,699 / 752 (from 4700) / 5,451.
- The issue's figures (9,446 and 7,088) are older.

Module line counts below are by line ranges at the base commit, approximate (imports and new headers not counted). Ranges go stale after the first move: move by item name.

## Rules of the move (Rust privacy)

- A child module sees every private item and field of its parent `run`. So the `Run` struct, shared consts and shared helpers left in run.rs need no visibility change.
- An item, method or struct FIELD moved into a child and used by the parent or a sibling needs `pub(super)`. Private trait items need nothing.
- gate: names used outside run keep their path with `pub(crate) use` in run.rs: `Written`, `find_program`, `written`, `resolved`, `is_within` (program), `Taker` (take), `end_leftovers` (ending). `run`, `CONTROL_C_EXIT`, `ERROR_FILE_NOT_FOUND` stay.
- boxside: an item that is `pub(super)` today is visible to all of `boxside`. Moved into run/x.rs it must be `pub(in crate::boxside)` and re-exported with `pub(super) use`. Plain `pub(super)` there compiles only for uses inside run.
- unix: lib.rs has `pub mod run`, so `pub` items are re-exported with `pub use`, `pub(crate)` items with `pub(crate) use`.
- Tests import with `use super::X`. Point those `use` lines at the new module (or add the re-export in run.rs, under `#[cfg(test)]` when only tests use it, else clippy -D warnings fails on the non-test build).
- A child must not be named like a module run.rs already imports. gate: no `slots`, `route`, `remote`, `watch`, `restore`, `no_build`, `environment`, `journal`. unix: no `back`, `command`, `inputs`, `lfs`, `outputs`, `process`, `slots`, `stop`, `tools`, `files`, `git`. boxside: no `slots`, `tools`, `probe`, `stop`, `stamping`.

## A. crates/gate/src/run.rs

### Proposed modules, in move order (safest first)

0. Tests to files, ids unchanged: run/tests.rs (about 1,060), run/tests/waits.rs (about 746, keeps its `#[cfg(feature = "test-seams")]`), run/end_tests.rs (422), run/nothing_back_tests.rs (63). run.rs keeps `#[cfg(test)] mod x;`. Move each `#[expect]` with its `mod` line. No visibility change.
1. prune_sweep, 2. handover, 3. ending, 4. program, 5. report, 6. no_build_record, 7. restore_hints, 8. builder_wait, 9. key_wait, 10. take, 11. commit_stage, 12. launching, 13. routing, 14. remote_call.

Resulting sizes: run.rs (stays) 784, run/prune_sweep.rs 99, run/handover.rs 61, run/ending.rs 464, run/program.rs 428, run/report.rs 321, run/no_build_record.rs 568, run/restore_hints.rs 348, run/builder_wait.rs 569, run/key_wait.rs 873, run/take.rs 400, run/commit_stage.rs 243, run/launching.rs 463, run/routing.rs 556, run/remote_call.rs 1106

#### run.rs (stays) (784 lines)

- Owns: entry `run`, the `Run` struct, the lifecycle spine (`after_through`, `through`, `here`, `release`, `let_go`, `after_panic`, `gate_failed`), shared constants and small structs.
- Ranges: 1-313, 475-491, 953-1100, 1202-1222, 2242-2246, 2382-2425, 2543-2575, 2838-2925, 5394-5408, 5507-5554, 5962-5982, 6577-6595, 6764-6770, 7311-7315
- Items: GATE_FAILED 89-90, NO_REASON_GIVEN 91-92, LOG_FAILURE 93-94, COMMIT_UNCHECKED 95-97, NOT_STARTED 98-99, STOPPED 100-101, CONTROL_C_EXIT 102-103, ERROR_FILE_NOT_FOUND 104-105, STOP_WAIT 106-107, CONSOLE_HOST_IMAGE 108-109, END_PASSES 110-112, HINT_MIN_WALL 113-114, KEY_WAIT 115-119, HOLDER_GRACE 120-121, BRIEF_KEY_WAIT 122-124, KeyTake 126-135, Untaken 137-145, why 148-155, run 158-273, after_through 276-303, BuilderCall 306-313
  host 476-490, Run 953-1064, RoutedBuild 1066-1073, Said 1075-1079, say 1081-1089, Streams 1091-1096, say_expected 1202-1211, say_ceiling 1213-1222, Pass 2382-2389, Passing 2391-2398, Timing 2400-2411, Outcome 2413-2418, Ended 2420-2424, ended_at_route 2543-2559, finish_log 2561-2566, prepare_log 2568-2574, through 2838-2879, here 2881-2925, after_panic 5394-5408, release 5507-5537, let_go 5539-5554, gate_failed 5962-5981
  takes_own_slot 6577-6582, run_facts 6584-6595, never_lent 6764-6770, unicode_words 7311-7314

#### run/prune_sweep.rs (99 lines)

- Owns: the detached PC prune sweep a routed run or push starts.
- Ranges: 314-324, 387-474
- Items: sweep_after 316-323, PRUNE_SWEEP_EVERY 387-388, PRUNE_SWEEP_SKEW 389-390, STATE_DIR_VARIABLE 391-392, PRUNE_SWEEP_STAMP_CAP 393-394, start_prune_sweep 396-414, prune_sweep_due 416-427, prune_sweep_started 429-442, prune_sweep_on 444-449, prune_sweep_on 451-455, prune_sweep_seams 457-468, prune_sweep_seams 470-474

#### run/handover.rs (61 lines)

- Owns: a stale gate handing its run to the installed gate.
- Ranges: 325-385
- Items: hands_over 325-347, hand_over 349-384

#### run/ending.rs (464 lines)

- Owns: ending the job, leftovers, escaped processes, spared gates, `Stopper`/`Ends`.
- Ranges: 5948-5961, 5984-6433
- Items: reach 5949-5952, ender 5954-5960, Stopper 5984-5992, drop 5995-6000, Ends 6003-6012, look 6005-6006, terminate 6007-6009, wait 6010-6011, Ender 6014-6018, look 6021-6023, terminate 6025-6027, wait 6029-6031, Started 6034-6044, records_after 6046-6053, earlier 6055-6062, stop 6064-6075, kill 6077-6091, interrupted 6093-6124, end_leftovers 6126-6136, EndPass 6138-6143, in_passes 6145-6175, end_pass 6177-6205
  opened_members 6207-6219, Origin 6221-6226, started 6228-6246, ByStart 6248-6253, left 6256-6260, by_start 6263-6282, TERMINATE_CHECK 6284-6285, end_and_wait 6287-6305, Endable 6307-6313, terminate 6309-6310, wait 6311-6312, terminate 6316-6319, wait 6321-6323, gate_job 6326-6333, job_under_roots 6335-6347, spared_gates 6349-6383, is_console_host 6385-6388, opened_member 6390-6410, say_problems 6412-6417, await_stopped 6419-6433

#### run/program.rs (428 lines)

- Owns: admission before the log: nesting and orphan refusals, finding the program, the command line, `Plan`, the log mutex and path rules.
- Ranges: 525-952
- Items: readies_log_first 525-530, admitted 532-571, refusal 573-601, covered_refusal 603-607, orphan_refusal 609-617, say_orphan 619-623, say_nesting 625-641, ready 643-649, take_log 651-663, log_in_state_root 665-673, resolved 675-693, is_within 695-700, same_name 702-705, exit_status 707-711, NotRun 713-717, failed 720-725, Where 728-735, Plan 737-746, Written 748-756, prepare 759-767, prepare_without 769-861, Adjusted 864-871
  NONE 874-879, applied 881-887, find_program 890-909, written 911-930, priority 932-951

#### run/report.rs (321 lines)

- Owns: verdict, passed lines, phases, cores hint.
- Ranges: 5048-5100, 5854-5947, 6435-6575, 6597-6629
- Items: remote_ended 5048-5089, kill_line 5091-5100, verdict 5854-5903, passed_lines 5905-5913, cores_hint 5915-5927, read_back 5929-5947, tail_without_block 6435-6446, last_run 6448-6453, passed_line 6455-6475, against_ceiling 6483-6494, Part 6496-6504, split_parts 6506-6524, split_said 6526-6533, phases 6535-6545, whole_seconds 6547-6550, Judged 6552-6562, dropped_line 6564-6575, cores_hint_for 6597-6613, cores_line 6615-6629

#### run/no_build_record.rs (568 lines)

- Owns: `--no-build` drop, built-here and nothing-back records.
- Ranges: 492-524, 3844-3888, 4569-4858, 4973-5023, 6932-7080
- Items: take_dropped 492-510, alone_refused 512-523, forget_builder 3844-3851, leave_nothing_back 3853-3888, local_words 4569-4578, here_words 4580-4604, no_build_words 4606-4628, as_heavy 4630-4642, dropped_line 4644-4651, no_build_reason 4653-4688, without_assets 4690-4712, worktree 4714-4725, settle_nothing_back 4727-4760, built_here_entry 4762-4778, record_built_here 4780-4833, clear_built_here 4835-4852, base_key 4854-4858
  clear_nothing_back 4973-4981, record_change 4983-5023, HereWords 6932-6939, routed 6942-6952, RecordChange 6955-6965, NothingBackStep 6967-6978, nothing_back_step 6980-6991, remove_nothing_back 6993-7002, remove_if_still_same 7004-7013, record_stands 7015-7025, write_nothing_back 7027-7049, kept_configuration 7051-7064, remove_record 7066-7074, brought_everything_back 7076-7080

#### run/restore_hints.rs (348 lines)

- Owns: post-run restore here, the gitignored hint, stale lines.
- Ranges: 3890-4008, 7082-7310
- Items: restore_and_close 3890-3916, ended_through 3918-3932, restore_here 3934-3965, restore_limit 3967-3978, restore_launch 3980-4008, restore_candidate 7082-7095, restore_due 7097-7125, HINTED_PATHS 7127-7128, command_failed 7130-7137, HintCheck 7139-7149, HintTree 7151-7156, of 7159-7175, of 7179-7197, ignored_hint_lines 7200-7270, stale_lines 7272-7300, judging_globs 7302-7309

#### run/builder_wait.rs (569 lines)

- Owns: waits on a builder before or between calls: drain, pending push, full pool.
- Ranges: 1328-1863, 2039-2071
- Items: behind_drain 1328-1390, SlotWait 1392-1405, may_wait_for_push 1407-1412, Pending 1414-1421, NotMine 1423-1434, why 1437-1445, nap 1448-1452, PushWatch 1454-1461, new 1464-1470, waits_on 1472-1479, judged 1481-1485, judge 1487-1508, unreadable 1510-1516, deadline_of 1518-1530, deadline 1532-1535, behind_push 1538-1561, pushed_out 1563-1599, PushEnd 1601-1607, after_push 1609-1627, after_waits 1629-1690, waits_for_slot 1692-1696
  SlotEnd 1698-1706, behind_full 1708-1747, builder_full 1749-1752, Behind 1754-1760, WaitEnd 1762-1769, waited_out 1771-1794, held_marker 1796-1811, end_marker 1813-1826, Answer 1828-1836, poll_answer 1838-1862, drain_waiting_line 2039-2050, drain_still_waiting_line 2052-2059, drain_admitted_line 2061-2071

#### run/key_wait.rs (873 lines)

- Owns: work folder key, lanes, desktop queue and their bounds.
- Ranges: 1224-1232, 1278-1327, 1864-2038, 4010-4378, 4860-4971, 6631-6732, 6805-6860
- Items: Figures 1224-1231, Lane 1278-1286, call 1289-1295, KeyTaken 1298-1304, KeyEnd 1306-1316, KeyPlan 1318-1326, Beat 1864-1869, new 1872-1878, due 1880-1891, waited 1893-1896, PastBound 1899-1922, waits_on 1925-1941, read_again 1943-1946, past_bound_line 1949-1957, Bound 1959-1970, new 1973-1980, spent 1982-1994, DESKTOP_QUEUE_WAITING_LINE 1997-1998, QUEUE_HELD_OFF_LINE 2000-2001, Locks 2003-2010, slept 2012-2026
  KEY_HELD_OFF_LINE 2028-2030, say_once 2032-2037, take_key 4010-4078, key_ended 4080-4116, key_at_once 4118-4145, warm_up_busy_or_one_folder 4147-4160, waited_key 4162-4204, past_bound 4206-4221, key_slice 4223-4237, lanes_for 4239-4246, keeps_one_folder 4248-4258, staged 4260-4263, take_desktop_queue 4265-4292, wait_in_desktop_queue 4294-4332, queue_failed 4334-4339, interrupted_queue_wait 4341-4349
  interrupted_key_wait 4351-4360, abandon_wait 4362-4378, later_lanes_free 4860-4877, hold_folder_key 4879-4893, count_key_wait 4895-4909, try_folder_key 4911-4971, key_wait_line 6631-6639, lane_keys 6641-6645, free_lane 6647-6663, pulls_outputs 6665-6669, holder_time_left 6671-6677, holder_claim 6679-6686, key_wait_left 6688-6693, holder_usual_left 6695-6700, holder_ends_soon 6702-6711, warm_up_holds 6713-6732
  key_limit 6805-6820, key_bound 6822-6828, warm_up_sends_busy 6830-6835, desktop_run 6837-6842, locked_desktop_run 6844-6849, remote_left 6851-6860

#### run/take.rs (400 lines)

- Owns: taking local slot(s) or the machine, lending, load blocks, abandon.
- Ranges: 1140-1201, 2196-2241, 5102-5393
- Items: Taker 1140-1156, took 1159-1199, Taking 2196-2210, Attempt 2212-2218, refused 2221-2228, staged 2230-2239, taker 5102-5119, late_taker 5121-5139, take 5141-5153, take_listed 5155-5268, lent_as_it_waits 5270-5291, take_machine 5293-5353, log_load 5355-5371, log_owed_end_load 5373-5379, abandon 5381-5392

#### run/commit_stage.rs (243 lines)

- Owns: a commit pre-commit stage routed and applied.
- Ranges: 2329-2373, 2927-3124
- Items: HandOver 2329-2333, Forwarded 2335-2340, Staging 2342-2349, stage_outcome 2351-2362, unstarted_status 2364-2371, stage 2927-2973, after_stage 2975-2997, staged_command 2999-3019, skip_hooks 3021-3059, check_commit 3061-3081, not_brought_back 3083-3093, journal_stage 3095-3111, stage_ended 3113-3124

#### run/launching.rs (463 lines)

- Owns: starting, streaming, watching and ending the command here.
- Ranges: 1101-1138, 5410-5505, 5556-5852, 6772-6803
- Items: EVENTS_WAIT 1098-1101, spawn_consumer 1103-1112, event_line 1114-1128, gate_parent_pid 1130-1138, finish_log 5410-5416, open_log 5418-5434, close_log 5436-5445, start_streams 5447-5471, end_streams 5473-5505, command 5556-5586, launched 5588-5622, interrupted_before_start 5624-5636, watched 5638-5674, watch 5676-5737, after_watch 5739-5794, ended 5796-5815, without_nested_cores 5817-5838, not_started 5840-5852
  hidden_desktop 6772-6778, command_job 6780-6792, suspended 6794-6803

#### run/routing.rs (556 lines)

- Owns: the start decision, queue line, release line, reroute of a held-back light gate.
- Ranges: 2426-2542, 2576-2837, 3126-3224, 4520-4567, 5025-5046, 6873-6880
- Items: settle_route 2427-2454, route_beside_commit 2456-2469, run_as_heavy 2471-2483, run_as_critical 2485-2499, run_as 2501-2515, back_under_commit 2517-2540, route 2577-2632, drop_before_route 2634-2649, open_durations 2651-2670, estimate 2672-2677, write_release 2679-2710, start_tailscale_read 2712-2727, tailscale_path 2729-2742, rebuild_durations 2744-2750, lend_again 2752-2759, lend_before_queue 2761-2774, lend_marker 2776-2788
  queue 2790-2827, cover 2829-2836, route_held_back 3126-3175, take_own 3177-3185, take_nothing 3187-3196, lent_as_it_waited 3198-3208, on_parent 3210-3224, plan_local 4520-4531, take_local 4533-4567, replan 5025-5029, replan_with 5031-5046, NotHere 6869-6880

#### run/remote_call.rs (1106 lines)

- Owns: builder walk: attempts, the call, fallback, pin refusals.
- Ranges: 1233-1277, 2073-2195, 2247-2328, 2374-2381, 3226-3675, 3677-3842, 4380-4518, 6734-6763, 6861-6931
- Items: floor 1234-1240, resolved 1242-1251, CallParts 1254-1276, routed_env 2073-2086, SOURCE_REVISION_VARIABLE 2088-2089, record_is_current 2091-2099, warmth_of 2101-2105, call_of 2107-2168, Hold 2170-2177, nothing 2180-2187, held_seconds 2189-2193, Refusal 2242-2247, Walk 2249-2267, key_walk 2269-2274, after_key 2277-2291, tries_again 2293-2300, Next 2303-2311, Remotely 2313-2327, left_after 2373-2380, routed 3226-3246
  take_locks 3248-3270, try_builders 3272-3337, after_refusal 3339-3399, attempt_once_more 3401-3426, try_again 3428-3447, next_candidate 3449-3488, build_candidate 3490-3514, in_later_folder 3516-3531, attempt 3533-3584, take_over 3586-3608, listed_runs 3610-3635, untried_runs 3637-3675, remote_left 3677-3682, is_desktop 3684-3687, is_locked_desktop 3689-3693, call_builder 3695-3818, drop_warm_record 3820-3842
  fell_back 4380-4390, not_here 4392-4400, never_here 4402-4414, pin_ended 4416-4441, give_up 4443-4463, note_attempt 4465-4483, stage_given_up 4485-4497, plan_here 4499-4518, fallback_line 6734-6739, fallback_head 6741-6754, waits_its_ceiling 6756-6762, PIN_NOT_HERE 6862-6863, OS_NOT_HERE 6864-6865, DESKTOP_NOT_HERE 6866-6867, NotHere 6869-6880, not_here_line 6882-6899, RETRIED 6901-6916, Marker 6918-6919, take_event 6921-6930


### What ties the groups together

Each `Run` field and the modules that touch it (name search for `self.`/`run.`, so uses through another binding are missed):

- request: run, prune_sweep, no_build_record, take, routing, commit_stage, remote_call, restore_hints, key_wait, launching, report
- root: prune_sweep, take, routing, commit_stage, remote_call, no_build_record, restore_hints, key_wait, run, launching, ending
- nesting: run, prune_sweep, routing, restore_hints, key_wait, no_build_record, take, launching, report
- here_nesting: routing, restore_hints
- heavy_store: routing
- gate: take, routing, commit_stage, restore_hints, key_wait, launching, report
- log: take, routing, commit_stage, remote_call, restore_hints, key_wait, report, run, launching
- journal: take, routing, remote_call, key_wait
- survey: key_wait, routing, commit_stage, remote_call, take, run
- host: prune_sweep, handover, key_wait, routing, commit_stage, remote_call, restore_hints, report, take, launching
- client: remote_call, key_wait
- tag: take, routing, run, commit_stage, remote_call, key_wait
- routing: routing, commit_stage, remote_call, take, run
- sent: routing
- warm_hash: routing, remote_call, key_wait
- spare_folders: routing, remote_call, key_wait
- cold: routing, remote_call
- tailscale_read: routing, remote_call
- would: routing, remote_call, take
- staging: handover, commit_stage, remote_call, key_wait, take
- forwarded: commit_stage
- arrived: take, launching
- queued_at: routing, remote_call
- lent: routing, run, no_build_record, report
- lend: routing, take, run
- covered: routing, take, run
- late: take, run
- durations: routing
- load_blocks: take, report
- trace: routing, report, launching
- writer: routing, launching
- streams: launching
- rerouted_for: handover, routing, remote_call, key_wait, take
- lane: remote_call, key_wait, no_build_record
- may_reroute: routing, take
- restore_after: remote_call, restore_hints, report
- hint_after: remote_call, restore_hints, report
- closing: restore_hints, report
- builder_call: prune_sweep, remote_call
- environment: handover, remote_call
- invoked: handover
- handed_over: run

- `impl Run` spans nearly every module: `impl<'r> Run<'r>` (2576-5982) is the bulk, with smaller `impl` blocks at 275-304, 315-385 (`impl Run<'_>`) and 2426-2541 (`impl<'a> Run<'a>`). Keep each moved method under the lifetime header it had.
- Free helpers across groups: `Where`, `Plan`, `NotRun` (program; used by routing, commit_stage, remote_call, launching, restore_hints); `Figures`, `Lane` (key_wait/take; used by routing, launching, remote_call, ending); `Hold`, `Taking` (remote_call/take; used by handover, commit_stage, routing, restore_hints); `Pass`, `Passing`, `Timing`, `Outcome`, `Ended` (left in run.rs for this reason).
- `Started`, `Stopper`, `Ender` (ending) are built by launching. `say_once`, `PastBound`, `Beat`, `Bound` (key_wait) are also used by builder_wait. `Marker` and `take_event` (remote_call) are used by take and report.
- cfg: `prune_sweep_on`/`prune_sweep_seams` come in `test-seams` and not pairs (446-474); move both arms together. `mod waits` is seam-gated. Clippy both with and without `--all-features`.
- `#[expect]` at 2508 (inside a method) and 6480 (on an item) move with their code.

### Where a cut looks clean by name and is not

- "verdict": `ended`, `after_watch`, `verdict`, `cores_hint` mix the command's end and the report. report takes the lines; `after_watch`/`ended` stay with launching.
- "restore": `restore_here`, `restore_launch` start a command here but belong to the post-run pass; `restore_and_close` is called from remote_call.
- "keys": `hold_folder_key`, `try_folder_key`, `later_lanes_free` serve no_build_record and restore as much as the routed key wait. They go to key_wait with `pub(super)`.
- "stage": `stage` calls `try_builders` (remote_call) and `staging` is read by handover, key_wait and take.
- "waits": local slot waits are `take_listed` (take), builder waits are builder_wait, key and desktop waits are key_wait. `PastBound`/`Beat` sit textually inside the builder-wait block but are used by the key wait.

## B. crates/gate-box-unix/src/run.rs

cfg(unix): lib.rs declares `pub mod run` under `#[cfg(unix)]`, so a Windows build and clippy see none of it. Every brief here proves itself with clippy and tests on the Mac builder.

### Proposed modules, in move order

0. Tests out: run/tests.rs holds the harness (imports, consts, `Case` and helpers used by several files) plus the children below. Ids change from `run::tests::X` to `run::tests::<child>::X`. Do NOT name a child `outputs`, `inputs`, `slots`, `hold`, `drain`, `prune`, `beneath`: test-map filters match those substrings.

   Children (ranges at base): sync_back 3517-3762 + 3990-4062; command_env 3763-3989 + 4064-4293; layout 4295-4718 + 4866-5012 + 6545-6700; pair 4720-4865 + 5013-5292; refusals 5293-5588; packing 5589-6374; records 6375-6544 + 6701-6931; restore 6932-7387; stop_markers 7389-7696. harness tests.rs keeps 2950-3516 (heartbeat cases there may stay). Each under about 900 lines.

   MUST CHANGE: the self-spawn string at run.rs:7155, `"run::tests::a_restore_under_a_box_that_ignores_sigterm_still_ends_on_the_first_signal"`, becomes `run::tests::restore::...` (with `--exact` at 7154; a stale id runs zero cases, so check that this case still fails when it should).

   `impl Case` blocks are spread (3031, 3498, 4748, 5130, 5366, 5619, 6053, 6960); each may move with its child, a helper used by two children stays in tests.rs as `pub(super)`.
1. temp, 2. asked, 3. layout, 4. checkout, 5. brought_back, 6. commanded, 7. readying.

Resulting sizes: run.rs (stays) 273, run/asked.rs 362, run/temp.rs 207, run/readying.rs 553, run/commanded.rs 251, run/brought_back.rs 475, run/layout.rs 438, run/checkout.rs 379

#### run.rs (stays) (273 lines)

- Owns: `run`, `Watches`, run lock, `said`/`failure`/`refused` helpers.
- Ranges: 1-59, 900-1029, 1090-1134, 2062-2085, 2201-2209, 2257-2262
- Items: Watches 900-930, started_at 932-944, DrainSeams 946-958, of 961-970, seams 972-981, of 985-1014, run 1017-1023, run_along 1025-1028, run_lock_held 1090-1124, lock_bound 1126-1134, said 2063-2067, said_as 2069-2079, failure 2081-2085, refused 2201-2208, repo_name 2257-2262

#### run/asked.rs (362 lines)

- Owns: the request read from the payload (`Request`, `Repo`, `Unbuilt`).
- Ranges: 60-417, 2253-2256
- Items: REFUSED_STATUS 60-62, Unbuilt 64-70, line 73-81, Repo 84-101, git_tree 104-107, step 109-116, repos 119-147, layout_repos 149-199, RunLockAsked 201-212, run_lock_asked 214-226, Request 228-291, named 293-296, read 299-394, tree 396-400, repos 402-405, laying 407-416, root_checked 2243-2255

#### run/temp.rs (207 lines)

- Owns: the run TMPDIR and NuGet scratch folder.
- Ranges: 528-734
- Items: TEMP_TEMPLATE 528-529, TEMP_LIMIT 530-532, _ 533-536, RunTemp 538-547, test_template 549-568, test_template 570-579, path 582-586, tmpdir 588-592, temp_made 595-624, temp_for 626-642, NUGET_SCRATCH 644-645, made_private_again 647-671, nuget_scratch_for 673-695, folders_for 697-706, temp_removed 708-734

#### run/readying.rs (553 lines)

- Owns: readiness: `prepared`, `locked`, restores, slot admission, inputs check, login, `run_git`.
- Ranges: 419-495, 736-898, 1863-2061, 2087-2200
- Items: Laying 419-432, repos 435-438, layout 440-444, Ready 447-494, LoginShell 736-737, prepared 739-844, login_read 846-851, login_result 853-877, run_git 879-898, StartBeat 1863-1864, Sources 1866-1875, prepare 1877-1889, Unready 1891-1897, locked 1899-2006, restore_along 2008-2021, lfs_let_go 2023-2027, restore_failed 2029-2036, Placed 2038-2051, back_commits_failed 2053-2061, inputs_matched 2087-2129, admitted 2131-2167
  slot_taken 2169-2199

#### run/commanded.rs (251 lines)

- Owns: `run_reading`, the command step, cross build.
- Ranges: 1030-1089, 1136-1241, 1287-1308, 1519-1581
- Items: run_reading 1030-1088, unstarted 1136-1151, commanded 1153-1221, resolved_blender 1223-1240, PARK_STEP 1287-1288, PARK_LIMIT 1289-1290, parked 1292-1307, cross_ended 1519-1524, Crossed 1526-1535, cross_built 1537-1567, cross_failed 1569-1574, cross_start_line 1576-1580

#### run/brought_back.rs (475 lines)

- Owns: back commit and outputs pack on every end.
- Ranges: 496-527, 1242-1286, 1309-1518, 1582-1769
- Items: RunOutputs 496-504, read 507-515, list 517-525, Packs 1242-1252, cut_ended 1254-1271, cut_once 1273-1285, cut_brought_back 1309-1326, pack_after_kill 1328-1340, killed_brought_back 1342-1355, stopped_brought_back 1357-1365, failed_set_packed 1367-1380, of_its_own 1382-1391, synced_back 1393-1417, back_committed 1419-1448, commits_said 1450-1464, outputs_brought 1466-1495, failed_end 1497-1517, brought_back 1582-1635
  GonePack 1637-1645, gone_pack 1647-1658, skip_read 1660-1678, discarded_for_cut 1680-1698, Packing 1700-1711, packed_said 1713-1744, trimmed 1746-1763, noted 1765-1768

#### run/layout.rs (438 lines)

- Owns: work folder layout, earlier-run records and stop markers, locks sweep.
- Ranges: 2210-2252, 2263-2657
- Items: not_laid_out 2210-2225, lock_untaken 2227-2236, not_inside 2238-2241, place_of 2264-2279, folded_names 2281-2294, inside_work 2296-2303, NotLaidOut 2305-2313, from 2316-2318, group_record 2321-2324, stop_marker 2326-2330, marker_text 2332-2335, stop_marked 2337-2345, run_stopped 2347-2351, earlier_group_cleared 2353-2371, earlier_run_cleared 2373-2378, earlier_stop_cleared 2380-2402, earlier_record_cleared 2404-2419
  swept 2421-2448, lock_removed 2450-2460, Checked 2462-2469, layout_checked 2471-2508, tree_checked 2510-2531, work_relaid 2533-2554, work_cleared 2556-2570, layout_written 2572-2577, laid_out 2579-2587, trees_laid_out 2589-2600, tree_laid_out 2602-2622, removed 2624-2627, ran_cleared 2629-2633, plain_or_missing 2635-2656

#### run/checkout.rs (379 lines)

- Owns: fetch, checkout, LFS cover and checks, `.venv` clear.
- Ranges: 1770-1862, 2658-2943
- Items: VENV 1770-1771, venvs_cleared 1773-1789, venv_tracked 1791-1801, tree_held 1803-1812, venv_cleared 1814-1824, venv_broken 1826-1836, venv_whole 1838-1852, holds_entry 1854-1861, checked_out_said 2658-2673, checked_out 2675-2688, repos_checked_out 2690-2701, lfs_covered 2703-2726, lfs_listed_covered 2728-2752, snapshot_names_lfs 2754-2774, repo_checked_out 2776-2799, unsent_check 2801-2822, checkout_failed 2824-2851
  names_lfs 2853-2873, lfs_post_check 2875-2893, repo_fetched 2895-2921, missing_snapshot 2923-2930, back_refs_cleared 2932-2935, back_ref_cleared 2937-2943


### What ties the groups together

- `Request`/`Repo` (asked) are read by every module. `Ready` (readying) by commanded and brought_back. `Laying` by readying, layout, checkout and inputs.rs.
- `refused`, `said`, `said_as`, `failure`, `back_commits_failed`, `repo_name` are used by temp, readying, brought_back, layout and checkout: left in run.rs. `noted` (brought_back) is used by commanded, checkout and readying.
- Used outside the file (keep paths by re-export): - asked: REFUSED_STATUS, Unbuilt, line, Repo, git_tree, step, layout_repos, RunLockAsked, Request, read, tree, repos, laying - readying: Laying, repos, Ready, LoginShell, run_git, Unready - brought_back: RunOutputs - temp: RunTemp, test_template, path, tmpdir - layout: lock_untaken, NotLaidOut, group_record, stop_marker, marker_text, stop_marked, run_stopped, earlier_group_cleared, swept, Checked, layout_checked, tree_checked, trees_laid_out - checkout: names_lfs, back_ref_cleared
- `test_template` has a `cfg(test)` and a `cfg(not(test))` form (550-579), both move with temp. `#[cfg(test)] fn prepare` (about 1877-1889) is the tests' way to ready a run.
- "temp" looks separate but `folders_for`/`temp_removed` are called from readying and commanded. "layout" also owns the stop markers and group records that command.rs, process.rs and stop.rs import. `venv` goes with checkout (too small alone).

## C. crates/gate/src/boxside/run.rs

run.rs already has a child directory (run/desktop_run.rs and run/desktop_run/hand_off.rs).

### Proposed modules, in move order

0. run/tests.rs and run/interrupted_tests.rs, ids unchanged (`boxside::run::tests::`, `boxside::run::interrupted_tests::`).
1. venv, 2. records, 3. command_env, 4. work_git, 5. watching, 6. launching, 7. beat, 8. asked, 9. layout, 10. back, 11. warm, 12. flow.

Resulting sizes: run.rs (stays) 324, run/asked.rs 365, run/layout.rs 413, run/beat.rs 123, run/back.rs 290, run/flow.rs 375, run/warm.rs 255, run/records.rs 261, run/venv.rs 109, run/command_env.rs 310, run/launching.rs 492, run/watching.rs 373, run/work_git.rs 1008

#### run.rs (stays) (324 lines)

- Owns: `run`, constants, `admitted`, `end_job`/`failed`/`not_started`/`client_gone`, `mod` lines and re-exports.
- Ranges: 1-150, 744-858, 2311-2322, 3626-3672
- Items: desktop_run 74-74, REFUSED_STATUS 78-80, FAILED_STATUS 81-82, NOT_STARTED 83-84, CLOSED_STATUS 85-86, BACK_REF_RESET 88-89, TREE_LISTING 90-91, NotCheckedOut 93-104, from 107-109, WAIT_STEP 111-113, STARTING_COMMAND 114-115, PARK_STEP 116-117, PARK_LIMIT 118-118, FORCED 119-120, SHARING_VIOLATION 121-122, LOCK_VIOLATION 123-123, ERROR_ACCESS_DENIED 124-125, FILE_FLAG_OPEN_REPARSE_POINT 126-127, FILE_FLAG_BACKUP_SEMANTICS 128-129
  SHARE_READ_WRITE 130-132, warm_record 133-137, WARM_SUFFIX 139-140, COMMAND_SUFFIX 141-142, RAN_SUFFIX 143-144, RENEWING_SUFFIX 145-147, ADMINISTRATORS_SID 148-149, run 744-831, started_at 833-845, pack_after_kill 847-858, admitted 2311-2316, run_command 2318-2322, end_job 3626-3631, failed 3633-3637, not_started 3639-3650, missing_snapshot 3652-3661, client_gone 3663-3672

#### run/asked.rs (365 lines)

- Owns: `Request`, `Repo`.
- Ranges: 151-403, 632-743
- Items: Request 151-221, LOCK_REFUSED_LINE 223-224, commit_stage 227-230, read 232-331, carries_lfs 333-337, tree 339-342, commands 344-348, repos 350-353, trees 355-359, laid 361-370, repo_name 372-375, repo_name_of 378-383, spared_below 385-403, repos 632-670, Repos 672-673, Repo 675-695, new 698-710, digested 712-715, based 717-720, staged 722-725, back_parent 727-731, at 733-736, step 738-741

#### run/layout.rs (413 lines)

- Owns: layout, lay-out-alone, inputs check, work lock, `NotLaidOut`.
- Ranges: 405-631, 2189-2310, 2323-2386
- Items: Laid 405-417, repos 420-423, layout 425-431, lay_out_alone 434-477, layout_refused_alone 479-486, swept 488-523, held_git_folder 525-540, held_beneath 542-556, inputs_matched 558-590, sent_matched 592-621, refused_sent 623-630, NotLaidOut 2189-2198, UNCLEARED 2200-2202, refusal 2205-2213, from 2217-2223, hold_folder 2226-2240, clear_work 2242-2250, plain_tree 2252-2265, layout_changed 2267-2270, removed 2272-2275
  write_layout 2277-2281, WORK_LOCK 2283-2284, Stamp 2286-2293, HeldWorkLock 2295-2299, drop 2302-2308, take_lock 2324-2351, work_and_place 2353-2375, full_path 2377-2385

#### run/beat.rs (123 lines)

- Owns: `Beat`, `StopSignal`, `Folders`.
- Ranges: 859-981
- Items: Beat 860-876, StopSignal 878-886, sharing 889-897, look 899-903, looked 905-911, seen 913-924, client_gone 928-931, lock_wait 933-936, restore_ending 938-947, watch 949-954, unwatch 956-961, say 963-967, say_protocol 969-973, Folders 976-980

#### run/back.rs (290 lines)

- Owns: back commits and outputs packing.
- Ranges: 982-1062, 1239-1355, 2116-2188, 3673-3691
- Items: RunOutputs 982-988, read 991-1003, list 1005-1013, bring_back 1015-1040, trim_outputs 1042-1060, cut_status 1239-1249, back_commit_failed 1251-1272, outputs_packed 1274-1318, reports_brought_back 1320-1354, ended_before 2116-2122, back_skip 2124-2144, back_commits_failed 2146-2152, no_back_commits 2154-2161, said 2163-2167, layout_refused 2169-2176, back_commits_line 2178-2187, BackFailed 3674-3680, or_end 3683-3689

#### run/flow.rs (375 lines)

- Owns: the run order inside the work folder.
- Ranges: 1063-1238, 1872-2006, 2494-2557
- Items: in_work_folder 1063-1134, checked_out 1136-1153, commanded 1155-1196, before_back_commit 1198-1237, One 1873-1885, wsl 1888-1892, Of 1895-1906, ready 1908-1944, lfs_refused 1946-1953, head_refused 1955-1962, no_head 1964-1972, restored 1974-2005, Prepared 2495-2503, prepared 2505-2556

#### run/warm.rs (255 lines)

- Owns: warm-up and command lists (`each_command`, `CommandLines`).
- Ranges: 1356-1610
- Items: ran_command 1356-1369, warm_up 1371-1404, WARM_WRITE_WAIT 1406-1408, WARM_WRITE_WAITS 1409-1409, Commands 1411-1419, At 1421-1427, CommandLines 1429-1439, running 1431-1432, passed 1433-1434, ran_out 1435-1436, failed 1437-1438, WarmLines 1441-1442, running 1445-1447, passed 1449-1451, ran_out 1453-1455, failed 1457-1459, ListRun 1462-1468, one 1471-1504, each_command 1507-1552, stopped_status 1554-1561, warm_command 1563-1576
  JOB_GONE_STEP 1578-1579, BACKSTOP_TIMES 1580-1582, job_name_freed 1584-1609

#### run/records.rs (261 lines)

- Owns: `.command`/`.ran` records, interrupted record, budgets.
- Ranges: 1611-1871
- Items: gap_spent 1611-1615, written_retrying 1617-1622, retried 1624-1637, command_record 1639-1645, ceiling_record 1647-1653, written_command_record 1655-1660, ran_record 1662-1669, ran_written 1671-1686, ended_clean 1688-1693, cut 1695-1699, is_cut 1701-1705, removed_if_clean 1707-1715, INTERRUPTED_SLACK 1717-1719, CLEAR_TRIES 1720-1721, CLEAR_WAIT 1722-1722, Interrupted 1724-1730, read 1733-1749, interrupted 1752-1772
  read_command_record 1774-1782, renewed_empty 1784-1806, unopened_job_line 1808-1814, record_step 1816-1820, record_failed 1822-1828, unstarted_record_removed 1830-1837, ended_whole 1839-1849, remaining_budget 1858-1863, command_spent 1865-1871

#### run/venv.rs (109 lines)

- Owns: broken `.venv` clear.
- Ranges: 2007-2115
- Items: VENV 2007-2008, VENV_LOOK_ACCESS 2009-2010, VENV_INTERPRETERS 2012-2014, venvs_cleared 2016-2029, venv_tracked 2031-2043, venv_cleared 2045-2066, venv_broken 2068-2075, venv_whole 2077-2094, folder_in 2096-2104, entry_file 2106-2114

#### run/command_env.rs (310 lines)

- Owns: command variables, engine paths, token.
- Ranges: 2558-2867
- Items: command_base_variables 2558-2565, command_variables 2567-2577, PATH_VARIABLE 2579-2581, with_git_bin_first 2583-2591, with_path_first 2593-2617, handed_job 2619-2628, box_run_job 2630-2639, GODOT_PATH 2641-2642, resolved_command 2644-2681, UE_ROOT 2683-2684, box_variables 2686-2692, without_engine 2694-2699, resolved_engine 2701-2714, with_unreal 2716-2731, resolved_blender 2733-2748, with_blender 2750-2763, named_of 2765-2768
  GIT_CONFIG_COUNT 2770-2771, with_safe_directory 2773-2790, with_event_log_off 2792-2808, git_config_count 2810-2825, restricted_token 2827-2840, command_token 2842-2854, LFS_OWN_TOKEN 2856-2857, own_token_line 2859-2863, ACCESS_DENIED 2865-2866

#### run/launching.rs (492 lines)

- Owns: `command`, `prepared`, start on console, job and stop event.
- Ranges: 2387-2493, 2868-3252
- Items: command 2387-2485, reading_ended 2487-2493, Start 2868-2884, Launched 2886-2890, console_donor 2892-2899, start_command 2901-2938, on_utf8_console 2940-2965, Ended 2967-2978, say 2981-2994, LaunchEnd 2997-3008, launch 3010-3050, create_suspended 3052-3085, Look 3087-3094, look 3096-3105, before_the_job 3107-3121, stopped_first 3123-3126, stopped_before_start 3128-3132, said_stopped 3134-3146, start_refused 3148-3154
  say_fallback 3156-3162, wait_for_path 3164-3180, start_failed 3182-3199, create_stop_event 3201-3206, create_job 3208-3213, job_made 3215-3229, Stopper 3231-3236, drop 3239-3244, Pipes 3247-3251

#### run/watching.rs (373 lines)

- Owns: watch of the started command, `Watched`, `Watching`.
- Ranges: 3253-3625
- Items: watch 3253-3269, watch_of 3271-3348, Ran 3350-3363, killed 3365-3390, Started 3392-3404, end_what_it_left 3406-3421, Watching 3423-3431, what 3434-3442, while_waiting 3444-3452, leftover 3454-3462, Watched 3465-3472, WaitEnd 3474-3486, wait 3489-3509, step 3511-3543, stop_seen 3545-3548, drained 3550-3563, killed 3565-3580, client_gone 3582-3588, wait_failed 3590-3602, closed_connection 3605-3624

#### run/work_git.rs (1008 lines)

- Owns: `WorkGit`, `BackGit`.
- Ranges: 3692-4699
- Items: run_step 3694-3696, run_code 3698-3701, holds_the_lock 3703-3706, WorkGit 3709-3726, WorkStop 3728-3734, ready 3737-3747, shared 3749-3760, git_step 3762-3770, git_code 3772-3786, args 3788-3796, step 3798-3804, lay_out 3806-3861, cleared_interrupted 3863-3899, recorded_command_ended 3901-3908, recorded_job_ended 3910-3916, job_emptied 3918-3934, unended_job 3936-3959, unlisted_job 3961-3989, not_cleared 3991-4004, say 4006-4010
  ready_trees 4012-4033, checkout 4035-4054, output 4056-4087, lfs_covered 4089-4116, lfs_scratch 4118-4144, checked_out_tree 4146-4166, unsent_check 4168-4190, checkout_failed 4192-4220, names_lfs_in_tree 4222-4240, lfs_post_check 4242-4274, checked_out_repo 4276-4295, at_pc_head 4297-4305, fetched 4307-4332, has_commit 4334-4342, clear_back_refs 4344-4351, quiet 4353-4359, quiet_code 4361-4369, quiet_in_tree 4371-4386
  quiet_saying 4388-4406, clear_back_ref 4408-4420, undo_pushes 4422-4440, back_commit 4442-4478, push_back 4480-4500, repo_back_commit 4502-4555, tree_changes 4557-4584, back_paths 4586-4601, BackGit 4604-4611, command 4614-4630, run 4632-4653, status 4655-4662, stdout 4664-4671, line 4673-4681, changed 4683-4697


### What ties the groups together

- `Request` (asked) and `Beat` (beat) are parameters of nearly every module. `said`, `failed`, `end_job`, `client_gone`, `not_started` and the SHARING/LOCK/FLAG constants stay in run.rs.
- `One`/`Prepared`/`Ran`/`Of`/`Started`/`Watched` form a ring across flow, warm, launching and watching. `work_git` implements `preflight::TreeGit` (3692-3707) and its methods are called from flow, layout, venv and back.
- Imported by sibling boxside modules (desktop_run, hand_off, tools, packages, stage_prep, preflight, inputs, lfs, drain, prune, inflight, slots, volume, desktop_hold, msys), so these need `pub(in crate::boxside)` plus re-export:
- asked: Request, commit_stage, tree, commands, trees
- layout: Laid, lay_out_alone, refused_sent, WORK_LOCK, Stamp, HeldWorkLock, take_lock, full_path
- beat: Beat, StopSignal, sharing, look, seen, client_gone, lock_wait, restore_ending, say, say_protocol, Folders
- warm: Commands, At, CommandLines, each_command, stopped_status, job_name_freed
- records: command_record, ran_record, ended_clean, Interrupted, read, read_command_record, record_failed, unstarted_record_removed
- flow: Of
- command_env: command_base_variables, box_run_job, box_variables, with_safe_directory
- launching: Look, before_the_job, stopped_before_start, said_stopped, job_made, Stopper
- watching: Ran, Watching, while_waiting, leftover, Watched, WaitEnd, wait, drained, killed, client_gone, wait_failed
- work_git: WorkGit, args, quiet_code, tree_changes
- "outputs" packing and back commit look separate but share `RunOutputs`, `cut_status` and `back_commits_failed` with flow and warm: one module (back). `ended_clean`/`cut` (records) are read by flow and back.

## Who names these files

Tests and filtersets: no filterset in docs/test-map.md breaks. gate's `/^run::/` and `boxside::run` filters are prefixes, unix filters are substrings; gate and boxside ids do not change at all when tests move to files. .config/nextest.toml names no test. The only id that breaks is the unix self-spawn string above. tools/ names neither. gate-nextup SKILL.md names only tests/run.rs (unaffected).

docs/test-map.md rows to edit (new files are "not listed", which forces the full suite until added): section 0 lines 12, 14; the run.rs row (line 23, also its "run.rs:154"); the CENTRAL filterset row (line 204) gains run/; boxside/run.rs rows (lines 89, 95, 97, 100, 258); the gate-box-unix rows (about 168-171 and 318-324), where the unit test ids in prose gain a child name.

docs/ARCHITECTURE.md: about 90 table rows name crates/gate/src/run.rs, 64 boxside/run.rs, 32 the unix run.rs (brace forms included in the last two). run.rs stays, so only rows that name a function or type inside it need repointing; plus the layer paragraphs (about lines 484, 626) and one Task Index row per new module (the issue asks for it).

docs/design.md: lines 2361 (end_leftovers, moves to run/ending.rs), 6237 and 6355 (run.rs mentions).

Source comments: crates/gate/src/remote/client.rs:17 says the key wait is sliced "from run.rs" (becomes run/key_wait.rs). Intra-doc links `[\`Run::x\`]` keep resolving; links to moved free items need the re-export or a path.

## Briefs (about 40 tool calls each; move by script over item ranges, then clippy)

Three lanes with disjoint files, side by side. Within a lane, serial.

- Lane G (crates/gate/src/run.rs + run/, plus the client.rs:17 comment): G1 tests to files; G2 prune_sweep, handover, ending, program; G3 report, no_build_record, restore_hints; G4 builder_wait, key_wait; G5 take, commit_stage, launching; G6 routing, remote_call; the client.rs:17 comment goes in G4.
- Lane B (boxside/run.rs + boxside/run/): B1 tests, venv, records, command_env; B2 work_git, watching, launching; B3 beat, asked, layout; B4 back, warm, flow.
- Lane U (gate-box-unix/src/run.rs + run/), Mac gates: U1 test harness and first four children; U2 remaining children and the self-spawn string; U3 temp, asked, layout, checkout; U4 brought_back, commanded, readying.
- D (after all lanes): ARCHITECTURE.md, test-map.md, design.md. Or each brief adds only its test-map rows; a single docs brief avoids three lanes editing the same two files.

Lanes G and B build the same crate: separate worktrees, land one at a time, rebase the other (no file overlap, but visibility of `crate::run::*` re-exports is shared). No other item may touch, while its lane runs: the lane's run.rs and run/; late.rs and the other importers need no edit because of the re-exports. D owns the three docs.

## Riskiest cuts

1. boxside visibility: pub(super) moved down a level (about 60 names above).
2. unix self-spawn id; unix compiles only on the Mac.
3. gate struct fields needing pub(super) across remote_call, take, key_wait (large, mechanical, clippy-driven).
4. remote_call (about 1,106) and work_git (about 1,008): the densest cross-calls, do them after their neighbours.
5. cfg(feature = "test-seams") arms, both clippy builds.

## DEPENDS ON

- GATE-1317: no (cpu.rs only). GATE-1048: only if it ends up editing run.rs; its worktree shows cpu.rs/critical.rs edits and no run.rs; land it first if route.rs changes need a run.rs call change.
- Land before the split, or rebase onto it: none required. Hold until after: GATE-1046 (take_key, Run::attempt, boxside run), GATE-887 (run.rs built-here wait), GATE-885 (run.rs tailscale read start), GATE-879 (may touch run.rs call_builder), GATE-672 (unix command inheritance, mostly command.rs/process.rs), GATE-663 (unix run.rs lock sweep).
- No overlap seen: GATE-942 (wait.rs), GATE-888 and GATE-881 (boxside/outputs.rs, socket), GATE-792 (boxside/prune.rs), GATE-299 (remote/client.rs; only the client.rs:17 comment is shared).
- Unmerged local branches gate-1131, gate-1132 and origin/gate-1082 touch these files; they look superseded or paused, confirm before lane G and U start.

## DOC DRIFT

- docs/test-map.md:42 says "`admitted`, run.rs:154"; the call is at crates/gate/src/run.rs:171. Doc wrong (and a line number in a durable doc); test-map.md owns it.

## TASK INDEX GAP

- "Split or reorganize a large run.rs, or find which part of a run lives where" | crates/gate/src/run.rs (lifecycle, then run/*) -> crates/gate/src/boxside/run.rs -> crates/gate-box-unix/src/run.rs -> docs/test-map.md. After the split, one row per module replaces it.

## MISSING ENTRY POINT

none

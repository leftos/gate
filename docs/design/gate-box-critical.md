# A critical pool on a builder

**Not built.** A critical gate never routes ([design.md, Routing](../design.md#routing)); it holds the PC it was started on ([design.md, Critical drain and nesting](../design.md#critical-drain-and-nesting)). This note holds the design a builder's critical pool would take, and when it is worth building.

## Rulings

- Routing a critical gate to a builder is opt-in per repo: `remote.json` says, by pattern, which of a repo's critical commands may use the builder's critical pool. A repo that does not opt in keeps every critical gate on the PC.
- It is built only when critical runs that could move still obstruct the PC. The critical runs that hold it longest are graphics-cost measurements, whose figures belong to the PC's own graphics card, so they would not move, and the owner keeps measurements on the PC.

## Why neither existing mechanism serves

**The drain barrier** (`gate drain`, `crates/gate-wire/src/drain.rs`) still admits every live session, so it does not empty the builder for one run:

- a run refused `full` has already written its session record, and its polls keep the session live, so the builder never reads drained while one waits;
- two critical runs that both passed their preflight would each wait for the other's session;
- a lift removes whatever barrier stands, so the critical run's lift would end the owner's drain, and the owner's or the update task's lift would let other runs start in the middle of a measurement.

**Taking every builder slot** starves: slots have no queue, so each one that frees goes to whichever run polls first.

## The design

A critical record on the builder, beside the slot claims, taken under the drain lock and tied to the session's liveness, with its own queue in arrival order.

- While a record stands, a new slot take, `box hold` included, is refused as full, and the refusal names the critical run.
- The critical run waits inside `box run`, just before its command starts, until the other slot claims, the command jobs and the desktop holder have ended. It ignores the claims of sessions that are themselves queued critical runs, or two would wait for each other.
- It leaves a drain barrier alone, and a drain waits for it as for any run.
- The box's prune and its `git gc` pass over a builder whose critical record stands.
- On the PC a routed critical run takes one builder slot and its work folder's key, and writes no local critical ticket: with one it would still bar the PC.
- Its command runs at High priority, which needs a key in the run payload, a priority class on the box's piped launch and a field in the desktop helper's spawn request. Whether the box's restricted token may set High is not known.
- It runs on Windows builders only, and the wait's length is sent to the box as the desktop lock's is, so the PC's backstop does not cut it.

Still disturbing a measurement with this design: a `gate push`, a finished run's outputs being packed and sent, Defender outside the excluded folders, and the builder's keep-alive tasks.

## The parts

Each lands alone, in this order, on a feature branch:

1. The command's priority on the box.
2. The critical record and the wait before the launch.
3. The `critical` section of `remote.json`, with `gate remote` and `gate check`.
4. The routing decision and the PC's side of the run.
5. `--alone` on a builder, whose load snapshot is then taken there.

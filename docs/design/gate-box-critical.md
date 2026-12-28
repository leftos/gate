# A critical run on a builder

A critical run is a measuring run that needs a whole builder to itself. `gate run --slot critical --alone` given `--builder` or `--os` sends one ([agents.md, Measuring on a builder](../agents.md#measuring-on-a-builder)).

A critical gate given neither option never routes: it holds the PC it was started on ([design.md, Critical drain and nesting](../design.md#critical-drain-and-nesting)). The rules and the lines of both sides are [design.md, A critical run's hold of a builder](../design.md#a-critical-runs-hold-of-a-builder); this note says why they are so.

## Rulings

- Routing a critical gate to a builder is opt-in per repo: a repo that does not opt in keeps every critical gate on the PC.
- A critical run on a builder is ended at 10 minutes, not counting its wait for the builder's running work to finish; a longer measurement is split into several runs. Nothing is killed to make room.
- While a measuring run waits for or holds a builder, a run that can use the other builder goes there, and one that cannot waits for the measurement to end. It does not fall back to the PC because of the hold.
- A commit's checks are the one exception: they try the other builder, wait up to 60 seconds, then run on the PC, as with a full builder.

## What is built, and why

- **The builder holds the state.** A GitHub Actions job takes a builder slot with `gate box hold`, so a hold kept on the PC alone would not stop it. A builder with no slot count refuses a critical run.
- **The record is a session claim at slot index 64**, past every numbered slot, taken under the drain lock. It is judged, released and listed as every claim is, and lapses with its session, so a PC that dies frees the builder.
- **The wait is at the preflight.** A critical preflight that finds work going is refused and leaves its claim, which keeps new work out while the running work ends. No run call is open while it waits. A wait inside `box run` would not serve: the PC's backstop measures the whole run call, so it would cut a waiting run.
- **The 10 minutes run from getting the builder**, not from the command's start: the claim is stamped then, the box ends the command 600 s after the stamp, and every judge treats a claim older than 660 s as dead. A new work folder's checkout and build count against them, so a measurement is built first by an ordinary run.
- **The log records the load.** Each box says how busy the builder was just before the command started and just after it ended, so a measurement carries what ran beside it. The two windows count against the 10 minutes.
- **The command is held to wall time**, with no load adjustment: a measurement's own load is what the run is for.
- **A desktop hold leaves a marker** beside the slots. A critical run that finds one waits without writing its claim, so it holds nobody back meanwhile; a desktop hold that finds a claim waits.
- **A prune passes over a builder whose claim stands**, its `git gc` included, so neither runs beside a measurement.
- **Priority is not raised** on either builder: macOS cannot without root, so only one of two compared machines would have it, and nothing else of gate's runs beside the measurement.

## The PC's side

- **No slot of this PC's machine is taken.** The run takes a remote slot of the builder's pool alone, so it holds up no local work.
- **A measuring marker keeps this PC's other runs from calling a held builder**, since each call would disturb the measurement; runs of another PC are refused by the box and ask again more slowly.
- **Waiters hold a marker of their own, not a drain marker.** Time behind a hold is left out of the bounds of other waits, where a drain marker would end those bounds the instant the hold ends and would lift a commit's bounds.

## Why neither existing mechanism serves

**The drain barrier** (`gate drain`, `crates/gate-wire/src/drain.rs`) still admits every live session, so it does not empty the builder for one run:

- a run refused `full` has already written its session record, and its polls keep the session live, so the builder never reads drained while one waits;
- two critical runs that both passed their preflight would each wait for the other's session;
- a lift removes whatever barrier stands, so the critical run's lift would end the owner's drain, and the owner's or the update task's lift would let other runs start in the middle of a measurement.

**Taking every builder slot** starves: slots have no queue, so each one that frees goes to whichever run polls first.

## What can still disturb a measurement

A `gate push`, a finished run's outputs being packed and sent, Defender outside the excluded folders, and the builder's keep-alive tasks.

//! The pass of a remote wait over two builders' pools: which slot it takes, by the slots left for the gate in each.

use std::time::Instant;

use gate_args::{RunRequest, Slot};
use gate_router::balance::{BuilderFigures, PassFigures};
use gate_state::PoolId;
use gate_state::v1::{self, Ticket, TicketKind};
use gate_win32::NamedMutex;

use super::scratch::{Holder, Scratch, request};
use super::{AlsoListed, Arrival, Host, Wait, Waited, pool_name};
use crate::console::Console;
use crate::slots::{BuilderPool, Pool, Survey, ThisGate};

/// The gate that waits, under a pid of its own so that this test process is another live gate, and what it waits with.
struct Waiting {
    scratch: Scratch,
    request: RunRequest,
    process: ThisGate,
    gate: ThisGate,
    survey: Survey,
    console: Console,
}

/// A pool of `slots` slots of the builder whose id is `id`.
fn pool(id: &str, slots: u32) -> BuilderPool {
    let id = Some(PoolId::parse(id).expect("8 lower-case hex digits are a pool id"));
    BuilderPool { slots, id }
}

/// The first builder's pool of `slots` slots.
fn mac(slots: u32) -> BuilderPool {
    pool("1f0efc62", slots)
}

/// The second builder's pool of `slots` slots.
fn win(slots: u32) -> BuilderPool {
    pool("0a1b2c3d", slots)
}

/// What a pass ranks a builder that takes `duration` seconds by.
fn taking(duration: f64) -> PassFigures {
    PassFigures {
        figures: BuilderFigures {
            duration: Some(duration),
            ..PassFigures::ALIKE.figures
        },
        ..PassFigures::ALIKE
    }
}

impl Waiting {
    /// The gate of the test `name`, which has a state root of its own.
    fn new(name: &str) -> Waiting {
        let request = request(Slot::Heavy);
        let read = || ThisGate::read(&request).expect("this process's start can be read");
        let (process, mut gate) = (read(), read());
        gate.pid = 4243;
        Waiting {
            scratch: Scratch::new(name),
            survey: Survey::new(&gate),
            request,
            process,
            gate,
            console: Console::new(),
        }
    }

    /// Holds the slots `slots` of `pool`, as other gates hold them.
    fn hold(&self, pool: BuilderPool, slots: std::ops::Range<u32>) -> Vec<Holder> {
        slots
            .map(|slot| Holder::take(self.scratch.name(Pool::Remote(pool).object(slot))))
            .collect()
    }

    /// Writes the ticket of an earlier live gate that waits for both `first` and `second`.
    fn earlier_ticket(&self, first: BuilderPool, second: BuilderPool) {
        let (pid, start_ms) = (self.process.pid, self.process.start_ms);
        let ticket = Ticket {
            kind: TicketKind::Heavy,
            arrived: 1,
            pid,
            start_ms,
            holds: false,
            lends_closed: false,
            heavies_held: false,
            alone: false,
            remote: Some(true),
            pool: Some(pool_name(first)),
            also_pools: vec![pool_name(second)],
            pinned: None,
            reason: None,
            expected: None,
        };
        let path = v1::ticket_path(self.scratch.path(), pid, start_ms);
        v1::write_ticket(&path, &ticket).expect("the ticket can be written");
    }

    /// The index of the pool the gate takes a slot of on one pass over `first`, its own, then `second`, each with what it is
    /// ranked by; `None` when it takes none.
    fn takes(&mut self, first: (BuilderPool, PassFigures), second: (BuilderPool, PassFigures)) -> Option<usize> {
        let arrival = Arrival {
            gate: &self.gate,
            request: &self.request,
            queued: Instant::now(),
            arrived: 100,
            builder: Some("mac-1"),
            after_fallback: false,
            under: None,
            expected: None,
        };
        let host = Host {
            processors: 4,
            interrupt: None,
        };
        let also = [AlsoListed {
            pool: second.0,
            alias: "win-1",
            ranks: second.1,
        }];
        let listed = (Pool::Remote(first.0), first.1, &also[..]);
        let mut wait = Wait::queue_listed(&self.scratch.root, listed, arrival, host, &mut self.console);
        let ended = wait.pass(&mut self.survey, &mut self.console);
        wait.end(&mut self.console);
        match ended {
            Some(Waited::Taken { pool, .. }) => Some(pool),
            Some(_) => unreachable!("one pass of this wait takes a slot or goes on"),
            None => None,
        }
    }
}

#[test]
fn a_pass_takes_the_roomier_pool_whichever_is_listed_first() {
    let mut waiting = Waiting::new("pass-roomier");
    let (last, roomy) = ((mac(2), taking(100.0)), (win(6), taking(140.0)));
    assert_eq!(waiting.takes(last, roomy), Some(1), "the first pool's last two slots are spared");
    assert_eq!(waiting.takes(roomy, last), Some(0), "listed first, it is taken all the same");
    let slower = (win(6), taking(151.0));
    assert_eq!(
        waiting.takes(last, slower),
        Some(0),
        "one past half again the time is not worth the spare"
    );
}

#[test]
fn a_pass_whose_first_pool_filled_takes_the_other_whatever_its_time() {
    let mut waiting = Waiting::new("pass-filled");
    let held = waiting.hold(mac(1), 0..1);
    // The first pool reads full by a gate that holds it: with nobody ahead a pass may try it, but only after the other.
    assert_eq!(waiting.takes((mac(1), taking(10.0)), (win(1), taking(1000.0))), Some(1));
    drop(held);
    assert_eq!(
        waiting.takes((mac(1), taking(1000.0)), (win(1), taking(10.0))),
        Some(1),
        "both free, the faster"
    );
}

#[test]
fn an_earlier_waiter_in_both_pools_keeps_the_one_free_slot() {
    let mut waiting = Waiting::new("pass-ahead");
    waiting.earlier_ticket(mac(1), win(2));
    let held = waiting.hold(mac(1), 0..1);
    let first = (mac(1), taking(100.0));
    assert_eq!(waiting.takes(first, (win(2), taking(100.0))), Some(1), "two free, one for each");
    let second = waiting.hold(win(2), 0..1);
    assert_eq!(
        waiting.takes(first, (win(2), taking(100.0))),
        None,
        "the one free slot is the earlier gate's"
    );
    drop((held, second));
}

#[test]
fn a_last_slot_is_taken_when_the_other_pool_is_full() {
    let mut waiting = Waiting::new("pass-last-slot");
    let held = waiting.hold(win(6), 0..6);
    let roomy = (win(6), taking(100.0));
    assert_eq!(waiting.takes((mac(1), taking(100.0)), roomy), Some(0), "nothing roomier is free");
    assert_eq!(waiting.takes(roomy, (mac(1), taking(100.0))), Some(1), "listed second too");
    drop(held);
}

#[test]
fn with_nobody_ahead_a_pool_that_reads_full_is_still_tried_for_a_dead_gate_s_slot() {
    let mut waiting = Waiting::new("pass-dead-gate");
    let held = waiting.hold(mac(1), 0..1);
    // Open but owned by nobody, as a gate that died holding it leaves it: a probe reads it busy.
    let left = NamedMutex::open(&waiting.scratch.name(Pool::Remote(win(1)).object(0))).expect("the slot can be opened");
    let (first, second) = ((mac(1), taking(100.0)), (win(1), taking(100.0)));
    assert_eq!(waiting.takes(first, second), Some(1));
    waiting.earlier_ticket(mac(1), win(1));
    assert_eq!(waiting.takes(first, second), None, "with a gate ahead it is that gate's");
    drop((left, held));
}

//! Traces of the real slot engine for `src/engine/Slotq.model/`.
//!
//! Each script drives a `SlotArray` through its public operations and records what its
//! public accessors show after every step, and which tasks are parked. `testing/tlc.sh` sets
//! `SLOTQ_TRACES` to a directory, gets the traces there as a TLA+ module, and lets TLC check
//! that each one is a behaviour of the model (`replay/SlotqReplay.tla`). Without it, this
//! test only checks which scripts poison the queue.

use std::fs;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::task::{Context, Wake, Waker};

use iotgt::engine::slotq::{SlotArray, SlotState, Violation};

/// The slots of every trace: `NSlots` of `replay/Replay.cfg`.
const NSLOTS: u16 = 2;

/// One call: the method, and its tag (unused by the two claims).
type Op = (&'static str, u16);

/// A task of the engine's user: whether it is parked, that is polled to `Pending` and not
/// woken since.
#[derive(Default)]
struct Task(AtomicBool);

impl Wake for Task {
    fn wake(self: Arc<Self>) {
        self.0.store(false, Relaxed);
    }
}

/// One poll of `fut` by `task`. `await_tag` and `await_command` keep no state between polls,
/// so a new future per poll is what a task that keeps its future sees.
fn poll<T>(task: &Arc<Task>, fut: impl Future<Output = T>) {
    let waker = Waker::from(task.clone());
    let pending = pin!(fut)
        .poll(&mut Context::from_waker(&waker))
        .is_pending();
    task.0.store(pending, Relaxed);
}

/// Run `script` on a new engine. Returns its first violation, and one TLA+ record per step.
fn run(script: &[Op]) -> (Option<Violation>, Vec<String>) {
    let a: SlotArray<()> = SlotArray::new(NSLOTS, 4096, ());
    let recv = Arc::new(Task::default());
    let slot_tasks = [(); NSLOTS as usize].map(|()| Arc::new(Task::default()));
    let mut steps = Vec::new();
    for &(op, tag) in script {
        match op {
            "claim_tag" => _ = a.claim_tag(),
            "await_tag" => poll(&recv, a.await_tag()),
            "submit" => a.submit(tag, ()),
            "stash_cmd" => a.stash_cmd(tag, ()),
            "respond_receiving" => _ = a.respond_receiving(tag),
            "await_command" => poll(&slot_tasks[usize::from(tag)], a.await_command(tag)),
            "begin_respond" => _ = a.begin_respond(tag),
            "release_tag" => a.release_tag(tag),
            _ => panic!("no such op: {op}"),
        }
        let states: Vec<String> = (0..NSLOTS)
            .map(|t| format!("{:?}", format!("{:?}", a.slot(t).state())))
            .collect();
        let parked: Vec<String> = std::iter::once(&recv)
            .chain(&slot_tasks)
            .map(|task| task.0.load(Relaxed).to_string().to_uppercase())
            .collect();
        let viol = a.violation().map_or(String::new(), |v| {
            format!("{}, {:?}, {:?}", v.tag, v.op, format!("{:?}", v.found))
        });
        steps.push(format!(
            "[op |-> {op:?}, tag |-> {tag}, state |-> <<{}>>, executing |-> {}, free |-> {}, parked |-> <<{}>>, viol |-> <<{viol}>>]",
            states.join(", "),
            a.executing(),
            a.free_tags(),
            parked.join(", "),
        ));
    }
    (a.violation(), steps)
}

/// The calls that take slot 0 from Free to `state`. The first claim gets tag 0.
fn reach(state: SlotState) -> Vec<Op> {
    match state {
        SlotState::Free => vec![],
        SlotState::Receiving => vec![("claim_tag", 0)],
        SlotState::Ready => vec![("claim_tag", 0), ("submit", 0)],
        SlotState::Executing => vec![("claim_tag", 0), ("submit", 0), ("await_command", 0)],
        SlotState::Responding => vec![("claim_tag", 0), ("respond_receiving", 0)],
    }
}

fn trace(legal: bool, steps: &[String]) -> String {
    format!(
        "[legal |-> {}, steps |-> <<\n  {}>>]",
        if legal { "TRUE" } else { "FALSE" },
        steps.join(",\n  ")
    )
}

fn module(traces: &[String]) -> String {
    format!(
        "---- MODULE SlotqTraces ----\nTraces == <<\n{}>>\n====\n",
        traces.join(",\n")
    )
}

#[test]
fn slot_engine_traces() {
    use SlotState::*;
    let legal: [&[Op]; 3] = [
        // A whole lifecycle; the slot task parks first, and the submit wakes it. The tag released
        // last is claimed first.
        &[
            ("await_command", 0),
            ("claim_tag", 0),
            ("submit", 0),
            ("await_command", 0),
            ("begin_respond", 0),
            ("release_tag", 0),
            ("claim_tag", 0),
        ],
        // Respond while receiving.
        &[
            ("claim_tag", 0),
            ("stash_cmd", 0),
            ("respond_receiving", 0),
            ("release_tag", 0),
        ],
        // Backpressure: the freelist is exhausted, the claim parks, a release lets it go on.
        &[
            ("claim_tag", 0),
            ("claim_tag", 0),
            ("claim_tag", 0),
            ("submit", 0),
            ("await_tag", 0),
            ("await_command", 0),
            ("begin_respond", 0),
            ("release_tag", 0),
            ("await_tag", 0),
        ],
    ];
    let mut traces = Vec::new();
    let mut wrong = Vec::new();
    for script in legal {
        let (violation, steps) = run(script);
        assert_eq!(violation, None, "{script:?}");
        if wrong.is_empty() {
            // The lifecycle with its begin_respond left out: Executing -> Free.
            wrong = steps.clone();
            wrong.retain(|s| !s.contains("begin_respond"));
        }
        traces.push(trace(true, &steps));
    }
    for (op, needs) in [
        ("submit", Receiving),
        ("stash_cmd", Receiving),
        ("respond_receiving", Receiving),
        ("begin_respond", Executing),
        ("release_tag", Responding),
    ] {
        for found in [Free, Receiving, Ready, Executing, Responding] {
            if found == needs {
                continue;
            }
            // The second refused call must not replace the first violation.
            let mut script = reach(found);
            script.extend([(op, 0), ("submit", 1)]);
            let (violation, steps) = run(&script);
            assert_eq!(violation, Some(Violation { tag: 0, op, found }));
            traces.push(trace(false, &steps));
        }
    }
    // A refused call ends a parked claim.
    let (violation, steps) = run(&[
        ("claim_tag", 0),
        ("claim_tag", 0),
        ("await_tag", 0),
        ("release_tag", 0),
        ("await_tag", 0),
    ]);
    assert!(violation.is_some());
    traces.push(trace(false, &steps));

    if let Some(dir) = std::env::var_os("SLOTQ_TRACES") {
        let dir = Path::new(&dir);
        fs::create_dir_all(dir.join("wrong")).unwrap();
        fs::write(dir.join("SlotqTraces.tla"), module(&traces)).unwrap();
        fs::write(
            dir.join("wrong/SlotqTraces.tla"),
            module(&[trace(false, &wrong)]),
        )
        .unwrap();
    }
}

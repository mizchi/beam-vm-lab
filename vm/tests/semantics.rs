use actor_vm::{Failure, Image, Pid, Reason, Vm};
use std::num::NonZeroUsize;

fn machine(quantum: usize) -> Vm {
    Vm::new(NonZeroUsize::new(quantum).unwrap())
}

fn install(vm: &mut Vm, src: &str) {
    vm.install(Image::parse(src).unwrap()).unwrap();
}

fn until_idle(vm: &mut Vm) {
    for _ in 0..128 {
        if vm.dispatch().is_none() {
            return;
        }
    }
    panic!("expected the VM to become idle");
}

#[test]
fn infinite_guest_cannot_starve_another_and_registers_survive_preemption() {
    let mut vm = machine(2);
    install(&mut vm, "module 1 1 0\njump 0");
    install(
        &mut vm,
        "module 2 1 0\nconst 40\naddi 1\naddi 1\nemit 7\nhalt",
    );
    let spinner = vm.spawn(1).unwrap();
    let worker = vm.spawn(2).unwrap();
    for expected in [spinner, worker, spinner, worker] {
        let slice = vm.dispatch().unwrap();
        assert_eq!((slice.pid, slice.instructions), (expected, 2));
    }
    let output = vm.take_output();
    assert_eq!((output[0].from, output[0].value), (worker, 42));
}

#[test]
fn waiting_selectively_preserves_other_messages_and_only_wakes_once() {
    let mut vm = machine(8);
    install(
        &mut vm,
        "module 1 1 0\nrecv 2\nemit 2\nrecv 1\nemit 1\nrecv 1\nemit 1\nhalt",
    );
    let pid = vm.spawn(1).unwrap();
    until_idle(&mut vm);
    assert!(vm.send(pid, 1, 3) && vm.send(pid, 1, 4));
    assert!(vm.dispatch().is_none());
    assert!(vm.send(pid, 2, 5) && vm.send(pid, 2, 6));
    until_idle(&mut vm);
    let values: Vec<_> = vm.take_output().iter().map(|e| e.value).collect();
    assert_eq!(values, [5, 3, 4]);
    assert!(!vm.send(pid, 1, 99));
}

#[test]
fn ten_thousand_parked_processes_only_schedule_the_addressed_one() {
    let mut vm = machine(4);
    install(&mut vm, "module 1 1 0\nrecv 1\nemit 1\nhalt");
    let pids: Vec<_> = (0..10_000).map(|_| vm.spawn(1).unwrap()).collect();
    for &pid in &pids {
        let slice = vm.dispatch().unwrap();
        assert_eq!((slice.pid, slice.instructions), (pid, 1));
    }
    assert_eq!(vm.live_processes(), 10_000);
    assert!(vm.dispatch().is_none());
    let last = *pids.last().unwrap();
    assert!(vm.send(last, 1, 42));
    assert_eq!(vm.dispatch().unwrap().pid, last);
    assert!(vm.dispatch().is_none());
    assert_eq!(vm.take_output()[0].value, 42);
}

const COUNTER: &str = include_str!("../programs/counter-v1.avm");

#[test]
fn local_jump_keeps_its_code_when_a_new_process_enters_the_new_generation() {
    let mut vm = machine(1);
    install(&mut vm, "module 4 1 0\nconst 40\naddi 2\nemit 5\njump 1");
    let old = vm.spawn(4).unwrap();
    assert_eq!(vm.dispatch().unwrap().pid, old);
    install(&mut vm, "module 4 1 0\nconst 999\nemit 6\nhalt");
    let new = vm.spawn(4).unwrap();
    for _ in 0..10 {
        vm.dispatch().unwrap();
    }
    let outputs: Vec<_> = vm
        .take_output()
        .iter()
        .map(|e| (e.from, e.tag, e.value))
        .collect();
    assert_eq!(outputs, [(old, 5, 42), (new, 6, 999), (old, 5, 44)]);
    assert!(!vm.soft_purge(4));
}

#[test]
fn incompatible_or_overflowing_migrations_keep_the_old_state_and_mailbox() {
    for bad in [
        "module 2 3 0\nhalt",
        "module 2 3 0\nmigrate 1 9223372036854775807\nhalt",
    ] {
        let mut vm = machine(1);
        install(&mut vm, COUNTER);
        let pid = vm.spawn(2).unwrap();
        until_idle(&mut vm);
        install(&mut vm, bad);
        assert!(vm.install(Image::parse(COUNTER).unwrap()).is_err());
        assert!(vm.send(pid, 10, 2) && vm.send(pid, 10, 3));
        until_idle(&mut vm);
        let replies: Vec<_> = vm
            .take_output()
            .iter()
            .map(|e| (e.from, e.tag, e.value))
            .collect();
        assert_eq!(replies, [(pid, 20, 2), (pid, 20, 5)]);
        assert!(!vm.soft_purge(2));
        assert!(vm.revert_if_unused(2));
        install(&mut vm, include_str!("../programs/counter-v2.avm"));
        assert!(vm.send(pid, 10, 1) && vm.send(pid, 10, 1));
        until_idle(&mut vm);
        let values: Vec<_> = vm.take_output().iter().map(|e| (e.tag, e.value)).collect();
        assert_eq!(values, [(20, 6), (21, 7)]);
        assert!(!vm.revert_if_unused(2));
        assert!(vm.soft_purge(2));
    }
}

#[test]
fn immediately_exiting_child_delivers_one_down_with_its_pid_and_reason() {
    for (last_op, reason) in [("halt", 0), ("fail", 1)] {
        let mut vm = machine(1);
        install(
            &mut vm,
            "module 1 1 0\nspawn_watch 2\nemit 1\nrecv down\nemit 2\nrecv down\nhalt",
        );
        install(&mut vm, &format!("module 2 1 0\n{last_op}"));
        let parent = vm.spawn(1).unwrap();
        until_idle(&mut vm);
        let output = vm.take_output();
        assert_eq!(output.len(), 2);
        assert_eq!(output[0].peer, output[1].peer);
        assert_eq!((output[1].from, output[1].value), (parent, reason));
        assert_eq!(vm.live_processes(), 1);
    }
}

#[test]
fn loader_rejects_bad_control_flow_before_installation() {
    for body in ["jump 2", "const 7", "jz 2\nhalt", "unknown\nhalt"] {
        assert!(Image::parse(&format!("module 1 1 0\n{body}")).is_err());
    }
}

const BROKER: &str = include_str!("../../gateway/programs/broker-v1.avm");
const WORKER: &str = include_str!("../../gateway/programs/counter.avm");

fn paused_worker(vm: &mut Vm) -> Pid {
    install(vm, BROKER);
    install(vm, WORKER);
    let worker = vm.spawn(11).unwrap();
    assert!(vm.bind(1, worker) && vm.pause(worker));
    worker
}

#[test]
fn disconnect_abandons_only_its_reply_and_does_not_replay_or_undo_sent_work() {
    let mut vm = machine(2);
    let worker = paused_worker(&mut vm);
    let first = vm.spawn(10).unwrap();
    let second = vm.spawn(10).unwrap();
    let gone = vm.request(first, 1, 7).unwrap();
    let live = vm.request(second, 1, 3).unwrap();
    until_idle(&mut vm);
    assert_eq!(vm.outstanding(worker), 2);
    assert!(vm.kill(first));
    assert_eq!(vm.outstanding(worker), 1);
    let abandoned = vm.take_responses();
    assert_eq!(abandoned.len(), 1);
    assert_eq!(abandoned[0].request, gone);
    assert_eq!(
        abandoned[0].result.unwrap_err(),
        Failure {
            pid: first,
            reason: Reason::Killed
        }
    );
    assert!(vm.resume(worker));
    until_idle(&mut vm);
    let replies = vm.take_responses();
    assert_eq!(replies.len(), 1);
    assert_eq!((replies[0].request, replies[0].result), (live, Ok(10)));
    assert_eq!(vm.outstanding(worker), 0);
}

#[test]
fn rejected_pending_upgrade_keeps_the_old_callback_and_both_request_handles() {
    let mut vm = machine(4);
    let worker = paused_worker(&mut vm);
    let broker = vm.spawn(10).unwrap();
    let request = vm.request(broker, 1, 9).unwrap();
    until_idle(&mut vm);
    install(
        &mut vm,
        &BROKER
            .replace("module 10 1", "module 10 99")
            .replace("reply 1", "reply 99"),
    );
    assert!(!vm.upgrade_pending(broker));
    assert!(vm.resume(worker));
    until_idle(&mut vm);
    let replies = vm.take_responses();
    assert_eq!(replies.len(), 1);
    assert_eq!(
        (replies[0].request, replies[0].tag, replies[0].result),
        (request, 1, Ok(9))
    );
}

#[test]
fn reply_before_exit_is_terminal_and_a_later_call_observes_the_dead_pid() {
    let mut vm = machine(8);
    install(&mut vm, "module 11 1 0\nrecv 1\nreply 1\nfail");
    let worker = vm.spawn(11).unwrap();
    let first = vm.request(worker, 1, 7).unwrap();
    until_idle(&mut vm);
    let later = vm.request(worker, 1, 1).unwrap();
    let replies = vm.take_responses();
    assert_eq!(replies.len(), 2);
    assert_eq!((replies[0].request, replies[0].result), (first, Ok(7)));
    assert_eq!(replies[1].request, later);
    assert_eq!(
        replies[1].result.unwrap_err(),
        Failure {
            pid: worker,
            reason: Reason::NoProcess
        }
    );
}

#[test]
fn an_idle_broker_pins_v1_and_delays_installing_the_third_generation() {
    let mut vm = machine(8);
    let worker = paused_worker(&mut vm);
    let broker = vm.spawn(10).unwrap();
    until_idle(&mut vm);
    let v2 = include_str!("../../gateway/programs/broker-v2.avm");
    let v3 = v2
        .replace("module 10 2", "module 10 3")
        .replace("migrate 1 0", "migrate 2 0");
    install(&mut vm, v2);
    assert!(!vm.upgrade_pending(broker));
    assert!(!vm.soft_purge(10));
    assert!(vm.install(Image::parse(&v3).unwrap()).is_err());
    assert!(vm.resume(worker));
    let req = vm.request(broker, 1, 1).unwrap();
    until_idle(&mut vm);
    let replies = vm.take_responses();
    assert_eq!(replies.len(), 1);
    assert_eq!(
        (replies[0].request, replies[0].tag, replies[0].result),
        (req, 2, Ok(1))
    );
    assert!(vm.soft_purge(10));
    install(&mut vm, &v3);
}

#[test]
fn a_counter_outlives_its_supervisor_but_has_no_replacement_on_later_failure() {
    let mut vm = machine(8);
    install(&mut vm, WORKER);
    install(
        &mut vm,
        include_str!("../../gateway/programs/supervisor.avm"),
    );
    let supervisor = vm.spawn(12).unwrap();
    until_idle(&mut vm);
    let worker = vm.take_output()[0].peer;
    assert!(vm.kill(supervisor));
    let req = vm.request(worker, 1, 7).unwrap();
    until_idle(&mut vm);
    let reply = vm.take_responses()[0];
    assert_eq!((reply.request, reply.result), (req, Ok(7)));
    assert!(vm.kill(worker));
    until_idle(&mut vm);
    assert_eq!(vm.live_processes(), 0);
    assert!(vm.take_output().is_empty());
}

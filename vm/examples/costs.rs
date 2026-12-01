use actor_vm::{Image, Vm};
use std::hint::black_box;
use std::num::NonZeroUsize;
use std::time::{Duration, Instant};

fn xorshift32(mut x: u32, iterations: usize) -> u32 {
    for _ in 0..iterations {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
    }
    x
}

fn report(label: &str, times: &[f64]) {
    let mut ordered = times.to_vec();
    ordered.sort_by(f64::total_cmp);
    println!(
        "{label} median={:.2} samples={times:.2?}",
        ordered[ordered.len() / 2]
    );
}

fn arithmetic() {
    let n = 3_000_000;
    let mut times = Vec::new();
    for round in 0..8 {
        let start = Instant::now();
        let checksum = black_box(xorshift32(black_box(1), black_box(n)));
        let elapsed = start.elapsed();
        assert_eq!(checksum, 3_066_713_987);
        if round > 0 {
            times.push(elapsed.as_nanos() as f64 / n as f64);
        }
    }
    report("native xorshift32 ns/iteration", &times);
}

// Same one-shot kernel. No externally visible state change occurs inside the loop.
const LOWERED: &str =
    "module 1 1 0\nrecv 1\nstore\nload\njz 8\nload\naddi -1\nstore\njump 2\nload\nemit 7\nhalt";
const REGISTER: &str = "module 1 1 0\nrecv 1\njz 4\naddi -1\njump 1\nemit 7\nhalt";

fn countdown(program: &str, n: usize, expected_steps: usize) -> f64 {
    let mut vm = Vm::new(NonZeroUsize::new(64).unwrap());
    vm.install(Image::parse(program).unwrap()).unwrap();
    let pid = vm.spawn(1).unwrap();
    assert!(vm.send(pid, 1, n as i64));
    let start = Instant::now();
    let mut steps = 0;
    while let Some(slice) = vm.dispatch() {
        steps += slice.instructions;
    }
    let elapsed = start.elapsed();
    assert_eq!(steps, expected_steps);
    let output = vm.take_output();
    assert_eq!(output.len(), 1);
    assert_eq!(
        (output[0].from, output[0].tag, output[0].value),
        (pid, 7, 0)
    );
    elapsed.as_nanos() as f64 / n as f64
}

fn lowering() {
    let n = 200_000;
    let programs = [(LOWERED, 6 * n + 7), (REGISTER, 3 * n + 4)];
    let mut times = [Vec::new(), Vec::new()];
    for round in 0..8 {
        for offset in 0..2 {
            let index = (round + offset) % 2;
            let (program, steps) = programs[index];
            let ns = countdown(program, n, steps);
            if round > 0 {
                times[index].push(ns);
            }
        }
    }
    report("VM state loads ns/decrement", &times[0]);
    report("VM register ns/decrement", &times[1]);
}

fn tag_lookup(backlog: usize) {
    let mut vm = Vm::new(NonZeroUsize::new(64).unwrap());
    vm.install(Image::parse("module 1 1 0\nrecv 1\nadd\nemit 1\njump 0").unwrap())
        .unwrap();
    let pid = vm.spawn(1).unwrap();
    assert_eq!(vm.dispatch().unwrap().instructions, 1);
    for _ in 0..backlog {
        assert!(vm.send(pid, 0, 42));
    }
    assert!(vm.dispatch().is_none());
    let mut times = Vec::new();
    for round in 0..8 {
        let start = Instant::now();
        for _ in 0..1000 {
            assert!(vm.send(pid, 1, 1));
            vm.dispatch().unwrap();
        }
        let elapsed = start.elapsed();
        let replies = vm.take_output();
        assert_eq!(replies.len(), 1000);
        assert_eq!(replies.last().unwrap().value, (round + 1) * 1000);
        if round > 0 {
            times.push(elapsed.as_nanos() as f64 / 1000.0);
        }
    }
    report(&format!("VM recv backlog={backlog} ns/request"), &times);
}

fn probe(quantum: usize) {
    const COUNT: u32 = 2000;
    const PERIOD: Duration = Duration::from_micros(100);
    let mut vm = Vm::new(NonZeroUsize::new(quantum).unwrap());
    for text in [
        "module 1 1 0\nrecv 1\nsend 2\njump 0",
        "module 2 1 0\njump 0",
    ] {
        vm.install(Image::parse(text).unwrap()).unwrap();
    }
    let echo = vm.spawn(1).unwrap();
    assert_eq!(vm.dispatch().unwrap().pid, echo);
    let spinner = vm.spawn(2).unwrap();
    // The wakeup queues echo directly behind a runnable spinner.
    assert!(vm.send(echo, 1, -1));
    let ahead = vm.dispatch().unwrap();
    assert_eq!((ahead.pid, ahead.instructions), (spinner, quantum));
    assert_eq!(vm.dispatch().unwrap().pid, echo);
    assert_eq!(vm.take_output()[0].value, -1);

    let mut sent = 0;
    let mut delays = Vec::with_capacity(COUNT as usize);
    let mut spin_steps = 0;
    let start = Instant::now();
    while delays.len() < COUNT as usize {
        let now = start.elapsed();
        assert!(now < Duration::from_secs(10), "missing replies");
        // Absolute deadlines: a long slice must not move the next request's due time.
        while sent < COUNT && PERIOD * sent <= now {
            assert!(vm.send(echo, 1, i64::from(sent)));
            sent += 1;
        }
        let slice = vm.dispatch().unwrap();
        if slice.pid == spinner {
            spin_steps += slice.instructions;
        } else {
            let observed = start.elapsed();
            for msg in vm.take_output() {
                let sequence = delays.len() as u32;
                assert_eq!(
                    (msg.from, msg.tag, msg.value),
                    (echo, 2, i64::from(sequence))
                );
                delays.push(observed - PERIOD * sequence);
            }
        }
    }
    let elapsed = start.elapsed();
    delays.sort_unstable();
    let us = |d: Duration| d.as_secs_f64() * 1e6;
    let p99 = delays[(COUNT as usize * 99).div_ceil(100) - 1];
    println!(
        "VM q={quantum} ahead_steps={} replies={COUNT} p99_us={:.2} max_us={:.2} over_100us={} spin_Msteps/s={:.2}",
        ahead.instructions,
        us(p99),
        us(*delays.last().unwrap()),
        delays.iter().filter(|d| **d > PERIOD).count(),
        spin_steps as f64 / elapsed.as_secs_f64() / 1e6,
    );
}

fn main() {
    arithmetic();
    lowering();
    for backlog in [0, 1024, 8192] {
        tag_lookup(backlog);
    }
    let quanta = [4, 64, 4096];
    for round in 0..quanta.len() {
        for offset in 0..quanta.len() {
            probe(quanta[(round + offset) % quanta.len()]);
        }
    }
}

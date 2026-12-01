use actor_vm::{Image, ModuleId, Output, Vm};
use std::{env, fs, num::NonZeroUsize, path::Path};

fn install(vm: &mut Vm, path: &Path) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let image = Image::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    vm.install(image).map_err(str::to_string)
}

fn run(vm: &mut Vm, limit: usize) {
    for _ in 0..limit {
        if vm.dispatch().is_none() {
            break;
        }
    }
}

fn values(events: &[Output]) -> Vec<(u16, i64)> {
    events.iter().map(|e| (e.tag, e.value)).collect()
}

fn demo(dir: &Path) -> Result<(), String> {
    let mut vm = Vm::new(NonZeroUsize::new(4).unwrap());
    for file in ["spinner.avm", "counter-v1.avm", "supervisor.avm"] {
        install(&mut vm, &dir.join(file))?;
    }
    let spinner = vm.spawn(3)?;
    let supervisor = vm.spawn(1)?;
    let busy = vm.dispatch().unwrap();
    assert_eq!((busy.pid, busy.instructions), (spinner, 4));
    assert_eq!(vm.dispatch().unwrap().pid, supervisor);
    run(&mut vm, 32);
    let start = vm.take_output();
    let child = start[0].peer;
    assert_eq!(values(&start), [(1, i64::from(child.number())), (2, 7)]);
    assert!(
        start
            .iter()
            .all(|e| e.from == supervisor && e.peer == child)
    );
    println!("preemption: spinner used 4 instructions; child replied 7 to its supervisor");

    install(&mut vm, &dir.join("counter-v2.avm"))?;
    assert!(!vm.soft_purge(2));
    assert!(vm.send(child, 10, 2) && vm.send(child, 10, 3));
    run(&mut vm, 32);
    let replies = vm.take_output();
    assert_eq!(values(&replies), [(20, 9), (21, 12)]);
    assert!(replies.iter().all(|e| e.from == child));
    assert!(vm.soft_purge(2));
    println!(
        "upgrade: pid={} v1 replied 9, v2 replied 12; old code reclaimed",
        child.number()
    );

    assert!(vm.send(child, 10, i64::MAX) && vm.send(child, 10, 99));
    run(&mut vm, 32);
    let restart = vm.take_output();
    let fresh = restart[1].peer;
    assert_ne!(child, fresh);
    assert_eq!(values(&restart), [(3, 2), (1, i64::from(fresh.number()))]);
    assert_eq!(restart[0].peer, child);
    assert!(!vm.send(child, 10, 1) && vm.send(fresh, 10, 1));
    run(&mut vm, 32);
    assert_eq!(values(&vm.take_output()), [(21, 1)]);
    println!(
        "supervision: DOWN overflow for pid={}; new pid={} replied 1",
        child.number(),
        fresh.number()
    );

    assert!(vm.send(fresh, 10, i64::MAX));
    run(&mut vm, 32);
    assert_eq!(values(&vm.take_output()), [(3, 2)]);
    assert_eq!(vm.live_processes(), 1);
    assert_eq!(vm.dispatch().unwrap().pid, spinner);
    println!("second crash: supervisor exhausted its one restart; spinner still running");
    Ok(())
}

fn main() -> Result<(), String> {
    let args = env::args().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [command, dir] if command == "demo" => demo(Path::new(dir)),
        [command, entry, slices, files @ ..] if command == "run" && !files.is_empty() => {
            let entry: ModuleId = entry.parse().map_err(|_| "invalid entry module ID")?;
            let slices = slices.parse().map_err(|_| "invalid slice count")?;
            let mut vm = Vm::new(NonZeroUsize::new(4).unwrap());
            for file in files {
                install(&mut vm, Path::new(file))?;
            }
            vm.spawn(entry)?;
            run(&mut vm, slices);
            for e in vm.take_output() {
                println!(
                    "from={} tag={} peer={} value={}",
                    e.from.number(),
                    e.tag,
                    e.peer.number(),
                    e.value
                );
            }
            println!("live={}", vm.live_processes());
            Ok(())
        }
        _ => Err("usage: actor-vm demo DIR | run ENTRY_ID MAX_SLICES MODULE.avm ...".into()),
    }
}

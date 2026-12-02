use actor_vm::{Image, Vm};
use std::num::NonZeroUsize;

// This probe carries only the counter across events. Each call starts a fresh VM.
#[unsafe(no_mangle)]
pub extern "C" fn step(version: u32, saved: i64, delta: i64) -> i64 {
    let mut vm = Vm::new(NonZeroUsize::new(16).unwrap());
    let (program, reply_tag) = match version {
        1 => (include_str!("../../vm/programs/counter-v1.avm"), 20),
        2 => (include_str!("../../vm/programs/counter-v2.avm"), 21),
        _ => unreachable!(),
    };
    let image = Image::parse(program).unwrap();
    vm.install(image).unwrap();
    let pid = vm.spawn(2).unwrap();
    for value in [saved, delta] {
        assert!(vm.send(pid, 10, value));
    }
    while vm.dispatch().is_some() {}
    let replies = vm.take_output();
    assert_eq!(replies.len(), 2);
    assert_eq!(replies[1].tag, reply_tag);
    replies[1].value
}

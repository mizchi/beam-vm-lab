use actor_vm::{Image, Vm};
use std::num::NonZeroUsize;
use std::process::{Command, id};

fn rss_kib() -> Result<i64, Box<dyn std::error::Error>> {
    let sample = Command::new("ps")
        .args(["-o", "rss=", "-p", &id().to_string()])
        .output()?;
    if !sample.status.success() {
        return Err("ps could not read RSS".into());
    }
    Ok(std::str::from_utf8(&sample.stdout)?.trim().parse()?)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut vm = Vm::new(NonZeroUsize::new(4).unwrap());
    vm.install(Image::parse("module 1 1 0\nrecv 1\nhalt")?)?;
    let before = rss_kib()?;
    for _ in 0..10_000 {
        vm.spawn(1)?;
    }
    for _ in 0..10_000 {
        assert_eq!(vm.dispatch().unwrap().instructions, 1);
    }
    assert!(vm.dispatch().is_none());
    assert_eq!(vm.live_processes(), 10_000);
    let after = rss_kib()?;
    println!(
        "idle=10000 ready=0 rss_kib before={before} after={after} delta={}",
        after - before
    );
    Ok(())
}

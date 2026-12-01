#![no_std]

use core::arch::wasm32::unreachable;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo<'_>) -> ! {
    unreachable()
}

#[unsafe(no_mangle)]
pub extern "C" fn abi_version() -> i32 {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn schema() -> i32 {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn migrate(from: i32, state: u64) -> u64 {
    if from != 1 {
        unreachable()
    }
    state
}

#[unsafe(no_mangle)]
pub extern "C" fn step(state: u64, delta: i32) -> u64 {
    if delta < 0 {
        unreachable()
    }
    (state as u32).wrapping_add(delta as u32) as u64
}

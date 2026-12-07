#[cfg(target_os = "vita")]
mod device;
#[cfg(target_os = "vita")]
mod vm;

#[cfg(target_os = "vita")]
#[no_mangle]
pub static sceUserMainThreadStackSize: u32 = 2 * 1024 * 1024;
#[cfg(target_os = "vita")]
#[no_mangle]
pub static _newlib_heap_size_user: u32 = 32 * 1024 * 1024;

fn main() {
    #[cfg(target_os = "vita")]
    device::main();
    #[cfg(not(target_os = "vita"))]
    println!("MRP JIT Probe: host supports oracle/unit tests only; native ARM execution unavailable.");
}

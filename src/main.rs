mod bench;
mod cli;
mod commands;
mod summary;

#[cfg(not(any(feature = "system-allocator", feature = "allocation-meter")))]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    let start = std::thread::Builder::new()
        .name("duel".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(cli::run)
        .expect("无法启动对局线程");
    if let Err(msg) = start.join().unwrap_or_else(|_| Err("内核异常退出".into())) {
        eprintln!("{msg}");
        std::process::exit(1);
    }
}

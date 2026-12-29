use std::process::ExitCode;

/// What Linux gives a main thread. Windows gives 1 MB, which is not enough for a chat.
const STACK: usize = 8 << 20;

fn main() -> std::io::Result<ExitCode> {
    if varuna::was_guard() {
        return Ok(ExitCode::SUCCESS);
    }
    // The name matters: a crash there ends the program, and one in any other thread does not.
    let main = std::thread::Builder::new()
        .name("main".into())
        .stack_size(STACK)
        .spawn(run)?;
    main.join()
        .unwrap_or_else(|crash| std::panic::resume_unwind(crash))
}

fn run() -> std::io::Result<ExitCode> {
    let runtime = tokio::runtime::Runtime::new()?;
    let code = runtime.block_on(varuna::cli::main());
    // Quitting must not wait for the code index or a prompt running on another thread.
    runtime.shutdown_background();
    Ok(code)
}

fn main() -> std::io::Result<std::process::ExitCode> {
    let runtime = tokio::runtime::Runtime::new()?;
    let code = runtime.block_on(varuna::cli::main());
    // Quitting must not wait for the code index or a prompt running on another thread.
    runtime.shutdown_background();
    Ok(code)
}

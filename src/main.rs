//! tyTel entry point.
//!
//! One binary, two roles selected by the first argument:
//! * `tytel bot` — long polling, validation, quality prompts, enqueue;
//! * `tytel worker` — downloads, compression, upload, cache writes.
//!
//! The split matches the Compose services, so the image stays the same
//! and each container runs a single process.

use std::process::ExitCode;

fn main() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("tytel: cannot start the async runtime: {err}");
            return ExitCode::FAILURE;
        }
    };

    let role = std::env::args().nth(1).unwrap_or_else(|| "bot".to_owned());
    let result = match role.as_str() {
        "bot" => runtime.block_on(tytel::bot::main::run()),
        "worker" => runtime.block_on(tytel::worker::main::run()),
        other => {
            eprintln!("tytel: unknown role {other:?}; use `tytel bot` or `tytel worker`");
            return ExitCode::from(2);
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            // Configuration and startup errors are the common case here
            // (bad BOT_TOKEN, unreachable Redis); print them plainly so
            // the container log shows the cause without JSON wrapping.
            eprintln!("tytel: {err}");
            ExitCode::FAILURE
        }
    }
}

//! Standalone binary. No compiler IR, code generator or Wasm engine is involved.
use std::{
    env,
    fs::File,
    io::{self, Read},
    process::ExitCode,
};
use steel_verify::{MAX_MODULE_BYTES, verify};

fn read_module(input: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input
        .take(MAX_MODULE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let path = args.next();
    let cap = match args.next() {
        None => Some(1 << 20),
        Some(value) => value
            .to_str()
            .and_then(|v| v.strip_prefix("--max-stack-bytes="))
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&n| n <= 1 << 20),
    };
    if args.next().is_some() || path.is_none() || cap.is_none() {
        eprintln!("Usage: steel-verify <module.wasm|-> [--max-stack-bytes=N]");
        return ExitCode::from(2);
    }
    let input = match path {
        Some(path) if path != "-" => File::open(path).and_then(read_module),
        _ => read_module(io::stdin().lock()),
    };
    match input
        .map_err(|e| e.to_string())
        .and_then(|bytes| verify(&bytes))
    {
        Ok(report) if cap.is_some_and(|limit| report.max_stack_bytes > limit) => {
            eprintln!(
                "E0505 required shadow stack of {} bytes exceeds host policy",
                report.max_stack_bytes
            );
            ExitCode::FAILURE
        }
        Ok(report) => {
            println!(
                r#"{{"profile":"agent-v1","inputs":{},"memory_pages":{},"max_stack_bytes":{},"block_budget":{}}}"#,
                report.inputs, report.memory_pages, report.max_stack_bytes, report.block_budget
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("E0504 {e}");
            ExitCode::FAILURE
        }
    }
}

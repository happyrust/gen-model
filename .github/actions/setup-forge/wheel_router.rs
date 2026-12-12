// A native cargo executable for maturin, including Windows Command::new("cargo").
// Invoke real Cargo only via Forge (FORGE_CARGO is its absolute, non-wrapper path).
use std::{env, fs::OpenOptions, io::Write, process::{Command, ExitCode}};

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let status = Command::new(env::var_os("GENMODEL_FORGE_BIN").unwrap())
        .args(&args)
        .status().expect("cannot run pinned Forge");
    if status.success() {
        if let Some(command) = args.first().filter(|a| *a == "rustc" || *a == "build") {
            let mut log = OpenOptions::new().create(true).append(true)
                .open(env::var_os("GENMODEL_FORGE_WHEEL_LOG").unwrap()).unwrap();
            writeln!(log, "{}", command.to_string_lossy()).unwrap();
        }
    }
    ExitCode::from(status.code().unwrap_or(1) as u8)
}

use std::process::ExitCode;

fn main() -> ExitCode {
    let result = match std::env::args().nth(1).as_deref() {
        Some("mcp") => newton::mcp::server::run(),
        _ => Ok(()),
    };
    if let Err(problem) = result {
        eprintln!("newton: {problem}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

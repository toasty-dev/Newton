use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let first = std::env::args_os().nth(1);
    let result = if first.as_deref() == Some("mcp".as_ref()) {
        newton::mcp::server::run()
    } else {
        newton::editor::run(first.map(PathBuf::from)).map_err(Into::into)
    };
    if let Err(problem) = result {
        eprintln!("newton: {problem}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#![deny(clippy::print_stdout)]

use std::io::{self, BufWriter, Write};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use figmend_cli::{Cli, Command, build_service_config, execute_non_mcp_command};
use figmend_core::FigmendService;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Command::Mcp(args) => {
            // Strictly never touch stdout outside `figmend_mcp::run_mcp_stdio` so JSON-RPC
            // framing on stdout stays 100% pure.
            let cfg = build_service_config(args.profiles_dir);
            let service = match FigmendService::new(cfg) {
                Ok(svc) => Arc::new(svc),
                Err(err) => {
                    let _ = writeln!(io::stderr().lock(), "figmend mcp startup error: {err}");
                    return ExitCode::from(2);
                }
            };
            if let Err(err) =
                figmend_mcp::run_mcp_stdio_with_mode(service, args.tools_mode.into()).await
            {
                let _ = writeln!(io::stderr().lock(), "figmend mcp error: {err}");
                return ExitCode::from(2);
            }
            ExitCode::SUCCESS
        }
        other => {
            let stdout = io::stdout();
            let mut writer = BufWriter::new(stdout.lock());
            match execute_non_mcp_command(other, &mut writer).await {
                Ok(code) => {
                    if let Err(err) = writer.flush() {
                        let _ = writeln!(io::stderr().lock(), "figmend output error: {err}");
                        return ExitCode::from(2);
                    }
                    code
                }
                Err(err) => {
                    let _ = writer.flush();
                    let _ = writeln!(io::stderr().lock(), "figmend error: {err}");
                    ExitCode::from(2)
                }
            }
        }
    }
}

mod cli_args;
mod collect;
mod command;
mod date_input;
mod shortcut;
mod terminal;
mod workflows;

use cli_args::normalize_arguments;
use std::io::{self, Write};

use agent_dump_core::output::diagnostics;
pub use agent_dump_core::{Error, Result};

fn main() -> std::process::ExitCode {
    let raw_args: Vec<_> = std::env::args_os().collect();
    if let Some(help) = cli_args::subcommand_help(&raw_args) {
        let mut out =
            io::BufWriter::with_capacity(64 * 1024, io::stdout().lock());
        if let Err(error) = write!(out, "{help}").and_then(|()| out.flush())
            && error.kind() != io::ErrorKind::BrokenPipe
        {
            return std::process::ExitCode::FAILURE;
        }
        return std::process::ExitCode::SUCCESS;
    }
    let arguments = normalize_arguments(raw_args);
    let emit = arguments.iter().any(|arg| {
        matches!(
            arg.to_str(),
            Some(
                "--emit-prompt"
                    | "--json"
                    | "--read"
                    | "--read-prompt"
                    | "--mcp"
            )
        )
    });
    let zh = cli_args::language(&arguments);
    let arguments = match shortcut::expand(arguments, zh) {
        Ok(args) => args,
        Err(error) => {
            if emit {
                eprintln!("{error}");
            } else {
                println!("{error}");
            }
            return std::process::ExitCode::FAILURE;
        }
    };
    let zh = cli_args::language(&arguments);
    let args = match cli_args::parse(normalize_arguments(arguments), zh) {
        Ok(args) => args,
        Err(error) => {
            let _ = error.print();
            return std::process::ExitCode::from(
                u8::try_from(error.exit_code())
                    .expect("Clap exit codes are 0 or 2"),
            );
        }
    };
    let emit = args.emit_prompt
        || args.json
        || args.read
        || args.read_prompt
        || args.mcp;
    let zh = args.lang.as_deref().map_or(zh, |lang| lang == "zh");
    let _root_scope = (!args.mcp)
        .then(agent_dump_core::providers::registry::root_snapshot_scope);
    let mut out = io::BufWriter::with_capacity(64 * 1024, io::stdout().lock());
    match command::run(args, &mut out).and_then(|success| {
        out.flush()?;
        Ok(success)
    }) {
        Ok(true) => std::process::ExitCode::SUCCESS,
        Ok(false) => std::process::ExitCode::FAILURE,
        Err(error) => {
            if let Some(error) = error.downcast_ref::<clap::Error>() {
                let _ = error.print();
                return std::process::ExitCode::from(
                    u8::try_from(error.exit_code())
                        .expect("Clap exit codes are 0 or 2"),
                );
            }
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
            {
                return std::process::ExitCode::SUCCESS;
            }
            let diagnostic =
                diagnostics::Diagnostic::unexpected(error.as_ref(), zh)
                    .render(zh);
            if emit {
                eprint!("{diagnostic}");
            } else {
                let _ = write!(out, "{diagnostic}");
                let _ = out.flush();
            }
            std::process::ExitCode::FAILURE
        }
    }
}

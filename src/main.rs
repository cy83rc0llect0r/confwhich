//! confwhich: show which config files a command looked for, which exist,
//! and which it actually opened.

mod filter;
mod parser;
mod report;
mod trace;

use clap::Parser;
use std::io::IsTerminal;
use std::process::ExitCode;

#[derive(Debug, clap::Parser)]
#[command(
    name = "confwhich",
    version,
    about = "Show which configuration files a command looks for, checks, and opens",
    long_about = "Runs the command under strace and reports every configuration file it \
probed: which were opened, which were only checked (stat/access), which were \
missing, and which were permission-denied, in access order.\n\n\
Reports file access only — never whether a value was applied, and never file \
contents or environment variable values."
)]
struct Cli {
    /// Show every file the command touched, not just likely config files.
    #[arg(long)]
    all: bool,

    /// Emit JSON instead of human-readable output.
    #[arg(long)]
    json: bool,

    /// Disable colored output.
    #[arg(long)]
    no_color: bool,

    /// The command to trace, after `--`.
    #[arg(last = true, required = true)]
    command: Vec<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let mut command = cli.command;
    if command.first().map(String::as_str) == Some("--") {
        // `--` itself can be captured by clap's `last` capture; drop it.
        command.remove(0);
    }
    let Some((cmd, args)) = command.split_first() else {
        eprintln!("confwhich: no command given. Usage: confwhich [options] -- <command>");
        return ExitCode::from(2);
    };

    let (cmd, args) = (cmd.as_str(), args.to_vec());

    let outcome = match trace::run(cmd, &args, cli.json) {
        Ok(outcome) => outcome,
        Err(e) => {
            eprintln!("confwhich: {e}");
            return ExitCode::from(127);
        }
    };

    // Parse trace in the command's working directory context.
    let cwd = std::env::current_dir()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut parser = parser::Parser::new(cwd);
    for line in outcome.trace.lines() {
        parser.feed(line);
    }
    parser.finish();

    // Filter to likely config files unless --all.
    let filter_ctx = filter::FilterContext::from_env();
    let shown: Vec<&parser::FileEvent> = parser
        .events()
        .iter()
        .filter(|e| cli.all || filter::is_likely_config(&e.path, &filter_ctx))
        .collect();
    let entries = report::collapse(&shown);

    let color = !cli.no_color && std::io::stdout().is_terminal();
    let style = report::Style { color };
    if cli.json {
        report::print_json(&entries, &command, trace::exit_code(&outcome.status));
    } else {
        report::print_human(&entries, &style, cli.all);
    }

    ExitCode::from(trace::exit_code(&outcome.status) as u8)
}

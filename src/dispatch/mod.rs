//! Route a parsed command line to its handler. Each command group has a
//! submodule; the handlers in `commands/` do the work, and these print it.

use clap::CommandFactory;

use crate::cli::*;
use pm::commands;
use pm::state::paths;

mod agent;
mod config;
mod feat;
mod harness;
mod maintenance;
mod msg;
mod onboard;
mod project;
mod report;
mod scope;
mod serve;
mod state;
mod window;
mod workflow;

/// Write `text` to stdout, formatted for it.
fn print_text(text: &pm::term::Text) {
    print!("{}", pm::term::stdout().render(text));
}

pub fn run(cli: Cli) -> pm::error::Result<()> {
    commands::tool_inbound::record();
    let server = window::tmux_server_from_env();
    let server = server.as_deref();
    match cli.command {
        Commands::Init { path, git, no_main } => project::init(path, git, no_main, server),
        Commands::Register {
            path,
            name,
            r#move,
            no_main,
        } => project::register(path, name, r#move, no_main, server),
        Commands::Onboard { harness } => onboard::run(harness, server),
        Commands::List => project::list(),
        Commands::Open { all: true, .. } => project::open_all(server),
        Commands::Open { project, .. } => project::open(project, server),
        Commands::Close {
            project,
            all,
            force,
            wait,
        } => project::close(project, all, force, wait.duration(), server),
        Commands::Delete {
            project,
            force,
            yes,
            wait,
        } => project::delete(project, force, yes, wait.duration(), server),
        Commands::Notes { name, target } => project::notes(name.or(target.project)),
        Commands::Status { project } => project::status(project, server),
        Commands::Docs { category, target } => project::docs(category, target.project),
        Commands::Harness(cmd) => harness::run(cmd),
        Commands::Agent(cmd) => agent::run(cmd, server),
        Commands::Msg(cmd) => msg::run(cmd, server),
        Commands::Feat(cmd) => feat::run(cmd, server),
        Commands::Doctor { fix, project } => maintenance::doctor(fix, project, server),
        Commands::Update { local, dry_run, .. } => maintenance::update(local, dry_run, server),
        Commands::Restore { projects, imports } => maintenance::restore(projects, imports, server),
        Commands::Migrate(MigrateCommands::Check {
            projects,
            verbose,
            json,
        }) => maintenance::migrate_check(projects, verbose, json, server),
        Commands::State(cmd) => state::run(cmd),
        Commands::Completions { shell } => {
            let mut cmd = Cli::command();
            clap_complete::generate(shell, &mut cmd, "pm", &mut std::io::stdout());
            Ok(())
        }
        Commands::Serve { command, port } => serve::dispatch_serve(command, port, server),
        Commands::Tmux(TmuxCommands::Refresh) => {
            commands::tmux_refresh::refresh(&paths::global_projects_dir()?, server)
        }
        Commands::Tmux(TmuxCommands::Init) => commands::tmux_init::init(server),
        Commands::Tmux(TmuxCommands::Jump { client, target }) => {
            commands::tmux_jump::jump(&paths::global_projects_dir()?, server, &client, &target)
        }
        Commands::Tmux(TmuxCommands::Push) => {
            commands::serve::wake(&pm::state::serve_files::ServeFiles::global()?);
            commands::tmux_push::push(&paths::global_projects_dir()?, server)
        }
        Commands::Tmux(TmuxCommands::Watch) => {
            commands::tmux_watch::watch(&paths::global_projects_dir()?, server)
        }
        Commands::Workflow(cmd) => workflow::run(cmd),
        Commands::Config(cmd) => config::run(cmd),
    }
}

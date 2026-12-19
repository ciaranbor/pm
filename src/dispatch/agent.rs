use pm::commands;
use pm::error::{PmError, Result};
use pm::state::paths;

use super::print_text;
use super::report::{report_agent_op_results, report_restart_all, restart_select};
use super::scope::{project_root, resolve_scope_with_flag};
use super::window::push;
use crate::cli::AgentCommands;

/// Print what a stop or delete did, then end the caller's window if it was
/// among them.
fn report_ended(
    mut ended: commands::agent_stop::Ended,
    op_label: &str,
    server: Option<&str>,
) -> Result<()> {
    let left = ended.left;
    let failed: Vec<String> = ended
        .results
        .iter()
        .zip(&ended.agents)
        .filter(|(r, _)| r.is_err())
        .map(|(_, a)| a.clone())
        .collect();
    let agents = std::mem::take(&mut ended.agents);
    let reported = report_agent_op_results(std::mem::take(&mut ended.results), &agents, op_label);
    std::io::Write::flush(&mut std::io::stdout())?;
    ended.finish(server);
    push();
    reported.map_err(|e| {
        if left == failed.len() {
            let failed: Vec<&str> = failed.iter().map(String::as_str).collect();
            PmError::Agent(format!(
                "{} left running",
                commands::agent_stop::named_agents(&failed)
            ))
        } else {
            e
        }
    })
}

pub(super) fn run(cmd: AgentCommands, server: Option<&str>) -> Result<()> {
    if let AgentCommands::Restart {
        all: true,
        global: true,
        stale,
        force,
        wait,
        ..
    } = cmd
    {
        let (scopes, unread) =
            commands::agent_restart_all::global_scopes(&paths::global_projects_dir()?)?;
        let select = restart_select(stale);
        return report_restart_all(&scopes, unread, select, force, wait.duration(), server);
    }
    let project_root = project_root(&paths::global_projects_dir()?, project(&cmd))?;
    match cmd {
        AgentCommands::Spawn {
            definition,
            name,
            legacy_definition,
            context,
            scope,
            ..
        } => {
            let feature = resolve_scope_with_flag(&project_root, scope)?;
            // `--context -` reads the brief from stdin; any other
            // value is treated as a literal string (no file resolution).
            let context = commands::feat_new::resolve_stdin_context(context.as_deref())?;
            if let Some(positional) = definition {
                let target = spawn_target(positional, name, legacy_definition);
                if let Some(warning) = &target.deprecation {
                    eprintln!("warning: {warning}");
                }
                let SpawnTarget {
                    agent_name,
                    agent_definition,
                    ..
                } = target;
                let (outcome, msg, _) = commands::agent_spawn::agent_spawn(
                    &project_root,
                    &feature,
                    &agent_name,
                    agent_definition.as_deref(),
                    context.as_deref(),
                    server,
                )?;
                if outcome.is_new_window()
                    && let Err(e) =
                        commands::launch_check::check(&project_root, &feature, &agent_name, server)
                {
                    push();
                    return Err(e);
                }
                println!("{msg}");
            } else {
                let mut result =
                    commands::agent_spawn::agent_spawn_all(&project_root, &feature, None, server)?;
                result.confirm_launches(&project_root, &feature, server);
                for msg in &result.successes {
                    println!("{msg}");
                }
                for err in &result.errors {
                    eprintln!("error: {err}");
                }
            }
            push();
            Ok(())
        }
        AgentCommands::Stop {
            names,
            scope,
            force,
            wait,
            ..
        } => {
            let target_scope = resolve_scope_with_flag(&project_root, scope)?;
            let ended = commands::agent_stop::agent_stop_many(
                &project_root,
                &target_scope,
                &names,
                force,
                commands::clean_stop::deadline(wait.duration()),
                server,
            );
            report_ended(ended, "stop", server)
        }
        AgentCommands::Delete {
            names,
            scope,
            force,
            wait,
            ..
        } => {
            let target_scope = resolve_scope_with_flag(&project_root, scope)?;
            let ended = commands::agent_delete::agent_delete_many(
                &project_root,
                &target_scope,
                &names,
                force,
                commands::clean_stop::deadline(wait.duration()),
                server,
            );
            report_ended(ended, "delete", server)
        }
        AgentCommands::Restart {
            names,
            all,
            stale,
            force,
            wait,
            scope,
            ..
        } => {
            let target_scope = resolve_scope_with_flag(&project_root, scope)?;
            if all {
                let scope = commands::agent_restart_all::Scope::of(&project_root, &target_scope)?;
                return report_restart_all(
                    &[scope],
                    Vec::new(),
                    restart_select(stale),
                    force,
                    wait.duration(),
                    server,
                );
            }
            let mut restarted = commands::agent_restart::agent_restart_many(
                &project_root,
                &target_scope,
                &names,
                force,
                true,
                commands::clean_stop::deadline(wait.duration()),
                server,
            );
            restarted.confirm_launches(&project_root, &target_scope, server);
            let failure = restarted.not_up_failure();
            let reported = report_agent_op_results(
                std::mem::take(&mut restarted.results),
                &restarted.agents,
                "restart",
            )
            .map_err(|e| failure.map_or(e, PmError::Agent));
            std::io::Write::flush(&mut std::io::stdout())?;
            restarted.finish(server);
            push();
            reported
        }
        AgentCommands::Definitions { .. } => {
            let home = paths::home_dir().ok();
            print_text(&commands::agent_definitions::definitions(
                &project_root,
                home.as_deref(),
            )?);
            Ok(())
        }
        AgentCommands::List { active, scope, .. } => {
            let feature = resolve_scope_with_flag(&project_root, scope)?;
            print_text(&commands::agent_list::agent_list(
                &project_root,
                &feature,
                active,
            )?);
            Ok(())
        }
        AgentCommands::Log {
            name, lines, scope, ..
        } => {
            let scope = resolve_scope_with_flag(&project_root, scope)?;
            print_text(&commands::agent_log::log(
                &project_root,
                &scope,
                &name,
                usize::from(lines),
            )?);
            Ok(())
        }
        AgentCommands::Mode {
            name, mode, scope, ..
        } => {
            let scope = resolve_scope_with_flag(&project_root, scope)?;
            print!(
                "{}",
                commands::agent_mode::run(&project_root, &scope, &name, mode.as_deref(), server)?
            );
            Ok(())
        }
        AgentCommands::Fork {
            source,
            name,
            scope,
            ..
        } => {
            let feature = resolve_scope_with_flag(&project_root, scope)?;
            let msg =
                commands::agent_fork::agent_fork(&project_root, &feature, &source, &name, server)?;
            let launched = commands::launch_check::check(&project_root, &feature, &name, server);
            push();
            launched?;
            println!("{msg}");
            Ok(())
        }
    }
}

/// Who `pm agent spawn` registers and what it launches, from its positional
/// argument, `--name`, and the deprecated `--agent`.
#[derive(Debug, PartialEq)]
struct SpawnTarget {
    agent_name: String,
    /// `None` lets a registered agent keep its stored definition.
    agent_definition: Option<String>,
    deprecation: Option<String>,
}

fn spawn_target(positional: String, name: Option<String>, legacy: Option<String>) -> SpawnTarget {
    match (name, legacy) {
        (Some(name), _) => SpawnTarget {
            agent_name: name,
            agent_definition: Some(positional),
            deprecation: None,
        },
        (None, Some(legacy)) => SpawnTarget {
            deprecation: Some(format!(
                "--agent is deprecated; run `pm agent spawn {legacy} --name {positional}`"
            )),
            agent_name: positional,
            agent_definition: Some(legacy),
        },
        (None, None) => SpawnTarget {
            agent_name: positional,
            agent_definition: None,
            deprecation: None,
        },
    }
}

/// The project `--project` names, if any.
fn project(cmd: &AgentCommands) -> Option<&str> {
    match cmd {
        AgentCommands::Spawn { target, .. }
        | AgentCommands::Definitions { target }
        | AgentCommands::List { target, .. }
        | AgentCommands::Stop { target, .. }
        | AgentCommands::Delete { target, .. }
        | AgentCommands::Restart { target, .. }
        | AgentCommands::Fork { target, .. }
        | AgentCommands::Mode { target, .. }
        | AgentCommands::Log { target, .. } => target.project.as_deref(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Commands};
    use clap::Parser;

    /// What `pm agent spawn <args>` registers and launches.
    fn spawn(args: &[&str]) -> std::result::Result<SpawnTarget, clap::Error> {
        let cli = Cli::try_parse_from(["pm", "agent", "spawn"].iter().chain(args))?;
        let Commands::Agent(AgentCommands::Spawn {
            definition,
            name,
            legacy_definition,
            ..
        }) = cli.command
        else {
            panic!("not a spawn");
        };
        Ok(spawn_target(definition.unwrap(), name, legacy_definition))
    }

    #[test]
    fn spawn_launches_the_positional_definition_under_name_or_its_own() {
        assert_eq!(
            spawn(&["plain", "--name", "oc"]).unwrap(),
            SpawnTarget {
                agent_name: "oc".into(),
                agent_definition: Some("plain".into()),
                deprecation: None,
            }
        );
        assert_eq!(
            spawn(&["implementer"]).unwrap(),
            SpawnTarget {
                agent_name: "implementer".into(),
                agent_definition: None,
                deprecation: None,
            }
        );
    }

    #[test]
    fn deprecated_agent_flag_keeps_its_meaning_and_names_the_new_form() {
        assert_eq!(
            spawn(&["oc", "--agent", "plain"]).unwrap(),
            SpawnTarget {
                agent_name: "oc".into(),
                agent_definition: Some("plain".into()),
                deprecation: Some(
                    "--agent is deprecated; run `pm agent spawn plain --name oc`".into()
                ),
            }
        );
    }

    #[test]
    fn name_or_agent_without_a_definition_and_both_together_are_refused() {
        assert!(spawn(&["--name", "oc"]).is_err());
        assert!(spawn(&["--agent", "plain"]).is_err());
        assert!(spawn(&["plain", "--name", "oc", "--agent", "plain"]).is_err());
    }
}

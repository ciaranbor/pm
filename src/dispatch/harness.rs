use pm::commands;
use pm::commands::attention::AgentState;
use pm::commands::harness_export::ExportParams;
use pm::commands::harness_migrate::MigrateParams;
use pm::commands::hooks_session_start::Started;
use pm::commands::msg_scheduled::Sweeper;
use pm::error::Result;
use pm::harness::Harness;
use pm::state::paths;
use pm::state::project::GlobalConfig;

use super::print_text;
use super::scope::{
    caller_project_root, optional_project_root, project_root, resolve_feature_name,
    resolve_scope_with_flag,
};
use super::window::{
    agent_window, pr_poll, publish, push, restart_at_idle, running_agent, tmux_server_from_env,
};
use crate::cli::*;

pub(super) fn run(cmd: HarnessCommands) -> Result<()> {
    match cmd {
        HarnessCommands::Settings {
            harness,
            project,
            command,
        } => {
            commands::harness_settings::settings_files(harness)?;
            let project_root = project_root(&paths::global_projects_dir()?, project.as_deref())?;
            match command {
                HarnessSettingsCommands::List { name } => {
                    let scope = resolve_scope_with_flag(&project_root, name)?;
                    let text = commands::harness_settings::list(&project_root, &scope, harness)?;
                    if text.is_empty() {
                        println!("No settings files found for '{scope}'");
                    } else {
                        print_text(&text);
                    }
                    Ok(())
                }
                HarnessSettingsCommands::Push { name } => {
                    let name = resolve_feature_name(name, &project_root)?;
                    commands::harness_settings::push(&project_root, &name, harness)?;
                    println!("Pushed settings from feature '{name}' to main");
                    Ok(())
                }
                HarnessSettingsCommands::Pull { name } => {
                    let name = resolve_feature_name(name, &project_root)?;
                    for line in commands::harness_settings::pull(&project_root, &name, harness)? {
                        println!("{line}");
                    }
                    Ok(())
                }
                HarnessSettingsCommands::Diff { name } => {
                    let name = resolve_feature_name(name, &project_root)?;
                    let text = commands::harness_settings::diff(&project_root, &name, harness)?;
                    if text.is_empty() {
                        println!("No differences");
                    } else {
                        print_text(&text);
                    }
                    Ok(())
                }
                HarnessSettingsCommands::Merge { name, ours } => {
                    let name = resolve_feature_name(name, &project_root)?;
                    commands::harness_settings::merge(&project_root, &name, ours, harness)?;
                    println!("Merged settings from feature '{name}' into main");
                    Ok(())
                }
            }
        }
        HarnessCommands::Skills(skills_cmd) => match skills_cmd {
            HarnessSkillsCommands::List => {
                let project_root = optional_project_root()?;
                let lines = commands::skills::skills_list(project_root.as_deref())?;
                for line in lines {
                    println!("{line}");
                }
                Ok(())
            }
            HarnessSkillsCommands::Install { name } => {
                for msg in commands::skills::skills_install(name.as_deref())? {
                    println!("{msg}");
                }
                Ok(())
            }
            HarnessSkillsCommands::Uninstall { name, all } => {
                if name.is_none() && !all {
                    eprintln!("Provide a skill name or use --all to uninstall all");
                    std::process::exit(1);
                }
                for msg in commands::skills::skills_uninstall(name.as_deref())? {
                    println!("{msg}");
                }
                Ok(())
            }
        },
        HarnessCommands::Agents(agents_cmd) => match agents_cmd {
            HarnessAgentsCommands::List => {
                let project_root = optional_project_root()?;
                let lines = commands::skills::agents_list(project_root.as_deref())?;
                for line in lines {
                    println!("{line}");
                }
                Ok(())
            }
            HarnessAgentsCommands::Install { name } => {
                for msg in commands::skills::agents_install(name.as_deref())? {
                    println!("{msg}");
                }
                Ok(())
            }
            HarnessAgentsCommands::Uninstall { name, all } => {
                if name.is_none() && !all {
                    eprintln!("Provide an agent name or use --all to uninstall all");
                    std::process::exit(1);
                }
                for msg in commands::skills::agents_uninstall(name.as_deref())? {
                    println!("{msg}");
                }
                Ok(())
            }
        },
        HarnessCommands::Hooks(hooks_cmd) => match hooks_cmd {
            HarnessHooksCommands::Install => {
                let msg = commands::hooks_install::install()?;
                println!("{msg}");
                Ok(())
            }
            HarnessHooksCommands::Stop { harness } => exit_unless_ok(commands::hooks_stop::stop(
                harness,
                waiter_sweeper(tmux_server_from_env().as_deref()),
                &mut waiter_turns(),
            )),
            HarnessHooksCommands::PrPoll => {
                let root = caller_project_root()?;
                if let Some(_claim) = commands::pr_poll::claim_if_due(&root, jiff::Timestamp::now())
                {
                    let _ = commands::pr_poll::run(&root, tmux_server_from_env().as_deref());
                    push();
                }
                Ok(())
            }
            HarnessHooksCommands::RestartAtIdle { agent, scope } => {
                let root = caller_project_root()?;
                commands::restart_at_idle::run(
                    &root,
                    &scope,
                    &agent,
                    tmux_server_from_env().as_deref(),
                );
                Ok(())
            }
            HarnessHooksCommands::SessionStart => {
                let started = commands::hooks_session_start::session_start();
                // The harness is running now, so its window no longer reads
                // as dead.
                if let Started::Prompted(unread) | Started::Resumed(unread) = started {
                    publish(AgentState::Busy, unread);
                }
                if !matches!(started, Started::Repeated) && running_agent().is_some() {
                    push();
                }
                match started {
                    Started::Done
                    | Started::Repeated
                    | Started::Prompted(_)
                    | Started::Resumed(_) => Ok(()),
                    Started::Wait { harness, payload } => {
                        exit_unless_ok(commands::hooks_stop::wait_from(
                            harness,
                            &payload,
                            waiter_sweeper(tmux_server_from_env().as_deref()),
                            &mut waiter_turns(),
                        ))
                    }
                }
            }
            HarnessHooksCommands::SessionEnd { harness } => exit_unless_ok(
                commands::hooks_session_end::session_end(harness, |unread| {
                    publish(AgentState::Dead, unread);
                    push();
                }),
            ),
            HarnessHooksCommands::UserPrompt => {
                exit_unless_ok(commands::hooks_user_prompt::user_prompt(|unread| {
                    publish(AgentState::Busy, unread);
                    push();
                }))
            }
            HarnessHooksCommands::TurnWaiter { harness } => {
                exit_unless_ok(commands::hooks_stop::turn_waiter(
                    harness,
                    waiter_sweeper(tmux_server_from_env().as_deref()),
                    &mut waiter_turns(),
                ))
            }
            HarnessHooksCommands::Waiting { harness } => {
                exit_unless_ok(commands::hooks_waiting::waiting(
                    harness,
                    tmux_server_from_env().as_deref(),
                    |state, unread| {
                        publish(state, unread);
                        push();
                    },
                    push,
                ))
            }
            HarnessHooksCommands::Guard { harness } => {
                exit_unless_ok(commands::hooks_guard::guard(harness))
            }
            HarnessHooksCommands::Dialog { harness } => {
                exit_unless_ok(commands::hooks_dialog::dialog(harness, push))
            }
        },
        HarnessCommands::CodexHost {
            approval,
            sandbox,
            writable,
            model,
            resume,
            fork,
            prompt,
            name,
        } => {
            let code = pm::harness::run_codex_host(&pm::harness::CodexHost {
                approval,
                sandbox,
                writable,
                model,
                fork: fork.is_some(),
                resume: fork.or(resume),
                prompt,
                name,
            })?;
            std::process::exit(code)
        }
        HarnessCommands::OpencodeHost {
            binary,
            auto,
            session,
        } => {
            let code = pm::harness::run_opencode_host(&pm::harness::OpenCodeHost {
                binary,
                auto,
                session,
            })?;
            std::process::exit(code)
        }
        HarnessCommands::Pull {
            name,
            dry_run,
            target,
        } => {
            let project_root =
                project_root(&paths::global_projects_dir()?, target.project.as_deref())?;
            let name = resolve_feature_name(name, &project_root)?;
            let pulled = commands::seed::pull(&project_root, &name, dry_run)?;
            if pulled.written.is_empty() && pulled.removed.is_empty() {
                println!("Feature '{name}' is up to date with main");
            }
            let verb = if dry_run { "Would write" } else { "Wrote" };
            for file in pulled.written {
                println!("{verb} {name}/{}", file.display());
            }
            let verb = if dry_run { "Would remove" } else { "Removed" };
            for file in pulled.removed {
                println!(
                    "{verb} {name}/{}: the branch deleted its skill",
                    file.display()
                );
            }
            if dry_run {
                for file in pulled.deleted {
                    println!(
                        "Would skip {name}/{}: the branch deleted it",
                        file.display()
                    );
                }
            }
            Ok(())
        }
        HarnessCommands::Migrate { from, harness } => {
            let cwd = std::env::current_dir()?;
            let project_root = optional_project_root()?;
            let messages = commands::harness_migrate::migrate(&MigrateParams {
                harness,
                from: &from,
                to: &cwd,
                project_root: project_root.as_deref(),
                home: &paths::home_dir()?,
                global: &GlobalConfig::load_or_default().harness,
                tmux_server: tmux_server_from_env().as_deref(),
            })?;
            for msg in messages {
                println!("{msg}");
            }
            Ok(())
        }
        HarnessCommands::Export {
            all,
            projects,
            output,
            harness,
        } => {
            let project_root = if all {
                None
            } else {
                Some(caller_project_root()?)
            };
            let (_, messages) = commands::harness_export::export(&ExportParams {
                harness,
                project_root: project_root.as_deref(),
                projects_dir: &paths::global_projects_dir()?,
                all,
                projects: &projects,
                output: output.as_deref(),
                home: &paths::home_dir()?,
                global: &GlobalConfig::load_or_default().harness,
            })?;
            for msg in messages {
                println!("{msg}");
            }
            Ok(())
        }
        HarnessCommands::Import { tarball, harness } => {
            let report = commands::harness_import::import(
                harness,
                &tarball,
                &[],
                &paths::global_projects_dir()?,
                &paths::home_dir()?,
                &GlobalConfig::load_or_default().harness,
            )?;
            for msg in report.messages {
                println!("{msg}");
            }
            Ok(())
        }
        HarnessCommands::List => {
            for h in Harness::SUPPORTED {
                if *h == Harness::default() {
                    println!("{h} (default)");
                } else {
                    println!("{h}");
                }
            }
            Ok(())
        }
        HarnessCommands::Probe { harness } => {
            println!(
                "{}",
                commands::doctor::probe_line(harness, optional_project_root()?.as_deref())
            );
            Ok(())
        }
    }
}

/// What a waiter delivers scheduled sends with: a delivery pushes, as a
/// direct send does.
fn waiter_sweeper(server: Option<&str>) -> Sweeper<'_> {
    Sweeper {
        tmux_server: server,
        on_delivered: &push,
        poll_prs: &pr_poll,
    }
}

/// What a waiter is told of the agent's turns: publish its window's state,
/// push once it waits, and at its idle send its feature's due ready notice
/// and run a restart marked for it.
fn waiter_turns() -> impl FnMut(AgentState, u32) {
    let mut window =
        running_agent().and_then(|agent| agent_window(tmux_server_from_env().as_deref(), &agent));
    move |state, unread| {
        if let Some(window) = window.as_mut() {
            window.publish(state, unread);
        }
        if state != AgentState::Busy {
            push();
        }
        if state != AgentState::Idle {
            return;
        }
        if let (Ok((root, scope)), Some(agent)) = (paths::agent_scope(), running_agent())
            && scope != pm::state::scope::MAIN
            && let Err(e) =
                commands::ready_notice::deliver(&root, &scope, tmux_server_from_env().as_deref())
        {
            let line = format!("the due ready notice was not sent: {e}");
            pm::state::runtime::log_stop_hook(&root, &scope, &agent, &line);
        }
        if let Some((root, scope, agent)) = commands::restart_at_idle::marked() {
            restart_at_idle(&root, &scope, &agent);
        }
    }
}

/// Hook handlers hand back a process exit code; a non-zero one is the
/// handler's whole answer to the harness and must reach it verbatim.
fn exit_unless_ok(code: i32) -> Result<()> {
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

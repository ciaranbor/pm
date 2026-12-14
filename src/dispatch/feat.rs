use pm::commands;
use pm::error::{PmError, Result};
use pm::state::{paths, scope};
use pm::term::{Line, Text};

use super::print_text;
use super::report::report_failed_launches;
use super::scope::{
    current_feature, own_scope, project_root, resolve_feature_name, resolve_scope,
    resolve_scope_with_flag,
};
use super::window::{finish_in_own_session, push, running_agent};
use crate::cli::{FeatCommands, PrCommands, SummaryCommands};

pub(super) fn run(cmd: FeatCommands, server: Option<&str>) -> Result<()> {
    match cmd {
        FeatCommands::Status {
            all: true, json, ..
        } => {
            let text =
                commands::feat_status_view::all(&paths::global_projects_dir()?, json, server)?;
            if text.is_empty() {
                println!("No features");
            }
            print_text(&text);
            Ok(())
        }
        FeatCommands::List { all: true, .. } => {
            let text = commands::feat_list::feat_list_all(&paths::global_projects_dir()?)?;
            if text.is_empty() {
                println!("No projects");
            }
            print_text(&text);
            Ok(())
        }
        cmd => in_project(cmd, server),
    }
}

fn in_project(cmd: FeatCommands, server: Option<&str>) -> Result<()> {
    let projects_dir = paths::global_projects_dir()?;
    let project_root = project_root(&projects_dir, project(&cmd))?;
    match cmd {
        FeatCommands::New {
            name,
            feature_name,
            context,
            base,
            fresh,
            no_fresh,
            workflow,
            ..
        } => {
            let feat_name = commands::feat_new::feat_new(&commands::feat_new::FeatNewParams {
                project_root: &project_root,
                projects_dir: &projects_dir,
                name: &name,
                name_override: feature_name.as_deref(),
                context: context.as_deref(),
                base: base.as_deref(),
                fresh: (fresh || no_fresh).then_some(fresh),
                workflow: workflow.as_deref(),
                tmux_server: server,
            })?;
            println!("Created feature '{feat_name}'");
            let failed = commands::launch_check::confirm_scope(&project_root, &feat_name, server);
            push();
            report_failed_launches(&failed)
        }
        FeatCommands::Adopt {
            name,
            feature_name,
            context,
            from,
            workflow,
            ..
        } => {
            let feat_name =
                commands::feat_adopt::feat_adopt(&commands::feat_adopt::FeatAdoptParams {
                    project_root: &project_root,
                    projects_dir: &projects_dir,
                    name: &name,
                    name_override: feature_name.as_deref(),
                    context: context.as_deref(),
                    from: from.as_deref(),
                    workflow: workflow.as_deref(),
                    tmux_server: server,
                    home: None,
                })?;
            println!("Adopted feature '{feat_name}'");
            let failed = commands::launch_check::confirm_scope(&project_root, &feat_name, server);
            push();
            report_failed_launches(&failed)
        }
        // `--all` is dispatched before a project is resolved.
        FeatCommands::List { .. } => {
            let text = commands::feat_list::feat_list(&project_root)?;
            if text.is_empty() {
                println!("No features");
            }
            print_text(&text);
            Ok(())
        }
        FeatCommands::Info { name, .. } => {
            let name = resolve_feature_name(name, &project_root)?;
            print_text(&commands::feat_info::feat_info(
                &project_root,
                &projects_dir,
                &name,
            )?);
            Ok(())
        }
        FeatCommands::Delete {
            name, force, wait, ..
        } => {
            let name = resolve_feature_name(name, &project_root)?;
            let ended = commands::feat_delete::feat_delete(
                &project_root,
                &projects_dir,
                &name,
                force,
                wait.duration(),
                server,
            )?;
            for warning in ended.warnings {
                eprintln!("warning: {warning}");
            }
            println!("Deleted feature '{name}'");
            finish_in_own_session(server, ended.own)
        }
        FeatCommands::Merge {
            name, keep, wait, ..
        } => {
            let name = resolve_feature_name(name, &project_root)?;
            let ended = commands::feat_merge::feat_merge(
                &project_root,
                &projects_dir,
                &name,
                keep,
                wait.duration(),
                server,
            )?;
            for warning in ended.warnings {
                eprintln!("warning: {warning}");
            }
            if keep {
                println!("Merged feature '{name}'");
            } else {
                println!("Merged and deleted feature '{name}'");
            }
            finish_in_own_session(server, ended.own)
        }
        FeatCommands::Pr(pr_cmd) => match pr_cmd {
            PrCommands::Create {
                name, ready, body, ..
            } => {
                let name = resolve_feature_name(name, &project_root)?;
                let resolved_body = body
                    .as_deref()
                    .map(commands::feat_new::resolve_context)
                    .transpose()?;
                commands::feat_pr::feat_pr(
                    &project_root,
                    &projects_dir,
                    &name,
                    ready,
                    resolved_body.as_deref(),
                )?;
                println!("PR linked for feature '{name}'");
                Ok(())
            }
            PrCommands::Edit {
                name, title, body, ..
            } => {
                let name = resolve_feature_name(name, &project_root)?;
                let resolved_body = body
                    .as_deref()
                    .map(commands::feat_new::resolve_context)
                    .transpose()?;
                commands::feat_pr_edit::feat_pr_edit(
                    &project_root,
                    &name,
                    title.as_deref(),
                    resolved_body.as_deref(),
                )?;
                Ok(())
            }
            PrCommands::Ready { name, .. } => {
                let name = resolve_feature_name(name, &project_root)?;
                commands::feat_pr_ready::feat_pr_ready(&project_root, &name)?;
                println!("PR marked ready for feature '{name}'");
                Ok(())
            }
        },
        FeatCommands::Status {
            status,
            name,
            reason,
            json,
            ..
        } => {
            use commands::feat_status::Request;
            let request =
                commands::feat_status::request(&project_root, status, name, reason.is_some())?;
            let (status, name) = match request {
                Request::Set { .. } if json => {
                    return Err(PmError::SafetyCheck(
                        "--json is for viewing; it takes no status".into(),
                    ));
                }
                Request::Set { progress, name } => (progress, name),
                Request::View { name } => {
                    let name = match name {
                        Some(name) => Some(name),
                        None if viewing_project(&project_root)? => None,
                        None => Some(resolve_feature_name(None, &project_root)?),
                    };
                    let text = match name {
                        Some(name) if !json => {
                            commands::feat_status_view::feature(&project_root, &name)?
                                .into_iter()
                                .map(Line::from)
                                .collect()
                        }
                        name => commands::feat_status_view::project(
                            &project_root,
                            name.as_deref(),
                            json,
                            server,
                        )?,
                    };
                    if text.is_empty() {
                        println!("No features");
                    }
                    print_text(&text);
                    return Ok(());
                }
            };
            let scope = resolve_scope_with_flag(&project_root, name)?;
            let notice = commands::feat_status::feat_status(
                &project_root,
                &scope,
                status,
                reason.as_deref(),
                own_scope(&project_root).and(running_agent()).as_deref(),
                server,
            )?;
            match scope.as_str() {
                scope::MAIN => println!("main is {status}"),
                _ => match notice.as_ref().map(|n| n.describe()) {
                    Some(told) => println!("Feature '{scope}' is {status}: {told}"),
                    None => println!("Feature '{scope}' is {status}"),
                },
            }
            push();
            Ok(())
        }
        FeatCommands::Summary(cmd) => match cmd {
            SummaryCommands::Path { name, .. } => {
                let name = resolve_feature_name(name, &project_root)?;
                let path = commands::feat_summary::path(&project_root, &name)?;
                println!("{}", path.display());
                Ok(())
            }
            SummaryCommands::Show { name, .. } => {
                let name = resolve_feature_name(name, &project_root)?;
                let summary = commands::feat_summary::show(&project_root, &name)?;
                print_text(&Text::from_iter([Line::markdown(
                    Vec::new(),
                    summary.trim_end_matches('\n'),
                )]));
                Ok(())
            }
        },
        FeatCommands::Review { pr, .. } => {
            let feature_name = commands::feat_review::feat_review(&project_root, &pr, server)?;
            println!("Created review feature '{feature_name}'");
            push();
            Ok(())
        }
        FeatCommands::Sync { name, .. } => {
            let name = name.or_else(|| current_feature(&project_root));
            let messages = commands::feat_sync::feat_sync(&project_root, name.as_deref(), server)?;
            for msg in messages {
                println!("{msg}");
            }
            push();
            Ok(())
        }
    }
}

/// Whether a bare status view shows the whole project: run from main, or
/// from outside the project `--project` names.
fn viewing_project(project_root: &std::path::Path) -> Result<bool> {
    match resolve_scope(project_root) {
        Ok(scope) => Ok(scope == scope::MAIN),
        Err(PmError::OutsideProject(_)) => Ok(true),
        Err(e) => Err(e),
    }
}

/// The project `--project` names, if any.
fn project(cmd: &FeatCommands) -> Option<&str> {
    let target = match cmd {
        FeatCommands::New { target, .. }
        | FeatCommands::Adopt { target, .. }
        | FeatCommands::List { target, .. }
        | FeatCommands::Info { target, .. }
        | FeatCommands::Delete { target, .. }
        | FeatCommands::Merge { target, .. }
        | FeatCommands::Status { target, .. }
        | FeatCommands::Review { target, .. }
        | FeatCommands::Sync { target, .. } => target,
        FeatCommands::Pr(
            PrCommands::Create { target, .. }
            | PrCommands::Edit { target, .. }
            | PrCommands::Ready { target, .. },
        ) => target,
        FeatCommands::Summary(
            SummaryCommands::Path { target, .. } | SummaryCommands::Show { target, .. },
        ) => target,
    };
    target.project.as_deref()
}

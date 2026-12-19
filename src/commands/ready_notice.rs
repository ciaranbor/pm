//! The ready notice: the message telling `main` a feature is ready and
//! where its summary is.
//!
//! Marking a feature ready makes a notice *due*; it is sent once none of the
//! feature's agents is busy, so a feature marked ready mid-turn, or while
//! its reviewer still checks, is announced when its team stops. The marking
//! itself sends it when the team already is; otherwise each agent's waiter,
//! as it goes idle, sends it once it finds the rest idle too. Of two waiters
//! that do at once, one claims the due notice and the other finds it gone.
//! Leaving ready drops a due notice.
//!
//! A notice says only where the summary is, so marking ready again while
//! `main` has not read the last one tells it nothing new: `main` reads the
//! summary as it is when it gets there. A feature is announced again only
//! once `main`'s cursor has passed the last notice (or the notice is gone
//! from its inbox) and the summary differs from the one that notice
//! announced. So at most one unread notice per feature waits for `main`,
//! and leaving ready in between changes nothing. A ready feature
//! whose PR's checks fail and then pass again is announced once more
//! ([`reannounce`], from the PR poller), whatever its summary: the notice
//! `main` had came before the failure. The merge or delete
//! notice ([`super::feat_delete`]) is separate and always sent.
//!
//! A feature marked ready by no agent, as from a shell, is announced as its
//! workflow's summary owner when that agent is active on its team, so `main`'s
//! reply reaches the team; as [`SENDER`], which has no one to reply to,
//! otherwise.
//!
//! The record of what was last sent is the scope's own runtime state
//! ([`runtime::scope_file`]), so it goes with the feature.

use std::path::Path;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use super::attention::{self, AgentState};
use crate::error::Result;
use crate::messages;
use crate::state::agent::AgentRegistry;
use crate::state::feature::{FeatureState, Progress};
use crate::state::paths;
use crate::state::runtime;
use crate::state::scope::{self, TeamStatus};
use crate::state::workflow::WorkflowDef;

/// The sender of a notice for a feature marked ready by no agent, as from
/// a shell, whose team has no active summary owner: there is no one for `main` to
/// reply to.
pub const SENDER: &str = "no-reply-ready";

const DUE: &str = ".ready-notice-due";
const SENT: &str = ".ready-notice-sent";

/// A notice waiting for the team to stop.
#[derive(Serialize, Deserialize)]
struct Due {
    /// The agent that marked the feature ready, which `main` can reply to;
    /// `None` when no agent did.
    agent: Option<String>,
    /// Who sends it when no agent does, and why it is sent again; `None`
    /// for a feature marked ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    again: Option<Again>,
}

/// A notice [`reannounce`] made due.
#[derive(Serialize, Deserialize)]
struct Again {
    sender: String,
    why: String,
}

/// The last notice sent.
#[derive(Serialize, Deserialize)]
struct Sent {
    /// The hash of the summary it announced.
    summary: String,
    /// Where it went; `None` in a record written before pm noted it.
    #[serde(default)]
    to: Option<Delivered>,
}

/// A notice's place in `main`'s inbox.
#[derive(Serialize, Deserialize)]
struct Delivered {
    recipient: String,
    /// The sender's queue key.
    queue: String,
    index: u32,
}

/// What marking a feature ready did about telling `main`.
#[derive(Debug, PartialEq, Eq)]
pub enum Notice {
    Sent,
    /// Due, to be sent once no agent of the team is busy.
    Due,
    /// `main` was told of this summary already.
    Unchanged,
    /// `main` has not read the last notice yet.
    Unread,
}

impl Notice {
    /// What the marking says of it.
    pub fn describe(&self) -> &'static str {
        match self {
            Self::Sent => "main is told",
            Self::Due => "main is told once no agent of its team is busy",
            Self::Unchanged => "main already has this summary",
            Self::Unread => {
                "main has not read the last notice; it will read the summary as it is now"
            }
        }
    }
}

/// Note that `name` was marked ready by `agent`, and tell `main` now if
/// its team is idle.
pub fn mark_ready(
    project_root: &Path,
    name: &str,
    agent: Option<&str>,
    tmux_server: Option<&str>,
) -> Result<Notice> {
    if let Some(sent) = read::<Sent>(&runtime::scope_file(project_root, name, SENT)?) {
        if sent.summary == summary_hash(project_root, name) {
            return Ok(Notice::Unchanged);
        }
        if !notice_read(project_root, &sent) {
            return Ok(Notice::Unread);
        }
    }
    make_due(project_root, name, agent)?;
    Ok(if deliver(project_root, name, tmux_server)? {
        Notice::Sent
    } else {
        Notice::Due
    })
}

/// Make a notice for `name` due, from `agent`, for [`deliver`] to send.
pub fn make_due(project_root: &Path, name: &str, agent: Option<&str>) -> Result<()> {
    write_due(
        project_root,
        name,
        &Due {
            agent: agent.map(str::to_string),
            again: None,
        },
    )
}

/// Announce `name` to `main` again, as `sender` and saying `why`, if it is
/// still ready: now if its team is idle, else once it is. A notice its
/// marking made due is sent instead, as it is. Returns whether it is ready,
/// so a notice is sent or due. What was last sent is left as it was, so
/// this notice holds back no later marking.
pub fn reannounce(
    project_root: &Path,
    name: &str,
    sender: &str,
    why: &str,
    tmux_server: Option<&str>,
) -> Result<bool> {
    if TeamStatus::load(project_root, name)?.progress != Progress::Ready {
        return Ok(false);
    }
    let due_path = runtime::scope_file(project_root, name, DUE)?;
    let marked = read::<Due>(&due_path).is_some_and(|due| due.again.is_none());
    if !marked {
        let again = Again {
            sender: sender.to_string(),
            why: why.to_string(),
        };
        write_due(
            project_root,
            name,
            &Due {
                agent: None,
                again: Some(again),
            },
        )?;
    }
    deliver(project_root, name, tmux_server)?;
    Ok(true)
}

fn write_due(project_root: &Path, name: &str, due: &Due) -> Result<()> {
    crate::fs_utils::write_atomic(
        &runtime::scope_file(project_root, name, DUE)?,
        &serde_json::to_vec(due)?,
    )
}

/// `name` is no longer ready: drop a notice still due.
pub fn leave_ready(project_root: &Path, name: &str) -> Result<()> {
    match std::fs::remove_file(runtime::scope_file(project_root, name, DUE)?) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Send `name`'s due notice if it is still ready and none of its agents is
/// busy. Returns whether this call sent it.
pub fn deliver(project_root: &Path, name: &str, tmux_server: Option<&str>) -> Result<bool> {
    let due_path = runtime::scope_file(project_root, name, DUE)?;
    if !due_path.exists()
        || TeamStatus::load(project_root, name)?.progress != Progress::Ready
        || attention::scope_agents(project_root, name, tmux_server)?
            .iter()
            .any(|a| a.state == AgentState::Busy)
    {
        return Ok(false);
    }
    let claimed = due_path.with_extension(std::process::id().to_string());
    match std::fs::rename(&due_path, &claimed) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        other => other?,
    }
    let due = read::<Due>(&claimed).unwrap_or(Due {
        agent: None,
        again: None,
    });
    let to = match send(project_root, name, &due) {
        Ok(to) => to,
        Err(e) => {
            std::fs::rename(&claimed, &due_path)?;
            return Err(e);
        }
    };
    std::fs::remove_file(&claimed)?;
    if due.again.is_some() {
        return Ok(true);
    }
    let record = Sent {
        summary: summary_hash(project_root, name),
        to: Some(to),
    };
    crate::fs_utils::write_atomic(
        &runtime::scope_file(project_root, name, SENT)?,
        &serde_json::to_vec(&record)?,
    )?;
    Ok(true)
}

fn send(project_root: &Path, name: &str, due: &Due) -> Result<Delivered> {
    let replier = match (&due.agent, &due.again) {
        (Some(agent), _) => Some(agent.clone()),
        (None, Some(_)) => None,
        (None, None) => summary_owner_on_team(project_root, name),
    };
    let sender = match (&replier, &due.again) {
        (Some(agent), _) => agent.clone(),
        (None, Some(again)) => again.sender.clone(),
        (None, None) => SENDER.to_string(),
    };
    let meta = messages::MessageMeta {
        sender,
        timestamp: Timestamp::now(),
        sender_scope: replier.is_some().then(|| name.to_string()),
        sender_project: None,
        from_outside: false,
        from_shell: false,
    };
    let recipient = scope::orchestrator(project_root);
    let index = messages::send_meta(
        &paths::messages_dir(project_root),
        scope::MAIN,
        &recipient,
        &meta,
        &body(project_root, name, due, replier.is_some()),
    )?;
    Ok(Delivered {
        recipient,
        queue: messages::address::queue_key(&meta, scope::MAIN),
        index,
    })
}

/// `name`'s workflow's summary owner, if it is active on the team.
fn summary_owner_on_team(project_root: &Path, name: &str) -> Option<String> {
    let feature = FeatureState::load(&paths::features_dir(project_root), name).ok()?;
    let owner = WorkflowDef::load(project_root, feature.workflow.as_deref()?)
        .ok()?
        .summary_owner?;
    AgentRegistry::load(&paths::agents_dir(project_root), name)
        .ok()?
        .agents
        .get(&owner)
        .is_some_and(|entry| entry.active)
        .then_some(owner)
}

/// The notice `due` for `name`, `repliable` when it is sent as an agent of
/// the team.
fn body(project_root: &Path, name: &str, due: &Due, repliable: bool) -> String {
    let mut body = format!(
        "Feature '{name}' is ready: its work is done and waits on the user to merge or delete it. \
         Its summary is at {}; review it as `pm workflow show` says. Triage happens at merge or delete.",
        paths::summary_path(project_root, name).display()
    );
    if let Some(again) = &due.again {
        body.push(' ');
        body.push_str(&again.why);
    }
    if repliable {
        if due.agent.is_none() {
            body.push_str(" It was marked ready from a shell, not by this agent.");
        }
        body.push_str(" The team is still running; reply here if the summary needs it.");
    }
    body
}

/// Whether `main` has read the notice `sent` records, or no longer can.
fn notice_read(project_root: &Path, sent: &Sent) -> bool {
    let Some(to) = &sent.to else {
        return true;
    };
    let dir = paths::messages_dir(project_root);
    let cursor = messages::cursor_for(&dir, scope::MAIN, &to.recipient, &to.queue).unwrap_or(0);
    cursor >= to.index
        || !matches!(
            messages::read_at(&dir, scope::MAIN, &to.recipient, &to.queue, to.index),
            Ok(Some(_))
        )
}

fn summary_hash(project_root: &Path, name: &str) -> String {
    let summary =
        std::fs::read_to_string(paths::summary_path(project_root, name)).unwrap_or_default();
    crate::hash::sha256_hex(summary.trim().as_bytes())
}

fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::feat_status::feat_status;
    use crate::testing::{NO_SERVER, TestServer};
    use tempfile::tempdir;

    fn notices(project: &Path) -> u32 {
        messages::unread_count(&paths::messages_dir(project), scope::MAIN, "main")
    }

    fn write_summary(project: &Path, text: &str) {
        std::fs::write(
            crate::commands::feat_summary::path(project, "login").unwrap(),
            text,
        )
        .unwrap();
    }

    fn ready(project: &Path, server: Option<&str>) -> Notice {
        feat_status(
            project,
            "login",
            Progress::Ready,
            None,
            Some("implementer"),
            server,
        )
        .unwrap()
        .unwrap()
    }

    #[test]
    fn a_notice_waits_for_the_busy_team_and_is_sent_once() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (project, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        let session = crate::tmux::session_name(&project_name, "login");
        let reviewer = server.spawn_fake_agent(&project, &session, "login", "reviewer");
        write_summary(&project, "notes");

        assert_eq!(ready(&project, server.name()), Notice::Due);
        assert!(!deliver(&project, "login", server.name()).unwrap());
        assert_eq!(notices(&project), 0);

        server.tmux_stdout(&["kill-window", "-t", &reviewer]);
        assert!(deliver(&project, "login", server.name()).unwrap());
        assert!(!deliver(&project, "login", server.name()).unwrap());
        assert_eq!(notices(&project), 1);
    }

    #[test]
    fn leaving_ready_drops_a_due_notice() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (project, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        let session = crate::tmux::session_name(&project_name, "login");
        let reviewer = server.spawn_fake_agent(&project, &session, "login", "reviewer");
        write_summary(&project, "notes");

        assert_eq!(ready(&project, server.name()), Notice::Due);
        feat_status(&project, "login", Progress::Wip, None, None, server.name()).unwrap();
        server.tmux_stdout(&["kill-window", "-t", &reviewer]);

        assert!(!deliver(&project, "login", server.name()).unwrap());
        assert_eq!(notices(&project), 0);
    }

    fn main_reads_next(project: &Path) {
        messages::next(
            &paths::messages_dir(project),
            scope::MAIN,
            "main",
            "implementer@login",
        )
        .unwrap();
    }

    #[test]
    fn main_is_told_again_only_of_a_new_summary_once_it_read_the_last_notice() {
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        write_summary(&project, "notes");
        assert_eq!(ready(&project, NO_SERVER), Notice::Sent);

        assert_eq!(ready(&project, NO_SERVER), Notice::Unchanged);
        write_summary(&project, "notes, revised");
        assert_eq!(ready(&project, NO_SERVER), Notice::Unread);
        assert_eq!(notices(&project), 1);

        main_reads_next(&project);
        assert_eq!(ready(&project, NO_SERVER), Notice::Sent);
        assert_eq!(notices(&project), 1);
        assert_eq!(ready(&project, NO_SERVER), Notice::Unchanged);
        write_summary(&project, "notes, revised twice");
        assert_eq!(ready(&project, NO_SERVER), Notice::Unread);
    }

    #[test]
    fn a_new_summary_after_more_work_waits_for_main_to_read_the_last_notice() {
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        write_summary(&project, "notes");
        assert_eq!(ready(&project, NO_SERVER), Notice::Sent);

        feat_status(&project, "login", Progress::Wip, None, None, NO_SERVER).unwrap();
        assert_eq!(ready(&project, NO_SERVER), Notice::Unchanged);
        feat_status(&project, "login", Progress::Wip, None, None, NO_SERVER).unwrap();
        write_summary(&project, "notes, and the follow-up work");

        assert_eq!(ready(&project, NO_SERVER), Notice::Unread);
        assert_eq!(notices(&project), 1);
    }

    #[test]
    fn a_notice_gone_from_mains_inbox_no_longer_holds_the_next_back() {
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        write_summary(&project, "notes");
        assert_eq!(ready(&project, NO_SERVER), Notice::Sent);

        messages::delete_inbox(&paths::messages_dir(&project), scope::MAIN, "main").unwrap();
        write_summary(&project, "notes, revised");

        assert_eq!(ready(&project, NO_SERVER), Notice::Sent);
        assert_eq!(notices(&project), 1);
    }

    #[test]
    fn a_record_of_a_notice_from_before_pm_noted_where_it_went_counts_as_read() {
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        write_summary(&project, "notes");
        let legacy = format!(
            r#"{{"at":"2026-01-01T00:00:00Z","summary":"{}","reopened":false}}"#,
            crate::hash::sha256_hex(b"notes")
        );
        std::fs::write(
            runtime::scope_file(&project, "login", SENT).unwrap(),
            legacy,
        )
        .unwrap();
        assert_eq!(ready(&project, NO_SERVER), Notice::Unchanged);

        write_summary(&project, "notes, revised");
        assert_eq!(ready(&project, NO_SERVER), Notice::Sent);
    }

    #[test]
    fn a_feature_marked_ready_by_no_agent_is_announced_by_pm_with_no_reply_invited() {
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        write_summary(&project, "notes");

        let notice = feat_status(&project, "login", Progress::Ready, None, None, NO_SERVER);

        assert_eq!(notice.unwrap(), Some(Notice::Sent));
        let sent = messages::read_at(
            &paths::messages_dir(&project),
            scope::MAIN,
            "main",
            SENDER,
            1,
        )
        .unwrap()
        .unwrap();
        assert!(!sent.body.contains("reply here"), "{}", sent.body);
        assert_eq!(sent.meta.sender_scope, None);
    }

    /// Give `login` a workflow whose summary owner, `implementer`, is on
    /// its team, `active` or not.
    fn owned_by_implementer(project: &Path, active: bool) {
        let workflow = paths::workflows_dir(project).join("team");
        std::fs::create_dir_all(&workflow).unwrap();
        std::fs::write(
            workflow.join("config.toml"),
            "description = \"x\"\nagents = [\"implementer\"]\nsummary_owner = \"implementer\"\n",
        )
        .unwrap();
        std::fs::write(workflow.join("workflow.md"), "x").unwrap();
        let features_dir = paths::features_dir(project);
        let mut feature = FeatureState::load(&features_dir, "login").unwrap();
        feature.workflow = Some("team".into());
        feature.save(&features_dir, "login").unwrap();
        let agents_dir = paths::agents_dir(project);
        let mut registry = AgentRegistry::load(&agents_dir, "login").unwrap();
        registry.register(
            "implementer",
            crate::state::agent::AgentEntry {
                active,
                ..crate::testing::agent_entry("implementer")
            },
        );
        registry.save(&agents_dir, "login").unwrap();
    }

    #[test]
    fn a_shell_marked_feature_whose_summary_owner_is_stopped_is_announced_by_pm() {
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        write_summary(&project, "notes");
        owned_by_implementer(&project, false);

        let notice = feat_status(&project, "login", Progress::Ready, None, None, NO_SERVER);

        assert_eq!(notice.unwrap(), Some(Notice::Sent));
        let sent = messages::read_at(
            &paths::messages_dir(&project),
            scope::MAIN,
            "main",
            SENDER,
            1,
        )
        .unwrap()
        .unwrap();
        assert_eq!(sent.meta.sender_scope, None);
    }

    #[test]
    fn a_feature_marked_ready_from_a_shell_is_announced_as_its_summary_owner_for_main_to_reply_to()
    {
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        write_summary(&project, "notes");
        owned_by_implementer(&project, true);

        let notice = feat_status(&project, "login", Progress::Ready, None, None, NO_SERVER);

        assert_eq!(notice.unwrap(), Some(Notice::Sent));
        let read =
            crate::commands::agent_read::agent_read(&project, scope::MAIN, "main", None, None)
                .unwrap();
        assert!(
            read[0].starts_with("--- from implementer@login "),
            "{read:?}"
        );
        assert!(read.iter().any(|l| l.contains("pm msg reply")), "{read:?}");
        crate::commands::msg_reply::msg_reply(
            &paths::global_projects_dir().unwrap(),
            &project,
            scope::MAIN,
            "main",
            None,
            "the summary misses X",
            NO_SERVER,
        )
        .unwrap();
        let mdir = paths::messages_dir(&project);
        assert_eq!(messages::unread_count(&mdir, "login", "implementer"), 1);
    }

    fn reannounce_now(project: &Path, server: Option<&str>) -> bool {
        reannounce(
            project,
            "login",
            "no-reply-pr",
            "Checks pass again.",
            server,
        )
        .unwrap()
    }

    #[test]
    fn a_reannounce_tells_only_a_ready_feature_and_leaves_what_was_last_sent() {
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        write_summary(&project, "notes");
        assert!(!reannounce_now(&project, NO_SERVER));
        assert_eq!(notices(&project), 0);

        assert_eq!(ready(&project, NO_SERVER), Notice::Sent);
        main_reads_next(&project);
        write_summary(&project, "notes, revised");
        assert!(reannounce_now(&project, NO_SERVER));
        assert_eq!(notices(&project), 1);
        let again = messages::read_at(
            &paths::messages_dir(&project),
            scope::MAIN,
            "main",
            "no-reply-pr",
            1,
        )
        .unwrap()
        .unwrap();
        assert!(again.body.ends_with("Checks pass again."), "{}", again.body);
        assert_eq!(again.meta.sender_scope, None);

        assert_eq!(ready(&project, NO_SERVER), Notice::Sent);
    }

    #[test]
    fn a_reannounce_leaves_a_notice_the_marking_made_due() {
        let server = TestServer::new();
        let dir = tempdir().unwrap();
        let (project, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        let session = crate::tmux::session_name(&project_name, "login");
        let reviewer = server.spawn_fake_agent(&project, &session, "login", "reviewer");
        write_summary(&project, "notes");

        assert_eq!(ready(&project, server.name()), Notice::Due);
        assert!(reannounce_now(&project, server.name()));
        server.tmux_stdout(&["kill-window", "-t", &reviewer]);
        assert!(deliver(&project, "login", server.name()).unwrap());

        assert_eq!(notices(&project), 1);
        let dir = paths::messages_dir(&project);
        let told = messages::read_at(&dir, scope::MAIN, "main", "implementer@login", 1)
            .unwrap()
            .unwrap();
        assert!(told.body.contains("reply here"), "{}", told.body);
    }
}

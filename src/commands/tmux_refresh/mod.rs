//! `pm tmux refresh`: the [`attention`] snapshot of every project, published
//! on the tmux server as `@pm_*` user options for status lines and tree
//! formats to read (docs/tmux.md, "Published options", has the contract).
//!
//! It runs on every watcher tick ([`tmux_watch`](super::tmux_watch)) and
//! every push ([`tmux_push`](super::tmux_push)), so it costs the snapshot's
//! own reads, one `tmux` call that takes what is published now along with the
//! attached clients, and, only when something changed, the calls that write
//! the difference: one, unless much changed at once, as on a new server. What
//! it last published is also the previous state a transition alert is judged
//! against ([`transition`]); pm keeps no other record of it, so refreshes of
//! one server take turns on a lock keyed by the server's socket, which names
//! it however it was reached.
//!
//! A scope's agents, main's included, are found through the registry, never
//! by window, and only their windows carry options. A main session carries
//! `@pm_project` so its windows count as the project's when they are
//! cleared, and its main agent's badge, so the tree shows whether the
//! orchestrator is working or waiting on the user. Options are cleared only
//! on sessions of projects the snapshot read, or no longer registered: a
//! project whose state or registry entry couldn't be read keeps what it last
//! published.

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use crate::error::{PmError, Result};
use crate::state::scope;
use crate::tmux;
use crate::tmux::options::{self, Command, Holder, Options, Scope, format_text};

use jiff::Timestamp;

use super::attention::{self, AgentSnapshot, Snapshot};
use super::tmux_lock;

mod alert;
mod badge;
mod values;

use alert::{alert, announce};
use attention::transition::{self, Judged};
use values::latest_value;
pub(crate) use values::window_values;
use values::{
    feature_entry, features_alerted, global_values, main_values, project_summary, session_values,
};

const PROJECT: &str = "@pm_project";
const FEATURE: &str = "@pm_feature";
const PROGRESS: &str = "@pm_progress";
const REASON: &str = "@pm_reason";
const ATTENTION: &str = "@pm_attention";
const BADGE: &str = "@pm_badge";
const LABEL: &str = "@pm_label";
const ACTIVITY: &str = "@pm_activity";
const ACTIVITY_LABEL: &str = "@pm_activity_label";
const ALERTED: &str = "@pm_alerted";
const PROJECT_SUMMARY: &str = "@pm_project_summary";
const SESSION_OPTIONS: &[&str] = &[
    PROJECT,
    FEATURE,
    PROGRESS,
    REASON,
    ATTENTION,
    BADGE,
    LABEL,
    ACTIVITY,
    ACTIVITY_LABEL,
    ALERTED,
    PROJECT_SUMMARY,
];

const AGENT: &str = "@pm_agent";
const AGENT_STATE: &str = "@pm_agent_state";
const UNREAD: &str = "@pm_unread";
const AGENT_BADGE: &str = "@pm_agent_badge";
const AGENT_LABEL: &str = "@pm_agent_label";
const AGENT_LATEST: &str = "@pm_agent_latest";
pub(super) const WINDOW_OPTIONS: &[&str] = &[
    AGENT,
    AGENT_STATE,
    UNREAD,
    AGENT_BADGE,
    AGENT_LABEL,
    AGENT_LATEST,
];

const ANNOUNCEMENT_HIDDEN: &str = "@pm_announcement_hidden";
const ANNOUNCEMENT_WINDOW: &str = "@pm_announcement_window";
/// What a refresh reads of each window: an agent's options, and the
/// announcement pair, which an announcement rather than the window's agent
/// sets and clears.
const WINDOW_READ: &[&str] = &[
    AGENT,
    AGENT_STATE,
    UNREAD,
    AGENT_BADGE,
    AGENT_LABEL,
    AGENT_LATEST,
    ANNOUNCEMENT_HIDDEN,
];

const SUMMARY: &str = "@pm_summary";
const COUNT: &str = "@pm_count";
const FEATURES_ALERTED: &str = "@pm_features_alerted";
/// How many global options the [`FEATURES_ALERTED`] record is spread over,
/// each value within [`options::VALUE_LIMIT`]: about 1,300 entries.
const RECORD_PARTS: usize = 16;
static RECORD_NAMES: LazyLock<Vec<String>> = LazyLock::new(|| {
    (0..RECORD_PARTS)
        .map(|i| match i {
            0 => FEATURES_ALERTED.to_string(),
            i => format!("{FEATURES_ALERTED}_{i}"),
        })
        .collect()
});
const ANNOUNCEMENT: &str = "@pm_announcement";
const ANNOUNCEMENT_ID: &str = "@pm_announcement_id";
/// tmux's own option: how long a message shows, in milliseconds.
const DISPLAY_TIME: &str = "display-time";
static GLOBAL_READ: LazyLock<Vec<&str>> = LazyLock::new(|| {
    [SUMMARY, COUNT, DISPLAY_TIME]
        .into_iter()
        .chain(RECORD_NAMES.iter().map(String::as_str))
        .collect()
});

/// What separates [`FEATURES_ALERTED`] entries: a unit separator, which no
/// session name holds, where a space may be in a project's name.
const ENTRY_SEPARATOR: &str = "\x1f";

/// Publish the snapshot of every project registered in `projects_dir`. No
/// server running publishes nothing.
pub fn refresh(projects_dir: &Path, tmux_server: Option<&str>) -> Result<()> {
    let Some(socket) = tmux::socket_path(tmux_server)? else {
        return Ok(());
    };
    let _lock = tmux_lock::lock(&socket, "refresh")?;
    let Some(published) = options::read(tmux_server, SESSION_OPTIONS, WINDOW_READ, &GLOBAL_READ)?
    else {
        return Ok(());
    };
    let snapshot = attention::all(projects_dir, tmux_server)?;
    write(
        tmux_server,
        &commands(&snapshot, &published, Timestamp::now()),
    )
}

/// Run `commands`, the client tail last, in as many `tmux` calls as they
/// need ([`options::run`]). A client that detached since the read cuts that
/// tail short, but the options are written by then.
fn write(tmux_server: Option<&str>, commands: &[Command]) -> Result<()> {
    match options::run(tmux_server, commands) {
        Err(PmError::Tmux(msg)) if msg.contains("can't find client") => Ok(()),
        result => result,
    }
}

/// What turns `published` into `snapshot`, as of `now`: the announcement
/// of any alerts ([`announce`]), the changed options, then a redraw for
/// each client.
fn commands(snapshot: &Snapshot, published: &Options, now: Timestamp) -> Vec<Command> {
    let mut writes = Vec::new();
    let mut alerts = Vec::new();
    let mut sessions: HashSet<&str> = HashSet::new();
    let mut windows: HashSet<&str> = HashSet::new();
    let mut needing = Vec::new();
    let recorded = features_alerted(&published.global);
    let recorded_for = |session: &str| {
        recorded
            .iter()
            .find(|(s, _)| *s == session)
            .map(|(_, kinds)| *kinds)
    };
    // Nothing published yet: the server is new, and what a closed feature
    // needs was set before it.
    let first_publish = published.global.get(COUNT).is_empty();
    let mut record = Vec::new();
    for feature in &snapshot.features {
        // A session made since the read is published next time.
        let Some(held) = published
            .sessions
            .iter()
            .find(|s| s.target == feature.session)
        else {
            let mut kinds = recorded_for(&feature.session).map(str::to_string);
            if !feature.session_exists {
                let previous = match &kinds {
                    Some(kinds) => Some(Judged {
                        alerted: Judged::parse_alerted(kinds),
                        ..Judged::default()
                    }),
                    None if first_publish => None,
                    None => Some(Judged::default()),
                };
                let verdict = transition::judge_feature(previous.as_ref(), feature);
                if verdict.alert {
                    alerts.push(alert(&feature.session, &feature.attention, &[]));
                }
                kinds = verdict.judged.alerted_list();
            }
            record.extend(kinds.map(|kinds| feature_entry(&feature.session, &kinds)));
            continue;
        };
        sessions.insert(&feature.session);
        let verdict = transition::judge_feature(previous(held).as_ref(), feature);
        if verdict.alert {
            alerts.push(alert(&feature.session, &feature.attention, &feature.agents));
        }
        if let Some(kinds) = verdict.judged.alerted_list() {
            record.push(feature_entry(&feature.session, &kinds));
        }
        needing.extend(verdict.judged.attention);
        let values = session_values(feature, &verdict.judged, now);
        diff(&mut writes, Scope::Session(&feature.session), held, &values);
        agent_windows(&mut writes, &mut windows, published, &feature.agents);
    }
    for project in &snapshot.projects {
        let Some(main) = &project.main else {
            continue;
        };
        let Some(held) = published.sessions.iter().find(|s| s.target == main.session) else {
            continue;
        };
        sessions.insert(&main.session);
        let verdict = transition::judge_main(previous(held).as_ref(), main);
        if verdict.alert {
            alerts.push(alert(&main.session, &main.attention, &main.agents));
        }
        needing.extend(verdict.judged.attention);
        let orchestrator = scope::orchestrator(Path::new(&project.root));
        let mut values = main_values(&project.name, main, &orchestrator, &verdict.judged, now);
        let features = snapshot
            .features
            .iter()
            .filter(|f| f.project == project.name);
        values.push((PROJECT_SUMMARY, Some(project_summary(features))));
        diff(&mut writes, Scope::Session(&main.session), held, &values);
        agent_windows(&mut writes, &mut windows, published, &main.agents);
    }

    let names = |skipped: bool| -> HashSet<String> {
        snapshot
            .projects
            .iter()
            .filter(|p| skipped || p.skipped.is_none())
            .map(|p| format_text(&p.name))
            .collect()
    };
    let (registered, read) = (names(true), names(false));
    // A project that couldn't be read keeps its features' record.
    for project in snapshot.projects.iter().filter(|p| p.skipped.is_some()) {
        let prefix = tmux::session_name(&project.name, "");
        record.extend(
            recorded
                .iter()
                .filter(|(session, _)| session.starts_with(&prefix))
                .map(|(session, kinds)| feature_entry(session, kinds)),
        );
    }
    let ours = |session: &str| {
        published.sessions.iter().any(|s| {
            let project = s.get(PROJECT);
            s.target == session
                && !project.is_empty()
                && (read.contains(project) || !registered.contains(project))
        })
    };
    for held in &published.sessions {
        if ours(&held.target) && !sessions.contains(held.target.as_str()) {
            clear(
                &mut writes,
                Scope::Session(&held.target),
                held,
                SESSION_OPTIONS,
            );
        }
    }
    for held in &published.windows {
        if !held.get(AGENT).is_empty()
            && ours(&held.session)
            && !windows.contains(held.target.as_str())
        {
            clear(
                &mut writes,
                Scope::Window(&held.target),
                held,
                WINDOW_OPTIONS,
            );
        }
    }

    diff(
        &mut writes,
        Scope::Global,
        &published.global,
        &global_values(needing, &record),
    );

    // The announcement goes first: a refresh cut short after recording an
    // alert, but before announcing it, would never announce it, since the
    // record is what the next refresh judges against.
    let mut writes = [announce(&alerts, published, now), writes].concat();
    if !writes.is_empty() {
        writes.extend(
            published
                .clients
                .iter()
                .map(|c| options::refresh_status(&c.name)),
        );
    }
    writes
}

/// Publish each of `agents`' windows, adding them to `windows`.
fn agent_windows<'a>(
    writes: &mut Vec<Command>,
    windows: &mut HashSet<&'a str>,
    published: &Options,
    agents: &'a [AgentSnapshot],
) {
    for agent in agents {
        let Some(window) = agent.window.as_deref() else {
            continue;
        };
        let Some(held) = published.windows.iter().find(|w| w.target == window) else {
            continue;
        };
        windows.insert(window);
        let mut values = window_values(agent);
        values.push((AGENT_LATEST, latest_value(agent)));
        diff(writes, Scope::Window(window), held, &values);
    }
}

/// What a session's options record of its last judgement; `None` for a
/// session pm has not published to yet, which was just opened.
fn previous(held: &Holder) -> Option<Judged> {
    if held.get(PROJECT).is_empty() {
        return None;
    }
    Some(Judged {
        attention: Judged::parse_attention(held.get(ATTENTION)),
        alerted: Judged::parse_alerted(held.get(ALERTED)),
    })
}

/// Set each of `values` that differs from what `held` has; a `None` value
/// is unset.
fn diff(writes: &mut Vec<Command>, scope: Scope, held: &Holder, values: &[(&str, Option<String>)]) {
    for (name, value) in values {
        let now = held.get(name);
        let want = value.as_deref().map(options::cap).unwrap_or_default();
        if now != want {
            writes.push(options::set(scope, name, value.as_deref()));
        }
    }
}

fn clear(writes: &mut Vec<Command>, scope: Scope, held: &Holder, names: &[&str]) {
    for name in names.iter().filter(|n| !held.get(n).is_empty()) {
        writes.push(options::set(scope, name, None));
    }
}

#[cfg(test)]
mod tests;

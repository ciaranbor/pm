//! Bare `pm feat status`: what needs the user's attention, for one feature
//! or, from `main`, the [`super::attention`] snapshot of every feature in
//! the project (all projects with `--all`), with a row for a main scope
//! that needs it too. Each agent's latest line follows its scope's row.
//! `pm feat list` is the inventory (branch, base, PR); this view omits those.

use std::path::Path;

use jiff::Timestamp;

use crate::error::Result;
use crate::state::feature::{FeatureState, Progress};
use crate::state::paths;
use crate::state::runtime::{self, Latest};
use crate::state::scope::{self, TeamStatus};

use crate::term::{self, Line, Role, Span, Text};

use super::attention::{
    self, Activity, AgentSnapshot, AgentState, Attention, AttentionKind, FeatureSnapshot,
    ProjectSnapshot,
};

/// Summary lines shown in a single feature's view.
const SUMMARY_HEAD_LINES: usize = 10;

/// One scope: what it needs (as its row in [`rows`] says), reason, last
/// activity and, for a feature, its summary head, styled like [`rows`].
pub fn feature(project_root: &Path, name: &str, tmux_server: Option<&str>) -> Result<Vec<Line>> {
    let team = TeamStatus::load(project_root, name)?;
    let recorded = match name {
        scope::MAIN => None,
        _ => Some(FeatureState::load(&paths::features_dir(project_root), name)?.last_active),
    };
    let snapshot = attention::project(project_root, tmux_server)?;
    let (kind, agents) = match name {
        scope::MAIN => snapshot
            .projects
            .iter()
            .find_map(|p| p.main.as_ref())
            .map(|main| (main.attention.kind, &main.agents[..])),
        _ => snapshot
            .features
            .iter()
            .find(|f| f.name == name)
            .map(|f| (f.attention.kind, &f.agents[..])),
    }
    .unwrap_or((AttentionKind::None, &[]));
    let mut head = vec![
        Role::Name.span(name),
        Span::plain("  "),
        label(kind, team.progress),
    ];
    if let Some(active) = runtime::scope_last_activity(project_root, name).or(recorded) {
        head.push(Span::plain("  "));
        head.push(Role::Dim.span(format!("(last active {})", age(active, Timestamp::now()))));
    }
    let mut lines = vec![Line::from(head)];
    if let Some(reason) = team.reason() {
        let reason = match team.agent() {
            Some(agent) => format!("{reason} ({agent})"),
            None => reason.to_string(),
        };
        lines.push(Line::from(vec![
            Role::Header.span("blocked on:"),
            Span::plain(" "),
            Role::Bad.span(reason),
        ]));
    }
    let mut latest = latest_lines(agents, "  ").peekable();
    if latest.peek().is_some() {
        lines.push(Line::from(Role::Header.span("latest:")));
        lines.extend(latest.map(|line| Line::from(Role::Dim.span(line))));
    }
    if name == scope::MAIN {
        return Ok(lines);
    }
    let path = paths::summary_path(project_root, name);
    match std::fs::read_to_string(&path) {
        Ok(summary) if !summary.trim().is_empty() => {
            lines.push(Line::from(vec![
                Role::Header.span("summary"),
                Role::Dim.span(format!(" ({})", path.display())),
                Role::Header.span(":"),
            ]));
            let body: Vec<&str> = summary.trim_end().lines().collect();
            lines.extend(
                body.iter()
                    .take(SUMMARY_HEAD_LINES)
                    .map(|l| match l.trim_end() {
                        "" => Line::from(""),
                        l => Line::markdown(vec![Span::plain("  ")], l),
                    }),
            );
            if body.len() > SUMMARY_HEAD_LINES {
                lines.push(Line::from(Role::Dim.span(format!(
                    "  … {} more lines (`pm feat summary show {name}`)",
                    body.len() - SUMMARY_HEAD_LINES
                ))));
            }
        }
        _ => lines.push(Line::from(Role::Dim.span("no summary"))),
    }
    Ok(lines)
}

/// Every feature of the project at `project_root`, or only `name`: rows,
/// or the snapshot as JSON.
pub fn project(
    project_root: &Path,
    name: Option<&str>,
    json: bool,
    tmux_server: Option<&str>,
) -> Result<Text> {
    let mut snapshot = attention::project(project_root, tmux_server)?;
    if let Some(name) = name {
        snapshot.features.retain(|f| f.name == name);
    }
    if json {
        return Ok(Text::from_iter([Line::from(serde_json::to_string_pretty(
            &snapshot,
        )?)]));
    }
    let mains = if name.is_some() {
        &[][..]
    } else {
        &snapshot.projects[..]
    };
    Ok(rows(&snapshot.features, mains, false).into_iter().collect())
}

/// Every feature of every registered project, with a line for each project
/// skipped: rows, or the snapshot as JSON.
pub fn all(projects_dir: &Path, json: bool, tmux_server: Option<&str>) -> Result<Text> {
    let snapshot = attention::all(projects_dir, tmux_server)?;
    if json {
        return Ok(Text::from_iter([Line::from(serde_json::to_string_pretty(
            &snapshot,
        )?)]));
    }
    let mut text: Text = rows(&snapshot.features, &snapshot.projects, true)
        .into_iter()
        .collect();
    text.extend(snapshot.projects.iter().filter_map(|p| {
        let why = p.skipped.as_ref()?;
        Some(Line::from(vec![
            Role::Name.span(&p.name),
            Span::plain(": "),
            Role::Warn.span(format!("skipped ({why})")),
        ]))
    }));
    Ok(text)
}

/// One row per feature, in the snapshot's order, and one for each of
/// `projects`' main scopes that needs attention, ranked among them: name
/// (with its project when `with_project`), what it needs (its progress when
/// nothing), its agents, how long it has waited on background work or been
/// quiet, and the detail.
pub fn rows(
    features: &[FeatureSnapshot],
    projects: &[ProjectSnapshot],
    with_project: bool,
) -> Vec<Line> {
    let now = Timestamp::now();
    let name = |project: &str, name: &str| {
        let name = if with_project {
            format!("{project}/{name}")
        } else {
            name.to_string()
        };
        vec![Role::Name.span(name)]
    };
    let quiet = |working, background_since, last_activity| {
        let quiet = match attention::activity(working, background_since, last_activity, now) {
            Some(Activity::Background(since)) => format!("background {}", span(since, now)),
            Some(Activity::Quiet(since)) => format!("quiet {}", span(since, now)),
            Some(Activity::Working) | None => return Vec::new(),
        };
        vec![Role::Dim.span(quiet)]
    };
    let detail = |attention: &Attention| vec![Span::plain(detail(attention))];
    let features = features.iter().map(|f| {
        (
            f.attention.kind,
            vec![
                name(&f.project, &f.name),
                vec![label(f.attention.kind, f.progress)],
                agents(f.session_exists, &f.agents),
                quiet(f.working, f.background_since, f.last_activity),
                detail(&f.attention),
            ],
            &f.agents[..],
        )
    });
    let mains = projects.iter().filter_map(|p| {
        let main = p.main.as_ref()?;
        let kind = main.attention.kind;
        (kind != AttentionKind::None).then(|| {
            (
                kind,
                vec![
                    name(&p.name, scope::MAIN),
                    vec![kind_span(kind)],
                    agents(main.session_exists, &main.agents),
                    quiet(main.working, main.background_since, main.last_activity),
                    detail(&main.attention),
                ],
                &main.agents[..],
            )
        })
    });
    let mut rendered: Vec<_> = features.chain(mains).collect();
    rendered.sort_by_key(|(kind, _, _)| *kind);
    let (cells, agents): (Vec<_>, Vec<_>) = rendered
        .into_iter()
        .map(|(_, cells, agents)| (cells, agents))
        .unzip();
    term::columns(cells)
        .into_iter()
        .zip(agents)
        .flat_map(|(row, agents)| {
            std::iter::once(row)
                .chain(latest_lines(agents, "    ").map(|line| Line::from(Role::Dim.span(line))))
        })
        .collect()
}

/// What a scope needs: its attention, else its progress — wip while a
/// ready scope is not yet judged ready (see [`attention::attention`]).
fn label(kind: AttentionKind, progress: Progress) -> Span {
    match kind {
        AttentionKind::None if progress == Progress::Ready => progress_span(Progress::Wip),
        AttentionKind::None => progress_span(progress),
        kind => kind_span(kind),
    }
}

fn kind_span(kind: AttentionKind) -> Span {
    let role = match kind {
        AttentionKind::Blocked
        | AttentionKind::Asking
        | AttentionKind::Dead
        | AttentionKind::Denied
        | AttentionKind::Conflicts
        | AttentionKind::CiFailing => Role::Bad,
        AttentionKind::Unarmed | AttentionKind::Stalled | AttentionKind::Cleanup => Role::Warn,
        AttentionKind::Ready => Role::Good,
        AttentionKind::None => Role::Dim,
    };
    role.span(kind.to_string())
}

fn progress_span(progress: Progress) -> Span {
    let role = match progress {
        Progress::Blocked => Role::Bad,
        Progress::Ready => Role::Good,
        Progress::Wip => Role::Dim,
    };
    role.span(progress.to_string())
}

/// `<indent><agent>: <latest line>` for each of `agents` that has one.
fn latest_lines<'a>(
    agents: &'a [AgentSnapshot],
    indent: &'a str,
) -> impl Iterator<Item = String> + 'a {
    agents
        .iter()
        .filter_map(move |a| Some(latest_line(indent, &a.name, a.latest.as_ref()?)))
}

fn latest_line(indent: &str, agent: &str, latest: &Latest) -> String {
    let width = attention::LATEST_WIDTH.saturating_sub(agent.chars().count() + 2);
    let text = crate::text::ellipsize(&latest.text, width);
    format!("{indent}{agent}: {text}").trim_end().to_string()
}

/// `agent:state` for each agent, `+N` for its unread messages; `no session`
/// when the scope's session is closed.
fn agents(session_exists: bool, agents: &[AgentSnapshot]) -> Vec<Span> {
    if !session_exists {
        return vec![Role::Dim.span("no session")];
    }
    let mut spans = Vec::new();
    for (i, a) in agents.iter().enumerate() {
        if i > 0 {
            spans.push(Span::plain(" "));
        }
        let role = match a.state {
            AgentState::Dead | AgentState::Asking => Role::Bad,
            AgentState::Unarmed => Role::Warn,
            AgentState::Idle | AgentState::Stopped | AgentState::Closed => Role::Dim,
            AgentState::Busy | AgentState::Background => Role::Plain,
        };
        spans.push(role.span(format!("{}:{}", a.name, a.state)));
        if a.unread > 0 {
            spans.push(Role::Warn.span(format!("+{}", a.unread)));
        }
    }
    spans
}

/// What a stalled scope is doing, which its attention has no detail for.
pub(crate) const STALLED: &str = "every agent idle, no unread messages";

fn detail(attention: &Attention) -> String {
    match (attention.kind, &attention.agent, &attention.detail) {
        (AttentionKind::Blocked, Some(agent), Some(reason)) => format!("{agent}: {reason}"),
        (AttentionKind::Blocked, Some(agent), None) => format!("{agent}: (no reason given)"),
        (AttentionKind::Stalled, _, _) => STALLED.to_string(),
        (_, _, Some(detail)) => detail.clone(),
        _ => String::new(),
    }
}

/// The summary's first line of text, skipping headings.
pub(crate) fn first_line(project_root: &Path, name: &str) -> Option<String> {
    let summary = std::fs::read_to_string(paths::summary_path(project_root, name)).ok()?;
    summary
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
}

fn age(then: Timestamp, now: Timestamp) -> String {
    if (now - then).as_secs() < 60 {
        return "just now".to_string();
    }
    format!("{} ago", span(then, now))
}

/// How long ago `then` was, rounded down to its largest unit: `5m`, `3h`,
/// `2d`.
pub(crate) fn span(then: Timestamp, now: Timestamp) -> String {
    let secs = (now - then).as_secs().max(0);
    match secs {
        0..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{feat_status::feat_status, feat_summary};
    use crate::testing::{TestServer, agent_entry};
    use tempfile::tempdir;

    fn plain(lines: Vec<Line>) -> Vec<String> {
        lines.iter().map(Line::plain).collect()
    }

    fn write_summary(project: &Path, name: &str, body: &str) {
        std::fs::write(feat_summary::path(project, name).unwrap(), body).unwrap();
    }

    fn add_feature(project: &Path, name: &str) {
        let features_dir = paths::features_dir(project);
        let mut state = FeatureState::load(&features_dir, "login").unwrap();
        state.branch = name.to_string();
        state.worktree = name.to_string();
        state.save(&features_dir, name).unwrap();
    }

    #[test]
    fn project_view_puts_the_most_urgent_first_with_who_is_blocked() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");
        add_feature(&project, "auth");
        add_feature(&project, "search");
        feat_status(
            &project,
            "login",
            Progress::Blocked,
            Some("which DB?"),
            Some("implementer"),
            crate::testing::NO_SERVER,
        )
        .unwrap();
        write_summary(&project, "auth", "# auth\n\nAdds OAuth login\n\n## More\n");
        feat_status(
            &project,
            "auth",
            Progress::Ready,
            None,
            None,
            crate::testing::NO_SERVER,
        )
        .unwrap();

        let lines = super::project(&project, None, false, server.name())
            .unwrap()
            .plain_lines();

        assert_eq!(
            lines,
            vec![
                "login   blocked  no session  implementer: which DB?",
                "auth    ready    no session  Adds OAuth login",
                "search  wip      no session",
            ]
        );
    }

    #[test]
    fn feature_view_shows_the_reason_and_the_summary_head() {
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        feat_status(
            &project,
            "login",
            Progress::Blocked,
            Some("which DB?"),
            Some("implementer"),
            crate::testing::NO_SERVER,
        )
        .unwrap();
        assert_eq!(
            plain(feature(&project, "login", crate::testing::NO_SERVER).unwrap())[2],
            "no summary"
        );

        let body: String = (1..=12).map(|i| format!("line {i}\n")).collect();
        write_summary(&project, "login", &body);
        let lines = plain(feature(&project, "login", crate::testing::NO_SERVER).unwrap());

        assert!(
            lines[0].starts_with("login  blocked  (last active "),
            "{lines:?}"
        );
        assert_eq!(lines[1], "blocked on: which DB? (implementer)");
        assert_eq!(lines[3], "  line 1");
        assert_eq!(lines[12], "  line 10");
        assert!(lines[13].starts_with("  … 2 more lines"), "{lines:?}");
        assert_eq!(lines.len(), 14);
    }

    #[test]
    fn feature_view_says_asking_as_the_list_does() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, project_name) = server.setup_project_with_feature(dir.path(), "login");
        let session = crate::tmux::session_name(&project_name, "login");
        server.spawn_fake_agent(&project, &session, "login", "implementer");
        let waiting =
            runtime::Waiting::now(runtime::WaitingKind::Question, Some("Which DB?".into()));
        runtime::write_waiting(&project, "login", "implementer", &waiting).unwrap();

        let list = super::project(&project, None, false, server.name())
            .unwrap()
            .plain_lines();
        let view = plain(feature(&project, "login", server.name()).unwrap());

        assert!(list[0].starts_with("login  asking"), "{list:?}");
        assert!(view[0].starts_with("login  asking"), "{view:?}");
    }

    #[test]
    fn feature_view_is_styled_on_a_terminal() {
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        feat_status(
            &project,
            "login",
            Progress::Blocked,
            Some("which DB?"),
            None,
            crate::testing::NO_SERVER,
        )
        .unwrap();
        write_summary(&project, "login", "# Login\n\nAdds **OAuth**\n");
        let text: Text = feature(&project, "login", crate::testing::NO_SERVER)
            .unwrap()
            .into_iter()
            .collect();

        let styled = term::Output::Styled {
            color: true,
            width: 80,
        }
        .render(&text);
        let red = anstyle::AnsiColor::Red.on_default().render().to_string();
        assert!(styled.contains(&format!("{red}blocked")), "{styled:?}");
        assert!(!styled.contains("**OAuth**"), "{styled:?}");
        assert_eq!(
            text.plain_lines()[3..],
            ["  # Login", "", "  Adds **OAuth**"],
            "plain output keeps the markdown source"
        );
    }

    #[test]
    fn feature_view_lists_each_agents_latest_line_before_the_summary() {
        use crate::state::agent::{AgentEntry, AgentRegistry};
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        let agents_dir = paths::agents_dir(&project);
        let mut registry = AgentRegistry::load(&agents_dir, "login").unwrap();
        registry.register(
            "worker",
            AgentEntry {
                session_id: "s1".into(),
                ..agent_entry("worker")
            },
        );
        registry.save(&agents_dir, "login").unwrap();
        let transcript = dir.path().join("s1.jsonl");
        let reply = serde_json::json!({"type": "assistant", "uuid": "a1",
            "message": {"content": [{"type": "text", "text": "Login works"}]}});
        std::fs::write(&transcript, format!("{reply}\n")).unwrap();
        runtime::write_session_path(
            &project,
            "login",
            "worker",
            runtime::SessionPath::Transcript,
            Some(&transcript),
        )
        .unwrap();

        let lines = plain(feature(&project, "login", crate::testing::NO_SERVER).unwrap());
        assert_eq!(
            lines[1..4],
            ["latest:", "  worker: Login works", "no summary"]
        );
    }

    fn scope_agent(name: &str, state: AgentState) -> AgentSnapshot {
        AgentSnapshot {
            name: name.into(),
            state,
            unread: 0,
            window: None,
            pane: None,
            waiting: None,
            latest: None,
            denied: None,
        }
    }

    fn snapshot_feature(
        name: &str,
        attention: Attention,
        agents: Vec<AgentSnapshot>,
        last_activity: Option<Timestamp>,
    ) -> FeatureSnapshot {
        FeatureSnapshot {
            project: "app".into(),
            name: name.into(),
            attention,
            progress: Progress::Wip,
            blocked_reason: None,
            blocked_by: None,
            summary: None,
            lifecycle: crate::state::feature::FeatureStatus::Wip,
            pr: None,
            pr_checks: None,
            pr_standing: None,
            session: format!("app/{name}"),
            session_exists: true,
            agents,
            working: false,
            background_since: None,
            last_activity,
        }
    }

    fn needs(kind: AttentionKind, detail: Option<&str>) -> Attention {
        Attention {
            kind,
            detail: detail.map(str::to_string),
            agent: None,
        }
    }

    #[test]
    fn a_main_needing_attention_is_ranked_among_the_features_and_quiet_shows_how_long() {
        let hours = |h| Some(Timestamp::now() - jiff::SignedDuration::from_hours(h));
        let features = [
            snapshot_feature(
                "login",
                needs(AttentionKind::Dead, Some("qa: window missing")),
                vec![scope_agent("qa", AgentState::Dead)],
                None,
            ),
            snapshot_feature(
                "search",
                needs(AttentionKind::Stalled, None),
                vec![scope_agent("implementer", AgentState::Idle)],
                hours(3),
            ),
        ];
        let main = |attention: Attention| ProjectSnapshot {
            name: "app".into(),
            root: "/src/app".into(),
            skipped: None,
            home: false,
            main: Some(attention::ScopeSnapshot {
                session: "app/main".into(),
                session_exists: true,
                agents: vec![scope_agent("main", AgentState::Asking)],
                attention,
                progress: Progress::Wip,
                blocked_reason: None,
                blocked_by: None,
                working: false,
                background_since: None,
                last_activity: None,
            }),
        };

        let lines = plain(rows(
            &features,
            &[main(needs(
                AttentionKind::Asking,
                Some("main: plan approval"),
            ))],
            true,
        ));
        assert_eq!(
            lines,
            vec![
                "app/main    asking   main:asking                 main: plan approval",
                "app/login   dead     qa:dead                     qa: window missing",
                "app/search  stalled  implementer:idle  quiet 3h  \
                 every agent idle, no unread messages",
            ]
        );

        let lines = plain(rows(
            &features,
            &[main(needs(AttentionKind::None, None))],
            false,
        ));
        assert_eq!(lines.len(), 2, "a main that needs nothing has no row");
        assert!(lines[0].starts_with("login "), "{lines:?}");
    }

    #[test]
    fn a_ready_feature_reads_wip_while_an_agent_is_busy() {
        let row = |state| {
            let mut f = snapshot_feature(
                "login",
                needs(AttentionKind::None, None),
                vec![scope_agent("implementer", state)],
                None,
            );
            f.progress = Progress::Ready;
            f.attention = attention::attention(&f);
            plain(rows(&[f], &[], false)).remove(0)
        };
        assert_eq!(row(AgentState::Busy), "login  wip  implementer:busy");
        assert_eq!(row(AgentState::Idle), "login  ready  implementer:idle");
    }

    #[test]
    fn each_agents_latest_line_follows_its_scopes_row_cut_to_fit() {
        let said = |name: &str, text: &str| AgentSnapshot {
            latest: Some(Latest {
                text: text.into(),
                at: None,
            }),
            ..scope_agent(name, AgentState::Idle)
        };
        let features = [
            snapshot_feature(
                "login",
                needs(AttentionKind::None, None),
                vec![
                    said("implementer", "Fixed the bug"),
                    scope_agent("qa", AgentState::Idle),
                    said("reviewer", &"word ".repeat(40)),
                ],
                None,
            ),
            snapshot_feature("api", needs(AttentionKind::None, None), Vec::new(), None),
        ];
        let lines = plain(rows(&features, &[], false));
        assert_eq!(
            lines[0],
            "login  wip  implementer:idle qa:idle reviewer:idle"
        );
        assert_eq!(lines[1], "    implementer: Fixed the bug");
        assert!(
            lines[2].starts_with("    reviewer: word word"),
            "{}",
            lines[2]
        );
        assert!(lines[2].ends_with("word…"), "{}", lines[2]);
        assert!(lines[2].trim_start().chars().count() <= attention::LATEST_WIDTH);
        assert_eq!(lines[3], "api    wip");
        assert_eq!(lines.len(), 4);

        // A name that fills the line leaves no room for the text.
        let long = "a".repeat(attention::LATEST_WIDTH);
        let latest = said(&long, "Fixed the bug").latest.unwrap();
        assert_eq!(latest_line("  ", &long, &latest), format!("  {long}:"));
    }

    #[test]
    fn feature_view_dates_the_last_activity_by_its_agents() {
        let dir = tempdir().unwrap();
        let (project, _, _) =
            TestServer::new().setup_project_with_feature_no_tmux(dir.path(), "login");
        runtime::set_activity(
            &project,
            "login",
            "implementer",
            Timestamp::now() - jiff::SignedDuration::from_hours(3),
        );

        let lines = plain(feature(&project, "login", crate::testing::NO_SERVER).unwrap());

        assert_eq!(lines[0], "login  wip  (last active 3h ago)");
    }

    #[test]
    fn a_blocked_main_has_a_view_of_its_own_and_a_row_in_the_projects() {
        let dir = tempdir().unwrap();
        let server = TestServer::new();
        let (project, _, _) = server.setup_project_with_feature_no_tmux(dir.path(), "login");
        assert_eq!(
            plain(feature(&project, "main", crate::testing::NO_SERVER).unwrap()),
            ["main  wip"]
        );

        feat_status(
            &project,
            "main",
            Progress::Blocked,
            Some("next item?"),
            Some("main"),
            crate::testing::NO_SERVER,
        )
        .unwrap();

        assert_eq!(
            plain(feature(&project, "main", crate::testing::NO_SERVER).unwrap()),
            ["main  blocked", "blocked on: next item? (main)"]
        );
        assert_eq!(
            super::project(&project, None, false, server.name())
                .unwrap()
                .plain_lines(),
            [
                "main   blocked  no session  main: next item?",
                "login  wip      no session",
            ]
        );
    }

    #[test]
    fn age_rounds_down_to_the_largest_unit() {
        let now = Timestamp::now();
        let ago = |secs| age(now - jiff::SignedDuration::from_secs(secs), now);
        assert_eq!(ago(5), "just now");
        assert_eq!(ago(150), "2m ago");
        assert_eq!(ago(7300), "2h ago");
        assert_eq!(ago(200_000), "2d ago");
    }
}

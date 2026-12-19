//! Which changes to a scope's attention alert the user. The tmux refresh
//! and `pm serve` share the rule; each keeps what it last judged of a scope
//! ([`Judged`]) and hands it back with the next snapshot — tmux in the
//! scope's session options, and for every feature in one global option,
//! which is all a closed feature has; serve in memory ([`Watch`]), which
//! judges closed features alongside the rest.
//!
//! A scope alerts as it enters blocked or ready, and as each of its agents
//! starts asking: every agent's ask is an episode of its own, alerted as it
//! begins and ended as that agent stops asking, whoever else still asks. A
//! kind's episode lasts while its condition holds, not while it is the
//! scope's attention:
//! a blocked or ready scope whose agent asks alerts the dialog, which
//! outranks both, and once it is answered reads blocked or ready again
//! without being newly so; a kind that begins while outranked alerts once
//! it is the attention. Nor is a ready feature newly ready whose agent
//! turns busy and goes idle again: a busy agent holds back only the
//! attention, not the episode, so a feature marked ready mid-turn alerts
//! once, when its team is next not busy. A scope judged for the first
//! time — a session just opened, or a watcher just started — shows a
//! standing blocked or ready without alerting it, even while a busy agent
//! holds it back: it was set before, and alerted then if anyone was
//! watching. A dialog up now still alerts.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::Serialize;

use crate::state::feature::{FeatureStatus, Progress};
use crate::state::scope;

use super::view::agent_attention;
use super::{
    AgentSnapshot, AgentState, Attention, AttentionKind, FeatureSnapshot, ScopeSnapshot, Snapshot,
};

/// The kinds that alert.
const ALERTING: [AttentionKind; 3] = [
    AttentionKind::Blocked,
    AttentionKind::Asking,
    AttentionKind::Ready,
];

/// What a scope's last judgement left behind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Judged {
    /// The attention the scope showed.
    pub attention: Option<AttentionKind>,
    /// The scope-wide kinds (blocked, ready) alerted on whose condition
    /// still held.
    pub alerted: Vec<AttentionKind>,
    /// The agents whose ask alerted and who still ask.
    pub asking: BTreeSet<String>,
    /// Read from a record that named no agent for an ask that alerted: every
    /// agent asking at the next judgement counts as alerted.
    asking_unnamed: bool,
}

impl Judged {
    /// What alerted, as a comma-separated list of kinds, an ask as
    /// `asking:<agent>`; `None` when nothing did.
    pub fn alerted_list(&self) -> Option<String> {
        let kinds = self.alerted.iter().map(ToString::to_string);
        let asking = self
            .asking
            .iter()
            .map(|agent| format!("{}:{agent}", AttentionKind::Asking));
        let all: Vec<String> = kinds.chain(asking).collect();
        Some(all.join(",")).filter(|v| !v.is_empty())
    }

    /// What an [`Self::alerted_list`] says alerted. A bare `asking`, which
    /// names no agent, counts every agent asking next as alerted.
    pub fn parse_alerted(list: &str) -> Self {
        let asking = AttentionKind::Asking.to_string();
        let entries: Vec<&str> = list.split(',').collect();
        Self {
            attention: None,
            alerted: [AttentionKind::Blocked, AttentionKind::Ready]
                .into_iter()
                .filter(|k| entries.contains(&k.to_string().as_str()))
                .collect(),
            asking: entries
                .iter()
                .filter_map(|e| e.strip_prefix(asking.as_str())?.strip_prefix(':'))
                .filter(|agent| !agent.is_empty())
                .map(str::to_string)
                .collect(),
            asking_unnamed: entries.contains(&asking.as_str()),
        }
    }

    /// The alerting kind `shown` names; any other kind never decides an
    /// alert, so it reads as none.
    pub fn parse_attention(shown: &str) -> Option<AttentionKind> {
        ALERTING.into_iter().find(|k| k.to_string() == shown)
    }
}

/// A scope's judgement: what to keep for the next, and what to alert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub judged: Judged,
    /// The attention of each alert: the scope's for blocked or ready, each
    /// newly asking agent's for an ask.
    pub alerts: Vec<Attention>,
}

/// Judge `feature` against what its last judgement left, `None` when it has
/// had none.
pub fn judge_feature(previous: Option<&Judged>, feature: &FeatureSnapshot) -> Verdict {
    judge(previous, &feature.attention, &feature.agents, |k| {
        feature_holds(feature, k)
    })
}

/// Judge a main scope, which is never ready: it alerts on blocked and
/// asking.
pub fn judge_main(previous: Option<&Judged>, main: &ScopeSnapshot) -> Verdict {
    judge(previous, &main.attention, &main.agents, |k| {
        main_holds(main, k)
    })
}

/// Judge a scope showing `attention`, with `agents`, where `holds` says
/// whether what makes it blocked or ready still does. Each agent's ask is
/// an episode of its own, alerted as it begins.
fn judge(
    previous: Option<&Judged>,
    attention: &Attention,
    agents: &[AgentSnapshot],
    holds: impl Fn(AttentionKind) -> bool,
) -> Verdict {
    let kind = attention.kind;
    let asking: Vec<&AgentSnapshot> = agents
        .iter()
        .filter(|a| a.state == AgentState::Asking)
        .collect();
    let mut judged = carried(previous, &holds, &asking);
    if previous.is_none() {
        for standing in [AttentionKind::Blocked, AttentionKind::Ready] {
            if holds(standing) {
                judged.alerted.push(standing);
            }
        }
    }
    let shown = previous.and_then(|p| p.attention);
    let mut alerts = Vec::new();
    if kind == AttentionKind::Asking {
        for agent in asking {
            if judged.asking.insert(agent.name.clone()) {
                alerts.push(agent_attention(agent, AttentionKind::Asking));
            }
        }
    } else if ALERTING.contains(&kind) && shown != Some(kind) && !judged.alerted.contains(&kind) {
        judged.alerted.push(kind);
        alerts.push(attention.clone());
    }
    judged.attention = (kind != AttentionKind::None).then_some(kind);
    Verdict { judged, alerts }
}

/// What `previous` alerted on that still holds: the scope-wide kinds whose
/// condition `holds`, and the agents still `asking`.
fn carried(
    previous: Option<&Judged>,
    holds: impl Fn(AttentionKind) -> bool,
    asking: &[&AgentSnapshot],
) -> Judged {
    let Some(previous) = previous else {
        return Judged::default();
    };
    Judged {
        alerted: previous
            .alerted
            .iter()
            .copied()
            .filter(|k| holds(*k))
            .collect(),
        asking: asking
            .iter()
            .filter(|a| previous.asking_unnamed || previous.asking.contains(&a.name))
            .map(|a| a.name.clone())
            .collect(),
        ..Judged::default()
    }
}

/// Whether what makes `feature` blocked or ready still holds, whatever
/// outranks it.
fn feature_holds(feature: &FeatureSnapshot, kind: AttentionKind) -> bool {
    match kind {
        AttentionKind::Blocked => feature.progress == Progress::Blocked,
        AttentionKind::Ready => {
            feature.progress == Progress::Ready || feature.lifecycle == FeatureStatus::Approved
        }
        _ => false,
    }
}

fn main_holds(main: &ScopeSnapshot, kind: AttentionKind) -> bool {
    kind == AttentionKind::Blocked && main.progress == Progress::Blocked
}

/// A scope entering a state that alerts, or one of its agents dying.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Transition {
    pub project: String,
    /// The feature, or `main`.
    pub scope: String,
    #[serde(flatten)]
    pub attention: Attention,
}

/// An episode over: a kind a scope alerted on whose condition no longer
/// holds, an agent no longer asking, or one no longer dead. Blocked and
/// ready are judged per scope, so their end names no agent.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ended {
    pub project: String,
    pub scope: String,
    pub kind: AttentionKind,
    pub agent: Option<String>,
}

impl Ended {
    /// Whether this is the end of the episode `transition` began.
    pub fn ends(&self, transition: &Transition) -> bool {
        self.project == transition.project
            && self.scope == transition.scope
            && self.kind == transition.attention.kind
            && (self.agent.is_none() || self.agent == transition.attention.agent)
    }
}

type ScopeKey = (String, String);

/// What a watcher of every scope last judged. A scope it has not read
/// since it started, or since its project was last unreadable, is judged
/// as never before; one that appears later is new, so a standing state it
/// shows does alert. An agent dies when it reads dead and did not before.
#[derive(Debug, Default)]
pub struct Watch {
    started: bool,
    scopes: HashMap<ScopeKey, Judged>,
    dead: HashSet<(String, String, String)>,
    /// The projects the last snapshot couldn't read.
    unread: HashSet<String>,
}

impl Watch {
    /// A watch that has seen `snapshot`, with nothing to report about it.
    pub fn start(snapshot: &Snapshot) -> Self {
        Self::default().observe(snapshot).0
    }

    /// The watch after `snapshot`, and the transitions into it.
    pub fn observe(&self, snapshot: &Snapshot) -> (Self, Vec<Transition>) {
        let mut next = Self {
            started: true,
            ..Self::default()
        };
        let mut transitions = Vec::new();
        let new = Judged::default();
        let unseen = |project: &str| !self.started || self.unread.contains(project);
        let previous = |key: &ScopeKey| match self.scopes.get(key) {
            Some(judged) => Some(judged),
            None if unseen(&key.0) => None,
            None => Some(&new),
        };
        let mut scopes: Vec<(ScopeKey, Verdict, &[AgentSnapshot])> = Vec::new();
        for f in &snapshot.features {
            let key = (f.project.clone(), f.name.clone());
            let verdict = judge_feature(previous(&key), f);
            scopes.push((key, verdict, &f.agents));
        }
        for p in &snapshot.projects {
            let Some(main) = &p.main else {
                // Unread this time: keep what was known, so it isn't new
                // when it reads again.
                next.scopes.extend(
                    self.scopes
                        .iter()
                        .filter(|((project, _), _)| *project == p.name)
                        .map(|(k, v)| (k.clone(), v.clone())),
                );
                next.dead
                    .extend(self.dead.iter().filter(|(pr, _, _)| *pr == p.name).cloned());
                next.unread.insert(p.name.clone());
                continue;
            };
            let key = (p.name.clone(), scope::MAIN.to_string());
            let verdict = judge_main(previous(&key), main);
            scopes.push((key, verdict, &main.agents));
        }
        for ((project, scope), verdict, agents) in scopes {
            let known = previous(&(project.clone(), scope.clone())).is_some();
            transitions.extend(verdict.alerts.into_iter().map(|attention| Transition {
                project: project.clone(),
                scope: scope.clone(),
                attention,
            }));
            for agent in agents.iter().filter(|a| a.state == AgentState::Dead) {
                let key = (project.clone(), scope.clone(), agent.name.clone());
                if known && !self.dead.contains(&key) {
                    transitions.push(Transition {
                        project: project.clone(),
                        scope: scope.clone(),
                        attention: agent_attention(agent, AttentionKind::Dead),
                    });
                }
                next.dead.insert(key);
            }
            next.scopes.insert((project, scope), verdict.judged);
        }
        (next, transitions)
    }

    /// The episodes this watch knew of that `next`, the watch after it,
    /// shows over, including those it started on: they may have alerted
    /// before it started. A scope gone ends all of its own.
    pub fn ended(&self, next: &Self) -> Vec<Ended> {
        let mut ended: Vec<Ended> = self
            .scopes
            .iter()
            .flat_map(|((project, scope), judged)| {
                let after = next.scopes.get(&(project.clone(), scope.clone()));
                let kinds = judged
                    .alerted
                    .iter()
                    .filter(move |k| !after.is_some_and(|j| j.alerted.contains(k)))
                    .map(|&kind| (kind, None));
                let asking = judged
                    .asking
                    .iter()
                    .filter(move |a| !after.is_some_and(|j| j.asking.contains(*a)))
                    .map(|a| (AttentionKind::Asking, Some(a.clone())));
                kinds.chain(asking).map(move |(kind, agent)| Ended {
                    project: project.clone(),
                    scope: scope.clone(),
                    kind,
                    agent,
                })
            })
            .chain(
                self.dead
                    .difference(&next.dead)
                    .map(|(project, scope, agent)| Ended {
                        project: project.clone(),
                        scope: scope.clone(),
                        kind: AttentionKind::Dead,
                        agent: Some(agent.clone()),
                    }),
            )
            .collect();
        ended.sort();
        ended
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::attention::{ProjectSnapshot, VERSION, WaitingSnapshot, attention};
    use crate::state::runtime::WaitingKind;
    use crate::state::scope::TeamStatus;

    fn agent(state: AgentState) -> AgentSnapshot {
        AgentSnapshot {
            name: "implementer".into(),
            state,
            unread: 0,
            window: Some("app/login:1".into()),
            pane: None,
            waiting: (state == AgentState::Asking).then(|| WaitingSnapshot {
                kind: WaitingKind::Permission,
                detail: "permission".into(),
                since: None,
                dialog: None,
            }),
            latest: None,
            denied: None,
        }
    }

    fn feature(progress: Progress, busy: bool, state: AgentState) -> FeatureSnapshot {
        let mut f = FeatureSnapshot {
            project: "app".into(),
            name: "login".into(),
            attention: Attention {
                kind: AttentionKind::None,
                detail: None,
                agent: None,
            },
            progress,
            blocked_reason: None,
            blocked_by: None,
            summary: Some("Adds login".into()),
            lifecycle: FeatureStatus::Review,
            pr: None,
            pr_checks: None,
            pr_standing: None,
            session: "app/login".into(),
            session_exists: true,
            agents: vec![agent(state)],
            working: busy,
            background_since: None,
            last_activity: None,
        };
        f.attention = attention(&f);
        f
    }

    fn snapshot(features: Vec<FeatureSnapshot>, main: Option<AgentState>) -> Snapshot {
        let main = main.map(|state| {
            let agents = vec![AgentSnapshot {
                name: "main".into(),
                ..agent(state)
            }];
            ScopeSnapshot::main_of(agents, TeamStatus::default())
        });
        Snapshot {
            version: VERSION,
            projects: vec![ProjectSnapshot {
                name: "app".into(),
                root: "/src/app".into(),
                skipped: None,
                home: false,
                main,
            }],
            features,
        }
    }

    fn main_with(progress: Progress, state: AgentState) -> ScopeSnapshot {
        let agents = vec![AgentSnapshot {
            name: "main".into(),
            ..agent(state)
        }];
        ScopeSnapshot::main_of(
            agents,
            TeamStatus {
                progress,
                ..TeamStatus::default()
            },
        )
    }

    #[test]
    fn a_red_pr_never_alerts_and_going_green_again_does_not_re_announce_ready() {
        use crate::commands::pr_poll::PrStanding;
        let wip = feature(Progress::Wip, false, AgentState::Idle);
        let ready = feature(Progress::Ready, false, AgentState::Idle);
        let announced = judge_feature(Some(&judge_feature(None, &wip).judged), &ready);
        assert!(!announced.alerts.is_empty());

        let mut judged = announced.judged;
        for standing in [
            PrStanding::CiFailing(vec!["test".into()]),
            PrStanding::Conflicts {
                base: "main".into(),
            },
        ] {
            let mut red = ready.clone();
            red.pr_standing = Some(standing);
            red.attention = attention(&red);
            let verdict = judge_feature(Some(&judged), &red);
            assert!(verdict.alerts.is_empty(), "{:?}", red.attention.kind);
            judged = verdict.judged;
        }
        assert!(judge_feature(Some(&judged), &ready).alerts.is_empty());
    }

    #[test]
    fn a_blocked_main_alerts_once_per_episode_but_not_when_first_judged() {
        let blocked = main_with(Progress::Blocked, AgentState::Idle);
        let wip = main_with(Progress::Wip, AgentState::Idle);

        let first = judge_main(None, &blocked);
        assert!(first.alerts.is_empty(), "standing since before");
        let entered = judge_main(Some(&judge_main(None, &wip).judged), &blocked);
        assert!(!entered.alerts.is_empty());
        assert_eq!(entered.judged.alerted, [AttentionKind::Blocked]);

        let asked = judge_main(
            Some(&entered.judged),
            &main_with(Progress::Blocked, AgentState::Asking),
        );
        assert!(!asked.alerts.is_empty(), "a dialog alerts while blocked");
        assert_eq!(asked.judged.attention, Some(AttentionKind::Asking));
        let closed = judge_main(Some(&asked.judged), &blocked);
        assert!(closed.alerts.is_empty(), "still the same blocked episode");
        assert_eq!(closed.judged.alerted, [AttentionKind::Blocked]);

        let answered = judge_main(Some(&entered.judged), &wip);
        assert!(answered.judged.alerted.is_empty());
        assert!(
            !judge_main(Some(&answered.judged), &blocked)
                .alerts
                .is_empty()
        );
    }

    #[test]
    fn a_dialog_in_a_blocked_or_ready_feature_alerts_and_ends_alone() {
        for progress in [Progress::Blocked, Progress::Ready] {
            let standing = snapshot(
                vec![feature(progress, false, AgentState::Idle)],
                Some(AgentState::Idle),
            );
            let watch = Watch::start(&standing);
            let (asking, transitions) = watch.observe(&snapshot(
                vec![feature(progress, false, AgentState::Asking)],
                Some(AgentState::Idle),
            ));
            let begun: Vec<(&str, AttentionKind, Option<&str>)> = transitions
                .iter()
                .map(|t| {
                    (
                        t.scope.as_str(),
                        t.attention.kind,
                        t.attention.detail.as_deref(),
                    )
                })
                .collect();
            assert_eq!(
                begun,
                [(
                    "login",
                    AttentionKind::Asking,
                    Some("implementer: permission")
                )],
                "{progress}"
            );

            let (answered, transitions) = asking.observe(&standing);
            assert!(transitions.is_empty(), "{progress}: {transitions:?}");
            assert_eq!(
                asking.ended(&answered),
                [ended(
                    "app",
                    "login",
                    AttentionKind::Asking,
                    Some("implementer")
                )],
                "{progress}"
            );
        }
    }

    #[test]
    fn a_watch_reports_no_transitions_for_what_it_started_on() {
        let blocked = snapshot(
            vec![feature(Progress::Blocked, false, AgentState::Dead)],
            Some(AgentState::Asking),
        );
        let watch = Watch::start(&blocked);
        assert!(watch.observe(&blocked).1.is_empty());

        let ready = snapshot(
            vec![feature(Progress::Ready, false, AgentState::Dead)],
            Some(AgentState::Idle),
        );
        let (watch, transitions) = watch.observe(&ready);
        let kinds: Vec<(&str, AttentionKind)> = transitions
            .iter()
            .map(|t| (t.scope.as_str(), t.attention.kind))
            .collect();
        assert_eq!(kinds, [("login", AttentionKind::Ready)]);
        assert!(watch.observe(&ready).1.is_empty());
    }

    #[test]
    fn a_watch_reports_an_agent_dying_and_a_new_scopes_standing_state() {
        let watch = Watch::start(&snapshot(Vec::new(), Some(AgentState::Idle)));
        let (watch, transitions) = watch.observe(&snapshot(
            vec![feature(Progress::Blocked, false, AgentState::Idle)],
            Some(AgentState::Dead),
        ));
        assert_eq!(
            transitions,
            [
                Transition {
                    project: "app".into(),
                    scope: "login".into(),
                    attention: Attention {
                        kind: AttentionKind::Blocked,
                        detail: None,
                        agent: None,
                    },
                },
                Transition {
                    project: "app".into(),
                    scope: "main".into(),
                    attention: Attention {
                        kind: AttentionKind::Dead,
                        detail: Some("main: harness exited".into()),
                        agent: Some("main".into()),
                    },
                },
            ]
        );
        let (_, again) = watch.observe(&snapshot(
            vec![feature(Progress::Blocked, false, AgentState::Idle)],
            Some(AgentState::Dead),
        ));
        assert!(again.is_empty());
    }

    #[test]
    fn a_project_unreadable_until_now_reports_nothing_that_was_already_so() {
        let unreadable = |mut s: Snapshot| {
            s.features.clear();
            s.projects[0].main = None;
            s.projects[0].skipped = Some("broken".into());
            s
        };
        let standing = || {
            snapshot(
                vec![feature(Progress::Blocked, false, AgentState::Idle)],
                Some(AgentState::Dead),
            )
        };

        let watch = Watch::start(&unreadable(standing()));
        let (_, transitions) = watch.observe(&standing());
        assert!(transitions.is_empty(), "{transitions:?}");

        let alive = snapshot(
            vec![feature(Progress::Blocked, false, AgentState::Idle)],
            Some(AgentState::Idle),
        );
        let (watch, _) = Watch::start(&alive).observe(&unreadable(standing()));
        let ready = snapshot(
            vec![feature(Progress::Ready, false, AgentState::Idle)],
            Some(AgentState::Dead),
        );
        let (_, transitions) = watch.observe(&ready);
        let kinds: Vec<(&str, AttentionKind)> = transitions
            .iter()
            .map(|t| (t.scope.as_str(), t.attention.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                ("login", AttentionKind::Ready),
                ("main", AttentionKind::Dead)
            ],
            "known before it went unreadable"
        );
    }

    fn ended(project: &str, scope: &str, kind: AttentionKind, agent: Option<&str>) -> Ended {
        Ended {
            project: project.into(),
            scope: scope.into(),
            kind,
            agent: agent.map(Into::into),
        }
    }

    #[test]
    fn a_watch_ends_each_episode_it_knew_of_once_it_is_over() {
        let watch = Watch::start(&snapshot(
            vec![feature(Progress::Blocked, false, AgentState::Dead)],
            Some(AgentState::Idle),
        ));
        let asking = snapshot(
            vec![feature(Progress::Ready, false, AgentState::Dead)],
            Some(AgentState::Asking),
        );
        let (next, _) = watch.observe(&asking);
        assert_eq!(
            watch.ended(&next),
            [ended("app", "login", AttentionKind::Blocked, None)],
            "standing when the watch started, so it may have alerted"
        );

        let (after, _) = next.observe(&snapshot(Vec::new(), Some(AgentState::Idle)));
        assert_eq!(
            next.ended(&after),
            [
                ended("app", "login", AttentionKind::Ready, None),
                ended("app", "login", AttentionKind::Dead, Some("implementer")),
                ended("app", "main", AttentionKind::Asking, Some("main")),
            ]
        );
    }

    #[test]
    fn a_watch_ends_nothing_that_never_alerted_or_that_it_could_not_read() {
        let watch = Watch::start(&snapshot(
            vec![feature(Progress::Wip, false, AgentState::Idle)],
            Some(AgentState::Idle),
        ));
        let (busy, _) = watch.observe(&snapshot(
            vec![feature(Progress::Ready, true, AgentState::Busy)],
            Some(AgentState::Idle),
        ));
        let (wip, _) = busy.observe(&snapshot(
            vec![feature(Progress::Wip, false, AgentState::Idle)],
            Some(AgentState::Idle),
        ));
        assert!(
            busy.ended(&wip).is_empty(),
            "a ready held back never alerted"
        );

        let (blocked, _) = wip.observe(&snapshot(
            vec![feature(Progress::Blocked, false, AgentState::Dead)],
            Some(AgentState::Idle),
        ));
        let mut unreadable = snapshot(Vec::new(), None);
        unreadable.projects[0].skipped = Some("broken".into());
        let (unread, _) = blocked.observe(&unreadable);
        assert!(blocked.ended(&unread).is_empty());
    }

    #[test]
    fn each_agents_ask_alerts_as_it_begins_and_ends_alone() {
        let team = |implementer: AgentState, reviewer: AgentState| {
            let mut f = feature(Progress::Wip, false, implementer);
            f.agents.push(AgentSnapshot {
                name: "reviewer".into(),
                ..agent(reviewer)
            });
            f.attention = attention(&f);
            snapshot(vec![f], Some(AgentState::Idle))
        };
        let asked = |transitions: &[Transition]| -> Vec<(AttentionKind, Option<String>)> {
            transitions
                .iter()
                .map(|t| (t.attention.kind, t.attention.agent.clone()))
                .collect()
        };
        let asking = |agent: &str| (AttentionKind::Asking, Some(agent.to_string()));
        let watch = Watch::start(&team(AgentState::Idle, AgentState::Idle));

        let (one, transitions) = watch.observe(&team(AgentState::Asking, AgentState::Idle));
        assert_eq!(asked(&transitions), [asking("implementer")]);
        let (both, transitions) = one.observe(&team(AgentState::Asking, AgentState::Asking));
        assert_eq!(
            asked(&transitions),
            [asking("reviewer")],
            "a second agent asking in an asking feature"
        );
        assert!(one.ended(&both).is_empty());

        let (rest, transitions) = both.observe(&team(AgentState::Busy, AgentState::Asking));
        assert!(transitions.is_empty(), "{transitions:?}");
        assert_eq!(
            both.ended(&rest),
            [ended(
                "app",
                "login",
                AttentionKind::Asking,
                Some("implementer")
            )],
            "the reviewer's ask goes on"
        );
        let (again, transitions) = rest.observe(&team(AgentState::Asking, AgentState::Asking));
        assert_eq!(asked(&transitions), [asking("implementer")], "a new ask");
        assert!(rest.ended(&again).is_empty());

        let first = Watch::default().observe(&team(AgentState::Asking, AgentState::Asking));
        assert_eq!(
            asked(&first.1),
            [asking("implementer"), asking("reviewer")],
            "first judged: dialogs up now still alert"
        );
    }

    #[test]
    fn what_alerted_reads_back_from_its_list_and_from_one_naming_no_agent() {
        let wip_asking = feature(Progress::Blocked, false, AgentState::Asking);
        let verdict = judge_feature(None, &wip_asking);
        let list = verdict.judged.alerted_list().unwrap();
        assert_eq!(list, "blocked,asking:implementer");
        let read = Judged::parse_alerted(&list);
        assert_eq!(read.alerted, [AttentionKind::Blocked]);
        assert_eq!(read.asking, BTreeSet::from(["implementer".to_string()]));
        assert!(judge_feature(Some(&read), &wip_asking).alerts.is_empty());

        let unnamed = Judged::parse_alerted("blocked,asking");
        let verdict = judge_feature(Some(&unnamed), &wip_asking);
        assert!(verdict.alerts.is_empty(), "taken as alerted");
        assert_eq!(
            verdict.judged.alerted_list().as_deref(),
            Some("blocked,asking:implementer")
        );
        assert_eq!(Judged::parse_alerted(""), Judged::default());
    }

    #[test]
    fn a_standing_ready_first_judged_while_an_agent_is_busy_never_alerts() {
        let busy = judge_feature(None, &feature(Progress::Ready, true, AgentState::Busy));
        assert_eq!(busy.judged.attention, None);
        let idle = feature(Progress::Ready, false, AgentState::Idle);
        let verdict = judge_feature(Some(&busy.judged), &idle);
        assert_eq!(verdict.judged.attention, Some(AttentionKind::Ready));
        assert!(verdict.alerts.is_empty());
    }

    #[test]
    fn a_transition_serializes_flat() {
        let t = Transition {
            project: "app".into(),
            scope: "login".into(),
            attention: Attention {
                kind: AttentionKind::Blocked,
                detail: Some("which DB?".into()),
                agent: Some("implementer".into()),
            },
        };
        assert_eq!(
            serde_json::to_value(&t).unwrap(),
            serde_json::json!({
                "project": "app",
                "scope": "login",
                "kind": "blocked",
                "detail": "which DB?",
                "agent": "implementer"
            })
        );
    }
}

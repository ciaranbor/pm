//! `pm doctor`: health checks over a project's scopes, and the fixes for
//! the clear-cut ones. Each submodule owns one family of checks; this
//! module owns the finding types they share.

mod agents;
mod assets;
mod config;
mod hooks;
mod install;
mod report;
mod scope;
mod warnings;

pub(crate) use agents::START_GRACE;
pub use report::{Report, doctor, offline};
pub use scope::diagnose;
pub use warnings::probe_line;

use std::path::PathBuf;

use crate::harness::{Harness, Probe};
use crate::state::feature::FeatureStatus;

/// Categorisation of an issue for callers that want to filter findings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueKind {
    /// State file present but worktree directory and branch are gone.
    OrphanedState,
    /// Worktree directory missing on disk.
    WorktreeDirMissing,
    /// Directory exists but git doesn't know about it as a worktree.
    DirNotGitWorktree,
    /// Git lists the worktree but the directory doesn't exist on disk.
    GitWorktreeNoDir,
    /// Feature branch missing from git.
    BranchMissing,
    /// Tmux session for an active scope is missing.
    TmuxSessionMissing,
    /// Agent registered as active but its tmux window is gone.
    AgentWindowMissing,
    /// An active agent's window is up but its harness session has not
    /// reported starting since its launch.
    AgentSessionNotStarted,
    /// An active agent's session started but reported no inbound channel,
    /// so pm cannot wake it once it is unarmed.
    NoWakeChannel,
    /// An active agent's window is up but its harness exited to the shell.
    AgentHarnessExited,
    /// Feature status stuck on `initializing`.
    StuckInitializing,
    /// Feature references a workflow whose directory is missing.
    WorkflowDirMissing,
    /// An installed workflow's `config.toml` fails to load.
    WorkflowConfigInvalid,
    /// PR merged upstream but local status hasn't caught up.
    PrMerged,
    /// PR closed upstream but local status still active.
    PrClosed,
    /// `gh` lookup failed for a linked PR.
    PrCheckFailed,
    /// pm hooks not installed in the harness's user-level settings file.
    HooksNotInstalled,
    /// A canonical agent definition has no projected copy for a harness in
    /// use, so validation passes but the harness can't launch it.
    AssetNotProjected,
    /// A bundled asset is missing from the global tier.
    GlobalStoreMissing,
    /// Pre-migration bundled copies in the project shadow the global tier.
    StaleBundledCopies,
    /// The global config's `[bundled.disable]` table disables bundled items.
    BundledDisabled,
    /// `[bundled.disable]` names something pm doesn't bundle.
    BundledUnknown,
    /// A bundled item `[bundled.disable]` lists is still in the global tier or a
    /// harness's projection of it.
    DisabledStillInstalled,
    /// Something pm or a workflow needs is disabled and no custom provides it.
    BundledDisabledDangling,
    /// A bundled workflow's copy is left where releases before the data dir
    /// installed it.
    LegacyBundledWorkflow,
    /// A project override whose content equals the bundled asset it shadows.
    RedundantOverride,
    /// A project custom skill the harness resolves its global namesake over.
    SkillShadowedByGlobal,
    /// Files pm wrote into the repo's worktrees that its exclude block does
    /// not list, so git reports them as untracked.
    PmFilesNotExcluded,
    /// An agent registered as `default` in a project `pm update` has not yet
    /// migrated to `plain` (`commands::vanilla_rename`).
    LegacyVanillaAgentName,
    /// An `[agents.*]` row keyed `default`, which names no definition: it
    /// reads as a catch-all but matches only an agent defined as `default`.
    LegacyVanillaConfigRow,
    /// A harness's hooks file has an entry in a shape the harness silently
    /// registers nothing for.
    HooksMalformed,
    /// The harness has not recorded trust for a pm hook, so it silently does
    /// not run it.
    HookUntrusted,
    /// A worktree is not trusted by the harness, so it stops at an
    /// interactive prompt on launch.
    WorktreeUntrusted,
    /// The registry's `main_branch` names a branch the repository does not
    /// have, so merge-safety checks compare against nothing.
    MainBranchMissing,
    /// A harness in use can't run agents as installed.
    HarnessUnusable,
    /// An agent's emulated never-idle loop stopped itself, so the agent no
    /// longer wakes for messages.
    LoopStopped,
    /// An agent's window is up, but its emulated never-idle loop has not
    /// loaded since its spawn, so it never wakes for messages.
    LoopNotLoaded,
    /// An agent's last turn failed, and its loop is still retrying.
    TurnFailed,
    /// An agent runs on a harness that refuses to spawn it without an
    /// `[agents.models]` row, and has none.
    AgentModelMissing,
    /// An agent has a model or permission row its harness refuses to spawn
    /// with.
    AgentRowInvalid,
    /// An agent's model row has a consequence worth knowing (a model its
    /// provider does not declare); the spawn goes ahead.
    AgentRowRemark,
    /// A harness in use reports a problem with its `[harness.<name>]`
    /// settings.
    HarnessConfigInvalid,
    /// A config file sets a key pm does not read there.
    UnreadConfigKey,
    /// A running agent would launch differently now than it did: it runs
    /// on an outdated definition, prompt, config row or never-idle loop.
    AgentLaunchStale,
    /// A provider's key variable is unset in pm's environment. Advisory:
    /// the agent's own environment may set it.
    ProviderKeyUnset,
    /// A provider that a definition runs on, or that the user configured
    /// outside pm, is out of reach of pm's agents.
    ProviderUnreachable,
    /// A feature's or main's worktree has a rebase paused, so its branch
    /// does not yet hold the rebased commits and `pm feat merge` refuses it.
    RebaseInProgress,
    /// The last PR poll of a project shipping to GitHub could not ask
    /// GitHub (`gh` missing, unauthenticated or failing).
    PrPollFailed,
    /// A feature that ships a PR runs a workflow that names no summary
    /// owner, so no one is told when the PR's checks fail or it conflicts.
    NoSummaryOwner,
}

/// A single issue detected for a scope or the project.
pub struct Issue {
    kind: IssueKind,
    message: String,
    fix: Fix,
}

impl Issue {
    /// Category of the issue, for filtering.
    pub fn kind(&self) -> IssueKind {
        self.kind
    }

    /// Human-readable description of the issue.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Whether `pm doctor --fix` resolves the issue.
    pub fn auto_fixable(&self) -> bool {
        matches!(self.fix, Fix::Auto(_))
    }
}

/// What --fix should do about this issue.
enum Fix {
    /// Can be auto-resolved.
    Auto(FixAction),
    /// Ambiguous — skip with a message.
    Skip,
    /// Nothing to fix (informational).
    None,
}

#[derive(PartialEq)]
enum FixAction {
    /// Remove the state file (orphaned feature).
    RemoveState,
    /// Clean up a stuck-initializing feature via cleanup_feature.
    CleanupInitializing {
        worktree: String,
        branch: String,
        base_scope: String,
    },
    /// Recreate a missing tmux session.
    RecreateTmuxSession {
        session_name: String,
        worktree_path: PathBuf,
    },
    /// Update feature status to match GH PR state.
    UpdateStatus { new_status: FeatureStatus },
    /// Install the pm hooks at the user level.
    InstallStopHook,
    /// Record the harnesses' trust in pm's hooks, as the user consented to.
    TrustHooks,
    /// (Re)install the bundled assets into the global tier.
    InstallGlobalAssets,
    /// Recreate a missing worktree from its branch.
    RecreateWorktree {
        worktree_path: PathBuf,
        branch: String,
    },
    /// Clear stale active flag and respawn a dead agent.
    RespawnAgent { agent_name: String },
    /// Record directory trust for a worktree with the harness.
    TrustWorktree { harness: Harness, path: PathBuf },
    /// Rewrite the registry entry's `main_branch`.
    RecordMainBranch { branch: String },
    /// Point registered `default` agents at `plain` (`vanilla_rename`).
    MigrateVanillaAgents,
    /// `pm harness pull` the feature.
    PullFeatureAssets,
    /// Rewrite the repo's exclude block (`repo_exclude`).
    ExcludePmFiles,
}

/// The label of the finding for checks that span the whole project; git
/// refuses `[` in a branch name, so no branch-derived feature name has it.
pub const PROJECT: &str = "[project]";

/// Diagnostic finding for a scope (`main` or a feature), or for the whole
/// project ([`PROJECT`]).
pub struct Finding {
    scope: String,
    issues: Vec<Issue>,
}

impl Finding {
    /// The scope this finding pertains to, or [`PROJECT`].
    pub fn scope(&self) -> &str {
        &self.scope
    }

    /// Issues detected.
    pub fn issues(&self) -> &[Issue] {
        &self.issues
    }
}

/// How much a [`diagnose`] may cost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    /// `pm doctor`: PR drift checks (one `gh` call per feature with a PR)
    /// and fresh harness probes.
    Full,
    /// Latency-sensitive callers (`pm status`, `pm open`'s pre-recreate
    /// warning): no `gh` calls, and harness probes from cache.
    Quick,
}

impl Depth {
    fn probe(self) -> Probe {
        match self {
            Depth::Full => Probe::Fresh,
            Depth::Quick => Probe::Cached,
        }
    }
}

/// Helpers the submodules' tests share.
#[cfg(test)]
mod test_support {
    use super::{Issue, IssueKind};
    use crate::state::paths;
    use crate::state::project::ProjectConfig;
    use std::path::Path;

    /// Put `definition` on opencode, played by a stand-in reporting `version`.
    pub(super) fn use_opencode(project_path: &Path, definition: &str, version: &str) {
        let pm_dir = paths::pm_dir(project_path);
        let mut config = ProjectConfig::load(&pm_dir).unwrap();
        config
            .agents
            .harness
            .insert(definition.to_string(), "opencode".to_string());
        config.harness.opencode.binary =
            Some(crate::testing::fake_opencode(project_path, version, 0));
        config.save(&pm_dir).unwrap();
    }

    pub(super) fn messages(issues: &[Issue], kind: IssueKind) -> Vec<String> {
        issues
            .iter()
            .filter(|i| i.kind() == kind)
            .map(|i| i.message().to_string())
            .collect()
    }
}

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{PmError, Result};
use crate::harness::{AgentSession, Conversation, Harness};
use crate::state::paths;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentType {
    Agent,
    User,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentEntry {
    #[serde(rename = "type")]
    pub agent_type: AgentType,
    #[serde(default)]
    pub session_id: String,
    /// The tmux window name used to locate this agent's window via
    /// `tmux::find_window`. Duplicates the registry key today, but is
    /// stored explicitly so the TOML file is self-describing and the
    /// lookup contract doesn't silently depend on the map key.
    #[serde(default)]
    pub window_name: String,
    /// Whether this agent should be running. Set to `true` by `agent spawn`,
    /// `false` by `agent stop`. Used by `agent_spawn_all` / `pm open` to
    /// decide which agents to respawn after a restart.
    #[serde(default = "default_active")]
    pub active: bool,
    /// The agent definition this entry was spawned with (what the harness
    /// launches). When `None`, the registry key is used as the definition
    /// (`pm agent spawn implementer` stores `None` here). When `Some(def)`,
    /// the entry was spawned via `pm agent spawn <def> --name <key>` and
    /// `def` is used for respawn / restart / fork.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_definition: Option<String>,
    /// The harness this entry was last spawned on. Stored — unlike the other
    /// per-agent settings, which are re-resolved from config per spawn —
    /// because `session_id` only means something to the harness that
    /// produced it; see `harness::resumable_session`.
    #[serde(default)]
    pub harness: Harness,
    /// When the window now running this agent was launched, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_at: Option<jiff::Timestamp>,
}

impl AgentEntry {
    /// Returns the definition name the harness launches. Falls back
    /// to `key` (the registry key / display name) when no explicit
    /// definition was recorded — preserving back-compat for entries that
    /// were registered before alias support landed.
    pub fn effective_definition<'a>(&'a self, key: &'a str) -> &'a str {
        self.agent_definition.as_deref().unwrap_or(key)
    }

    /// The conversation of the session this entry records for `name`, an
    /// agent of `scope`.
    pub fn conversation(
        &self,
        project_root: &Path,
        scope: &str,
        name: &str,
    ) -> Result<Option<Conversation>> {
        let worktree = project_root.join(scope);
        let home = paths::home_dir()?;
        Ok(self.harness.conversation(&AgentSession {
            project_root,
            scope,
            name,
            session_id: &self.session_id,
            worktree: &worktree,
            home: &home,
        }))
    }
}

/// The conversation of `agent`'s current session; `None` while it has none,
/// or the agent is gone.
pub fn conversation(project_root: &Path, scope: &str, agent: &str) -> Result<Option<Conversation>> {
    let registry = AgentRegistry::load(&paths::agents_dir(project_root), scope)?;
    match registry.get(agent) {
        Some(entry) => entry.conversation(project_root, scope, agent),
        None => Ok(None),
    }
}

fn not_found(name: &str, scope: &str) -> PmError {
    PmError::AgentNotFound(format!(
        "No agent '{name}' is registered in scope '{scope}'"
    ))
}

fn default_active() -> bool {
    true
}

/// Agent registry for a feature. Stored at `.pm/agents/<feature>.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentRegistry {
    #[serde(default)]
    pub agents: BTreeMap<String, AgentEntry>,
}

impl AgentRegistry {
    /// The scopes with a registry in `agents_dir`, sorted.
    pub fn scopes(agents_dir: &Path) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(agents_dir) else {
            return Vec::new();
        };
        let mut scopes: Vec<String> = entries
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| !name.starts_with('.'))
            .filter_map(|name| name.strip_suffix(".toml").map(str::to_string))
            .collect();
        scopes.sort();
        scopes
    }

    /// The definition an agent registered as `name` in any scope was
    /// spawned from, when that is another definition.
    pub fn aliased_definition(agents_dir: &Path, name: &str) -> Option<String> {
        Self::scopes(agents_dir).iter().find_map(|scope| {
            Self::load(agents_dir, scope)
                .ok()?
                .get(name)?
                .agent_definition
                .clone()
                .filter(|def| def != name)
        })
    }

    /// Load the agent registry for a feature.
    pub fn load(agents_dir: &Path, feature: &str) -> Result<Self> {
        let path = agents_dir.join(format!("{feature}.toml"));
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = std::fs::read_to_string(&path)?;
        let registry: Self = toml::from_str(&content)?;
        Ok(registry)
    }

    /// Save the agent registry for a feature.
    pub fn save(&self, agents_dir: &Path, feature: &str) -> Result<()> {
        let path = agents_dir.join(format!("{feature}.toml"));
        crate::fs_utils::write_atomic(&path, toml::to_string_pretty(self)?.as_bytes())
    }

    /// Load the feature's registry, apply `change`, and save it if that
    /// changed it, holding a lock on `agents_dir` throughout. It excludes
    /// only other `update` callers: for writers that can run alongside one
    /// another (a harness hook, a spawn while its team's hooks run), where
    /// a plain load and save would drop the other's write.
    pub fn update<R>(
        agents_dir: &Path,
        feature: &str,
        change: impl FnOnce(&mut Self) -> Result<R>,
    ) -> Result<R> {
        std::fs::create_dir_all(agents_dir)?;
        let lock = std::fs::File::open(agents_dir)?;
        lock.lock()?;
        let loaded = Self::load(agents_dir, feature)?;
        let mut registry = loaded.clone();
        let changed = change(&mut registry)?;
        if registry != loaded {
            registry.save(agents_dir, feature)?;
        }
        Ok(changed)
    }

    /// When the registry file for a feature was last written; `None` when
    /// it is missing or the filesystem reports no modification time.
    pub fn modified(agents_dir: &Path, feature: &str) -> Option<std::time::SystemTime> {
        std::fs::metadata(agents_dir.join(format!("{feature}.toml")))
            .and_then(|m| m.modified())
            .ok()
    }

    /// Register or update an agent.
    pub fn register(&mut self, name: &str, entry: AgentEntry) {
        self.agents.insert(name.to_string(), entry);
    }

    /// Get an agent entry by name.
    pub fn get(&self, name: &str) -> Option<&AgentEntry> {
        self.agents.get(name)
    }

    /// Get a mutable agent entry by name.
    pub fn get_mut(&mut self, name: &str) -> Option<&mut AgentEntry> {
        self.agents.get_mut(name)
    }

    /// The entry for `name`, or [`PmError::AgentNotFound`] naming `scope`,
    /// the scope this registry was loaded for.
    pub fn require(&self, name: &str, scope: &str) -> Result<&AgentEntry> {
        self.agents.get(name).ok_or_else(|| not_found(name, scope))
    }

    /// [`require`](Self::require), mutably.
    pub fn require_mut(&mut self, name: &str, scope: &str) -> Result<&mut AgentEntry> {
        self.agents
            .get_mut(name)
            .ok_or_else(|| not_found(name, scope))
    }

    /// List all agent names.
    pub fn names(&self) -> Vec<&str> {
        self.agents.keys().map(|s| s.as_str()).collect()
    }

    /// Remove an agent entry by name. Returns the removed entry, or `None`
    /// if no entry existed for that name.
    pub fn remove(&mut self, name: &str) -> Option<AgentEntry> {
        self.agents.remove(name)
    }

    /// Delete the agent registry file for a feature. No-op if missing.
    pub fn delete(agents_dir: &Path, feature: &str) -> Result<()> {
        let lock = match std::fs::File::open(agents_dir) {
            Ok(lock) => lock,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        // Under `update`'s lock, so a delete never lands inside an update.
        lock.lock()?;
        let path = agents_dir.join(format!("{feature}.toml"));
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::agent_entry;
    use tempfile::tempdir;

    #[test]
    fn concurrent_updates_each_land() {
        let dir = tempdir().unwrap();
        let agents_dir = dir.path().join("agents");
        std::thread::scope(|scope| {
            for n in 0..16 {
                let agents_dir = &agents_dir;
                scope.spawn(move || {
                    AgentRegistry::update(agents_dir, "login", |registry| {
                        registry.register(&format!("agent-{n}"), make_agent(&n.to_string()));
                        Ok(())
                    })
                    .unwrap();
                });
            }
        });
        let registry = AgentRegistry::load(&agents_dir, "login").unwrap();
        assert_eq!(registry.names().len(), 16);
        assert_eq!(std::fs::read_dir(&agents_dir).unwrap().count(), 1);
    }

    #[test]
    fn an_update_that_changes_nothing_writes_nothing() {
        let dir = tempdir().unwrap();
        let agents_dir = dir.path().join("agents");
        let found = AgentRegistry::update(&agents_dir, "gone", |r| Ok(r.get("x").is_some()));
        assert!(!found.unwrap());
        assert!(!agents_dir.join("gone.toml").exists());
    }

    fn make_agent(session_id: &str) -> AgentEntry {
        AgentEntry {
            session_id: session_id.to_string(),
            ..agent_entry("reviewer")
        }
    }

    #[test]
    fn registry_save_and_load() {
        let dir = tempdir().unwrap();
        let agents_dir = dir.path().join("agents");

        let mut registry = AgentRegistry::default();
        registry.register("reviewer", make_agent("abc123"));

        registry.save(&agents_dir, "login").unwrap();

        let loaded = AgentRegistry::load(&agents_dir, "login").unwrap();
        assert_eq!(registry, loaded);
    }

    #[test]
    fn registry_load_missing_returns_default() {
        let dir = tempdir().unwrap();
        let agents_dir = dir.path().join("agents");

        let registry = AgentRegistry::load(&agents_dir, "nonexistent").unwrap();
        assert!(registry.agents.is_empty());
    }

    #[test]
    fn registry_get_and_update() {
        let mut registry = AgentRegistry::default();
        registry.register("reviewer", make_agent("abc"));

        assert_eq!(registry.get("reviewer").unwrap().session_id, "abc");

        registry.get_mut("reviewer").unwrap().session_id = "def".to_string();
        assert_eq!(registry.get("reviewer").unwrap().session_id, "def");
    }

    #[test]
    fn registry_names_sorted() {
        let mut registry = AgentRegistry::default();
        registry.register("reviewer", make_agent("a"));
        registry.register("implementer", make_agent("b"));

        let names = registry.names();
        assert_eq!(names, vec!["implementer", "reviewer"]);
    }

    #[test]
    fn registry_user_type() {
        let mut registry = AgentRegistry::default();
        registry.register(
            "ciaranorourke",
            AgentEntry {
                agent_type: AgentType::User,
                active: false,
                ..agent_entry("")
            },
        );

        let entry = registry.get("ciaranorourke").unwrap();
        assert_eq!(entry.agent_type, AgentType::User);
    }

    #[test]
    fn registry_remove_returns_entry_and_clears() {
        let mut registry = AgentRegistry::default();
        registry.register("reviewer", make_agent("abc"));
        assert!(registry.get("reviewer").is_some());

        let removed = registry.remove("reviewer");
        assert!(removed.is_some());
        assert!(registry.get("reviewer").is_none());

        // Removing again returns None
        assert!(registry.remove("reviewer").is_none());
    }

    #[test]
    fn registry_remove_persists_to_disk() {
        let dir = tempdir().unwrap();
        let agents_dir = dir.path().join("agents");

        let mut registry = AgentRegistry::default();
        registry.register("reviewer", make_agent("abc"));
        registry.register("implementer", make_agent("def"));
        registry.save(&agents_dir, "login").unwrap();

        // Round-trip: load → remove → save → load
        let mut loaded = AgentRegistry::load(&agents_dir, "login").unwrap();
        assert!(loaded.remove("reviewer").is_some());
        loaded.save(&agents_dir, "login").unwrap();

        let reloaded = AgentRegistry::load(&agents_dir, "login").unwrap();
        assert!(reloaded.get("reviewer").is_none());
        assert!(reloaded.get("implementer").is_some());
    }

    #[test]
    fn registry_delete_removes_file() {
        let dir = tempdir().unwrap();
        let agents_dir = dir.path().join("agents");

        let mut registry = AgentRegistry::default();
        registry.register("reviewer", make_agent("abc123"));
        registry.save(&agents_dir, "login").unwrap();

        assert!(agents_dir.join("login.toml").exists());
        AgentRegistry::delete(&agents_dir, "login").unwrap();
        assert!(!agents_dir.join("login.toml").exists());
    }

    #[test]
    fn a_delete_during_an_update_waits_for_it_and_wins() {
        let dir = tempdir().unwrap();
        let agents_dir = dir.path().join("agents");
        let mut registry = AgentRegistry::default();
        registry.register("reviewer", make_agent("abc123"));
        registry.save(&agents_dir, "login").unwrap();
        let (inside, entered) = std::sync::mpsc::channel();
        let updating = {
            let agents_dir = agents_dir.clone();
            std::thread::spawn(move || {
                AgentRegistry::update(&agents_dir, "login", |r| {
                    inside.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(200));
                    r.register("tester", make_agent("def456"));
                    Ok(())
                })
                .unwrap();
            })
        };
        entered.recv().unwrap();

        AgentRegistry::delete(&agents_dir, "login").unwrap();
        updating.join().unwrap();

        assert!(!agents_dir.join("login.toml").exists());
    }

    #[test]
    fn registry_delete_missing_is_ok() {
        let dir = tempdir().unwrap();
        let agents_dir = dir.path().join("agents");

        // Should not error when file doesn't exist
        AgentRegistry::delete(&agents_dir, "nonexistent").unwrap();
    }

    #[test]
    fn registry_agent_definition_roundtrip() {
        // Aliased entry: registry key 'frontend-dev', definition 'implementer'.
        let dir = tempdir().unwrap();
        let agents_dir = dir.path().join("agents");

        let mut registry = AgentRegistry::default();
        registry.register(
            "frontend-dev",
            AgentEntry {
                agent_definition: Some("implementer".to_string()),
                ..agent_entry("frontend-dev")
            },
        );
        registry.save(&agents_dir, "login").unwrap();

        let loaded = AgentRegistry::load(&agents_dir, "login").unwrap();
        let entry = loaded.get("frontend-dev").unwrap();
        assert_eq!(entry.agent_definition.as_deref(), Some("implementer"));
        assert_eq!(entry.effective_definition("frontend-dev"), "implementer");
    }

    #[test]
    fn registry_agent_definition_omitted_when_none() {
        // Default unaliased entries should not write the field, keeping
        // existing on-disk TOML clean.
        let registry_entry = agent_entry("implementer");
        let toml = toml::to_string_pretty(&registry_entry).unwrap();
        assert!(
            !toml.contains("agent_definition"),
            "expected agent_definition to be omitted from TOML, got:\n{toml}"
        );
    }

    #[test]
    fn registry_legacy_toml_without_agent_definition_loads() {
        // Older state files won't have `agent_definition` — they should
        // load with the field defaulted to None and `effective_definition`
        // falling back to the registry key.
        let toml_str = r#"
[agents.implementer]
type = "agent"
session_id = ""
window_name = "implementer"
active = true
"#;
        let registry: AgentRegistry = toml::from_str(toml_str).unwrap();
        let entry = registry.get("implementer").unwrap();
        assert!(entry.agent_definition.is_none());
        assert_eq!(entry.effective_definition("implementer"), "implementer");
    }

    #[test]
    fn registry_toml_without_harness_defaults_to_claude_code() {
        // Entries written before the harness field existed were all
        // Claude Code sessions, so they load resumable as such.
        let toml_str = r#"
[agents.implementer]
type = "agent"
session_id = "sess-1"
window_name = "implementer"
active = true
"#;
        let registry: AgentRegistry = toml::from_str(toml_str).unwrap();
        assert_eq!(
            registry.get("implementer").unwrap().harness,
            Harness::ClaudeCode
        );
    }

    #[test]
    fn registry_toml_roundtrip() {
        let mut registry = AgentRegistry::default();
        registry.register("reviewer", make_agent("abc123"));
        registry.register(
            "ciaranorourke",
            AgentEntry {
                agent_type: AgentType::User,
                active: false,
                ..agent_entry("")
            },
        );

        let toml = toml::to_string_pretty(&registry).unwrap();
        let parsed: AgentRegistry = toml::from_str(&toml).unwrap();
        assert_eq!(registry, parsed);
    }
}

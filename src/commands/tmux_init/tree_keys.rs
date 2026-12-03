//! The filtered tree keys: pm's tree showing only some sessions. The
//! attention key lists the sessions needing attention, the projects key each
//! project's main session. `choose-tree -f` shows every session when its
//! filter matches none, so a key opens the tree only while some session
//! matches, and otherwise says there is nothing to show.
//!
//! pm's binding is told from the user's by its note, and an earlier pm's
//! attention binding, which had none, by being exactly what that pm bound.
//! Only pm's bindings are ever replaced or removed; a key of the user's is
//! skipped silently, since `run-shell` output from a config is either lost
//! or opens view mode. A key pm lets go of gets back the binding tmux gives
//! it by default, if any. All lettings-go come before any binding, so one
//! tree key moving onto a key another just left keeps it.

use std::collections::BTreeMap;

use crate::tmux::keys::Binding;
use crate::tmux::options::{self, Command};
use crate::tmux::shell_quote;

use super::{PROJECTS_FORMAT_OPTION, TREE_FORMAT_OPTION};

pub(super) struct TreeKey {
    /// The option naming the key: unset for `default_key`, `off` for none.
    pub(super) setting: &'static str,
    default_key: &'static str,
    note: &'static str,
    format_option: &'static str,
    filter_option: &'static str,
    empty: &'static str,
    note_less_earlier: bool,
}

const ATTENTION: TreeKey = TreeKey {
    setting: "@pm-attention-key",
    default_key: "a",
    note: "Choose a session needing attention",
    format_option: TREE_FORMAT_OPTION,
    filter_option: "@pm_attention",
    empty: "nothing needs attention",
    note_less_earlier: true,
};

const PROJECTS: TreeKey = TreeKey {
    setting: "@pm-projects-key",
    default_key: "A",
    note: "Choose a project's main session",
    format_option: PROJECTS_FORMAT_OPTION,
    filter_option: "@pm_project_summary",
    empty: "no project has a main session open",
    note_less_earlier: false,
};

pub(super) const KEYS: [&TreeKey; 2] = [&ATTENTION, &PROJECTS];

impl TreeKey {
    fn key<'a>(&self, setting: &'a str) -> Option<&'a str> {
        match setting {
            "" => Some(self.default_key),
            "off" => None,
            key => Some(key),
        }
    }

    fn format(&self) -> String {
        format!("#{{E:{}}}", self.format_option)
    }

    fn filter(&self) -> String {
        format!("#{{{}}}", self.filter_option)
    }

    /// Whether `bound` is this tree's binding by pm: noted as pm's, or the
    /// note-less `choose-tree` an earlier pm bound, as tmux prints it.
    fn is_pms(&self, bound: &Binding) -> bool {
        if bound.note.as_deref() == Some(self.note) {
            return true;
        }
        if !self.note_less_earlier || bound.note.is_some() {
            return false;
        }
        let (format, filter) = (self.format(), self.filter());
        let earlier = [
            "choose-tree",
            "-Zs",
            "-F",
            &format,
            "-O",
            "name",
            "-f",
            &filter,
        ];
        bound.command.as_ref().is_some_and(|command| {
            command.len() == earlier.len() + 1
                && command.iter().zip(earlier).all(|(a, b)| a == b)
                && command[earlier.len()].contains(" tmux jump ")
        })
    }

    fn binding(&self, template: &str) -> Command {
        let tree = options::choose_tree(&self.format(), Some(&self.filter()), template);
        let tree: Vec<String> = tree.iter().map(|a| shell_quote(a)).collect();
        vec![
            "if-shell".into(),
            "-F".into(),
            format!("#{{S:#{{?{},1,}}}}", self.filter_option),
            tree.join(" "),
            format!("display-message {}", shell_quote(self.empty)),
        ]
    }
}

/// What places each tree of [`KEYS`] on the key its setting names
/// (`setting` reads it), given the prefix `table`, running `template` on the
/// chosen line. Two trees on one key: a named key wins over a default, then
/// the earlier tree; the other gets none. pm's tree binding on a key no tree
/// gets comes off, back to the config line `default` gives for it.
pub(super) fn commands<'a>(
    setting: impl Fn(&str) -> &'a str,
    table: &BTreeMap<String, Binding>,
    template: &str,
    default: impl Fn(&str) -> Option<String>,
) -> Vec<Command> {
    let mut named: Vec<(&TreeKey, &str)> = KEYS.iter().map(|t| (*t, setting(t.setting))).collect();
    named.sort_by_key(|(_, setting)| setting.is_empty());
    let mut wanted: Vec<(&TreeKey, &str)> = Vec::new();
    for (tree, setting) in named {
        if let Some(key) = tree.key(setting)
            && !wanted.iter().any(|(_, k)| *k == key)
        {
            wanted.push((tree, key));
        }
    }
    let pms = |bound: &Binding| KEYS.iter().any(|tree| tree.is_pms(bound));
    let mut commands: Vec<Command> = table
        .iter()
        .filter(|(k, bound)| pms(bound) && !wanted.iter().any(|(_, key)| key == k))
        .map(|(k, _)| match default(k) {
            // `if-shell` parses its command as a config line.
            Some(line) => vec!["if-shell".into(), "-F".into(), "1".into(), line],
            None => vec!["unbind-key".to_string(), k.clone()],
        })
        .collect();
    for (tree, key) in wanted {
        if table.get(key).is_none_or(pms) {
            let noted = Binding {
                note: Some(tree.note.into()),
                ..Binding::default()
            };
            commands.push(noted.rebind(key, tree.binding(template)));
        }
    }
    commands
}

#[cfg(test)]
mod tests {
    use super::super::{AUTO_REFRESH, BIN, init, jump_template, tree_format};
    use super::{ATTENTION, PROJECTS};
    use crate::testing::OwnServer;
    use crate::tmux::keys::{self, Binding};
    use crate::tmux::options;
    use crate::tmux::shell_quote;
    use tempfile::tempdir;

    fn tmux(server: &OwnServer, args: &[&str]) -> String {
        let out = std::process::Command::new("tmux")
            .args(["-L", server.name().unwrap()])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn bound(server: &OwnServer, key: &str) -> Option<Binding> {
        keys::prefix_table(server.name()).unwrap().remove(key)
    }

    fn in_tree(server: &OwnServer) -> Vec<String> {
        tmux(
            server,
            &["list-panes", "-a", "-F", "#{pane_id} #{pane_mode}"],
        )
        .lines()
        .filter_map(|l| l.strip_suffix(" tree-mode").map(String::from))
        .collect()
    }

    #[test]
    fn the_default_key_opens_pms_tree_only_while_something_needs_attention() {
        let dir = tempdir().unwrap();
        let bin = dir.path().join("pm bin");
        let server = OwnServer::start("init-attention");
        tmux(&server, &["set", "-g", AUTO_REFRESH, "off"]);
        tmux(&server, &["set", "-g", BIN, bin.to_str().unwrap()]);

        init(server.name()).unwrap();
        let a = bound(&server, "a").expect("bound by default");
        assert_eq!(a.note.as_deref(), Some(ATTENTION.note));
        let press = a.command.unwrap();
        let press: Vec<&str> = press.iter().map(String::as_str).collect();

        tmux(&server, &press);
        assert_eq!(
            in_tree(&server),
            Vec::<String>::new(),
            "no session flagged: a message"
        );

        tmux(
            &server,
            &["set", "-t", "keepalive", "@pm_attention", "blocked"],
        );
        tmux(&server, &press);
        assert_eq!(in_tree(&server).len(), 1, "a session flagged: the tree");

        let source = dir.path().join("then.conf");
        std::fs::write(&source, format!("bind-key X {}", press[3])).unwrap();
        tmux(&server, &["source-file", source.to_str().unwrap()]);
        assert_eq!(
            bound(&server, "X").unwrap().command.unwrap(),
            [
                "choose-tree".to_string(),
                "-Zs".into(),
                "-F".into(),
                tree_format(),
                "-O".into(),
                "name".into(),
                "-f".into(),
                "#{@pm_attention}".into(),
                jump_template(&shell_quote(bin.to_str().unwrap())),
            ],
            "pm's tree, as tmux parses the branch"
        );
    }

    #[test]
    fn the_projects_key_lists_only_main_sessions_and_jumps_to_the_chosen_one() {
        let dir = tempdir().unwrap();
        let server = OwnServer::start("init-projects");
        tmux(&server, &["set", "-g", AUTO_REFRESH, "off"]);
        let path = dir.path().to_str().unwrap();
        for session in ["app/main", "app/login", "web/main"] {
            tmux(&server, &["new-session", "-d", "-s", session, "-c", path]);
        }
        let log = dir.path().join("calls");
        let bin = dir.path().join("pm");
        crate::testing::write_executable(
            &bin,
            &format!("#!/bin/sh\necho \"$@\" >> '{}'\n", log.display()),
        );
        tmux(&server, &["set", "-g", BIN, bin.to_str().unwrap()]);
        // Choosing a line runs its command for a client.
        let _client = crate::testing::ControlClient::attach(server.name(), "keepalive");

        init(server.name()).unwrap();
        let press = bound(&server, "A").expect("bound by default");
        assert_eq!(press.note.as_deref(), Some(PROJECTS.note));
        let press = press.command.unwrap();
        let press: Vec<&str> = press.iter().map(String::as_str).collect();

        tmux(&server, &press);
        assert_eq!(
            in_tree(&server),
            Vec::<String>::new(),
            "no project published: a message"
        );

        for main in ["=app/main:", "=web/main:"] {
            tmux(
                &server,
                &["set", "-t", main, "@pm_project_summary", "1 feature"],
            );
        }
        // Sorted by name, the unfiltered tree would start at `app/login`
        // and hold `keepalive` between the two mains.
        let mut jumped = Vec::new();
        for moves in [&[][..], &["Down"]] {
            tmux(&server, &press);
            let tree = in_tree(&server).pop().expect("the tree");
            for key in moves.iter().chain(&["Enter"]) {
                tmux(&server, &["send-keys", "-t", &tree, key]);
            }
            let start = std::time::Instant::now();
            loop {
                let calls = std::fs::read_to_string(&log).unwrap_or_default();
                if calls.lines().count() > jumped.len() {
                    jumped.push(calls.lines().last().unwrap().to_string());
                    break;
                }
                assert!(start.elapsed() < std::time::Duration::from_secs(10));
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        assert!(jumped[0].ends_with("app/main:"), "{jumped:?}");
        assert!(jumped[1].ends_with("web/main:"), "{jumped:?}");
    }

    #[test]
    fn only_pms_binding_is_ever_replaced_or_removed() {
        let server = OwnServer::start("init-attention-key");
        tmux(&server, &["set", "-g", AUTO_REFRESH, "off"]);
        // Its default, `A`, is where this earlier pm's binding is let go.
        tmux(&server, &["set", "-g", PROJECTS.setting, "off"]);
        let earlier_pms = options::choose_tree(
            &tree_format(),
            Some("#{@pm_attention}"),
            &jump_template("pm"),
        );
        let earlier_pms: Vec<&str> = earlier_pms.iter().map(String::as_str).collect();
        tmux(&server, &[&["bind-key", "a"], &earlier_pms[..]].concat());
        tmux(&server, &[&["bind-key", "A"], &earlier_pms[..]].concat());
        let users = [
            "choose-tree",
            "-Zw",
            "-f",
            "#{@pm_attention}",
            "run-shell \"pm tmux jump --client '#{client_name}' '%%'\"",
        ];
        tmux(&server, &[&["bind-key", "B"], &users[..]].concat());

        init(server.name()).unwrap();
        let pms = bound(&server, "a").unwrap();
        assert_eq!(
            pms.note.as_deref(),
            Some(ATTENTION.note),
            "an earlier pm's upgraded"
        );
        assert_eq!(
            bound(&server, "A"),
            None,
            "an earlier pm's other key let go"
        );
        assert_eq!(bound(&server, "B").unwrap().command.unwrap(), users);

        tmux(&server, &["set", "-g", ATTENTION.setting, "A"]);
        init(server.name()).unwrap();
        init(server.name()).unwrap();
        assert_eq!(bound(&server, "a"), None, "pm's old key let go");
        assert_eq!(bound(&server, "A"), Some(pms), "the same binding, once");

        tmux(&server, &["set", "-g", ATTENTION.setting, "off"]);
        init(server.name()).unwrap();
        assert_eq!(bound(&server, "A"), None);
        assert_eq!(bound(&server, "a"), None);

        tmux(&server, &["unbind", "q"]);
        tmux(&server, &["set", "-g", ATTENTION.setting, "q"]);
        init(server.name()).unwrap();
        assert_eq!(
            bound(&server, "q").unwrap().note.as_deref(),
            Some(ATTENTION.note)
        );
        tmux(&server, &["set", "-g", ATTENTION.setting, "off"]);
        init(server.name()).unwrap();
        assert_eq!(
            bound(&server, "q"),
            Some(Binding {
                repeat: false,
                note: Some("Display pane numbers".into()),
                command: Some(vec!["display-panes".into()]),
            }),
            "tmux's own binding back"
        );

        tmux(&server, &["bind", "a", "display-message", "mine"]);
        tmux(&server, &["set", "-gu", ATTENTION.setting]);
        init(server.name()).unwrap();
        assert_eq!(
            bound(&server, "a").unwrap().command.unwrap(),
            ["display-message", "mine"]
        );
        assert_eq!(bound(&server, "B").unwrap().command.unwrap(), users);
        assert!(
            keys::prefix_table(server.name())
                .unwrap()
                .values()
                .all(|b| b.note.as_deref() != Some(ATTENTION.note)),
            "pm's tree on no other key"
        );
    }

    #[test]
    fn a_named_key_wins_over_the_other_trees_default() {
        let server = OwnServer::start("init-tree-keys-clash");
        tmux(&server, &["set", "-g", AUTO_REFRESH, "off"]);
        init(server.name()).unwrap();
        let note = |key| bound(&server, key).and_then(|b| b.note);

        tmux(&server, &["set", "-g", ATTENTION.setting, "A"]);
        init(server.name()).unwrap();
        assert_eq!(note("A").as_deref(), Some(ATTENTION.note));
        assert_eq!(note("a"), None, "pm's attention key let go");

        tmux(&server, &["set", "-gu", ATTENTION.setting]);
        tmux(&server, &["set", "-g", PROJECTS.setting, "a"]);
        init(server.name()).unwrap();
        assert_eq!(note("a").as_deref(), Some(PROJECTS.note));
        assert_eq!(note("A"), None, "pm's projects key let go");
    }

    #[test]
    fn a_tree_key_takes_the_key_another_tree_key_lets_go_of() {
        let server = OwnServer::start("init-tree-keys-swap");
        tmux(&server, &["set", "-g", AUTO_REFRESH, "off"]);
        init(server.name()).unwrap();
        let note = |key| bound(&server, key).and_then(|b| b.note);

        tmux(&server, &["set", "-g", ATTENTION.setting, "A"]);
        tmux(&server, &["set", "-g", PROJECTS.setting, "a"]);
        init(server.name()).unwrap();
        assert_eq!(note("A").as_deref(), Some(ATTENTION.note));
        assert_eq!(note("a").as_deref(), Some(PROJECTS.note));

        tmux(&server, &["bind", "P", "display-message", "mine"]);
        tmux(&server, &["set", "-g", PROJECTS.setting, "P"]);
        init(server.name()).unwrap();
        assert_eq!(note("a"), None, "pm's projects key let go");
        assert_eq!(
            bound(&server, "P").unwrap().command.unwrap(),
            ["display-message", "mine"],
            "the user's key left alone"
        );
    }
}

//! Terminal formatting for the output a user reads: colour for state and
//! rendered markdown, decided here and nowhere else.
//!
//! A handler builds a [`Text`] of spans tagged with a semantic [`Role`] and
//! markdown blocks; dispatch renders it through [`stdout`]'s [`Output`].
//! Output is formatted only when stdout is a terminal and no agent runs
//! the process (`PM_AGENT_NAME` unset): an agent's harness may run commands
//! under a pty, and agents and pipes must keep getting the plain bytes.
//! Under [`Output::Plain`] a [`Text`] renders to exactly the text its spans
//! and markdown sources hold.

mod markdown;
mod table;
mod text;
mod wrap;

pub use text::{Line, Role, Span, Text, columns};

/// Columns assumed when the terminal's width can't be read.
const DEFAULT_WIDTH: usize = 80;

/// How output is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// Raw text: markdown source verbatim, no escape codes.
    Plain,
    /// Laid out for a terminal `width` columns wide, with colour and text
    /// attributes unless `color` is off (`NO_COLOR`, `TERM=dumb`).
    Styled { color: bool, width: usize },
}

impl Output {
    /// `text` as this output writes it, each line ending in a newline.
    pub fn render(self, text: &Text) -> String {
        text.render(self)
    }

    /// Whether this output colours text.
    pub fn color(self) -> bool {
        matches!(self, Output::Styled { color: true, .. })
    }
}

/// The environment [`detect`] decides from.
#[derive(Debug, Clone, Default)]
pub struct Env {
    pub is_tty: bool,
    pub agent: Option<String>,
    pub no_color: Option<String>,
    pub term: Option<String>,
    pub width: Option<usize>,
    pub columns: Option<String>,
}

/// How to write to stdout from `env`.
pub fn detect(env: &Env) -> Output {
    let agent = env.agent.as_deref().is_some_and(|a| !a.is_empty());
    if !env.is_tty || agent {
        return Output::Plain;
    }
    let no_color = env.no_color.as_deref().is_some_and(|v| !v.is_empty());
    let dumb = env.term.as_deref() == Some("dumb");
    let width = env
        .width
        .filter(|w| *w > 0)
        .or_else(|| env.columns.as_deref()?.trim().parse().ok())
        .filter(|w| *w > 0)
        .unwrap_or(DEFAULT_WIDTH);
    Output::Styled {
        color: !(no_color || dumb),
        width,
    }
}

/// How to write to this process's stdout.
pub fn stdout() -> Output {
    use std::io::IsTerminal;
    detect(&Env {
        is_tty: std::io::stdout().is_terminal(),
        agent: std::env::var("PM_AGENT_NAME").ok(),
        no_color: std::env::var("NO_COLOR").ok(),
        term: std::env::var("TERM").ok(),
        width: terminal_width(),
        columns: std::env::var("COLUMNS").ok(),
    })
}

/// `s` without its SGR escape codes.
#[cfg(test)]
pub(crate) fn strip_escapes(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            chars.by_ref().find(|c| *c == 'm');
        } else {
            out.push(c);
        }
    }
    out
}

fn terminal_width() -> Option<usize> {
    // SAFETY: TIOCGWINSZ writes a `winsize` into the struct it is handed,
    // which outlives the call.
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut size) } == 0;
    (ok && size.ws_col > 0).then_some(usize::from(size.ws_col))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(is_tty: bool) -> Env {
        Env {
            is_tty,
            width: Some(120),
            ..Env::default()
        }
    }

    #[test]
    fn only_a_users_terminal_is_formatted_and_no_color_keeps_the_layout() {
        let styled = |color| Output::Styled { color, width: 120 };
        let cases = [
            (env(true), styled(true)),
            (env(false), Output::Plain),
            (
                Env {
                    agent: Some("implementer".into()),
                    ..env(true)
                },
                Output::Plain,
            ),
            (
                Env {
                    agent: Some(String::new()),
                    ..env(true)
                },
                styled(true),
            ),
            (
                Env {
                    no_color: Some("1".into()),
                    ..env(true)
                },
                styled(false),
            ),
            (
                Env {
                    no_color: Some(String::new()),
                    ..env(true)
                },
                styled(true),
            ),
            (
                Env {
                    term: Some("dumb".into()),
                    ..env(true)
                },
                styled(false),
            ),
        ];
        for (env, want) in cases {
            assert_eq!(detect(&env), want, "{env:?}");
        }
    }

    #[test]
    fn width_falls_back_to_columns_then_eighty() {
        let width = |width, columns: Option<&str>| match detect(&Env {
            is_tty: true,
            width,
            columns: columns.map(str::to_string),
            ..Env::default()
        }) {
            Output::Styled { width, .. } => width,
            Output::Plain => unreachable!(),
        };
        assert_eq!(width(Some(100), Some("50")), 100);
        assert_eq!(width(None, Some("50")), 50);
        assert_eq!(width(Some(0), Some("junk")), 80);
        assert_eq!(width(None, None), 80);
    }
}

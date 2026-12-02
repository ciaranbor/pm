//! [`Text`]: lines of role-tagged spans and markdown blocks, rendered for
//! an [`Output`].

use anstyle::{AnsiColor, Effects, Style};
use unicode_width::UnicodeWidthStr;

use super::Output;
use super::markdown;
use super::wrap::{Seg, paint};

/// What a span means to the reader; [`Output`] decides how it looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Plain,
    /// A feature's, project's or agent's name.
    Name,
    /// A section header or a label.
    Header,
    /// Background detail.
    Dim,
    /// A healthy or finished state.
    Good,
    /// Something worth a look.
    Warn,
    /// Something that needs the user.
    Bad,
}

impl Role {
    pub fn span(self, text: impl Into<String>) -> Span {
        Span::new(text, self)
    }

    pub(super) fn style(self) -> Style {
        let fg = |c: AnsiColor| Style::new().fg_color(Some(c.into()));
        match self {
            Role::Plain => Style::new(),
            Role::Name | Role::Header => Style::new().effects(Effects::BOLD),
            Role::Dim => Style::new().effects(Effects::DIMMED),
            Role::Good => fg(AnsiColor::Green),
            Role::Warn => fg(AnsiColor::Yellow),
            Role::Bad => fg(AnsiColor::Red),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub text: String,
    pub role: Role,
}

impl Span {
    pub fn new(text: impl Into<String>, role: Role) -> Self {
        Self {
            text: text.into(),
            role,
        }
    }

    pub fn plain(text: impl Into<String>) -> Self {
        Self::new(text, Role::Plain)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    Spans(Vec<Span>),
    /// Markdown `source` after `lead`. Rendered, the block's first line
    /// follows `lead` and the rest are indented to its width.
    Markdown {
        lead: Vec<Span>,
        source: String,
    },
}

impl Line {
    pub fn markdown(lead: Vec<Span>, source: impl Into<String>) -> Self {
        Line::Markdown {
            lead,
            source: source.into(),
        }
    }

    /// The line's text without formatting.
    pub fn plain(&self) -> String {
        match self {
            Line::Spans(spans) => spans.iter().map(|s| s.text.as_str()).collect(),
            Line::Markdown { lead, source } => {
                let mut line: String = lead.iter().map(|s| s.text.as_str()).collect();
                line.push_str(source);
                line
            }
        }
    }

    /// The line with `prefix` in front.
    pub fn indent(self, prefix: &str) -> Self {
        let indent = |mut spans: Vec<Span>| {
            spans.insert(0, Span::plain(prefix));
            spans
        };
        match self {
            Line::Spans(spans) => Line::Spans(indent(spans)),
            Line::Markdown { lead, source } => Line::Markdown {
                lead: indent(lead),
                source,
            },
        }
    }

    fn render(&self, out: &mut String, color: bool, width: usize) {
        match self {
            Line::Spans(spans) => {
                for span in spans {
                    paint(out, &span.text, span.role.style(), color);
                }
                out.push('\n');
            }
            Line::Markdown { lead, source } => {
                let lead: Vec<Seg> = lead
                    .iter()
                    .map(|s| Seg::new(&s.text, s.role.style()))
                    .collect();
                let lead_width: usize = lead.iter().map(|s| s.text.width()).sum();
                let body = markdown::render(source, width.saturating_sub(lead_width));
                if body.is_empty() && !lead.is_empty() {
                    write_line(out, lead.clone(), color);
                }
                let pad = vec![Seg::plain(" ".repeat(lead_width))];
                for (i, line) in body.into_iter().enumerate() {
                    let mut segs = if i == 0 { lead.clone() } else { pad.clone() };
                    segs.extend(line);
                    write_line(out, segs, color);
                }
            }
        }
    }
}

/// `segs` as one line, its trailing whitespace dropped.
fn write_line(out: &mut String, mut segs: Vec<Seg>, color: bool) {
    super::wrap::trim_end(&mut segs);
    for seg in &segs {
        paint(out, &seg.text, seg.style, color);
    }
    out.push('\n');
}

impl From<String> for Line {
    fn from(text: String) -> Self {
        Line::Spans(vec![Span::plain(text)])
    }
}

impl From<&str> for Line {
    fn from(text: &str) -> Self {
        Line::from(text.to_string())
    }
}

impl From<Vec<Span>> for Line {
    fn from(spans: Vec<Span>) -> Self {
        Line::Spans(spans)
    }
}

impl From<Span> for Line {
    fn from(span: Span) -> Self {
        Line::Spans(vec![span])
    }
}

/// Lines of output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Text {
    lines: Vec<Line>,
}

impl Text {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, line: impl Into<Line>) {
        self.lines.push(line.into());
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }

    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// Each line's text without formatting.
    pub fn plain_lines(&self) -> Vec<String> {
        self.lines.iter().map(Line::plain).collect()
    }

    pub(super) fn render(&self, output: Output) -> String {
        let mut out = String::new();
        for line in &self.lines {
            match output {
                Output::Plain => {
                    out.push_str(&line.plain());
                    out.push('\n');
                }
                Output::Styled { color, width } => line.render(&mut out, color, width),
            }
        }
        out
    }
}

impl Extend<Line> for Text {
    fn extend<I: IntoIterator<Item = Line>>(&mut self, lines: I) {
        self.lines.extend(lines);
    }
}

impl FromIterator<Line> for Text {
    fn from_iter<I: IntoIterator<Item = Line>>(lines: I) -> Self {
        Self {
            lines: lines.into_iter().collect(),
        }
    }
}

impl IntoIterator for Text {
    type Item = Line;
    type IntoIter = std::vec::IntoIter<Line>;
    fn into_iter(self) -> Self::IntoIter {
        self.lines.into_iter()
    }
}

/// `rows` of cells (each a run of spans) aligned in columns: each cell
/// padded to its column's widest display width, cells joined by two
/// spaces, a column empty in every row left out, and each line's trailing
/// whitespace dropped. Padding is plain, so styling never counts toward
/// a width.
pub fn columns(rows: Vec<Vec<Vec<Span>>>) -> Vec<Line> {
    let cell_width = |cell: &[Span]| cell.iter().map(|s| s.text.width()).sum::<usize>();
    let count = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..count)
        .map(|col| {
            rows.iter()
                .filter_map(|row| row.get(col))
                .map(|cell| cell_width(cell))
                .max()
                .unwrap_or(0)
        })
        .collect();
    rows.into_iter()
        .map(|row| {
            let mut spans = Vec::new();
            let cells = row.into_iter().zip(&widths).filter(|(_, w)| **w > 0);
            for (i, (cell, width)) in cells.enumerate() {
                if i > 0 {
                    spans.push(Span::plain("  "));
                }
                let pad = width - cell_width(&cell);
                spans.extend(cell);
                if pad > 0 {
                    spans.push(Span::plain(" ".repeat(pad)));
                }
            }
            trim_spans(&mut spans);
            Line::Spans(spans)
        })
        .collect()
}

fn trim_spans(spans: &mut Vec<Span>) {
    while let Some(last) = spans.last_mut() {
        let trimmed = last.text.trim_end().len();
        last.text.truncate(trimmed);
        if !last.text.is_empty() {
            break;
        }
        spans.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_coloured_row_aligns_like_its_plain_form() {
        let rows = vec![
            vec![
                vec![Role::Name.span("login")],
                vec![Role::Bad.span("blocked")],
                vec![],
                vec![Span::plain("détail")],
            ],
            vec![
                vec![Role::Name.span("é")],
                vec![Role::Dim.span("wip")],
                vec![],
                vec![],
            ],
        ];
        let text: Text = columns(rows).into_iter().collect();
        let plain = Output::Plain.render(&text);
        assert_eq!(plain, "login  blocked  détail\né      wip\n");
        let styled = Output::Styled {
            color: true,
            width: 80,
        }
        .render(&text);
        assert!(styled.contains('\x1b'), "{styled:?}");
        assert_eq!(crate::term::strip_escapes(&styled), plain);
    }

    #[test]
    fn a_led_markdown_block_starts_after_its_lead_and_indents_the_rest() {
        let source = "A **bold claim that\nspans** a soft break.\n\n- item one\n- item two";
        let text: Text = [
            Line::markdown(vec![Role::Dim.span("context:  ")], source),
            Line::markdown(vec![Role::Dim.span("empty:  ")], ""),
        ]
        .into_iter()
        .collect();

        assert_eq!(
            Output::Plain.render(&text),
            format!("context:  {source}\nempty:  \n")
        );

        let styled = |color| Output::Styled { color, width: 40 }.render(&text);
        assert_eq!(
            styled(false),
            "context:  A bold claim that spans a soft\n          break.\n\n          • item one\n          • item two\nempty:\n"
        );
        let bold = Style::new().effects(Effects::BOLD);
        assert!(
            styled(true).contains(&format!(
                "{}bold claim that spans{}",
                bold.render(),
                bold.render_reset()
            )),
            "{:?}",
            styled(true)
        );
    }
}

//! Markdown laid out for a terminal: paragraphs wrapped to the width,
//! lists at any depth with hanging indents, tables fitted to the width,
//! code blocks verbatim. Anything without a layout of its own (HTML,
//! footnote references) is shown as its raw text, so nothing is dropped.

use anstyle::{AnsiColor, Effects, Style};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::table::Table;
use super::wrap::{self, Seg, wrap};

/// The narrowest a block is laid out, however little room its lead leaves.
const MIN_WIDTH: usize = 20;
const BULLETS: [&str; 3] = ["•", "◦", "▪"];

/// `source` as lines of styled segments at most `width` columns wide,
/// code blocks aside. No line has trailing whitespace, and the block
/// neither starts nor ends with a blank line.
pub(super) fn render(source: &str, width: usize) -> Vec<Vec<Seg>> {
    let mut r = Renderer {
        width: width.max(MIN_WIDTH),
        ..Renderer::default()
    };
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    for event in Parser::new_ext(source, options) {
        r.event(event);
    }
    r.flush_inline();
    while r.out.last().is_some_and(Vec::is_empty) {
        r.out.pop();
    }
    r.out
}

/// What a block nested in a list item or quote is prefixed with.
struct Container {
    first: Vec<Seg>,
    rest: Vec<Seg>,
    used: bool,
}

enum Raw {
    Code(String),
    Html(String),
}

#[derive(Default)]
struct Renderer {
    width: usize,
    out: Vec<Vec<Seg>>,
    containers: Vec<Container>,
    /// Each open list's next number, `None` for a bullet list.
    lists: Vec<Option<u64>>,
    inline: Vec<Seg>,
    styles: Vec<Style>,
    /// Each open link's destination and where its text starts in `inline`.
    links: Vec<(String, usize)>,
    raw: Option<Raw>,
    table: Option<Table>,
    /// A blank line is due before the next line.
    blank: bool,
}

fn effect(effects: Effects) -> Style {
    Style::new().effects(effects)
}

fn dim() -> Style {
    effect(Effects::DIMMED)
}

impl Renderer {
    fn style(&self) -> Style {
        self.styles.iter().fold(Style::new(), |acc, s| {
            let acc = acc.effects(acc.get_effects() | s.get_effects());
            match s.get_fg_color() {
                Some(c) => acc.fg_color(Some(c)),
                None => acc,
            }
        })
    }

    /// Columns left for content inside the open containers.
    fn room(&self) -> usize {
        let used: usize = self.containers.iter().map(|c| wrap::width(&c.rest)).sum();
        self.width.saturating_sub(used).max(1)
    }

    fn flush_blank(&mut self) {
        if !self.blank {
            return;
        }
        self.blank = false;
        if self.out.is_empty() {
            return;
        }
        let mut line: Vec<Seg> = self
            .containers
            .iter()
            .flat_map(|c| c.rest.iter().cloned())
            .collect();
        wrap::trim_end(&mut line);
        self.out.push(line);
    }

    fn emit(&mut self, segs: Vec<Seg>) {
        self.flush_blank();
        let mut line = Vec::new();
        for container in &mut self.containers {
            if container.used {
                line.extend(container.rest.iter().cloned());
            } else {
                line.extend(container.first.iter().cloned());
                container.used = true;
            }
        }
        line.extend(segs);
        wrap::trim_end(&mut line);
        self.out.push(line);
    }

    fn flush_inline(&mut self) {
        let inline = std::mem::take(&mut self.inline);
        if inline.iter().all(|s| s.text.trim().is_empty()) {
            return;
        }
        for line in wrap(&inline, self.room()) {
            self.emit(line);
        }
    }

    fn push_text(&mut self, text: &str, style: Style) {
        self.inline.push(Seg::new(text, style));
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => match &mut self.raw {
                Some(Raw::Code(buf) | Raw::Html(buf)) => buf.push_str(&text),
                None => self.push_text(&text, self.style()),
            },
            Event::Html(html) => match &mut self.raw {
                Some(Raw::Code(buf) | Raw::Html(buf)) => buf.push_str(&html),
                None => self.push_text(&html, self.style()),
            },
            Event::Code(code) => {
                let style = self.style().fg_color(Some(AnsiColor::Cyan.into()));
                self.push_text(&code, style);
            }
            Event::InlineHtml(text) | Event::InlineMath(text) | Event::DisplayMath(text) => {
                self.push_text(&text, self.style())
            }
            Event::FootnoteReference(name) => self.push_text(&format!("[^{name}]"), self.style()),
            Event::SoftBreak => self.push_text(" ", self.style()),
            Event::HardBreak => self.push_text("\n", Style::new()),
            Event::TaskListMarker(done) => {
                self.push_text(if done { "[x] " } else { "[ ] " }, self.style())
            }
            Event::Rule => {
                self.flush_inline();
                self.emit(vec![Seg::new("─".repeat(self.room()), dim())]);
                self.blank = true;
            }
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => self.flush_inline(),
            Tag::Heading { level, .. } => {
                self.flush_inline();
                self.blank = !self.out.is_empty();
                self.styles.push(match level {
                    HeadingLevel::H1 => effect(Effects::BOLD | Effects::UNDERLINE),
                    HeadingLevel::H2 => effect(Effects::BOLD),
                    _ => effect(Effects::BOLD | Effects::ITALIC),
                });
            }
            Tag::BlockQuote(_) => {
                self.flush_inline();
                self.flush_blank();
                let bar = vec![Seg::new("│ ", dim())];
                self.containers.push(Container {
                    first: bar.clone(),
                    rest: bar,
                    used: false,
                });
            }
            Tag::CodeBlock(_) => {
                self.flush_inline();
                self.raw = Some(Raw::Code(String::new()));
            }
            Tag::HtmlBlock => {
                self.flush_inline();
                self.raw = Some(Raw::Html(String::new()));
            }
            Tag::List(start) => {
                self.flush_inline();
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush_inline();
                self.flush_blank();
                let depth = self.lists.len().saturating_sub(1);
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}. ", *n - 1)
                    }
                    _ => format!("{} ", BULLETS[depth % BULLETS.len()]),
                };
                let rest = " ".repeat(unicode_width::UnicodeWidthStr::width(marker.as_str()));
                self.containers.push(Container {
                    first: vec![Seg::plain(marker)],
                    rest: vec![Seg::plain(rest)],
                    used: false,
                });
            }
            Tag::Table(aligns) => {
                self.flush_inline();
                self.table = Some(Table::new(aligns));
            }
            Tag::TableHead | Tag::TableRow | Tag::TableCell => self.inline.clear(),
            Tag::Emphasis => self.styles.push(effect(Effects::ITALIC)),
            Tag::Strong => self.styles.push(effect(Effects::BOLD)),
            Tag::Strikethrough => self.styles.push(effect(Effects::STRIKETHROUGH)),
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.links.push((dest_url.to_string(), self.inline.len()));
                self.styles.push(effect(Effects::UNDERLINE));
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush_inline();
                self.blank = true;
            }
            TagEnd::Heading(_) => {
                self.flush_inline();
                self.styles.pop();
                self.blank = true;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_inline();
                self.containers.pop();
                self.blank = true;
            }
            TagEnd::CodeBlock | TagEnd::HtmlBlock => {
                let (body, style, indent) = match self.raw.take() {
                    Some(Raw::Code(body)) => (body, dim(), "  "),
                    Some(Raw::Html(body)) => (body, Style::new(), ""),
                    None => return,
                };
                for line in body.trim_end_matches('\n').lines() {
                    self.emit(vec![Seg::new(format!("{indent}{line}"), style)]);
                }
                self.blank = true;
            }
            TagEnd::List(_) => {
                self.flush_inline();
                self.lists.pop();
                if self.lists.is_empty() {
                    self.blank = true;
                }
            }
            TagEnd::Item => {
                self.flush_inline();
                if self.containers.last().is_some_and(|c| !c.used) {
                    self.emit(Vec::new());
                }
                self.containers.pop();
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);
                if let Some(table) = &mut self.table {
                    table.cell(cell);
                }
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    table.end_row();
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    for line in table.render(self.room()) {
                        self.emit(line);
                    }
                }
                self.blank = true;
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();
                if let Some((url, start)) = self.links.pop() {
                    let text: String = self.inline[start..]
                        .iter()
                        .map(|s| s.text.as_str())
                        .collect();
                    if !url.is_empty() && text != url {
                        self.push_text(" ", Style::new());
                        self.push_text(&format!("({url})"), dim());
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;

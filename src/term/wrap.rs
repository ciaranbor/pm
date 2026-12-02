//! Styled text segments and word wrapping by display width.

use anstyle::Style;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// A run of text in one style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Seg {
    pub text: String,
    pub style: Style,
}

impl Seg {
    pub fn new(text: impl Into<String>, style: Style) -> Self {
        Self {
            text: text.into(),
            style,
        }
    }

    pub fn plain(text: impl Into<String>) -> Self {
        Self::new(text, Style::new())
    }
}

/// Append `text` to `out` in `style`, with escape codes only when `color`.
pub(super) fn paint(out: &mut String, text: &str, style: Style, color: bool) {
    if text.is_empty() {
        return;
    }
    if color && style != Style::new() {
        out.push_str(&format!("{}{text}{}", style.render(), style.render_reset()));
    } else {
        out.push_str(text);
    }
}

pub(super) fn width(segs: &[Seg]) -> usize {
    segs.iter().map(|s| s.text.width()).sum()
}

/// Drop `segs`' trailing whitespace.
pub(super) fn trim_end(segs: &mut Vec<Seg>) {
    while let Some(last) = segs.last_mut() {
        let trimmed = last.text.trim_end().len();
        last.text.truncate(trimmed);
        if !last.text.is_empty() {
            break;
        }
        segs.pop();
    }
}

/// Append `c` in `style` to `segs`, joining the last segment when it
/// shares the style.
fn push_char(segs: &mut Vec<Seg>, c: char, style: Style) {
    match segs.last_mut() {
        Some(last) if last.style == style => last.text.push(c),
        _ => segs.push(Seg::new(c.to_string(), style)),
    }
}

/// Append `seg` to `segs`, joining the last segment when it shares the
/// style.
fn push_seg(segs: &mut Vec<Seg>, seg: Seg) {
    match segs.last_mut() {
        Some(last) if last.style == seg.style => last.text.push_str(&seg.text),
        _ => segs.push(seg),
    }
}

enum Token {
    /// A word, and the style of the whitespace before it.
    Word(Vec<Seg>, Style),
    Break,
}

fn tokens(segs: &[Seg]) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut word = Vec::new();
    let mut space = Style::new();
    let mut gap = Style::new();
    for seg in segs {
        for c in seg.text.chars() {
            if c.is_whitespace() {
                if !word.is_empty() {
                    tokens.push(Token::Word(std::mem::take(&mut word), space));
                }
                if c == '\n' {
                    tokens.push(Token::Break);
                }
                gap = seg.style;
            } else {
                if word.is_empty() {
                    space = gap;
                }
                push_char(&mut word, c, seg.style);
            }
        }
    }
    if !word.is_empty() {
        tokens.push(Token::Word(word, space));
    }
    tokens
}

/// `segs` filled into lines at most `width` columns wide, breaking at
/// whitespace; a `\n` forces a break, and a word wider than a line is
/// split across lines.
pub(super) fn wrap(segs: &[Seg], width: usize) -> Vec<Vec<Seg>> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line: Vec<Seg> = Vec::new();
    let mut used = 0;
    for token in tokens(segs) {
        let (word, space) = match token {
            Token::Break => {
                lines.push(std::mem::take(&mut line));
                used = 0;
                continue;
            }
            Token::Word(word, space) => (word, space),
        };
        let word_width = self::width(&word);
        if used > 0 && used + 1 + word_width <= width {
            push_seg(&mut line, Seg::new(" ", space));
            for seg in word {
                push_seg(&mut line, seg);
            }
            used += 1 + word_width;
            continue;
        }
        if used > 0 {
            lines.push(std::mem::take(&mut line));
            used = 0;
        }
        for seg in word {
            for c in seg.text.chars() {
                let w = c.width().unwrap_or(0);
                if used > 0 && used + w > width {
                    lines.push(std::mem::take(&mut line));
                    used = 0;
                }
                push_char(&mut line, c, seg.style);
                used += w;
            }
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use anstyle::Effects;

    fn text(lines: &[Vec<Seg>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.iter().map(|s| s.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn words_fill_lines_and_keep_their_style_across_a_break() {
        let bold = Style::new().effects(Effects::BOLD);
        let segs = [
            Seg::plain("the quick "),
            Seg::new("brown fox", bold),
            Seg::plain(" jumps\nover"),
        ];
        let lines = wrap(&segs, 11);
        assert_eq!(text(&lines), ["the quick", "brown fox", "jumps", "over"]);
        assert_eq!(lines[1], [Seg::new("brown fox", bold)]);
    }

    #[test]
    fn a_word_wider_than_the_line_is_split() {
        let lines = wrap(&[Seg::plain("a abcdefgh")], 3);
        assert_eq!(text(&lines), ["a", "abc", "def", "gh"]);
    }
}

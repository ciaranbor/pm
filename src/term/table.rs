//! A markdown table fitted to the width: columns sized to their content,
//! the widest shrunk and their cells wrapped when the table won't fit.

use anstyle::{Effects, Style};
use pulldown_cmark::Alignment;

use super::wrap::{self, Seg, wrap};

/// Between cells.
const SEPARATOR: &str = " │ ";
/// A column is never shrunk below this unless its content is narrower.
const MIN_COLUMN: usize = 6;

pub(super) struct Table {
    aligns: Vec<Alignment>,
    rows: Vec<Vec<Vec<Seg>>>,
    row: Vec<Vec<Seg>>,
}

fn border() -> Style {
    Style::new().effects(Effects::DIMMED)
}

impl Table {
    pub fn new(aligns: Vec<Alignment>) -> Self {
        Self {
            aligns,
            rows: Vec::new(),
            row: Vec::new(),
        }
    }

    pub fn cell(&mut self, cell: Vec<Seg>) {
        self.row.push(cell);
    }

    pub fn end_row(&mut self) {
        self.rows.push(std::mem::take(&mut self.row));
    }

    /// The table in at most `width` columns, unless it has more columns
    /// than fit at their narrowest. The first row is the header.
    pub fn render(mut self, width: usize) -> Vec<Vec<Seg>> {
        let count = self.rows.iter().map(Vec::len).max().unwrap_or(0);
        if count == 0 {
            return Vec::new();
        }
        if let Some(head) = self.rows.first_mut() {
            for seg in head.iter_mut().flatten() {
                seg.style = seg.style.effects(seg.style.get_effects() | Effects::BOLD);
            }
        }
        let widths = self.widths(count, width);
        let cells: Vec<Vec<Vec<Vec<Seg>>>> = self
            .rows
            .iter()
            .map(|row| {
                (0..count)
                    .map(|c| {
                        row.get(c)
                            .map_or_else(Vec::new, |cell| wrap(cell, widths[c]))
                    })
                    .collect()
            })
            .collect();
        let height = |row: &Vec<Vec<Vec<Seg>>>| row.iter().map(Vec::len).max().unwrap_or(0).max(1);
        let ruled = cells.iter().skip(1).any(|row| height(row) > 1);
        let rule: Vec<Seg> = vec![Seg::new(
            widths
                .iter()
                .map(|w| "─".repeat(*w))
                .collect::<Vec<_>>()
                .join("─┼─"),
            border(),
        )];
        let mut out = Vec::new();
        for (r, row) in cells.iter().enumerate() {
            if r == 1 || (r > 1 && ruled) {
                out.push(rule.clone());
            }
            for i in 0..height(row) {
                let mut line = Vec::new();
                for (c, cell) in row.iter().enumerate() {
                    if c > 0 {
                        line.push(Seg::new(SEPARATOR, border()));
                    }
                    let text = cell.get(i).cloned().unwrap_or_default();
                    let pad = widths[c].saturating_sub(wrap::width(&text));
                    let (left, right) = match self.aligns.get(c) {
                        Some(Alignment::Right) => (pad, 0),
                        Some(Alignment::Center) => (pad / 2, pad - pad / 2),
                        _ => (0, pad),
                    };
                    line.push(Seg::plain(" ".repeat(left)));
                    line.extend(text);
                    line.push(Seg::plain(" ".repeat(right)));
                }
                wrap::trim_end(&mut line);
                out.push(line);
            }
        }
        out
    }

    /// Each column's width: its widest cell, the widest columns shrunk
    /// in turn until the table fits `width`.
    fn widths(&self, count: usize, width: usize) -> Vec<usize> {
        let mut widths: Vec<usize> = (0..count)
            .map(|c| {
                self.rows
                    .iter()
                    .filter_map(|row| row.get(c))
                    .map(|cell| wrap::width(cell))
                    .max()
                    .unwrap_or(0)
                    .max(1)
            })
            .collect();
        let budget = width.saturating_sub(SEPARATOR.chars().count() * (count - 1));
        while widths.iter().sum::<usize>() > budget {
            let (widest, w) = widths
                .iter()
                .copied()
                .enumerate()
                .max_by_key(|(_, w)| *w)
                .expect("a column");
            if w <= MIN_COLUMN {
                break;
            }
            widths[widest] -= 1;
        }
        widths
    }
}

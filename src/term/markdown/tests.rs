use unicode_width::UnicodeWidthStr;

use crate::term::{Line, Output, Text, strip_escapes};

/// An excerpt of real feature summaries.
const SUMMARY: &str = include_str!("summary.md");

fn rendered(source: &str, color: bool, width: usize) -> String {
    let text: Text = [Line::markdown(Vec::new(), source)].into_iter().collect();
    Output::Styled { color, width }.render(&text)
}

fn lines(width: usize) -> Vec<String> {
    strip_escapes(&rendered(SUMMARY, true, width))
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn every_line_fits_the_width_without_trailing_space_bar_code() {
    for width in [40, 100] {
        for line in lines(width) {
            assert_eq!(line, line.trim_end(), "trailing space at {width}");
            if !line.contains("scripts/sandbox") && !line.contains("cargo test") {
                assert!(line.width() <= width, "{} > {width}: {line}", line.width());
            }
        }
    }
}

#[test]
fn a_third_level_bullet_keeps_its_depth_and_hangs_its_wrapped_lines() {
    let lines = lines(40);
    let at = lines
        .iter()
        .position(|l| l.contains("A stopped agent"))
        .unwrap();
    assert!(
        lines[at].starts_with("    ▪ A stopped agent"),
        "{}",
        lines[at]
    );
    assert!(lines[at + 1].starts_with("      ") && !lines[at + 1].trim().starts_with('▪'));
    assert!(lines.iter().any(|l| l.starts_with("  ◦ Covered:")));
    assert!(lines.iter().any(|l| l.starts_with("• QA verdict")));
}

#[test]
fn a_table_keeps_every_cell_word_inside_aligned_borders() {
    for width in [40, 100] {
        let lines = lines(width);
        let table: Vec<&String> = lines
            .iter()
            .filter(|l| l.contains('│') && !l.starts_with('│'))
            .collect();
        let bars = |line: &str| -> Vec<usize> {
            line.char_indices()
                .filter(|(_, c)| *c == '│')
                .map(|(i, _)| line[..i].width())
                .collect()
        };
        let header = bars(table[0]);
        assert_eq!(header.len(), 2, "{}", table[0]);
        for line in &table {
            assert_eq!(bars(line), header, "{line}");
        }
        // Each column's text across rows, whitespace removed so a word
        // split over wrapped lines reads whole.
        let mut columns = vec![String::new(); 3];
        for line in table.iter().filter(|l| !l.contains('┼')) {
            for (column, cell) in columns.iter_mut().zip(line.split('│')) {
                column.extend(cell.chars().filter(|c| !c.is_whitespace()));
            }
        }
        let rows = SUMMARY
            .lines()
            .filter(|l| l.starts_with('|') && !l.starts_with("|---"));
        for row in rows {
            let cells = row.trim_matches('|').split('|');
            for (column, cell) in columns.iter().zip(cells) {
                let cell: String = cell
                    .replace("**", "")
                    .replace('`', "")
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                assert!(column.contains(&cell), "{cell} missing at {width}");
            }
        }
    }
}

#[test]
fn code_is_verbatim_and_unhandled_markup_is_kept() {
    let lines = lines(40);
    for code in [
        "scripts/sandbox up --real   # two spaces after",
        "cargo test --test smoke -- --ignored",
    ] {
        assert!(
            lines
                .iter()
                .any(|l| l.ends_with(code) && l[..l.len() - code.len()].trim().is_empty()),
            "{code}"
        );
    }
    let all = self::lines(100).join("\n");
    for kept in [
        "<details>raw html</details>",
        "https://no-color.org",
        "(https://github.com/ciaranbor/pm#readme)",
    ] {
        assert!(all.contains(kept), "{kept}");
    }
    assert_eq!(
        all.matches("https://no-color.org").count(),
        1,
        "an autolink shows once"
    );
}

#[test]
fn colour_off_keeps_the_layout_without_escapes() {
    let coloured = rendered(SUMMARY, true, 60);
    let plain = rendered(SUMMARY, false, 60);
    assert!(coloured.contains('\x1b'));
    assert!(!plain.contains('\x1b'));
    assert_eq!(strip_escapes(&coloured), plain);
}

#[test]
fn plain_output_is_the_source() {
    let text: Text = [Line::markdown(Vec::new(), SUMMARY)].into_iter().collect();
    assert_eq!(Output::Plain.render(&text), format!("{SUMMARY}\n"));
}

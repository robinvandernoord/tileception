//! Tables out of a PDF, from the words Poppler reports with their places
//! (`pdftotext -tsv`). That output is plain tab-separated text, so there is
//! no XML to read, and every word already carries its page and box.
//!
//! Words are grouped into rows by their vertical position and rows into
//! cells at wide gaps. Runs of rows with several cells are tables; their
//! columns are the gaps that no cell crosses. Anything else stays one cell
//! per line. There is no OCR and no use of ruling lines: a table counts by
//! where its words are, which suits invoices, statements and simple reports.

/// A word with its box, in points from the top left of its page.
#[derive(Debug, Clone, PartialEq)]
struct Word {
    page: u32,
    left: f64,
    top: f64,
    width: f64,
    height: f64,
    text: String,
}

/// Words that are next to each other, as one piece of text.
#[derive(Debug, Clone, PartialEq)]
struct Segment {
    left: f64,
    right: f64,
    text: String,
}

/// A line of the page.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    segments: Vec<Segment>,
    top: f64,
    bottom: f64,
    height: f64,
}

/// Words closer than this many line heights are one cell's text.
const WORD_GAP: f64 = 0.45;
/// A column is at least this many line heights apart from the next.
const COLUMN_GAP: f64 = 0.8;
/// Rows further apart than this many line heights are not one table.
const TABLE_GAP: f64 = 2.0;

fn words(tsv: &str) -> Vec<Word> {
    let mut found = Vec::new();
    for line in tsv.lines() {
        let fields: Vec<&str> = line.splitn(12, '\t').collect();
        if fields.len() < 12 || fields[0] != "5" {
            continue;
        }
        let number = |index: usize| fields[index].trim().parse::<f64>().ok();
        let (Ok(page), Some(left), Some(top), Some(width), Some(height)) =
            (fields[1].trim().parse::<u32>(), number(6), number(7), number(8), number(9))
        else {
            continue;
        };
        let text = fields[11].trim();
        if !text.is_empty() {
            found.push(Word { page, left, top, width, height, text: text.to_string() });
        }
    }
    found
}

/// The width of a character when every word on the page has the same one,
/// as in a typewriter font, where a single space is as wide as a letter.
fn character_width(page: &[Word]) -> Option<f64> {
    let mut widths: Vec<f64> = page
        .iter()
        .filter(|word| word.text.chars().count() >= 3)
        .map(|word| word.width / word.text.chars().count() as f64)
        .collect();
    if widths.len() < 5 {
        return None;
    }
    widths.sort_by(f64::total_cmp);
    let (low, high) = (widths[widths.len() / 10], widths[widths.len() - 1 - widths.len() / 10]);
    (high - low < 0.06 * high).then_some(high)
}

/// Words of one page into lines: a word is on the line its middle is.
fn rows(page: &[Word]) -> Vec<Row> {
    let mono = character_width(page);
    let mut sorted: Vec<&Word> = page.iter().collect();
    sorted.sort_by(|one, other| (one.top + one.height / 2.0).total_cmp(&(other.top + other.height / 2.0)));
    let mut lines: Vec<Vec<&Word>> = Vec::new();
    let mut middle = 0.0;
    let mut line_height = 0.0;
    for word in sorted {
        let here = word.top + word.height / 2.0;
        match lines.last_mut() {
            Some(line) if (here - middle).abs() <= 0.5 * word.height.min(line_height) => {
                let count = line.len() as f64;
                middle = (middle * count + here) / (count + 1.0);
                line_height = (line_height * count + word.height) / (count + 1.0);
                line.push(word);
            }
            _ => {
                middle = here;
                line_height = word.height;
                lines.push(vec![word]);
            }
        }
    }
    lines
        .into_iter()
        .map(|mut line| {
            line.sort_by(|one, other| one.left.total_cmp(&other.left));
            let height = line.iter().map(|word| word.height).fold(0.0, f64::max).max(1.0);
            let top = line.iter().map(|word| word.top).fold(f64::MAX, f64::min);
            let bottom = line.iter().map(|word| word.top + word.height).fold(f64::MIN, f64::max);
            let mut segments: Vec<Segment> = Vec::new();
            for word in line {
                match segments.last_mut() {
                    Some(last) if word.left - last.right < mono.map_or(WORD_GAP * height, |width| 1.5 * width) => {
                        last.right = last.right.max(word.left + word.width);
                        last.text.push(' ');
                        last.text.push_str(&word.text);
                    }
                    _ => segments.push(Segment {
                        left: word.left,
                        right: word.left + word.width,
                        text: word.text.clone(),
                    }),
                }
            }
            Row { segments, top, bottom, height }
        })
        .collect()
}

/// Where the columns divide when most rows have the same number of cells:
/// the k-th cells of those rows make the k-th column, which also holds
/// when a heading is left-aligned over right-aligned numbers. Nothing if
/// those columns overlap.
fn dividers_by_rows(block: &[&Row]) -> Option<Vec<f64>> {
    let mut counts: Vec<(usize, usize)> = Vec::new();
    for row in block {
        match counts.iter_mut().find(|(cells, _)| *cells == row.segments.len()) {
            Some((_, rows)) => *rows += 1,
            None => counts.push((row.segments.len(), 1)),
        }
    }
    let (cells, rows) = counts.into_iter().max_by_key(|(cells, rows)| (*rows, *cells))?;
    // A row with more cells than most has columns this does not know.
    if rows < 2 || block.iter().any(|row| row.segments.len() > cells) {
        return None;
    }
    let full: Vec<&&Row> = block.iter().filter(|row| row.segments.len() == cells).collect();
    let columns: Vec<(f64, f64)> = (0..cells)
        .map(|column| {
            let left = full.iter().map(|row| row.segments[column].left).fold(f64::MAX, f64::min);
            let right = full.iter().map(|row| row.segments[column].right).fold(f64::MIN, f64::max);
            (left, right)
        })
        .collect();
    columns
        .windows(2)
        .all(|pair| pair[0].1 < pair[1].0)
        .then(|| columns.windows(2).map(|pair| (pair[0].1 + pair[1].0) / 2.0).collect())
}

/// Where the columns of these rows divide: the middles of the gaps that at
/// most a few cells cross. A heading over several columns is such a cell.
fn dividers(block: &[&Row]) -> Vec<f64> {
    if let Some(found) = dividers_by_rows(block) {
        return found;
    }
    let mut edges: Vec<f64> =
        block.iter().flat_map(|row| row.segments.iter().flat_map(|segment| [segment.left, segment.right])).collect();
    edges.sort_by(f64::total_cmp);
    edges.dedup();
    let height = block.iter().map(|row| row.height).sum::<f64>() / block.len().max(1) as f64;
    let allowed = block.len() / 8;
    // Runs of neighbouring edges that cells cover at most `allowed` times.
    let mut found = Vec::new();
    let mut run: Option<(f64, f64)> = None;
    let mut close = |run: &mut Option<(f64, f64)>| {
        if let Some((start, end)) = run.take().filter(|(start, end)| end - start >= COLUMN_GAP * height) {
            found.push((start + end) / 2.0);
        }
    };
    for pair in edges.windows(2) {
        let (before, after) = (pair[0], pair[1]);
        let covering = block
            .iter()
            .flat_map(|row| row.segments.iter())
            .filter(|segment| segment.left <= before && segment.right >= after)
            .count();
        if covering <= allowed {
            run = Some((run.map_or(before, |(start, _)| start), after));
        } else {
            close(&mut run);
        }
    }
    close(&mut run);
    found
}

fn grid(rows: &[Row]) -> Vec<Vec<String>> {
    let several: Vec<bool> = rows.iter().map(|row| row.segments.len() >= 2).collect();
    // A line with one cell between two table lines is a table line with empty cells.
    let table_row = |index: usize| {
        several[index] || (index > 0 && index + 1 < rows.len() && several[index - 1] && several[index + 1])
    };
    let mut result = Vec::new();
    let mut index = 0;
    while index < rows.len() {
        if !table_row(index) {
            result.push(vec![
                rows[index].segments.iter().map(|segment| segment.text.as_str()).collect::<Vec<_>>().join(" "),
            ]);
            index += 1;
            continue;
        }
        let mut end = index + 1;
        while end < rows.len() && table_row(end) && rows[end].top - rows[end - 1].bottom <= TABLE_GAP * rows[end].height
        {
            end += 1;
        }
        let block: Vec<&Row> = rows[index..end].iter().collect();
        let counted: Vec<&Row> = block.iter().copied().filter(|row| row.segments.len() >= 2).collect();
        let dividers = dividers(&counted);
        for row in block {
            let mut cells = vec![String::new(); dividers.len() + 1];
            for segment in &row.segments {
                let column = dividers.iter().filter(|divider| **divider < segment.left).count();
                if !cells[column].is_empty() {
                    cells[column].push(' ');
                }
                cells[column].push_str(&segment.text);
            }
            while cells.len() > 1 && cells.last().is_some_and(String::is_empty) {
                cells.pop();
            }
            result.push(cells);
        }
        index = end;
    }
    result
}

fn quoted(cell: &str) -> String {
    if cell.contains([',', '"', '\n', '\r']) { format!("\"{}\"", cell.replace('"', "\"\"")) } else { cell.to_string() }
}

/// The tables of every page as comma-separated rows, a blank row between
/// pages. A PDF without words has no text to find a table in.
pub fn tables_csv(tsv: &str) -> Result<String, String> {
    let all = words(tsv);
    if all.is_empty() {
        return Err("This PDF has no text; make it searchable first".into());
    }
    let mut pages: Vec<u32> = all.iter().map(|word| word.page).collect();
    pages.sort_unstable();
    pages.dedup();
    let mut text = String::new();
    for (position, page) in pages.iter().enumerate() {
        if position > 0 {
            text.push('\n');
        }
        let on_page: Vec<Word> = all.iter().filter(|word| word.page == *page).cloned().collect();
        for row in grid(&rows(&on_page)) {
            text.push_str(&row.iter().map(|cell| quoted(cell)).collect::<Vec<_>>().join(","));
            text.push('\n');
        }
    }
    Ok(text)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests unwrap their setup")]
mod tests {
    use super::*;
    use crate::jobs::parse_table;

    /// Poppler's output for words: a character is 5 points wide, a line 10 high.
    fn tsv(page: u32, top: f64, cells: &[(f64, &str)]) -> String {
        let mut text = String::new();
        for (left, cell) in cells {
            let mut place = *left;
            for word in cell.split(' ') {
                let width = word.chars().count() as f64 * 5.0;
                text.push_str(&format!("5\t{page}\t1\t0\t0\t0\t{place}\t{top}\t{width}\t10\t100\t{word}\n"));
                place += width + 3.0;
            }
        }
        text
    }

    fn page(rows: &[&[(f64, &str)]], number: u32, start: f64) -> String {
        let header = format!("1\t{number}\t0\t0\t0\t0\t0\t0\t600\t800\t-1\t###PAGE###\n");
        let body: String =
            rows.iter().enumerate().map(|(row, cells)| tsv(number, start + 14.0 * row as f64, cells)).collect();
        header + &body
    }

    fn rows_of(csv: &str) -> Vec<Vec<String>> {
        parse_table(csv, b',')
    }

    fn cells(rows: &[&[&str]]) -> Vec<Vec<String>> {
        rows.iter().map(|row| row.iter().map(ToString::to_string).collect()).collect()
    }

    #[test]
    fn aligned_columns_become_cells() {
        let input = page(
            &[
                &[(50.0, "Item"), (200.0, "Qty"), (260.0, "Price")],
                &[(50.0, "Red apple"), (210.0, "3"), (260.0, "1.50")],
                &[(50.0, "Pear"), (210.0, "12"), (260.0, "0.75")],
            ],
            1,
            100.0,
        );
        let csv = tables_csv(&input).unwrap();
        let expected = cells(&[&["Item", "Qty", "Price"], &["Red apple", "3", "1.50"], &["Pear", "12", "0.75"]]);
        assert_eq!(rows_of(&csv), expected);
    }

    #[test]
    fn empty_cells_keep_their_columns() {
        let input = page(
            &[
                &[(50.0, "Name"), (150.0, "Note"), (300.0, "Total")],
                &[(50.0, "Ann"), (300.0, "10")],
                &[(50.0, "Bob"), (150.0, "late"), (300.0, "20")],
                &[(150.0, "refund")],
                &[(50.0, "Cy"), (300.0, "5")],
            ],
            1,
            100.0,
        );
        let expected = cells(&[
            &["Name", "Note", "Total"],
            &["Ann", "", "10"],
            &["Bob", "late", "20"],
            &["", "refund"],
            &["Cy", "", "5"],
        ]);
        assert_eq!(rows_of(&tables_csv(&input).unwrap()), expected);
    }

    #[test]
    fn right_aligned_numbers_stay_in_their_column() {
        // The numbers end at 300 and start at different places.
        let input = page(
            &[
                &[(50.0, "Account"), (250.0, "Amount")],
                &[(50.0, "Rent"), (261.0, "1,200.00")],
                &[(50.0, "Tea"), (280.0, "9.50")],
                &[(50.0, "Total"), (258.0, "12,345.50")],
            ],
            1,
            100.0,
        );
        let rows = rows_of(&tables_csv(&input).unwrap());
        assert_eq!(rows[1], ["Rent", "1,200.00"]);
        assert_eq!(rows[3], ["Total", "12,345.50"]);
        assert!(rows.iter().all(|row| row.len() == 2));
    }

    #[test]
    fn text_around_a_table_stays_one_cell_per_line() {
        let input = page(
            &[
                &[(50.0, "Invoice number 42 for the month of May")],
                &[(50.0, "Item"), (200.0, "Price")],
                &[(50.0, "Pear"), (200.0, "1")],
                &[(50.0, "Thank you for your business")],
            ],
            1,
            100.0,
        );
        let expected = cells(&[
            &["Invoice number 42 for the month of May"],
            &["Item", "Price"],
            &["Pear", "1"],
            &["Thank you for your business"],
        ]);
        assert_eq!(rows_of(&tables_csv(&input).unwrap()), expected);
    }

    #[test]
    fn a_ragged_table_degrades_to_cells_at_wide_gaps() {
        let input = page(
            &[
                &[(50.0, "alpha"), (150.0, "beta"), (300.0, "gamma")],
                &[(50.0, "one"), (170.0, "two")],
                &[(60.0, "x"), (400.0, "y")],
            ],
            1,
            100.0,
        );
        let rows = rows_of(&tables_csv(&input).unwrap());
        assert_eq!(rows.len(), 3);
        for row in &rows {
            assert!(row.iter().any(|cell| !cell.is_empty()));
        }
        let text: Vec<&str> = rows.iter().flatten().map(String::as_str).filter(|cell| !cell.is_empty()).collect();
        assert_eq!(text, ["alpha", "beta", "gamma", "one", "two", "x", "y"]);
    }

    #[test]
    fn a_heading_over_several_columns_does_not_join_them() {
        let mut rows: Vec<Vec<(f64, &str)>> =
            vec![vec![(50.0, "Region"), (150.0, "Sales for the first half of the year")]];
        for line in 0..8 {
            let _ = line;
            rows.push(vec![(50.0, "North"), (150.0, "10"), (250.0, "20")]);
        }
        let slices: Vec<&[(f64, &str)]> = rows.iter().map(Vec::as_slice).collect();
        let csv = tables_csv(&page(&slices, 1, 100.0)).unwrap();
        let parsed = rows_of(&csv);
        assert_eq!(parsed[0], ["Region", "Sales for the first half of the year"]);
        assert_eq!(parsed[1], ["North", "10", "20"]);
    }

    #[test]
    fn pages_are_separated_by_a_blank_row() {
        let one = page(&[&[(50.0, "a"), (200.0, "b")]], 1, 100.0);
        let two = page(&[&[(50.0, "c"), (200.0, "d")]], 2, 100.0);
        let csv = tables_csv(&(one + &two)).unwrap();
        assert_eq!(csv, "a,b\n\nc,d\n");
    }

    #[test]
    fn tables_far_apart_have_their_own_columns() {
        let mut text = page(&[&[(50.0, "a"), (100.0, "b")], &[(50.0, "c"), (100.0, "d")]], 1, 100.0);
        text += &tsv(1, 300.0, &[(50.0, "e"), (300.0, "f")]);
        let rows = rows_of(&tables_csv(&text).unwrap());
        assert_eq!(rows, cells(&[&["a", "b"], &["c", "d"], &["e", "f"]]));
    }

    #[test]
    fn quotes_and_commas_in_cells_survive() {
        let input = page(&[&[(50.0, "Smith, J."), (200.0, "say \"hi\"")]], 1, 100.0);
        let csv = tables_csv(&input).unwrap();
        assert_eq!(csv, "\"Smith, J.\",\"say \"\"hi\"\"\"\n");
        assert_eq!(rows_of(&csv), cells(&[&["Smith, J.", "say \"hi\""]]));
    }

    #[test]
    fn in_a_typewriter_font_one_space_is_no_column() {
        // Every character is 6 points wide, so a space is a whole character.
        let mono = |top: f64, cells: &[(f64, &str)]| {
            cells
                .iter()
                .flat_map(|(left, cell)| {
                    let mut place = *left;
                    cell.split(' ')
                        .map(|word| {
                            let width = word.chars().count() as f64 * 6.0;
                            let line = format!("5\t1\t1\t0\t0\t0\t{place}\t{top}\t{width}\t11\t100\t{word}\n");
                            place += width + 6.0;
                            line
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<String>()
        };
        let input = mono(100.0, &[(50.0, "Region name"), (200.0, "Units")])
            + &mono(114.0, &[(50.0, "Region one"), (206.0, "7")])
            + &mono(128.0, &[(50.0, "Region two"), (206.0, "14")]);
        let expected = cells(&[&["Region name", "Units"], &["Region one", "7"], &["Region two", "14"]]);
        assert_eq!(rows_of(&tables_csv(&input).unwrap()), expected);
    }

    #[test]
    fn a_pdf_without_text_says_what_to_do() {
        let none = "level\tpage_num\tpar_num\tblock_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                    1\t1\t0\t0\t0\t0\t0\t0\t600\t800\t-1\t###PAGE###\n";
        assert_eq!(tables_csv(none).unwrap_err(), "This PDF has no text; make it searchable first");
        assert!(tables_csv("").is_err());
    }
}

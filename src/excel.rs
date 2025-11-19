//! Append viral Facebook posts to an Excel workbook.
//!
//! The workbook is opened (or created) and one row per post is added below
//! the last used row of the "Facebook viral posts" sheet. Columns are matched
//! by their header text, so columns can be reordered and extra columns added
//! by hand; other sheets and formatting are kept. Every run adds new rows, so
//! the same post appearing again records how its views grew.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use umya_spreadsheet::helper::coordinate::string_from_column_index;
use umya_spreadsheet::{Workbook, Worksheet, reader, writer};

use crate::viral::{self, Post};

pub const SHEET: &str = "Facebook viral posts";
pub const FILE_NAME: &str = "facebook_viral_posts.xlsx";

/// Column headers and widths, in the order used for a new sheet.
const COLUMNS: &[(&str, f64)] = &[
    ("Recorded at (UTC)", 18.0),
    ("Post title", 48.0),
    ("Page / uploader", 24.0),
    ("Views", 12.0),
    ("Reactions / likes", 16.0),
    ("Comments", 11.0),
    ("Shares", 10.0),
    ("Views per day", 14.0),
    ("Uploaded (UTC)", 18.0),
    ("Duration (s)", 12.0),
    ("Caption", 60.0),
    ("Post link", 50.0),
    ("Local file", 50.0),
    ("Found via", 30.0),
];

pub fn default_path(out_dir: &Path) -> PathBuf {
    viral::gallery_dir(out_dir).join(FILE_NAME)
}

pub fn is_facebook(p: &Post) -> bool {
    p.platform == "Facebook"
}

enum Value {
    Text(String),
    Number(f64),
    Link(String),
    Empty,
}

fn num(v: Option<u64>) -> Value {
    v.map_or(Value::Empty, |n| Value::Number(n as f64))
}

/// Views divided by days since upload (at least one day).
pub fn views_per_day(p: &Post, recorded_at: i64) -> Option<f64> {
    let views = p.views? as f64;
    let age_days = ((recorded_at - p.uploaded_at?) as f64 / 86_400.0).max(1.0);
    Some((views / age_days).round())
}

fn row_values(p: &Post, recorded_at: i64, gallery: &Path) -> Vec<Value> {
    let main_file = p
        .media
        .iter()
        .find(|m| m.kind != "image")
        .or(p.media.first())
        .map(|m| gallery.join(&m.path).display().to_string());
    let caption = p
        .description
        .as_deref()
        .map(|d| d.chars().take(32_000).collect::<String>());
    vec![
        Value::Text(viral::format_utc(recorded_at)),
        Value::Text(p.title.clone()),
        p.uploader.clone().map_or(Value::Empty, Value::Text),
        num(p.views),
        num(p.likes),
        num(p.comments),
        num(p.shares),
        views_per_day(p, recorded_at).map_or(Value::Empty, Value::Number),
        p.uploaded_at
            .map_or(Value::Empty, |t| Value::Text(viral::format_utc(t))),
        p.duration
            .map_or(Value::Empty, |d| Value::Number((d * 10.0).round() / 10.0)),
        caption.map_or(Value::Empty, Value::Text),
        Value::Link(p.url.clone()),
        main_file.map_or(Value::Empty, Value::Text),
        Value::Text(p.source.clone()),
    ]
}

/// Map each of our columns to a sheet column (1-based), adding headers that
/// are missing. Returns the column numbers and the first empty row.
fn prepare_sheet(ws: &mut Worksheet) -> (Vec<u32>, u32) {
    let (max_col, max_row) = ws.highest_column_and_row();
    let headers: Vec<String> = (1..=max_col)
        .map(|c| ws.value((c, 1)).trim().to_ascii_lowercase())
        .collect();
    let mut next_col = max_col;
    let mut cols = Vec::new();
    for (name, width) in COLUMNS {
        let found = headers
            .iter()
            .position(|h| h == &name.to_ascii_lowercase())
            .map(|i| i as u32 + 1);
        let col = found.unwrap_or_else(|| {
            next_col += 1;
            ws.cell_mut((next_col, 1)).set_value_string(*name);
            ws.style_mut((next_col, 1))
                .font_mut()
                .set_bold(true);
            ws.column_dimension_mut(&string_from_column_index(next_col))
                .set_width(*width);
            next_col
        });
        cols.push(col);
    }
    (cols, max_row.max(1) + 1)
}

fn open_or_create(path: &Path) -> Result<Workbook> {
    if path.exists() {
        return reader::xlsx::read(path)
            .map_err(|e| anyhow!("{e:?}"))
            .with_context(|| format!("opening {}", path.display()));
    }
    // new_file() includes the default styles Excel expects.
    let mut book = umya_spreadsheet::new_file();
    book.sheet_mut(0)
        .map_err(|e| anyhow!("{e:?}"))?
        .set_name(SHEET);
    Ok(book)
}

/// Append one row per Facebook post in `posts`. Returns how many rows were
/// added (0 means the file was not touched).
pub fn append(path: &Path, posts: &[Post], gallery: &Path, recorded_at: i64) -> Result<usize> {
    let posts: Vec<&Post> = posts.iter().filter(|p| is_facebook(p)).collect();
    if posts.is_empty() {
        return Ok(0);
    }
    let mut book = open_or_create(path)?;
    if book.sheet_by_name(SHEET).is_err() {
        book.new_sheet(SHEET)
            .map_err(|e| anyhow!("adding sheet: {e:?}"))?;
    }
    let ws = book
        .sheet_by_name_mut(SHEET)
        .map_err(|e| anyhow!("{e:?}"))?;
    let (cols, mut row) = prepare_sheet(ws);

    for p in &posts {
        for (value, &col) in row_values(p, recorded_at, gallery).into_iter().zip(&cols) {
            match value {
                Value::Text(t) => {
                    ws.cell_mut((col, row)).set_value_string(t);
                }
                Value::Number(n) => {
                    ws.cell_mut((col, row)).set_value_number(n);
                }
                Value::Link(url) => {
                    let cell = ws.cell_mut((col, row));
                    cell.set_value_string(url.clone());
                    cell.hyperlink_mut().set_url(url);
                }
                Value::Empty => {}
            }
        }
        row += 1;
    }

    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    // Write to a temporary file first so a crash never corrupts the workbook.
    let tmp = path.with_extension("tmp.xlsx");
    writer::xlsx::write(&book, &tmp)
        .map_err(|e| anyhow!("{e:?}"))
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("replacing {} (is it open in Excel?)", path.display()))?;
    Ok(posts.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::viral::Media;

    fn post(id: &str, platform: &str, views: u64) -> Post {
        Post {
            id: id.into(),
            title: format!("Title {id}"),
            url: format!("https://www.facebook.com/page/videos/{id}/"),
            platform: platform.into(),
            uploader: Some("Some Page".into()),
            views: Some(views),
            likes: None,
            comments: Some(12),
            shares: None,
            duration: Some(44.18),
            uploaded_at: Some(0),
            description: Some("Caption text".into()),
            source: "links".into(),
            fetched_at: 0,
            media: vec![Media {
                path: format!("{id}/v.mp4"),
                kind: "video".into(),
            }],
        }
    }

    #[test]
    fn views_per_day_uses_age() {
        let p = post("a", "Facebook", 1000);
        assert_eq!(views_per_day(&p, 10 * 86_400), Some(100.0));
        // Younger than a day counts as one day.
        assert_eq!(views_per_day(&p, 3_600), Some(1000.0));
    }

    #[test]
    fn appends_rows_and_keeps_user_columns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fb.xlsx");
        let g = dir.path();

        // First run creates the file; YouTube posts are ignored.
        let n = append(
            &path,
            &[post("1", "Facebook", 500), post("y", "YouTube", 9)],
            g,
            86_400,
        )
        .unwrap();
        assert_eq!(n, 1);

        // The user adds their own column and another sheet.
        let mut book = reader::xlsx::read(&path).unwrap();
        let ws = book.sheet_by_name_mut(SHEET).unwrap();
        let notes_col = COLUMNS.len() as u32 + 1;
        ws.cell_mut((notes_col, 1)).set_value_string("My notes");
        ws.cell_mut((notes_col, 2))
            .set_value_string("check this one");
        book.new_sheet("Other")
            .unwrap()
            .cell_mut((1, 1))
            .set_value_string("keep me");
        writer::xlsx::write(&book, &path).unwrap();

        // Second run appends below, without touching existing rows.
        append(
            &path,
            &[post("2", "Facebook", 700), post("1", "Facebook", 900)],
            g,
            2 * 86_400,
        )
        .unwrap();
        // Nothing to add: file untouched.
        assert_eq!(append(&path, &[post("y", "YouTube", 1)], g, 0).unwrap(), 0);

        let book = reader::xlsx::read(&path).unwrap();
        let ws = book.sheet_by_name(SHEET).unwrap();
        assert_eq!(ws.value((1, 1)), "Recorded at (UTC)");
        assert_eq!(ws.value((2, 2)), "Title 1");
        assert_eq!(ws.value((4, 2)), "500");
        assert_eq!(ws.value((notes_col, 2)), "check this one");
        assert_eq!(ws.value((2, 3)), "Title 2");
        assert_eq!(ws.value((2, 4)), "Title 1");
        assert_eq!(ws.value((4, 4)), "900");
        assert_eq!(ws.value((6, 4)), "12");
        assert_eq!(ws.value((9, 4)), "1970-01-01 00:00");
        assert_eq!(
            ws.value((12, 4)),
            "https://www.facebook.com/page/videos/1/"
        );
        assert_eq!(ws.value((2, 5)), "");
        assert_eq!(
            book.sheet_by_name("Other").unwrap().value((1, 1)),
            "keep me"
        );
    }

    #[test]
    fn matches_reordered_headers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mine.xlsx");
        let mut book = umya_spreadsheet::new_file();
        let ws = book.new_sheet(SHEET).unwrap();
        ws.cell_mut((1, 1)).set_value_string("Views");
        ws.cell_mut((2, 1)).set_value_string("post TITLE");
        writer::xlsx::write(&book, &path).unwrap();

        append(&path, &[post("1", "Facebook", 42)], dir.path(), 0).unwrap();
        let book = reader::xlsx::read(&path).unwrap();
        let ws = book.sheet_by_name(SHEET).unwrap();
        assert_eq!(ws.value((1, 2)), "42");
        assert_eq!(ws.value((2, 2)), "Title 1");
        // Missing columns are added after the existing ones.
        assert_eq!(ws.value((3, 1)), "Recorded at (UTC)");
    }
}

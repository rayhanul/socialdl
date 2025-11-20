//! Append viral posts to an Excel workbook.
//!
//! The workbook is opened (or created) and one row per post is added below
//! the last used row of that platform's sheet ("YouTube viral posts",
//! "Instagram viral posts", "Facebook viral posts", ...). Columns are matched
//! by their header text, so columns can be reordered and extra columns added
//! by hand; other sheets and formatting are kept. Every run adds new rows, so
//! the same post appearing again records how its views grew.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use umya_spreadsheet::helper::coordinate::string_from_column_index;
use umya_spreadsheet::{Workbook, Worksheet, reader, writer};

use crate::viral::{self, Post};

pub const FILE_NAME: &str = "viral_posts.xlsx";
/// Name used before YouTube and Instagram were added; still appended to if
/// it exists and the new file does not.
const LEGACY_FILE_NAME: &str = "facebook_viral_posts.xlsx";

/// Column headers and widths, in the order used for a new sheet.
const COLUMNS: &[(&str, f64)] = &[
    ("Recorded at (UTC)", 18.0),
    ("Post title", 48.0),
    ("Page / channel / account", 24.0),
    ("Views", 12.0),
    ("Reactions / likes", 16.0),
    ("Comments", 11.0),
    ("Shares", 10.0),
    ("Views per day", 14.0),
    ("Uploaded (UTC)", 18.0),
    ("Duration (s)", 12.0),
    ("Caption", 60.0),
    ("Post link", 50.0),
];

pub fn default_path(out_dir: &Path) -> PathBuf {
    let gallery = viral::gallery_dir(out_dir);
    let path = gallery.join(FILE_NAME);
    let legacy = gallery.join(LEGACY_FILE_NAME);
    if !path.exists() && legacy.exists() {
        return legacy;
    }
    path
}

/// Sheet for a platform, e.g. "YouTube viral posts". Characters Excel does
/// not allow in sheet names are replaced; names are at most 31 characters.
pub fn sheet_name(platform: &str) -> String {
    let clean: String = platform
        .chars()
        .map(|c| if "[]:*?/\\".contains(c) { '-' } else { c })
        .collect();
    let name = format!("{} viral posts", clean.trim());
    name.chars().take(31).collect()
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

fn row_values(p: &Post, recorded_at: i64) -> Vec<Value> {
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
    ]
}

/// Older sheets called this column "Page / uploader".
fn header_matches(header: &str, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    header == name || (name == "page / channel / account" && header == "page / uploader")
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
            .position(|h| header_matches(h, name))
            .map(|i| i as u32 + 1);
        let col = found.unwrap_or_else(|| {
            next_col += 1;
            ws.cell_mut((next_col, 1)).set_value_string(*name);
            ws.style_mut((next_col, 1)).font_mut().set_bold(true);
            ws.column_dimension_mut(&string_from_column_index(next_col))
                .set_width(*width);
            next_col
        });
        cols.push(col);
    }
    (cols, max_row.max(1) + 1)
}

/// Open the workbook, or start one whose first sheet is `first_sheet`.
fn open_or_create(path: &Path, first_sheet: &str) -> Result<Workbook> {
    if path.exists() {
        return reader::xlsx::read(path)
            .map_err(|e| anyhow!("{e:?}"))
            .with_context(|| format!("opening {}", path.display()));
    }
    // new_file() includes the default styles Excel expects.
    let mut book = umya_spreadsheet::new_file();
    book.sheet_mut(0)
        .map_err(|e| anyhow!("{e:?}"))?
        .set_name(first_sheet);
    Ok(book)
}

/// Append one row per post to its platform's sheet. Returns how many rows
/// were added (0 means the file was not touched).
pub fn append(path: &Path, posts: &[Post], recorded_at: i64) -> Result<usize> {
    if posts.is_empty() {
        return Ok(0);
    }
    // Group by sheet, keeping the order posts arrived in.
    let mut groups: Vec<(String, Vec<&Post>)> = Vec::new();
    for p in posts {
        let name = sheet_name(&p.platform);
        match groups.iter_mut().find(|(n, _)| *n == name) {
            Some((_, list)) => list.push(p),
            None => groups.push((name, vec![p])),
        }
    }

    let mut book = open_or_create(path, &groups[0].0)?;
    for (name, list) in &groups {
        if book.sheet_by_name(name).is_err() {
            book.new_sheet(name.as_str())
                .map_err(|e| anyhow!("adding sheet {name}: {e:?}"))?;
        }
        let ws = book.sheet_by_name_mut(name).map_err(|e| anyhow!("{e:?}"))?;
        write_rows(ws, list, recorded_at);
    }
    save(&book, path)?;
    Ok(posts.len())
}

fn write_rows(ws: &mut Worksheet, posts: &[&Post], recorded_at: i64) {
    let (cols, mut row) = prepare_sheet(ws);
    for p in posts {
        for (value, &col) in row_values(p, recorded_at).into_iter().zip(&cols) {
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
}

fn save(book: &Workbook, path: &Path) -> Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    // Write to a temporary file first so a crash never corrupts the workbook.
    let tmp = path.with_extension("tmp.xlsx");
    writer::xlsx::write(book, &tmp)
        .map_err(|e| anyhow!("{e:?}"))
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("replacing {} (is it open in Excel?)", path.display()))?;
    Ok(())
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

    const FB: &str = "Facebook viral posts";

    #[test]
    fn sheet_names_are_valid() {
        assert_eq!(sheet_name("YouTube"), "YouTube viral posts");
        assert_eq!(sheet_name("X/Twitter"), "X-Twitter viral posts");
        assert!(
            sheet_name("a very long platform name indeed")
                .chars()
                .count()
                <= 31
        );
    }

    #[test]
    fn appends_rows_per_platform_and_keeps_user_columns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("viral.xlsx");

        // First run creates the file with one sheet per platform.
        let n = append(
            &path,
            &[post("1", "Facebook", 500), post("y", "YouTube", 9)],
            86_400,
        )
        .unwrap();
        assert_eq!(n, 2);
        let book = reader::xlsx::read(&path).unwrap();
        let names: Vec<String> = book
            .sheet_collection()
            .iter()
            .map(|w| w.name().to_string())
            .collect();
        assert_eq!(names, [FB, "YouTube viral posts"]);

        // The user adds their own column and another sheet.
        let mut book = reader::xlsx::read(&path).unwrap();
        let ws = book.sheet_by_name_mut(FB).unwrap();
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
            &[
                post("2", "Facebook", 700),
                post("1", "Facebook", 900),
                post("i", "Instagram", 5),
            ],
            2 * 86_400,
        )
        .unwrap();
        // Nothing to add: file untouched.
        assert_eq!(append(&path, &[], 0).unwrap(), 0);

        let book = reader::xlsx::read(&path).unwrap();
        let ws = book.sheet_by_name(FB).unwrap();
        assert_eq!(ws.value((1, 1)), "Recorded at (UTC)");
        assert_eq!(ws.value((2, 2)), "Title 1");
        assert_eq!(ws.value((4, 2)), "500");
        assert_eq!(ws.value((notes_col, 2)), "check this one");
        assert_eq!(ws.value((2, 3)), "Title 2");
        assert_eq!(ws.value((2, 4)), "Title 1");
        assert_eq!(ws.value((4, 4)), "900");
        assert_eq!(ws.value((6, 4)), "12");
        assert_eq!(ws.value((9, 4)), "1970-01-01 00:00");
        assert_eq!(ws.value((12, 4)), "https://www.facebook.com/page/videos/1/");
        assert_eq!(ws.value((2, 5)), "");

        let yt = book.sheet_by_name("YouTube viral posts").unwrap();
        assert_eq!(yt.value((2, 2)), "Title y");
        assert_eq!(yt.value((2, 3)), "");
        let ig = book.sheet_by_name("Instagram viral posts").unwrap();
        assert_eq!(ig.value((2, 2)), "Title i");
        assert_eq!(
            book.sheet_by_name("Other").unwrap().value((1, 1)),
            "keep me"
        );
    }

    #[test]
    fn matches_reordered_and_old_headers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mine.xlsx");
        let mut book = umya_spreadsheet::new_file();
        let ws = book.new_sheet(FB).unwrap();
        ws.cell_mut((1, 1)).set_value_string("Views");
        ws.cell_mut((2, 1)).set_value_string("post TITLE");
        ws.cell_mut((3, 1)).set_value_string("Page / uploader");
        writer::xlsx::write(&book, &path).unwrap();

        append(&path, &[post("1", "Facebook", 42)], 0).unwrap();
        let book = reader::xlsx::read(&path).unwrap();
        let ws = book.sheet_by_name(FB).unwrap();
        assert_eq!(ws.value((1, 2)), "42");
        assert_eq!(ws.value((2, 2)), "Title 1");
        assert_eq!(ws.value((3, 2)), "Some Page");
        // Missing columns are added after the existing ones.
        assert_eq!(ws.value((4, 1)), "Recorded at (UTC)");
    }

    #[test]
    fn keeps_using_the_old_file_name() {
        let dir = tempfile::tempdir().unwrap();
        let gallery = viral::gallery_dir(dir.path());
        assert!(default_path(dir.path()).ends_with(FILE_NAME));
        std::fs::create_dir_all(&gallery).unwrap();
        std::fs::write(gallery.join(LEGACY_FILE_NAME), b"x").unwrap();
        assert!(default_path(dir.path()).ends_with(LEGACY_FILE_NAME));
    }
}

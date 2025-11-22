//! Write collected posts to an .xlsx workbook with derived metrics and a
//! comparison of top-performing posts against the rest.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;
use chrono::{DateTime, Datelike, Timelike, Utc};
use rust_xlsxwriter::{ExcelDateTime, Format, FormatAlign, Workbook, Worksheet};

use crate::report::Post;

/// Per-post metrics derived from the raw counts.
#[derive(Debug, Clone, Default)]
pub struct Derived {
    pub engagement: Option<u64>,
    pub engagement_rate: Option<f64>,
    pub like_rate: Option<f64>,
    pub comments_per_like: Option<f64>,
    pub age_days: Option<f64>,
    pub views_per_day: Option<f64>,
    pub title_chars: usize,
    pub title_words: usize,
    pub title_question: bool,
    pub title_number: bool,
    pub title_emoji: bool,
    pub title_caps_words: usize,
    pub hashtags: usize,
    pub weekday: Option<String>,
    pub hour_utc: Option<u32>,
    /// Main popularity measure: views, else reactions/score, else likes.
    pub reach: Option<u64>,
    /// Whether the post is in the top 25% of its platform by reach.
    pub top_quartile: bool,
}

fn ratio(a: Option<u64>, b: Option<u64>) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) if b > 0 => Some(a as f64 / b as f64),
        _ => None,
    }
}

fn is_emoji(c: char) -> bool {
    matches!(c as u32, 0x1F300..=0x1FAFF | 0x2600..=0x27BF | 0x1F000..=0x1F2FF)
}

pub fn derive(p: &Post, now: DateTime<Utc>) -> Derived {
    let parts = [p.likes.or(p.reactions), p.comments, p.shares];
    let engagement = parts
        .iter()
        .any(Option::is_some)
        .then(|| parts.iter().flatten().sum());
    let age_days = p
        .posted
        .map(|t| ((now - t).num_seconds() as f64 / 86400.0).max(1.0 / 24.0));
    let words: Vec<&str> = p.title.split_whitespace().collect();
    let text = format!("{} {}", p.title, p.description);
    let hashtags = p
        .tags
        .iter()
        .map(|t| t.trim_start_matches('#').to_lowercase())
        .chain(
            text.split_whitespace()
                .filter(|w| w.starts_with('#') && w.len() > 1)
                .map(|w| {
                    w.trim_start_matches('#')
                        .trim_end_matches(|c: char| !c.is_alphanumeric())
                        .to_lowercase()
                }),
        )
        .collect::<std::collections::HashSet<_>>()
        .len();
    Derived {
        engagement,
        engagement_rate: ratio(engagement, p.views),
        like_rate: ratio(p.likes, p.views),
        comments_per_like: ratio(p.comments, p.likes.or(p.reactions)),
        age_days,
        views_per_day: p.views.zip(age_days).map(|(v, d)| v as f64 / d),
        title_chars: p.title.chars().count(),
        title_words: words.len(),
        title_question: p.title.contains('?'),
        title_number: p.title.chars().any(|c| c.is_ascii_digit()),
        title_emoji: p.title.chars().any(is_emoji),
        title_caps_words: words
            .iter()
            .filter(|w| {
                let letters: Vec<char> = w.chars().filter(|c| c.is_alphabetic()).collect();
                letters.len() >= 2 && letters.iter().all(|c| c.is_uppercase())
            })
            .count(),
        hashtags,
        weekday: p.posted.map(|t| t.weekday().to_string()),
        hour_utc: p
            .posted
            .filter(|t| t.time().num_seconds_from_midnight() != 0)
            .map(|t| t.hour()),
        reach: p.views.or(p.reactions).or(p.likes),
        top_quartile: false,
    }
}

/// Derive metrics and flag the top 25% of each platform by reach.
pub fn analyze(posts: &[Post], now: DateTime<Utc>) -> Vec<Derived> {
    let mut d: Vec<Derived> = posts.iter().map(|p| derive(p, now)).collect();
    let mut by_platform: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, p) in posts.iter().enumerate() {
        if d[i].reach.is_some() {
            by_platform.entry(&p.platform).or_default().push(i);
        }
    }
    for idx in by_platform.values_mut() {
        idx.sort_by_key(|&i| std::cmp::Reverse(d[i].reach));
        let n = idx.len().div_ceil(4);
        for &i in idx.iter().take(n) {
            d[i].top_quartile = true;
        }
    }
    d
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    let m = v.len() / 2;
    Some(if v.len().is_multiple_of(2) {
        (v[m - 1] + v[m]) / 2.0
    } else {
        v[m]
    })
}

fn mean(v: &[f64]) -> Option<f64> {
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

fn opt_num(ws: &mut Worksheet, r: u32, c: u16, v: Option<f64>, f: &Format) -> Result<()> {
    if let Some(v) = v.filter(|v| v.is_finite()) {
        ws.write_number_with_format(r, c, v, f)?;
    }
    Ok(())
}

pub fn write(posts: &[Post], path: &Path) -> Result<()> {
    let now = Utc::now();
    let derived = analyze(posts, now);

    // Sort rows: platform, then reach descending.
    let mut order: Vec<usize> = (0..posts.len()).collect();
    order.sort_by(|&a, &b| {
        posts[a]
            .platform
            .cmp(&posts[b].platform)
            .then(derived[b].reach.cmp(&derived[a].reach))
    });

    let mut wb = Workbook::new();
    let header = Format::new()
        .set_bold()
        .set_background_color("#DDEBF7")
        .set_text_wrap()
        .set_align(FormatAlign::Top);
    let int = Format::new().set_num_format("#,##0");
    let pct = Format::new().set_num_format("0.00%");
    let dec = Format::new().set_num_format("0.00");
    let date = Format::new().set_num_format("yyyy-mm-dd hh:mm");
    let wrap = Format::new().set_text_wrap().set_align(FormatAlign::Top);

    // ---- Posts sheet ----
    let ws = wb.add_worksheet().set_name("Posts")?;
    let cols: &[(&str, f64)] = &[
        ("Platform", 11.0),
        ("Title", 50.0),
        ("Link", 30.0),
        ("Author", 20.0),
        ("Followers / subscribers", 13.0),
        ("Posted (UTC)", 16.0),
        ("Duration (s)", 9.0),
        ("Views", 13.0),
        ("Likes", 11.0),
        ("Comments", 11.0),
        ("Shares / reposts", 10.0),
        ("Reactions / score", 11.0),
        ("Upvote ratio", 9.0),
        ("Engagement", 12.0),
        ("Engagement rate", 10.0),
        ("Likes per view", 9.0),
        ("Comments per like", 9.0),
        ("Age (days)", 8.0),
        ("Views per day", 12.0),
        ("Top 25% on platform", 9.0),
        ("Title length", 8.0),
        ("Title words", 7.0),
        ("Question in title", 8.0),
        ("Number in title", 8.0),
        ("Emoji in title", 8.0),
        ("ALL-CAPS words", 8.0),
        ("Hashtags / tags", 8.0),
        ("Weekday", 10.0),
        ("Hour (UTC)", 7.0),
        ("Category", 14.0),
        ("Tags", 30.0),
        ("Top comments", 60.0),
        ("Description", 50.0),
        ("Source", 20.0),
    ];
    for (c, (name, w)) in cols.iter().enumerate() {
        ws.write_with_format(0, c as u16, *name, &header)?;
        ws.set_column_width(c as u16, *w)?;
    }
    ws.set_row_height(0, 45)?;
    let yes = |b: bool| if b { "yes" } else { "no" };
    for (row, &i) in order.iter().enumerate() {
        let (p, d) = (&posts[i], &derived[i]);
        let r = row as u32 + 1;
        let n = |x: Option<u64>| x.map(|v| v as f64);
        ws.write(r, 0, &p.platform)?;
        ws.write_with_format(r, 1, &p.title, &wrap)?;
        if p.url.starts_with("http") {
            ws.write_url(r, 2, p.url.as_str())?;
        } else {
            ws.write(r, 2, &p.url)?;
        }
        ws.write(r, 3, &p.author)?;
        opt_num(ws, r, 4, n(p.followers), &int)?;
        if let Some(t) = p.posted
            && let Ok(dt) = ExcelDateTime::from_timestamp(t.timestamp())
        {
            ws.write_datetime_with_format(r, 5, &dt, &date)?;
        }
        opt_num(ws, r, 6, p.duration_s, &int)?;
        opt_num(ws, r, 7, n(p.views), &int)?;
        opt_num(ws, r, 8, n(p.likes), &int)?;
        opt_num(ws, r, 9, n(p.comments), &int)?;
        opt_num(ws, r, 10, n(p.shares), &int)?;
        opt_num(ws, r, 11, n(p.reactions), &int)?;
        opt_num(ws, r, 12, p.upvote_ratio, &pct)?;
        opt_num(ws, r, 13, n(d.engagement), &int)?;
        opt_num(ws, r, 14, d.engagement_rate, &pct)?;
        opt_num(ws, r, 15, d.like_rate, &pct)?;
        opt_num(ws, r, 16, d.comments_per_like, &dec)?;
        opt_num(ws, r, 17, d.age_days, &dec)?;
        opt_num(ws, r, 18, d.views_per_day, &int)?;
        ws.write(r, 19, yes(d.top_quartile))?;
        ws.write(r, 20, d.title_chars as f64)?;
        ws.write(r, 21, d.title_words as f64)?;
        ws.write(r, 22, yes(d.title_question))?;
        ws.write(r, 23, yes(d.title_number))?;
        ws.write(r, 24, yes(d.title_emoji))?;
        ws.write(r, 25, d.title_caps_words as f64)?;
        ws.write(r, 26, d.hashtags as f64)?;
        if let Some(w) = &d.weekday {
            ws.write(r, 27, w)?;
        }
        if let Some(h) = d.hour_utc {
            ws.write(r, 28, h as f64)?;
        }
        ws.write(r, 29, &p.category)?;
        ws.write_with_format(r, 30, p.tags.join(", "), &wrap)?;
        let comments: Vec<String> = p.top_comments.iter().map(|c| format!("• {c}")).collect();
        ws.write_with_format(r, 31, clip(&comments.join("\n"), 2000), &wrap)?;
        ws.write_with_format(r, 32, clip(&p.description, 1000), &wrap)?;
        ws.write(r, 33, &p.source)?;
    }
    ws.set_freeze_panes(1, 2)?;
    if !posts.is_empty() {
        ws.autofilter(0, 0, posts.len() as u32, cols.len() as u16 - 1)?;
    }

    // ---- Insights sheet ----
    let ws = wb.add_worksheet().set_name("Insights")?;
    let bold = Format::new().set_bold();
    let title = Format::new().set_bold().set_font_size(13);
    ws.set_column_width(0, 34)?;
    for c in 1..8 {
        ws.set_column_width(c, 15)?;
    }
    let mut r = 0u32;

    ws.write_with_format(r, 0, "By platform (medians)", &title)?;
    r += 1;
    for (c, h) in [
        "Platform",
        "Posts",
        "Views",
        "Likes",
        "Comments",
        "Shares",
        "Engagement rate",
        "Views per day",
    ]
    .iter()
    .enumerate()
    {
        ws.write_with_format(r, c as u16, *h, &header)?;
    }
    r += 1;
    let mut platforms: Vec<&str> = posts.iter().map(|p| p.platform.as_str()).collect();
    platforms.sort();
    platforms.dedup();
    for plat in &platforms {
        let idx: Vec<usize> = (0..posts.len())
            .filter(|&i| posts[i].platform == *plat)
            .collect();
        let med =
            |f: &dyn Fn(usize) -> Option<f64>| median(idx.iter().filter_map(|&i| f(i)).collect());
        let n = |x: Option<u64>| x.map(|v| v as f64);
        ws.write(r, 0, *plat)?;
        ws.write(r, 1, idx.len() as f64)?;
        opt_num(ws, r, 2, med(&|i| n(posts[i].views)), &int)?;
        opt_num(ws, r, 3, med(&|i| n(posts[i].likes)), &int)?;
        opt_num(ws, r, 4, med(&|i| n(posts[i].comments)), &int)?;
        opt_num(ws, r, 5, med(&|i| n(posts[i].shares)), &int)?;
        opt_num(ws, r, 6, med(&|i| derived[i].engagement_rate), &pct)?;
        opt_num(ws, r, 7, med(&|i| derived[i].views_per_day), &int)?;
        r += 1;
    }

    r += 1;
    ws.write_with_format(
        r,
        0,
        "Top 25% (per platform, by reach) vs. the rest",
        &title,
    )?;
    r += 1;
    for (c, h) in ["Feature", "Top 25%", "Rest", "Difference"]
        .iter()
        .enumerate()
    {
        ws.write_with_format(r, c as u16, *h, &header)?;
    }
    r += 1;
    let (top, rest): (Vec<usize>, Vec<usize>) = (0..posts.len())
        .filter(|&i| derived[i].reach.is_some())
        .partition(|&i| derived[i].top_quartile);
    let b = |x: bool| if x { 1.0 } else { 0.0 };
    type Feat<'a> = (&'a str, Box<dyn Fn(usize) -> Option<f64> + 'a>, bool);
    let feats: Vec<Feat> = vec![
        (
            "Engagement rate",
            Box::new(|i| derived[i].engagement_rate),
            true,
        ),
        ("Likes per view", Box::new(|i| derived[i].like_rate), true),
        (
            "Comments per like",
            Box::new(|i| derived[i].comments_per_like),
            false,
        ),
        ("Duration (s)", Box::new(|i| posts[i].duration_s), false),
        (
            "Title length (chars)",
            Box::new(|i| Some(derived[i].title_chars as f64)),
            false,
        ),
        (
            "Title words",
            Box::new(|i| Some(derived[i].title_words as f64)),
            false,
        ),
        (
            "Question in title",
            Box::new(|i| Some(b(derived[i].title_question))),
            true,
        ),
        (
            "Number in title",
            Box::new(|i| Some(b(derived[i].title_number))),
            true,
        ),
        (
            "Emoji in title",
            Box::new(|i| Some(b(derived[i].title_emoji))),
            true,
        ),
        (
            "ALL-CAPS words in title",
            Box::new(|i| Some(derived[i].title_caps_words as f64)),
            false,
        ),
        (
            "Hashtags / tags",
            Box::new(|i| Some(derived[i].hashtags as f64)),
            false,
        ),
        (
            "Posted on weekend",
            Box::new(|i| {
                derived[i]
                    .weekday
                    .as_deref()
                    .map(|w| b(w == "Sat" || w == "Sun"))
            }),
            true,
        ),
        (
            "Author followers",
            Box::new(|i| posts[i].followers.map(|v| v as f64)),
            false,
        ),
    ];
    for (name, f, is_pct) in &feats {
        let a = mean(&top.iter().filter_map(|&i| f(i)).collect::<Vec<_>>());
        let z = mean(&rest.iter().filter_map(|&i| f(i)).collect::<Vec<_>>());
        let fmt = if *is_pct { &pct } else { &dec };
        ws.write(r, 0, *name)?;
        opt_num(ws, r, 1, a, fmt)?;
        opt_num(ws, r, 2, z, fmt)?;
        opt_num(ws, r, 3, a.zip(z).map(|(a, z)| a - z), fmt)?;
        r += 1;
    }
    ws.write(r, 0, "(averages; percentages are the share of posts)")?;
    r += 2;

    // Weekday and hour distribution among top posts.
    ws.write_with_format(r, 0, "When top-25% posts were published (UTC)", &title)?;
    r += 1;
    ws.write_with_format(r, 0, "Weekday", &header)?;
    ws.write_with_format(r, 1, "Top 25%", &header)?;
    ws.write_with_format(r, 2, "Rest", &header)?;
    r += 1;
    for wd in ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"] {
        let count = |s: &[usize]| {
            s.iter()
                .filter(|&&i| derived[i].weekday.as_deref() == Some(wd))
                .count()
        };
        ws.write(r, 0, wd)?;
        ws.write(r, 1, count(&top) as f64)?;
        ws.write(r, 2, count(&rest) as f64)?;
        r += 1;
    }
    r += 1;

    ws.write_with_format(
        r,
        0,
        "Most common tags / title words in top-25% posts",
        &title,
    )?;
    r += 1;
    for (c, h) in ["Word or tag", "Top 25% posts", "Rest posts", "Lift"]
        .iter()
        .enumerate()
    {
        ws.write_with_format(r, c as u16, *h, &header)?;
    }
    r += 1;
    for (word, t, o) in top_terms(posts, &top, &rest, 30) {
        ws.write(r, 0, &word)?;
        ws.write(r, 1, t as f64)?;
        ws.write(r, 2, o as f64)?;
        let lift =
            (t as f64 / top.len().max(1) as f64) / ((o as f64 + 1.0) / (rest.len() as f64 + 1.0));
        ws.write_number_with_format(r, 3, lift, &dec)?;
        r += 1;
    }

    // ---- Definitions sheet ----
    let ws = wb.add_worksheet().set_name("Definitions")?;
    ws.set_column_width(0, 24)?;
    ws.set_column_width(1, 100)?;
    let defs = [
        (
            "Reach",
            "Views if the platform reports them, otherwise reactions/score, otherwise likes.",
        ),
        (
            "Top 25% on platform",
            "Post is in the top quarter of its platform in this file, ranked by reach.",
        ),
        (
            "Engagement",
            "Likes (or reactions/score when likes are missing) + comments + shares.",
        ),
        ("Engagement rate", "Engagement ÷ views."),
        ("Likes per view", "Likes ÷ views."),
        ("Comments per like", "Comments ÷ likes (or score)."),
        (
            "Views per day",
            "Views ÷ days since posting, as of when this file was generated.",
        ),
        (
            "Reactions / score",
            "Reddit: score (upvotes − downvotes). Other platforms: total reactions when exposed.",
        ),
        (
            "Shares / reposts",
            "YouTube/TikTok/etc: repost count when exposed. Reddit: number of crossposts.",
        ),
        ("Hour (UTC)", "Blank when the platform only gives a date."),
        (
            "Lift",
            "How much more often a word appears in top posts than in the rest (1 = same).",
        ),
        (
            "Blank cells",
            "The platform did not expose that metric for the post.",
        ),
        ("Generated", &now.format("%Y-%m-%d %H:%M UTC").to_string()),
    ];
    ws.write_with_format(0, 0, "Column", &bold)?;
    ws.write_with_format(0, 1, "Meaning", &bold)?;
    for (i, (k, v)) in defs.iter().enumerate() {
        ws.write_with_format(i as u32 + 1, 0, *k, &bold)?;
        ws.write_with_format(i as u32 + 1, 1, *v, &wrap)?;
    }

    wb.save(path)?;
    Ok(())
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect::<String>() + "…"
    }
}

const STOPWORDS: &[&str] = &[
    "the", "a", "an", "and", "or", "of", "to", "in", "on", "for", "is", "are", "with", "this",
    "that", "it", "my", "i", "you", "your", "at", "by", "from", "be", "was", "as", "we", "he",
    "she", "they", "his", "her", "its", "so", "but", "not", "what", "how", "when", "just", "me",
];

/// Terms (tags and title words) counted once per post, most frequent in `top` first.
pub fn top_terms(
    posts: &[Post],
    top: &[usize],
    rest: &[usize],
    n: usize,
) -> Vec<(String, usize, usize)> {
    let terms = |i: usize| -> std::collections::HashSet<String> {
        let p = &posts[i];
        p.tags
            .iter()
            .map(|t| t.to_lowercase())
            .chain(
                p.title
                    .split(|c: char| !c.is_alphanumeric() && c != '#')
                    .map(|w| w.trim_start_matches('#').to_lowercase()),
            )
            .filter(|w| w.chars().count() >= 3 && !STOPWORDS.contains(&w.as_str()))
            .collect()
    };
    let count = |set: &[usize]| {
        let mut m: HashMap<String, usize> = HashMap::new();
        for &i in set {
            for t in terms(i) {
                *m.entry(t).or_default() += 1;
            }
        }
        m
    };
    let (t, o) = (count(top), count(rest));
    let mut v: Vec<(String, usize, usize)> = t
        .into_iter()
        .filter(|(_, c)| *c >= 2 || top.len() < 4)
        .map(|(w, c)| {
            let other = o.get(&w).copied().unwrap_or(0);
            (w, c, other)
        })
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.2.cmp(&b.2)).then(a.0.cmp(&b.0)));
    v.truncate(n);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(platform: &str, title: &str, views: u64, likes: u64) -> Post {
        Post {
            platform: platform.into(),
            title: title.into(),
            url: "https://example.com".into(),
            views: Some(views),
            likes: Some(likes),
            comments: Some(likes / 10),
            posted: DateTime::from_timestamp(1_700_000_000, 0),
            ..Default::default()
        }
    }

    #[test]
    fn derives_rates_and_title_features() {
        let p = post("YouTube", "WOW 10 cats?! 🔥", 1000, 100);
        let d = derive(
            &p,
            DateTime::from_timestamp(1_700_000_000 + 86400 * 2, 0).unwrap(),
        );
        assert_eq!(d.engagement, Some(110));
        assert!((d.engagement_rate.unwrap() - 0.11).abs() < 1e-9);
        assert!((d.views_per_day.unwrap() - 500.0).abs() < 1e-9);
        assert!(d.title_question && d.title_number && d.title_emoji);
        assert_eq!(d.title_caps_words, 1);

        let mut tagged = post("Instagram", "so cute #Dogs #cats", 1, 1);
        tagged.tags = vec!["#dogs".into()];
        assert_eq!(
            derive(&tagged, Utc::now()).hashtags,
            2,
            "same tag counted once"
        );
    }

    #[test]
    fn top_quartile_is_per_platform() {
        let posts = vec![
            post("YouTube", "a", 1_000_000, 1),
            post("YouTube", "b", 10, 1),
            post("YouTube", "c", 20, 1),
            post("YouTube", "d", 30, 1),
            post("Reddit", "e", 5, 1),
        ];
        let d = analyze(&posts, Utc::now());
        let flags: Vec<bool> = d.iter().map(|x| x.top_quartile).collect();
        assert_eq!(flags, vec![true, false, false, false, true]);
    }

    #[test]
    fn writes_workbook() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.xlsx");
        let posts = vec![
            post("YouTube", "Funny cats", 100, 10),
            post("YouTube", "Funny dogs", 5, 1),
        ];
        write(&posts, &path).unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() > 1000);
    }

    #[test]
    fn writes_empty_workbook() {
        let dir = tempfile::tempdir().unwrap();
        write(&[], &dir.path().join("e.xlsx")).unwrap();
    }
}

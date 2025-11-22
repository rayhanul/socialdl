//! Find the most-viewed ("viral") posts for searches, feeds or pasted links,
//! download them, and record them in a gallery manifest that `socialdl serve`
//! displays.
//!
//! Listings come from yt-dlp (YouTube, TikTok, Facebook video links, ...) or
//! gallery-dl (Instagram profiles, reels and hashtags; Facebook photos).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::backend::{self, Backend, Options};
use crate::native;
use crate::platform::Platform;

/// Sub-directory of the output directory that holds the gallery.
pub const GALLERY_DIR: &str = "viral";
const MANIFEST: &str = "gallery.json";

/// Browsers yt-dlp and gallery-dl can read login cookies from.
pub const BROWSERS: &[&str] = &[
    "firefox", "chrome", "chromium", "brave", "edge", "opera", "vivaldi", "safari",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Period {
    Hour,
    Today,
    Week,
    Month,
    Year,
    All,
}

impl Period {
    /// YouTube search filter: "sort by view count" + upload date + type video.
    fn youtube_sp(self) -> &'static str {
        match self {
            Self::Hour => "CAMSBAgBEAE=",
            Self::Today => "CAMSBAgCEAE=",
            Self::Week => "CAMSBAgDEAE=",
            Self::Month => "CAMSBAgEEAE=",
            Self::Year => "CAMSBAgFEAE=",
            Self::All => "CAMSAhAB",
        }
    }

    fn seconds(self) -> Option<i64> {
        const DAY: i64 = 86_400;
        match self {
            Self::Hour => Some(3_600),
            Self::Today => Some(DAY),
            Self::Week => Some(7 * DAY),
            Self::Month => Some(30 * DAY),
            Self::Year => Some(365 * DAY),
            Self::All => None,
        }
    }
}

/// What to search and how many posts to keep.
#[derive(Debug, Clone)]
pub struct ViralOpts {
    /// `yt:<terms>`, `ig:<user>`, `ig:<user>/reels`, `ig:#<tag>`, or URLs
    /// (feeds or single posts).
    pub sources: Vec<String>,
    pub period: Period,
    /// How many posts to download.
    pub limit: usize,
    /// How many listing entries to inspect per source before ranking.
    pub scan: usize,
    /// Minimum views (or likes, where views are not reported).
    pub min_views: u64,
    /// Skip videos longer than this many seconds (0 = no limit).
    pub max_duration: u64,
    /// Browser to borrow login cookies from (Instagram, Facebook).
    pub cookies_from_browser: Option<String>,
    /// Workbook that posts are appended to (None = no Excel).
    pub excel: Option<PathBuf>,
    pub dry_run: bool,
    pub extra_args: Vec<String>,
}

/// Which tool lists a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lister {
    YtDlp,
    GalleryDl,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub url: Url,
    pub lister: Lister,
    /// Apply `--period` to post dates (feeds without a server-side filter).
    pub filter_by_date: bool,
}

/// A post found in a listing, before it is downloaded.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub id: String,
    pub title: String,
    pub url: Url,
    pub uploader: Option<String>,
    pub views: Option<u64>,
    pub likes: Option<u64>,
    pub comments: Option<u64>,
    pub shares: Option<u64>,
    pub duration: Option<f64>,
    /// Upload time, Unix seconds.
    pub timestamp: Option<i64>,
    /// Full caption or description.
    pub description: Option<String>,
    /// Direct media URLs (gallery-dl listings). Empty: download with yt-dlp.
    pub files: Vec<Url>,
    pub source: String,
}

impl Candidate {
    /// Popularity used for ranking: views, else likes.
    pub fn score(&self) -> Option<u64> {
        self.views.or(self.likes)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Media {
    /// Path relative to the gallery directory, `/`-separated.
    pub path: String,
    /// `video`, `image` or `audio`.
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Post {
    pub id: String,
    pub title: String,
    pub url: String,
    pub platform: String,
    pub uploader: Option<String>,
    pub views: Option<u64>,
    #[serde(default)]
    pub likes: Option<u64>,
    #[serde(default)]
    pub comments: Option<u64>,
    #[serde(default)]
    pub shares: Option<u64>,
    pub duration: Option<f64>,
    /// Upload time, Unix seconds.
    #[serde(default)]
    pub uploaded_at: Option<i64>,
    #[serde(default)]
    pub description: Option<String>,
    /// The search, feed or link this post was found through.
    pub source: String,
    /// Unix seconds.
    pub fetched_at: u64,
    pub media: Vec<Media>,
}

pub fn gallery_dir(out_dir: &Path) -> PathBuf {
    out_dir.join(GALLERY_DIR)
}

/// Check a `--cookies-from-browser` value: a known browser, optionally
/// followed by `:<profile>`.
pub fn validate_browser(b: &str) -> Result<()> {
    let (name, profile) = b.split_once(':').unwrap_or((b, ""));
    let profile_ok = profile
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || " ._-".contains(c));
    if !BROWSERS.contains(&name) || !profile_ok {
        bail!(
            "unsupported browser `{b}` (use one of: {})",
            BROWSERS.join(", ")
        );
    }
    Ok(())
}

/// Split text typed into the gallery page: several whitespace-separated
/// links become several sources; anything else (e.g. `yt:funny cats`) is one.
pub fn split_sources(text: &str) -> Vec<String> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let looks_like_link = |t: &&str| t.contains("://") || t.starts_with("www.");
    if tokens.len() > 1 && tokens.iter().all(looks_like_link) {
        tokens.into_iter().map(String::from).collect()
    } else {
        let t = text.trim();
        if t.is_empty() {
            vec![]
        } else {
            vec![t.to_string()]
        }
    }
}

fn is_ig_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
}

/// Work out the URL to list for a source spec and which tool lists it.
pub fn resolve_source(source: &str, period: Period) -> Result<Resolved> {
    let source = source.trim();
    if let Some(q) = source
        .strip_prefix("yt:")
        .or_else(|| source.strip_prefix("youtube:"))
    {
        let q = q.trim();
        if q.is_empty() {
            bail!("empty YouTube search (use e.g. `yt:funny cats`)");
        }
        let mut u = Url::parse("https://www.youtube.com/results").unwrap();
        u.query_pairs_mut()
            .append_pair("search_query", q)
            .append_pair("sp", period.youtube_sp());
        return Ok(Resolved {
            url: u,
            lister: Lister::YtDlp,
            filter_by_date: false,
        });
    }
    if let Some(rest) = source
        .strip_prefix("ig:")
        .or_else(|| source.strip_prefix("instagram:"))
    {
        let rest = rest.trim().trim_start_matches('@');
        let url = if let Some(tag) = rest.strip_prefix('#') {
            if !is_ig_name(tag) || tag.contains('.') {
                bail!("invalid Instagram hashtag `#{tag}`");
            }
            format!("https://www.instagram.com/explore/tags/{tag}/")
        } else {
            let (user, tab) = rest.split_once('/').unwrap_or((rest, "posts"));
            if !is_ig_name(user) {
                bail!("invalid Instagram username `{user}` (use e.g. `ig:natgeo`)");
            }
            let tab = match tab.trim_matches('/') {
                "" | "posts" => "posts",
                "reels" => "reels",
                other => bail!("unknown Instagram tab `{other}` (use posts or reels)"),
            };
            format!("https://www.instagram.com/{user}/{tab}/")
        };
        return Ok(Resolved {
            url: Url::parse(&url)?,
            lister: Lister::GalleryDl,
            filter_by_date: true,
        });
    }
    if source.starts_with('-') {
        bail!("invalid source `{source}`");
    }
    let s = if source.contains("://") {
        source.to_string()
    } else {
        format!("https://{source}")
    };
    let url = Url::parse(&s).with_context(|| format!("invalid source: {source}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        bail!("source must be an http(s) URL");
    }
    let (lister, filter_by_date) = match Platform::detect(&url) {
        Platform::Instagram => {
            let single = ["/p/", "/reel/", "/reels/", "/tv/"]
                .iter()
                .any(|p| url.path().starts_with(p));
            (Lister::GalleryDl, !single)
        }
        _ => (Lister::YtDlp, false),
    };
    Ok(Resolved {
        url,
        lister,
        filter_by_date,
    })
}

/// Keep only characters that are safe in a directory name.
fn safe_id(s: &str) -> String {
    let id: String = s
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(80)
        .collect();
    if id.is_empty() { "post".into() } else { id }
}

fn http_url(s: &str) -> Option<Url> {
    Url::parse(s)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
}

/// First line of a caption, shortened for use as a title.
fn caption_title(s: &str) -> Option<String> {
    let line = s.lines().map(str::trim).find(|l| !l.is_empty())?;
    let mut t: String = line.chars().take(140).collect();
    if line.chars().count() > 140 {
        t.push('…');
    }
    Some(t)
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Format Unix seconds as `YYYY-MM-DD HH:MM` (UTC).
pub fn format_utc(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    // Inverse of days_from_civil (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        secs / 3_600,
        secs % 3_600 / 60
    )
}

/// Parse gallery-dl's `YYYY-MM-DD HH:MM:SS` (UTC) into Unix seconds.
fn parse_date(s: &str) -> Option<i64> {
    let (date, time) = s
        .trim()
        .split_once([' ', 'T'])
        .unwrap_or((s.trim(), "0:0:0"));
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time
        .trim_end_matches('Z')
        .split(':')
        .map(|p| p.parse::<i64>().ok());
    let (h, min, sec) = (
        t.next().flatten().unwrap_or(0),
        t.next().flatten().unwrap_or(0),
        t.next().flatten().unwrap_or(0),
    );
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) {
        return None;
    }
    Some(days_from_civil(y, m, day) * 86_400 + h * 3_600 + min * 60 + sec)
}

/// Parse `yt-dlp --flat-playlist -J` output into candidates.
pub fn parse_ytdlp(json: &Value, source: &str) -> Vec<Candidate> {
    let entries: Vec<&Value> = match json.get("entries").and_then(Value::as_array) {
        Some(e) => e.iter().collect(),
        None => vec![json],
    };
    entries
        .into_iter()
        .filter(|e| e.get("_type").and_then(Value::as_str) != Some("playlist"))
        // Live and upcoming streams never finish downloading.
        .filter(|e| {
            !matches!(
                e.get("live_status").and_then(Value::as_str),
                Some("is_live" | "is_upcoming")
            )
        })
        .filter_map(|e| {
            let s = |k: &str| e.get(k).and_then(Value::as_str).map(String::from);
            let url = s("webpage_url")
                .or_else(|| s("url"))
                .and_then(|u| http_url(&u))?;
            let raw_id = s("id")?;
            let prefix = s("ie_key")
                .or_else(|| s("extractor_key"))
                .unwrap_or_else(|| Platform::detect(&url).name().into());
            let title = s("title")
                .filter(|t| !t.trim().is_empty())
                .or_else(|| s("description").and_then(|d| caption_title(&d)))
                .unwrap_or_else(|| raw_id.clone());
            Some(Candidate {
                id: safe_id(&format!("{}-{raw_id}", prefix.to_ascii_lowercase())),
                title,
                uploader: s("channel").or_else(|| s("uploader")),
                views: e.get("view_count").and_then(Value::as_u64),
                likes: e.get("like_count").and_then(Value::as_u64),
                comments: e.get("comment_count").and_then(Value::as_u64),
                shares: e.get("repost_count").and_then(Value::as_u64),
                duration: e.get("duration").and_then(Value::as_f64),
                timestamp: e.get("timestamp").and_then(Value::as_i64),
                description: s("description").filter(|d| !d.trim().is_empty()),
                files: vec![],
                source: source.into(),
                url,
            })
        })
        .collect()
}

/// Parse `gallery-dl -j` output (a list of messages) into candidates,
/// grouping files by post. Returns the candidates and any error messages.
pub fn parse_gallery_dl(
    json: &Value,
    source: &str,
    source_url: &Url,
) -> (Vec<Candidate>, Vec<String>) {
    let mut posts: Vec<(String, Candidate)> = Vec::new();
    let mut errors = Vec::new();
    for msg in json.as_array().into_iter().flatten() {
        let Some(m) = msg.as_array() else { continue };
        match m.first().and_then(Value::as_i64) {
            Some(-1) => {
                let e = m.get(1);
                let text = e
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error");
                errors.push(text.to_string());
            }
            Some(3) => {
                let (Some(file_url), Some(kw)) = (m.get(1).and_then(Value::as_str), m.get(2))
                else {
                    continue;
                };
                let s = |k: &str| kw.get(k).and_then(Value::as_str).map(String::from);
                let n = |k: &str| kw.get(k).and_then(Value::as_u64);

                // Videos: use the direct URL (gallery-dl may hand out `ytdl:` links).
                let video = s("video_url").and_then(|u| http_url(&u));
                let mut files: Vec<Url> = Vec::new();
                match &video {
                    Some(v) => {
                        files.push(v.clone());
                        if let Some(poster) = s("display_url").and_then(|u| http_url(&u)) {
                            files.push(poster);
                        }
                    }
                    None => files.extend(http_url(file_url)),
                }
                if files.is_empty() {
                    continue;
                }

                let post_url = s("post_url").and_then(|u| http_url(&u));
                let key = post_url
                    .as_ref()
                    .map(Url::to_string)
                    .or_else(|| s("post_shortcode"))
                    .or_else(|| kw.get("post_id").map(|v| v.to_string()))
                    .unwrap_or_else(|| source_url.to_string());

                if let Some((_, c)) = posts.iter_mut().find(|(k, _)| *k == key) {
                    for f in files {
                        if !c.files.contains(&f) {
                            c.files.push(f);
                        }
                    }
                    continue;
                }

                let category = s("category").unwrap_or_else(|| "post".into());
                let raw_id = s("post_shortcode")
                    .or_else(|| {
                        kw.get("post_id")
                            .map(|v| v.to_string().trim_matches('"').to_string())
                    })
                    .or_else(|| {
                        kw.get("id")
                            .map(|v| v.to_string().trim_matches('"').to_string())
                    })
                    .unwrap_or_else(|| key.clone());
                let uploader = s("username").or_else(|| s("fullname")).or_else(|| {
                    kw.get("user")
                        .and_then(|u| u.get("name"))
                        .and_then(Value::as_str)
                        .map(String::from)
                });
                let title = s("description")
                    .and_then(|d| caption_title(&d))
                    .or_else(|| s("title").filter(|t| !t.trim().is_empty()))
                    .or_else(|| s("caption").and_then(|d| caption_title(&d)))
                    .unwrap_or_else(|| match &uploader {
                        Some(u) => format!("Post by {u}"),
                        None => "Untitled post".into(),
                    });
                let candidate = Candidate {
                    id: safe_id(&format!("{category}-{raw_id}")),
                    title,
                    url: post_url.unwrap_or_else(|| source_url.clone()),
                    uploader,
                    views: n("video_view_count")
                        .or_else(|| n("play_count"))
                        .or_else(|| n("view_count")),
                    likes: n("likes")
                        .or_else(|| n("like_count"))
                        .or_else(|| n("reactions")),
                    comments: n("comments").or_else(|| n("comment_count")),
                    shares: n("shares").or_else(|| n("share_count")),
                    duration: kw.get("video_duration").and_then(Value::as_f64),
                    timestamp: s("post_date")
                        .or_else(|| s("date"))
                        .and_then(|d| parse_date(&d)),
                    description: s("description")
                        .or_else(|| s("caption"))
                        .filter(|d| !d.trim().is_empty()),
                    files,
                    source: source.into(),
                };
                posts.push((key, candidate));
            }
            _ => {}
        }
    }
    (posts.into_iter().map(|(_, c)| c).collect(), errors)
}

fn cookie_args(opts: &ViralOpts) -> Vec<String> {
    match &opts.cookies_from_browser {
        Some(b) => vec!["--cookies-from-browser".into(), b.clone()],
        None => vec![],
    }
}

fn list_ytdlp(url: &Url, source: &str, opts: &ViralOpts) -> Result<Vec<Candidate>> {
    let out = Command::new("yt-dlp")
        .args(["--no-update", "--no-warnings", "--flat-playlist", "-J"])
        .arg("--playlist-end")
        .arg(opts.scan.max(opts.limit).to_string())
        .args(cookie_args(opts))
        .arg("--")
        .arg(url.as_str())
        .output()
        .context("failed to start yt-dlp (install it: pipx install yt-dlp)")?;
    if !out.status.success() {
        bail!(
            "yt-dlp could not list {url}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let json: Value = serde_json::from_slice(&out.stdout).context("parsing yt-dlp output")?;
    Ok(parse_ytdlp(&json, source))
}

fn list_gallery_dl(url: &Url, source: &str, opts: &ViralOpts) -> Result<Vec<Candidate>> {
    if !Backend::GalleryDl.is_available() {
        bail!("gallery-dl is required for {url} (install it: pipx install gallery-dl)");
    }
    let out = Command::new("gallery-dl")
        .arg("-j")
        .arg("-o")
        .arg(format!("max-posts={}", opts.scan.max(opts.limit)))
        .args(cookie_args(opts))
        .arg("--")
        .arg(url.as_str())
        .output()
        .context("failed to start gallery-dl")?;
    let json: Value = serde_json::from_slice(&out.stdout).with_context(|| {
        format!(
            "gallery-dl could not list {url}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )
    })?;
    let (found, errors) = parse_gallery_dl(&json, source, url);
    if found.is_empty() && !errors.is_empty() {
        let msg = errors.join("; ");
        let needs_login = msg.to_ascii_lowercase().contains("login");
        if needs_login && opts.cookies_from_browser.is_none() {
            bail!(
                "{msg}\n  This site needs you to be logged in. Log in with your browser, then add \
                 `--cookies-from-browser firefox` (or chrome, brave, ...)."
            );
        }
        bail!("gallery-dl could not list {url}: {msg}");
    }
    Ok(found)
}

/// List one source, applying the date filter where the site has none.
fn list_source(source: &str, opts: &ViralOpts, log: &dyn Fn(&str)) -> Result<Vec<Candidate>> {
    let r = resolve_source(source, opts.period)?;
    log(&format!("Listing {}", r.url));
    let mut found = match r.lister {
        Lister::GalleryDl => list_gallery_dl(&r.url, source, opts)?,
        Lister::YtDlp => match list_ytdlp(&r.url, source, opts) {
            // Facebook photo posts: yt-dlp only handles videos.
            Err(e)
                if Platform::detect(&r.url) == Platform::Facebook
                    && Backend::GalleryDl.is_available() =>
            {
                log("  yt-dlp could not read it, trying gallery-dl");
                list_gallery_dl(&r.url, source, opts).map_err(|e2| e.context(e2))?
            }
            other => other?,
        },
    };
    if r.filter_by_date
        && let Some(window) = opts.period.seconds()
    {
        let cutoff = now() as i64 - window;
        found.retain(|c| c.timestamp.is_none_or(|t| t >= cutoff));
    }
    Ok(found)
}

/// Filter by duration and popularity, sort most popular first, keep `limit`.
pub fn rank(mut c: Vec<Candidate>, opts: &ViralOpts) -> Vec<Candidate> {
    c.retain(|p| {
        let short_enough =
            opts.max_duration == 0 || p.duration.is_none_or(|d| d <= opts.max_duration as f64);
        short_enough && p.score().unwrap_or(0) >= opts.min_views
    });
    c.sort_by_key(|p| std::cmp::Reverse(p.score()));
    c.truncate(opts.limit);
    c
}

fn media_kind(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "webm" | "mkv" | "mov" | "m4v" => Some("video"),
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "avif" | "heic" => Some("image"),
        "mp3" | "m4a" | "opus" | "ogg" | "wav" => Some("audio"),
        _ => None,
    }
}

/// All media files under `dir`, relative to `root`, videos first.
fn collect_media(dir: &Path, root: &Path) -> Vec<Media> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Some(kind) = media_kind(&p) {
                let rel = p.strip_prefix(root).unwrap_or(&p);
                let path = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push(Media {
                    path,
                    kind: kind.into(),
                });
            }
        }
    }
    let order = |k: &str| match k {
        "video" => 0,
        "audio" => 1,
        _ => 2,
    };
    out.sort_by(|a, b| {
        order(&a.kind)
            .cmp(&order(&b.kind))
            .then(a.path.cmp(&b.path))
    });
    out
}

fn has_ffmpeg() -> bool {
    Command::new("ffmpeg").arg("-version").output().is_ok()
}

/// yt-dlp arguments that give a browser-playable file plus a thumbnail.
fn download_args(opts: &ViralOpts) -> Vec<String> {
    let format = if has_ffmpeg() {
        "bv*[height<=720][ext=mp4]+ba[ext=m4a]/b[height<=720][ext=mp4]/b[ext=mp4]/b"
    } else {
        "b[height<=720][ext=mp4]/b[ext=mp4]/b"
    };
    let mut args: Vec<String> = [
        "-f",
        format,
        "--write-thumbnail",
        // Upload date, likes and comments, which search listings leave out.
        "--write-info-json",
        "--match-filter",
        "!is_live",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    if has_ffmpeg() {
        args.extend(
            [
                "--merge-output-format",
                "mp4",
                "--convert-thumbnails",
                "jpg",
            ]
            .map(String::from),
        );
    }
    args.extend(cookie_args(opts));
    args.extend(opts.extra_args.iter().cloned());
    args
}

pub fn load_manifest(gallery: &Path) -> Vec<Post> {
    fs::read(gallery.join(MANIFEST))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Insert or replace posts by id and write the manifest atomically.
fn save_manifest(gallery: &Path, new: Vec<Post>) -> Result<()> {
    let mut posts = load_manifest(gallery);
    for p in new {
        posts.retain(|old| old.id != p.id);
        posts.push(p);
    }
    posts.sort_by_key(|p| std::cmp::Reverse(p.fetched_at));
    fs::create_dir_all(gallery)?;
    let tmp = gallery.join(format!("{MANIFEST}.tmp"));
    fs::write(&tmp, serde_json::to_vec_pretty(&posts)?)?;
    fs::rename(&tmp, gallery.join(MANIFEST))?;
    Ok(())
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn compact(v: u64) -> String {
    match v {
        v if v >= 1_000_000_000 => format!("{:.1}B", v as f64 / 1e9),
        v if v >= 1_000_000 => format!("{:.1}M", v as f64 / 1e6),
        v if v >= 1_000 => format!("{:.1}K", v as f64 / 1e3),
        v => v.to_string(),
    }
}

pub fn format_score(c: &Candidate) -> String {
    match (c.views, c.likes) {
        (Some(v), _) => format!("{} views", compact(v)),
        (None, Some(l)) => format!("{} likes", compact(l)),
        _ => "? views".into(),
    }
}

/// The `*.info.json` yt-dlp wrote somewhere under `dir`, if any.
fn read_info_json(dir: &Path) -> Option<Value> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).ok()?.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.to_string_lossy().ends_with(".info.json") {
                return fs::read(&p)
                    .ok()
                    .and_then(|b| serde_json::from_slice(&b).ok());
            }
        }
    }
    None
}

/// Fill in details from yt-dlp's full metadata. Counts are taken from it
/// when present (they are at least as fresh as the listing's).
fn enrich(c: &mut Candidate, info: &Value) {
    let n = |k: &str| info.get(k).and_then(Value::as_u64);
    let s = |k: &str| {
        info.get(k)
            .and_then(Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .map(String::from)
    };
    c.views = n("view_count").or(c.views);
    c.likes = n("like_count").or(c.likes);
    c.comments = n("comment_count").or(c.comments);
    c.shares = n("repost_count").or(c.shares);
    c.duration = c
        .duration
        .or_else(|| info.get("duration").and_then(Value::as_f64));
    c.timestamp = c
        .timestamp
        .or_else(|| info.get("timestamp").and_then(Value::as_i64))
        .or_else(|| {
            // upload_date is YYYYMMDD.
            let d = s("upload_date")?;
            (d.len() == 8).then(|| parse_date(&format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..])))?
        });
    c.description = c.description.take().or_else(|| s("description"));
    c.uploader = c
        .uploader
        .take()
        .or_else(|| s("channel"))
        .or_else(|| s("uploader"));
}

/// Download a candidate into `dir`: direct files natively, otherwise yt-dlp.
fn download(c: &Candidate, dir: &Path, args: &[String], dry_run: bool) -> Result<()> {
    if c.files.is_empty() {
        let dl = Options {
            out_dir: dir,
            audio_only: false,
            playlist: false,
            dry_run,
            browser: None,
            dates: Default::default(),
            extra_args: args,
        };
        return backend::run(Backend::YtDlp, &c.url, &dl);
    }
    for f in &c.files {
        if dry_run {
            println!("  [dry-run] native download of {f}");
            continue;
        }
        native::download(f, dir).with_context(|| format!("downloading {f}"))?;
    }
    Ok(())
}

/// Find, download and record viral posts. `log` receives progress lines.
/// Returns how many posts were saved to the gallery.
pub fn run(opts: &ViralOpts, out_dir: &Path, log: &dyn Fn(&str)) -> Result<usize> {
    if let Some(b) = &opts.cookies_from_browser {
        validate_browser(b)?;
    }
    if opts.sources.is_empty() {
        bail!("no sources given");
    }
    let needs_ytdlp = opts
        .sources
        .iter()
        .any(|s| resolve_source(s, opts.period).is_ok_and(|r| r.lister == Lister::YtDlp));
    if needs_ytdlp && !Backend::YtDlp.is_available() {
        bail!("yt-dlp is required (install it: pipx install yt-dlp)");
    }

    let mut found: Vec<Candidate> = Vec::new();
    let mut errors = Vec::new();
    for source in &opts.sources {
        match list_source(source, opts, log) {
            Ok(list) => {
                if list.is_empty() {
                    log("  no posts found (deleted, private, or needs --cookies-from-browser)");
                }
                for c in list {
                    if !found.iter().any(|f| f.id == c.id) {
                        found.push(c);
                    }
                }
            }
            Err(e) => {
                // A lone source's error is reported once, by the caller.
                if opts.sources.len() > 1 {
                    log(&format!("  failed: {e:#}"));
                }
                errors.push(format!("{source}: {e:#}"));
            }
        }
    }
    if found.is_empty() && !errors.is_empty() {
        bail!("{}", errors.join("\n"));
    }

    let total = found.len();
    if total == 0 {
        bail!(
            "none of the sources returned any posts. They may be deleted or private, or the \
             site may need you to be logged in: try --cookies-from-browser firefox (or chrome, ...)"
        );
    }
    let picks = rank(found, opts);
    log(&format!(
        "Found {total} posts, downloading the top {}",
        picks.len()
    ));
    if picks.is_empty() {
        bail!(
            "no posts matched (try a longer --period, a lower --min-views or a higher --max-duration)"
        );
    }

    let gallery = gallery_dir(out_dir);
    let args = download_args(opts);
    let mut saved_posts: Vec<Post> = Vec::new();
    for (i, c) in picks.iter().enumerate() {
        let mut c = c.clone();
        log(&format!(
            "[{}/{}] {} ({})",
            i + 1,
            picks.len(),
            c.title,
            format_score(&c)
        ));
        let dir = gallery.join(&c.id);
        let mut media = collect_media(&dir, &gallery);
        // yt-dlp may leave only a thumbnail behind after a failed run.
        let complete = if c.files.is_empty() {
            media.iter().any(|m| m.kind != "image")
        } else {
            !media.is_empty()
        };
        if complete {
            log("  already downloaded");
        } else {
            if let Err(e) = download(&c, &dir, &args, opts.dry_run) {
                log(&format!("  failed: {e:#}"));
                continue;
            }
            media = collect_media(&dir, &gallery);
        }
        if opts.dry_run {
            continue;
        }
        if media.is_empty() {
            log("  no media files were saved");
            continue;
        }
        if let Some(info) = read_info_json(&dir) {
            enrich(&mut c, &info);
        }
        let post = Post {
            id: c.id.clone(),
            title: c.title.clone(),
            url: c.url.to_string(),
            platform: Platform::detect(&c.url).name().into(),
            uploader: c.uploader.clone(),
            views: c.views,
            likes: c.likes,
            comments: c.comments,
            shares: c.shares,
            duration: c.duration,
            uploaded_at: c.timestamp,
            description: c.description.clone(),
            source: c.source.clone(),
            fetched_at: now(),
            media,
        };
        // Save as we go, so an interrupted run keeps what it finished.
        save_manifest(&gallery, vec![post.clone()])?;
        saved_posts.push(post);
    }
    let saved = saved_posts.len();

    if let Some(path) = &opts.excel
        && !opts.dry_run
    {
        match crate::excel::append(path, &saved_posts, now() as i64) {
            Ok(0) => {}
            Ok(n) => log(&format!(
                "Added {n} post{} to {}",
                if n == 1 { "" } else { "s" },
                path.display()
            )),
            // The downloads succeeded; don't fail the run over the spreadsheet.
            Err(e) => log(&format!("  could not update the Excel file: {e:#}")),
        }
    }

    if !opts.dry_run {
        log(&format!(
            "Saved {saved} post{} to {}",
            if saved == 1 { "" } else { "s" },
            gallery.join(MANIFEST).display()
        ));
    }
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn opts() -> ViralOpts {
        ViralOpts {
            sources: vec!["yt:x".into()],
            period: Period::Week,
            limit: 2,
            scan: 10,
            min_views: 100,
            max_duration: 600,
            cookies_from_browser: None,
            excel: None,
            dry_run: true,
            extra_args: vec![],
        }
    }

    #[test]
    fn youtube_search_source() {
        let r = resolve_source("yt:funny cats", Period::Today).unwrap();
        assert_eq!(r.lister, Lister::YtDlp);
        assert_eq!(r.url.host_str(), Some("www.youtube.com"));
        assert!(r.url.as_str().contains("search_query=funny+cats"));
        assert!(r.url.as_str().contains("sp=CAMSBAgCEAE%3D"));
        assert!(resolve_source("yt:  ", Period::Today).is_err());
        assert!(resolve_source("--exec=rm", Period::Today).is_err());
        assert!(resolve_source("file:///etc/passwd", Period::Today).is_err());
        assert_eq!(
            resolve_source("tiktok.com/@user", Period::All)
                .unwrap()
                .url
                .as_str(),
            "https://tiktok.com/@user"
        );
    }

    #[test]
    fn instagram_and_facebook_sources() {
        let r = resolve_source("ig:natgeo", Period::Week).unwrap();
        assert_eq!(r.url.as_str(), "https://www.instagram.com/natgeo/posts/");
        assert_eq!(r.lister, Lister::GalleryDl);
        assert!(r.filter_by_date);
        assert_eq!(
            resolve_source("ig:@nat.geo/reels", Period::Week)
                .unwrap()
                .url
                .as_str(),
            "https://www.instagram.com/nat.geo/reels/"
        );
        assert_eq!(
            resolve_source("ig:#sunset", Period::Week)
                .unwrap()
                .url
                .as_str(),
            "https://www.instagram.com/explore/tags/sunset/"
        );
        assert!(resolve_source("ig:../etc", Period::Week).is_err());
        assert!(resolve_source("ig:..", Period::Week).is_err());
        assert!(resolve_source("ig:user/stories", Period::Week).is_err());
        assert!(resolve_source("ig:#a.b", Period::Week).is_err());

        let post = resolve_source("https://www.instagram.com/p/ABC123/", Period::Week).unwrap();
        assert_eq!(post.lister, Lister::GalleryDl);
        assert!(!post.filter_by_date);

        let fb = resolve_source("https://www.facebook.com/watch/?v=123", Period::Week).unwrap();
        assert_eq!(fb.lister, Lister::YtDlp);
        assert!(!fb.filter_by_date);
    }

    #[test]
    fn splits_pasted_links() {
        assert_eq!(split_sources("  yt:funny cats "), ["yt:funny cats"]);
        assert_eq!(
            split_sources(
                "https://fb.watch/a\nhttps://www.facebook.com/reel/1 www.instagram.com/p/x"
            ),
            [
                "https://fb.watch/a",
                "https://www.facebook.com/reel/1",
                "www.instagram.com/p/x"
            ]
        );
        assert!(split_sources("   ").is_empty());
    }

    #[test]
    fn browsers_are_validated() {
        assert!(validate_browser("firefox").is_ok());
        assert!(validate_browser("chrome:Profile 1").is_ok());
        assert!(validate_browser("netscape").is_err());
        assert!(validate_browser("firefox:../../x;rm").is_err());
    }

    #[test]
    fn parses_dates() {
        assert_eq!(parse_date("1970-01-01 00:00:00"), Some(0));
        assert_eq!(parse_date("2025-11-19 12:30:00"), Some(1_763_555_400));
        assert_eq!(parse_date("2024-02-29"), Some(1_709_164_800));
        assert_eq!(parse_date("not a date"), None);
        assert_eq!(format_utc(0), "1970-01-01 00:00");
        assert_eq!(format_utc(1_763_555_400), "2025-11-19 12:30");
        assert_eq!(format_utc(1_709_164_800), "2024-02-29 00:00");
    }

    #[test]
    fn parses_and_ranks_ytdlp_listing() {
        let j = json!({"entries": [
            {"id": "a", "title": "A", "url": "https://www.youtube.com/watch?v=a", "ie_key": "Youtube", "view_count": 500, "duration": 30.0},
            {"id": "b", "title": "B", "url": "https://www.youtube.com/watch?v=b", "ie_key": "Youtube", "view_count": 9000, "duration": 4000.0},
            {"id": "c", "title": "C", "url": "https://www.youtube.com/watch?v=c", "ie_key": "Youtube", "view_count": 2000},
            {"id": "d", "title": "D", "url": "https://www.youtube.com/watch?v=d", "view_count": 50},
            {"id": "e/../x", "url": "https://www.youtube.com/watch?v=e", "view_count": 1000},
            {"_type": "playlist", "id": "p", "url": "https://www.youtube.com/playlist?list=p"},
            {"id": "l", "url": "https://www.youtube.com/watch?v=l", "live_status": "is_live"},
            {"id": "f", "url": "javascript:alert(1)"}
        ]});
        let c = parse_ytdlp(&j, "yt:x");
        assert_eq!(c.len(), 5);
        assert_eq!(c[0].id, "youtube-a");
        assert!(c.iter().all(|p| !p.id.contains('/') && !p.id.contains('.')));

        let top = rank(c, &opts());
        let ids: Vec<_> = top.iter().map(|p| p.id.as_str()).collect();
        // b is too long, d has too few views; e (1000) loses to c (2000).
        assert_eq!(ids, ["youtube-c", "youtube-ex"]);
    }

    #[test]
    fn parses_gallery_dl_instagram_listing() {
        let src = Url::parse("https://www.instagram.com/natgeo/posts/").unwrap();
        let file = |url: &str, code: &str, likes: u64, video: Option<&str>| {
            json!([3, url, {
                "category": "instagram",
                "post_shortcode": code,
                "post_url": format!("https://www.instagram.com/p/{code}/"),
                "likes": likes,
                "username": "natgeo",
                "description": "Sunrise over the dunes\n#travel",
                "post_date": "2025-11-18 10:00:00",
                "display_url": format!("https://cdn.example/{code}.jpg"),
                "video_url": video,
            }])
        };
        let j = json!([
            [2, {"category": "instagram"}],
            file("https://cdn.example/A1.jpg", "A1", 300, None),
            file("https://cdn.example/A2.jpg", "A1", 300, None),
            file("ytdl:https://www.instagram.com/p/B1/1.mp4", "B1", 9000, Some("https://cdn.example/B1.mp4")),
            [6, "https://www.instagram.com/other/", {}],
        ]);
        let (c, errors) = parse_gallery_dl(&j, "ig:natgeo", &src);
        assert!(errors.is_empty());
        assert_eq!(c.len(), 2);
        let a = &c[0];
        assert_eq!(a.id, "instagram-A1");
        assert_eq!(a.title, "Sunrise over the dunes");
        assert_eq!(a.url.as_str(), "https://www.instagram.com/p/A1/");
        assert_eq!(a.likes, Some(300));
        assert_eq!(a.files.len(), 2);
        assert_eq!(a.timestamp, parse_date("2025-11-18 10:00:00"));
        let b = &c[1];
        assert_eq!(
            b.files.iter().map(Url::as_str).collect::<Vec<_>>(),
            ["https://cdn.example/B1.mp4", "https://cdn.example/B1.jpg"]
        );
        assert_eq!(format_score(b), "9.0K likes");

        let top = rank(
            c,
            &ViralOpts {
                min_views: 0,
                ..opts()
            },
        );
        assert_eq!(top[0].id, "instagram-B1");

        let err =
            json!([[-1, {"error": "AbortExtraction", "message": "HTTP redirect to login page"}]]);
        let (c, errors) = parse_gallery_dl(&err, "ig:natgeo", &src);
        assert!(c.is_empty());
        assert_eq!(errors, ["HTTP redirect to login page"]);
    }

    #[test]
    fn enriches_from_info_json() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("youtube/chan");
        fs::create_dir_all(&sub).unwrap();
        fs::write(
            sub.join("v [a].info.json"),
            r#"{"view_count": 2500, "like_count": 300, "comment_count": 40,
                "upload_date": "20251118", "description": "Full text", "channel": "Chan"}"#,
        )
        .unwrap();
        let j = json!({"id": "a", "title": "A", "url": "https://www.youtube.com/watch?v=a", "view_count": 2000});
        let mut c = parse_ytdlp(&j, "yt:x").remove(0);
        enrich(&mut c, &read_info_json(dir.path()).unwrap());
        assert_eq!(c.views, Some(2500));
        assert_eq!(c.likes, Some(300));
        assert_eq!(c.comments, Some(40));
        assert_eq!(c.timestamp, parse_date("2025-11-18"));
        assert_eq!(c.description.as_deref(), Some("Full text"));
        assert_eq!(c.uploader.as_deref(), Some("Chan"));
    }

    #[test]
    fn collects_media_and_merges_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let g = dir.path();
        let post_dir = g.join("youtube-a/youtube/chan");
        fs::create_dir_all(&post_dir).unwrap();
        fs::write(post_dir.join("t.jpg"), b"x").unwrap();
        fs::write(post_dir.join("v.mp4"), b"x").unwrap();
        fs::write(post_dir.join("v.mp4.part"), b"x").unwrap();
        let media = collect_media(&g.join("youtube-a"), g);
        assert_eq!(
            media,
            [
                Media {
                    path: "youtube-a/youtube/chan/v.mp4".into(),
                    kind: "video".into()
                },
                Media {
                    path: "youtube-a/youtube/chan/t.jpg".into(),
                    kind: "image".into()
                },
            ]
        );

        let post = |id: &str, views| Post {
            id: id.into(),
            title: id.into(),
            url: "https://x".into(),
            platform: "YouTube".into(),
            uploader: None,
            views: Some(views),
            likes: None,
            comments: None,
            shares: None,
            duration: None,
            uploaded_at: None,
            description: None,
            source: "yt:x".into(),
            fetched_at: 1,
            media: vec![],
        };
        save_manifest(g, vec![post("a", 1), post("b", 2)]).unwrap();
        save_manifest(g, vec![post("a", 10)]).unwrap();
        let m = load_manifest(g);
        assert_eq!(m.len(), 2);
        assert_eq!(m.iter().find(|p| p.id == "a").unwrap().views, Some(10));
    }

    #[test]
    fn old_manifests_without_likes_still_load() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join(MANIFEST),
            r#"[{"id":"a","title":"t","url":"https://x","platform":"YouTube","uploader":null,
                "views":5,"duration":null,"source":"yt:x","fetched_at":1,"media":[]}]"#,
        )
        .unwrap();
        assert_eq!(load_manifest(dir.path())[0].likes, None);
    }
}

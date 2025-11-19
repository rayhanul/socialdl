//! Find the most-viewed ("viral") posts for a search or a feed, download them,
//! and record them in a gallery manifest that `socialdl serve` displays.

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
use crate::platform::Platform;

/// Sub-directory of the output directory that holds the gallery.
pub const GALLERY_DIR: &str = "viral";
const MANIFEST: &str = "gallery.json";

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
}

/// What to search and how many posts to keep.
#[derive(Debug, Clone)]
pub struct ViralOpts {
    /// `yt:<search terms>` or a channel / playlist / hashtag / profile URL.
    pub source: String,
    pub period: Period,
    /// How many posts to download.
    pub limit: usize,
    /// How many listing entries to inspect before ranking.
    pub scan: usize,
    pub min_views: u64,
    /// Skip videos longer than this many seconds (0 = no limit).
    pub max_duration: u64,
    pub dry_run: bool,
    pub extra_args: Vec<String>,
}

/// A post found in a listing, before it is downloaded.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub id: String,
    pub title: String,
    pub url: Url,
    pub uploader: Option<String>,
    pub views: Option<u64>,
    pub duration: Option<f64>,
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
    pub duration: Option<f64>,
    /// The search or feed this post was found through.
    pub source: String,
    /// Unix seconds.
    pub fetched_at: u64,
    pub media: Vec<Media>,
}

pub fn gallery_dir(out_dir: &Path) -> PathBuf {
    out_dir.join(GALLERY_DIR)
}

/// Turn a source spec into the URL that yt-dlp lists.
pub fn source_url(source: &str, period: Period) -> Result<Url> {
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
        return Ok(u);
    }
    if source.starts_with('-') {
        bail!("invalid source `{source}`");
    }
    let s = if source.contains("://") {
        source.to_string()
    } else {
        format!("https://{source}")
    };
    let u = Url::parse(&s).with_context(|| format!("invalid source: {source}"))?;
    if !matches!(u.scheme(), "http" | "https") {
        bail!("source must be an http(s) URL");
    }
    Ok(u)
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

/// Parse `yt-dlp --flat-playlist -J` output into candidates.
pub fn parse_listing(json: &Value) -> Vec<Candidate> {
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
                .and_then(|u| Url::parse(&u).ok())
                .filter(|u| matches!(u.scheme(), "http" | "https"))?;
            let raw_id = s("id")?;
            let prefix = s("ie_key")
                .or_else(|| s("extractor_key"))
                .unwrap_or_else(|| Platform::detect(&url).name().into());
            Some(Candidate {
                id: safe_id(&format!("{}-{raw_id}", prefix.to_ascii_lowercase())),
                title: s("title").unwrap_or_else(|| raw_id.clone()),
                uploader: s("channel").or_else(|| s("uploader")),
                views: e.get("view_count").and_then(Value::as_u64),
                duration: e.get("duration").and_then(Value::as_f64),
                url,
            })
        })
        .collect()
}

/// Filter by duration and views, sort by views (most first), keep `limit`.
pub fn rank(mut c: Vec<Candidate>, opts: &ViralOpts) -> Vec<Candidate> {
    c.retain(|p| {
        let short_enough =
            opts.max_duration == 0 || p.duration.is_none_or(|d| d <= opts.max_duration as f64);
        short_enough && p.views.unwrap_or(0) >= opts.min_views
    });
    c.sort_by_key(|p| std::cmp::Reverse(p.views));
    c.truncate(opts.limit);
    c
}

fn list(url: &Url, scan: usize) -> Result<Vec<Candidate>> {
    let out = Command::new("yt-dlp")
        .args(["--no-update", "--no-warnings", "--flat-playlist", "-J"])
        .arg("--playlist-end")
        .arg(scan.to_string())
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
    Ok(parse_listing(&json))
}

fn media_kind(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "webm" | "mkv" | "mov" | "m4v" => Some("video"),
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "avif" => Some("image"),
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
fn download_args(extra: &[String]) -> Vec<String> {
    let format = if has_ffmpeg() {
        "bv*[height<=720][ext=mp4]+ba[ext=m4a]/b[height<=720][ext=mp4]/b[ext=mp4]/b"
    } else {
        "b[height<=720][ext=mp4]/b[ext=mp4]/b"
    };
    let mut args: Vec<String> = [
        "-f",
        format,
        "--write-thumbnail",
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
    args.extend(extra.iter().cloned());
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

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn format_views(v: Option<u64>) -> String {
    match v {
        None => "? views".into(),
        Some(v) if v >= 1_000_000_000 => format!("{:.1}B views", v as f64 / 1e9),
        Some(v) if v >= 1_000_000 => format!("{:.1}M views", v as f64 / 1e6),
        Some(v) if v >= 1_000 => format!("{:.1}K views", v as f64 / 1e3),
        Some(v) => format!("{v} views"),
    }
}

/// Find, download and record viral posts. `log` receives progress lines.
/// Returns how many posts were saved to the gallery.
pub fn run(opts: &ViralOpts, out_dir: &Path, log: &dyn Fn(&str)) -> Result<usize> {
    if !Backend::YtDlp.is_available() {
        bail!("yt-dlp is required for `viral` (install it: pipx install yt-dlp)");
    }
    let url = source_url(&opts.source, opts.period)?;
    log(&format!("Listing {url}"));
    let found = list(&url, opts.scan.max(opts.limit))?;
    let total = found.len();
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
    let args = download_args(&opts.extra_args);
    let mut saved = 0;
    for (i, c) in picks.iter().enumerate() {
        log(&format!(
            "[{}/{}] {} ({})",
            i + 1,
            picks.len(),
            c.title,
            format_views(c.views)
        ));
        let dir = gallery.join(&c.id);
        let mut media = collect_media(&dir, &gallery);
        if media.iter().any(|m| m.kind != "image") {
            log("  already downloaded");
        } else {
            let dl = Options {
                out_dir: &dir,
                audio_only: false,
                playlist: false,
                dry_run: opts.dry_run,
                extra_args: &args,
            };
            if let Err(e) = backend::run(Backend::YtDlp, &c.url, &dl) {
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
        let post = Post {
            id: c.id.clone(),
            title: c.title.clone(),
            url: c.url.to_string(),
            platform: Platform::detect(&c.url).name().into(),
            uploader: c.uploader.clone(),
            views: c.views,
            duration: c.duration,
            source: opts.source.clone(),
            fetched_at: now(),
            media,
        };
        // Save as we go, so an interrupted run keeps what it finished.
        save_manifest(&gallery, vec![post])?;
        saved += 1;
    }

    if !opts.dry_run {
        log(&format!(
            "Saved {saved} posts to {}",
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
            source: "yt:x".into(),
            period: Period::Week,
            limit: 2,
            scan: 10,
            min_views: 100,
            max_duration: 600,
            dry_run: true,
            extra_args: vec![],
        }
    }

    #[test]
    fn youtube_search_source() {
        let u = source_url("yt:funny cats", Period::Today).unwrap();
        assert_eq!(u.host_str(), Some("www.youtube.com"));
        assert!(u.as_str().contains("search_query=funny+cats"));
        assert!(u.as_str().contains("sp=CAMSBAgCEAE%3D"));
        assert!(source_url("yt:  ", Period::Today).is_err());
        assert!(source_url("--exec=rm", Period::Today).is_err());
        assert!(source_url("file:///etc/passwd", Period::Today).is_err());
        assert_eq!(
            source_url("tiktok.com/@user", Period::All)
                .unwrap()
                .as_str(),
            "https://tiktok.com/@user"
        );
    }

    #[test]
    fn parses_and_ranks_listing() {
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
        let c = parse_listing(&j);
        assert_eq!(c.len(), 5);
        assert_eq!(c[0].id, "youtube-a");
        assert!(c.iter().all(|p| !p.id.contains('/') && !p.id.contains('.')));

        let top = rank(c, &opts());
        let ids: Vec<_> = top.iter().map(|p| p.id.as_str()).collect();
        // b is too long, d has too few views; e (1000) loses to c (2000).
        assert_eq!(ids, ["youtube-c", "youtube-ex"]);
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
            duration: None,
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
    fn formats_views() {
        assert_eq!(format_views(Some(1_234_567)), "1.2M views");
        assert_eq!(format_views(Some(999)), "999 views");
        assert_eq!(format_views(None), "? views");
    }
}

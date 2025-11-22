//! Collect engagement metadata (views, likes, comments, shares, ...) for
//! posts without downloading media. Uses yt-dlp for most platforms and the
//! official Reddit API for subreddit listings.

use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value;
use url::Url;

use crate::backend::Backend;
use crate::dates::DateRange;
use crate::platform::Platform;

const USER_AGENT: &str = concat!("socialdl/", env!("CARGO_PKG_VERSION"));

/// One post with its engagement numbers. Missing values stay `None`
/// (platforms expose different metrics).
#[derive(Debug, Clone, Default)]
pub struct Post {
    pub platform: String,
    pub source: String,
    pub title: String,
    pub url: String,
    pub author: String,
    pub followers: Option<u64>,
    pub posted: Option<DateTime<Utc>>,
    pub duration_s: Option<f64>,
    pub views: Option<u64>,
    pub likes: Option<u64>,
    pub comments: Option<u64>,
    pub shares: Option<u64>,
    /// Reddit score, or a platform's total reaction count.
    pub reactions: Option<u64>,
    pub upvote_ratio: Option<f64>,
    pub category: String,
    pub tags: Vec<String>,
    pub description: String,
    pub top_comments: Vec<String>,
}

/// YouTube search ordering (applied by YouTube itself).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum SearchSort {
    Views,
    Relevance,
    Date,
}

#[derive(Debug, Clone)]
pub struct Request<'a> {
    pub urls: &'a [Url],
    pub searches: &'a [String],
    pub sort: SearchSort,
    pub subreddits: &'a [String],
    pub reddit_time: &'a str,
    pub limit: usize,
    pub top_comments: usize,
    /// Browser to borrow login cookies from (yt-dlp / gallery-dl).
    pub browser: Option<&'a str>,
    /// Only keep posts published in this window.
    pub dates: DateRange,
    /// How many recent posts per source to look through when filtering by date.
    pub scan: usize,
    pub extra_args: &'a [String],
}

impl Request<'_> {
    /// Posts to request from each source: more when a date filter will
    /// throw some away.
    fn fetch_count(&self) -> usize {
        if self.dates.is_set() {
            self.scan.max(self.limit)
        } else {
            self.limit
        }
    }
}

pub fn collect(req: &Request) -> Result<Vec<Post>> {
    let mut posts = Vec::new();
    let reddit = RedditClient::from_env();

    let mut ytdlp_sources: Vec<(String, String)> = Vec::new();
    for q in req.searches {
        ytdlp_sources.push((youtube_search_url(q, req.sort), format!("search: {q}")));
    }
    for url in req.urls {
        if Platform::detect(url) == Platform::Reddit
            && let (Some(client), Some(id)) = (&reddit, reddit_post_id(url))
        {
            eprintln!("→ Reddit API: {url}");
            match client.post(&id, req.top_comments) {
                Ok(p) => posts.push(p),
                Err(e) => eprintln!("  ✗ {e:#}"),
            }
            continue;
        }
        ytdlp_sources.push((url.to_string(), url.to_string()));
    }

    for (src, label) in &ytdlp_sources {
        eprintln!("→ {label}");
        match source_metadata(src, label, req) {
            Ok(found) => {
                eprintln!("  ✓ {} post(s)", found.len());
                posts.extend(found);
            }
            Err(e) => eprintln!("  ✗ {e:#}"),
        }
    }

    if !req.subreddits.is_empty() {
        let Some(client) = &reddit else {
            bail!(
                "--reddit needs Reddit API credentials: set REDDIT_CLIENT_ID and \
                 REDDIT_CLIENT_SECRET (create a \"script\" app at https://www.reddit.com/prefs/apps)"
            );
        };
        for sub in req.subreddits {
            let sub = sub.trim_start_matches("r/").trim_start_matches("/r/");
            eprintln!("→ Reddit API: r/{sub} top ({})", req.reddit_time);
            match client.top(sub, req.reddit_time, req.limit, req.top_comments) {
                Ok(found) => {
                    eprintln!("  {} post(s)", found.len());
                    posts.extend(found);
                }
                Err(e) => eprintln!("  ✗ {e:#}"),
            }
        }
    }
    posts.retain(|p| req.dates.contains(p.posted));
    Ok(posts)
}

pub fn youtube_search_url(query: &str, sort: SearchSort) -> String {
    // `sp` filters: videos only, ordered by the chosen field.
    let sp = match sort {
        SearchSort::Views => "CAMSAhAB",
        SearchSort::Date => "CAISAhAB",
        SearchSort::Relevance => "EgIQAQ%3D%3D",
    };
    let mut url = Url::parse("https://www.youtube.com/results").unwrap();
    url.query_pairs_mut().append_pair("search_query", query);
    format!("{url}&sp={sp}")
}

/// yt-dlp metadata command. With `comments > 0` it fetches one video's top
/// comments only: yt-dlp then overwrites `comment_count` with the number of
/// comments it fetched, so counts come from a separate pass without comments.
pub fn ytdlp_command(source: &str, req: &Request, comments: usize) -> Command {
    let mut cmd = Command::new("yt-dlp");
    cmd.args([
        "--dump-json",
        "--skip-download",
        "--ignore-errors",
        "--no-warnings",
    ]);
    if comments > 0 {
        cmd.arg("--no-playlist")
            .arg("--write-comments")
            .arg("--extractor-args")
            .arg(format!(
                "youtube:max_comments={comments},{comments},0,0;comment_sort=top"
            ));
    } else {
        cmd.args([
            "--yes-playlist",
            "--playlist-end",
            &req.fetch_count().to_string(),
        ]);
        cmd.args(req.dates.ytdlp_args());
    }
    if let Some(b) = req.browser {
        cmd.args(["--cookies-from-browser", b]);
    }
    cmd.args(req.extra_args);
    cmd.arg(source);
    cmd
}

/// gallery-dl metadata command (handles profiles, hashtags, subreddits).
pub fn gallerydl_command(source: &str, req: &Request) -> Command {
    let mut cmd = Command::new("gallery-dl");
    cmd.args([
        "--dump-json",
        "--post-range",
        &format!("1-{}", req.fetch_count()),
    ]);
    let newest_first = Url::parse(source).is_ok_and(|u| {
        matches!(
            Platform::detect(&u),
            Platform::Instagram | Platform::TikTok | Platform::Twitter
        )
    });
    if let Some(f) = req.dates.gallerydl_filter(newest_first) {
        cmd.args(["--filter", &f]);
    }
    if let Some(b) = req.browser {
        cmd.args(["--cookies-from-browser", b]);
    }
    cmd.args(req.extra_args);
    cmd.arg(source);
    cmd
}

/// Run a command; return stdout and the `ERROR` lines from stderr.
fn run_capture(mut cmd: Command, prog: &str) -> Result<(String, Vec<String>)> {
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("failed to start {prog} (install with: pipx install {prog})"))?;
    let errors = String::from_utf8_lossy(&out.stderr)
        .lines()
        .filter(|l| l.contains("ERROR") || l.contains("[error]"))
        .map(|l| l.trim().to_string())
        .collect();
    Ok((String::from_utf8_lossy(&out.stdout).into_owned(), errors))
}

fn ytdlp_json(source: &str, req: &Request, comments: usize) -> Result<(Vec<Value>, Vec<String>)> {
    let (stdout, errors) = run_capture(ytdlp_command(source, req, comments), "yt-dlp")?;
    let values = stdout
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect();
    Ok((values, errors))
}

/// Explain the most likely cause of a failure in plain words.
pub fn diagnose(errors: &[String], has_browser: bool) -> String {
    let all = errors.join("\n").to_lowercase();
    let reason = if [
        "login",
        "logged-in",
        "cookies",
        "rate-limit",
        "rate limit",
        "401",
        "403",
        "authentication",
    ]
    .iter()
    .any(|k| all.contains(k))
    {
        if has_browser {
            "login required, and the browser cookies didn't work (are you logged in to this site in that browser?)"
        } else {
            "login required: add --browser firefox (or chrome) after logging in to the site in that browser"
        }
    } else if all.contains("blocked by network security") {
        "the site blocked the request; for Reddit use --reddit with API credentials"
    } else if all.contains("unsupported url") {
        "this kind of page isn't supported; use a single post URL"
    } else if all.contains("not available") || all.contains("unavailable") || all.contains("404") {
        "post not found or not public"
    } else {
        "no metadata returned"
    };
    match errors.last() {
        Some(e) => format!("{reason}\n    ({e})"),
        None => reason.to_string(),
    }
}

/// Metadata for one source: yt-dlp first, then gallery-dl for pages yt-dlp
/// can't read (profiles, hashtags, subreddits, photo posts).
fn source_metadata(source: &str, label: &str, req: &Request) -> Result<Vec<Post>> {
    let (values, mut errors) = ytdlp_json(source, req, 0)?;
    let mut posts: Vec<Post> = values
        .iter()
        .map(|v| post_from_ytdlp(v, 0))
        .filter(|p| req.dates.contains(p.posted))
        .collect();
    posts.truncate(req.limit);

    if posts.is_empty() && Backend::GalleryDl.is_available() {
        eprintln!("  yt-dlp found nothing, trying gallery-dl");
        // gallery-dl errors are the relevant ones from here on.
        errors.clear();
        posts = gallerydl_posts(source, req, 0, &mut errors)?;
        posts.truncate(req.limit);
        fill_from_ytdlp(&mut posts, req);
    }
    if posts.is_empty() {
        if req.dates.is_set() && errors.is_empty() {
            bail!(
                "no posts in the date range among the {} most recent (raise --scan to look further back)",
                req.fetch_count()
            );
        }
        bail!("{}", diagnose(&errors, req.browser.is_some()));
    }
    for p in &mut posts {
        p.source = label.to_string();
    }

    if req.top_comments > 0 {
        let total = posts.len();
        for (i, p) in posts.iter_mut().enumerate() {
            if p.platform == "Reddit" || !p.top_comments.is_empty() {
                continue;
            }
            eprintln!("  fetching comments {}/{total}", i + 1);
            if let Ok((found, _)) = ytdlp_json(&p.url, req, req.top_comments)
                && let Some(v) = found.first()
            {
                p.top_comments = post_from_ytdlp(v, req.top_comments).top_comments;
            }
        }
    }
    Ok(posts)
}

/// gallery-dl leaves out some counts (e.g. Instagram comments and duration):
/// look those posts up one by one with yt-dlp and fill only the gaps.
fn fill_from_ytdlp(posts: &mut [Post], req: &Request) {
    let missing: Vec<usize> = (0..posts.len())
        .filter(|&i| posts[i].comments.is_none() && posts[i].url.starts_with("http"))
        .collect();
    for (n, &i) in missing.iter().enumerate() {
        eprintln!("  filling in counts {}/{}", n + 1, missing.len());
        let Ok((found, _)) = ytdlp_json(&posts[i].url, req, 0) else {
            return;
        };
        let Some(v) = found.first() else { continue };
        let extra = post_from_ytdlp(v, 0);
        let p = &mut posts[i];
        p.views = p.views.or(extra.views);
        p.likes = p.likes.or(extra.likes);
        p.comments = p.comments.or(extra.comments);
        p.shares = p.shares.or(extra.shares);
        p.duration_s = p.duration_s.or(extra.duration_s);
        p.followers = p.followers.or(extra.followers);
        p.posted = p.posted.or(extra.posted);
    }
}

/// Sub-pages of a profile that hold no posts.
const SKIP_CHILDREN: &[&str] = &[
    "/avatar",
    "/info",
    "/highlights",
    "/stories",
    "/tagged",
    "/media",
    "/likes",
    "/followers",
];

/// Run gallery-dl and follow its child pages (a profile URL expands to e.g.
/// `/tweets` or `/posts`), up to two levels deep.
fn gallerydl_posts(
    source: &str,
    req: &Request,
    depth: u8,
    errors: &mut Vec<String>,
) -> Result<Vec<Post>> {
    let (stdout, errs) = run_capture(gallerydl_command(source, req), "gallery-dl")?;
    errors.extend(errs);
    let Ok(v) = serde_json::from_str::<Value>(&stdout) else {
        return Ok(Vec::new());
    };
    let msgs = v.as_array().cloned().unwrap_or_default();
    for m in &msgs {
        if m[0] == -1 {
            errors.push(format!(
                "[gallery-dl][error] {}",
                pick_s(&m[1], &["message", "error"])
            ));
        }
    }
    let mut posts = posts_from_gallerydl(&v);
    posts.retain(|p| req.dates.contains(p.posted));
    if depth < 2 {
        for m in &msgs {
            if posts.len() >= req.limit {
                break;
            }
            if m[0] == 6
                && let Some(child) = m[1].as_str()
                && !SKIP_CHILDREN
                    .iter()
                    .any(|s| child.trim_end_matches('/').ends_with(s))
            {
                posts.extend(gallerydl_posts(child, req, depth + 1, errors)?);
            }
        }
    }
    Ok(posts)
}

/// Look up a value by trying several dotted paths, e.g. `"stats.playCount"`.
fn pick<'a>(v: &'a Value, paths: &[&str]) -> Option<&'a Value> {
    paths.iter().find_map(|p| {
        let mut cur = v;
        for k in p.split('.') {
            cur = cur.get(k)?;
        }
        (!cur.is_null()).then_some(cur)
    })
}

fn pick_u(v: &Value, paths: &[&str]) -> Option<u64> {
    // Try each path until one holds a number (some keys hold lists or text).
    paths.iter().find_map(|p| {
        let x = pick(v, &[p])?;
        x.as_u64()
            .or_else(|| x.as_f64().map(|f| f as u64))
            .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
    })
}

fn pick_s(v: &Value, paths: &[&str]) -> String {
    paths
        .iter()
        .filter_map(|p| pick(v, &[p]).and_then(Value::as_str))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_string()
}

fn parse_date(v: &Value, paths: &[&str]) -> Option<DateTime<Utc>> {
    let x = pick(v, paths)?;
    if let Some(t) = x.as_f64() {
        return DateTime::from_timestamp(t as i64, 0);
    }
    let s = x.as_str()?;
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|d| d.and_utc())
        .or_else(|| {
            s.parse::<i64>()
                .ok()
                .and_then(|t| DateTime::from_timestamp(t, 0))
        })
}

/// Parse gallery-dl `--dump-json` output (a list of `[type, (url,) kwdict]`
/// messages) into one post per unique post id.
pub fn posts_from_gallerydl(v: &Value) -> Vec<Post> {
    let mut seen = std::collections::HashSet::new();
    let mut posts = Vec::new();
    for msg in v.as_array().into_iter().flatten() {
        let Some(kw) = msg
            .as_array()
            .and_then(|m| m.last())
            .filter(|k| k.is_object())
        else {
            continue;
        };
        let category = pick_s(kw, &["category"]);
        let id = pick(kw, &["post_shortcode", "post_id", "tweet_id", "id"])
            .map(Value::to_string)
            .unwrap_or_default();
        if id.is_empty() || !seen.insert(format!("{category}:{id}")) {
            continue;
        }
        if let Some(p) = post_from_gallerydl(kw, &category) {
            posts.push(p);
        }
    }
    posts
}

fn post_from_gallerydl(kw: &Value, category: &str) -> Option<Post> {
    if category == "reddit" && kw.get("permalink").is_some() {
        return Some(post_from_reddit(kw));
    }
    let author = pick_s(
        kw,
        &[
            "username",
            "author.name",
            "author.uniqueId",
            "user.name",
            "author",
            "uploader",
        ],
    );
    let url = match category {
        "twitter" => format!(
            "https://x.com/{}/status/{}",
            author,
            pick_u(kw, &["tweet_id"])
                .map(|n| n.to_string())
                .unwrap_or_default()
        ),
        "tiktok" => format!(
            "https://www.tiktok.com/@{author}/video/{}",
            pick_s(kw, &["id"])
        ),
        _ => pick_s(kw, &["post_url", "permalink_url", "url"]),
    };
    let platform = Url::parse(&url)
        .map(|u| Platform::detect(&u).name().to_string())
        .unwrap_or_else(|_| category.to_string());
    let tags = pick(kw, &["tags", "hashtags"])
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    t.as_str()
                        .or_else(|| t["name"].as_str())
                        .or_else(|| t["text"].as_str())
                })
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let title = pick_s(kw, &["title", "description", "content", "desc"]);
    if title.is_empty() && url.is_empty() {
        return None;
    }
    Some(Post {
        platform,
        source: String::new(),
        title,
        url,
        author,
        followers: pick_u(
            kw,
            &[
                "author.followers_count",
                "user.followers_count",
                "user.follower_count",
                "authorStats.followerCount",
                "follower_count",
            ],
        ),
        posted: parse_date(kw, &["post_date", "date", "createTime", "created_utc"]),
        duration_s: pick(kw, &["video_duration", "duration", "video.duration"])
            .and_then(Value::as_f64),
        views: pick_u(
            kw,
            &[
                "view_count",
                "video_view_count",
                "play_count",
                "stats.playCount",
                "statsV2.playCount",
            ],
        ),
        likes: pick_u(
            kw,
            &[
                "likes",
                "favorite_count",
                "like_count",
                "stats.diggCount",
                "statsV2.diggCount",
            ],
        ),
        comments: pick_u(
            kw,
            &[
                "comment_count",
                "reply_count",
                "comments",
                "stats.commentCount",
                "statsV2.commentCount",
            ],
        ),
        shares: pick_u(
            kw,
            &[
                "retweet_count",
                "reshare_count",
                "share_count",
                "stats.shareCount",
                "statsV2.shareCount",
            ],
        ),
        reactions: pick_u(kw, &["reaction_count", "reactions"]),
        upvote_ratio: None,
        category: String::new(),
        tags,
        description: String::new(),
        top_comments: Vec::new(),
    })
}

fn u(v: &Value, key: &str) -> Option<u64> {
    v.get(key)
        .and_then(|x| x.as_u64().or_else(|| x.as_f64().map(|f| f as u64)))
}

fn s(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn first_str(v: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|k| s(v, k))
        .find(|x| !x.is_empty())
        .unwrap_or_default()
}

pub fn post_from_ytdlp(v: &Value, max_comments: usize) -> Post {
    let url = first_str(v, &["webpage_url", "original_url", "url"]);
    let platform = Url::parse(&url)
        .map(|u| Platform::detect(&u).name().to_string())
        .unwrap_or_else(|_| s(v, "extractor_key"));
    let posted = v
        .get("timestamp")
        .and_then(Value::as_i64)
        .and_then(|t| DateTime::from_timestamp(t, 0))
        .or_else(|| {
            NaiveDate::parse_from_str(&s(v, "upload_date"), "%Y%m%d")
                .ok()
                .map(|d| d.and_hms_opt(0, 0, 0).unwrap().and_utc())
        });
    let strings = |key: &str| -> Vec<String> {
        v.get(key)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut comments: Vec<(u64, String)> = v
        .get("comments")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|c| s(c, "parent") == "root" || c.get("parent").is_none())
                .map(|c| (u(c, "like_count").unwrap_or(0), s(c, "text")))
                .collect()
        })
        .unwrap_or_default();
    comments.sort_by_key(|c| std::cmp::Reverse(c.0));

    Post {
        platform,
        source: String::new(),
        title: first_str(v, &["title", "fulltitle", "description"]),
        url,
        author: first_str(v, &["uploader", "channel", "uploader_id"]),
        followers: u(v, "channel_follower_count"),
        posted,
        duration_s: v.get("duration").and_then(Value::as_f64),
        views: u(v, "view_count"),
        likes: u(v, "like_count"),
        comments: u(v, "comment_count"),
        shares: u(v, "repost_count"),
        reactions: None,
        upvote_ratio: None,
        category: strings("categories").join(", "),
        tags: strings("tags"),
        description: s(v, "description"),
        top_comments: comments
            .into_iter()
            .take(max_comments)
            .map(|(_, t)| t)
            .collect(),
    }
}

/// Extract the post id from `reddit.com/r/x/comments/<id>/...` or `redd.it/<id>`.
pub fn reddit_post_id(url: &Url) -> Option<String> {
    let segs: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if url.host_str()?.ends_with("redd.it") {
        return segs.first().map(|s| s.to_string());
    }
    let i = segs.iter().position(|s| *s == "comments")?;
    segs.get(i + 1).map(|s| s.to_string())
}

/// Reddit API client using app-only OAuth (client credentials).
struct RedditClient {
    http: reqwest::blocking::Client,
    id: String,
    secret: String,
    token: std::cell::OnceCell<String>,
}

impl RedditClient {
    fn from_env() -> Option<Self> {
        let id = std::env::var("REDDIT_CLIENT_ID").ok()?;
        let secret = std::env::var("REDDIT_CLIENT_SECRET").ok()?;
        let http = reqwest::blocking::Client::builder()
            .user_agent(USER_AGENT)
            .build()
            .ok()?;
        Some(Self {
            http,
            id,
            secret,
            token: Default::default(),
        })
    }

    fn token(&self) -> Result<&str> {
        if let Some(t) = self.token.get() {
            return Ok(t);
        }
        let resp: Value = self
            .http
            .post("https://www.reddit.com/api/v1/access_token")
            .basic_auth(&self.id, Some(&self.secret))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body("grant_type=client_credentials")
            .send()?
            .error_for_status()
            .context("Reddit login failed (check REDDIT_CLIENT_ID / REDDIT_CLIENT_SECRET)")?
            .json_value()?;
        let t = resp["access_token"]
            .as_str()
            .context("Reddit returned no access token")?
            .to_string();
        Ok(self.token.get_or_init(|| t))
    }

    fn get(&self, path: &str) -> Result<Value> {
        self.http
            .get(format!("https://oauth.reddit.com{path}"))
            .bearer_auth(self.token()?)
            .send()?
            .error_for_status()?
            .json_value()
    }

    fn top(&self, sub: &str, time: &str, limit: usize, n_comments: usize) -> Result<Vec<Post>> {
        let listing = self.get(&format!(
            "/r/{sub}/top?t={time}&limit={}&raw_json=1",
            limit.min(100)
        ))?;
        let children = listing["data"]["children"]
            .as_array()
            .context("unexpected Reddit response")?;
        let mut posts = Vec::new();
        for c in children {
            let mut p = post_from_reddit(&c["data"]);
            p.source = format!("r/{sub} top/{time}");
            if n_comments > 0 {
                p.top_comments = self.comments(&s(&c["data"], "id"), n_comments)?;
            }
            posts.push(p);
        }
        Ok(posts)
    }

    fn post(&self, id: &str, n_comments: usize) -> Result<Post> {
        let v = self.get(&format!(
            "/comments/{id}?limit={}&sort=top&depth=1&raw_json=1",
            n_comments.max(1)
        ))?;
        let mut p = post_from_reddit(&v[0]["data"]["children"][0]["data"]);
        p.source = "url".into();
        p.top_comments = reddit_comment_bodies(&v[1], n_comments);
        Ok(p)
    }

    fn comments(&self, id: &str, n: usize) -> Result<Vec<String>> {
        let v = self.get(&format!(
            "/comments/{id}?limit={n}&sort=top&depth=1&raw_json=1"
        ))?;
        Ok(reddit_comment_bodies(&v[1], n))
    }
}

fn reddit_comment_bodies(listing: &Value, n: usize) -> Vec<String> {
    listing["data"]["children"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|c| c["kind"] == "t1")
                .map(|c| s(&c["data"], "body"))
                .take(n)
                .collect()
        })
        .unwrap_or_default()
}

pub fn post_from_reddit(d: &Value) -> Post {
    Post {
        platform: "Reddit".into(),
        source: String::new(),
        title: s(d, "title"),
        url: format!("https://www.reddit.com{}", s(d, "permalink")),
        author: s(d, "author"),
        followers: u(d, "subreddit_subscribers"),
        posted: d["created_utc"]
            .as_f64()
            .and_then(|t| DateTime::from_timestamp(t as i64, 0)),
        duration_s: d["media"]["reddit_video"]["duration"].as_f64(),
        views: u(d, "view_count"),
        likes: u(d, "ups"),
        comments: u(d, "num_comments"),
        shares: u(d, "num_crossposts"),
        reactions: u(d, "score"),
        upvote_ratio: d["upvote_ratio"].as_f64(),
        category: first_str(d, &["link_flair_text", "subreddit_name_prefixed"]),
        tags: Vec::new(),
        description: s(d, "selftext"),
        top_comments: Vec::new(),
    }
}

trait JsonValue {
    fn json_value(self) -> Result<Value>;
}

impl JsonValue for reqwest::blocking::Response {
    fn json_value(self) -> Result<Value> {
        let text = self.text()?;
        serde_json::from_str(&text).context("invalid JSON from server")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_ytdlp_json() {
        let v = json!({
            "title": "Cat video", "webpage_url": "https://www.youtube.com/watch?v=x",
            "uploader": "Me", "timestamp": 1765206039, "duration": 61,
            "view_count": 1000, "like_count": 50, "comment_count": 7,
            "tags": ["cats", "funny"], "categories": ["Comedy"],
            "comments": [
                {"text": "meh", "like_count": 1, "parent": "root"},
                {"text": "best", "like_count": 9, "parent": "root"},
                {"text": "reply", "like_count": 99, "parent": "abc"}
            ]
        });
        let p = post_from_ytdlp(&v, 2);
        assert_eq!(p.platform, "YouTube");
        assert_eq!(p.views, Some(1000));
        assert_eq!(p.tags, vec!["cats", "funny"]);
        assert_eq!(p.top_comments, vec!["best", "meh"]);
        assert!(p.posted.is_some());
    }

    #[test]
    fn falls_back_to_upload_date() {
        let p = post_from_ytdlp(&json!({"upload_date": "20250813"}), 0);
        assert_eq!(p.posted.unwrap().to_rfc3339(), "2025-08-13T00:00:00+00:00");
    }

    #[test]
    fn parses_reddit_post() {
        let d = json!({"title": "t", "permalink": "/r/videos/comments/abc/t/",
            "score": 500, "ups": 510, "num_comments": 40, "num_crossposts": 3,
            "upvote_ratio": 0.97, "created_utc": 1700000000.0});
        let p = post_from_reddit(&d);
        assert_eq!(p.url, "https://www.reddit.com/r/videos/comments/abc/t/");
        assert_eq!(p.reactions, Some(500));
        assert_eq!(p.shares, Some(3));
    }

    #[test]
    fn reddit_ids() {
        let id = |s: &str| reddit_post_id(&Url::parse(s).unwrap());
        assert_eq!(
            id("https://www.reddit.com/r/v/comments/abc123/title/").as_deref(),
            Some("abc123")
        );
        assert_eq!(id("https://redd.it/abc123").as_deref(), Some("abc123"));
        assert_eq!(id("https://www.reddit.com/r/v/"), None);
    }

    #[test]
    fn parses_gallerydl_messages() {
        let v = json!([
            [2, {"category": "twitter", "tweet_id": 42, "content": "hello #wow",
                 "author": {"name": "nasa", "followers_count": 100},
                 "favorite_count": 10, "retweet_count": 3, "reply_count": 2,
                 "view_count": 900, "date": "2025-01-02 03:04:05", "hashtags": ["wow"]}],
            [3, "https://pbs/x.jpg", {"category": "twitter", "tweet_id": 42, "content": "hello #wow"}],
            [3, "https://tt/v.mp4", {"category": "tiktok", "id": "7", "desc": "dance",
                 "author": {"uniqueId": "bob"},
                 "comments": [], "stats": {"playCount": 5000, "diggCount": 400, "commentCount": 30, "shareCount": 20}}]
        ]);
        let posts = posts_from_gallerydl(&v);
        assert_eq!(posts.len(), 2, "duplicate tweet is merged");
        let t = &posts[0];
        assert_eq!(t.url, "https://x.com/nasa/status/42");
        assert_eq!(
            (t.views, t.likes, t.comments, t.shares),
            (Some(900), Some(10), Some(2), Some(3))
        );
        assert_eq!(t.followers, Some(100));
        assert_eq!(t.tags, vec!["wow"]);
        assert!(t.posted.is_some());
        let k = &posts[1];
        assert_eq!(k.platform, "TikTok");
        assert_eq!(k.url, "https://www.tiktok.com/@bob/video/7");
        assert_eq!(
            (k.views, k.likes, k.shares),
            (Some(5000), Some(400), Some(20))
        );
    }

    #[test]
    fn diagnoses_errors() {
        let e = |s: &str| vec![s.to_string()];
        assert!(diagnose(&e("ERROR: Unsupported URL: x"), false).starts_with("this kind of page"));
        assert!(diagnose(&e("ERROR: only works when logged-in"), false).contains("--browser"));
        assert!(diagnose(&e("ERROR: requires login"), true).contains("cookies didn't work"));
    }

    #[test]
    fn browser_adds_cookie_flags() {
        let req = Request {
            urls: &[],
            searches: &[],
            sort: SearchSort::Views,
            subreddits: &[],
            reddit_time: "week",
            limit: 5,
            top_comments: 0,
            browser: Some("firefox"),
            dates: DateRange {
                since: crate::dates::parse_date("2025-01-01").ok(),
                until: None,
            },
            scan: 40,
            extra_args: &[],
        };
        let args = |c: Command| {
            c.get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert!(
            args(ytdlp_command("u", &req, 0))
                .windows(2)
                .any(|w| w == ["--cookies-from-browser", "firefox"])
        );
        let g = args(gallerydl_command("u", &req));
        assert!(
            g.contains(&"1-40".to_string()),
            "scans further back with a date filter"
        );
        assert!(g.contains(&"firefox".to_string()) && g.contains(&"--filter".to_string()));
        assert!(args(ytdlp_command("u", &req, 0)).contains(&"--dateafter".to_string()));
    }

    #[test]
    fn search_url_is_encoded() {
        let u = youtube_search_url("funny cats", SearchSort::Views);
        assert!(u.contains("search_query=funny+cats"));
        assert!(u.ends_with("&sp=CAMSAhAB"));
    }
}

mod backend;
mod dates;
mod excel;
mod native;
mod platform;
mod report;
mod report_xlsx;
mod serve;
mod viral;

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use url::Url;

use backend::{Backend, Options};

/// Download public photos and videos from social media.
///
/// Uses yt-dlp and gallery-dl when installed (best coverage), with a
/// built-in fallback for direct media links and Open Graph tags.
#[derive(Parser, Debug)]
#[command(version, about, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,

    /// Post, profile or media URLs to download.
    urls: Vec<String>,

    /// Read additional URLs from a file (one per line, `#` for comments).
    #[arg(short = 'i', long, value_name = "FILE")]
    input_file: Option<PathBuf>,

    /// Directory to save files into.
    #[arg(short, long, default_value = "downloads")]
    output: PathBuf,

    /// Which backend to use.
    #[arg(short, long, value_enum, default_value_t = Backend::Auto)]
    backend: Backend,

    /// Extract audio only (yt-dlp; requires ffmpeg).
    #[arg(long)]
    audio_only: bool,

    /// Download whole playlists instead of a single video (yt-dlp).
    #[arg(long)]
    playlist: bool,

    /// Print what would be run without downloading.
    #[arg(short = 'n', long)]
    dry_run: bool,

    /// Use login cookies from this browser (firefox, chrome, edge, brave, ...).
    #[arg(long, value_name = "BROWSER")]
    browser: Option<String>,

    /// Only posts published on or after this date (YYYY-MM-DD).
    #[arg(long, value_name = "DATE", value_parser = dates::parse_date)]
    since: Option<chrono::NaiveDate>,

    /// Only posts published on or before this date (YYYY-MM-DD).
    #[arg(long, value_name = "DATE", value_parser = dates::parse_date)]
    until: Option<chrono::NaiveDate>,

    /// Extra arguments passed through to yt-dlp / gallery-dl (after `--`).
    #[arg(last = true)]
    extra: Vec<String>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Check which backends are installed.
    Doctor,
    /// Find the most-viewed posts and download them.
    ///
    /// Each SOURCE is one of:
    ///   yt:<search terms>    YouTube search, sorted by views
    ///   ig:<user>            Instagram profile posts, ranked by likes
    ///   ig:<user>/reels      Instagram profile reels
    ///   ig:#<tag>            Instagram hashtag
    ///   <URL>                a channel / playlist / profile feed, or single
    ///                        post links (e.g. Facebook videos) to rank
    ///
    /// Instagram, and often Facebook, need a logged-in browser session:
    /// add `--cookies-from-browser firefox`.
    #[command(verbatim_doc_comment)]
    Viral(ViralArgs),
    /// Show downloaded viral posts on a local web page.
    Serve(ServeArgs),
    /// Append the gallery's posts to an Excel file (one sheet per platform).
    ///
    /// `viral` already does this after every run; use this to add posts
    /// downloaded earlier, or to start a new workbook.
    Excel(ExcelArgs),
    /// Collect engagement stats (views, likes, comments, shares, ...) into an Excel file.
    Report(Box<ReportArgs>),
}

#[derive(clap::Args, Debug)]
struct ReportArgs {
    /// Post, playlist, channel or profile URLs.
    urls: Vec<String>,

    /// Read additional URLs from a file (one per line, `#` for comments).
    #[arg(short = 'i', long, value_name = "FILE")]
    input_file: Option<PathBuf>,

    /// Search YouTube for a query (repeatable).
    #[arg(short, long, value_name = "QUERY")]
    search: Vec<String>,

    /// Order of YouTube search results.
    #[arg(long, value_enum, default_value_t = report::SearchSort::Views)]
    sort: report::SearchSort,

    /// Top posts of a subreddit via the Reddit API (repeatable; needs REDDIT_CLIENT_ID/SECRET).
    #[arg(short, long, value_name = "SUBREDDIT")]
    reddit: Vec<String>,

    /// Time window for --reddit top posts.
    #[arg(long, default_value = "week", value_parser = ["hour", "day", "week", "month", "year", "all"])]
    reddit_time: String,

    /// Max posts per search, playlist, channel or subreddit.
    #[arg(short, long, default_value_t = 25)]
    limit: usize,

    /// Also fetch the N top comments per post (slower).
    #[arg(short = 'c', long, default_value_t = 0, value_name = "N")]
    top_comments: usize,

    /// Use login cookies from this browser (firefox, chrome, edge, brave, ...).
    #[arg(long, value_name = "BROWSER")]
    browser: Option<String>,

    /// Only posts published on or after this date (YYYY-MM-DD).
    #[arg(long, value_name = "DATE", value_parser = dates::parse_date)]
    since: Option<chrono::NaiveDate>,

    /// Only posts published on or before this date (YYYY-MM-DD).
    #[arg(long, value_name = "DATE", value_parser = dates::parse_date)]
    until: Option<chrono::NaiveDate>,

    /// With --since/--until: how many recent posts per source to look through.
    #[arg(long, default_value_t = 100, value_name = "N")]
    scan: usize,

    /// Excel file to write.
    #[arg(short, long, default_value = "report.xlsx")]
    output: PathBuf,

    /// Extra arguments passed through to yt-dlp (after `--`).
    #[arg(last = true)]
    extra: Vec<String>,
}

fn run_report(args: &ReportArgs) -> Result<()> {
    let urls = parse_urls(&args.urls, args.input_file.as_deref())?;
    if urls.is_empty() && args.search.is_empty() && args.reddit.is_empty() {
        anyhow::bail!(
            "nothing to collect: give URLs, --search or --reddit (see `socialdl report --help`)"
        );
    }
    let req = report::Request {
        urls: &urls,
        searches: &args.search,
        sort: args.sort,
        subreddits: &args.reddit,
        reddit_time: &args.reddit_time,
        limit: args.limit,
        top_comments: args.top_comments,
        browser: args.browser.as_deref(),
        dates: dates::DateRange {
            since: args.since,
            until: args.until,
        },
        scan: args.scan,
        extra_args: &args.extra,
    };
    let posts = report::collect(&req)?;
    if posts.is_empty() {
        anyhow::bail!("no posts collected");
    }
    report_xlsx::write(&posts, &args.output)
        .with_context(|| format!("writing {}", args.output.display()))?;
    println!("Wrote {} posts to {}", posts.len(), args.output.display());
    Ok(())
}

#[derive(clap::Args, Debug)]
struct ViralArgs {
    /// Sources: `yt:<terms>`, `ig:<user>`, `ig:<user>/reels`, `ig:#<tag>`, or URLs.
    #[arg(required_unless_present = "input_file")]
    sources: Vec<String>,

    /// Read more sources from a file (one per line, `#` for comments).
    #[arg(short = 'i', long, value_name = "FILE")]
    input_file: Option<PathBuf>,

    /// Use the login session from this browser (firefox, chrome, brave, ...).
    /// Needed for Instagram, and for many Facebook posts.
    #[arg(long, value_name = "BROWSER[:PROFILE]")]
    cookies_from_browser: Option<String>,

    /// Only posts uploaded within this period (`yt:` searches and Instagram feeds).
    #[arg(short, long, value_enum, default_value_t = viral::Period::Week)]
    period: viral::Period,

    /// How many top posts to download.
    #[arg(short, long, default_value_t = 10)]
    limit: usize,

    /// How many posts to look at before picking the top ones.
    #[arg(long, default_value_t = 50)]
    scan: usize,

    /// Skip posts with fewer views than this (likes, for Instagram).
    #[arg(long, default_value_t = 0)]
    min_views: u64,

    /// Skip videos longer than this many seconds (0 = no limit).
    #[arg(long, default_value_t = 600)]
    max_duration: u64,

    /// Directory to save files into (posts go in <DIR>/viral).
    #[arg(short, long, default_value = "downloads")]
    output: PathBuf,

    /// Excel file that viral posts are appended to, one sheet per platform
    /// [default: <DIR>/viral/viral_posts.xlsx]
    #[arg(long, value_name = "FILE")]
    excel: Option<PathBuf>,

    /// Don't write the Excel file.
    #[arg(long, conflicts_with = "excel")]
    no_excel: bool,

    /// Start the gallery web page when done.
    #[arg(long)]
    serve: bool,

    /// Port for --serve.
    #[arg(long, default_value_t = 8080)]
    port: u16,

    /// Print what would be run without downloading.
    #[arg(short = 'n', long)]
    dry_run: bool,

    /// Extra arguments passed through to yt-dlp (after `--`).
    #[arg(last = true)]
    extra: Vec<String>,
}

#[derive(clap::Args, Debug)]
struct ExcelArgs {
    /// Directory that `socialdl viral` saved into.
    #[arg(short, long, default_value = "downloads")]
    output: PathBuf,

    /// Excel file to append to [default: <DIR>/viral/viral_posts.xlsx]
    #[arg(long, value_name = "FILE")]
    file: Option<PathBuf>,
}

fn run_excel(a: &ExcelArgs) -> ExitCode {
    let path = a
        .file
        .clone()
        .unwrap_or_else(|| excel::default_path(&a.output));
    let gallery = viral::gallery_dir(&a.output);
    let posts = viral::load_manifest(&gallery);
    match excel::append(&path, &posts, viral::now() as i64) {
        Ok(0) => {
            eprintln!("No posts in {} yet.", gallery.display());
            ExitCode::FAILURE
        }
        Ok(n) => {
            println!("Added {n} posts to {}", path.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

#[derive(clap::Args, Debug)]
struct ServeArgs {
    /// Directory that `socialdl viral` saved into.
    #[arg(short, long, default_value = "downloads")]
    output: PathBuf,

    /// Port to listen on (127.0.0.1 only).
    #[arg(long, default_value_t = 8080)]
    port: u16,

    /// Open the page in your browser.
    #[arg(long)]
    open: bool,

    /// Login session used for fetches started from the page (firefox, chrome, ...).
    #[arg(long, value_name = "BROWSER[:PROFILE]")]
    cookies_from_browser: Option<String>,
}

fn read_sources(a: &ViralArgs) -> Result<Vec<String>> {
    let mut sources = a.sources.clone();
    if let Some(path) = &a.input_file {
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        sources.extend(
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(String::from),
        );
    }
    Ok(sources)
}

fn viral_opts(a: &ViralArgs, sources: Vec<String>) -> viral::ViralOpts {
    viral::ViralOpts {
        sources,
        period: a.period,
        limit: a.limit.max(1),
        scan: a.scan,
        min_views: a.min_views,
        max_duration: a.max_duration,
        cookies_from_browser: a.cookies_from_browser.clone(),
        excel: if a.no_excel {
            None
        } else {
            Some(
                a.excel
                    .clone()
                    .unwrap_or_else(|| excel::default_path(&a.output)),
            )
        },
        dry_run: a.dry_run,
        extra_args: a.extra.clone(),
    }
}

fn run_viral(a: &ViralArgs) -> ExitCode {
    let sources = match read_sources(a) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e:#}");
            return ExitCode::from(2);
        }
    };
    let opts = viral_opts(a, sources);
    let log = |line: &str| println!("{line}");
    if let Err(e) = viral::run(&opts, &a.output, &log) {
        eprintln!("error: {e:#}");
        if !a.serve {
            return ExitCode::FAILURE;
        }
    }
    if a.serve {
        return run_serve(
            a.output.clone(),
            a.port,
            true,
            viral::ViralOpts {
                dry_run: false,
                ..opts
            },
        );
    }
    ExitCode::SUCCESS
}

fn run_serve(output: PathBuf, port: u16, open: bool, defaults: viral::ViralOpts) -> ExitCode {
    match serve::serve(output, port, open, defaults) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn doctor() {
    println!("socialdl {}", env!("CARGO_PKG_VERSION"));
    for (b, hint) in [
        (Backend::YtDlp, "pipx install yt-dlp"),
        (Backend::GalleryDl, "pipx install gallery-dl"),
    ] {
        let prog = b.program().unwrap();
        if b.is_available() {
            println!("  ✓ {prog}");
        } else {
            println!("  ✗ {prog} not found — install with: {hint}");
        }
    }
    let ffmpeg = std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok();
    println!(
        "  {} ffmpeg {}",
        if ffmpeg { "✓" } else { "✗" },
        if ffmpeg {
            ""
        } else {
            "(optional: merging video+audio, --audio-only)"
        }
    );
    let js = ["deno", "node"].into_iter().find(|p| {
        std::process::Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    });
    match js {
        Some(p) => println!("  ✓ {p} (JavaScript runtime for YouTube in yt-dlp)"),
        None => println!(
            "  ✗ deno not found — YouTube downloads need it: pipx inject yt-dlp deno, \
             or see https://github.com/yt-dlp/yt-dlp/wiki/EJS"
        ),
    }
    println!("  ✓ native downloader (built in)");
}

fn collect_urls(cli: &Cli) -> Result<Vec<Url>> {
    parse_urls(&cli.urls, cli.input_file.as_deref())
}

fn parse_urls(urls: &[String], input_file: Option<&std::path::Path>) -> Result<Vec<Url>> {
    let mut raw: Vec<String> = urls.to_vec();
    if let Some(path) = input_file {
        let text =
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        raw.extend(
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(String::from),
        );
    }
    raw.iter()
        .map(|s| {
            let s = if s.contains("://") {
                s.clone()
            } else {
                format!("https://{s}")
            };
            Url::parse(&s).with_context(|| format!("invalid URL: {s}"))
        })
        .collect()
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match &cli.command {
        Some(Cmd::Doctor) => {
            doctor();
            return ExitCode::SUCCESS;
        }
        Some(Cmd::Report(args)) => {
            return match run_report(args) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("error: {e:#}");
                    ExitCode::FAILURE
                }
            };
        }
        Some(Cmd::Viral(a)) => return run_viral(a),
        Some(Cmd::Excel(a)) => return run_excel(a),
        Some(Cmd::Serve(a)) => {
            if let Some(b) = &a.cookies_from_browser
                && let Err(e) = viral::validate_browser(b)
            {
                eprintln!("error: {e:#}");
                return ExitCode::from(2);
            }
            let defaults = viral::ViralOpts {
                sources: vec![],
                period: viral::Period::Week,
                limit: 8,
                scan: 50,
                min_views: 0,
                max_duration: 600,
                cookies_from_browser: a.cookies_from_browser.clone(),
                excel: Some(excel::default_path(&a.output)),
                dry_run: false,
                extra_args: vec![],
            };
            return run_serve(a.output.clone(), a.port, a.open, defaults);
        }
        None => {}
    }

    let urls = match collect_urls(&cli) {
        Ok(u) if !u.is_empty() => u,
        Ok(_) => {
            eprintln!("error: no URLs given (see `socialdl --help`)");
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            return ExitCode::from(2);
        }
    };

    let opts = Options {
        out_dir: &cli.output,
        audio_only: cli.audio_only,
        playlist: cli.playlist,
        dry_run: cli.dry_run,
        browser: cli.browser.as_deref(),
        dates: dates::DateRange {
            since: cli.since,
            until: cli.until,
        },
        extra_args: &cli.extra,
    };

    let mut failed = 0;
    for url in &urls {
        println!("\n{url}");
        if let Err(e) = backend::download(url, cli.backend, &opts) {
            eprintln!("✗ {e:#}");
            failed += 1;
        }
    }

    println!(
        "\nDone: {} succeeded, {failed} failed.",
        urls.len() - failed
    );
    if failed > 0 {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

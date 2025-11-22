mod backend;
mod dates;
mod excel;
mod native;
mod platform;
mod report;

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
    excel::write(&posts, &args.output)
        .with_context(|| format!("writing {}", args.output.display()))?;
    println!("Wrote {} posts to {}", posts.len(), args.output.display());
    Ok(())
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

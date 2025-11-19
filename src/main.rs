mod backend;
mod native;
mod platform;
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

    /// Extra arguments passed through to yt-dlp / gallery-dl (after `--`).
    #[arg(last = true)]
    extra: Vec<String>,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Check which backends are installed.
    Doctor,
    /// Find the most-viewed posts for a search or feed and download them.
    ///
    /// SOURCE is `yt:<search terms>` (YouTube, sorted by views) or a channel,
    /// playlist, hashtag or TikTok profile URL that yt-dlp can list.
    Viral(ViralArgs),
    /// Show downloaded viral posts on a local web page.
    Serve(ServeArgs),
}

#[derive(clap::Args, Debug)]
struct ViralArgs {
    /// `yt:<search terms>` or a listing URL, e.g. https://www.youtube.com/@channel/shorts
    source: String,

    /// Only posts uploaded within this period (YouTube searches).
    #[arg(short, long, value_enum, default_value_t = viral::Period::Week)]
    period: viral::Period,

    /// How many top posts to download.
    #[arg(short, long, default_value_t = 10)]
    limit: usize,

    /// How many posts to look at before picking the top ones.
    #[arg(long, default_value_t = 50)]
    scan: usize,

    /// Skip posts with fewer views than this.
    #[arg(long, default_value_t = 0)]
    min_views: u64,

    /// Skip videos longer than this many seconds (0 = no limit).
    #[arg(long, default_value_t = 600)]
    max_duration: u64,

    /// Directory to save files into (posts go in <DIR>/viral).
    #[arg(short, long, default_value = "downloads")]
    output: PathBuf,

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
}

fn viral_opts(a: &ViralArgs) -> viral::ViralOpts {
    viral::ViralOpts {
        source: a.source.clone(),
        period: a.period,
        limit: a.limit.max(1),
        scan: a.scan,
        min_views: a.min_views,
        max_duration: a.max_duration,
        dry_run: a.dry_run,
        extra_args: a.extra.clone(),
    }
}

fn run_viral(a: &ViralArgs) -> ExitCode {
    let opts = viral_opts(a);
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
    let mut raw: Vec<String> = cli.urls.clone();
    if let Some(path) = &cli.input_file {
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
        Some(Cmd::Viral(a)) => return run_viral(a),
        Some(Cmd::Serve(a)) => {
            let defaults = viral::ViralOpts {
                source: String::new(),
                period: viral::Period::Week,
                limit: 8,
                scan: 50,
                min_views: 0,
                max_duration: 600,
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

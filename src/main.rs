mod backend;
mod native;
mod platform;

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
    if let Some(Cmd::Doctor) = cli.command {
        doctor();
        return ExitCode::SUCCESS;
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

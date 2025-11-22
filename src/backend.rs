//! Download backends: external extractors (yt-dlp, gallery-dl) and the
//! built-in native downloader.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use url::Url;

use crate::native;
use crate::platform::Platform;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Backend {
    /// Pick the best backend for the platform, falling back on failure.
    Auto,
    /// yt-dlp: best for videos (YouTube, TikTok, Facebook, Vimeo, ...).
    YtDlp,
    /// gallery-dl: best for photo posts and galleries (Instagram, X, Reddit, Pinterest, ...).
    GalleryDl,
    /// Built-in: direct media links and Open Graph (og:image / og:video) tags.
    Native,
}

impl Backend {
    pub fn program(self) -> Option<&'static str> {
        match self {
            Self::YtDlp => Some("yt-dlp"),
            Self::GalleryDl => Some("gallery-dl"),
            _ => None,
        }
    }

    pub fn is_available(self) -> bool {
        match self.program() {
            Some(prog) => Command::new(prog)
                .arg("--version")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false),
            None => true,
        }
    }
}

/// Order in which backends are tried for a platform in `auto` mode.
pub fn auto_chain(platform: Platform) -> &'static [Backend] {
    use Backend::*;
    match platform {
        Platform::YouTube | Platform::TikTok | Platform::Facebook | Platform::Vimeo => {
            &[YtDlp, GalleryDl, Native]
        }
        Platform::Instagram
        | Platform::Twitter
        | Platform::Reddit
        | Platform::Pinterest
        | Platform::Tumblr
        | Platform::Imgur => &[GalleryDl, YtDlp, Native],
        Platform::Other => &[Native, YtDlp, GalleryDl],
    }
}

#[derive(Debug, Clone)]
pub struct Options<'a> {
    pub out_dir: &'a Path,
    pub audio_only: bool,
    pub playlist: bool,
    pub dry_run: bool,
    pub browser: Option<&'a str>,
    pub dates: crate::dates::DateRange,
    pub extra_args: &'a [String],
}

/// Build the external command for a backend (not used for `Native`).
pub fn build_command(backend: Backend, url: &Url, opts: &Options) -> Option<Command> {
    let prog = backend.program()?;
    let mut cmd = Command::new(prog);
    match backend {
        Backend::YtDlp => {
            let template = opts
                .out_dir
                .join("%(extractor)s/%(uploader,channel,id)s/%(title).80B [%(id)s].%(ext)s");
            cmd.arg("-o").arg(template);
            cmd.arg(if opts.playlist {
                "--yes-playlist"
            } else {
                "--no-playlist"
            });
            if opts.audio_only {
                cmd.args(["-x", "--audio-format", "mp3"]);
            }
            cmd.args(opts.dates.ytdlp_args());
        }
        Backend::GalleryDl => {
            cmd.arg("-d").arg(opts.out_dir);
            let newest_first = matches!(
                Platform::detect(url),
                Platform::Instagram | Platform::TikTok | Platform::Twitter
            );
            if let Some(f) = opts.dates.gallerydl_filter(newest_first) {
                cmd.args(["--filter", &f]);
            }
        }
        _ => unreachable!(),
    }
    if let Some(b) = opts.browser {
        cmd.args(["--cookies-from-browser", b]);
    }
    cmd.args(opts.extra_args);
    cmd.arg(url.as_str());
    Some(cmd)
}

fn run_external(backend: Backend, url: &Url, opts: &Options) -> Result<()> {
    let mut cmd = build_command(backend, url, opts).expect("external backend");
    if opts.dry_run {
        println!("  [dry-run] {cmd:?}");
        return Ok(());
    }
    let status = cmd
        .status()
        .with_context(|| format!("failed to start {}", backend.program().unwrap()))?;
    if !status.success() {
        bail!("{} exited with {status}", backend.program().unwrap());
    }
    Ok(())
}

pub fn run(backend: Backend, url: &Url, opts: &Options) -> Result<()> {
    match backend {
        Backend::Native => {
            if opts.dates.is_set() {
                bail!(
                    "--since/--until need yt-dlp or gallery-dl (the native downloader can't see post dates)"
                );
            }
            if opts.dry_run {
                println!("  [dry-run] native download of {url}");
                return Ok(());
            }
            let files = native::download(url, opts.out_dir)?;
            for f in &files {
                println!("  saved {}", f.display());
            }
            Ok(())
        }
        Backend::Auto => unreachable!("auto is resolved by the caller"),
        _ => run_external(backend, url, opts),
    }
}

/// Download one URL, resolving `auto` into a fallback chain.
pub fn download(url: &Url, requested: Backend, opts: &Options) -> Result<()> {
    let platform = Platform::detect(url);
    let chain: Vec<Backend> = match requested {
        Backend::Auto => auto_chain(platform).to_vec(),
        b => vec![b],
    };

    let mut errors = Vec::new();
    for backend in chain {
        if !backend.is_available() {
            let msg = format!("{backend:?}: not installed");
            if requested != Backend::Auto {
                bail!("{msg} (run `socialdl doctor`)");
            }
            errors.push(msg);
            continue;
        }
        println!("→ {} via {backend:?}", platform.name());
        if backend == Backend::Native && platform != Platform::Other {
            eprintln!(
                "  note: native mode only grabs the preview media from page tags; \
                 install yt-dlp / gallery-dl for full-quality downloads"
            );
        }
        match run(backend, url, opts) {
            Ok(()) => return Ok(()),
            Err(e) => {
                eprintln!("  {backend:?} failed: {e:#}");
                errors.push(format!("{backend:?}: {e:#}"));
            }
        }
    }
    bail!("all backends failed for {url}:\n  {}", errors.join("\n  "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn ytdlp_command_has_template_and_flags() {
        let out = PathBuf::from("/tmp/out");
        let extra = vec!["--limit-rate".to_string(), "1M".to_string()];
        let opts = Options {
            out_dir: &out,
            audio_only: true,
            playlist: false,
            dry_run: true,
            browser: Some("firefox"),
            dates: crate::dates::DateRange {
                since: crate::dates::parse_date("2025-03-01").ok(),
                until: None,
            },
            extra_args: &extra,
        };
        let url = Url::parse("https://youtu.be/abc").unwrap();
        let cmd = build_command(Backend::YtDlp, &url, &opts).unwrap();
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(args.contains(&"--no-playlist".into()));
        assert!(args.contains(&"-x".into()));
        assert!(args.contains(&"--limit-rate".into()));
        assert!(args.contains(&"--cookies-from-browser".into()));
        assert!(args.contains(&"20250301".into()));
        assert_eq!(args.last().unwrap(), "https://youtu.be/abc");
    }

    #[test]
    fn auto_chain_prefers_gallery_dl_for_photos() {
        assert_eq!(auto_chain(Platform::Instagram)[0], Backend::GalleryDl);
        assert_eq!(auto_chain(Platform::YouTube)[0], Backend::YtDlp);
        assert_eq!(auto_chain(Platform::Other)[0], Backend::Native);
    }
}

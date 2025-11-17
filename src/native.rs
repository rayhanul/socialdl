//! Built-in downloader: saves direct media links, or extracts media from a
//! page's Open Graph / Twitter Card meta tags.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::blocking::{Client, Response};
use reqwest::header::CONTENT_TYPE;
use scraper::{Html, Selector};
use url::Url;

const USER_AGENT: &str = concat!(
    "Mozilla/5.0 (X11; Linux x86_64) socialdl/",
    env!("CARGO_PKG_VERSION")
);

/// Meta tags that commonly point at a post's primary media, best first.
const MEDIA_META: &[&str] = &[
    "og:video:secure_url",
    "og:video:url",
    "og:video",
    "twitter:player:stream",
    "og:image:secure_url",
    "og:image:url",
    "og:image",
    "twitter:image",
    "twitter:image:src",
];

fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(120))
        .build()?)
}

fn content_type(resp: &Response) -> String {
    resp.headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn is_media(ct: &str) -> bool {
    ct.starts_with("image/") || ct.starts_with("video/") || ct.starts_with("audio/")
}

pub fn download(url: &Url, out_dir: &Path) -> Result<Vec<PathBuf>> {
    let client = client()?;
    let resp = client.get(url.clone()).send()?.error_for_status()?;
    let ct = content_type(&resp);

    if is_media(&ct) {
        return Ok(vec![save(resp, out_dir, &ct)?]);
    }
    if !ct.contains("html") {
        bail!("unsupported content type `{ct}`");
    }

    let base = resp.url().clone();
    let html = resp.text()?;
    let media = extract_media_urls(&html, &base);
    if media.is_empty() {
        bail!("no public media found in page meta tags");
    }

    let mut saved = Vec::new();
    for m in media {
        let r = client.get(m.clone()).send()?.error_for_status()?;
        let ct = content_type(&r);
        if !is_media(&ct) {
            eprintln!("  skipping {m}: not media ({ct})");
            continue;
        }
        saved.push(save(r, out_dir, &ct)?);
    }
    if saved.is_empty() {
        bail!("page meta tags did not point at downloadable media");
    }
    Ok(saved)
}

/// Collect media URLs from meta tags, resolved against `base`, de-duplicated.
pub fn extract_media_urls(html: &str, base: &Url) -> Vec<Url> {
    let doc = Html::parse_document(html);
    let sel = Selector::parse("meta[content]").unwrap();
    let mut found: Vec<(usize, Url)> = Vec::new();

    for el in doc.select(&sel) {
        let attrs = el.value();
        let key = attrs
            .attr("property")
            .or_else(|| attrs.attr("name"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        let Some(rank) = MEDIA_META.iter().position(|k| *k == key) else {
            continue;
        };
        let Some(u) = attrs.attr("content").and_then(|c| base.join(c.trim()).ok()) else {
            continue;
        };
        if matches!(u.scheme(), "http" | "https") && !found.iter().any(|(_, f)| *f == u) {
            found.push((rank, u));
        }
    }

    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, u)| u).collect()
}

fn extension_for(ct: &str) -> &'static str {
    match ct {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "image/heic" => "heic",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/quicktime" => "mov",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        _ => "bin",
    }
}

/// Make a safe filename from the URL's last path segment.
pub fn filename_for(url: &Url, ct: &str) -> String {
    let stem = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .filter(|s| !s.is_empty())
        .unwrap_or("media");
    let mut name: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(100)
        .collect();
    name = name.trim_start_matches('.').to_string();
    if name.is_empty() {
        name = "media".into();
    }
    if Path::new(&name).extension().is_none() {
        name.push('.');
        name.push_str(extension_for(ct));
    }
    name
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let p = Path::new(name);
    let stem = p.file_stem().unwrap_or_default().to_string_lossy();
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (1..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|c| !c.exists())
        .unwrap()
}

fn save(mut resp: Response, out_dir: &Path, ct: &str) -> Result<PathBuf> {
    fs::create_dir_all(out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
    let path = unique_path(out_dir, &filename_for(resp.url(), ct));
    let mut file = BufWriter::new(
        File::create(&path).with_context(|| format!("creating {}", path.display()))?,
    );
    resp.copy_to(&mut file)?;
    file.flush()?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_ranks_meta_media() {
        let html = r#"<html><head>
            <meta property="og:image" content="/img/cover.jpg">
            <meta property="og:video" content="https://cdn.example.com/v.mp4">
            <meta name="twitter:image" content="/img/cover.jpg">
            <meta property="og:title" content="not media">
            <meta property="og:image" content="javascript:alert(1)">
        </head></html>"#;
        let base = Url::parse("https://example.com/post/1").unwrap();
        let urls: Vec<String> = extract_media_urls(html, &base)
            .into_iter()
            .map(|u| u.to_string())
            .collect();
        assert_eq!(
            urls,
            [
                "https://cdn.example.com/v.mp4",
                "https://example.com/img/cover.jpg"
            ]
        );
    }

    #[test]
    fn filenames_are_sanitized() {
        let u = Url::parse("https://x.com/a/..%2Fevil name?x=1").unwrap();
        let name = filename_for(&u, "image/png");
        assert!(!name.contains('/') && !name.starts_with('.'));
        assert!(name.ends_with(".png"));

        let u = Url::parse("https://x.com/").unwrap();
        assert_eq!(filename_for(&u, "video/mp4"), "media.mp4");
    }

    #[test]
    fn unique_path_avoids_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.jpg"), b"x").unwrap();
        assert_eq!(
            unique_path(dir.path(), "a.jpg"),
            dir.path().join("a (1).jpg")
        );
    }
}

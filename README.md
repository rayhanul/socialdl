# socialdl

A fast Rust command-line tool for downloading **public** photos and videos from social media.

`socialdl` detects which platform a link belongs to and sends it to the best extractor:

| Platform | Primary backend | Fallbacks |
|---|---|---|
| YouTube, TikTok, Facebook, Vimeo | [yt-dlp](https://github.com/yt-dlp/yt-dlp) | gallery-dl → native |
| Instagram, X/Twitter, Reddit, Pinterest, Tumblr, Imgur | [gallery-dl](https://github.com/mikf/gallery-dl) | yt-dlp → native |
| Anything else | native | yt-dlp → gallery-dl |

The **native** backend is built in and needs nothing else. It downloads direct image and video links, and pulls media from a page's Open Graph / Twitter Card tags (`og:video`, `og:image`, …).

## Install

```sh
# Install Rust from https://rustup.rs, then:
cargo install --git https://github.com/rayhanul/socialdl

# Recommended, for full platform coverage:
pipx install yt-dlp gallery-dl
# Optional: ffmpeg, for merging video and audio and for --audio-only
sudo apt install ffmpeg

socialdl doctor   # shows which backends are available
```

## Usage

```sh
socialdl https://www.instagram.com/p/XXXX/
socialdl https://x.com/user/status/123 https://youtu.be/abc -o ~/Videos/social
socialdl -i urls.txt                     # one URL per line, lines starting with # are comments
socialdl --audio-only https://youtu.be/abc
socialdl --playlist https://www.youtube.com/playlist?list=...
socialdl -b native https://example.com/photo.jpg
socialdl -n https://tiktok.com/@u/video/1   # dry run: print what would run
socialdl https://youtu.be/abc -- -f "bv*[height<=720]+ba"   # pass extra args to the backend
```

| Option | Description |
|---|---|
| `-o, --output <DIR>` | Output directory (default `downloads`) |
| `-i, --input-file <FILE>` | Read URLs from a file |
| `-b, --backend <auto\|yt-dlp\|gallery-dl\|native>` | Force a backend (default `auto`) |
| `--audio-only` | Extract audio as mp3 (yt-dlp + ffmpeg) |
| `--playlist` | Download whole playlists (yt-dlp) |
| `-n, --dry-run` | Show commands without downloading |
| `-- <ARGS>` | Pass the remaining arguments to yt-dlp / gallery-dl |

## Instagram posts with multiple photos

Install gallery-dl to download **every** photo and video in an Instagram post, at full resolution:

```sh
pip install gallery-dl            # or: pipx install gallery-dl
socialdl https://www.instagram.com/p/XXXXXXX/
```

Files are saved under `downloads/instagram/<username>/`.

Without gallery-dl, socialdl uses its built-in downloader, which saves only the post's cover image (the first photo).

**Login wall:** Instagram often blocks logged-out downloads, even for public posts. If that happens, pass your browser's login session through to gallery-dl:

```sh
socialdl https://www.instagram.com/p/XXXXXXX/ -- --cookies-from-browser firefox   # or chrome
```

This uses your own account's session. Keep the volume reasonable, because Instagram rate-limits or flags accounts that download a lot.

## Viral posts and the local gallery

`socialdl viral` finds the most-viewed posts for a search or a feed, downloads the top ones as browser-playable MP4 with thumbnails, and records them in `downloads/viral/gallery.json`. `socialdl serve` shows them on a local web page.

```sh
socialdl viral "yt:cute cats"                       # top 10 YouTube videos from this week, by views
socialdl viral "yt:skateboarding" -p today -l 5     # periods: hour, today, week, month, year, all
socialdl viral https://www.youtube.com/@channel/shorts -l 8   # any feed yt-dlp can list, ranked by views
socialdl viral "yt:cooking" --serve                 # download, then open the gallery

socialdl serve --open                               # gallery at http://127.0.0.1:8080
```

The gallery page can also start new fetches. Type a source, pick a period and click **Fetch top posts**.

| Option | Description |
|---|---|
| `-p, --period` | Upload-date window for `yt:` searches (default `week`) |
| `-l, --limit` | How many posts to download (default 10) |
| `--scan` | How many listing entries to rank (default 50) |
| `--min-views` | Skip posts below this view count |
| `--max-duration` | Skip videos longer than this many seconds (default 600, `0` = no limit) |
| `--serve`, `--port` | Start the gallery when done |

Live streams are skipped, because they never finish downloading. The server listens on 127.0.0.1 only, and it rejects requests from other sites.

**YouTube needs a JavaScript runtime.** Current yt-dlp versions need [deno](https://deno.com) to get YouTube video formats. Without it, you see errors like `Requested format is not available` or `HTTP Error 403`. Also keep yt-dlp up to date, because distro packages fall behind:

```sh
pipx install yt-dlp && pipx inject yt-dlp deno   # or install deno from https://deno.com
socialdl doctor
```

## Development

```sh
cargo test
cargo clippy
cargo run -- doctor
```

## Responsible use

This tool is meant for content that is publicly available. Respect each platform's Terms of Service, copyright, and creators' rights. Do not use it to get around privacy settings or access controls, and do not redistribute content you do not have permission to share.

## License

MIT

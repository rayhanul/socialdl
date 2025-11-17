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
cargo install --git https://github.com/<your-user>/socialdl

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

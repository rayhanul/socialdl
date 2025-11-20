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

The gallery page can also start new fetches. Type a source, pick a period and click **Fetch top posts**. To rank several links at once, paste them separated by spaces.

### Instagram

Instagram has no public trending feed, and it only lists a profile's or hashtag's posts to logged-in users. Log in to Instagram in your browser, then pass that session with `--cookies-from-browser`. Posts are ranked by likes. Requires gallery-dl.

```sh
socialdl viral ig:natgeo --cookies-from-browser firefox -p month    # a profile's posts
socialdl viral ig:natgeo/reels --cookies-from-browser chrome        # its reels
socialdl viral "ig:#sunset" --cookies-from-browser firefox -l 5     # a hashtag
socialdl serve --cookies-from-browser firefox   # lets the page fetch Instagram too
```

This uses your own account. A run looks at up to `--scan` posts (default 50), but Instagram rate-limits or flags accounts that pull a lot, so keep runs small and spaced out.

### Facebook

Facebook offers no way to list a Page's videos or see what is trending. Instead, give `socialdl viral` the post links you want to compare. It ranks them by views, downloads the top ones and adds them to the gallery:

```sh
socialdl viral https://www.facebook.com/cnn/videos/10155529876156509/ https://fb.watch/xxxx/ -l 5
socialdl viral -i facebook-links.txt --max-duration 0    # one link per line
```

Public videos usually work without logging in. Add `--cookies-from-browser firefox` for posts that need it. Photo posts are tried with gallery-dl when yt-dlp can't read them. The same link-ranking works for TikTok, X, Instagram post links and anything else yt-dlp supports.

### Excel log of viral posts

Every `viral` run appends one row per downloaded post to `downloads/viral/viral_posts.xlsx`. The file is created on first use. Each platform has its own sheet: **YouTube viral posts**, **Instagram viral posts**, **Facebook viral posts**, and so on for other sites. Each row records:

Recorded at · Post title · Page / channel / account · Views · Reactions / likes · Comments · Shares · Views per day · Uploaded · Duration · Caption · Post link

```sh
socialdl viral -i facebook-links.txt                       # appends to the default workbook
socialdl viral -i facebook-links.txt --excel ~/viral.xlsx  # appends to your own workbook
socialdl excel                                             # add posts downloaded earlier
socialdl excel --file ~/viral.xlsx
```

- **Appending only:** existing rows, other sheets and formatting are kept. Columns are matched by header name, so you can reorder them or add your own (for example "Notes"). Missing columns are added on the right.
- **History:** a post that shows up in a later run gets a new row, so you can see how its views grew. Sort or filter by *Post link* to follow one post.
- **Views per day** is views divided by days since upload. It shows how fast a post spread, not only how big it got.
- What gets filled in depends on the platform:
  - **YouTube:** views, likes, comments and upload date.
  - **Instagram:** likes, upload date and caption.
  - **Facebook:** views, upload date and caption. Facebook doesn't expose reactions, comments or shares to the download tools, so those columns are usually empty.
- A workbook made before YouTube and Instagram were added (`facebook_viral_posts.xlsx`) is still used if it exists.
- Close the file in Excel before a run. Otherwise the update is skipped with a warning, and the downloads still succeed.
- `--no-excel` turns this off.

| Option | Description |
|---|---|
| `-p, --period` | Upload-date window for `yt:` searches and `ig:` feeds (default `week`) |
| `-l, --limit` | How many posts to download (default 10) |
| `--scan` | How many listing entries to rank (default 50) |
| `--min-views` | Skip posts below this view count (likes, for Instagram) |
| `-i, --input-file` | Read more sources from a file |
| `--cookies-from-browser` | Use your browser's login session (Instagram, some Facebook posts) |
| `--max-duration` | Skip videos longer than this many seconds (default 600, `0` = no limit) |
| `--excel <FILE>`, `--no-excel` | Workbook that posts are appended to, one sheet per platform (default `downloads/viral/viral_posts.xlsx`) |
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

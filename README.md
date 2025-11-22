# socialdl

Rust CLI for downloading **public** photos and videos from social media, and for exporting post stats (views, likes, comments, shares) to Excel.

| Platform | Backend | Fallbacks |
|---|---|---|
| YouTube, TikTok, Facebook, Vimeo | [yt-dlp](https://github.com/yt-dlp/yt-dlp) | gallery-dl → native |
| Instagram, X, Reddit, Pinterest, Tumblr, Imgur | [gallery-dl](https://github.com/mikf/gallery-dl) | yt-dlp → native |
| Other | native (direct links, Open Graph tags) | yt-dlp → gallery-dl |

## Install

```sh
cargo install --git https://github.com/rayhanul/socialdl
pipx install yt-dlp gallery-dl   # recommended; keep them updated (pipx upgrade-all)
sudo apt install ffmpeg          # optional, for merging and --audio-only
socialdl doctor                  # check available backends
```

## Download

```sh
socialdl <URL>... [-o DIR]
socialdl -i urls.txt
socialdl --audio-only https://youtu.be/abc
socialdl https://www.instagram.com/<user>/reels/ --browser brave --since 2025-01-01
socialdl https://youtu.be/abc -- -f "bv*[height<=720]+ba"   # extra backend args
```

| Option | Description |
|---|---|
| `-o, --output <DIR>` | Output directory (default `downloads`) |
| `-i, --input-file <FILE>` | Read URLs from a file (`#` = comment) |
| `-b, --backend <auto\|yt-dlp\|gallery-dl\|native>` | Force a backend |
| `--audio-only` | Extract audio as mp3 |
| `--playlist` | Download whole playlists |
| `--browser <NAME>` | Use login cookies from a browser |
| `--since / --until <YYYY-MM-DD>` | Only posts in this date range (inclusive) |
| `-n, --dry-run` | Print commands only |
| `-- <ARGS>` | Pass args to yt-dlp / gallery-dl |

Multi-photo Instagram posts need gallery-dl to get every photo (otherwise only the cover).

## Excel report

`socialdl report` collects post stats without downloading media.

```sh
socialdl report -s "funny cats" -l 50                     # YouTube search, by views
socialdl report <URL>... -i urls.txt                      # posts, channels, profiles
socialdl report https://www.tiktok.com/@user
socialdl report https://www.instagram.com/<user>/reels/ --browser brave \
  --since 2025-01-01 --until 2025-06-30
socialdl report -r videos --reddit-time month             # needs Reddit API keys
socialdl report -s "recipe" -c 5 -o recipes.xlsx          # with top 5 comments
```

| Option | Description |
|---|---|
| `-s, --search <QUERY>` | YouTube search (repeatable); `--sort views\|relevance\|date` |
| `-r, --reddit <SUB>` | Subreddit top posts; `--reddit-time hour\|day\|week\|month\|year\|all` |
| `-l, --limit <N>` | Max posts per source (default 25) |
| `-c, --top-comments <N>` | Fetch top N comments per post (slower) |
| `--browser <NAME>` | Use login cookies from a browser |
| `--since / --until <YYYY-MM-DD>` | Only posts in this date range (inclusive) |
| `--scan <N>` | With dates: recent posts to check per source (default 100) |
| `-o, --output <FILE>` | Output file (default `report.xlsx`) |

**Workbook sheets:**
- **Posts**: title, link, author, followers, post time, duration, views, likes, comments, shares, reactions/score, engagement rate, views per day, title features, tags, top comments.
- **Insights**: per-platform medians, top 25% vs. the rest, posting weekday, common words/tags.
- **Definitions**: how each metric is calculated.

Blank cells mean the platform doesn't expose that metric.

### What each platform provides

| Platform | Login | Works with | Metrics |
|---|---|---|---|
| YouTube | No | videos, channels, playlists, `-s` search | views, likes, comments, followers, tags |
| TikTok | No | videos, profiles | views, likes, comments, shares, followers |
| Instagram | `--browser` | posts, reels, profiles (`/<user>/reels/`) | likes, comments, followers (no views/shares) |
| X | `--browser` | posts, profiles | views, likes, replies, reposts |
| Facebook | `--browser` | single videos/reels only | varies |
| Reddit | API keys | `-r` subreddits, post URLs | score, upvote ratio, comments, crossposts |

Instagram hashtag pages currently don't work.

## Login

- **Browser cookies:** log in to the site in a normal browser window (not incognito), then pass `--browser chrome` (or `firefox`, `brave`, `edge`). Your password is never needed.
- **Reddit:** create a "script" app at <https://www.reddit.com/prefs/apps>, then:
  ```sh
  export REDDIT_CLIENT_ID=...  REDDIT_CLIENT_SECRET=...
  ```
- **Instagram limits:** use a secondary account and keep runs small (`-l 10`–`20`). New accounts get flagged quickly.

## Development

```sh
cargo test && cargo clippy
```

## Responsible use

For public content only. Respect platform terms, copyright, and creators' rights.

## License

MIT

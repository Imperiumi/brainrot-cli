# brainrot-cli

a short-form content scroller that lives in the terminal - tiktok, yt shorts and
reels. scroll with the mouse wheel or the arrow keys. written in rust with `crossterm` + `serde_json` + `toml`.

measured on the release build (linux, 116×34 terminal):

| | |
|---|---|
| binary | ~700 KB |
| RSS while playing a live reel | 3.3 – 3.9 MB, 2 threads (main + one decoder) |
| frames | 12 fps over a 34×60-pixel truecolor video stage (~1000 half-block cells) |
| CPU, playing (12 s sample, 116×34 pty) | brainrot ≈ 1.2 % of one core, ffmpeg ≈ 3 % incl. startup |
| CPU, paused | 0.00 % for brainrot and ffmpeg — the pipeline parks on a full channel |
| per reel | one `yt-dlp` resolve (≈ 2 s, exits before playback), 1–5 sequential metadata probes for UP NEXT |

## How it works

```
feed:    yt-dlp --flat-playlist --dump-single-json <platform url>       → item list
resolve: yt-dlp -f <≤360p> --print url --print http_headers <reel url>  → direct media URL + headers
play:    ffmpeg -headers … -i <media URL> -f rawvideo rgb24 pipe:1      → frames
render:  cell buffer, '▀' half-blocks (fg = top pixel, bg = bottom), diff-flush per frame
```

- **yt-dlp is not kept alive.** yt-dlp resolves the reel to a direct media URL
  (and the HTTP headers YouTube wants) in one short process; ffmpeg then pulls
  the media itself. The steady-state children during playback are just
  brainrot (≈4 MB) and ffmpeg (≈1–3 % of one core incl. startup, one thread) — no Python downloader
  sitting in the pipeline for the length of the video.

- **playback is on demand.** the decoder thread pushes frames into a bounded
  channel of two; the UI pulls one per tick. When the UI is busy (or paused) the
  channel fills and `ffmpeg` blocks on its pipe, so no frames are decoded that
  are not shown. Paused really means paused.
- **nothing is written to disk.** streams go pipe-to-pipe, no temp files.
- **sim fallback.** a reel that cannot be streamed (offline, yt-dlp broken,
  login missing, extractor changed) switches to an in-process procedural reel —
  plasma, orbiting blobs, glitch bursts, all seeded from the reel id. the scroll
  never stalls. the same generator powers the built-in demo feed (`d` / `--demo`).
- **metadata is lazy and sequential.** Flat playlist entries often carry only id
  + title; once a reel starts, one worker thread asks yt-dlp for
  author/length/views/likes for the playing reel and the next few in UP NEXT,
  one at a time. Best effort: a failure leaves placeholders in place.
- **Autoplay** (on by default) advances when the decoder reaches the end of the
  reel; `a` toggles it. With it off the clip stops on its last frame
  (`ENDED — space replays`).

## Install

Linux and macOS:

```sh
curl -fsSL https://raw.githubusercontent.com/Imperiumi/brainrot-cli/main/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/Imperiumi/brainrot-cli/main/install.ps1 | iex
```

The installers pull in everything the app needs — `yt-dlp`, `ffmpeg`, `node`,
and the Rust toolchain if it is missing — then build from source and install
the binary plus `texts.toml`. On Linux they detect apt, dnf, pacman, zypper or
apk; on macOS they use Homebrew, falling back to the standalone yt-dlp binary
if no package has it; on Windows they use winget (and the MSVC Build Tools if
needed for Rust). The binary lands in `~/.local/bin` on Unix and
`%LOCALAPPDATA%\Programs\brainrot` on Windows, with `texts.toml` seeded into
the config directory so it stays editable.

Useful overrides: `BRAINROT_BIN_DIR` / `BRAINROT_INSTALL_DIR`,
`BRAINROT_CONFIG_DIR`, `BRAINROT_SKIP_DEPS=1` (skip dependency install),
`BRAINROT_REPO_URL`. Running the script from inside a checkout builds that
checkout instead of cloning `main`.

## Requirements

| tool | role | needed for |
|---|---|---|
| `yt-dlp` | feed listing, stream extraction, login probe | live feeds |
| `ffmpeg` | decode raw RGB frames | live playback |
| `node` | yt-dlp's JS challenge runtime on YouTube | most YouTube streams |

The install scripts set these up automatically. Running from a manual build,
install them with your package manager (or skip them: the demo feed and the
sim fallback need none of them).

## Build

```sh
cargo build --release
# binary: target/release/brainrot  (or target/release/brainrot.exe on Windows)
```

## Run

```sh
brainrot                      # opens the last used platform
brainrot -p tiktok            # start on TikTok
brainrot -p instagram
brainrot --demo               # offline procedural demo feed, no network
brainrot --check              # print config, accounts, tools, RSS and exit
brainrot --help
```

Options: `-p/--platform youtube|tiktok|instagram`, `--demo`, `--fps 4-24`
(default 12), `--target <tag|@handle|url>`, `--check`, `-h`, `-V`.

## Keys

| key | action |
|---|---|
| `↑` `↓` / `k` `j` / mouse wheel | scroll reels (wraps) |
| `PgUp` `PgDn` / `Home` `End` / `g` `G` | jump 3 / jump to ends |
| `←` `→` / `Tab` `Shift-Tab` / `1` `2` `3` | switch platform (YouTube / TikTok / Instagram) |
| `space` | pause / resume; replays when a clip ended |
| `a` | toggle autoplay (advance when a reel ends) |
| `f` | like / unlike (persisted) |
| `b` | bookmark / unbookmark (persisted with URL) |
| `o` | open the current reel in the desktop browser |
| `l` | login manager |
| `t` | set feed target for the current platform |
| `r` | reload feed from yt-dlp |
| `d` | load the built-in demo feed for the current platform |
| `?` | help overlay |
| `q` / `Esc` / `Ctrl-C` | quit |

## Platforms and targets

Each platform keeps its own feed, selected reel and scroll position.

| platform | default target | accepts |
|---|---|---|
| YouTube Shorts | `brainrot` → `youtube.com/hashtag/brainrot/shorts` | hashtag, `@handle`, full URL |
| TikTok | `brainrot` → `tiktok.com/tag/brainrot` | hashtag, full URL |
| Instagram Reels | `brainrot` → `instagram.com/explore/tags/brainrot/` | `#tag`, `@handle`, full URL |

`t` opens a prompt to change the target; it is saved to the config and the feed
reloads. Invalid URLs / broken extractors show a **FEED UNAVAILABLE** card with
the actual yt-dlp reason, plus `l` (login), `d` (demo) and `r` (retry).

## Login manager (`l`)

Per platform, pick a method and run **Test & Save login**:

| method | yt-dlp flag | notes |
|---|---|---|
| no login | — | anonymous / public feeds |
| browser cookies | `--cookies-from-browser <browser>` | firefox, chrome, chromium, brave, edge, zen — reads cookies from your local browser profile (log in to the site there first) |
| cookies.txt file | `--cookies <path>` | Netscape-format cookie jar |
| username + password | `--username` / `--password` | TikTok / Instagram; masked on screen |

Test runs a real one-item feed probe for that platform with those credentials
(35 s timeout). On success the account gets a green `●` in the header and the
left panel, the probe title is shown, and the live feed is refetched with the
new credentials. On failure the error is shown verbatim and the account stays
`configured, unverified`. Nothing is marked verified without a passing probe.

Credentials live in the config file, written with mode `0600` on Unix.
Password login stores the password in that file in plain text (yt-dlp needs it
to pass `--password`); prefer browser cookies or a cookies file if that matters.

## Config

`<config dir>/brainrot/config.json` — on Linux `~/.config/brainrot/config.json`,
on Windows `%APPDATA%\brainrot\config.json`. Override with `BRAINROT_CONFIG`.
A corrupt file is renamed to `config.json.bak` and defaults are used.

```json
{
  "version": 1,
  "platform": "youtube",
  "fps": 12,
  "autoplay": true,
  "targets": { "youtube": "brainrot", "tiktok": "brainrot", "instagram": "brainrot" },
  "accounts": {
    "youtube":   { "method": { "kind": "none" }, "verified": false, "note": "" },
    "tiktok":    { "method": { "kind": "browser", "browser": "firefox" }, "verified": true, "note": "\"some reel\"" },
    "instagram": { "method": { "kind": "cookies_file", "path": "/home/me/cookies.txt" }, "verified": false, "note": "..." }
  },
  "liked": ["abc123"],
  "bookmarks": [
    { "id": "abc123", "platform": "youtube", "title": "…", "author": "@someone", "url": "https://…" }
  ]
}
```

`method.kind` is one of `none`, `browser` (`browser`), `cookies_file` (`path`),
`password` (`username`, `password`).

## Texts

Every user-facing string — labels, hints, errors, demo reel titles, CLI help —
lives in `texts.toml` at the project root and is loaded at runtime. Edit it and
restart; no rebuild needed. Lookup order:

1. `BRAINROT_TEXTS` (explicit file path)
2. `./texts.toml` in the working directory
3. `<config dir>/brainrot/texts.toml` — the editable copy seeded by the installer
4. `texts.toml` next to the binary
5. the copy embedded in the binary (fallback for missing files and missing keys)

Strings use `{name}` placeholders (`{platform}`, `{error}`, `{elapsed}`…). A
malformed or unreadable override falls back to the embedded copy and prints a
single warning on stderr; it never stops the app. `shortcuts.keys_panel`,
`shortcuts.tips` and `help.lines` are string arrays, and key rows use
`key|description`. Deleting the file entirely is fine.

## Layout

```
src/main.rs    CLI, --check, module wiring
src/config.rs  config, Platform, LoginMethod, targets, saved items, atomic 0600 save
src/feed.rs    feed URLs, yt-dlp JSON parsing, demo feeds
src/ytdlp.rs   tool lookup, auth/base args, timeout runner, login probe, metadata, RSS
src/player.rs  yt-dlp resolve → ffmpeg decode pipeline, bounded frame channel, process-group teardown
src/sim.rs     procedural reel renderer (sim fallback + demo)
src/render.rs  RGB cell buffer, half-block blitter, row-diff ANSI flush
src/width.rs   display-width, ellipsize, word-wrap
src/app.rs     state machine: input, playback, feed workers, login manager
src/ui.rs      header, panels, video stage, caption, progress, overlays
src/text.rs    texts.toml loader, embedded fallback, placeholder rendering
texts.toml     all user-facing copy
install.sh     Linux/macOS installer (deps + build + install)
install.ps1    Windows installer (winget deps + build + install)
```

## Tests

```sh
cargo test
```

44 unit tests cover text-store loading/overlay/fallback/placeholders, URL building, feed JSON parsing (including malformed input),
width/ellipsize/wrap, cell diffing and wide-char overwrite, half-block blitting,
sim determinism/termination, auth-arg mapping, metadata parsing, process timeout
and teardown, ffmpeg header building, scrolling + wrap, mouse-wheel events, platform isolation, paused
playback, autoplay/clip end, like/bookmark, login summaries, config defaults and
layout bounds.

## Known limits

- **TikTok and Instagram extractors in yt-dlp (2026.12) are marked broken
  without login**: anonymous requests fail with `No working app info is
  available` / `Unable to extract data`. The app reports that verbatim. With
  browser cookies, a cookies file or credentials the probe goes through if
  yt-dlp's extractor works for that account; otherwise use `d`/`--demo` or
  point the target at a working URL.
- Video is muted — terminals have no audio path here.
- Truecolor (24-bit) terminal required for video colours; block characters
  need a font with `▀ ━ │ ╭ ╮`.
- The half-block stage caps at 72 columns × 64 rows (128 px tall) to bound CPU.
- On Windows, child processes are killed with `taskkill /T /F`; process-group
  kill is Unix-only.
- `rss` in the vitals panel is Linux-only (`n/a` elsewhere).

## License

GPL-3.0-or-later — see [LICENSE](LICENSE).

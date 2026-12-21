# brainrot-cli

a short-form content scroller that lives in the terminal — TikTok, YouTube Shorts
and Instagram Reels, with sound. scroll with the mouse wheel or the arrow keys.
written in Rust with `crossterm` + `serde_json` + `toml`.

measured on the release build (Linux, 116×34 terminal):

| | |
|---|---|
| binary | ~700 KB |
| RSS while playing a live reel | 3.3 – 3.9 MB, 2 threads (main + one decoder) |
| frames | 12 fps over a 34×60-pixel truecolor video stage (~1000 half-block cells) |
| CPU, playing (12 s sample, 116×34 pty) | brainrot ≈ 1.2 % of one core, ffmpeg ≈ 3 % incl. startup |
| CPU, paused | 0.00 % for brainrot and ffmpeg — the pipeline parks on a full channel |
| per reel | one `yt-dlp` resolve (≈ 3 s at 360p, video + audio + metadata, exits before playback); the next 4 reels resolve in parallel in the background so scrolling is instant |
| `brainrothq` profile | 1080p source, 24 fps, lanczos scaling — the same pipeline, heavier decode |

## install

three ways in: the one-line installer (linux, macOS, windows), a manual build
from source, or a plain `cargo build` if you already have the toolchain.
the installers pull in everything the app needs — `yt-dlp`, `ffmpeg`, `mpv`,
`node`, and the Rust toolchain if it is missing — then build from source and
install both binaries (`brainrot` and the high-quality `brainrothq`) plus
`texts.toml`.

### linux

**one-liner (recommended):**

```sh
curl -fsSL https://raw.githubusercontent.com/Imperiumi/brainrot-cli/main/install.sh | sh
```

**manual, from source:**

```sh
# 1. dependencies — use whichever package manager you have
sudo apt-get install -y yt-dlp ffmpeg mpv nodejs build-essential   # debian / ubuntu
sudo dnf install -y yt-dlp ffmpeg mpv nodejs gcc                   # fedora / rhel
sudo pacman -S --needed yt-dlp ffmpeg mpv nodejs base-devel        # arch / cachyos
sudo zypper install -y yt-dlp ffmpeg mpv nodejs gcc                # opensuse
sudo apk add yt-dlp ffmpeg mpv nodejs build-base                   # alpine

# 2. rust toolchain, if you don't have cargo yet
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
. "$HOME/.cargo/env"

# 3. build and install
git clone https://github.com/Imperiumi/brainrot-cli.git
cd brainrot-cli
cargo build --release --locked
install -Dm755 target/release/brainrot ~/.local/bin/brainrot
install -Dm755 target/release/brainrot ~/.local/bin/brainrothq
install -Dm644 texts.toml "${XDG_CONFIG_HOME:-$HOME/.config}/brainrot/texts.toml"
```

the installer detects apt-get, dnf, pacman, zypper or apk and does all of the
above for you. if your package manager has no yt-dlp package it downloads the
official standalone release binary into `~/.local/bin`. mpv is installed for
audio; if that fails, ffplay (shipped with ffmpeg) takes over.

### macOS

**one-liner (recommended):**

```sh
curl -fsSL https://raw.githubusercontent.com/Imperiumi/brainrot-cli/main/install.sh | sh
```

**manual, from source:**

```sh
# 1. dependencies (Homebrew) + xcode command line tools for the C linker
xcode-select --install
brew install yt-dlp ffmpeg mpv node

# 2. rust toolchain, if you don't have cargo yet
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
. "$HOME/.cargo/env"

# 3. build and install (same paths as linux)
git clone https://github.com/Imperiumi/brainrot-cli.git
cd brainrot-cli
cargo build --release --locked
install -Dm755 target/release/brainrot ~/.local/bin/brainrot
install -Dm755 target/release/brainrot ~/.local/bin/brainrothq
install -Dm644 texts.toml "${XDG_CONFIG_HOME:-$HOME/.config}/brainrot/texts.toml"
```

the installer uses Homebrew; if no package is available it falls back to the
standalone yt-dlp binary.

### windows

**one-liner (recommended, PowerShell 5.1+):**

```powershell
irm https://raw.githubusercontent.com/Imperiumi/brainrot-cli/main/install.ps1 | iex
```

**manual, from source:**

```powershell
# 1. dependencies via winget
winget install --id Gyan.FFmpeg --exact
winget install --id yt-dlp.yt-dlp --exact
winget install --id OpenJS.NodeJS.LTS --exact
winget install --id mpv-player.mpv-CI.MSVC --exact   # or mpv-player.mpv

# rust needs the MSVC build tools once
winget install --id Microsoft.VisualStudio.2022.BuildTools --exact
# then install rustup from https://win.rustup.rs, open a new terminal

# 2. build and install
git clone https://github.com/Imperiumi/brainrot-cli.git
cd brainrot-cli
cargo build --release --locked
mkdir "$env:LOCALAPPDATA\Programs\brainrot"
copy target\release\brainrot.exe "$env:LOCALAPPDATA\Programs\brainrot\brainrot.exe"
copy target\release\brainrot.exe "$env:LOCALAPPDATA\Programs\brainrot\brainrothq.exe"
copy texts.toml "$env:LOCALAPPDATA\Programs\brainrot\texts.toml"
copy texts.toml "$env:APPDATA\brainrot\texts.toml"
# add %LOCALAPPDATA%\Programs\brainrot to your user PATH, then open a new terminal
```

the installer uses winget for `ffmpeg`, `yt-dlp`, `node` and `mpv` (package ids
`Gyan.FFmpeg`, `yt-dlp.yt-dlp`, `OpenJS.NodeJS.LTS`, and `mpv-player.mpv-CI.MSVC`
or `mpv-player.mpv`), installs Rust via rustup if needed, and adds the install
directory to your user PATH. ffmpeg's `ffplay` works as an audio fallback if
mpv is not available.

### install locations

| OS | binary | editable `texts.toml` |
|---|---|---|
| Linux / macOS | `~/.local/bin/brainrot`, `~/.local/bin/brainrothq` | `${XDG_CONFIG_HOME:-~/.config}/brainrot/texts.toml` |
| Windows | `%LOCALAPPDATA%\Programs\brainrot\brainrot.exe`, `brainrothq.exe` | `%APPDATA%\brainrot\texts.toml` |

a copy of `texts.toml` is also placed next to the binary as a fallback.

### installer overrides

| variable | effect |
|---|---|
| `BRAINROT_BIN_DIR` (Unix) / `BRAINROT_INSTALL_DIR` (Windows) | where the binary goes |
| `BRAINROT_CONFIG_DIR` (Unix) | where the editable `texts.toml` is seeded |
| `BRAINROT_SKIP_DEPS=1` | skip dependency installation, only build + install |
| `BRAINROT_REPO_URL` | git URL to clone when not run from a checkout |

running the script from inside a checkout builds that checkout instead of
cloning `main`.

## how it works

```
feed:    yt-dlp --flat-playlist --dump-single-json <platform url>       → item list
         (tiktok hashtags: public web tag feed → items already carry a direct play URL)
resolve: yt-dlp -f <≤360p video>+<audio> --print urls/headers/meta      → video URL + audio URL + metadata
play:    ffmpeg -headers … -i <video URL> -f rawvideo rgb24 pipe:1      → frames
audio:   <audio URL> → mpv (IPC) / ffplay
render:  cell buffer, '▀' half-blocks (fg = top pixel, bg = bottom), diff-flush per frame
```

- **yt-dlp is not kept alive.** one short yt-dlp process resolves a reel to its
  direct video URL, its audio URL and its metadata; ffmpeg and mpv then pull
  the media themselves. the steady-state children during playback are just
  brainrot (≈4 MB), ffmpeg (≈1–3 % of one core incl. startup, one thread) and
  mpv — no Python downloader sitting in the pipeline for the length of the video.
  YouTube needs `--remote-components ejs:github` so yt-dlp can fetch its JS
  challenge solver; without it YouTube reports the reel as bot-gated.
- **prefetch.** the next 4 reels on the current platform are resolved ahead of
  time by a small background worker pool (3 at a time), so scrolling lands on a
  reel that is already resolved and starts decoding immediately. the cache is
  dropped on reload, platform switch or login change. tiktok hashtags from the
  web feed already carry a direct muxed play URL, so those reels skip the
  resolve step entirely.
- **playback is on demand.** the decoder thread pushes frames into a bounded
  channel of two; the UI pulls one per tick. when the UI is busy (or paused) the
  channel fills and `ffmpeg` blocks on its pipe, so no frames are decoded that
  are not shown. paused really means paused.
- **nothing is written to disk.** streams go pipe-to-pipe, no temp files.
- **sim fallback.** a reel that cannot be streamed (offline, yt-dlp broken,
  login missing, extractor changed) switches to an in-process procedural reel —
  plasma, orbiting blobs, glitch bursts, all seeded from the reel id. the scroll
  never stalls. the same generator powers the built-in demo feed (`d` / `--demo`).
- **audio is a separate player process.** the same resolve that picks the
  video stream also picks an audio stream (or reuses the muxed URL when the
  stream is progressive), played by
  `mpv` (preferred: paused, muted and stopped over its JSON IPC socket) or
  `ffplay` (fallback, ships with ffmpeg: pause stops it, resume restarts it at
  the paused position). playback is muted by default only if you muted it; `m`
  toggles mute, `+` / `-` (or `=` / `_`) changes volume in 5 % steps, and both
  are saved in config. `--mute` starts muted. reels
  with no audio track, the sim fallback and the demo feed stay silent. audio is
  best-effort: if the audio resolve or player fails, video still plays and a
  status note explains why.
- **metadata rides along with the resolve.** flat playlist entries often carry
  only id + title; the resolve that produces the stream URLs also returns
  author/length/views/likes, and prefetched reels fill their metadata in before
  they even come up. best effort: a failure leaves placeholders in place.
- **autoplay** (on by default) advances when the decoder reaches the end of the
  reel; `a` toggles it. with it off the clip stops on its last frame
  (`ENDED — space replays`).

## requirements

| tool | role | needed for |
|---|---|---|
| `yt-dlp` | feed listing, stream extraction, login probe | live feeds |
| `ffmpeg` | decode raw RGB frames to the terminal | live playback |
| `mpv` | play the audio track (paused/muted over IPC) | live sound — preferred |
| `ffplay` | audio fallback, ships with `ffmpeg` | live sound — fallback |
| `node` | yt-dlp's JS challenge runtime on YouTube (with the `ejs:github` solver yt-dlp downloads on first use) | YouTube streams |

the install scripts set these up automatically. running a manual build, install
them with your package manager (or skip them: the demo feed and the sim
fallback need none of them).

## build

```sh
cargo build --release
# binary: target/release/brainrot  (or target/release/brainrot.exe on Windows)
```

## run

```sh
brainrot                      # opens the last used platform
brainrot -p tiktok            # start on TikTok
brainrot -p instagram
brainrot --demo               # offline procedural demo feed, no network
brainrot --check              # print config, accounts, tools, RSS and exit
brainrot --help
```

options: `-p/--platform youtube|tiktok|instagram`, `--demo`, `--fps 4-24`
(default 12), `--target <tag|@handle|url>`, `--mute`, `--hq`, `--check`, `-h`, `-V`.

### high-quality profile (`brainrothq`)

`brainrothq` is the same binary under a second name, installed alongside
`brainrot`. it runs the high-quality profile:

- prefers 1080p mp4 video + m4a audio (falls back 720p → 480p → best)
- 24 fps default (stored as `hq_fps` in the shared config, separate from the
  standard binary's `fps`; `--fps` overrides it)
- `lanczos` scaling in ffmpeg instead of `fast_bilinear`

```sh
brainrothq                    # high-quality mode, last used platform
brainrothq -p youtube         # same flags as brainrot
brainrot --hq                 # same profile without the second name
```

both names share `config.json` (logins, targets, likes, bookmarks, volume), so
there is nothing extra to set up. expect higher CPU/bandwidth use than the
standard 360p / 12 fps profile.

## keys

| key | action |
|---|---|
| `↑` `↓` / `k` `j` / mouse wheel | scroll reels (wraps) |
| `PgUp` `PgDn` / `Home` `End` / `g` `G` | jump 3 / jump to ends |
| `←` `→` / `Tab` `Shift-Tab` / `1` `2` `3` | switch platform (YouTube / TikTok / Instagram) |
| `space` | pause / resume; replays when a clip ended |
| `a` | toggle autoplay (advance when a reel ends) |
| `m` | mute / unmute audio (persisted) |
| `+` `-` / `=` `_` | volume up / down by 5 % (persisted) |
| `f` | like / unlike (persisted) |
| `b` | bookmark / unbookmark (persisted with URL) |
| `o` | open the current reel in the desktop browser |
| `l` | login manager |
| `t` | set feed target for the current platform |
| `r` | reload feed from yt-dlp |
| `d` | load the built-in demo feed for the current platform |
| `?` | help overlay |
| `q` / `Esc` / `Ctrl-C` | quit |

## platforms and targets

each platform keeps its own feed, selected reel and scroll position.

| platform | default target | accepts |
|---|---|---|
| YouTube Shorts | `brainrot` → `youtube.com/hashtag/brainrot/shorts` | hashtag, `@handle`, full URL |
| TikTok | `brainrot` → `tiktok.com/tag/brainrot` | hashtag, full URL |
| Instagram Reels | `brainrot` → `instagram.com/explore/tags/brainrot/` | `#tag`, `@handle`, full URL |

`t` opens a prompt to change the target; it is saved to the config and the feed
reloads. invalid URLs / broken extractors show a `FEED UNAVAILABLE` card with
the actual yt-dlp reason, plus `l` (login), `d` (demo) and `r` (retry).

## login manager (`l`)

per platform, pick a method and run **Test & Save login**:

| method | yt-dlp flag | notes |
|---|---|---|
| no login | — | anonymous / public feeds |
| browser cookies | `--cookies-from-browser <browser>` | firefox, floorp, zen, chrome, chromium, brave, edge — reads cookies from your local browser profile (log in to the site there first) |
| cookies.txt file | `--cookies <path>` | Netscape-format cookie jar |
| username + password | `--username` / `--password` | TikTok / Instagram; masked on screen |

test runs a real one-item feed probe for that platform with those credentials
(35 s timeout). on success the account gets a green `●` in the header and the
left panel, the probe title is shown, and the live feed is refetched with the
new credentials. on failure the error is shown verbatim and the account stays
`configured, unverified`. nothing is marked verified without a passing probe.

credentials live in the config file, written with mode `0600` on Unix.
password login stores the password in that file in plain text (yt-dlp needs it
to pass `--password`); prefer browser cookies or a cookies file if that matters.

## config

`<config dir>/brainrot/config.json` — on Linux `~/.config/brainrot/config.json`,
on macOS `~/Library/Application Support/brainrot/config.json`, on Windows
`%APPDATA%\brainrot\config.json`. override with `BRAINROT_CONFIG`.
a corrupt file is renamed to `config.json.bak` and defaults are used.

```json
{
  "version": 1,
  "platform": "youtube",
  "fps": 12,
  "autoplay": true,
  "mute": false,
  "volume": 100,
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

## texts

every user-facing string — labels, hints, errors, demo reel titles, CLI help —
lives in `texts.toml` at the project root (or next to the binary / in the config
dir after install) and is loaded at runtime. edit it and restart; no rebuild
needed. lookup order:

1. `BRAINROT_TEXTS` (explicit file path)
2. `./texts.toml` in the working directory
3. `<config dir>/brainrot/texts.toml` — the editable copy seeded by the installer
4. `texts.toml` next to the binary
5. the copy embedded in the binary (fallback for missing files and missing keys)

strings use `{name}` placeholders (`{platform}`, `{error}`, `{elapsed}`…). a
malformed or unreadable override falls back to the embedded copy and prints a
single warning on stderr; it never stops the app. `shortcuts.keys_panel`,
`shortcuts.tips` and `help.lines` are string arrays, and key rows use
`key|description`. deleting the file entirely is fine.

## layout

```
src/main.rs    CLI, --check, module wiring
src/config.rs  config, Platform, LoginMethod, targets, saved items, atomic 0600 save
src/feed.rs    feed URLs, yt-dlp JSON parsing, demo feeds
src/ytdlp.rs   tool lookup, auth/base args, timeout runner, login probe, metadata, RSS
src/player.rs  yt-dlp resolve → ffmpeg decode pipeline, bounded frame channel, process-group teardown
src/audio.rs   mpv (IPC: pause/mute/quit) and ffplay (restart-at-position) audio players
src/sim.rs     procedural reel renderer (sim fallback + demo)
src/render.rs  RGB cell buffer, half-block blitter, row-diff ANSI flush
src/width.rs   display-width, ellipsize, word-wrap
src/app.rs     state machine: input, playback, feed workers, login manager
src/ui.rs      header, panels, video stage, caption, progress, overlays
src/text.rs    texts.toml loader, embedded fallback, placeholder rendering
texts.toml     all user-facing copy
install.sh     linux/macOS installer (deps + build + install)
install.ps1    windows installer (winget deps + build + install)
```

## tests

```sh
cargo test
```

58 unit tests cover text-store loading/overlay/fallback/placeholders, audio
format selection / IPC path / header joining / mute state / volume clamping, URL
building, feed JSON parsing (including malformed input), width/ellipsize/wrap,
cell diffing and wide-char overwrite, half-block blitting, sim
determinism/termination, auth-arg mapping, metadata parsing, process timeout
and teardown, ffmpeg header building, scrolling + wrap, mouse-wheel events,
platform isolation, paused playback, autoplay/clip end, like/bookmark, login
summaries, config defaults and layout bounds, tiktok web-feed parsing, resolve
cache bookkeeping, hq profile selection and yt-dlp base flags.

## known limits

- **TikTok and Instagram extractors in yt-dlp (2026.12) are marked broken**:
  yt-dlp's own requests fail with `No working app info is available` /
  `Unable to extract data`. TikTok **hashtag** feeds therefore use a public web
  tag feed (tikwm) as the primary source and come back with direct play URLs;
  TikTok profile URLs, single-video URLs and other targets still go through
  yt-dlp and need its extractor to work (cookies or credentials may help).
  Instagram relies on yt-dlp alone; when it fails the app reports the reason
  verbatim — use `d`/`--demo` or point the target at a working URL.
- audio goes through an external player (`mpv`, else `ffplay`); with neither
  installed the app runs silent and the vitals panel shows `audio off`. pause
  and mute are instant with mpv; the ffplay fallback restarts at the paused
  position on resume, so sync can drift by a fraction of a second.
- truecolor (24-bit) terminal required for video colours; block characters
  need a font with `▀ ━ │ ╭ ╮`.
- the half-block stage caps at 72 columns × 64 rows (128 px tall) to bound CPU.
- on Windows, child processes are killed with `taskkill /T /F`; process-group
  kill is Unix-only.
- `rss` in the vitals panel is Linux-only (`n/a` elsewhere).

## license

GPL-3.0-or-later — see [LICENSE](LICENSE).

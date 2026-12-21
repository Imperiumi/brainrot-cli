//! Feed model. A feed is fetched by yt-dlp (`--flat-playlist --dump-single-json`),
//! parsed into `Item`s, and handed to the UI thread. The built-in demo feed uses
//! the same `Item` shape with `sim_dur` set, so nothing downstream cares whether
//! a reel is real or procedural.

use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use crate::config::{Accounts, Platform};
use crate::text;
use crate::ytdlp;

#[derive(Clone, Debug)]
pub struct Item {
    pub id: String,
    pub platform: Platform,
    pub title: String,
    pub author: String,
    pub url: String,
    pub duration: Option<f64>,
    pub views: Option<u64>,
    pub likes: Option<u64>,
    /// Some(seconds) marks a built-in procedural reel: no network, no decoder.
    pub sim_dur: Option<f32>,
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Turn a platform target (tag, handle, or full URL) into the URL yt-dlp reads.
pub fn build_url(platform: Platform, target: &str) -> String {
    let t = target.trim();
    if t.starts_with("http://") || t.starts_with("https://") {
        return t.to_string();
    }
    match platform {
        Platform::Youtube => {
            let tag = t.trim_start_matches(['#', '@']);
            let tag = if tag.is_empty() { "brainrot" } else { tag };
            format!("https://www.youtube.com/hashtag/{}/shorts", url_encode(tag))
        }
        Platform::Tiktok => {
            let tag = t.trim_start_matches(['#', '@']);
            let tag = if tag.is_empty() { "brainrot" } else { tag };
            format!("https://www.tiktok.com/tag/{}", url_encode(tag))
        }
        Platform::Instagram => {
            if let Some(tag) = t.strip_prefix('#') {
                format!(
                    "https://www.instagram.com/explore/tags/{}/",
                    url_encode(tag)
                )
            } else if t.is_empty() {
                "https://www.instagram.com/explore/tags/brainrot/".to_string()
            } else if let Some(handle) = t.strip_prefix('@') {
                format!("https://www.instagram.com/{}/", url_encode(handle))
            } else {
                format!("https://www.instagram.com/explore/tags/{}/", url_encode(t))
            }
        }
    }
}

/// Short human label for a target, used in the UI.
pub fn target_label(platform: Platform, target: &str) -> String {
    let t = target.trim();
    if t.starts_with("http://") || t.starts_with("https://") {
        return crate::width::ellipsize(t, 28);
    }
    match platform {
        Platform::Youtube => format!("#{}", if t.is_empty() { "brainrot" } else { t }),
        Platform::Tiktok => format!("#{}", if t.is_empty() { "brainrot" } else { t }),
        Platform::Instagram => {
            if let Some(handle) = t.strip_prefix('@') {
                format!("@{}", handle)
            } else {
                let tag = t.trim_start_matches('#');
                format!("#{}", if tag.is_empty() { "brainrot" } else { tag })
            }
        }
    }
}

#[derive(Deserialize, Default)]
struct RawEntry {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    webpage_url: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    uploader: Option<String>,
    #[serde(default)]
    creator: Option<String>,
    #[serde(default)]
    uploader_id: Option<String>,
    #[serde(default)]
    view_count: Option<u64>,
    #[serde(default)]
    like_count: Option<u64>,
}

#[derive(Deserialize, Default)]
struct RawPlaylist {
    #[serde(default)]
    entries: Option<Vec<Option<RawEntry>>>,
}

fn clean_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = false;
    for c in s.chars() {
        let c = if c == '\n' || c == '\r' || c == '\t' {
            ' '
        } else {
            c
        };
        if c.is_control() {
            continue;
        }
        if c == ' ' {
            if last_space {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        out.push(c);
    }
    out.trim().to_string()
}

/// Placeholder author used while metadata has not resolved yet.
pub fn unknown_author() -> String {
    text::get("metadata.unknown_author").to_string()
}

fn clean_author(raw: Option<&str>) -> String {
    let name = raw.map(|s| s.trim()).unwrap_or("");
    let name = name.trim_start_matches('@').trim();
    if name.is_empty() {
        unknown_author()
    } else {
        format!("@{}", clean_text(name))
    }
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Parse the JSON emitted by `yt-dlp --flat-playlist --dump-single-json`.
pub fn parse_feed_json(text: &str, platform: Platform, limit: usize) -> Result<Vec<Item>, String> {
    let pl: Option<RawPlaylist> = serde_json::from_str(text.trim())
        .map_err(|e| text::fmt("errors.feed_bad_json", &[("error", &e.to_string())]))?;
    let Some(pl) = pl else {
        return Err(text::get("errors.feed_no_playlist").to_string());
    };
    let entries = pl.entries.unwrap_or_default();
    let mut items: Vec<Item> = Vec::new();
    for raw in entries.into_iter().flatten() {
        let id = non_empty(raw.id.clone())
            .or_else(|| non_empty(raw.url.clone()))
            .unwrap_or_default();
        let url = non_empty(raw.url.clone())
            .or_else(|| non_empty(raw.webpage_url.clone()))
            .unwrap_or_default();
        if raw.id.is_none() && url.is_empty() {
            continue;
        }
        let mut url = url;
        if !(url.starts_with("http://") || url.starts_with("https://")) && !id.is_empty() {
            // Some flat entries only carry an id; rebuild the canonical URL.
            match platform {
                Platform::Youtube => url = format!("https://www.youtube.com/shorts/{id}"),
                Platform::Instagram => url = format!("https://www.instagram.com/reel/{id}/"),
                Platform::Tiktok => {}
            }
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            continue;
        }
        // YouTube hashtag pages also list long-form videos; shorts only.
        if platform == Platform::Youtube {
            if let Some(d) = raw.duration {
                if d > 180.0 || d < 1.0 {
                    continue;
                }
            }
            if url.contains("/watch?") && raw.duration.map(|d| d > 180.0).unwrap_or(false) {
                continue;
            }
        }
        let title_raw = non_empty(raw.title.clone()).unwrap_or_default();
        let title = if title_raw.is_empty() {
            text::get("metadata.untitled_reel").to_string()
        } else {
            clean_text(&title_raw)
        };
        let author = clean_author(
            raw.uploader
                .as_deref()
                .or(raw.creator.as_deref())
                .or(raw.channel.as_deref())
                .or(raw.uploader_id.as_deref()),
        );
        let id = if id.is_empty() {
            url.rsplit('/')
                .find(|s| !s.is_empty())
                .unwrap_or("reel")
                .to_string()
        } else {
            id
        };
        if items.iter().any(|it| it.id == id) {
            continue;
        }
        items.push(Item {
            id,
            platform,
            title,
            author,
            url,
            duration: raw.duration.filter(|d| *d > 0.0),
            views: raw.view_count,
            likes: raw.like_count,
            sim_dur: None,
        });
        if items.len() >= limit {
            break;
        }
    }
    Ok(items)
}

/// Title of the first entry in a flat-playlist JSON dump; used by login probes.
pub fn first_entry_title(text: &str) -> Option<String> {
    let pl: RawPlaylist = serde_json::from_str(text.trim()).ok()?;
    let entry = pl.entries?.into_iter().flatten().next()?;
    entry
        .title
        .map(|t| clean_text(&t))
        .filter(|t| !t.is_empty())
}

/// Fetch a live feed. Blocking; callers run it on a worker thread.
pub fn fetch_feed(
    platform: Platform,
    target: &str,
    accounts: &Accounts,
    limit: usize,
) -> Result<Vec<Item>, String> {
    if !ytdlp::has("yt-dlp") {
        return Err(text::get("dependencies.ytdlp_missing").to_string());
    }
    let url = build_url(platform, target);
    let limit = limit.clamp(1, 40);
    let mut cmd = Command::new("yt-dlp");
    cmd.args(ytdlp::base_args());
    cmd.args(ytdlp::auth_args(&accounts.get(platform).method));
    cmd.args([
        "--flat-playlist",
        "--playlist-end",
        &limit.to_string(),
        "--dump-single-json",
        &url,
    ]);
    let out = ytdlp::run_timeout(cmd, Duration::from_secs(45))?;
    if out.timed_out {
        return Err(text::get("errors.feed_timeout").to_string());
    }
    if !out.ok() {
        return Err(ytdlp::short_error(&out.stderr_text()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let items = parse_feed_json(&text, platform, limit)?;
    if items.is_empty() {
        let label = target_label(platform, target);
        return Err(text::fmt("errors.feed_no_reels", &[("target", &label)]));
    }
    Ok(items)
}

struct DemoSeed {
    dur: f32,
    views: u64,
    likes: u64,
}

const DEMO_YOUTUBE: [DemoSeed; 8] = [
    DemoSeed {
        dur: 14.0,
        views: 2_100_000,
        likes: 98_000,
    },
    DemoSeed {
        dur: 19.0,
        views: 5_800_000,
        likes: 312_000,
    },
    DemoSeed {
        dur: 22.0,
        views: 913_000,
        likes: 40_100,
    },
    DemoSeed {
        dur: 11.0,
        views: 1_400_000,
        likes: 66_000,
    },
    DemoSeed {
        dur: 16.0,
        views: 3_300_000,
        likes: 141_000,
    },
    DemoSeed {
        dur: 18.0,
        views: 487_000,
        likes: 29_500,
    },
    DemoSeed {
        dur: 13.0,
        views: 2_700_000,
        likes: 120_000,
    },
    DemoSeed {
        dur: 9.0,
        views: 6_400_000,
        likes: 402_000,
    },
];

const DEMO_TIKTOK: [DemoSeed; 8] = [
    DemoSeed {
        dur: 15.0,
        views: 4_200_000,
        likes: 511_000,
    },
    DemoSeed {
        dur: 20.0,
        views: 1_900_000,
        likes: 204_000,
    },
    DemoSeed {
        dur: 12.0,
        views: 7_700_000,
        likes: 880_000,
    },
    DemoSeed {
        dur: 17.0,
        views: 3_100_000,
        likes: 350_000,
    },
    DemoSeed {
        dur: 21.0,
        views: 980_000,
        likes: 77_000,
    },
    DemoSeed {
        dur: 10.0,
        views: 2_200_000,
        likes: 168_000,
    },
    DemoSeed {
        dur: 18.0,
        views: 5_500_000,
        likes: 690_000,
    },
    DemoSeed {
        dur: 14.0,
        views: 1_300_000,
        likes: 95_000,
    },
];

const DEMO_INSTAGRAM: [DemoSeed; 8] = [
    DemoSeed {
        dur: 16.0,
        views: 1_100_000,
        likes: 88_000,
    },
    DemoSeed {
        dur: 13.0,
        views: 640_000,
        likes: 41_000,
    },
    DemoSeed {
        dur: 11.0,
        views: 2_900_000,
        likes: 233_000,
    },
    DemoSeed {
        dur: 14.0,
        views: 520_000,
        likes: 37_500,
    },
    DemoSeed {
        dur: 19.0,
        views: 3_600_000,
        likes: 290_000,
    },
    DemoSeed {
        dur: 12.0,
        views: 870_000,
        likes: 52_000,
    },
    DemoSeed {
        dur: 22.0,
        views: 4_800_000,
        likes: 410_000,
    },
    DemoSeed {
        dur: 15.0,
        views: 730_000,
        likes: 60_000,
    },
];

/// Built-in procedural reels so the app is fully usable with no network,
/// no yt-dlp and no ffmpeg. Titles and authors come from `[demo]` in texts.toml.
pub fn demo_feed(platform: Platform) -> Vec<Item> {
    let seeds = match platform {
        Platform::Youtube => &DEMO_YOUTUBE[..],
        Platform::Tiktok => &DEMO_TIKTOK[..],
        Platform::Instagram => &DEMO_INSTAGRAM[..],
    };
    let slug = platform.slug();
    seeds
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let n = i + 1;
            let title_key = format!("demo.{slug}_{n}_title");
            let author_key = format!("demo.{slug}_{n}_author");
            let title = text::lookup(&title_key)
                .unwrap_or_else(|| text::get("metadata.untitled_reel"))
                .to_string();
            let author = text::lookup(&author_key)
                .unwrap_or_else(|| text::get("metadata.unknown_author"))
                .to_string();
            Item {
                id: format!("demo-{slug}-{i}"),
                platform,
                title,
                author: format!("@{author}"),
                url: format!("demo://{slug}/{i}"),
                duration: Some(s.dur as f64),
                views: Some(s.views),
                likes: Some(s.likes),
                sim_dur: Some(s.dur),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_for_targets() {
        assert_eq!(
            build_url(Platform::Youtube, "brainrot"),
            "https://www.youtube.com/hashtag/brainrot/shorts"
        );
        assert_eq!(
            build_url(Platform::Youtube, "#italian brainrot"),
            "https://www.youtube.com/hashtag/italian%20brainrot/shorts"
        );
        assert_eq!(
            build_url(Platform::Tiktok, "@brainrot"),
            "https://www.tiktok.com/tag/brainrot"
        );
        assert_eq!(
            build_url(Platform::Instagram, ""),
            "https://www.instagram.com/explore/tags/brainrot/"
        );
        assert_eq!(
            build_url(Platform::Instagram, "#reels"),
            "https://www.instagram.com/explore/tags/reels/"
        );
        assert_eq!(
            build_url(Platform::Instagram, "@natgeo"),
            "https://www.instagram.com/natgeo/"
        );
        let custom = "https://example.com/feed";
        assert_eq!(build_url(Platform::Tiktok, custom), custom);
    }

    #[test]
    fn parses_flat_playlist() {
        let json = r#"{
          "title": "brainrot - Shorts",
          "entries": [
            {"id":"abc","title":"Is this LEGAL? #brainrot","url":"https://www.youtube.com/shorts/abc","duration":null,"channel":"Connor","view_count":6480152,"like_count":19575},
            {"id":"long","title":"a 20 minute essay","url":"https://www.youtube.com/watch?v=long","duration":1200.0},
            null,
            {"id":"abc","title":"dupe","url":"https://www.youtube.com/shorts/abc"},
            {"id":"def","title":"line one\nline two","url":"https://www.youtube.com/shorts/def","uploader":"@someone"}
          ]
        }"#;
        let items = parse_feed_json(json, Platform::Youtube, 30).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "abc");
        assert_eq!(items[0].author, "@Connor");
        assert_eq!(items[0].views, Some(6_480_152));
        assert_eq!(items[1].title, "line one line two");
        assert_eq!(items[1].author, "@someone");
    }

    #[test]
    fn rejects_garbage_json() {
        assert!(parse_feed_json("not json", Platform::Tiktok, 10).is_err());
        assert!(parse_feed_json("null", Platform::Tiktok, 10).is_err());
        assert_eq!(
            parse_feed_json(r#"{"entries":[]}"#, Platform::Tiktok, 10)
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn demo_feeds_are_distinct_and_simulated() {
        let yt = demo_feed(Platform::Youtube);
        let tt = demo_feed(Platform::Tiktok);
        assert_eq!(yt.len(), 8);
        assert!(yt.iter().all(|i| i.sim_dur.is_some()));
        assert_ne!(yt[0].id, tt[0].id);
        assert_ne!(yt[0].title, tt[0].title);
    }

    #[test]
    fn first_title_probe() {
        let json = r#"{"entries":[{"title":"hello world","id":"x"}]}"#;
        assert_eq!(first_entry_title(json), Some("hello world".to_string()));
        assert_eq!(first_entry_title(r#"{"entries":[]}"#), None);
    }
}

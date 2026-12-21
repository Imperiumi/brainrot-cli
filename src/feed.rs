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
    /// A ready-to-stream progressive URL (video + audio muxed) when the feed
    /// source already handed one out; skips the yt-dlp resolve entirely.
    pub direct: Option<String>,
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
            direct: None,
        });
        if items.len() >= limit {
            break;
        }
    }
    Ok(items)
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

    // yt-dlp's TikTok hashtag extractor depends on app API endpoints that
    // periodically go dead ("No working app info is available"). Try the
    // public web tag feed first for tags; every other URL goes through yt-dlp.
    let tiktok_tag = if platform == Platform::Tiktok {
        tiktok_tag_name(&url)
    } else {
        None
    };
    if let Some(tag) = &tiktok_tag {
        if let Ok(items) = fetch_tiktok_tag(tag, limit) {
            if !items.is_empty() {
                return Ok(items);
            }
        }
    }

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

/// Hashtag name from a `https://www.tiktok.com/tag/<tag>` URL; None for any
/// other TikTok URL (profiles, single videos, short links).
fn tiktok_tag_name(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://www.tiktok.com/tag/")?;
    let tag = rest.split(['?', '#', '/']).next().unwrap_or("").trim();
    if tag.is_empty() {
        None
    } else {
        Some(tag.to_string())
    }
}

#[derive(Deserialize)]
struct TikwmResp<T> {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    msg: String,
    data: Option<T>,
}

#[derive(Deserialize)]
struct TikwmChallenge {
    #[serde(default)]
    id: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct TikwmAuthor {
    #[serde(default)]
    unique_id: Option<String>,
}

#[derive(Deserialize)]
struct TikwmVideo {
    #[serde(default)]
    video_id: Option<serde_json::Value>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    duration: Option<serde_json::Value>,
    #[serde(default)]
    play_count: Option<serde_json::Value>,
    #[serde(default)]
    digg_count: Option<serde_json::Value>,
    #[serde(default)]
    play: Option<String>,
    #[serde(default)]
    author: Option<TikwmAuthor>,
}

#[derive(Deserialize, Default)]
struct TikwmPosts {
    #[serde(default)]
    videos: Vec<TikwmVideo>,
    #[serde(default)]
    cursor: Option<serde_json::Value>,
    #[serde(default, rename = "hasMore")]
    has_more: Option<bool>,
}

fn value_str(v: Option<&serde_json::Value>) -> Option<String> {
    match v? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn value_num(v: Option<&serde_json::Value>) -> Option<f64> {
    match v? {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// TikTok hashtag feed via the public tikwm web API: challenge name → id, then
/// pages of videos. Returns up to `limit` items in feed order.
fn fetch_tiktok_tag(tag: &str, limit: usize) -> Result<Vec<Item>, String> {
    let info_url = format!(
        "https://www.tikwm.com/api/challenge/info?challenge_name={}",
        url_encode(tag)
    );
    let info_text = ytdlp::http_get(&info_url, Duration::from_secs(15))?;
    let info: TikwmResp<TikwmChallenge> =
        serde_json::from_str(&info_text).map_err(|e| e.to_string())?;
    if info.code != 0 {
        return Err(info.msg);
    }
    let Some(challenge_id) = info.data.as_ref().and_then(|d| value_str(d.id.as_ref())) else {
        return Err(text::get("errors.feed_no_reels").to_string());
    };
    let mut items: Vec<Item> = Vec::new();
    let mut cursor = "0".to_string();
    for _ in 0..4 {
        let want = (limit - items.len()).clamp(1, 30);
        let url = format!(
            "https://www.tikwm.com/api/challenge/posts?challenge_id={}&count={}&cursor={}",
            url_encode(&challenge_id),
            want,
            url_encode(&cursor)
        );
        let text = ytdlp::http_get(&url, Duration::from_secs(15))?;
        let resp: TikwmResp<TikwmPosts> = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        if resp.code != 0 {
            return Err(resp.msg);
        }
        let Some(page) = resp.data else {
            break;
        };
        parse_tiktok_page(&mut items, &page.videos, limit);
        if items.len() >= limit || !page.has_more.unwrap_or(false) {
            break;
        }
        let next = value_str(page.cursor.as_ref()).unwrap_or_default();
        if next.is_empty() || next == cursor {
            break;
        }
        cursor = next;
    }
    Ok(items)
}

fn parse_tiktok_page(out: &mut Vec<Item>, videos: &[TikwmVideo], limit: usize) {
    for v in videos {
        let Some(id) = value_str(v.video_id.as_ref()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(author) = v
            .author
            .as_ref()
            .and_then(|a| a.unique_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if out.iter().any(|it| it.id == id) {
            continue;
        }
        let raw_title = v.title.as_deref().unwrap_or("");
        let title = if raw_title.trim().is_empty() {
            text::get("metadata.untitled_reel").to_string()
        } else {
            clean_text(raw_title)
        };
        out.push(Item {
            id: id.clone(),
            platform: Platform::Tiktok,
            title,
            author: format!("@{author}"),
            url: format!("https://www.tiktok.com/@{author}/video/{id}"),
            duration: value_num(v.duration.as_ref()).filter(|d| *d > 0.0),
            views: value_num(v.play_count.as_ref()).map(|n| n.max(0.0) as u64),
            likes: value_num(v.digg_count.as_ref()).map(|n| n.max(0.0) as u64),
            sim_dur: None,
            direct: v
                .play
                .as_deref()
                .map(str::trim)
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                .map(str::to_string),
        });
        if out.len() >= limit {
            break;
        }
    }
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
                direct: None,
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
    fn tiktok_tag_url_detection() {
        assert_eq!(
            tiktok_tag_name("https://www.tiktok.com/tag/brainrot").as_deref(),
            Some("brainrot")
        );
        assert_eq!(
            tiktok_tag_name("https://www.tiktok.com/tag/italian%20brainrot?lang=en").as_deref(),
            Some("italian%20brainrot")
        );
        assert_eq!(tiktok_tag_name("https://www.tiktok.com/@someone"), None);
        assert_eq!(tiktok_tag_name("https://www.tiktok.com/tag/"), None);
        assert_eq!(tiktok_tag_name("https://example.com/tag/brainrot"), None);
    }

    #[test]
    fn parses_tiktok_web_feed_page() {
        let json = r#"{
            "code": 0, "msg": "success",
            "data": {
                "videos": [
                    {"video_id": "7603237768960986389", "title": "what is brainrot  #brainrot",
                     "duration": 42, "play_count": 12341, "digg_count": "124",
                     "play": "https://v16m.tiktokcdn-us.com/x.mp4",
                     "author": {"unique_id": "brainbloomproject"}},
                    {"video_id": 7617664855968861447, "title": "",
                     "duration": "17", "author": {"unique_id": "someone"}},
                    {"video_id": "7603237768960986389", "title": "dupe",
                     "author": {"unique_id": "brainbloomproject"}},
                    {"video_id": "9", "title": "no author", "author": {}}
                ],
                "cursor": "20", "hasMore": true
            }
        }"#;
        let resp: TikwmResp<TikwmPosts> = serde_json::from_str(json).unwrap();
        let page = resp.data.unwrap();
        assert_eq!(
            page.cursor
                .as_ref()
                .and_then(|c| value_str(Some(c)))
                .as_deref(),
            Some("20")
        );
        assert!(page.has_more.unwrap_or(false));
        let mut items = Vec::new();
        parse_tiktok_page(&mut items, &page.videos, 10);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "7603237768960986389");
        assert_eq!(items[0].author, "@brainbloomproject");
        assert_eq!(
            items[0].url,
            "https://www.tiktok.com/@brainbloomproject/video/7603237768960986389"
        );
        assert_eq!(items[0].duration, Some(42.0));
        assert_eq!(items[0].views, Some(12341));
        assert_eq!(items[0].likes, Some(124));
        assert_eq!(
            items[0].direct.as_deref(),
            Some("https://v16m.tiktokcdn-us.com/x.mp4")
        );
        assert_eq!(items[1].id, "7617664855968861447");
        assert_eq!(items[1].duration, Some(17.0));
        assert!(!items[1].title.is_empty());

        let mut capped = Vec::new();
        parse_tiktok_page(&mut capped, &page.videos, 1);
        assert_eq!(capped.len(), 1);
    }

    #[test]
    fn tiktok_error_response_is_not_success() {
        let resp: TikwmResp<TikwmPosts> =
            serde_json::from_str(r#"{"code":-1,"msg":"'challenge_id' is required."}"#).unwrap();
        assert_ne!(resp.code, 0);
        assert!(resp.data.is_none());
    }
}

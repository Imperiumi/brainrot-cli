//! Persistent config: active platform, feed targets, per-platform login
//! credentials, likes and bookmarks. Stored as JSON under the user's config
//! directory (override with BRAINROT_CONFIG). File mode is 0600 on Unix because
//! password logins are kept here.

use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::text;

/// High-quality mode: selected by invoking the binary as `brainrothq` or by
/// passing `--hq`. It uses a higher resolution stream selector, a 24 fps
/// default (`hq_fps` in the shared config) and a sharper scale filter so it
/// installs and runs alongside the standard `brainrot` binary.
static HQ: AtomicBool = AtomicBool::new(false);

pub fn set_hq(on: bool) {
    HQ.store(on, Ordering::SeqCst);
}

pub fn hq() -> bool {
    HQ.load(Ordering::SeqCst)
}

/// True when the executable stem is `brainrothq` (any case, with or without
/// `.exe`), which is how the installer exposes the high-quality profile.
pub fn argv0_is_hq(argv0: &OsStr) -> bool {
    let Some(raw) = argv0.to_str() else {
        return false;
    };
    let name = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let stem = name
        .strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".EXE"))
        .unwrap_or(name);
    stem.eq_ignore_ascii_case("brainrothq")
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Youtube,
    Tiktok,
    Instagram,
}

impl Platform {
    pub const ALL: [Platform; 3] = [Platform::Youtube, Platform::Tiktok, Platform::Instagram];

    pub const fn index(self) -> usize {
        match self {
            Platform::Youtube => 0,
            Platform::Tiktok => 1,
            Platform::Instagram => 2,
        }
    }

    pub fn from_index(i: usize) -> Platform {
        Platform::ALL[i % 3]
    }

    pub fn from_cli(s: &str) -> Option<Platform> {
        match s.to_ascii_lowercase().as_str() {
            "youtube" | "yt" | "shorts" | "youtube-shorts" | "youtubeshorts" => {
                Some(Platform::Youtube)
            }
            "tiktok" | "tt" => Some(Platform::Tiktok),
            "instagram" | "ig" | "reels" | "instagram-reels" => Some(Platform::Instagram),
            _ => None,
        }
    }

    pub const fn slug(self) -> &'static str {
        match self {
            Platform::Youtube => "youtube",
            Platform::Tiktok => "tiktok",
            Platform::Instagram => "instagram",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Platform::Youtube => text::get("interface.platform_youtube_label"),
            Platform::Tiktok => text::get("interface.platform_tiktok_label"),
            Platform::Instagram => text::get("interface.platform_instagram_label"),
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Platform::Youtube => text::get("interface.platform_youtube_short"),
            Platform::Tiktok => text::get("interface.platform_tiktok_short"),
            Platform::Instagram => text::get("interface.platform_instagram_short"),
        }
    }

    /// Login methods the login manager offers for this platform.
    pub const fn method_kinds(self) -> &'static [MethodKind] {
        match self {
            Platform::Youtube => &[
                MethodKind::None,
                MethodKind::Browser,
                MethodKind::CookiesFile,
            ],
            Platform::Tiktok | Platform::Instagram => &[
                MethodKind::None,
                MethodKind::Browser,
                MethodKind::CookiesFile,
                MethodKind::Password,
            ],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MethodKind {
    None,
    Browser,
    CookiesFile,
    Password,
}

impl MethodKind {
    pub fn label(self) -> &'static str {
        match self {
            MethodKind::None => text::get("login.method_none"),
            MethodKind::Browser => text::get("login.method_browser"),
            MethodKind::CookiesFile => text::get("login.method_file"),
            MethodKind::Password => text::get("login.method_password"),
        }
    }
}

pub const BROWSERS: [&str; 7] = [
    "firefox", "floorp", "zen", "chrome", "chromium", "brave", "edge",
];

#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LoginMethod {
    #[default]
    None,
    Browser {
        browser: String,
    },
    CookiesFile {
        path: String,
    },
    Password {
        username: String,
        password: String,
    },
}

impl LoginMethod {
    pub fn kind(&self) -> MethodKind {
        match self {
            LoginMethod::None => MethodKind::None,
            LoginMethod::Browser { .. } => MethodKind::Browser,
            LoginMethod::CookiesFile { .. } => MethodKind::CookiesFile,
            LoginMethod::Password { .. } => MethodKind::Password,
        }
    }

    pub fn is_none(&self) -> bool {
        matches!(self, LoginMethod::None)
    }

    /// Human summary safe for the screen: passwords are masked.
    pub fn summary(&self) -> String {
        match self {
            LoginMethod::None => text::get("login.summary_none").to_string(),
            LoginMethod::Browser { browser } => {
                text::fmt("login.summary_browser", &[("browser", browser)])
            }
            LoginMethod::CookiesFile { path } => {
                if path.is_empty() {
                    text::get("login.summary_cookies_empty").to_string()
                } else {
                    text::fmt("login.summary_cookies_file", &[("path", path)])
                }
            }
            LoginMethod::Password { username, password } => {
                let no_user = text::get("login.summary_no_user");
                let u = if username.is_empty() {
                    no_user
                } else {
                    username.as_str()
                };
                let mask = "*".repeat(password.chars().count().clamp(1, 8));
                text::fmt(
                    "login.summary_password",
                    &[("user", u), ("mask", mask.as_str())],
                )
            }
        }
    }

    pub fn default_for(kind: MethodKind) -> LoginMethod {
        match kind {
            MethodKind::None => LoginMethod::None,
            MethodKind::Browser => LoginMethod::Browser {
                browser: BROWSERS[0].to_string(),
            },
            MethodKind::CookiesFile => LoginMethod::CookiesFile {
                path: String::new(),
            },
            MethodKind::Password => LoginMethod::Password {
                username: String::new(),
                password: String::new(),
            },
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Account {
    #[serde(default)]
    pub method: LoginMethod,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub note: String,
}

impl Account {
    pub fn has_login(&self) -> bool {
        !self.method.is_none()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Accounts {
    #[serde(default)]
    pub youtube: Account,
    #[serde(default)]
    pub tiktok: Account,
    #[serde(default)]
    pub instagram: Account,
}

impl Accounts {
    pub fn get(&self, p: Platform) -> &Account {
        match p {
            Platform::Youtube => &self.youtube,
            Platform::Tiktok => &self.tiktok,
            Platform::Instagram => &self.instagram,
        }
    }

    pub fn get_mut(&mut self, p: Platform) -> &mut Account {
        match p {
            Platform::Youtube => &mut self.youtube,
            Platform::Tiktok => &mut self.tiktok,
            Platform::Instagram => &mut self.instagram,
        }
    }
}

fn d_youtube() -> String {
    "brainrot".to_string()
}
fn d_tiktok() -> String {
    "brainrot".to_string()
}
fn d_instagram() -> String {
    "brainrot".to_string()
}

/// Per-platform feed target: a hashtag, a handle, or a full URL.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Targets {
    #[serde(default = "d_youtube")]
    pub youtube: String,
    #[serde(default = "d_tiktok")]
    pub tiktok: String,
    /// `#tag` (default), `@handle`, or a full URL.
    #[serde(default = "d_instagram")]
    pub instagram: String,
}

impl Default for Targets {
    fn default() -> Self {
        Targets {
            youtube: d_youtube(),
            tiktok: d_tiktok(),
            instagram: d_instagram(),
        }
    }
}

impl Targets {
    pub fn get(&self, p: Platform) -> &str {
        match p {
            Platform::Youtube => &self.youtube,
            Platform::Tiktok => &self.tiktok,
            Platform::Instagram => &self.instagram,
        }
    }

    pub fn set(&mut self, p: Platform, v: String) {
        match p {
            Platform::Youtube => self.youtube = v,
            Platform::Tiktok => self.tiktok = v,
            Platform::Instagram => self.instagram = v,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SavedItem {
    pub id: String,
    pub platform: Platform,
    pub title: String,
    pub author: String,
    pub url: String,
}

fn default_version() -> u32 {
    1
}
fn default_fps() -> u8 {
    12
}

fn default_hq_fps() -> u8 {
    24
}

/// Effective frame rate for the active profile, clamped to 4..=24.
pub fn pick_fps(hq: bool, fps: u8, hq_fps: u8) -> u8 {
    if hq { hq_fps } else { fps }.clamp(4, 24)
}
fn default_true() -> bool {
    true
}
fn default_volume() -> u8 {
    100
}

fn default_platform() -> Platform {
    Platform::Youtube
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_platform")]
    pub platform: Platform,
    #[serde(default = "default_fps")]
    pub fps: u8,
    /// Frame rate used by the high-quality profile (`brainrothq` / `--hq`),
    /// kept separate from `fps` so both profiles can run side by side.
    #[serde(default = "default_hq_fps")]
    pub hq_fps: u8,
    #[serde(default = "default_true")]
    pub autoplay: bool,
    /// Keep the audio player muted (the reel still streams video + audio).
    #[serde(default)]
    pub mute: bool,
    /// Audio volume, 0..=100.
    #[serde(default = "default_volume")]
    pub volume: u8,
    #[serde(default)]
    pub targets: Targets,
    #[serde(default)]
    pub accounts: Accounts,
    #[serde(default)]
    pub liked: Vec<String>,
    #[serde(default)]
    pub bookmarks: Vec<SavedItem>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            version: 1,
            platform: Platform::Youtube,
            fps: default_fps(),
            hq_fps: default_hq_fps(),
            autoplay: true,
            mute: false,
            volume: 100,
            targets: Targets::default(),
            accounts: Accounts::default(),
            liked: Vec::new(),
            bookmarks: Vec::new(),
        }
    }
}

impl Config {
    pub fn clamped_fps(&self) -> u8 {
        pick_fps(hq(), self.fps, self.hq_fps)
    }

    pub fn clamped_volume(&self) -> u8 {
        self.volume.min(100)
    }
}

pub fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("BRAINROT_CONFIG") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    base.join("brainrot").join("config.json")
}

/// Load config. On a parse error the broken file is kept as `config.json.bak`
/// and defaults are returned along with a warning.
pub fn load() -> (Config, Option<String>) {
    let path = config_path();
    match fs::read_to_string(&path) {
        Ok(text) => match serde_json::from_str::<Config>(&text) {
            Ok(mut cfg) => {
                cfg.fps = cfg.fps.clamp(4, 24);
                cfg.hq_fps = cfg.hq_fps.clamp(4, 24);
                (cfg, None)
            }
            Err(e) => {
                let bak = path.with_extension("json.bak");
                let _ = fs::rename(&path, &bak);
                (
                    Config::default(),
                    Some(text::fmt(
                        "errors.config_unreadable",
                        &[
                            ("error", &e.to_string()),
                            ("path", &bak.display().to_string()),
                        ],
                    )),
                )
            }
        },
        Err(_) => (Config::default(), None),
    }
}

pub fn save(cfg: &Config) -> Result<(), String> {
    let path = config_path();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| {
            text::fmt(
                "errors.config_mkdir",
                &[
                    ("path", &dir.display().to_string()),
                    ("error", &e.to_string()),
                ],
            )
        })?;
    }
    let text = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text).map_err(|e| {
        text::fmt(
            "errors.config_write",
            &[
                ("path", &tmp.display().to_string()),
                ("error", &e.to_string()),
            ],
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, &path).map_err(|e| {
        text::fmt(
            "errors.config_rename",
            &[
                ("path", &path.display().to_string()),
                ("error", &e.to_string()),
            ],
        )
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_sane() {
        let c = Config::default();
        assert_eq!(c.platform, Platform::Youtube);
        assert_eq!(c.fps, 12);
        assert_eq!(c.hq_fps, 24);
        assert!(c.autoplay);
        assert!(!c.mute);
        assert_eq!(c.volume, 100);
        assert_eq!(c.targets.youtube, "brainrot");
        assert_eq!(c.targets.tiktok, "brainrot");
        assert_eq!(c.targets.instagram, "brainrot");
    }

    #[test]
    fn missing_fields_get_defaults() {
        let c: Config = serde_json::from_str(r#"{"platform":"tiktok"}"#).unwrap();
        assert_eq!(c.platform, Platform::Tiktok);
        assert_eq!(c.fps, 12);
        assert_eq!(c.hq_fps, 24);
        assert!(!c.mute);
        assert_eq!(c.volume, 100, "old configs default to full volume");
        assert!(c.accounts.tiktok.method.is_none());
    }

    #[test]
    fn login_method_roundtrip() {
        let m = LoginMethod::Browser {
            browser: "firefox".into(),
        };
        let j = serde_json::to_string(&m).unwrap();
        let back: LoginMethod = serde_json::from_str(&j).unwrap();
        assert_eq!(m, back);
        let p = LoginMethod::Password {
            username: "u".into(),
            password: "secret".into(),
        };
        assert!(!p.summary().contains("secret"));
        let none: LoginMethod = serde_json::from_str(r#"{"kind":"none"}"#).unwrap();
        assert!(none.is_none());
    }

    #[test]
    fn hq_profile_defaults_and_argv0() {
        assert_eq!(pick_fps(false, 12, 24), 12);
        assert_eq!(pick_fps(true, 12, 24), 24);
        assert_eq!(pick_fps(true, 12, 99), 24);
        assert_eq!(pick_fps(false, 2, 24), 4);
        assert!(argv0_is_hq(OsStr::new("/usr/local/bin/brainrothq")));
        assert!(argv0_is_hq(OsStr::new("C:\\Tools\\BrainrotHQ.exe")));
        assert!(!argv0_is_hq(OsStr::new("/usr/local/bin/brainrot")));
        assert!(!argv0_is_hq(OsStr::new("brainrot-hq-helper")));
        assert!(!argv0_is_hq(OsStr::new("")));
    }

    #[test]
    fn platform_aliases() {
        assert_eq!(Platform::from_cli("yt"), Some(Platform::Youtube));
        assert_eq!(Platform::from_cli("TikTok"), Some(Platform::Tiktok));
        assert_eq!(Platform::from_cli("reels"), Some(Platform::Instagram));
        assert_eq!(Platform::from_cli("nope"), None);
    }
}

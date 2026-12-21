//! Thin wrappers around the external tools: yt-dlp for extraction, ffmpeg for
//! decoding, node as yt-dlp's JS challenge runtime. Nothing here holds a
//! persistent process; every call is bounded by a timeout.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{Account, LoginMethod};
use crate::feed;
use crate::text;

pub fn which(name: &str) -> Option<PathBuf> {
    if name.contains('/') || name.contains('\\') {
        let p = PathBuf::from(name);
        return if p.is_file() { Some(p) } else { None };
    }
    let paths = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".to_string())
            .split(';')
            .map(|s| s.to_string())
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&paths) {
        for ext in &exts {
            let cand = dir.join(format!("{name}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

pub fn has(name: &str) -> bool {
    which(name).is_some()
}

pub fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            return Path::new(&home).join(rest).to_string_lossy().into_owned();
        }
    }
    path.to_string()
}

/// Arguments that make yt-dlp use the configured login for a platform.
pub fn auth_args(method: &LoginMethod) -> Vec<String> {
    match method {
        LoginMethod::None => Vec::new(),
        LoginMethod::Browser { browser } => {
            vec!["--cookies-from-browser".to_string(), browser.clone()]
        }
        LoginMethod::CookiesFile { path } => {
            vec!["--cookies".to_string(), expand_tilde(path)]
        }
        LoginMethod::Password { username, password } => vec![
            "--username".to_string(),
            username.clone(),
            "--password".to_string(),
            password.clone(),
        ],
    }
}

/// Common yt-dlp flags. `--ignore-config` keeps a user's yt-dlp.conf from
/// changing output shape. YouTube needs a JS runtime to solve challenges; node
/// is wired in when present.
pub fn base_args() -> Vec<String> {
    let mut v = vec!["--ignore-config".to_string(), "--no-warnings".to_string()];
    if has("node") {
        v.push("--js-runtimes".to_string());
        v.push("node".to_string());
    }
    v
}

pub struct CmdOut {
    pub timed_out: bool,
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl CmdOut {
    pub fn ok(&self) -> bool {
        !self.timed_out && self.code == 0
    }

    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// Run a command with piped stdout/stderr, a hard timeout and no stdin.
/// Reader threads drain both pipes so large JSON output cannot deadlock.
pub fn run_timeout(mut cmd: Command, timeout: Duration) -> Result<CmdOut, String> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| text::fmt("errors.spawn_failed", &[("error", &e.to_string())]))?;
    let mut so = child
        .stdout
        .take()
        .ok_or_else(|| text::get("errors.no_stdout_pipe").to_string())?;
    let mut se = child
        .stderr
        .take()
        .ok_or_else(|| text::get("errors.no_stderr_pipe").to_string())?;
    let (otx, orx) = mpsc::channel::<Vec<u8>>();
    let (etx, erx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        let mut v = Vec::new();
        let _ = so.read_to_end(&mut v);
        let _ = otx.send(v);
    });
    thread::spawn(move || {
        let mut v = Vec::new();
        let _ = se.read_to_end(&mut v);
        let _ = etx.send(v);
    });
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let mut code = -1;
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                code = st.code().unwrap_or(-1);
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    if let Ok(st) = child.wait() {
                        code = st.code().unwrap_or(-1);
                    }
                    break;
                }
                thread::sleep(Duration::from_millis(35));
            }
            Err(e) => {
                return Err(text::fmt(
                    "errors.wait_failed",
                    &[("error", &e.to_string())],
                ))
            }
        }
    }
    let stdout = orx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    let stderr = erx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    Ok(CmdOut {
        timed_out,
        code,
        stdout,
        stderr,
    })
}

/// Last meaningful error line from yt-dlp stderr, stripped of prefixes and
/// truncated for the status bar.
pub fn short_error(stderr: &str) -> String {
    let mut best = String::new();
    for line in stderr.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("ERROR:") {
            best = rest.trim().to_string();
            break;
        }
        if !line.starts_with("WARNING:") {
            best = line.to_string();
        }
    }
    let fallback = text::get("errors.ytdlp_failed");
    if best.is_empty() {
        best = fallback.to_string();
    }
    let best = best.lines().next().unwrap_or(fallback).trim().to_string();
    if best.chars().count() > 160 {
        let cut: String = best.chars().take(157).collect();
        format!("{cut}…")
    } else {
        best
    }
}

/// Probe the platform feed with the given account. Success means yt-dlp
/// accepted the credentials and returned real content for that platform.
pub fn verify_account(
    platform: crate::config::Platform,
    target: &str,
    account: &Account,
) -> Result<String, String> {
    if !has("yt-dlp") {
        return Err(text::get("dependencies.ytdlp_missing").to_string());
    }
    let url = feed::build_url(platform, target);
    let mut cmd = Command::new("yt-dlp");
    cmd.args(base_args());
    cmd.args(auth_args(&account.method));
    cmd.args([
        "--flat-playlist",
        "--playlist-end",
        "1",
        "--dump-single-json",
        &url,
    ]);
    let out = run_timeout(cmd, Duration::from_secs(35))?;
    if out.timed_out {
        return Err(text::get("errors.probe_timeout").to_string());
    }
    if !out.ok() {
        return Err(short_error(&out.stderr_text()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let title = feed::first_entry_title(&text)
        .unwrap_or_else(|| text::get("metadata.empty_playlist").to_string());
    Ok(format!("\"{title}\""))
}

/// Metadata a flat-playlist entry does not carry (author, length, counts).
/// Fetched lazily for the reel that is actually playing.
#[derive(Clone, Debug, Default)]
pub struct Meta {
    pub author: Option<String>,
    pub duration: Option<f64>,
    pub views: Option<u64>,
    pub likes: Option<u64>,
}

fn parse_num(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("NA") || s.eq_ignore_ascii_case("none") {
        return None;
    }
    s.parse::<u64>().ok()
}

fn parse_meta_text(text: &str) -> Meta {
    let line = text.lines().next().unwrap_or("");
    let mut parts = line.split('\t');
    let author = parts
        .next()
        .map(|s| s.trim().trim_start_matches('@').trim().to_string())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("NA"))
        .map(|s| {
            format!(
                "@{}",
                s.chars().filter(|c| !c.is_control()).collect::<String>()
            )
        });
    let duration = parts
        .next()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|d| *d > 0.0);
    let views = parts.next().and_then(parse_num);
    let likes = parts.next().and_then(parse_num);
    Meta {
        author,
        duration,
        views,
        likes,
    }
}

/// Resolve display metadata for one reel. Blocking; runs on a worker thread.
pub fn fetch_meta(url: &str, auth: &[String]) -> Result<Meta, String> {
    let mut cmd = Command::new("yt-dlp");
    cmd.args(base_args());
    cmd.args(auth);
    cmd.args([
        "--no-playlist",
        "--skip-download",
        "--print",
        "%(channel,uploader,creator)s\t%(duration)s\t%(view_count)s\t%(like_count)s",
        url,
    ]);
    let out = run_timeout(cmd, Duration::from_secs(40))?;
    if out.timed_out {
        return Err(text::get("errors.meta_timeout").to_string());
    }
    if !out.ok() {
        return Err(short_error(&out.stderr_text()));
    }
    Ok(parse_meta_text(&String::from_utf8_lossy(&out.stdout)))
}

/// Open a URL in the desktop browser. Fire and forget.
pub fn open_url(url: &str) {
    let (prog, args): (&str, Vec<&str>) = if cfg!(target_os = "macos") {
        ("open", vec![url])
    } else if cfg!(windows) {
        ("cmd", vec!["/C", "start", "", url])
    } else {
        ("xdg-open", vec![url])
    };
    let _ = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Resident set size of this process, for the vitals panel.
pub fn rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
        let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page = if page > 0 { page as u64 } else { 4096 };
        Some(pages * page)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_args_mapping() {
        assert!(auth_args(&LoginMethod::None).is_empty());
        assert_eq!(
            auth_args(&LoginMethod::Browser {
                browser: "firefox".into()
            }),
            vec!["--cookies-from-browser", "firefox"]
        );
        assert_eq!(
            auth_args(&LoginMethod::CookiesFile {
                path: "/tmp/c.txt".into()
            }),
            vec!["--cookies", "/tmp/c.txt"]
        );
        assert_eq!(
            auth_args(&LoginMethod::Password {
                username: "u".into(),
                password: "p".into()
            }),
            vec!["--username", "u", "--password", "p"]
        );
    }

    #[test]
    fn short_error_picks_error_line() {
        let s = "WARNING: something\nERROR: [tiktok] Video not available\nmore noise";
        assert_eq!(short_error(s), "[tiktok] Video not available");
        assert_eq!(short_error(""), "yt-dlp failed");
    }

    #[test]
    fn meta_line_parsing() {
        let m = parse_meta_text("Connor\t22.5\t6480152\t19575\n");
        assert_eq!(m.author.as_deref(), Some("@Connor"));
        assert_eq!(m.duration, Some(22.5));
        assert_eq!(m.views, Some(6_480_152));
        assert_eq!(m.likes, Some(19_575));
        let na = parse_meta_text("NA\tNA\tNA\tNA\n");
        assert!(
            na.author.is_none()
                && na.duration.is_none()
                && na.views.is_none()
                && na.likes.is_none()
        );
        let partial = parse_meta_text("@someone\tNA\t1200\tNA");
        assert_eq!(partial.author.as_deref(), Some("@someone"));
        assert_eq!(partial.views, Some(1200));
        assert_eq!(partial.duration, None);
    }

    #[test]
    fn timeout_kills_process() {
        let mut cmd = Command::new("sleep");
        cmd.arg("5");
        let t = Instant::now();
        let out = run_timeout(cmd, Duration::from_millis(200)).unwrap();
        assert!(out.timed_out);
        assert!(t.elapsed() < Duration::from_secs(2));
    }
}

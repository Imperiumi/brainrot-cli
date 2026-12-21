//! Live reel pipeline: `yt-dlp` resolves a direct low-res video URL (one short
//! process, then it exits), `ffmpeg` decodes that URL to raw RGB24 at
//! video-cell resolution → bounded channel → UI. When audio is on, a second
//! short yt-dlp resolve picks an audio-only format for the same reel, played
//! through `audio.rs` (mpv or ffplay) in parallel with the video frames.
//!
//! Backpressure is the CPU governor: the channel holds at most two frames, so
//! ffmpeg blocks on its stdout pipe whenever the UI is not consuming at the
//! target fps.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crate::audio::Audio;
use crate::text;
use crate::ytdlp;

pub enum PlayerMsg {
    Frame(Vec<u8>),
    Ended,
    Failed(String),
    /// Non-fatal playback note, e.g. audio was requested but no track played.
    Notice(String),
}

/// Prefer 360p mp4 (video-only is fine, terminals are muted), fall back to any
/// progressive stream for extractors that only serve muxed formats.
pub const FORMAT_SELECTOR: &str = "bv*[height<=360][ext=mp4]/bv*[height<=360]/b[height<=360]/bv*[height<=480][ext=mp4]/bv*[height<=480]/b[height<=480]/bv*/b*";
/// Audio-only resolve: prefer m4a, fall back to any best audio or muxed format.
pub const AUDIO_FORMAT_SELECTOR: &str = "ba[ext=m4a]/ba/b";

struct Shared {
    pids: Mutex<Vec<u32>>,
    stop: AtomicBool,
    paused: AtomicBool,
    muted: AtomicBool,
    volume: AtomicU32,
}

pub struct Player {
    pub rx: Receiver<PlayerMsg>,
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
    audio: Arc<Mutex<Option<Audio>>>,
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    // Each child is started as its own process group (process_group(0)), so a
    // negative pid takes down the process and anything it spawned.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

#[cfg(windows)]
fn kill_group(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn kill_all(shared: &Shared) {
    if let Ok(pids) = shared.pids.lock() {
        for pid in pids.iter() {
            kill_group(*pid);
        }
    }
}

fn spawn_tracked(cmd: &mut Command, shared: &Shared) -> std::io::Result<Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let child = cmd.spawn()?;
    if let Ok(mut pids) = shared.pids.lock() {
        pids.push(child.id());
    }
    Ok(child)
}

impl Player {
    /// Start decoding `url` at `w`×`h` pixels (h must be even) and `fps` frames
    /// per second. `auth` is the yt-dlp login argument list for the platform.
    /// The decoder thread also resolves and starts the audio track through
    /// mpv/ffplay; muting happens in the player, not by skipping the resolve.
    pub fn start(url: &str, auth: &[String], w: u32, h: u32, fps: u8) -> Result<Player, String> {
        if !ytdlp::has("yt-dlp") {
            return Err(text::get("dependencies.ytdlp_missing").to_string());
        }
        if !ytdlp::has("ffmpeg") {
            return Err(text::get("dependencies.ffmpeg_missing").to_string());
        }
        let w = w.max(2);
        let h = (h.max(2)) & !1;
        let (tx, rx) = sync_channel::<PlayerMsg>(2);
        let shared = Arc::new(Shared {
            pids: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            volume: AtomicU32::new(100),
        });
        let slot: Arc<Mutex<Option<Audio>>> = Arc::new(Mutex::new(None));
        let thread_shared = Arc::clone(&shared);
        let thread_slot = Arc::clone(&slot);
        let url = url.to_string();
        let auth = auth.to_vec();
        let join = thread::Builder::new()
            .name("decoder".to_string())
            .spawn(move || {
                decoder_thread(
                    &url,
                    &auth,
                    w,
                    h,
                    fps.clamp(4, 24),
                    tx,
                    thread_shared,
                    thread_slot,
                )
            })
            .map_err(|e| text::fmt("errors.decoder_thread_spawn", &[("error", &e.to_string())]))?;
        Ok(Player {
            rx,
            shared,
            join: Some(join),
            audio: slot,
        })
    }

    /// Pause or resume the audio player together with the frame pipeline.
    pub fn set_paused(&self, paused: bool) {
        self.shared.paused.store(paused, Ordering::SeqCst);
        if let Ok(mut slot) = self.audio.lock() {
            if let Some(a) = slot.as_mut() {
                a.set_paused(paused);
            }
        }
    }

    /// Mute or unmute the audio player (the reel keeps playing).
    pub fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::SeqCst);
        if let Ok(mut slot) = self.audio.lock() {
            if let Some(a) = slot.as_mut() {
                a.set_muted(muted);
            }
        }
    }

    /// Set the audio volume (0..=100; values above 100 are clamped).
    pub fn set_volume(&self, volume: u8) {
        let volume = volume.min(100);
        self.shared
            .volume
            .store(u32::from(volume), Ordering::SeqCst);
        if let Ok(mut slot) = self.audio.lock() {
            if let Some(a) = slot.as_mut() {
                a.set_volume(volume);
            }
        }
    }

    /// Name of the audio player currently attached ("mpv" / "ffplay"), if any.
    pub fn audio_backend(&self) -> Option<&'static str> {
        self.audio
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|a| a.backend()))
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        // Unblock a decoder waiting on a full channel before killing the pipe.
        while self.rx.try_recv().is_ok() {}
        kill_all(&self.shared);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        kill_all(&self.shared);
    }
}

/// Resolve a reel to a direct media URL plus HTTP headers. yt-dlp runs once,
/// prints `url` and `http_headers` JSON, and exits — its Python process is not
/// kept alive for the length of playback.
fn resolve(url: &str, auth: &[String], shared: &Arc<Shared>) -> Result<(String, String), String> {
    resolve_format(url, auth, shared, FORMAT_SELECTOR)
}

fn resolve_format(
    url: &str,
    auth: &[String],
    shared: &Arc<Shared>,
    selector: &str,
) -> Result<(String, String), String> {
    let mut yt = Command::new("yt-dlp");
    yt.args(ytdlp::base_args());
    yt.args(auth);
    yt.args([
        "--no-playlist",
        "--quiet",
        "--no-progress",
        "-f",
        selector,
        "--print",
        "%(url)s",
        "--print",
        "%(http_headers)j",
        url,
    ]);
    yt.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_tracked(&mut yt, shared)
        .map_err(|e| text::fmt("errors.ytdlp_spawn_failed", &[("error", &e.to_string())]))?;
    let Some(so) = child.stdout.take() else {
        kill_all(shared);
        let _ = child.wait();
        return Err(text::get("errors.ytdlp_stdout").to_string());
    };
    let Some(se) = child.stderr.take() else {
        kill_all(shared);
        let _ = child.wait();
        return Err(text::get("errors.ytdlp_stderr").to_string());
    };
    let (otx, orx) = std::sync::mpsc::channel::<Vec<u8>>();
    let (etx, erx) = std::sync::mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        let mut v = Vec::new();
        let _ = so.take(256 * 1024).read_to_end(&mut v);
        let _ = otx.send(v);
    });
    thread::spawn(move || {
        let mut v = Vec::new();
        let _ = se.take(32 * 1024).read_to_end(&mut v);
        let _ = etx.send(v);
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut code = -1;
    let mut timed_out = false;
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            kill_all(shared);
            let _ = child.wait();
            return Err(text::get("errors.resolve_cancelled").to_string());
        }
        match child.try_wait() {
            Ok(Some(st)) => {
                code = st.code().unwrap_or(-1);
                break;
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    timed_out = true;
                    kill_all(shared);
                    let _ = child.wait();
                    break;
                }
                thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(e) => {
                kill_all(shared);
                let _ = child.wait();
                return Err(text::fmt(
                    "errors.wait_failed",
                    &[("error", &e.to_string())],
                ));
            }
        }
    }
    let stdout = orx
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap_or_default();
    let stderr = erx
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap_or_default();
    if timed_out {
        return Err(text::get("errors.resolve_timeout").to_string());
    }
    if code != 0 {
        return Err(ytdlp::short_error(&String::from_utf8_lossy(&stderr)));
    }
    let text = String::from_utf8_lossy(&stdout);
    let mut lines = text.lines();
    let media_url = lines.next().unwrap_or("").trim().to_string();
    if !(media_url.starts_with("http://") || media_url.starts_with("https://")) {
        return Err(text::get("errors.no_media_url").to_string());
    }
    let headers = lines.next().map(build_headers).unwrap_or_default();
    Ok((media_url, headers))
}

/// ffmpeg's `-headers` argument wants CRLF-terminated "Name: value" lines.
fn build_headers(json: &str) -> String {
    let Ok(map) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(json.trim())
    else {
        return String::new();
    };
    let clean = |s: &str| {
        s.chars()
            .filter(|c| *c != '\r' && *c != '\n')
            .collect::<String>()
    };
    let mut out = String::new();
    for (k, v) in map {
        if let Some(vs) = v.as_str() {
            out.push_str(&format!("{}: {}\r\n", clean(&k), clean(vs)));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn decoder_thread(
    url: &str,
    auth: &[String],
    w: u32,
    h: u32,
    fps: u8,
    tx: SyncSender<PlayerMsg>,
    shared: Arc<Shared>,
    slot: Arc<Mutex<Option<Audio>>>,
) {
    let fail = |tx: &SyncSender<PlayerMsg>, msg: String| {
        let _ = tx.send(PlayerMsg::Failed(msg));
    };

    // Stage 1: resolve (short-lived yt-dlp process).
    let (media_url, headers) = match resolve(url, auth, &shared) {
        Ok(x) => x,
        Err(e) => {
            if !shared.stop.load(Ordering::SeqCst) {
                fail(&tx, e);
            }
            return;
        }
    };
    if shared.stop.load(Ordering::SeqCst) {
        return;
    }

    // Stage 1b: audio-only resolve. A failure here is not fatal — the video
    // plays silent and the UI shows a note.
    let audio_track = match resolve_format(url, auth, &shared, AUDIO_FORMAT_SELECTOR) {
        Ok((a_url, a_headers)) => Some((a_url, a_headers)),
        Err(e) => {
            if !shared.stop.load(Ordering::SeqCst) {
                let _ = tx.send(PlayerMsg::Notice(text::fmt(
                    "audio.resolve_failed",
                    &[("error", &e)],
                )));
            }
            None
        }
    };
    if shared.stop.load(Ordering::SeqCst) {
        return;
    }

    // Stage 2: ffmpeg decodes the direct URL into fixed-size RGB24 frames.
    let vf = format!("scale={w}:{h}:flags=fast_bilinear");
    let rate = fps.to_string();
    let mut ff = Command::new("ffmpeg");
    ff.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-nostdin",
        "-reconnect",
        "1",
        "-reconnect_streamed",
        "1",
        "-reconnect_delay_max",
        "2",
        "-threads",
        "1",
    ]);
    if !headers.is_empty() {
        ff.args(["-headers", &headers]);
    }
    ff.args([
        "-i", &media_url, "-an", "-vf", &vf, "-r", &rate, "-f", "rawvideo", "-pix_fmt", "rgb24",
        "-threads", "1", "pipe:1",
    ]);
    ff.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut ff_child = match spawn_tracked(&mut ff, &shared) {
        Ok(c) => c,
        Err(e) => {
            fail(
                &tx,
                text::fmt("errors.ffmpeg_spawn_failed", &[("error", &e.to_string())]),
            );
            return;
        }
    };
    let Some(mut ff_out) = ff_child.stdout.take() else {
        kill_all(&shared);
        let _ = ff_child.wait();
        fail(&tx, text::get("errors.ffmpeg_stdout").to_string());
        return;
    };

    // Stage 3: audio player, if an audio URL was resolved. Starts paused/muted
    // to match whatever the UI did while the reel was connecting.
    if let Some((a_url, a_headers)) = audio_track {
        let muted = shared.muted.load(Ordering::SeqCst);
        let paused = shared.paused.load(Ordering::SeqCst);
        let volume = shared.volume.load(Ordering::SeqCst).min(100) as u8;
        match Audio::start(&a_url, &a_headers, muted, volume, paused) {
            Ok(a) => {
                if let Ok(mut guard) = slot.lock() {
                    *guard = Some(a);
                }
            }
            Err(e) => {
                let _ = tx.send(PlayerMsg::Notice(text::fmt(
                    "audio.unavailable",
                    &[("error", &e)],
                )));
            }
        }
    }

    let n = (w as usize) * (h as usize) * 3;
    let mut frames: u64 = 0;
    let mut buf = vec![0u8; n];
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            break;
        }
        if ff_out.read_exact(&mut buf).is_err() {
            break;
        }
        frames += 1;
        let frame = std::mem::replace(&mut buf, vec![0u8; n]);
        // Blocking send: backpressure parks ffmpeg on its output pipe until the
        // UI wants the next frame. Returns Err once the receiver is dropped.
        if tx.send(PlayerMsg::Frame(frame)).is_err() {
            break;
        }
    }

    let stopped = shared.stop.load(Ordering::SeqCst);
    kill_all(&shared);
    let _ = ff_child.wait();
    if let Ok(mut pids) = shared.pids.lock() {
        pids.clear();
    }
    if !stopped && !shared.stop.load(Ordering::SeqCst) {
        if frames == 0 {
            let _ = tx.send(PlayerMsg::Failed(
                text::get("errors.decoder_no_frames").to_string(),
            ));
        } else {
            let _ = tx.send(PlayerMsg::Ended);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_built_for_ffmpeg() {
        // serde_json::Map is ordered by key, so assert on lines rather than order.
        let h = build_headers(r#"{"User-Agent":"Mozilla/5.0","Referer":"https://x.test/"}"#);
        assert!(h.ends_with("\r\n"));
        assert!(h.lines().any(|l| l == "User-Agent: Mozilla/5.0"));
        assert!(h.lines().any(|l| l == "Referer: https://x.test/"));
        assert_eq!(h.matches("\r\n").count(), 2);
        assert_eq!(build_headers("not json"), "");
        assert_eq!(build_headers(r#"{"A":"line\nbreak"}"#), "A: linebreak\r\n");
    }

    #[test]
    fn audio_selector_prefers_m4a_then_falls_back() {
        assert_eq!(AUDIO_FORMAT_SELECTOR, "ba[ext=m4a]/ba/b");
        assert!(FORMAT_SELECTOR.contains("bv*[height<=360]"));
    }

    #[test]
    fn format_selector_prefers_small_mp4() {
        assert!(FORMAT_SELECTOR.starts_with("bv*[height<=360][ext=mp4]"));
        assert!(FORMAT_SELECTOR.ends_with("/bv*/b*"));
    }
}

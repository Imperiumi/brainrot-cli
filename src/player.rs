//! Live reel pipeline: `yt-dlp` resolves a direct low-res video URL (one short
//! process, then it exits), `ffmpeg` decodes that URL to raw RGB24 at
//! video-cell resolution → bounded channel → UI. When audio is on, a second
//! short yt-dlp resolve picks an audio-only format for the same reel, played
//! through `audio.rs` (mpv or ffplay) in parallel with the video frames.
//!
//! Backpressure is the CPU governor: the channel holds at most two frames, so
//! ffmpeg blocks on its stdout pipe whenever the UI is not consuming at the
//! target fps.

use std::collections::HashMap;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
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
    /// Metadata yt-dlp returned alongside the resolved stream URLs.
    Resolved(ytdlp::Meta),
}

/// Video + audio selector: one yt-dlp call yields both tracks. Prefers a small
/// mp4 video with m4a audio, then any video + audio, then a progressive
/// (muxed) stream for extractors that only serve those.
pub const FORMAT_SELECTOR: &str = "bv*[height<=360][ext=mp4]+ba[ext=m4a]/bv*[height<=360]+ba/b[height<=360]/bv*[height<=480][ext=mp4]+ba[ext=m4a]/bv*[height<=480]+ba/b[height<=480]/bv*+ba/b";
/// High-quality selector (`brainrothq`): prefer 1080p mp4 video + m4a audio,
/// then fall back down the ladder. ffmpeg scales it to the terminal stage.
pub const HQ_FORMAT_SELECTOR: &str = "bv*[height<=1080][ext=mp4]+ba[ext=m4a]/bv*[height<=1080]+ba/b[height<=1080]/bv*[height<=720][ext=mp4]+ba[ext=m4a]/bv*[height<=720]+ba/b[height<=720]/bv*[height<=480][ext=mp4]+ba[ext=m4a]/bv*[height<=480]+ba/b[height<=480]/bv*+ba/b";

/// Stream selector for the active quality profile.
pub fn format_selector(hq: bool) -> &'static str {
    if hq {
        HQ_FORMAT_SELECTOR
    } else {
        FORMAT_SELECTOR
    }
}

/// ffmpeg swscale filter for the active quality profile: fast bilinear for the
/// standard binary, lanczos for the high-quality one.
pub fn scale_flags(hq: bool) -> &'static str {
    if hq {
        "lanczos"
    } else {
        "fast_bilinear"
    }
}

/// Direct media URLs for one reel plus the metadata yt-dlp already extracted.
/// `audio_url` is the separate audio-only track, or the video URL itself when
/// the resolved stream is progressive (muxed); None means the reel is silent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolved {
    pub video_url: String,
    pub video_headers: String,
    pub audio_url: Option<String>,
    pub audio_headers: String,
    pub meta: ytdlp::Meta,
}

/// Signal sent to the UI when the prefetch worker finishes one reel.
#[derive(Clone, Debug)]
pub struct PrefetchMsg {
    pub url: String,
    pub ok: bool,
    pub meta: Option<ytdlp::Meta>,
}

struct Shared {
    pids: Mutex<Vec<u32>>,
    stop: Arc<AtomicBool>,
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
    /// When `prefetched` is given its URLs are used as-is (no resolve wait);
    /// otherwise the decoder thread resolves video + audio in one yt-dlp call.
    /// Audio plays through mpv/ffplay when the resolved stream has sound.
    pub fn start(
        url: &str,
        auth: &[String],
        w: u32,
        h: u32,
        fps: u8,
        prefetched: Option<Resolved>,
        cache: Option<Arc<ResolveCache>>,
    ) -> Result<Player, String> {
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
            stop: Arc::new(AtomicBool::new(false)),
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
                    prefetched,
                    cache,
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

/// Resolve a reel to direct media URLs in one yt-dlp call. The video and audio
/// stream selectors are combined, so yt-dlp prints the video URL, the audio URL
/// (or NA when the chosen stream is muxed) and the metadata the flat playlist
/// did not carry. Blocking; runs on a decoder or prefetch worker thread.
fn resolve(url: &str, auth: &[String], shared: &Arc<Shared>) -> Result<Resolved, String> {
    let mut yt = Command::new("yt-dlp");
    yt.args(ytdlp::base_args());
    yt.args(auth);
    yt.args([
        "--no-playlist",
        "--quiet",
        "--no-progress",
        "-f",
        format_selector(crate::config::hq()),
        "--print",
        "%(requested_formats.0.url)s",
        "--print",
        "%(requested_formats.0.http_headers)j",
        "--print",
        "%(requested_formats.1.url)s",
        "--print",
        "%(requested_formats.1.http_headers)j",
        "--print",
        "%(url)s",
        "--print",
        "%(http_headers)j",
        "--print",
        "%(acodec)s",
        "--print",
        "%(channel)s\t%(duration)s\t%(view_count)s\t%(like_count)s",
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
    let lines: Vec<&str> = text.lines().collect();
    let at = |i: usize| lines.get(i).map(|s| s.trim()).unwrap_or("");
    let http = |i: usize| {
        let l = at(i);
        if l.starts_with('{') {
            build_headers(l)
        } else {
            String::new()
        }
    };
    let split_v = at(0);
    let split_a = at(2);
    let single_url = at(4);
    let single_headers = http(5);
    let acodec = at(6);
    let meta = ytdlp::parse_meta_text(at(7));

    if split_v.starts_with("http://") || split_v.starts_with("https://") {
        let audio = if split_a.starts_with("http://") || split_a.starts_with("https://") {
            Some((split_a.to_string(), http(3)))
        } else {
            None
        };
        Ok(Resolved {
            video_url: split_v.to_string(),
            video_headers: http(1),
            audio_url: audio.as_ref().map(|(u, _)| u.clone()),
            audio_headers: audio.map(|(_, h)| h).unwrap_or_default(),
            meta,
        })
    } else if single_url.starts_with("http://") || single_url.starts_with("https://") {
        // Progressive stream: the same URL carries picture and sound.
        let has_audio = !acodec.is_empty() && acodec != "none" && acodec != "NA";
        Ok(Resolved {
            video_url: single_url.to_string(),
            video_headers: single_headers.clone(),
            audio_url: has_audio.then(|| single_url.to_string()),
            audio_headers: if has_audio {
                single_headers
            } else {
                String::new()
            },
            meta,
        })
    } else {
        Err(text::get("errors.no_media_url").to_string())
    }
}

/// Per-item cache of resolved streams and which items were already attempted.
/// Owned by the App's prefetch worker; lookups are synchronous under a short
/// lock so the UI thread never waits on a resolve if one is already done.
#[derive(Default)]
pub struct ResolveCache {
    inner: Mutex<CacheInner>,
}

#[derive(Default)]
struct CacheInner {
    ready: HashMap<String, Resolved>,
    attempted: std::collections::HashSet<String>,
}

impl ResolveCache {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn get(&self, url: &str) -> Option<Resolved> {
        self.inner.lock().ok()?.ready.get(url).cloned()
    }

    /// Record a successful resolve; returns false if this URL was already cached.
    pub fn insert(&self, url: &str, r: Resolved) -> bool {
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        if g.ready.contains_key(url) {
            return false;
        }
        g.attempted.insert(url.to_string());
        g.ready.insert(url.to_string(), r);
        true
    }

    /// Mark a URL as attempted (success or failure) if not seen before.
    pub fn claim(&self, url: &str) -> bool {
        let Ok(mut g) = self.inner.lock() else {
            return false;
        };
        if g.attempted.contains(url) {
            return false;
        }
        g.attempted.insert(url.to_string());
        true
    }

    /// True when a URL was queued, resolved, or failed before.
    pub fn has_attempted(&self, url: &str) -> bool {
        match self.inner.lock() {
            Ok(g) => g.attempted.contains(url),
            Err(_) => true,
        }
    }

    /// Forget everything (new feed, changed login): cached URLs may be stale.
    pub fn clear(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.ready.clear();
            g.attempted.clear();
        }
    }
}

/// One job for the prefetch worker: resolve one item URL with the given auth.
struct PrefetchJob {
    url: String,
    auth: Vec<String>,
}

type PrefetchNotify = Box<dyn Fn(PrefetchMsg) + Send + Sync + 'static>;

/// Background resolvers: `PREFETCH_WORKERS` threads work through a FIFO queue
/// so the next few reels resolve in parallel and are ready before the user
/// scrolls to them. Failures are skipped (the item resolves on demand if
/// opened). Three workers cover the look-ahead window in about one resolve.
pub const PREFETCH_WORKERS: usize = 3;

pub struct Prefetcher {
    queue: Arc<(Mutex<PrefetchQueue>, Condvar)>,
    cache: Arc<ResolveCache>,
    stop: Arc<AtomicBool>,
    joins: Vec<JoinHandle<()>>,
}

#[derive(Default)]
struct PrefetchQueue {
    jobs: std::collections::VecDeque<PrefetchJob>,
    shutdown: bool,
}

impl Prefetcher {
    pub fn start(
        cache: Arc<ResolveCache>,
        notify: impl Fn(PrefetchMsg) + Send + Sync + 'static,
    ) -> Prefetcher {
        let queue: Arc<(Mutex<PrefetchQueue>, Condvar)> =
            Arc::new((Mutex::new(PrefetchQueue::default()), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let q = Arc::clone(&queue);
        let c = Arc::clone(&cache);
        let st = Arc::clone(&stop);
        let notify: Arc<PrefetchNotify> = Arc::new(Box::new(notify));
        let mut joins = Vec::with_capacity(PREFETCH_WORKERS);
        for i in 0..PREFETCH_WORKERS {
            let q = Arc::clone(&q);
            let c = Arc::clone(&c);
            let st = Arc::clone(&st);
            let n = Arc::clone(&notify);
            if let Ok(j) = thread::Builder::new()
                .name(format!("prefetch-{i}"))
                .spawn(move || prefetch_worker(q, c, st, n))
            {
                joins.push(j);
            }
        }
        Prefetcher {
            queue,
            cache,
            stop,
            joins,
        }
    }

    /// Queue items to resolve, nearest-next first. Items already cached or
    /// attempted are skipped; duplicates in the queue are dropped.
    pub fn enqueue(&self, urls: &[String], auth: &[String]) {
        let (lock, cv) = &*self.queue;
        let Ok(mut q) = lock.lock() else {
            return;
        };
        for u in urls {
            if q.jobs.len() >= 16 {
                break;
            }
            if q.jobs.iter().any(|j| &j.url == u) || self.cache.has_attempted(u) {
                continue;
            }
            q.jobs.push_back(PrefetchJob {
                url: u.clone(),
                auth: auth.to_vec(),
            });
        }
        if !q.jobs.is_empty() {
            cv.notify_all();
        }
    }

    /// Drop everything still queued (platform switch, feed reload, demo).
    pub fn clear(&self) {
        if let Ok(mut q) = self.queue.0.lock() {
            q.jobs.clear();
        }
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        {
            let (lock, cv) = &*self.queue;
            if let Ok(mut q) = lock.lock() {
                q.shutdown = true;
                q.jobs.clear();
            }
            cv.notify_all();
        }
        for j in self.joins.drain(..) {
            let _ = j.join();
        }
    }
}

impl Drop for Prefetcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn prefetch_worker(
    queue: Arc<(Mutex<PrefetchQueue>, Condvar)>,
    cache: Arc<ResolveCache>,
    stop: Arc<AtomicBool>,
    notify: Arc<PrefetchNotify>,
) {
    let (lock, cv) = &*queue;
    let shared = Arc::new(Shared {
        pids: Mutex::new(Vec::new()),
        stop: Arc::clone(&stop),
        paused: AtomicBool::new(false),
        muted: AtomicBool::new(false),
        volume: AtomicU32::new(100),
    });
    loop {
        let job = {
            let Ok(mut q) = lock.lock() else {
                break;
            };
            loop {
                if q.shutdown || stop.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(job) = q.jobs.pop_front() {
                    break Some(job);
                }
                q = match cv.wait(q) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
        };
        let Some(job) = job else {
            continue;
        };
        // Another resolve (the decoder's on-demand path) may have finished or
        // claimed it while it sat in the queue.
        if let Some(r) = cache.get(&job.url) {
            notify(PrefetchMsg {
                url: job.url,
                ok: true,
                meta: Some(r.meta),
            });
            continue;
        }
        if !cache.claim(&job.url) {
            continue;
        }
        match resolve(&job.url, &job.auth, &shared) {
            Ok(r) => {
                let inserted = cache.insert(&job.url, r.clone());
                notify(PrefetchMsg {
                    url: job.url,
                    ok: inserted,
                    meta: Some(r.meta),
                });
            }
            Err(_) => {
                if !stop.load(Ordering::SeqCst) {
                    notify(PrefetchMsg {
                        url: job.url,
                        ok: false,
                        meta: None,
                    });
                }
            }
        }
    }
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
    prefetched: Option<Resolved>,
    cache: Option<Arc<ResolveCache>>,
    tx: SyncSender<PlayerMsg>,
    shared: Arc<Shared>,
    slot: Arc<Mutex<Option<Audio>>>,
) {
    let fail = |tx: &SyncSender<PlayerMsg>, msg: String| {
        let _ = tx.send(PlayerMsg::Failed(msg));
    };

    // Stage 1: use the prefetched streams when available, else resolve now
    // (one short-lived yt-dlp process yields video + audio + metadata).
    let resolved = match prefetched {
        Some(r) => r,
        None => match resolve(url, auth, &shared) {
            Ok(x) => {
                if let Some(c) = &cache {
                    c.claim(url);
                    c.insert(url, x.clone());
                }
                x
            }
            Err(e) => {
                if let Some(c) = &cache {
                    c.claim(url);
                }
                if !shared.stop.load(Ordering::SeqCst) {
                    fail(&tx, e);
                }
                return;
            }
        },
    };
    if shared.stop.load(Ordering::SeqCst) {
        return;
    }
    let _ = tx.send(PlayerMsg::Resolved(resolved.meta.clone()));
    let (media_url, headers) = (&resolved.video_url, &resolved.video_headers);
    let audio_track = resolved
        .audio_url
        .as_ref()
        .map(|u| (u.as_str(), resolved.audio_headers.as_str()));

    // Stage 2: ffmpeg decodes the direct URL into fixed-size RGB24 frames.
    let flags = scale_flags(crate::config::hq());
    let vf = format!("scale={w}:{h}:flags={flags}");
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
        ff.args(["-headers", headers]);
    }
    ff.args([
        "-i", media_url, "-an", "-vf", &vf, "-r", &rate, "-f", "rawvideo", "-pix_fmt", "rgb24",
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
        match Audio::start(a_url, a_headers, muted, volume, paused) {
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
    fn hq_profile_uses_1080p_selector_and_lanczos() {
        assert_eq!(format_selector(false), FORMAT_SELECTOR);
        assert_eq!(format_selector(true), HQ_FORMAT_SELECTOR);
        assert!(HQ_FORMAT_SELECTOR.starts_with("bv*[height<=1080][ext=mp4]+ba[ext=m4a]"));
        assert!(HQ_FORMAT_SELECTOR.contains("/bv*[height<=720]+ba/b[height<=720]"));
        assert!(HQ_FORMAT_SELECTOR.ends_with("/bv*+ba/b"));
        assert_eq!(scale_flags(false), "fast_bilinear");
        assert_eq!(scale_flags(true), "lanczos");
    }

    #[test]
    fn format_selector_pairs_small_mp4_video_with_m4a_audio() {
        assert!(FORMAT_SELECTOR.starts_with("bv*[height<=360][ext=mp4]+ba[ext=m4a]"));
        assert!(FORMAT_SELECTOR.contains("/bv*[height<=360]+ba/b[height<=360]"));
        assert!(FORMAT_SELECTOR.ends_with("/bv*+ba/b"));
    }

    #[test]
    fn cache_remembers_attempts_and_results() {
        let c = ResolveCache::default();
        assert!(!c.has_attempted("u"));
        assert!(c.claim("u"));
        assert!(!c.claim("u"));
        assert!(c.has_attempted("u"));
        assert!(c.get("u").is_none());
        let r = Resolved {
            video_url: "https://v".into(),
            audio_url: Some("https://a".into()),
            ..Default::default()
        };
        assert!(c.insert("v", r.clone()));
        assert!(!c.insert("v", r.clone()));
        assert_eq!(c.get("v"), Some(r));
    }
}

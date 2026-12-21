//! Audio playback for live reels. A terminal has no audio path, so the sound
//! goes through a detached external player: `mpv` (preferred) driven over its
//! JSON IPC socket / named pipe so pause, mute and teardown are instant, or
//! `ffplay` (ships with ffmpeg) as a fallback. The player owns its own audio
//! decoding; ffmpeg in `player.rs` only decodes video frames.
//!
//! Each player leaves our process group on Unix and gets a private pseudo
//! terminal for its stdio, so it never reads the app's keyboard input or writes
//! over the TUI. A tiny watcher thread reads the pty: EOF means the player is
//! gone, and whatever is left of its process group gets killed.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::ytdlp;

static SEQ: AtomicU64 = AtomicU64::new(0);

/// Preferred audio player on PATH ("mpv" or "ffplay"), if any.
pub fn backend() -> Option<&'static str> {
    which_backend()
}

fn which_backend() -> Option<&'static str> {
    if ytdlp::has("mpv") {
        Some("mpv")
    } else if ytdlp::has("ffplay") {
        Some("ffplay")
    } else {
        None
    }
}

fn kill_group(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(unix)]
fn open_pty() -> Option<(std::fs::File, std::fs::File)> {
    use std::os::fd::FromRawFd;
    unsafe {
        let mut master: libc::c_int = -1;
        let mut slave: libc::c_int = -1;
        let termios = std::ptr::null_mut();
        if libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            termios,
            std::ptr::null_mut(),
        ) != 0
        {
            return None;
        }
        Some((
            std::fs::File::from_raw_fd(master),
            std::fs::File::from_raw_fd(slave),
        ))
    }
}

#[cfg(not(unix))]
fn open_pty() -> Option<(std::fs::File, std::fs::File)> {
    None
}

/// Detach the child from our terminal: private pty for stdio where available,
/// otherwise /dev/null, and its own process group.
fn prepare_standalone(cmd: &mut Command) -> Option<std::fs::File> {
    let pty = open_pty();
    if let Some((_master, slave)) = &pty {
        match (slave.try_clone(), slave.try_clone(), slave.try_clone()) {
            (Ok(i), Ok(o), Ok(e)) => {
                cmd.stdin(Stdio::from(i));
                cmd.stdout(Stdio::from(o));
                cmd.stderr(Stdio::from(e));
            }
            _ => {
                cmd.stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
            }
        }
    } else {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
        // On Linux, tie the player's lifetime to ours: if brainrot is killed
        // hard (SIGKILL, crash) the kernel kills the player too.
        #[cfg(target_os = "linux")]
        unsafe {
            cmd.pre_exec(|| {
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
    }
    pty.map(|(master, _)| master)
}

/// Watch the master side of the player's pty. EOF means the slave side closed —
/// the player exited — and any process still in its group is cleaned up unless
/// `Audio` is already tearing it down itself.
fn spawn_watcher(
    master: Option<std::fs::File>,
    pid: u32,
    owned: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    let mut master = master?;
    Some(thread::spawn(move || {
        use std::io::Read;
        let mut buf = [0u8; 256];
        loop {
            match master.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        if owned.load(Ordering::SeqCst) {
            kill_group(pid);
        }
    }))
}

fn ipc_path() -> String {
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    #[cfg(unix)]
    {
        // Unix socket paths are capped at ~104 bytes, so long tmp dirs get /tmp.
        let mut dir = std::env::temp_dir();
        if dir.to_string_lossy().len() > 70 {
            dir = PathBuf::from("/tmp");
        }
        dir.join(format!("brainrot-mpv-{pid}-{seq}.sock"))
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(windows)]
    {
        format!(r"\\.\pipe\brainrot-mpv-{pid}-{seq}")
    }
}

enum Ipc {
    #[cfg(unix)]
    Unix(std::os::unix::net::UnixStream),
    #[cfg(windows)]
    Pipe(std::fs::File),
}

impl Ipc {
    fn write_line(&mut self, line: &str) {
        let data = format!("{line}\n");
        match self {
            #[cfg(unix)]
            Ipc::Unix(s) => {
                let _ = s.write_all(data.as_bytes());
            }
            #[cfg(windows)]
            Ipc::Pipe(f) => {
                let _ = f.write_all(data.as_bytes());
            }
        }
    }
}

fn connect_ipc(path: &str, child: &mut Child) -> Option<Ipc> {
    let deadline = Instant::now() + Duration::from_millis(2000);
    loop {
        #[cfg(unix)]
        if let Ok(s) = std::os::unix::net::UnixStream::connect(path) {
            let _ = std::fs::remove_file(path);
            return Some(Ipc::Unix(s));
        }
        #[cfg(windows)]
        if let Ok(f) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
        {
            return Some(Ipc::Pipe(f));
        }
        if Instant::now() >= deadline {
            return None;
        }
        if let Ok(Some(_)) = child.try_wait() {
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// mpv's `--http-header-fields` takes one comma-separated list.
fn header_fields(headers: &str) -> String {
    headers
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

struct Mpv {
    child: Child,
    ipc: Option<Ipc>,
    _pty: Option<std::fs::File>,
    watcher: Option<JoinHandle<()>>,
    owned: Arc<AtomicBool>,
    exited: bool,
}

struct Ffplay {
    child: Option<Child>,
    _pty: Option<std::fs::File>,
    watcher: Option<JoinHandle<()>>,
    owned: Arc<AtomicBool>,
    url: String,
    headers: String,
    volume: u8,
    base: f64,
    started: Option<Instant>,
}

pub struct Audio {
    mpv: Option<Mpv>,
    ffplay: Option<Ffplay>,
    muted: bool,
    volume: u8,
    paused: bool,
}

impl Audio {
    /// Start playing the audio of `url` (a direct media URL resolved with an
    /// audio format selector). `volume` is 0..=100 and independent of `muted`.
    /// Returns Err only when no player could start.
    pub fn start(
        url: &str,
        headers: &str,
        muted: bool,
        volume: u8,
        paused: bool,
    ) -> Result<Audio, String> {
        let volume = volume.min(100);
        match which_backend() {
            Some("mpv") => match Self::start_mpv(url, headers, muted, volume, paused) {
                Ok(a) => Ok(a),
                Err(_) => Self::start_ffplay(url, headers, muted, volume, paused),
            },
            Some("ffplay") => Self::start_ffplay(url, headers, muted, volume, paused),
            _ => Err(crate::text::get("dependencies.audio_missing").to_string()),
        }
    }

    fn start_mpv(
        url: &str,
        headers: &str,
        muted: bool,
        volume: u8,
        paused: bool,
    ) -> Result<Audio, String> {
        let sock = ipc_path();
        let mut cmd = Command::new("mpv");
        cmd.args([
            "--no-config",
            "--no-video",
            "--no-terminal",
            "--really-quiet",
            "--audio-display=no",
            "--keep-open=no",
            &format!("--input-ipc-server={sock}"),
            &format!("--volume={volume}"),
            if muted { "--mute=yes" } else { "--mute=no" },
        ]);
        let fields = header_fields(headers);
        if !fields.is_empty() {
            cmd.arg(format!("--http-header-fields={fields}"));
        }
        cmd.arg("--").arg(url);
        let pty = prepare_standalone(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| format!("mpv spawn failed: {e}"))?;
        let Some(mut ipc) = connect_ipc(&sock, &mut child) else {
            kill_group(child.id());
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&sock);
            return Err("mpv ipc connection failed".to_string());
        };
        if paused {
            ipc.write_line(r#"{"command":["set_property","pause",true]}"#);
        }
        let owned = Arc::new(AtomicBool::new(true));
        let watcher = spawn_watcher(pty, child.id(), Arc::clone(&owned));
        Ok(Audio {
            mpv: Some(Mpv {
                child,
                ipc: Some(ipc),
                _pty: None,
                watcher,
                owned,
                exited: false,
            }),
            ffplay: None,
            muted,
            volume,
            paused,
        })
    }

    fn start_ffplay(
        url: &str,
        headers: &str,
        muted: bool,
        volume: u8,
        paused: bool,
    ) -> Result<Audio, String> {
        if !ytdlp::has("ffplay") {
            return Err(crate::text::get("dependencies.audio_missing").to_string());
        }
        let mut st = Ffplay {
            child: None,
            _pty: None,
            watcher: None,
            owned: Arc::new(AtomicBool::new(true)),
            url: url.to_string(),
            headers: headers.to_string(),
            volume: effective_volume(muted, volume),
            base: 0.0,
            started: None,
        };
        if !paused {
            st.play_from(0.0)?;
        }
        Ok(Audio {
            mpv: None,
            ffplay: Some(st),
            muted,
            volume,
            paused,
        })
    }

    fn apply(&mut self, paused: Option<bool>, muted: Option<bool>, volume: Option<u8>) {
        if let Some(p) = paused {
            if self.paused != p {
                self.paused = p;
                if let Some(m) = self.mpv.as_mut() {
                    if let Some(ipc) = m.ipc.as_mut() {
                        ipc.write_line(&format!(
                            r#"{{"command":["set_property","pause",{}]}}"#,
                            if p { "true" } else { "false" }
                        ));
                    }
                }
                if let Some(f) = self.ffplay.as_mut() {
                    if p {
                        f.pause();
                    } else {
                        let at = f.position();
                        let _ = f.play_from(at);
                    }
                }
            }
        }
        let new_volume = volume.map(|v| v.min(100)).unwrap_or(self.volume);
        let new_muted = muted.unwrap_or(self.muted);
        if volume.is_some() || muted.is_some() {
            self.volume = new_volume;
            self.muted = new_muted;
            if let Some(m) = self.mpv.as_mut() {
                if let Some(ipc) = m.ipc.as_mut() {
                    if muted.is_some() {
                        ipc.write_line(&format!(
                            r#"{{"command":["set_property","mute",{}]}}"#,
                            if new_muted { "true" } else { "false" }
                        ));
                    }
                    if volume.is_some() {
                        ipc.write_line(&format!(
                            r#"{{"command":["set_property","volume",{new_volume}]}}"#
                        ));
                    }
                }
            }
            if let Some(f) = self.ffplay.as_mut() {
                let target = effective_volume(new_muted, new_volume);
                if f.volume != target {
                    f.set_volume(target);
                }
            }
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.apply(Some(paused), None, None);
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.apply(None, Some(muted), None);
    }

    pub fn set_volume(&mut self, volume: u8) {
        self.apply(None, None, Some(volume));
    }

    pub fn backend(&self) -> &'static str {
        if self.mpv.is_some() {
            "mpv"
        } else {
            "ffplay"
        }
    }
}

fn effective_volume(muted: bool, volume: u8) -> u8 {
    if muted {
        0
    } else {
        volume.min(100)
    }
}

impl Ffplay {
    /// Apply a new ffplay volume: restart at the current position when playing,
    /// otherwise just remember it for the next start.
    fn set_volume(&mut self, volume: u8) {
        if self.child.is_some() {
            let at = self.position();
            self.volume = volume;
            let _ = self.play_from(at);
        } else {
            self.volume = volume;
        }
    }

    fn position(&self) -> f64 {
        match self.started {
            Some(t) => self.base + t.elapsed().as_secs_f64(),
            None => self.base,
        }
    }

    /// (Re)spawn ffplay at media position `at` seconds with the current volume.
    fn play_from(&mut self, at: f64) -> Result<(), String> {
        self.stop_child();
        self.base = at.max(0.0);
        let volume = self.volume;
        let mut cmd = Command::new("ffplay");
        cmd.args([
            "-nodisp",
            "-autoexit",
            "-loglevel",
            "error",
            "-volume",
            &volume.to_string(),
        ]);
        if !self.headers.is_empty() {
            cmd.args(["-headers", &self.headers]);
        }
        if self.base > 0.05 {
            cmd.args(["-ss", &format!("{:.2}", self.base)]);
        }
        cmd.arg("-i").arg(&self.url);
        let pty = prepare_standalone(&mut cmd);
        let child = cmd
            .spawn()
            .map_err(|e| format!("ffplay spawn failed: {e}"))?;
        let owned = Arc::new(AtomicBool::new(true));
        self.watcher = spawn_watcher(pty, child.id(), Arc::clone(&owned));
        self.owned = owned;
        self.child = Some(child);
        self.started = Some(Instant::now());
        Ok(())
    }

    fn stop_child(&mut self) {
        self.owned.store(false, Ordering::SeqCst);
        if let Some(mut c) = self.child.take() {
            kill_group(c.id());
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(w) = self.watcher.take() {
            let _ = w.join();
        }
        self.started = None;
    }

    fn pause(&mut self) {
        if self.child.is_some() {
            let at = self.position();
            self.stop_child();
            self.base = at;
        }
    }
}

impl Drop for Audio {
    fn drop(&mut self) {
        if let Some(m) = self.mpv.as_mut() {
            if !m.exited {
                if let Some(ipc) = m.ipc.as_mut() {
                    ipc.write_line(r#"{"command":["quit"]}"#);
                }
                let deadline = Instant::now() + Duration::from_millis(200);
                while Instant::now() < deadline {
                    if let Ok(Some(_)) = m.child.try_wait() {
                        m.exited = true;
                        break;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                if !m.exited {
                    kill_group(m.child.id());
                    let _ = m.child.kill();
                    let _ = m.child.wait();
                    m.exited = true;
                }
            }
            m.owned.store(false, Ordering::SeqCst);
            m.ipc = None;
            if let Some(w) = m.watcher.take() {
                let _ = w.join();
            }
            drop(m._pty.take());
        }
        if let Some(f) = self.ffplay.as_mut() {
            f.stop_child();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_fields_join_lines() {
        let h = "User-Agent: Mozilla/5.0\r\nReferer: https://x.test/\r\n";
        assert_eq!(
            header_fields(h),
            "User-Agent: Mozilla/5.0,Referer: https://x.test/"
        );
        assert_eq!(header_fields(""), "");
    }

    #[test]
    fn effective_volume_respects_mute_and_clamp() {
        assert_eq!(effective_volume(false, 60), 60);
        assert_eq!(effective_volume(true, 60), 0);
        assert_eq!(effective_volume(false, 200), 100);
    }

    #[test]
    fn ipc_path_is_unique_and_short_enough() {
        let a = ipc_path();
        let b = ipc_path();
        assert_ne!(a, b);
        #[cfg(unix)]
        assert!(a.len() < 100, "socket path too long: {a}");
    }

    #[test]
    fn ffplay_position_tracks_base_without_child() {
        let f = Ffplay {
            child: None,
            _pty: None,
            watcher: None,
            owned: Arc::new(AtomicBool::new(false)),
            url: String::new(),
            headers: String::new(),
            volume: 100,
            base: 12.5,
            started: None,
        };
        assert!((f.position() - 12.5).abs() < 1e-6);
    }
}

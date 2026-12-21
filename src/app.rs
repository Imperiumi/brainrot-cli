//! TUI state machine: input, playback control, feed workers, login manager.
//! Rendering lives in `ui.rs` as `impl App`; state here is `pub(crate)` for it.

use std::io::{self, Write};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, MoveTo, Show};

use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen,
};

use crate::config::{
    self, Accounts, Config, LoginMethod, MethodKind, Platform, SavedItem, BROWSERS,
};
use crate::feed::{self, Item};
use crate::player::{Player, PlayerMsg, PrefetchMsg, Prefetcher, ResolveCache};
use crate::render::{Buffer, Rgb};
use crate::sim::Sim;
use crate::text;
use crate::width::ellipsize;
use crate::ytdlp;

pub const BG: Rgb = Rgb(10, 8, 16);
pub const PANEL: Rgb = Rgb(17, 13, 27);
pub const PANEL2: Rgb = Rgb(32, 24, 48);
pub const PINK: Rgb = Rgb(255, 46, 136);
pub const CYAN: Rgb = Rgb(0, 229, 255);
pub const LIME: Rgb = Rgb(170, 255, 60);
pub const YELLOW: Rgb = Rgb(255, 220, 40);
pub const PURPLE: Rgb = Rgb(150, 80, 255);
pub const ORANGE: Rgb = Rgb(255, 130, 50);
pub const WHITE: Rgb = Rgb(240, 238, 248);
pub const GREY: Rgb = Rgb(142, 134, 166);
pub const DARK: Rgb = Rgb(78, 70, 104);
pub const BLACK: Rgb = Rgb(0, 0, 0);
pub const RED: Rgb = Rgb(255, 84, 96);

pub fn platform_color(p: Platform) -> Rgb {
    match p {
        Platform::Youtube => PINK,
        Platform::Tiktok => CYAN,
        Platform::Instagram => ORANGE,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PlayKind {
    Empty,
    Connecting,
    Live,
    Sim,
}

#[derive(Default)]
pub struct FeedState {
    pub items: Vec<Item>,
    pub selected: usize,
    pub loading: bool,
    pub demo: bool,
    pub loaded: bool,
    pub error: Option<String>,
}

pub enum AppEvent {
    Feed {
        platform: Platform,
        generation: u64,
        result: Result<Vec<Item>, String>,
    },
    Login {
        platform: Platform,
        result: Result<String, String>,
    },
    Prefetched(PrefetchMsg),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PromptKind {
    Target,
}

pub struct Prompt {
    pub kind: PromptKind,
    pub input: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LRow {
    Platform,
    Method,
    Browser,
    File,
    User,
    Pass,
    Test,
}

pub struct LoginUi {
    pub platform_idx: usize,
    pub row: usize,
    pub accounts: Accounts,
    pub editing: Option<String>,
    pub testing: bool,
    pub msg: Option<(bool, String)>,
}

impl LoginUi {
    pub fn new(accounts: &Accounts) -> LoginUi {
        let mut working = accounts.clone();
        for p in Platform::ALL {
            if !p.method_kinds().contains(&working.get(p).method.kind()) {
                working.get_mut(p).method = LoginMethod::None;
            }
            // Round-trip through the working copy: verification only holds for
            // the method that was actually tested.
            if working.get(p).method.is_none() {
                working.get_mut(p).verified = false;
            }
        }
        LoginUi {
            platform_idx: 0,
            row: 0,
            accounts: working,
            editing: None,
            testing: false,
            msg: None,
        }
    }

    pub fn platform(&self) -> Platform {
        Platform::from_index(self.platform_idx)
    }

    pub fn rows(&self, p: Platform) -> Vec<LRow> {
        let k = self.accounts.get(p).method.kind();
        let mut v = vec![LRow::Platform, LRow::Method];
        match k {
            MethodKind::None => {}
            MethodKind::Browser => v.push(LRow::Browser),
            MethodKind::CookiesFile => v.push(LRow::File),
            MethodKind::Password => {
                v.push(LRow::User);
                v.push(LRow::Pass);
            }
        }
        v.push(LRow::Test);
        v
    }

    fn clamp_row(&mut self) {
        let n = self.rows(self.platform()).len();
        if self.row >= n {
            self.row = n.saturating_sub(1);
        }
    }

    fn cycle_method(&mut self, dir: i32) {
        let p = self.platform();
        let kinds = p.method_kinds();
        let cur = self.accounts.get(p).method.kind();
        let pos = kinds.iter().position(|k| *k == cur).unwrap_or(0) as i32;
        let next = (pos + dir).rem_euclid(kinds.len() as i32) as usize;
        self.accounts.get_mut(p).method = LoginMethod::default_for(kinds[next]);
        self.editing = None;
        self.clamp_row();
    }

    fn cycle_browser(&mut self, dir: i32) {
        let p = self.platform();
        let acc = self.accounts.get_mut(p);
        if let LoginMethod::Browser { browser } = &mut acc.method {
            let pos = BROWSERS
                .iter()
                .position(|b| b.eq_ignore_ascii_case(browser))
                .unwrap_or(0) as i32;
            let next = (pos + dir).rem_euclid(BROWSERS.len() as i32) as usize;
            *browser = BROWSERS[next].to_string();
        }
    }
}

#[allow(clippy::large_enum_variant)]
pub enum Mode {
    Normal,
    Help,
    Login(LoginUi),
    Prompt(Prompt),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub video_x: u16,
    pub video_y: u16,
    pub video_w: u16,
    pub video_h: u16,
    pub progress_y: u16,
    pub status_y: u16,
    pub show_panels: bool,
    pub right_x: u16,
}

pub struct App {
    pub cfg: Config,
    pub buf: Buffer,
    pub feeds: [FeedState; 3],
    pub generation: [u64; 3],
    pub platform_idx: usize,
    pub mode: Mode,
    tx: Sender<AppEvent>,
    rx: Receiver<AppEvent>,
    pub player: Option<Player>,
    pub cache: Arc<ResolveCache>,
    prefetcher: Prefetcher,
    pub sim: Option<Sim>,
    pub frame_buf: Option<Vec<u8>>,
    pub play_kind: PlayKind,
    pub player_started: Option<Instant>,
    pub paused: bool,
    pub ended: bool,
    pub live_frames: u64,
    pub fps_target: u8,
    pub frame_ticks: u32,
    pub fps_shown: u32,
    fps_mark: Instant,
    pub started: Instant,
    pub status: Option<(String, Rgb, Instant)>,
    pub dims: (u32, u32),
    pub dirty: bool,
    pub quit: bool,
}

/// Fill in what a flat-playlist entry left blank (YouTube hashtag pages carry
/// only id, title and URL). Returns true when any field changed.
fn apply_meta(it: &mut Item, meta: ytdlp::Meta) -> bool {
    let mut changed = false;
    let unknown_author = feed::unknown_author();
    if let Some(a) = &meta.author {
        if it.author == unknown_author {
            it.author = a.clone();
            changed = true;
        }
    }
    if it.duration.is_none() && meta.duration.is_some() {
        it.duration = meta.duration;
        changed = true;
    }
    if it.views.is_none() && meta.views.is_some() {
        it.views = meta.views;
        changed = true;
    }
    if it.likes.is_none() && meta.likes.is_some() {
        it.likes = meta.likes;
        changed = true;
    }
    changed
}

impl App {
    pub fn new(cfg: Config, start_platform: Option<Platform>, demo: bool) -> App {
        let (tx, rx) = mpsc::channel();
        let platform_idx = start_platform.unwrap_or(cfg.platform).index();
        let fps_target = cfg.clamped_fps();
        let mut feeds = [
            FeedState::default(),
            FeedState::default(),
            FeedState::default(),
        ];
        if demo {
            for p in Platform::ALL {
                let fs = &mut feeds[p.index()];
                fs.items = feed::demo_feed(p);
                fs.demo = true;
                fs.loaded = true;
            }
        }
        let now = Instant::now();
        let cache = ResolveCache::new();
        let notify_tx = tx.clone();
        let prefetcher = Prefetcher::start(Arc::clone(&cache), move |msg| {
            let _ = notify_tx.send(AppEvent::Prefetched(msg));
        });
        App {
            cfg,
            buf: Buffer::new(80, 24),
            feeds,
            generation: [0; 3],
            platform_idx,
            mode: Mode::Normal,
            tx,
            rx,
            player: None,
            cache,
            prefetcher,
            sim: None,
            frame_buf: None,
            play_kind: PlayKind::Empty,
            player_started: None,
            paused: false,
            ended: false,
            live_frames: 0,
            fps_target,
            frame_ticks: 0,
            fps_shown: 0,
            fps_mark: now,
            started: now,
            status: None,
            dims: (0, 0),
            dirty: true,
            quit: false,
        }
    }

    pub fn platform(&self) -> Platform {
        Platform::from_index(self.platform_idx)
    }

    /// Audio state label for the vitals panel: off when muted or silent, else
    /// the player name (mpv / ffplay) once one is attached.
    pub fn audio_state(&self) -> String {
        let backend = self.player.as_ref().and_then(|p| p.audio_backend());
        let volume = self.cfg.clamped_volume().to_string();
        match (self.cfg.mute, backend) {
            (true, Some(b)) => text::fmt("audio.muted", &[("backend", b), ("volume", &volume)]),
            (false, Some(b)) => text::fmt("audio.playing", &[("backend", b), ("volume", &volume)]),
            _ => text::get("audio.off").to_string(),
        }
    }

    pub fn current_item(&self) -> Option<&Item> {
        let fs = &self.feeds[self.platform_idx];
        fs.items.get(fs.selected)
    }

    pub fn set_status(&mut self, msg: impl Into<String>, col: Rgb) {
        self.status = Some((msg.into(), col, Instant::now() + Duration::from_secs(5)));
        self.dirty = true;
    }

    pub fn spinner(&self, tick: u128) -> char {
        const S: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
        S[(tick as usize) % S.len()]
    }

    /// Video pixel dimensions for the current terminal, in half-block pixels.
    pub fn layout(&self) -> Layout {
        let w = self.buf.w;
        let h = self.buf.h;
        let body_y = 1u16;
        let body_h = h.saturating_sub(2);
        let avail_h_px = body_h.saturating_sub(2).saturating_mul(2);
        let h_cap = avail_h_px.min(128);
        let w_cap = w.saturating_sub(8).min(72);
        let mut w_px = (((h_cap as f32 * 9.0 / 16.0).round() as u16).min(w_cap)) & !1;
        if w_px < 8 {
            w_px = 8;
        }
        let h_px = ((((w_px as f32 * 16.0 / 9.0) / 2.0).round() as u16) * 2).min(h_cap) & !1;
        let h_px = h_px.max(2);
        let vrows = h_px / 2;
        let video_y = body_y + body_h.saturating_sub(vrows + 2) / 2;
        let progress_y = video_y + vrows;
        let status_y = progress_y + 1;
        let side = w.saturating_sub(w_px) / 2;
        let right_x = side + w_px + 2;
        let show_panels = w >= 76 && side >= 22 && w.saturating_sub(right_x) >= 20;
        let video_x = if show_panels {
            side
        } else {
            w.saturating_sub(w_px) / 2
        };
        Layout {
            video_x,
            video_y,
            video_w: w_px,
            video_h: h_px,
            progress_y,
            status_y,
            show_panels,
            right_x,
        }
    }

    // ---------------------------------------------------------------- lifecycle

    pub fn run(mut self) -> io::Result<()> {
        let mut stdout = io::stdout();
        enable_raw_mode()?;
        execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            Hide,
            Clear(ClearType::All)
        )?;
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = disable_raw_mode();
            let _ = execute!(
                io::stdout(),
                DisableMouseCapture,
                LeaveAlternateScreen,
                Show,
                crossterm::style::ResetColor
            );
            prev_hook(info);
        }));

        let (cw, ch) = crossterm::terminal::size().unwrap_or((80, 24));
        self.handle_resize(cw, ch, true);
        self.boot();
        let result = self.event_loop(&mut stdout);
        let _ = disable_raw_mode();
        let _ = execute!(
            stdout,
            DisableMouseCapture,
            LeaveAlternateScreen,
            Show,
            crossterm::style::ResetColor,
            MoveTo(0, 0)
        );
        result
    }

    fn boot(&mut self) {
        let lay = self.layout();
        self.dims = (lay.video_w as u32, lay.video_h as u32);
        let p = self.platform();
        self.ensure_feed(p);
        if !self.feeds[self.platform_idx].items.is_empty() {
            self.start_current();
        }
    }

    fn handle_resize(&mut self, cw: u16, ch: u16, initial: bool) {
        self.buf.resize(cw, ch);
        let lay = self.layout();
        let new_dims = (lay.video_w as u32, lay.video_h as u32);
        let changed = new_dims != self.dims;
        self.dims = new_dims;
        if !initial && changed && !self.feeds[self.platform_idx].items.is_empty() {
            self.start_current();
        }
        self.dirty = true;
    }

    fn event_loop(&mut self, out: &mut impl Write) -> io::Result<()> {
        let mut next_frame = Instant::now();
        loop {
            if self.quit || crate::TERMINATE.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            let frame_dt = Duration::from_millis(1000 / self.fps_target.max(1) as u64);
            let now = Instant::now();
            let wait = next_frame
                .saturating_duration_since(now)
                .min(Duration::from_millis(100));
            let mut had_event = false;
            if event::poll(wait)? {
                for _ in 0..16 {
                    match event::read()? {
                        Event::Key(k) if k.kind != KeyEventKind::Release => {
                            self.on_key(k);
                            had_event = true;
                        }
                        Event::Mouse(m) => {
                            self.on_mouse(m);
                            had_event = true;
                        }
                        Event::Resize(cw, ch) => {
                            self.handle_resize(cw, ch, false);
                            had_event = true;
                        }
                        _ => {}
                    }
                    if self.quit || !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
            self.pump_events();
            let now = Instant::now();
            if now >= next_frame {
                next_frame = now + frame_dt;
                self.on_frame(out)?;
            } else if had_event || self.dirty {
                self.render(out)?;
            }
        }
        Ok(())
    }

    fn on_frame(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.pump_events();
        self.dirty |= self.tick_playback();
        self.frame_ticks += 1;
        let now = Instant::now();
        if now.duration_since(self.fps_mark) >= Duration::from_secs(1) {
            self.fps_shown = self.frame_ticks;
            self.frame_ticks = 0;
            self.fps_mark = now;
            self.dirty = true;
        }
        if let Some((_, _, until)) = &self.status {
            if now >= *until {
                self.status = None;
                self.dirty = true;
            }
        }
        // A running login probe animates its spinner in the modal.
        if let Mode::Login(ui) = &self.mode {
            if ui.testing {
                self.dirty = true;
            }
        }
        // Paused / idle: skip the whole compose + diff write when nothing moved.
        if self.dirty {
            self.render(out)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ app events

    fn pump_events(&mut self) {
        loop {
            match self.rx.try_recv() {
                Ok(ev) => self.on_app_event(ev),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
    }

    fn on_app_event(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::Feed {
                platform,
                generation,
                result,
            } => self.on_feed_result(platform, generation, result),
            AppEvent::Login { platform, result } => self.on_login_result(platform, result),
            AppEvent::Prefetched(msg) => self.on_prefetched(msg),
        }
    }

    /// Fill in what a flat-playlist entry left blank (YouTube hashtag pages
    /// carry only id, title and URL).
    fn on_feed_result(
        &mut self,
        platform: Platform,
        generation: u64,
        result: Result<Vec<Item>, String>,
    ) {
        let idx = platform.index();
        if generation != self.generation[idx] {
            return;
        }
        // The feed was refetched: cached stream URLs may be stale.
        self.cache.clear();
        self.prefetcher.clear();
        let loaded_ok;
        {
            let fs = &mut self.feeds[idx];
            fs.loading = false;
            fs.loaded = true;
            match result {
                Ok(items) => {
                    fs.demo = false;
                    fs.error = if items.is_empty() {
                        Some(text::get("errors.feed_empty").to_string())
                    } else {
                        None
                    };
                    loaded_ok = !items.is_empty();
                    fs.items = items;
                    fs.selected = 0;
                }
                Err(e) => {
                    fs.items.clear();
                    fs.selected = 0;
                    fs.demo = false;
                    fs.error = Some(e);
                    loaded_ok = false;
                }
            }
        }
        if platform == self.platform() {
            if loaded_ok {
                self.start_current();
            } else {
                self.stop_playback();
                self.set_status(
                    text::fmt(
                        "errors.feed_unavailable_status",
                        &[("platform", platform.short())],
                    ),
                    YELLOW,
                );
            }
        }
        self.dirty = true;
    }

    fn on_login_result(&mut self, platform: Platform, result: Result<String, String>) {
        let has_login = self.cfg.accounts.get(platform).has_login();
        let (verified, note, ok_text) = match &result {
            Ok(t) => (has_login, t.clone(), true),
            Err(e) => (false, e.clone(), false),
        };
        {
            let acc = self.cfg.accounts.get_mut(platform);
            acc.verified = verified;
            acc.note = note.clone();
        }
        let _ = config::save(&self.cfg);
        if let Mode::Login(ui) = &mut self.mode {
            if ui.platform() == platform {
                let acc = ui.accounts.get_mut(platform);
                acc.verified = verified;
                acc.note = note.clone();
                ui.testing = false;
                let label = platform.label();
                let msg = match &result {
                    Ok(t) => {
                        if has_login {
                            let summary = ui.accounts.get(platform).method.summary();
                            text::fmt(
                                "login.result_ok",
                                &[("platform", label), ("method", &summary), ("title", t)],
                            )
                        } else {
                            text::fmt(
                                "login.result_anonymous",
                                &[("platform", label), ("title", t)],
                            )
                        }
                    }
                    Err(e) => text::fmt("login.result_failed", &[("error", e)]),
                };
                ui.msg = Some((ok_text, msg));
            }
        }
        if ok_text {
            // Credentials changed the picture: refetch this platform's live feed.
            let idx = platform.index();
            if !self.feeds[idx].demo {
                self.generation[idx] += 1;
                let fs = &mut self.feeds[idx];
                fs.items.clear();
                fs.selected = 0;
                fs.loaded = false;
                fs.loading = false;
                fs.error = None;
                if platform == self.platform() {
                    self.stop_playback();
                    self.ensure_feed(platform);
                }
            }
        }
        self.dirty = true;
    }

    /// Fetch author/length/counts for the playing reel and the next few in
    /// UP NEXT. One worker thread, strictly sequential, best effort: a failure
    /// Prefetch worker finished (or failed) one reel: fill in its metadata.
    fn on_prefetched(&mut self, msg: PrefetchMsg) {
        if !msg.ok {
            return;
        }
        let Some(meta) = msg.meta else {
            return;
        };
        let mut changed = false;
        for idx in 0..self.feeds.len() {
            let items = &mut self.feeds[idx].items;
            for it in items.iter_mut() {
                if it.url == msg.url {
                    changed |= apply_meta(it, meta.clone());
                }
            }
        }
        if changed {
            self.dirty = true;
        }
    }

    /// Queue the next reels on the current platform so scrolling is instant.
    /// The current item is left to the decoder (it resolves on demand and
    /// stores its result in the shared cache); the next few after it warm up
    /// in the background worker.
    fn schedule_prefetch(&mut self, current: &Item) {
        let idx = self.platform_idx;
        let fs = &self.feeds[idx];
        let n = fs.items.len();
        if n == 0 || fs.demo || !ytdlp::has("yt-dlp") {
            return;
        }
        let mut urls = Vec::new();
        for k in 1..=4.min(n - 1) {
            let it = &fs.items[(fs.selected + k) % n];
            if it.sim_dur.is_none()
                && it.direct.is_none()
                && it.url != current.url
                && !urls.contains(&it.url)
            {
                urls.push(it.url.clone());
            }
        }
        if urls.is_empty() {
            return;
        }
        let platform = self.platform();
        let auth = ytdlp::auth_args(&self.cfg.accounts.get(platform).method);
        self.prefetcher.enqueue(&urls, &auth);
    }

    // -------------------------------------------------------------- feeds

    fn ensure_feed(&mut self, p: Platform) {
        let idx = p.index();
        if self.feeds[idx].loading || self.feeds[idx].loaded || self.feeds[idx].demo {
            return;
        }
        if !ytdlp::has("yt-dlp") {
            let fs = &mut self.feeds[idx];
            fs.loaded = true;
            fs.error = Some(text::get("dependencies.ytdlp_missing").to_string());
            return;
        }
        self.generation[idx] += 1;
        let generation = self.generation[idx];
        {
            let fs = &mut self.feeds[idx];
            fs.loading = true;
            fs.error = None;
        }
        let tx = self.tx.clone();
        let target = self.cfg.targets.get(p).to_string();
        let accounts = self.cfg.accounts.clone();
        let _ = thread::Builder::new()
            .name("feed".to_string())
            .spawn(move || {
                let result = feed::fetch_feed(p, &target, &accounts, 30);
                let _ = tx.send(AppEvent::Feed {
                    platform: p,
                    generation,
                    result,
                });
            });
        self.dirty = true;
    }

    fn switch_platform(&mut self, p: Platform) {
        if p == self.platform() {
            return;
        }
        self.platform_idx = p.index();
        self.cfg.platform = p;
        let _ = config::save(&self.cfg);
        self.stop_playback();
        self.cache.clear();
        self.prefetcher.clear();
        self.ensure_feed(p);
        if !self.feeds[p.index()].items.is_empty() {
            self.start_current();
        }
        self.set_status(p.label().to_string(), platform_color(p));
        self.dirty = true;
    }

    fn reload_real(&mut self, p: Platform) {
        let idx = p.index();
        self.cache.clear();
        self.prefetcher.clear();
        self.generation[idx] += 1;
        {
            let fs = &mut self.feeds[idx];
            fs.items.clear();
            fs.selected = 0;
            fs.demo = false;
            fs.loaded = false;
            fs.loading = false;
            fs.error = None;
        }
        if p == self.platform() {
            self.stop_playback();
        }
        self.ensure_feed(p);
        self.set_status(
            text::fmt("settings.loading_feed", &[("platform", p.label())]),
            CYAN,
        );
    }

    fn load_demo(&mut self, p: Platform) {
        let idx = p.index();
        self.cache.clear();
        self.prefetcher.clear();
        self.generation[idx] += 1;
        {
            let fs = &mut self.feeds[idx];
            fs.items = feed::demo_feed(p);
            fs.selected = 0;
            fs.demo = true;
            fs.loading = false;
            fs.loaded = true;
            fs.error = None;
        }
        if p == self.platform() {
            self.start_current();
        }
        self.set_status(text::get("settings.demo_loaded"), LIME);
    }

    fn apply_target(&mut self, _kind: PromptKind, text: String) {
        let p = self.platform();
        self.cfg.targets.set(p, text);
        if let Err(e) = config::save(&self.cfg) {
            self.set_status(text::fmt("errors.config_save", &[("error", &e)]), RED);
        }
        self.reload_real(p);
        let label = feed::target_label(p, self.cfg.targets.get(p));
        self.set_status(
            text::fmt(
                "settings.target_applied",
                &[("platform", p.label()), ("target", &label)],
            ),
            CYAN,
        );
    }

    // ------------------------------------------------------------ playback

    pub fn stop_playback(&mut self) {
        self.player = None;
        self.sim = None;
        self.frame_buf = None;
        self.play_kind = PlayKind::Empty;
        self.player_started = None;
        self.live_frames = 0;
        self.paused = false;
        self.ended = false;
    }

    fn start_current(&mut self) {
        self.player = None;
        self.sim = None;
        self.frame_buf = None;
        self.play_kind = PlayKind::Empty;
        self.ended = false;
        self.paused = false;
        self.live_frames = 0;
        self.player_started = None;

        let Some(item) = self.current_item().cloned() else {
            return;
        };
        let lay = self.layout();
        let (w, h) = (lay.video_w as u32, lay.video_h as u32);
        if let Some(dur) = item.sim_dur {
            let mut sim = Sim::new(&item.id, w, h, dur);
            self.frame_buf = Some(sim.render().to_vec());
            self.sim = Some(sim);
            self.play_kind = PlayKind::Sim;
            return;
        }
        let auth = ytdlp::auth_args(&self.cfg.accounts.get(item.platform).method);
        let prefetched = item.direct.as_ref().map(|direct| crate::player::Resolved {
            video_url: direct.clone(),
            video_headers: String::new(),
            audio_url: Some(direct.clone()),
            audio_headers: String::new(),
            meta: ytdlp::Meta::default(),
        });
        let prefetched = prefetched.or_else(|| self.cache.get(&item.url));
        if prefetched.is_none() {
            // Reserve the URL so the worker does not resolve it a second time;
            // the decoder resolves it on demand and fills the cache.
            self.cache.claim(&item.url);
        }
        self.schedule_prefetch(&item);
        match Player::start(
            &item.url,
            &auth,
            w,
            h,
            self.fps_target,
            prefetched,
            if item.direct.is_some() {
                None
            } else {
                Some(Arc::clone(&self.cache))
            },
        ) {
            Ok(p) => {
                self.player = Some(p);
                self.play_kind = PlayKind::Connecting;
                self.player_started = Some(Instant::now());
            }
            Err(e) => self.fallback_sim(&item, &e),
        }
    }

    fn fallback_sim(&mut self, item: &Item, err: &str) {
        self.player = None;
        let lay = self.layout();
        let dur = item.sim_dur.unwrap_or_else(|| {
            item.duration
                .map(|d| (d as f32).clamp(4.0, 30.0))
                .unwrap_or(12.0)
        });
        let mut sim = Sim::new(&item.id, lay.video_w as u32, lay.video_h as u32, dur);
        self.frame_buf = Some(sim.render().to_vec());
        self.sim = Some(sim);
        self.play_kind = PlayKind::Sim;
        self.player_started = None;
        let detail = ellipsize(err, 64);
        self.set_status(
            text::fmt("playback.fallback", &[("error", &detail)]),
            YELLOW,
        );
    }

    /// Advance playback by one frame. Returns true when the picture changed.
    fn tick_playback(&mut self) -> bool {
        if self.paused {
            // Nothing is pulled from the decoder: its bounded channel fills and
            // the whole pipeline parks, so a paused reel costs no CPU.
            return false;
        }
        let mut changed = false;
        let dt = 1.0 / self.fps_target.max(1) as f32;
        let mut failed: Option<String> = None;
        let mut notice: Option<String> = None;
        let mut resolved_meta: Option<ytdlp::Meta> = None;
        let mut ended = false;
        if let Some(p) = self.player.as_ref() {
            loop {
                match p.rx.try_recv() {
                    Ok(PlayerMsg::Frame(f)) => {
                        self.frame_buf = Some(f);
                        self.live_frames += 1;
                        self.play_kind = PlayKind::Live;
                        changed = true;
                    }
                    Ok(PlayerMsg::Ended) => {
                        ended = true;
                        break;
                    }
                    Ok(PlayerMsg::Failed(e)) => {
                        failed = Some(e);
                        break;
                    }
                    Ok(PlayerMsg::Notice(n)) => {
                        notice = Some(n);
                    }
                    Ok(PlayerMsg::Resolved(meta)) => {
                        resolved_meta = Some(meta);
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        if self.play_kind == PlayKind::Connecting {
                            failed = Some(text::get("errors.decoder_exited").to_string());
                        }
                        break;
                    }
                }
            }
        }
        if let Some(meta) = resolved_meta {
            let idx = self.platform_idx;
            let sel = self.feeds[idx].selected;
            if let Some(it) = self.feeds[idx].items.get_mut(sel) {
                if apply_meta(it, meta) {
                    self.dirty = true;
                }
            }
        }
        if let Some(n) = notice {
            self.set_status(n, YELLOW);
        }
        if let Some(e) = failed {
            if let Some(item) = self.current_item().cloned() {
                self.fallback_sim(&item, &e);
            }
            return true;
        }
        if ended {
            self.on_clip_end();
            return true;
        }
        if self.play_kind == PlayKind::Connecting {
            if let Some(t0) = self.player_started {
                if t0.elapsed() > Duration::from_secs(25) {
                    if let Some(item) = self.current_item().cloned() {
                        self.fallback_sim(&item, text::get("errors.decoder_timeout"));
                        return true;
                    }
                }
            }
            // Keep the spinner and the card gradient moving while waiting.
            changed = true;
        }
        if let Some(s) = self.sim.as_mut() {
            let sim_ended = s.step(dt);
            self.frame_buf = Some(s.render().to_vec());
            changed = true;
            if sim_ended {
                self.on_clip_end();
            }
        }
        changed
    }

    fn on_clip_end(&mut self) {
        let n = self.feeds[self.platform_idx].items.len();
        if n == 0 {
            return;
        }
        if let Mode::Login(_) = self.mode {
            // Don't churn the decoder while the login modal is open.
            self.ended = true;
            return;
        }
        if self.cfg.autoplay {
            if n > 1 {
                self.scroll(1);
            } else {
                self.start_current();
            }
        } else {
            self.ended = true;
            self.dirty = true;
        }
    }

    fn scroll(&mut self, delta: i32) {
        let idx = self.platform_idx;
        let n = self.feeds[idx].items.len() as i64;
        if n == 0 {
            return;
        }
        let cur = self.feeds[idx].selected as i64;
        let next = (cur + delta as i64).rem_euclid(n) as usize;
        if next != self.feeds[idx].selected || self.ended {
            self.feeds[idx].selected = next;
            self.start_current();
            self.dirty = true;
        }
    }

    fn scroll_to(&mut self, target: usize) {
        let idx = self.platform_idx;
        let n = self.feeds[idx].items.len();
        if n == 0 {
            return;
        }
        let next = target.min(n - 1);
        if next != self.feeds[idx].selected || self.ended {
            self.feeds[idx].selected = next;
            self.start_current();
            self.dirty = true;
        }
    }

    fn toggle_pause(&mut self) {
        if self.feeds[self.platform_idx].items.is_empty() {
            return;
        }
        if self.ended {
            self.start_current();
            return;
        }
        self.paused = !self.paused;
        if let Some(p) = self.player.as_ref() {
            p.set_paused(self.paused);
        }
        let (msg, col) = if self.paused {
            (text::get("playback.status_paused_toast"), YELLOW)
        } else {
            (text::get("playback.status_playing"), LIME)
        };
        self.set_status(msg, col);
    }

    fn adjust_volume(&mut self, delta: i16) {
        let next = (i16::from(self.cfg.clamped_volume()) + delta).clamp(0, 100) as u8;
        self.cfg.volume = next;
        if let Some(p) = self.player.as_ref() {
            p.set_volume(next);
        }
        if let Err(e) = config::save(&self.cfg) {
            self.set_status(text::fmt("errors.config_save", &[("error", &e)]), RED);
            return;
        }
        let col = if next == 0 { YELLOW } else { CYAN };
        self.set_status(
            text::fmt("audio.toast_volume", &[("volume", &next.to_string())]),
            col,
        );
    }

    fn toggle_mute(&mut self) {
        self.cfg.mute = !self.cfg.mute;
        let muted = self.cfg.mute;
        if let Some(p) = self.player.as_ref() {
            p.set_muted(muted);
        }
        if let Err(e) = config::save(&self.cfg) {
            self.set_status(text::fmt("errors.config_save", &[("error", &e)]), RED);
            return;
        }
        if muted {
            self.set_status(text::get("audio.toast_off"), YELLOW);
        } else if self.play_kind == PlayKind::Live
            || self.play_kind == PlayKind::Connecting
            || self.player.is_some()
        {
            let has_audio = self
                .player
                .as_ref()
                .map(|p| p.audio_backend().is_some())
                .unwrap_or(false);
            if has_audio {
                self.set_status(text::get("audio.toast_on"), LIME);
            } else {
                self.set_status(text::get("audio.no_player_toast"), YELLOW);
            }
        } else {
            self.set_status(text::get("audio.toast_on"), LIME);
        }
    }

    fn toggle_like(&mut self) {
        let Some(item) = self.current_item().cloned() else {
            return;
        };
        if let Some(pos) = self.cfg.liked.iter().position(|id| id == &item.id) {
            self.cfg.liked.remove(pos);
            self.set_status(text::get("sidebar.toast_unliked"), GREY);
        } else {
            self.cfg.liked.push(item.id.clone());
            self.set_status(text::get("sidebar.toast_liked"), PINK);
        }
        if let Err(e) = config::save(&self.cfg) {
            self.set_status(text::fmt("errors.config_save", &[("error", &e)]), RED);
        }
    }

    fn toggle_bookmark(&mut self) {
        let Some(item) = self.current_item().cloned() else {
            return;
        };
        if let Some(pos) = self.cfg.bookmarks.iter().position(|b| b.id == item.id) {
            self.cfg.bookmarks.remove(pos);
            self.set_status(text::get("sidebar.toast_unsaved"), GREY);
        } else {
            self.cfg.bookmarks.push(SavedItem {
                id: item.id.clone(),
                platform: item.platform,
                title: item.title.clone(),
                author: item.author.clone(),
                url: item.url.clone(),
            });
            self.set_status(text::get("sidebar.toast_saved"), YELLOW);
        }
        if let Err(e) = config::save(&self.cfg) {
            self.set_status(text::fmt("errors.config_save", &[("error", &e)]), RED);
        }
    }

    fn open_current(&mut self) {
        let Some(item) = self.current_item() else {
            return;
        };
        if item.url.starts_with("http://") || item.url.starts_with("https://") {
            let url = item.url.clone();
            ytdlp::open_url(&url);
            self.set_status(text::get("sidebar.toast_opened"), CYAN);
        } else {
            self.set_status(text::get("sidebar.toast_demo_nothing"), GREY);
        }
    }

    // --------------------------------------------------------------- input

    fn on_key(&mut self, key: KeyEvent) {
        self.dirty = true;
        let mode = std::mem::replace(&mut self.mode, Mode::Normal);
        match mode {
            Mode::Help => {
                self.mode = Mode::Normal;
            }
            Mode::Prompt(mut pr) => {
                let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                match key.code {
                    KeyCode::Esc => {
                        self.mode = Mode::Normal;
                    }
                    KeyCode::Enter => {
                        let text = pr.input.trim().to_string();
                        self.mode = Mode::Normal;
                        self.apply_target(pr.kind, text);
                    }
                    KeyCode::Backspace => {
                        pr.input.pop();
                        self.mode = Mode::Prompt(pr);
                    }
                    KeyCode::Char('u') if ctrl => {
                        pr.input.clear();
                        self.mode = Mode::Prompt(pr);
                    }
                    KeyCode::Char('c') if ctrl => {
                        self.quit = true;
                    }
                    KeyCode::Char(c)
                        if !ctrl && !c.is_control() && pr.input.chars().count() < 160 =>
                    {
                        pr.input.push(c);
                        self.mode = Mode::Prompt(pr);
                    }
                    _ => {
                        self.mode = Mode::Prompt(pr);
                    }
                }
            }
            Mode::Login(mut ui) => {
                let keep_open = self.login_key(&mut ui, key);
                if keep_open {
                    self.mode = Mode::Login(ui);
                } else {
                    self.mode = Mode::Normal;
                }
            }
            Mode::Normal => self.on_normal_key(key),
        }
    }

    fn on_normal_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if let KeyCode::Char('c') = key.code {
                self.quit = true;
            }
            return;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Up | KeyCode::Char('k') => self.scroll(-1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll(1),
            KeyCode::PageUp => self.scroll(-3),
            KeyCode::PageDown => self.scroll(3),
            KeyCode::Home | KeyCode::Char('g') => self.scroll_to(0),
            KeyCode::End | KeyCode::Char('G') => self.scroll_to(usize::MAX),
            KeyCode::Left => {
                self.switch_platform(Platform::from_index((self.platform_idx + 2) % 3))
            }
            KeyCode::Right | KeyCode::Tab => {
                self.switch_platform(Platform::from_index((self.platform_idx + 1) % 3))
            }
            KeyCode::BackTab => {
                self.switch_platform(Platform::from_index((self.platform_idx + 2) % 3))
            }
            KeyCode::Char('1') => self.switch_platform(Platform::Youtube),
            KeyCode::Char('2') => self.switch_platform(Platform::Tiktok),
            KeyCode::Char('3') => self.switch_platform(Platform::Instagram),
            KeyCode::Char(' ') => self.toggle_pause(),
            KeyCode::Char('a') => {
                self.cfg.autoplay = !self.cfg.autoplay;
                let _ = config::save(&self.cfg);
                let on = self.cfg.autoplay;
                self.set_status(
                    if on {
                        text::get("settings.autoplay_on")
                    } else {
                        text::get("settings.autoplay_off")
                    },
                    CYAN,
                );
            }
            KeyCode::Char('m') => self.toggle_mute(),
            KeyCode::Char('+') | KeyCode::Char('=') => self.adjust_volume(5),
            KeyCode::Char('-') | KeyCode::Char('_') => self.adjust_volume(-5),
            KeyCode::Char('r') => self.reload_real(self.platform()),
            KeyCode::Char('d') => self.load_demo(self.platform()),
            KeyCode::Char('t') => {
                let cur = self.cfg.targets.get(self.platform()).to_string();
                self.mode = Mode::Prompt(Prompt {
                    kind: PromptKind::Target,
                    input: cur,
                });
            }
            KeyCode::Char('f') => self.toggle_like(),
            KeyCode::Char('b') => self.toggle_bookmark(),
            KeyCode::Char('o') => self.open_current(),
            KeyCode::Char('l') => {
                let mut ui = LoginUi::new(&self.cfg.accounts);
                ui.platform_idx = self.platform_idx;
                ui.clamp_row();
                self.mode = Mode::Login(ui);
            }
            KeyCode::Char('?') => self.mode = Mode::Help,
            _ => {}
        }
    }

    fn on_mouse(&mut self, m: MouseEvent) {
        let normal = matches!(self.mode, Mode::Normal);
        match m.kind {
            MouseEventKind::ScrollDown => {
                if normal {
                    self.scroll(1);
                }
            }
            MouseEventKind::ScrollUp => {
                if normal {
                    self.scroll(-1);
                }
            }
            MouseEventKind::ScrollLeft => {
                if normal {
                    self.switch_platform(Platform::from_index((self.platform_idx + 2) % 3));
                }
            }
            MouseEventKind::ScrollRight => {
                if normal {
                    self.switch_platform(Platform::from_index((self.platform_idx + 1) % 3));
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if matches!(self.mode, Mode::Help) {
                    self.mode = Mode::Normal;
                    self.dirty = true;
                }
            }
            _ => {}
        }
    }

    fn login_key(&mut self, ui: &mut LoginUi, key: KeyEvent) -> bool {
        self.dirty = true;
        let p = ui.platform();
        let rows = ui.rows(p);
        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
            self.quit = true;
            return false;
        }
        if let Some(mut buf) = ui.editing.take() {
            match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let row = rows.get(ui.row).copied();
                    let acc = ui.accounts.get_mut(p);
                    match (row, &mut acc.method) {
                        (Some(LRow::File), LoginMethod::CookiesFile { path }) => {
                            *path = buf.trim().to_string()
                        }
                        (Some(LRow::User), LoginMethod::Password { username, .. }) => {
                            *username = buf.trim().to_string()
                        }
                        (Some(LRow::Pass), LoginMethod::Password { password, .. }) => {
                            *password = buf
                        }
                        _ => {}
                    }
                }
                KeyCode::Backspace => {
                    buf.pop();
                    ui.editing = Some(buf);
                }
                KeyCode::Char(c) if !c.is_control() && buf.chars().count() < 256 => {
                    buf.push(c);
                    ui.editing = Some(buf);
                }
                _ => {
                    ui.editing = Some(buf);
                }
            }
            return true;
        }
        if ui.testing && key.code != KeyCode::Esc {
            return true;
        }
        let n = rows.len().max(1);
        match key.code {
            KeyCode::Esc => return false,
            KeyCode::Up => ui.row = (ui.row + n - 1) % n,
            KeyCode::Down => ui.row = (ui.row + 1) % n,
            KeyCode::Left | KeyCode::Right => {
                let dir = if key.code == KeyCode::Right { 1 } else { -1 };
                match rows.get(ui.row).copied() {
                    Some(LRow::Platform) => {
                        ui.platform_idx = (ui.platform_idx as i32 + dir).rem_euclid(3) as usize;
                        ui.editing = None;
                        ui.msg = None;
                        ui.clamp_row();
                    }
                    Some(LRow::Method) => ui.cycle_method(dir),
                    Some(LRow::Browser) => ui.cycle_browser(dir),
                    _ => {}
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => match rows.get(ui.row).copied() {
                Some(LRow::Platform) => {
                    ui.platform_idx = (ui.platform_idx + 1) % 3;
                    ui.editing = None;
                    ui.msg = None;
                    ui.clamp_row();
                }
                Some(LRow::Method) => ui.cycle_method(1),
                Some(LRow::Browser) => ui.cycle_browser(1),
                Some(LRow::File) => {
                    let cur = match &ui.accounts.get(p).method {
                        LoginMethod::CookiesFile { path } => path.clone(),
                        _ => String::new(),
                    };
                    ui.editing = Some(cur);
                }
                Some(LRow::User) => {
                    let cur = match &ui.accounts.get(p).method {
                        LoginMethod::Password { username, .. } => username.clone(),
                        _ => String::new(),
                    };
                    ui.editing = Some(cur);
                }
                Some(LRow::Pass) => {
                    let cur = match &ui.accounts.get(p).method {
                        LoginMethod::Password { password, .. } => password.clone(),
                        _ => String::new(),
                    };
                    ui.editing = Some(cur);
                }
                Some(LRow::Test) if !ui.testing => self.start_login_test(ui),
                Some(LRow::Test) => {}
                None => {}
            },
            _ => {}
        }
        true
    }

    fn start_login_test(&mut self, ui: &mut LoginUi) {
        let p = ui.platform();
        self.cfg.accounts = ui.accounts.clone();
        if let Err(e) = config::save(&self.cfg) {
            ui.msg = Some((false, text::fmt("errors.config_save", &[("error", &e)])));
            return;
        }
        ui.testing = true;
        ui.msg = None;
        if !ytdlp::has("yt-dlp") {
            ui.testing = false;
            ui.msg = Some((false, text::get("login.no_ytdlp").to_string()));
            return;
        }
        let accounts = self.cfg.accounts.clone();
        let target = self.cfg.targets.get(p).to_string();
        let tx = self.tx.clone();
        let _ = thread::Builder::new()
            .name("login-test".to_string())
            .spawn(move || {
                let result = ytdlp::verify_account(p, &target, &accounts);
                let _ = tx.send(AppEvent::Login {
                    platform: p,
                    result,
                });
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo_app() -> App {
        // Keep tests away from the real user config.
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let p = std::env::temp_dir().join(format!("brainrot-test-{}.json", std::process::id()));
            std::env::set_var("BRAINROT_CONFIG", p);
        });
        let mut app = App::new(Config::default(), Some(Platform::Youtube), true);
        app.buf.resize(116, 34);
        let lay = app.layout();
        app.dims = (lay.video_w as u32, lay.video_h as u32);
        app.start_current();
        app
    }

    #[test]
    fn wheel_and_arrows_scroll_and_wrap() {
        let mut app = demo_app();
        assert_eq!(app.feeds[0].selected, 0);
        app.scroll(1);
        assert_eq!(app.feeds[0].selected, 1);
        app.scroll(-1);
        assert_eq!(app.feeds[0].selected, 0);
        app.scroll(-1);
        assert_eq!(app.feeds[0].selected, 7, "wrap to last");
        app.scroll(1);
        assert_eq!(app.feeds[0].selected, 0, "wrap to first");
        app.scroll_to(usize::MAX);
        assert_eq!(app.feeds[0].selected, 7);
        assert!(matches!(app.play_kind, PlayKind::Sim));
    }

    #[test]
    fn mouse_wheel_events_scroll() {
        use crossterm::event::{KeyModifiers, MouseEventKind};
        let mut app = demo_app();
        let ev = |kind| MouseEvent {
            kind,
            column: 50,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        app.on_mouse(ev(MouseEventKind::ScrollDown));
        assert_eq!(app.feeds[0].selected, 1);
        app.on_mouse(ev(MouseEventKind::ScrollDown));
        assert_eq!(app.feeds[0].selected, 2);
        app.on_mouse(ev(MouseEventKind::ScrollUp));
        app.on_mouse(ev(MouseEventKind::ScrollUp));
        app.on_mouse(ev(MouseEventKind::ScrollUp));
        assert_eq!(app.feeds[0].selected, 7);
    }

    #[test]
    fn platform_switch_keeps_separate_feeds() {
        let mut app = demo_app();
        app.scroll(1);
        app.switch_platform(Platform::Tiktok);
        assert_eq!(app.platform(), Platform::Tiktok);
        assert_eq!(app.feeds[1].selected, 0);
        assert!(app.feeds[1].items[0].id.starts_with("demo-tiktok"));
        app.switch_platform(Platform::Youtube);
        assert_eq!(app.feeds[0].selected, 1, "youtube position preserved");
    }

    #[test]
    fn paused_sim_does_not_advance() {
        let mut app = demo_app();
        app.tick_playback();
        let t1 = app.sim.as_ref().unwrap().t;
        assert!(t1 > 0.0);
        app.paused = true;
        let frame = app.sim.as_ref().unwrap().t;
        app.tick_playback();
        app.tick_playback();
        assert_eq!(
            app.sim.as_ref().unwrap().t,
            frame,
            "paused playback must not advance"
        );
        assert!(!app.ended);
    }

    #[test]
    fn clip_end_autoplays_next_reel() {
        let mut app = demo_app();
        app.cfg.autoplay = true;
        app.on_clip_end();
        assert_eq!(app.feeds[0].selected, 1);
        app.cfg.autoplay = false;
        app.on_clip_end();
        assert_eq!(app.feeds[0].selected, 1);
        assert!(app.ended, "with autoplay off the clip stops at the end");
    }

    #[test]
    fn like_and_bookmark_persist_in_config() {
        let mut app = demo_app();
        let id = app.current_item().unwrap().id.clone();
        app.toggle_like();
        assert!(app.cfg.liked.contains(&id));
        app.toggle_like();
        assert!(!app.cfg.liked.contains(&id));
        app.toggle_bookmark();
        assert!(app.cfg.bookmarks.iter().any(|b| b.id == id));
        app.toggle_bookmark();
        assert!(!app.cfg.bookmarks.iter().any(|b| b.id == id));
    }

    #[test]
    fn mute_toggles_and_reflects_in_audio_state() {
        let mut app = demo_app();
        assert!(!app.cfg.mute);
        assert_eq!(app.audio_state(), text::get("audio.off"));
        app.toggle_mute();
        assert!(app.cfg.mute);
        assert_eq!(app.audio_state(), text::get("audio.off"));
        app.toggle_mute();
        assert!(!app.cfg.mute);
        assert_eq!(app.audio_state(), text::get("audio.off"));
        // A silent demo reel still reports its configured volume when a player
        // backend is attached; with none attached the row stays "off".
        app.cfg.volume = 60;
        assert_eq!(app.audio_state(), text::get("audio.off"));
    }

    #[test]
    fn volume_adjusts_clamps_and_persists() {
        let mut app = demo_app();
        assert_eq!(app.cfg.volume, 100);
        app.adjust_volume(5);
        assert_eq!(app.cfg.volume, 100, "volume clamps at 100");
        app.adjust_volume(-55);
        assert_eq!(app.cfg.volume, 45);
        app.adjust_volume(-100);
        assert_eq!(app.cfg.volume, 0, "volume clamps at 0");
        app.adjust_volume(5);
        assert_eq!(app.cfg.volume, 5);
    }

    #[test]
    #[allow(clippy::manual_is_multiple_of)]
    fn layout_fits_terminal() {
        for (w, h) in [(116u16, 34u16), (80, 24), (64, 18), (200, 60), (90, 26)] {
            let mut app = App::new(Config::default(), None, false);
            app.buf.resize(w, h);
            let lay = app.layout();
            assert!(
                lay.video_x + lay.video_w <= w,
                "video fits width at {w}x{h}"
            );
            assert!(
                lay.progress_y < h && lay.status_y < h,
                "bars fit height at {w}x{h}"
            );
            assert!(lay.video_h >= 2 && lay.video_h % 2 == 0);
            assert!(lay.video_h / 2 + 2 < h, "video + bars fit body at {w}x{h}");
            if w >= 100 && h >= 30 {
                assert!(lay.show_panels, "panels on at {w}x{h}");
                assert!(lay.right_x + 20 <= w);
            }
        }
    }
}

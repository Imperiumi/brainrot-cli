//! Rendering for the TUI: header/footer, side panels, video stage with caption
//! and progress, and the modal overlays (help, target prompt, login manager).

use std::io::{self, Write};
use std::time::Instant;

use crate::app::{
    platform_color, App, LRow, Layout, LoginUi, Mode, PlayKind, PromptKind, BG, BLACK, CYAN, DARK,
    GREY, LIME, ORANGE, PANEL, PANEL2, PINK, PURPLE, RED, WHITE, YELLOW,
};
use crate::config::{Config, LoginMethod, Platform};
use crate::feed::{self, Item};
use crate::render::{fmt_bytes, fmt_count, fmt_time, vw, Buffer, Rgb};
use crate::text;
use crate::width::{ellipsize, wrap};
use crate::ytdlp;

const CAPTION_BG: [Rgb; 5] = [LIME, CYAN, YELLOW, PINK, ORANGE];
const RULE: Rgb = Rgb(48, 38, 70);
const MIN_W: u16 = 64;
const MIN_H: u16 = 18;

impl App {
    fn tick(&self) -> u128 {
        self.started.elapsed().as_millis() / 90
    }

    pub fn render(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.dirty = false;
        let w = self.buf.w;
        let h = self.buf.h;
        self.buf.clear(BG);
        if w < MIN_W || h < MIN_H {
            let l1 = text::get("interface.too_small_title");
            let l2 = text::fmt(
                "interface.too_small_body",
                &[
                    ("name", text::get("branding.cli_name")),
                    ("w", &MIN_W.to_string()),
                    ("h", &MIN_H.to_string()),
                ],
            );
            if h >= 2 {
                let x = w.saturating_sub(vw(l1)) / 2;
                self.buf.print(x, h / 2 - 1, l1, PINK, BG, true);
            }
            if h >= 3 {
                let x = w.saturating_sub(vw(&l2)) / 2;
                self.buf.print(x, h / 2, &l2, GREY, BG, false);
            }
            return self.buf.flush(out);
        }
        self.render_header();
        self.render_footer();
        let lay = self.layout();
        if lay.show_panels {
            self.draw_dividers(&lay);
            self.render_left_panel(&lay);
            self.render_right_panel(&lay);
        }
        self.render_stage(&lay);
        let spin = self.spinner(self.tick());
        let cur_platform = self.platform();
        let mode = std::mem::replace(&mut self.mode, Mode::Normal);
        match &mode {
            Mode::Normal => {}
            Mode::Help => render_help(&mut self.buf),
            Mode::Prompt(pr) => render_prompt(&mut self.buf, cur_platform, pr.kind, &pr.input),
            Mode::Login(ui) => render_login(&mut self.buf, ui, &self.cfg, spin),
        }
        self.mode = mode;
        self.buf.flush(out)
    }

    // ------------------------------------------------------------------ chrome

    fn render_header(&mut self) {
        let w = self.buf.w;
        self.buf.clear_rect(0, 0, w, 1, PANEL);
        let x = 1u16;
        let mut lx = self.buf.print(x, 0, "▚", PINK, PANEL, true);
        lx += self
            .buf
            .print(x + lx, 0, text::get("branding.name"), WHITE, PANEL, true);
        let mut left_end = x + lx;
        if w >= 116 {
            let tw =
                self.buf
                    .print_dim(left_end + 2, 0, text::get("branding.tagline"), GREY, PANEL);
            if tw > 0 {
                left_end += 2 + tw;
            }
        }

        // Login indicators, right aligned.
        let parts: Vec<(String, Rgb)> = Platform::ALL
            .iter()
            .map(|p| {
                let acc = self.cfg.accounts.get(*p);
                let (dot, col) = if acc.verified && acc.has_login() {
                    ("●", LIME)
                } else if acc.has_login() {
                    ("●", YELLOW)
                } else {
                    ("○", DARK)
                };
                (format!("{} {}", dot, p.short()), col)
            })
            .collect();
        let right_w: u16 = parts.iter().map(|(s, _)| vw(s)).sum::<u16>() + (parts.len() as u16 - 1);
        let right_start = w.saturating_sub(right_w + 1);
        let tabs_end = if right_start > left_end + 2 {
            let mut rx = right_start;
            for (i, (s, col)) in parts.iter().enumerate() {
                if i > 0 {
                    rx += self.buf.print(rx, 0, " ", GREY, PANEL, false);
                }
                rx += self.buf.print(rx, 0, s, *col, PANEL, false);
            }
            right_start.saturating_sub(1)
        } else {
            w.saturating_sub(1)
        };

        // Platform tabs, centred in whatever space is left. Widths follow the
        // labels in texts.toml so edited tab names still fit their plate.
        let labels: Vec<(&str, u16)> = [
            text::get("interface.tab_youtube"),
            text::get("interface.tab_tiktok"),
            text::get("interface.tab_instagram"),
        ]
        .into_iter()
        .map(|name| (name, vw(name).saturating_add(2).max(1)))
        .collect();
        let tabs_w: u16 =
            labels.iter().map(|(_, lw)| *lw).sum::<u16>() + labels.len().saturating_sub(1) as u16;
        let region_start = left_end + 2;
        let mut tx = if tabs_end > region_start && tabs_end.saturating_sub(region_start) >= tabs_w {
            region_start + (tabs_end - region_start - tabs_w) / 2
        } else {
            region_start
        };
        for (i, (name, lw)) in labels.iter().enumerate() {
            if tx + lw > tabs_end {
                break;
            }
            let p = Platform::from_index(i);
            let label = format!(" {} ", name);
            if p == self.platform() {
                let col = platform_color(p);
                self.buf.clear_rect(tx, 0, *lw, 1, col);
                self.buf.print_clipped(tx, 0, *lw, &label, BLACK, col, true);
            } else {
                self.buf.clear_rect(tx, 0, *lw, 1, PANEL2);
                self.buf
                    .print_clipped(tx, 0, *lw, &label, GREY, PANEL2, false);
            }
            tx += lw + 1;
        }
    }

    fn render_footer(&mut self) {
        let w = self.buf.w;
        let y = self.buf.h - 1;
        self.buf.clear_rect(0, y, w, 1, PANEL);
        let hints = if w >= 161 {
            text::get("shortcuts.footer_wide")
        } else if w >= 117 {
            text::get("shortcuts.footer_medium")
        } else {
            text::get("shortcuts.footer_narrow")
        };
        self.buf.print_clipped(0, y, w, hints, GREY, PANEL, false);
    }

    fn draw_dividers(&mut self, lay: &Layout) {
        let h = self.buf.h;
        let lx = lay.video_x.saturating_sub(1);
        let rx = lay.right_x.saturating_sub(1);
        for y in 1..h - 1 {
            self.buf.put(lx, y, '│', Rgb(40, 32, 62), BG, false);
            self.buf.put(rx, y, '│', Rgb(40, 32, 62), BG, false);
        }
    }

    // ------------------------------------------------------------- side panels

    fn render_left_panel(&mut self, lay: &Layout) {
        let h = self.buf.h;
        let x = 1u16;
        let mw = lay.video_x.saturating_sub(3);
        if mw < 8 {
            return;
        }
        let y_end = h - 2;
        let idx = self.platform_idx;
        let item = self.feeds[idx].items.get(self.feeds[idx].selected).cloned();
        let mut y = 1u16;
        let hw = self
            .buf
            .print_clipped(x, y, mw, text::get("sidebar.now_playing"), PINK, BG, true);
        let (badge, bcol) = if self.paused {
            (text::get("sidebar.badge_paused"), YELLOW)
        } else {
            match self.play_kind {
                PlayKind::Live => (text::get("sidebar.badge_live"), LIME),
                PlayKind::Sim => (text::get("sidebar.badge_sim"), YELLOW),
                PlayKind::Connecting => (text::get("sidebar.badge_tuning"), CYAN),
                PlayKind::Empty => (text::get("sidebar.badge_idle"), DARK),
            }
        };
        let bw = vw(badge);
        if mw > hw + bw + 1 {
            self.buf
                .print_clipped(x + mw - bw, y, bw, badge, bcol, BG, true);
        }
        y += 2;

        if let Some(it) = &item {
            for line in wrap(&it.title, mw as usize).into_iter().take(5) {
                if y > y_end {
                    break;
                }
                self.buf.print_clipped(x, y, mw, &line, WHITE, BG, true);
                y += 1;
            }
            if y <= y_end {
                let a = ellipsize(&it.author, mw as usize);
                self.buf.print_clipped(x, y, mw, &a, CYAN, BG, false);
                y += 1;
            }
            if y <= y_end {
                let target = feed::target_label(it.platform, self.cfg.targets.get(it.platform));
                let meta = text::fmt(
                    "sidebar.meta_line",
                    &[("platform", it.platform.short()), ("target", &target)],
                );
                let meta = ellipsize(&meta, mw as usize);
                self.buf.print_clipped(x, y, mw, &meta, GREY, BG, false);
                y += 1;
            }
            if y <= y_end {
                let stats = match (it.views, it.likes) {
                    (Some(v), Some(l)) => text::fmt(
                        "sidebar.stats_both",
                        &[("views", &fmt_count(v)), ("likes", &fmt_count(l))],
                    ),
                    (Some(v), None) => {
                        text::fmt("sidebar.stats_views", &[("views", &fmt_count(v))])
                    }
                    (None, Some(l)) => {
                        text::fmt("sidebar.stats_likes", &[("likes", &fmt_count(l))])
                    }
                    _ => text::get("sidebar.stats_none").to_string(),
                };
                self.buf.print_clipped(x, y, mw, &stats, YELLOW, BG, false);
                y += 1;
            }
            if y <= y_end {
                let fs = &self.feeds[idx];
                let suffix = if fs.demo {
                    text::get("sidebar.reel_demo_suffix")
                } else {
                    ""
                };
                let line = text::fmt(
                    "sidebar.reel_counter",
                    &[
                        ("index", &(fs.selected + 1).to_string()),
                        ("total", &fs.items.len().to_string()),
                        ("suffix", suffix),
                    ],
                );
                self.buf.print_clipped(x, y, mw, &line, GREY, BG, false);
                y += 1;
            }
            y += 1;
            let liked = self.cfg.liked.iter().any(|id| id == &it.id);
            let saved = self.cfg.bookmarks.iter().any(|b| b.id == it.id);
            if y <= y_end {
                if liked {
                    self.buf
                        .print_clipped(x, y, mw, text::get("sidebar.liked"), PINK, BG, true);
                } else {
                    self.buf.print_clipped(
                        x,
                        y,
                        mw,
                        text::get("sidebar.like_hint"),
                        DARK,
                        BG,
                        false,
                    );
                }
                y += 1;
            }
            if y <= y_end {
                if saved {
                    self.buf
                        .print_clipped(x, y, mw, text::get("sidebar.saved"), YELLOW, BG, true);
                } else {
                    self.buf.print_clipped(
                        x,
                        y,
                        mw,
                        text::get("sidebar.save_hint"),
                        DARK,
                        BG,
                        false,
                    );
                }
                y += 1;
            }
        } else if self.feeds[idx].loading {
            if y <= y_end {
                self.buf
                    .print_clipped(x, y, mw, text::get("sidebar.loading"), GREY, BG, false);
                y += 1;
            }
        } else if self.feeds[idx].error.is_some() && y <= y_end {
            self.buf.print_clipped(
                x,
                y,
                mw,
                text::get("sidebar.feed_unavailable"),
                RED,
                BG,
                true,
            );
            y += 1;
        }

        y += 1;
        if y <= y_end {
            for i in 0..mw {
                self.buf.put(x + i, y, '─', RULE, BG, false);
            }
            y += 1;
        }
        if y <= y_end {
            self.buf
                .print_clipped(x, y, mw, text::get("sidebar.accounts"), PURPLE, BG, true);
            y += 1;
        }
        for p in Platform::ALL {
            if y > y_end {
                break;
            }
            let acc = self.cfg.accounts.get(p);
            let (dot, col) = if acc.verified && acc.has_login() {
                ("●", LIME)
            } else if acc.has_login() {
                ("●", YELLOW)
            } else {
                ("○", DARK)
            };
            let summary = acc.method.summary();
            let line = text::fmt(
                "interface.account_line",
                &[("dot", dot), ("platform", p.short()), ("summary", &summary)],
            );
            let line = ellipsize(&line, mw as usize);
            self.buf.print_clipped(x, y, mw, &line, col, BG, false);
            y += 1;
        }
        if y <= y_end {
            y += 1;
        }
        for row in text::list("shortcuts.tips") {
            let Some((k, what)) = row.split_once('|') else {
                continue;
            };
            if y > y_end {
                break;
            }
            let line = format!("{:<2} {}", k, what);
            self.buf.print_clipped(x, y, mw, &line, DARK, BG, false);
            y += 1;
        }
    }

    fn render_right_panel(&mut self, lay: &Layout) {
        let w = self.buf.w;
        let h = self.buf.h;
        let x = lay.right_x;
        let mw = w.saturating_sub(x + 1);
        if mw < 8 {
            return;
        }
        let y_end = h - 2;
        let idx = self.platform_idx;
        let mut y = 1u16;
        self.buf
            .print_clipped(x, y, mw, text::get("up_next.title"), LIME, BG, true);
        y += 1;
        let n = self.feeds[idx].items.len();
        let sel = self.feeds[idx].selected;
        if n == 0 {
            if y <= y_end {
                self.buf
                    .print_clipped(x, y, mw, text::get("up_next.empty"), DARK, BG, false);
                y += 1;
            }
        } else {
            let slots = 5.min(n - 1);
            for k in 1..=slots {
                if y + 1 > y_end {
                    break;
                }
                let i = (sel + k) % n;
                let it = &self.feeds[idx].items[i];
                let title = ellipsize(&it.title, mw.saturating_sub(3) as usize);
                let line = text::fmt(
                    "up_next.item_title",
                    &[("n", &k.to_string()), ("title", &title)],
                );
                self.buf.print_clipped(x, y, mw, &line, WHITE, BG, false);
                y += 1;
                let author = ellipsize(&it.author, mw.saturating_sub(11) as usize);
                let duration = it
                    .duration
                    .map(fmt_time)
                    .unwrap_or_else(|| text::get("metadata.duration_unknown").to_string());
                let sub = text::fmt(
                    "up_next.item_sub",
                    &[("author", &author), ("duration", &duration)],
                );
                let sub = ellipsize(&sub, mw as usize);
                self.buf.print_clipped(x, y, mw, &sub, GREY, BG, false);
                y += 1;
            }
        }
        y += 1;
        if y <= y_end {
            for i in 0..mw {
                self.buf.put(x + i, y, '─', RULE, BG, false);
            }
            y += 1;
        }
        if y <= y_end {
            self.buf
                .print_clipped(x, y, mw, text::get("sidebar.vitals"), CYAN, BG, true);
            y += 1;
        }
        let rss = ytdlp::rss_bytes()
            .map(fmt_bytes)
            .unwrap_or_else(|| text::get("metadata.na").to_string());
        let mode = if self.paused {
            text::get("playback.mode_paused")
        } else {
            match self.play_kind {
                PlayKind::Live => text::get("playback.mode_live"),
                PlayKind::Sim => text::get("playback.mode_sim"),
                PlayKind::Connecting => text::get("playback.mode_connecting"),
                PlayKind::Empty => text::get("playback.mode_idle"),
            }
        };
        let up = fmt_time(self.started.elapsed().as_secs_f64());
        let audio_state = self.audio_state();
        let rows = [
            (text::get("sidebar.vital_rss"), rss),
            (
                text::get("sidebar.vital_fps"),
                format!("{}/{}", self.fps_shown, self.fps_target),
            ),
            (text::get("sidebar.vital_mode"), mode.to_string()),
            (text::get("sidebar.vital_audio"), audio_state),
            (text::get("sidebar.vital_uptime"), up),
        ];
        for (k, v) in rows {
            if y > y_end {
                break;
            }
            let line = format!("{:<7}{}", k, v);
            self.buf
                .print_clipped(x, y, mw, &ellipsize(&line, mw as usize), GREY, BG, false);
            y += 1;
        }
        y += 1;
        if y <= y_end {
            for i in 0..mw {
                self.buf.put(x + i, y, '─', RULE, BG, false);
            }
            y += 1;
        }
        if y <= y_end {
            self.buf
                .print_clipped(x, y, mw, text::get("sidebar.keys"), PURPLE, BG, true);
            y += 1;
        }
        for row in text::list("shortcuts.keys_panel") {
            let Some((k, what)) = row.split_once('|') else {
                continue;
            };
            if y > y_end {
                break;
            }
            let line = format!("{:<9}{}", k, what);
            self.buf
                .print_clipped(x, y, mw, &ellipsize(&line, mw as usize), GREY, BG, false);
            y += 1;
        }
    }

    // ------------------------------------------------------------------- stage

    fn render_stage(&mut self, lay: &Layout) {
        let idx = self.platform_idx;
        let has_items = !self.feeds[idx].items.is_empty();
        let cur = self.feeds[idx].items.get(self.feeds[idx].selected).cloned();
        let rows = lay.video_h / 2;

        if has_items && self.frame_buf.is_some() && self.play_kind != PlayKind::Empty {
            if let Some(fb) = &self.frame_buf {
                self.buf.blit_halfblocks(
                    lay.video_x,
                    lay.video_y,
                    lay.video_w as u32,
                    lay.video_h as u32,
                    fb,
                );
            }
            if self.paused && rows >= 3 {
                self.stage_tag(lay, text::get("playback.tag_paused"), BLACK, YELLOW);
            } else if self.ended && rows >= 3 {
                self.stage_tag(lay, text::get("playback.tag_replay"), BLACK, CYAN);
            }
            if let Some(it) = &cur {
                self.draw_caption(lay, &it.title);
            }
        } else {
            let loading = self.feeds[idx].loading;
            let error = self.feeds[idx].error.clone();
            let spin = self.spinner(self.tick());
            if !has_items {
                if loading {
                    let spin_s = spin.to_string();
                    let lines = vec![
                        (
                            text::fmt("playback.loading_feed", &[("spin", &spin_s)]),
                            CYAN,
                            true,
                        ),
                        (self.platform().label().to_string(), WHITE, true),
                        (
                            feed::target_label(
                                self.platform(),
                                self.cfg.targets.get(self.platform()),
                            ),
                            GREY,
                            false,
                        ),
                        (
                            text::get("playback.loading_feed_note").to_string(),
                            DARK,
                            false,
                        ),
                    ];
                    self.draw_stage_card(lay, &lines, PURPLE);
                } else if let Some(err) = error {
                    let mw = lay.video_w.saturating_sub(2).max(8) as usize;
                    let mut lines: Vec<(String, Rgb, bool)> =
                        vec![(text::get("errors.card_title").to_string(), RED, true)];
                    for l in wrap(&err, mw).into_iter().take(4) {
                        lines.push((l, WHITE, false));
                    }
                    lines.push((String::new(), GREY, false));
                    lines.push((
                        text::get("errors.card_action_login").to_string(),
                        CYAN,
                        true,
                    ));
                    lines.push((text::get("errors.card_action_demo").to_string(), LIME, true));
                    lines.push((
                        text::get("errors.card_action_retry").to_string(),
                        WHITE,
                        true,
                    ));
                    self.draw_stage_card(lay, &lines, Rgb(130, 24, 48));
                } else {
                    let lines = vec![
                        (text::get("errors.no_reels_title").to_string(), WHITE, true),
                        (
                            text::get("errors.no_reels_action_load").to_string(),
                            CYAN,
                            false,
                        ),
                        (
                            text::get("errors.no_reels_action_demo").to_string(),
                            LIME,
                            false,
                        ),
                    ];
                    self.draw_stage_card(lay, &lines, PURPLE);
                }
            } else {
                let spin_s = spin.to_string();
                let lines = vec![
                    (
                        text::fmt("playback.tuning", &[("spin", &spin_s)]),
                        CYAN,
                        true,
                    ),
                    (self.platform().label().to_string(), WHITE, true),
                    (text::get("playback.tuning_chain").to_string(), GREY, false),
                    (text::get("playback.tuning_note").to_string(), DARK, false),
                ];
                self.draw_stage_card(lay, &lines, PURPLE);
            }
        }
        self.draw_progress(lay, cur.as_ref());
        self.draw_status_row(lay);
    }

    /// Animated gradient card with centred label lines, drawn in the video area.
    fn draw_stage_card(&mut self, lay: &Layout, lines: &[(String, Rgb, bool)], tint: Rgb) {
        let vx = lay.video_x;
        let vy = lay.video_y;
        let vw_ = lay.video_w;
        let rows = lay.video_h / 2;
        let t = self.started.elapsed().as_secs_f32();
        let base = Rgb(14, 10, 24);
        for row in 0..rows {
            for col in 0..vw_ {
                let wave = ((col as f32 * 0.36 + row as f32 * 0.23 - t * 1.7)
                    + (col as f32 * 0.13 + t * 0.8).sin() * 2.0)
                    .sin()
                    * 0.5
                    + 0.5;
                let c = base.lerp(tint, wave * 0.75).darken(0.55);
                self.buf
                    .put(vx + col, vy + row, '▀', c, c.darken(0.45), false);
            }
        }
        let n = lines.len() as u16;
        if n == 0 {
            return;
        }
        let start = vy + rows.saturating_sub(n) / 2;
        let plate = Rgb(12, 9, 20);
        for (i, (text, fg, bold)) in lines.iter().enumerate() {
            let yy = start + i as u16;
            if yy >= vy + rows || vw_ < 2 {
                break;
            }
            let t_ell = ellipsize(text, vw_.saturating_sub(2).max(1) as usize);
            let tw = vw(&t_ell).min(vw_);
            let tx = vx + (vw_.saturating_sub(tw)) / 2;
            let px = tx.saturating_sub(1).max(vx);
            let pw = (tw + 2).min(vx + vw_ - px);
            self.buf.clear_rect(px, yy, pw, 1, plate);
            self.buf
                .print_clipped(tx.max(px), yy, pw, &t_ell, *fg, plate, *bold);
        }
    }

    /// Centred tag plate on top of the video (paused / replay).
    fn stage_tag(&mut self, lay: &Layout, text: &str, fg: Rgb, bg: Rgb) {
        let tw = vw(text).min(lay.video_w);
        let tx = lay.video_x + (lay.video_w.saturating_sub(tw)) / 2;
        let ty = lay.video_y + lay.video_h / 4;
        self.buf.clear_rect(tx, ty, tw, 1, bg);
        self.buf.print_clipped(tx, ty, tw, text, fg, bg, true);
    }

    /// Flashing short-form caption across the bottom of the video.
    fn draw_caption(&mut self, lay: &Layout, title: &str) {
        let rows = lay.video_h / 2;
        if rows < 3 || lay.video_w < 8 {
            return;
        }
        let ms = self.started.elapsed().as_millis() as usize;
        let bg = CAPTION_BG[(ms / 360) % CAPTION_BG.len()];
        let upper = title.to_uppercase();
        let maxw = lay.video_w.saturating_sub(2) as usize;
        let text = ellipsize(&upper, maxw);
        let tw = vw(&text);
        let x = lay.video_x + (lay.video_w.saturating_sub(tw)) / 2;
        let y = lay.video_y + rows - 1;
        let px = x.saturating_sub(1).max(lay.video_x);
        let pw = (tw + 2).min(lay.video_x + lay.video_w - px);
        self.buf.clear_rect(px, y, pw, 1, bg);
        self.buf
            .print_clipped(x.max(px), y, pw, &text, BLACK, bg, true);
    }

    fn draw_progress(&mut self, lay: &Layout, item: Option<&Item>) {
        let y = lay.progress_y;
        if y >= self.buf.h - 1 {
            return;
        }
        let vx = lay.video_x;
        let vw_ = lay.video_w;
        if vw_ < 4 {
            return;
        }
        let fps = self.fps_target.max(1) as f32;
        let elapsed = if let Some(s) = &self.sim {
            s.t
        } else {
            self.live_frames as f32 / fps
        };
        let dur = item
            .and_then(|it| it.duration.map(|d| d as f32))
            .filter(|d| *d > 0.5);
        let show_time = vw_ >= 30;
        let time_w = if show_time { 13u16 } else { 0 };
        let bar_w = vw_.saturating_sub(time_w);
        let pct = dur.map(|d| (elapsed / d).clamp(0.0, 1.0));
        let now = self.started.elapsed().as_secs_f32();
        for i in 0..bar_w {
            let frac = i as f32 / bar_w.max(1) as f32;
            let filled = match pct {
                Some(p) => frac < p,
                None => {
                    let head = (now * 0.9).fract();
                    let d = (frac - head).abs();
                    d < 0.12 || d > 0.88
                }
            };
            if filled {
                let col = PINK.lerp(CYAN, frac);
                self.buf.put(vx + i, y, '━', col, BG, false);
            } else {
                self.buf.put(vx + i, y, '─', Rgb(52, 42, 76), BG, false);
            }
        }
        if show_time {
            let t = match (dur, pct.is_some()) {
                (Some(d), true) => text::fmt(
                    "playback.time_both",
                    &[
                        ("elapsed", &fmt_time(elapsed as f64)),
                        ("total", &fmt_time(d as f64)),
                    ],
                ),
                _ => text::fmt(
                    "playback.time_elapsed",
                    &[("elapsed", &fmt_time(elapsed as f64))],
                ),
            };
            let t = ellipsize(&t, time_w as usize);
            let tw = vw(&t);
            let tx = vx + vw_ - tw;
            self.buf.print_clipped(tx, y, tw, &t, GREY, BG, false);
        }
    }

    fn draw_status_row(&mut self, lay: &Layout) {
        let y = lay.status_y;
        if y >= self.buf.h - 1 {
            return;
        }
        let vx = lay.video_x;
        let mw = lay.video_w;
        if mw < 4 {
            return;
        }
        let now = Instant::now();
        let mut toast: Option<(String, Rgb)> = None;
        if let Some((msg, col, until)) = &self.status {
            if now < *until {
                toast = Some((msg.clone(), *col));
            } else {
                self.status = None;
            }
        }
        let (txt, col) = if let Some(t) = toast {
            t
        } else {
            self.base_status()
        };
        let txt = ellipsize(&txt, mw as usize);
        self.buf.print_clipped(vx, y, mw, &txt, col, BG, false);
    }

    fn base_status(&self) -> (String, Rgb) {
        if self.paused {
            return (text::get("playback.status_paused").to_string(), YELLOW);
        }
        if self.ended {
            return (text::get("playback.status_ended").to_string(), CYAN);
        }
        match self.play_kind {
            PlayKind::Live => (
                text::fmt(
                    "playback.status_live",
                    &[
                        ("width", &self.dims.0.to_string()),
                        ("height", &self.dims.1.to_string()),
                        ("fps", &self.fps_target.to_string()),
                    ],
                ),
                LIME,
            ),
            PlayKind::Sim => (text::get("playback.status_sim").to_string(), YELLOW),
            PlayKind::Connecting => (text::get("playback.status_connecting").to_string(), CYAN),
            PlayKind::Empty => (String::new(), GREY),
        }
    }
}

// ------------------------------------------------------------------- overlays

fn box_centered(buf: &mut Buffer, bw: u16, bh: u16) -> (u16, u16) {
    let x = (buf.w.saturating_sub(bw)) / 2;
    let y = (buf.h.saturating_sub(bh)) / 2;
    (x, y)
}

fn render_help(buf: &mut Buffer) {
    let lines: Vec<(&str, Rgb, bool)> = text::list("help.lines")
        .into_iter()
        .map(|raw| {
            let col = if raw.starts_with("  ") || raw.is_empty() {
                GREY
            } else {
                WHITE
            };
            (raw, col, false)
        })
        .collect();
    let bw = 66.min(buf.w.saturating_sub(4));
    let bh = (lines.len() as u16 + 2).min(buf.h.saturating_sub(2));
    let (x, y) = box_centered(buf, bw, bh);
    buf.draw_box(
        x,
        y,
        bw,
        bh,
        CYAN,
        PANEL,
        Some((text::get("help.title"), CYAN)),
    );
    let mw = bw.saturating_sub(4);
    for (i, (line, col, bold)) in lines.iter().enumerate() {
        let yy = y + 1 + i as u16;
        if yy >= y + bh - 1 {
            break;
        }
        let t = ellipsize(line, mw as usize);
        buf.print_clipped(x + 2, yy, mw, &t, *col, PANEL, *bold);
    }
}

fn render_prompt(buf: &mut Buffer, platform: Platform, kind: PromptKind, input: &str) {
    let bw = 64.min(buf.w.saturating_sub(4));
    let bh = 8u16.min(buf.h.saturating_sub(2));
    let (x, y) = box_centered(buf, bw, bh);
    let title = match kind {
        PromptKind::Target => text::fmt("settings.target_title", &[("platform", platform.label())]),
    };
    buf.draw_box(x, y, bw, bh, CYAN, PANEL, Some((&title, CYAN)));
    let mw = bw.saturating_sub(4);
    let hint = match platform {
        Platform::Youtube => text::get("settings.target_hint_youtube"),
        Platform::Tiktok => text::get("settings.target_hint_tiktok"),
        Platform::Instagram => text::get("settings.target_hint_instagram"),
    };
    buf.print_clipped(
        x + 2,
        y + 1,
        mw,
        &ellipsize(hint, mw as usize),
        GREY,
        PANEL,
        false,
    );
    // Input field with a tail view so the cursor is always visible.
    let field_y = y + 3;
    let fw = mw.saturating_sub(2);
    buf.clear_rect(x + 2, field_y, mw, 1, PANEL2);
    buf.put(x + 2, field_y, '▸', PINK, PANEL2, true);
    let mut shown = format!("{}▌", input);
    if vw(&shown) > fw {
        let tail: String = input
            .chars()
            .rev()
            .take((fw as usize).saturating_sub(1))
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        shown = format!("…{}▌", tail);
    }
    buf.print_clipped(x + 4, field_y, fw, &shown, WHITE, PANEL2, true);
    buf.print_clipped(
        x + 2,
        y + 5,
        mw,
        text::get("shortcuts.prompt_hint"),
        DARK,
        PANEL,
        false,
    );
}

fn render_login(buf: &mut Buffer, ui: &LoginUi, cfg: &Config, spin: char) {
    let p = ui.platform();
    let rows = ui.rows(p);
    let acc = ui.accounts.get(p);
    let mw_full = 66u16.min(buf.w.saturating_sub(4));
    let inner_w = mw_full.saturating_sub(6);
    let msg_lines: Vec<String> = match &ui.msg {
        Some((_, m)) => wrap(m, inner_w.max(8) as usize)
            .into_iter()
            .take(3)
            .collect(),
        None => Vec::new(),
    };
    let note_lines: Vec<String> = {
        let acc_cfg = cfg.accounts.get(p);
        if acc_cfg.note.is_empty() || ui.msg.is_some() {
            Vec::new()
        } else {
            wrap(&format!("\"{}\"", acc_cfg.note), inner_w.max(8) as usize)
                .into_iter()
                .take(2)
                .collect()
        }
    };
    // rows + blank + status + note(<=2) + msg(<=3) + blank + hint
    let bh = (rows.len() as u16 + 1 + 1 + 2 + 3 + 1 + 1 + 2).min(buf.h.saturating_sub(2));
    let bw = mw_full;
    let (x, y) = box_centered(buf, bw, bh);
    buf.draw_box(
        x,
        y,
        bw,
        bh,
        PURPLE,
        PANEL,
        Some((text::get("login.title"), PURPLE)),
    );
    let mut yy = y + 1;
    let y_end = y + bh - 1;

    for (i, r) in rows.iter().enumerate() {
        if yy >= y_end {
            break;
        }
        let selected = i == ui.row;
        let bg = if selected { PANEL2 } else { PANEL };
        buf.clear_rect(x + 1, yy, bw - 2, 1, bg);
        buf.put(x + 1, yy, if selected { '▸' } else { ' ' }, PINK, bg, true);
        let label = match r {
            LRow::Platform => text::get("login.row_platform"),
            LRow::Method => text::get("login.row_method"),
            LRow::Browser => text::get("login.row_browser"),
            LRow::File => text::get("login.row_file"),
            LRow::User => text::get("login.row_user"),
            LRow::Pass => text::get("login.row_pass"),
            LRow::Test => "",
        };
        buf.print_clipped(x + 3, yy, 10, label, GREY, bg, false);
        let vx = x + 14;
        let vmax = bw.saturating_sub(16);
        let editing_here =
            selected && ui.editing.is_some() && matches!(r, LRow::File | LRow::User | LRow::Pass);
        if editing_here {
            let raw = ui.editing.clone().unwrap_or_default();
            let shown = if *r == LRow::Pass {
                "•".repeat(raw.chars().count())
            } else {
                raw
            };
            let mut text = format!("{}▌", shown);
            if vw(&text) > vmax {
                let tail: String = shown
                    .chars()
                    .rev()
                    .take((vmax as usize).saturating_sub(2))
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                text = format!("…{}▌", tail);
            }
            buf.print_clipped(
                vx,
                yy,
                vmax,
                &ellipsize(&text, vmax as usize),
                WHITE,
                bg,
                true,
            );
        } else {
            let choice = |value: &str| text::fmt("login.choice", &[("value", value)]);
            let empty = || text::get("login.empty_field").to_string();
            let dash = || text::get("interface.dash").to_string();
            let (val, col) = match r {
                LRow::Platform => (choice(p.label()), WHITE),
                LRow::Method => (choice(acc.method.kind().label()), WHITE),
                LRow::Browser => match &acc.method {
                    LoginMethod::Browser { browser } => (choice(browser), WHITE),
                    _ => (dash(), DARK),
                },
                LRow::File => match &acc.method {
                    LoginMethod::CookiesFile { path } => {
                        if path.is_empty() {
                            (empty(), DARK)
                        } else {
                            (path.clone(), WHITE)
                        }
                    }
                    _ => (dash(), DARK),
                },
                LRow::User => match &acc.method {
                    LoginMethod::Password { username, .. } => {
                        if username.is_empty() {
                            (empty(), DARK)
                        } else {
                            (username.clone(), WHITE)
                        }
                    }
                    _ => (dash(), DARK),
                },
                LRow::Pass => match &acc.method {
                    LoginMethod::Password { password, .. } => {
                        if password.is_empty() {
                            (empty(), DARK)
                        } else {
                            ("•".repeat(password.chars().count().min(24)), WHITE)
                        }
                    }
                    _ => (dash(), DARK),
                },
                LRow::Test => {
                    if ui.testing {
                        (
                            text::fmt("login.testing", &[("spin", &spin.to_string())]),
                            CYAN,
                        )
                    } else {
                        (text::get("login.test_button").to_string(), LIME)
                    }
                }
            };
            let ell = ellipsize(&val, vmax as usize);
            buf.print_clipped(vx, yy, vmax, &ell, col, bg, selected);
        }
        yy += 1;
    }
    yy += 1;
    // Status line for the working account.
    if yy < y_end {
        let (dot, col, txt) = if acc.has_login() && acc.verified {
            ("●", LIME, text::get("login.status_verified"))
        } else if acc.has_login() {
            ("●", YELLOW, text::get("login.status_unverified"))
        } else {
            ("○", DARK, text::get("login.status_anonymous"))
        };
        let line = format!("{} {}", dot, txt);
        buf.print_clipped(
            x + 3,
            yy,
            bw.saturating_sub(6),
            &ellipsize(&line, bw.saturating_sub(6) as usize),
            col,
            PANEL,
            true,
        );
        yy += 1;
    }
    // Last probe note (2 reserved lines).
    for k in 0..2 {
        if yy < y_end {
            if let Some(l) = note_lines.get(k) {
                let l = format!("  {l}");
                buf.print_clipped(
                    x + 3,
                    yy,
                    bw.saturating_sub(6),
                    &ellipsize(&l, bw.saturating_sub(6) as usize),
                    GREY,
                    PANEL,
                    false,
                );
            }
            yy += 1;
        }
    }
    // Result message (3 reserved lines).
    for k in 0..3 {
        if yy < y_end {
            if let Some(l) = msg_lines.get(k) {
                let ok = ui.msg.as_ref().map(|(o, _)| *o).unwrap_or(false);
                let col = if ok { LIME } else { RED };
                buf.print_clipped(
                    x + 3,
                    yy,
                    bw.saturating_sub(6),
                    &ellipsize(l, bw.saturating_sub(6) as usize),
                    col,
                    PANEL,
                    k == 0,
                );
            }
            yy += 1;
        }
    }
    yy += 1;
    if yy < y_end {
        let hint = if ui.editing.is_some() {
            text::get("login.hint_editing")
        } else {
            text::get("login.hint_browsing")
        };
        buf.print_clipped(
            x + 3,
            yy,
            bw.saturating_sub(6),
            &ellipsize(hint, bw.saturating_sub(6) as usize),
            DARK,
            PANEL,
            false,
        );
    }
}

//! Cell buffer with row-diff flushing. One buffered write per frame, 24-bit colour,
//! half-block (`▀`, fg = top pixel, bg = bottom pixel) for video.

use std::fmt::Write as _;
use std::io::{self, Write};

use crate::width::{char_width, ellipsize, str_width};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub fn lerp(self, other: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let f = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Rgb(f(self.0, other.0), f(self.1, other.1), f(self.2, other.2))
    }

    pub fn darken(self, f: f32) -> Rgb {
        Rgb(
            (self.0 as f32 * f).clamp(0.0, 255.0) as u8,
            (self.1 as f32 * f).clamp(0.0, 255.0) as u8,
            (self.2 as f32 * f).clamp(0.0, 255.0) as u8,
        )
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Cell {
    pub ch: char,
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: bool,
    pub dim: bool,
    /// Right half of a double-width character: occupies a column, draws nothing.
    pub skip: bool,
}

impl Cell {
    pub fn blank(bg: Rgb) -> Cell {
        Cell {
            ch: ' ',
            fg: bg,
            bg,
            bold: false,
            dim: false,
            skip: false,
        }
    }
}

pub struct Buffer {
    pub w: u16,
    pub h: u16,
    pub cells: Vec<Cell>,
    prev: Vec<Cell>,
    full_redraw: bool,
}

#[allow(clippy::too_many_arguments)]
impl Buffer {
    pub fn new(w: u16, h: u16) -> Buffer {
        let n = w as usize * h as usize;
        Buffer {
            w,
            h,
            cells: vec![Cell::blank(Rgb(0, 0, 0)); n],
            prev: vec![Cell::blank(Rgb(0, 0, 0)); n],
            full_redraw: true,
        }
    }

    pub fn resize(&mut self, w: u16, h: u16) {
        if w == self.w && h == self.h {
            return;
        }
        let n = w as usize * h as usize;
        self.w = w;
        self.h = h;
        self.cells = vec![Cell::blank(Rgb(0, 0, 0)); n];
        self.prev = vec![Cell::blank(Rgb(0, 0, 0)); n];
        self.full_redraw = true;
    }

    pub fn clear(&mut self, bg: Rgb) {
        for c in self.cells.iter_mut() {
            *c = Cell::blank(bg);
        }
    }

    fn idx(&self, x: u16, y: u16) -> Option<usize> {
        if x < self.w && y < self.h {
            Some(y as usize * self.w as usize + x as usize)
        } else {
            None
        }
    }

    /// Write one cell, cleaning up any wide character it partially overlaps.
    pub fn set(&mut self, x: u16, y: u16, cell: Cell) {
        let w = self.w as usize;
        let Some(idx) = self.idx(x, y) else { return };
        let old = self.cells[idx];
        if old.skip && idx > 0 {
            self.cells[idx - 1] = Cell::blank(old.bg);
        }
        if char_width(old.ch) == 2 && idx + 1 < self.cells.len() {
            self.cells[idx + 1] = Cell::blank(old.bg);
        }
        if cell.skip {
            self.cells[idx] = cell;
            return;
        }
        if char_width(cell.ch) == 2 {
            if idx + 1 >= self.cells.len() || x as usize + 1 >= w {
                self.cells[idx] = Cell::blank(cell.bg);
                return;
            }
            self.cells[idx] = cell;
            let right = idx + 1;
            let oldr = self.cells[right];
            if char_width(oldr.ch) == 2 && right + 1 < self.cells.len() {
                self.cells[right + 1] = Cell::blank(oldr.bg);
            }
            self.cells[right] = Cell {
                ch: ' ',
                fg: cell.fg,
                bg: cell.bg,
                bold: false,
                dim: false,
                skip: true,
            };
            return;
        }
        self.cells[idx] = cell;
    }

    pub fn put(&mut self, x: u16, y: u16, ch: char, fg: Rgb, bg: Rgb, bold: bool) {
        self.set(
            x,
            y,
            Cell {
                ch,
                fg,
                bg,
                bold,
                dim: false,
                skip: false,
            },
        );
    }

    /// Print `s` clipped to `max_w` columns. Returns columns consumed.
    pub fn print_clipped(
        &mut self,
        x: u16,
        y: u16,
        max_w: u16,
        s: &str,
        fg: Rgb,
        bg: Rgb,
        bold: bool,
    ) -> u16 {
        self.print_styled(x, y, max_w, s, fg, bg, bold, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn print_styled(
        &mut self,
        x: u16,
        y: u16,
        max_w: u16,
        s: &str,
        fg: Rgb,
        bg: Rgb,
        bold: bool,
        dim: bool,
    ) -> u16 {
        if y >= self.h || x >= self.w {
            return 0;
        }
        let limit = max_w.min(self.w - x);
        let mut cx = 0u16;
        for ch in s.chars() {
            let cw = char_width(ch) as u16;
            if cw == 0 {
                continue;
            }
            if cx + cw > limit {
                break;
            }
            self.set(
                x + cx,
                y,
                Cell {
                    ch,
                    fg,
                    bg,
                    bold,
                    dim,
                    skip: false,
                },
            );
            cx += cw;
        }
        cx
    }

    /// Print clipped to the right edge of the buffer.
    pub fn print(&mut self, x: u16, y: u16, s: &str, fg: Rgb, bg: Rgb, bold: bool) -> u16 {
        if x >= self.w {
            return 0;
        }
        self.print_clipped(x, y, self.w - x, s, fg, bg, bold)
    }

    pub fn print_dim(&mut self, x: u16, y: u16, s: &str, fg: Rgb, bg: Rgb) -> u16 {
        if x >= self.w {
            return 0;
        }
        self.print_styled(x, y, self.w - x, s, fg, bg, false, true)
    }

    pub fn fill(&mut self, x: u16, y: u16, w: u16, h: u16, ch: char, fg: Rgb, bg: Rgb) {
        let x1 = x.saturating_add(w).min(self.w);
        let y1 = y.saturating_add(h).min(self.h);
        for yy in y..y1 {
            for xx in x..x1 {
                self.put(xx, yy, ch, fg, bg, false);
            }
        }
    }

    pub fn clear_rect(&mut self, x: u16, y: u16, w: u16, h: u16, bg: Rgb) {
        self.fill(x, y, w, h, ' ', bg, bg);
    }

    /// Rounded box with a background fill. `title` is drawn inset on the top edge.
    pub fn draw_box(
        &mut self,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        fg: Rgb,
        bg: Rgb,
        title: Option<(&str, Rgb)>,
    ) {
        if w < 2 || h < 2 {
            return;
        }
        self.clear_rect(x, y, w, h, bg);
        let x1 = x + w - 1;
        let y1 = y + h - 1;
        for xx in x + 1..x1 {
            self.put(xx, y, '─', fg, bg, false);
            self.put(xx, y1, '─', fg, bg, false);
        }
        for yy in y + 1..y1 {
            self.put(x, yy, '│', fg, bg, false);
            self.put(x1, yy, '│', fg, bg, false);
        }
        self.put(x, y, '╭', fg, bg, false);
        self.put(x1, y, '╮', fg, bg, false);
        self.put(x, y1, '╰', fg, bg, false);
        self.put(x1, y1, '╯', fg, bg, false);
        if let Some((t, tfg)) = title {
            if w > 4 {
                let max = (w - 4) as usize;
                let label = format!(" {} ", ellipsize(t, max));
                self.print_clipped(x + 2, y, w - 4, &label, tfg, bg, true);
            }
        }
    }

    /// Draw an RGB24 image (w*h*3 bytes) as half-block cells: `▀` with fg = upper
    /// pixel and bg = lower pixel. Pixels outside the buffer are clipped.
    pub fn blit_halfblocks(&mut self, x: u16, y: u16, img_w: u32, img_h: u32, rgb: &[u8]) {
        let iw = img_w as usize;
        let ih = img_h as usize;
        if iw == 0 || ih < 2 || rgb.len() < iw * ih * 3 {
            return;
        }
        let cell_rows = (ih / 2) as u16;
        let cell_cols = iw as u16;
        for row in 0..cell_rows {
            let yy = y + row;
            if yy >= self.h {
                break;
            }
            let top_row = (row as usize * 2) * iw * 3;
            let bot_row = top_row + iw * 3;
            let xx_base = x;
            for col in 0..cell_cols {
                let xx = xx_base + col;
                if xx >= self.w {
                    break;
                }
                let ti = top_row + col as usize * 3;
                let bi = bot_row + col as usize * 3;
                let fg = Rgb(rgb[ti], rgb[ti + 1], rgb[ti + 2]);
                let bg = Rgb(rgb[bi], rgb[bi + 1], rgb[bi + 2]);
                let idx = yy as usize * self.w as usize + xx as usize;
                // Video cells never carry wide characters, direct assignment is safe
                // after blanking any wide char that used to sit here.
                let old = self.cells[idx];
                if old.skip && idx > 0 {
                    self.cells[idx - 1] = Cell::blank(old.bg);
                }
                if char_width(old.ch) == 2 && idx + 1 < self.cells.len() {
                    self.cells[idx + 1] = Cell::blank(old.bg);
                }
                self.cells[idx] = Cell {
                    ch: '▀',
                    fg,
                    bg,
                    bold: false,
                    dim: false,
                    skip: false,
                };
            }
        }
    }

    /// Emit only rows that changed since the previous flush.
    pub fn flush<W: Write>(&mut self, out: &mut W) -> io::Result<()> {
        let w = self.w as usize;
        let h = self.h as usize;
        let mut s = String::with_capacity(w * h * 2);
        s.push_str("\x1b[?2026h");
        for y in 0..h {
            let row = &self.cells[y * w..(y + 1) * w];
            let prev = &self.prev[y * w..(y + 1) * w];
            if !self.full_redraw && row == prev {
                continue;
            }
            let _ = write!(s, "\x1b[{};1H\x1b[0m", y + 1);
            let mut last_style: Option<(Rgb, Rgb, bool, bool)> = None;
            for c in row {
                if c.skip {
                    continue;
                }
                let key = (c.fg, c.bg, c.bold, c.dim);
                if last_style != Some(key) {
                    s.push_str("\x1b[0");
                    if c.bold {
                        s.push_str(";1");
                    }
                    if c.dim {
                        s.push_str(";2");
                    }
                    let _ = write!(
                        s,
                        ";38;2;{};{};{};48;2;{};{};{}m",
                        c.fg.0, c.fg.1, c.fg.2, c.bg.0, c.bg.1, c.bg.2
                    );
                    last_style = Some(key);
                }
                s.push(c.ch);
            }
        }
        s.push_str("\x1b[0m\x1b[?2026l");
        self.prev.copy_from_slice(&self.cells);
        self.full_redraw = false;
        out.write_all(s.as_bytes())?;
        out.flush()
    }

    #[cfg(test)]
    pub fn count_halfblocks(&self) -> usize {
        self.cells.iter().filter(|c| c.ch == '▀').count()
    }
}

pub fn fmt_count(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.1}B", n as f64 / 1e9)
    } else if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

pub fn fmt_time(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

pub fn fmt_bytes(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", n / 1024)
    }
}

/// Visible width of an already-ellipsized string, handy for right-alignment.
pub fn vw(s: &str) -> u16 {
    str_width(s).min(u16::MAX as usize) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_flush_skips_unchanged_rows() {
        let mut b = Buffer::new(10, 3);
        let mut out: Vec<u8> = Vec::new();
        b.print(0, 1, "hi", Rgb(255, 0, 0), Rgb(0, 0, 0), false);
        b.flush(&mut out).unwrap();
        let first = String::from_utf8(out.clone()).unwrap();
        assert!(first.contains("\x1b[2;1H"));
        assert!(first.contains("hi"));
        out.clear();
        b.flush(&mut out).unwrap();
        let second = String::from_utf8(out).unwrap();
        assert!(!second.contains("\x1b[1;1H"));
        assert!(!second.contains("hi"));
    }

    #[test]
    fn halfblock_pixels() {
        let mut b = Buffer::new(4, 4);
        let img = vec![255u8; 2 * 2 * 3]; // 2x2 white
        b.blit_halfblocks(0, 0, 2, 2, &img);
        assert_eq!(b.count_halfblocks(), 2);
        let c = b.cells[0];
        assert_eq!(c.fg, Rgb(255, 255, 255));
        assert_eq!(c.bg, Rgb(255, 255, 255));
    }

    #[test]
    fn wide_char_overwrite_restores_cells() {
        let mut b = Buffer::new(8, 2);
        b.print(0, 0, "漢x", Rgb(1, 1, 1), Rgb(0, 0, 0), false);
        assert!(b.cells[1].skip);
        b.print(1, 0, "a", Rgb(1, 1, 1), Rgb(0, 0, 0), false);
        assert!(!b.cells[0].skip);
        assert_ne!(b.cells[0].ch, '漢');
        assert_eq!(b.cells[1].ch, 'a');
    }

    #[test]
    fn count_formatting() {
        assert_eq!(fmt_count(999), "999");
        assert_eq!(fmt_count(1500), "1.5K");
        assert_eq!(fmt_count(2_340_000), "2.3M");
        assert_eq!(fmt_time(67.2), "1:07");
    }
}

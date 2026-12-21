//! Procedural "brainrot" reels. Used for the built-in demo feed and as the
//! fallback when a stream cannot be decoded (offline, login missing, extractor
//! broken). Zero network, zero decoder, a few hundred microseconds a frame.

pub struct Sim {
    pub w: u32,
    pub h: u32,
    pub t: f32,
    pub dur: f32,
    seed: u32,
    buf: Vec<u8>,
}

fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 0x811c9dc5;
    for b in s.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    h
}

#[inline]
fn hsv(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = ((h % 360.0) + 360.0) % 360.0 / 60.0;
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (
        ((r + m) * 255.0) as u8,
        ((g + m) * 255.0) as u8,
        ((b + m) * 255.0) as u8,
    )
}

impl Sim {
    pub fn new(id: &str, w: u32, h: u32, dur: f32) -> Sim {
        let w = w.max(2);
        let h = (h.max(2)) & !1;
        Sim {
            w,
            h,
            t: 0.0,
            dur: dur.max(2.0),
            seed: fnv1a(id),
            buf: vec![0u8; (w * h * 3) as usize],
        }
    }

    /// Advance the clock. Returns true once the clip has reached its end.
    pub fn step(&mut self, dt: f32) -> bool {
        self.t += dt;
        if self.t >= self.dur {
            self.t = self.dur;
            true
        } else {
            false
        }
    }

    /// Render the current instant into the internal RGB24 buffer.
    pub fn render(&mut self) -> &[u8] {
        let w = self.w;
        let h = self.h;
        let t = self.t;
        let s = self.seed;
        let phase = (s % 1000) as f32 / 1000.0;
        let pa = (s % 360) as f32 * 0.017_453;
        let pb = ((s >> 8) % 360) as f32 * 0.017_453;
        let pc = ((s >> 16) % 360) as f32 * 0.017_453;
        let h0 = (s % 360) as f32 + t * 28.0;
        let min_dim = w.min(h) as f32;
        let fw = w as f32;
        let fh = h as f32;

        // Blob orbits: (speed x, speed y, phase x, phase y).
        let orbs: [(f32, f32, f32, f32); 3] = [
            (1.31, 1.93, pa, pb),
            (1.77, 1.13, pb + 2.0, pc + 1.0),
            (0.87, 2.39, pc + 4.0, pa + 3.0),
        ];
        let mut centers = [(0.0f32, 0.0f32, 0.0f32); 3];
        for (k, o) in orbs.iter().enumerate() {
            let cx = (0.5 + 0.37 * (t * o.0 + o.2).sin()) * fw;
            let cy = (0.5 + 0.36 * (t * o.1 + o.3).cos()) * fh;
            let r = min_dim * (0.24 + 0.06 * (t * 2.0 + k as f32).sin());
            centers[k] = (cx, cy, r);
        }

        // Short glitch bursts and flash frames keep the reel feeling unwell.
        let gt = (t * 0.9 + phase * 7.0).fract();
        let glitch = gt < 0.09;
        let ft = (t * 0.55 + phase * 3.0).fract();
        let flash = ft < 0.035;
        let tick = (t * 90.0) as i32;

        for y in 0..h {
            let fy = y as f32;
            let v = fy / fh - 0.5;
            let scan = 0.9 + 0.1 * (fy * std::f32::consts::PI + t * 16.0).sin();
            for x in 0..w {
                let fx = x as f32;
                let u = fx / fw - 0.5;
                let wave = (fx * 0.42 + t * 2.6 + pa).sin()
                    + (fy * 0.31 - t * 2.1 + pb).cos()
                    + ((fx + fy) * 0.21 + t * 3.4 + pc).sin();
                let mut hue = h0 + wave * 44.0;
                let mut sat = 0.86f32;
                let mut val = 0.5 + 0.24 * (wave * 1.6 + t * 1.3).sin();
                if glitch {
                    let band = ((y as i32) * 7 + tick).rem_euclid(5);
                    if band < 2 {
                        hue += 95.0;
                        val += 0.22;
                    }
                }
                for (k, (cx, cy, r)) in centers.iter().enumerate() {
                    let dx = fx - *cx;
                    let dy = fy - *cy;
                    let d2 = dx * dx + dy * dy;
                    let r2 = r * r;
                    if d2 < r2 {
                        let m = (1.0 - d2 / r2).sqrt();
                        let bh = h0 + 115.0 + k as f32 * 68.0 + t * 35.0;
                        hue += (bh - hue) * m;
                        sat += (0.96 - sat) * m;
                        val += (1.0 - val) * m;
                    }
                }
                let vig = 1.0 - 0.36 * (u * u + v * v).clamp(0.0, 1.0);
                val = (val * scan * vig).clamp(0.0, 1.0);
                let (mut r, mut g, mut b) = hsv(hue, sat, val);
                if flash {
                    r = 255 - r;
                    g = 255 - g;
                    b = 255 - b;
                }
                let i = ((y * w + x) * 3) as usize;
                self.buf[i] = r;
                self.buf[i + 1] = g;
                self.buf[i + 2] = b;
            }
        }
        &self.buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_size_and_variety() {
        let mut s = Sim::new("demo-1", 24, 40, 10.0);
        let f = s.render().to_vec();
        assert_eq!(f.len(), 24 * 40 * 3);
        let first = &f[0..3];
        assert!(
            f.chunks(3).any(|p| p != first),
            "frame should not be a flat colour"
        );
    }

    #[test]
    fn step_ends_at_duration() {
        let mut s = Sim::new("x", 8, 8, 2.0);
        assert!(!s.step(1.0));
        assert!(s.step(1.5));
        assert_eq!(s.t, s.dur);
    }

    #[test]
    fn deterministic_for_same_id() {
        let mut a = Sim::new("same", 16, 16, 5.0);
        let mut b = Sim::new("same", 16, 16, 5.0);
        a.step(0.5);
        b.step(0.5);
        assert_eq!(a.render(), b.render());
    }

    #[test]
    fn odd_height_is_rounded_even() {
        let s = Sim::new("h", 10, 11, 4.0);
        assert_eq!(s.h, 10);
    }
}

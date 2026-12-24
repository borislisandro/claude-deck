//! How the rail moves: the popup's motion curve (Glide.qml, Tint.qml) for a terminal. What
//! can move by the pixel does (`pixels`); text moves a line at a time, on the same curve,
//! and colors fade. With Plasma's animations turned off, everything is where it ends at once.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The least time between two frames.
pub const FRAME: Duration = Duration::from_millis(6);

/// Glide.qml's curve, a cubic Bezier through (0.22, 1) and (0.36, 1): a quick start and a
/// long, soft settle. `t` from 0 to 1.
pub fn ease(t: f64) -> f64 {
    if t <= 0.0 || t >= 1.0 {
        return t.clamp(0.0, 1.0);
    }
    let bezier = |s: f64, a: f64, b: f64| 3.0 * (1.0 - s).powi(2) * s * a + 3.0 * (1.0 - s) * s * s * b + s.powi(3);
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        if bezier(mid, 0.22, 0.36) < t { lo = mid } else { hi = mid }
    }
    bezier(lo, 1.0, 1.0)
}

/// A number on its way somewhere. Sent elsewhere midway, it goes on from where it is.
#[derive(Clone, Copy, Debug)]
pub struct Glide {
    from: f64,
    to: f64,
    start: Instant,
    takes: Duration,
}

impl Glide {
    pub fn still(at: f64, now: Instant) -> Glide {
        Glide { from: at, to: at, start: now, takes: Duration::ZERO }
    }

    pub fn moving(&self, now: Instant) -> bool {
        self.from != self.to && now.saturating_duration_since(self.start) < self.takes
    }

    pub fn at(&self, now: Instant) -> f64 {
        if !self.moving(now) {
            return self.to;
        }
        let t = now.saturating_duration_since(self.start).as_secs_f64() / self.takes.as_secs_f64();
        self.from + (self.to - self.from) * ease(t)
    }

    pub fn go(&mut self, to: f64, now: Instant, takes: Duration) {
        if to != self.to {
            *self = Glide { from: self.at(now), to, start: now, takes };
        }
    }
}

type Rgb = (u8, u8, u8);

pub fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let m = |a: u8, b: u8| (f64::from(a) + (f64::from(b) - f64::from(a)) * t).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// The terminal's own text and background colors: what `Color::Reset` looks like.
#[derive(Clone, Copy, Debug)]
pub struct Paper {
    pub ink: Rgb,
    pub back: Rgb,
}

impl Paper {
    /// `kitty @ get-colors`: a name and a "#rrggbb" per line.
    pub fn parse(colors: &str) -> Option<Paper> {
        let of = |name: &str| {
            let hex = colors.lines().find_map(|l| l.strip_prefix(name)?.trim().strip_prefix('#'))?;
            let v = u32::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 6)?;
            Some(((v >> 16) as u8, (v >> 8) as u8, v as u8))
        };
        Some(Paper { ink: of("foreground ")?, back: of("background ")? })
    }

    /// What a color looks like, where that is known: the other named ones are the theme's.
    fn rgb(self, c: Color, own: Rgb) -> Option<Rgb> {
        match c {
            Color::Rgb(r, g, b) => Some((r, g, b)),
            Color::Reset => Some(own),
            Color::White => Some((255, 255, 255)),
            _ => None,
        }
    }

    /// `c` as text that has faded in by `t`.
    pub fn faded(self, c: Color, t: f64) -> Color {
        match self.rgb(c, self.ink) {
            Some(to) if t < 1.0 => {
                let (r, g, b) = mix(self.back, to, t);
                Color::Rgb(r, g, b)
            }
            _ => c,
        }
    }
}

impl Default for Paper {
    fn default() -> Self {
        Paper { ink: (0xec, 0xe4, 0xe5), back: (0x0b, 0x08, 0x09) }
    }
}

/// Every cell's color changes, faded, as Tint.qml does the popup's: it compares each frame
/// with the last one, so whatever sets a color need not know.
#[derive(Default)]
struct Fader {
    last: Buffer,
    /// Per cell, its text's color and its background's: what each is fading from, and since when.
    fades: Vec<[Option<(Rgb, Instant)>; 2]>,
}

/// The same thing in the same place, whatever its color: a box's edge may turn heavy.
fn same_symbol(a: &str, b: &str) -> bool {
    let line = |s: &str| s.chars().all(|c| ('\u{2500}'..='\u{257f}').contains(&c));
    a == b || (line(a) && line(b))
}

impl Fader {
    /// Fade `buf`. Not in `skip`; and backgrounds not while the list `slides`, or a
    /// highlight would leave a trail. True while anything is fading.
    fn apply(&mut self, buf: &mut Buffer, now: Instant, takes: [Duration; 2], paper: Paper, skip: Option<Rect>, slides: bool) -> bool {
        let target = buf.clone();
        if self.last.area != target.area {
            self.fades = vec![[None; 2]; target.content.len()];
            self.last = target;
            return false;
        }
        let mut busy = false;
        for (i, (new, old)) in target.content.iter().zip(&self.last.content).enumerate() {
            let fades = &mut self.fades[i];
            if skip.is_some_and(|r| r.contains(target.pos_of(i).into())) {
                *fades = [None; 2];
                continue;
            }
            // A critter's cells: their text color names the picture.
            let picture = new.symbol().starts_with(crate::critter::PLACEHOLDER);
            let own = [paper.ink, paper.back];
            let colors = [(old.fg, new.fg), (old.bg, new.bg)];
            let may = [!picture && same_symbol(old.symbol(), new.symbol()), !slides];
            for k in 0..2 {
                let (was, to) = colors[k];
                let (Some(was), Some(to_rgb), true) = (paper.rgb(was, own[k]), paper.rgb(to, own[k]), may[k]) else {
                    fades[k] = None;
                    continue;
                };
                let progress = |start: Instant| ease(now.saturating_duration_since(start).as_secs_f64() / takes[k].as_secs_f64());
                if was != to_rgb {
                    // From what it looked like just now.
                    let from = fades[k].map_or(was, |(from, start)| mix(from, was, progress(start)));
                    fades[k] = Some((from, now));
                }
                let Some((from, start)) = fades[k] else { continue };
                let t = progress(start);
                if t >= 1.0 {
                    fades[k] = None;
                    continue;
                }
                busy = true;
                let (r, g, b) = mix(from, to_rgb, t);
                let c = Color::Rgb(r, g, b);
                if k == 0 { buf.content[i].fg = c } else { buf.content[i].bg = c }
            }
        }
        self.last = target;
        busy
    }
}

/// The half of a pane a drop would take, gliding from one to the next: in cells of the map
/// it is on.
pub struct Lit {
    pub tab: u64,
    rect: [Glide; 4],
    /// When it last went somewhere else: the name in it fades in there.
    since: Instant,
}

/// Everything in the rail that is on its way somewhere.
pub struct Motion {
    /// Plasma's `longDuration`; zero: no animations.
    long: Duration,
    /// This frame's time.
    pub now: Instant,
    pub paper: Paper,
    /// Something moved in the last frame: another is due.
    pub busy: bool,
    /// The list or a box in it is moving.
    pub slides: bool,
    scroll: Option<Glide>,
    /// Each workspace's box: how many lines it holds. None: nothing was drawn yet.
    boxes: Option<HashMap<u64, Glide>>,
    /// The workspace open as a map, and since when.
    map: Option<(u64, Instant)>,
    pub lit: Option<Lit>,
    fader: Fader,
}

impl Motion {
    pub fn new(long: Duration) -> Motion {
        Motion {
            long,
            now: Instant::now(),
            paper: Paper::default(),
            busy: false,
            slides: false,
            scroll: None,
            boxes: None,
            map: None,
            lit: None,
            fader: Fader::default(),
        }
    }

    #[cfg(test)]
    pub fn long_for_tests(&mut self, long: Duration) {
        self.long = long;
    }

    pub fn on(&self) -> bool {
        !self.long.is_zero()
    }

    /// Glide.qml's usual duration, and its `quick` one.
    pub fn usual(&self) -> Duration {
        self.long.mul_f64(1.5)
    }

    pub fn quick(&self) -> Duration {
        self.long.mul_f64(0.75)
    }

    pub fn begin(&mut self, now: Instant) {
        self.now = now;
        self.busy = false;
        self.slides = false;
    }

    fn follow(&mut self, g: Glide) -> f64 {
        if g.moving(self.now) {
            self.busy = true;
            self.slides = true;
        }
        g.at(self.now)
    }

    /// Where the list is scrolled to on screen, on its way to `to`.
    pub fn scrolled(&mut self, to: usize) -> usize {
        if !self.on() {
            return to;
        }
        let mut g = self.scroll.unwrap_or(Glide::still(to as f64, self.now));
        g.go(to as f64, self.now, self.quick());
        self.scroll = Some(g);
        self.follow(g).round() as usize
    }

    /// How many lines the box of each workspace (its tab, the lines it is to hold) holds on
    /// screen. A new workspace's unrolls; at first they are all just there.
    /// `preview`: the box that stands for one that isn't there yet; a new one goes on from it.
    pub fn heights(&mut self, to: &[(u64, usize)], preview: u64) -> Vec<usize> {
        if !self.on() {
            return to.iter().map(|(_, n)| *n).collect();
        }
        let old = self.boxes.take();
        let previewed = old.as_ref().and_then(|o| o.get(&preview)).map_or(0.0, |g| g.at(self.now));
        let mut boxes = HashMap::new();
        let mut out = vec![];
        for (tab, n) in to {
            let n = *n as f64;
            let new = if old.is_none() {
                n
            } else if *tab == preview {
                0.0
            } else {
                previewed
            };
            let mut g = old.as_ref().and_then(|o| o.get(tab)).copied().unwrap_or(Glide::still(new, self.now));
            g.go(n, self.now, self.usual());
            boxes.insert(*tab, g);
            out.push(self.follow(g).round() as usize);
        }
        self.boxes = Some(boxes);
        out
    }

    /// One of these boxes wasn't there in the last frame.
    pub fn any_new(&self, boxes: &[(u64, usize)]) -> bool {
        self.boxes.as_ref().is_some_and(|old| boxes.iter().any(|(tab, _)| !old.contains_key(tab)))
    }

    /// Workspace `tab` is open as a map (None: none is). How far its text has faded in.
    pub fn map_in(&mut self, tab: Option<u64>) -> f64 {
        if self.map.map(|(t, _)| t) != tab {
            self.map = tab.map(|t| (t, self.now));
        }
        self.since(self.map.map(|(_, at)| at), self.usual())
    }

    fn since(&mut self, at: Option<Instant>, takes: Duration) -> f64 {
        let Some(at) = at.filter(|_| self.on()) else { return 1.0 };
        let t = ease(self.now.saturating_duration_since(at).as_secs_f64() / takes.as_secs_f64());
        self.busy |= t < 1.0;
        t
    }

    /// Light `to` (x, y, width, height) on `tab`'s map: where the light is now, and how far
    /// what is written in it has faded in.
    pub fn light(&mut self, tab: u64, to: [f64; 4]) -> ([f64; 4], f64) {
        if !self.on() {
            return (to, 1.0);
        }
        let (now, takes) = (self.now, self.quick());
        let mut lit = self.lit.take().filter(|l| l.tab == tab).unwrap_or_else(|| {
            // It pops up in place, from a little smaller.
            let [x, y, w, h] = to;
            let from = [x + w * 0.08, y + h * 0.08, w * 0.84, h * 0.84];
            Lit { tab, rect: from.map(|v| Glide::still(v, now)), since: now }
        });
        if (0..4).any(|i| lit.rect[i].to != to[i]) {
            lit.since = now;
        }
        for (g, to) in lit.rect.iter_mut().zip(to) {
            g.go(to, now, takes);
            self.busy |= g.moving(now);
        }
        let (at, since) = (lit.rect.map(|g| g.at(now)), lit.since);
        self.lit = Some(lit);
        (at, self.since(Some(since), takes))
    }

    /// Fade what changed color since the last frame, but not in `skip`.
    pub fn fade(&mut self, buf: &mut Buffer, skip: Option<Rect>) {
        if self.on() {
            let takes = [self.usual(), self.quick()];
            self.busy |= self.fader.apply(buf, self.now, takes, self.paper, skip, self.slides);
        }
    }
}

/// Plasma's `longDuration`: 200 ms, times the animation speed set in System Settings (0 is
/// "instant").
pub fn long_duration() -> Duration {
    let text = std::fs::read_to_string(crate::paths::kdeglobals()).unwrap_or_default();
    Duration::from_millis(200).mul_f64(animation_factor(&text))
}

fn animation_factor(kdeglobals: &str) -> f64 {
    let kde = kdeglobals.lines().skip_while(|l| l.trim() != "[KDE]").skip(1).take_while(|l| !l.trim_start().starts_with('['));
    let set = kde.filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == "AnimationDurationFactor");
    set.and_then(|(_, v)| v.trim().parse::<f64>().ok()).filter(|f| f.is_finite()).map_or(1.0, |f| f.clamp(0.0, 10.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Style;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn the_curve_starts_fast_and_settles_softly() {
        assert_eq!((ease(-1.0), ease(0.0), ease(1.0), ease(2.0)), (0.0, 0.0, 1.0, 1.0));
        assert!(ease(0.25) > 0.6 && ease(0.5) > 0.9 && ease(0.9) < 1.0, "{} {}", ease(0.25), ease(0.5));
        assert!((0..100).all(|i| ease(f64::from(i) / 100.0) < ease(f64::from(i + 1) / 100.0)));
    }

    #[test]
    fn a_glide_sent_elsewhere_goes_on_from_where_it_is() {
        let t = Instant::now();
        let mut g = Glide::still(0.0, t);
        assert!(!g.moving(t));
        g.go(10.0, t, 100 * MS);
        let mid = g.at(t + 30 * MS);
        assert!(mid > 0.0 && mid < 10.0);
        g.go(0.0, t + 30 * MS, 100 * MS);
        assert_eq!(g.at(t + 30 * MS), mid, "no jump");
        assert_eq!((g.at(t + 130 * MS), g.moving(t + 130 * MS)), (0.0, false));
    }

    #[test]
    fn plasmas_animation_speed() {
        assert_eq!(animation_factor(""), 1.0);
        assert_eq!(animation_factor("[General]\nAnimationDurationFactor=3\n[KDE]\nwidgetStyle=x\nAnimationDurationFactor=0.5\n"), 0.5);
        assert_eq!(animation_factor("[KDE]\nAnimationDurationFactor=0\n"), 0.0);
        assert_eq!(animation_factor("[KDE]\nAnimationDurationFactor=oops\n[X]\nAnimationDurationFactor=2"), 1.0);
    }

    #[test]
    fn kittys_colors() {
        let p = Paper::parse("active_border_color   #ffffff\nbackground            #0b0809\nforeground            #ece4e5\n").unwrap();
        assert_eq!((p.back, p.ink), ((0x0b, 0x08, 0x09), (0xec, 0xe4, 0xe5)));
        assert!(Paper::parse("background none").is_none());
    }

    #[test]
    fn boxes_unroll_and_the_first_frame_is_still() {
        let t = Instant::now();
        let mut m = Motion::new(200 * MS);
        m.begin(t);
        assert_eq!(m.heights(&[(1, 4), (2, 2)], 0), [4, 2]);
        assert_eq!(m.scrolled(3), 3);
        assert!(!m.busy);
        m.begin(t + MS);
        // One opens into a map; another workspace is new.
        assert_eq!(m.heights(&[(1, 12), (2, 2), (3, 2)], 0), [4, 2, 0]);
        assert!(m.busy && m.slides);
        m.begin(t + 60 * MS);
        let mid = m.heights(&[(1, 12), (2, 2), (3, 2)], 0)[0];
        assert!(mid > 4 && mid < 12, "{mid}");
        m.begin(t + 400 * MS);
        assert_eq!(m.heights(&[(1, 12), (2, 2), (3, 2)], 0), [12, 2, 2]);
        assert!(!m.busy);
        // Animations off.
        let mut m = Motion::new(Duration::ZERO);
        m.heights(&[(1, 4)], 0);
        assert_eq!((m.heights(&[(1, 9)], 0), m.scrolled(5), m.busy), (vec![9], 5, false));
    }

    #[test]
    fn colors_fade_and_pictures_never() {
        let t = Instant::now();
        let mut m = Motion::new(200 * MS);
        let picture = crate::critter::placeholder(0, 1);
        let frame = |fg: Color, bg: Color| {
            let mut b = Buffer::empty(Rect::new(0, 0, 3, 1));
            b.set_string(0, 0, "a", Style::default().fg(fg).bg(bg));
            b.set_string(1, 0, &picture, Style::default().fg(fg));
            b
        };
        let (red, blue) = (Color::Rgb(200, 0, 0), Color::Rgb(0, 0, 200));
        let mut show = |at: u32, fg, bg, skip| {
            m.begin(t + at * MS);
            let mut b = frame(fg, bg);
            m.fade(&mut b, skip);
            (b[(0, 0)].fg, b[(0, 0)].bg, b[(1, 0)].fg, m.busy)
        };
        assert_eq!(show(0, red, Color::Reset, None), (red, Color::Reset, red, false));
        // Changing: from the old color, over a few frames; the picture's name at once.
        assert_eq!(show(10, blue, red, None), (red, Color::Rgb(0x0b, 8, 9), blue, true));
        let (fg, bg, pic, busy) = show(60, blue, red, None);
        assert!(busy && fg != red && fg != blue && bg != red, "{fg:?} {bg:?}");
        assert_eq!(pic, blue);
        assert_eq!(show(400, blue, red, None), (blue, red, blue, false));
        // Not where the map is.
        assert_eq!(show(410, red, blue, Some(Rect::new(0, 0, 3, 1))), (red, blue, red, false));
    }

    #[test]
    fn the_light_pops_up_then_glides() {
        let t = Instant::now();
        let mut m = Motion::new(200 * MS);
        m.begin(t);
        let (at, ink) = m.light(1, [0.0, 0.0, 10.0, 10.0]);
        assert!(at[0] > 0.0 && at[2] < 10.0 && ink == 0.0 && m.busy);
        m.begin(t + 200 * MS);
        assert_eq!(m.light(1, [0.0, 0.0, 10.0, 10.0]), ([0.0, 0.0, 10.0, 10.0], 1.0));
        assert_eq!(m.light(1, [10.0, 0.0, 10.0, 10.0]).0[0], 0.0, "it starts from where it is");
        m.begin(t + 240 * MS);
        let x = m.light(1, [10.0, 0.0, 10.0, 10.0]).0[0];
        assert!(x > 0.0 && x < 10.0 && m.busy);
        m.begin(t + 500 * MS);
        assert_eq!(m.light(1, [10.0, 0.0, 10.0, 10.0]).0[0], 10.0);
        assert!(!m.busy);
    }
}

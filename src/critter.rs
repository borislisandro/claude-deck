//! The deck's pixel critters, for the rail: a port of the panel island's `Critter.qml`
//! (same sprite, moods, colors and motion), drawn into RGBA frames here and shown with
//! kitty's graphics protocol. Each animation goes to kitty once; kitty plays it on its
//! own (its animation frames, looping), and the rail places it as text: Unicode
//! placeholder cells whose color names the image. So a critter scrolls, highlights and
//! redraws with the rest of the rail, and the rail never redraws to animate it.
//!
//! Moods (as on the island):
//!   running   working: trots, arms swinging, speed streaks and dust
//!   thinking  needs you: hand on chin, glancing up, a thought bubble with "…"
//!   resting   your turn: lies asleep, breathing, Z's drifting up
//!   idle      background work: stands, blinks, glances around
//!   exited    grey, eyes shut
//! and, for the rail's header, which sums up the deck:
//!   waving    someone needs you   juggling  all working
//!   typing    some working        coffee    all waiting on you

use base64::Engine;
use std::fmt::Write as _;

/// One sprite pixel, in image pixels. The island's session critters use 2 too.
const PX: usize = 2;
pub const COLS: usize = 16;
pub const ROWS: usize = 11;
pub const W: usize = COLS * PX;
pub const H: usize = ROWS * PX;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mood {
    Running,
    Thinking,
    Resting,
    Idle,
    Exited,
    Waving,
    /// Juggling this many balls (1-3).
    Juggling(u8),
    Typing,
    Coffee,
}

/// A session's critter, by its state (the island's `moodFor`).
pub fn session_mood(status: &str) -> Mood {
    match status {
        "working" => Mood::Running,
        "needs_you" => Mood::Thinking,
        "your_turn" => Mood::Resting,
        // Awake and looking around: the computer is on it, nothing waits on you.
        "background" => Mood::Idle,
        _ => Mood::Exited,
    }
}

/// The header's critter: the whole deck, from its sessions' states (the island's
/// `deckMood`).
pub fn deck_mood<'a>(statuses: impl Iterator<Item = &'a str>) -> Mood {
    let (mut working, mut needs, mut turn) = (0u32, 0u32, 0u32);
    for s in statuses {
        match s {
            "working" | "background" => working += 1,
            "needs_you" => needs += 1,
            "your_turn" => turn += 1,
            _ => {}
        }
    }
    if working + needs + turn == 0 {
        Mood::Idle
    } else if needs > 0 {
        Mood::Waving
    } else if turn == 0 {
        Mood::Juggling(working.clamp(1, 3) as u8)
    } else if working > 0 {
        Mood::Typing
    } else {
        Mood::Coffee
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    pub const fn hex(v: u32) -> Rgba {
        Rgba((v >> 16) as u8, (v >> 8) as u8, v as u8, 255)
    }

    fn alpha(self, a: f32) -> Rgba {
        Rgba(self.0, self.1, self.2, (a.clamp(0.0, 1.0) * 255.0).round() as u8)
    }
}

const BODY: Rgba = Rgba::hex(0xd97757);
// Qt.lighter(body, 1.2), Qt.darker(body, 1.15) and Qt.darker(body, 1.5).
const BODY_LIGHT: Rgba = Rgba::hex(0xff8f6b);
const BODY_MID: Rgba = Rgba::hex(0xbd684c);
const BODY_DARK: Rgba = Rgba::hex(0x914f3a);
const EYE: Rgba = Rgba::hex(0x1b1112);
/// The header critter's antenna (it belongs to no session).
pub const DECK_ACCENT: Rgba = Rgba::hex(0xf2a27f);
const ALERT: Rgba = Rgba::hex(0xf5a524);
/// Steam, on the deck's dark background.
const INK: Rgba = Rgba::hex(0xe8dcd8);
const BALLS: [Rgba; 3] = [Rgba::hex(0xf2b84b), Rgba::hex(0x4fb6a0), Rgba::hex(0xe86f8a)];

struct Pal {
    b: Rgba,
    h: Rgba,
    m: Rgba,
    d: Rgba,
    s: Rgba,
    a: Rgba,
}

impl Pal {
    fn new(grey: bool, accent: Rgba) -> Pal {
        if grey {
            let dark = Rgba::hex(0x564b4c);
            Pal { b: Rgba::hex(0x7d6f70), h: Rgba::hex(0x8e8081), m: Rgba::hex(0x6b5f60), d: dark, s: dark, a: dark }
        } else {
            Pal { b: BODY, h: BODY_LIGHT, m: BODY_MID, d: BODY_DARK, s: BODY_DARK, a: accent }
        }
    }

    fn get(&self, ch: char) -> Option<Rgba> {
        Some(match ch {
            'B' => self.b,
            'H' => self.h,
            'M' => self.m,
            'D' => self.d,
            'S' => self.s,
            'A' => self.a,
            _ => return None,
        })
    }
}

const BODY_ROWS: [&str; 5] = [".HHBBBBBBB.", ".BBBBBBBBB.", "BBBBBBBBBBB", ".BBBBBBBBB.", ".MMMMMMMMM."];
const LEGS: [&str; 2] = ["..D.D.D.D..", "..D.D.D.D.."];
const ANTENNA: [&str; 2] = [".....A.....", ".....S....."];

/// JavaScript's Math.round (halves go up), which the island's canvas uses.
fn jround(v: f32) -> i32 {
    (v + 0.5).floor() as i32
}

/// One frame: straight (not premultiplied) RGBA, W × H.
#[derive(Clone, PartialEq)]
pub struct Canvas {
    pub buf: Vec<u8>,
}

impl Default for Canvas {
    fn default() -> Self {
        Canvas { buf: vec![0; W * H * 4] }
    }
}

impl Canvas {
    #[cfg(test)]
    fn pixel(&self, x: usize, y: usize) -> Rgba {
        let i = (y * W + x) * 4;
        Rgba(self.buf[i], self.buf[i + 1], self.buf[i + 2], self.buf[i + 3])
    }

    /// Paint a rectangle of image pixels over what is there (canvas source-over).
    fn fill(&mut self, c: Rgba, x: i32, y: i32, w: i32, h: i32) {
        let sa = c.3 as f32 / 255.0;
        for yy in y.max(0)..(y + h).min(H as i32) {
            for xx in x.max(0)..(x + w).min(W as i32) {
                let i = (yy as usize * W + xx as usize) * 4;
                let da = self.buf[i + 3] as f32 / 255.0;
                let oa = sa + da * (1.0 - sa);
                if oa <= 0.0 {
                    continue;
                }
                for (k, sc) in [c.0, c.1, c.2].into_iter().enumerate() {
                    let v = (sc as f32 * sa + self.buf[i + k] as f32 * da * (1.0 - sa)) / oa;
                    self.buf[i + k] = v.round() as u8;
                }
                self.buf[i + 3] = (oa * 255.0).round() as u8;
            }
        }
    }

    /// A rectangle in sprite cells.
    fn cell(&mut self, c: Rgba, x: f32, y: f32, w: f32, h: f32) {
        let p = PX as f32;
        self.fill(c, jround(x * p), jround(y * p), jround(w * p).max(1), jround(h * p).max(1));
    }

    fn clear_cell(&mut self, x: f32, y: f32) {
        let p = PX as f32;
        let (x0, y0) = (jround(x * p), jround(y * p));
        for yy in y0.max(0)..(y0 + PX as i32).min(H as i32) {
            for xx in x0.max(0)..(x0 + PX as i32).min(W as i32) {
                let i = (yy as usize * W + xx as usize) * 4;
                self.buf[i..i + 4].fill(0);
            }
        }
    }

    /// Rows of characters -> cells; '.' is empty.
    fn sprite(&mut self, rows: &[&str], ox: f32, oy: f32, pal: &Pal) {
        for (r, row) in rows.iter().enumerate() {
            for (c, ch) in row.chars().enumerate() {
                if let Some(color) = pal.get(ch) {
                    self.cell(color, ox + c as f32, oy + r as f32, 1.0, 1.0);
                }
            }
        }
    }

    /// Eyes; `oy` is the sprite top (eyes sit 3 rows down), `dx` shifts the gaze.
    fn eyes_open(&mut self, oy: f32, dx: f32, upper: bool) {
        let h = if upper { 0.6 } else { 1.0 };
        self.cell(EYE, 4.0 + dx, oy + 3.0, 1.0, h);
        self.cell(EYE, 8.0 + dx, oy + 3.0, 1.0, h);
    }

    fn eyes_closed(&mut self, oy: f32, curved: bool) {
        for x in [4.0, 8.0] {
            if curved {
                // ‿ : the ends a little higher than the middle.
                self.cell(EYE, x - 0.5, oy + 3.2, 0.5, 0.5);
                self.cell(EYE, x, oy + 3.55, 1.0, 0.5);
                self.cell(EYE, x + 1.0, oy + 3.2, 0.5, 0.5);
            } else {
                self.cell(EYE, x, oy + 3.55, 1.0, 0.45);
            }
        }
    }

    /// A crisp pixel Z, `s` image pixels wide, at image coordinates.
    fn zee(&mut self, x: f32, y: f32, s: i32, c: Rgba) {
        let (x, y) = (jround(x), jround(y));
        self.fill(c, x, y, s, 1);
        self.fill(c, x, y + s - 1, s, 1);
        for i in 1..s - 1 {
            self.fill(c, x + s - 1 - i, y + i, 1, 1);
        }
    }
}

/// Draw frame `f` of a mood. `accent`: the antenna's light (the session's state color).
pub fn draw(mood: Mood, f: u32, blinking: bool, accent: Rgba) -> Canvas {
    let mut c = Canvas::default();
    let grey = mood == Mood::Exited;
    let pal = Pal::new(grey, accent);
    match mood {
        Mood::Running => running(&mut c, &pal, f),
        Mood::Thinking => thinking(&mut c, &pal, f, blinking, accent),
        Mood::Resting => resting(&mut c, &pal, f, accent),
        Mood::Juggling(n) => juggling(&mut c, &pal, f, n),
        Mood::Typing => typing(&mut c, &pal, f, accent),
        Mood::Waving => waving(&mut c, &pal, f, blinking, accent),
        Mood::Coffee => coffee(&mut c, &pal, f, blinking),
        Mood::Idle | Mood::Exited => standing(&mut c, &pal, f, grey || blinking),
    }
    c
}

fn standing(c: &mut Canvas, pal: &Pal, f: u32, eyes_shut: bool) {
    let oy = 1.0;
    c.sprite(&ANTENNA, 1.0, oy, pal);
    c.sprite(&BODY_ROWS, 1.0, oy + 2.0, pal);
    c.sprite(&LEGS, 1.0, oy + 7.0, pal);
    if eyes_shut {
        c.eyes_closed(oy, false);
    } else {
        // Now and then a glance to one side.
        let beat = (f / 4) % 6;
        c.eyes_open(oy, if beat == 5 { 1.0 } else if beat == 2 { -1.0 } else { 0.0 }, false);
    }
}

fn running(c: &mut Canvas, pal: &Pal, f: u32) {
    let phase = f % 4; // 0 stride, 1 airborne, 2 stride, 3 airborne
    let air = phase % 2 == 1;
    let oy = if air { 0.0 } else { 1.0 };
    // Antenna trails behind the run, swinging a little.
    c.sprite(&[if phase == 2 { "...A......." } else { "....A......" }, ".....S....."], 1.0, oy, pal);
    c.sprite(&BODY_ROWS, 1.0, oy + 2.0, pal);
    // Arms swing opposite each other: one a row up, the other a row down.
    c.clear_cell(1.0, oy + 4.0);
    c.clear_cell(11.0, oy + 4.0);
    c.cell(pal.b, 1.0, oy + if phase == 0 { 3.0 } else if phase == 2 { 5.0 } else { 4.0 }, 1.0, 1.0);
    c.cell(pal.b, 11.0, oy + if phase == 2 { 3.0 } else if phase == 0 { 5.0 } else { 4.0 }, 1.0, 1.0);
    // Legs: diagonal strides on the ground, tucked in the air.
    let legs: &[&str] = match phase {
        0 => &["..D.D.D.D..", ".D.D...D.D."],
        2 => &["..D.D.D.D..", "...D.D.D..."],
        _ => &["..D.D.D.D.."],
    };
    c.sprite(legs, 1.0, oy + 7.0, pal);
    c.eyes_open(oy, 1.0, false); // eyes on the road ahead
    // Speed streaks behind, and dust where a foot lands.
    let streak = Rgba(255, 255, 255, 0).alpha(if air { 0.30 } else { 0.18 });
    c.cell(streak, 0.0, oy + if phase < 2 { 3.0 } else { 5.0 }, 0.8, 0.5);
    c.cell(streak, 0.2, oy + if phase < 2 { 5.5 } else { 3.5 }, 0.5, 0.5);
    if !air {
        c.cell(Rgba(255, 255, 255, 0).alpha(0.32), 0.3, oy + 8.4, 0.7, 0.6);
        c.cell(Rgba(255, 255, 255, 0).alpha(0.18), 0.0, oy + 7.6, 0.5, 0.5);
    }
}

/// The thought bubble's cycle, in frames.
const BUBBLE: u32 = 42;

fn thinking(c: &mut Canvas, pal: &Pal, f: u32, blinking: bool, accent: Rgba) {
    let oy = 1.0;
    // The antenna tip pulses.
    let tip_on = (f / 3).is_multiple_of(2);
    c.cell(if tip_on { pal.a } else { accent.alpha(0.4) }, 6.0, oy, 1.0, 1.0);
    c.sprite(&[".....S....."], 1.0, oy + 1.0, pal);
    c.sprite(&BODY_ROWS, 1.0, oy + 2.0, pal);
    // Hand on the chin: the right arm lifted up to the face.
    c.clear_cell(11.0, oy + 4.0);
    c.cell(pal.b, 11.0, oy + 3.0, 1.0, 1.0);
    c.cell(pal.m, 10.5, oy + 2.5, 0.5, 0.5);
    c.sprite(&LEGS, 1.0, oy + 7.0, pal);
    if blinking {
        c.eyes_closed(oy, false);
    } else {
        // Gazing up, to the right, then back.
        c.eyes_open(oy, if (f / 14).is_multiple_of(2) { 1.0 } else { 0.0 }, true);
    }
    // The thought bubble rises on the left of the head: two dots, then a cloud with
    // "…" filling up inside.
    let t = f % BUBBLE;
    let cloud = Rgba(243, 234, 217, 0).alpha(0.95);
    if t >= 2 {
        c.cell(cloud, 4.4, 2.3, 0.5, 0.5);
    }
    if t >= 5 {
        c.cell(cloud, 3.5, 1.6, 0.7, 0.7);
    }
    if t >= 8 {
        c.cell(cloud, 0.5, 0.0, 2.0, 0.5);
        c.cell(cloud, 0.0, 0.5, 3.0, 1.5);
        c.cell(cloud, 0.5, 2.0, 2.0, 0.5);
        let n = 1 + ((t - 8) / 3) % 3;
        for i in 0..3 {
            c.cell(if i < n { accent } else { accent.alpha(0.25) }, 0.35 + i as f32 * 0.8, 1.0, 0.5, 0.5);
        }
    }
}

/// Resting's cycle: a breath and a Z every 28 frames (the island breathes every 24;
/// one shared cycle keeps the loop short).
const SLEEP: u32 = 28;

fn resting(c: &mut Canvas, pal: &Pal, f: u32, accent: Rgba) {
    // Lying flat: legs tucked under, belly on the ground, slow breaths.
    let inhale = (f % SLEEP) >= SLEEP / 2;
    let top = if inhale { 6.0 } else { 7.0 }; // the back rises with each breath
    // Antenna flopped over to the side.
    c.cell(pal.s, 7.0, top - 1.0, 1.0, 1.0);
    c.cell(pal.a, 8.0, top - 0.6, 1.0, 1.0);
    let mut rows = vec![".HHBBBBBBB."];
    let mut y = top + 1.0;
    while y < 8.0 {
        rows.push(".BBBBBBBBB.");
        y += 1.0;
    }
    rows.push("BBBBBBBBBBB");
    rows.push(".MMMMMMMMM.");
    c.sprite(&rows, 1.0, top, pal);
    c.eyes_closed(top - 2.0, true);
    // Z's float up from the head, growing and fading; two, half a cycle apart.
    let p = PX as f32;
    for offset in [0, SLEEP / 2] {
        let q = ((f + offset) % SLEEP) as f32 / SLEEP as f32;
        let x = (9.0 + q * 5.0) * p;
        let y = (top - 1.5 - q * 5.5) * p;
        let s = jround(3.0 + q * 3.0);
        let a = if q < 0.15 { q / 0.15 } else if q > 0.7 { (1.0 - q) / 0.3 } else { 1.0 };
        c.zee(x, y, s, accent.alpha(0.95 * a));
    }
}

fn juggling(c: &mut Canvas, pal: &Pal, f: u32, juggled: u8) {
    // Two rows lower than standing, to leave the air above the head for the balls.
    let oy = 2.0;
    c.sprite(&ANTENNA, 1.0, oy, pal);
    c.sprite(&BODY_ROWS, 1.0, oy + 2.0, pal);
    c.sprite(&LEGS, 1.0, oy + 7.0, pal);
    // A cascade: each ball goes up high from the left hand to the right, and back on a
    // lower arc. Over one cycle of `C` frames, the balls evenly spaced.
    let n = juggled.clamp(1, 3) as u32;
    let cycle = 20.0;
    let (mut dip_l, mut dip_r) = (false, false);
    let mut balls = vec![];
    for k in 0..n {
        let q = ((f as f32 + k as f32 * cycle / n as f32) % cycle) / cycle;
        let ltr = q < 0.5;
        let s = if ltr { q * 2.0 } else { (q - 0.5) * 2.0 };
        let h = if ltr { 3.0 } else { 1.8 };
        balls.push((if ltr { 12.0 * s } else { 12.0 - 12.0 * s }, oy + 1.0 - h * 4.0 * s * (1.0 - s), BALLS[k as usize]));
        // The hand that just threw dips.
        if s < 0.15 {
            if ltr {
                dip_l = true;
            } else {
                dip_r = true;
            }
        }
    }
    // Arms up and out: elbow beside the body, hand a cell further out and up.
    c.clear_cell(1.0, oy + 4.0);
    c.clear_cell(11.0, oy + 4.0);
    c.cell(pal.b, 1.0, oy + 3.0, 1.0, 1.0);
    c.cell(pal.b, 11.0, oy + 3.0, 1.0, 1.0);
    c.cell(pal.b, 0.0, oy + if dip_l { 3.0 } else { 2.0 }, 1.0, 1.0);
    c.cell(pal.b, 12.0, oy + if dip_r { 3.0 } else { 2.0 }, 1.0, 1.0);
    // Eyes on the first ball.
    let bx = balls[0].0;
    c.eyes_open(oy, if bx < 4.0 { -1.0 } else if bx > 8.0 { 1.0 } else { 0.0 }, false);
    for (x, y, color) in balls {
        c.cell(color, x, y, 1.0, 1.0);
    }
}

fn typing(c: &mut Canvas, pal: &Pal, f: u32, accent: Rgba) {
    let oy = 1.0;
    c.sprite(&ANTENNA, 1.0, oy, pal);
    c.sprite(&BODY_ROWS, 1.0, oy + 2.0, pal);
    c.clear_cell(1.0, oy + 4.0);
    c.clear_cell(11.0, oy + 4.0);
    // Every few seconds it looks up from the screen and the typing stops.
    let glance = f % 48 >= 40;
    let beat = f % 2;
    // Hands on the keys either side of the screen, tapping in turn.
    c.cell(pal.d, 2.0, oy + 7.0 - if beat == 0 && !glance { 0.5 } else { 0.0 }, 1.0, 1.0);
    c.cell(pal.d, 10.0, oy + 7.0 - if beat == 1 && !glance { 0.5 } else { 0.0 }, 1.0, 1.0);
    // The back of the lid, and the base under it.
    c.cell(Rgba::hex(0x9aa0a8), 3.0, oy + 4.5, 7.0, 3.5);
    c.cell(Rgba::hex(0xb9bec6), 3.5, oy + 5.0, 6.0, 2.5);
    c.cell(Rgba::hex(0x6f757d), 1.5, oy + 8.0, 10.0, 1.0);
    // The logo flickers with the work.
    let lit = if glance { 0.6 } else if (f / 3) % 2 == 1 { 1.0 } else { 0.6 };
    c.cell(accent.alpha(lit), 6.0, oy + 6.0, 1.0, 1.0);
    if glance {
        c.eyes_open(oy, 0.0, false);
    } else {
        // Eyes down on the screen.
        c.cell(EYE, 4.0, oy + 3.5, 1.0, 1.0);
        c.cell(EYE, 8.0, oy + 3.5, 1.0, 1.0);
    }
}

fn waving(c: &mut Canvas, pal: &Pal, f: u32, blinking: bool, accent: Rgba) {
    // A little jump now and then, to catch the eye.
    let oy = if f % 12 < 2 { 0.0 } else { 1.0 };
    let up = (f / 2).is_multiple_of(2);
    c.cell(if (f / 3).is_multiple_of(2) { pal.a } else { accent.alpha(0.4) }, 6.0, oy, 1.0, 1.0);
    c.sprite(&[".....S....."], 1.0, oy + 1.0, pal);
    c.sprite(&BODY_ROWS, 1.0, oy + 2.0, pal);
    c.sprite(&LEGS, 1.0, oy + 7.0, pal);
    // The right arm up overhead, waving side to side.
    c.clear_cell(11.0, oy + 4.0);
    c.cell(pal.b, 11.0, oy + 3.0, 1.0, 1.0);
    c.cell(pal.b, 12.0, oy + 2.0, 1.0, 1.0);
    c.cell(pal.b, if up { 12.0 } else { 13.0 }, oy + if up { 1.0 } else { 1.5 }, 1.0, 1.0);
    if blinking {
        c.eyes_closed(oy, false);
    } else {
        c.eyes_open(oy, 0.0, false);
    }
    // A "!" on the left, blinking with the wave. It stays put through the jump.
    let a = if up { 1.0 } else { 0.55 };
    c.cell(ALERT.alpha(a), 0.0, 1.0, 1.0, 2.5);
    c.cell(ALERT.alpha(a), 0.0, 4.5, 1.0, 1.0);
}

/// Coffee's cycle: a sip every 42 frames (the island's is 40; 42 lets the steam's 14
/// loop with it).
const SIPS: u32 = 42;

fn coffee(c: &mut Canvas, pal: &Pal, f: u32, blinking: bool) {
    let oy = 1.0;
    c.sprite(&ANTENNA, 1.0, oy, pal);
    c.sprite(&BODY_ROWS, 1.0, oy + 2.0, pal);
    c.sprite(&LEGS, 1.0, oy + 7.0, pal);
    // A sip every few seconds: the mug comes up and the eyes close, content.
    let t = f % SIPS;
    let sip = (31..38).contains(&t);
    let my = oy + 3.5 - if sip { 1.0 } else { 0.0 };
    c.clear_cell(11.0, oy + 4.0);
    c.cell(pal.b, 11.0, my + 0.5, 1.0, 1.0);
    // The mug: cream, a darker side and base, the coffee at the rim, and a handle.
    c.cell(Rgba::hex(0xece6dc), 12.0, my, 2.0, 2.0);
    c.cell(Rgba::hex(0xa08c72), 13.5, my, 0.5, 2.0);
    c.cell(Rgba::hex(0xa08c72), 12.0, my + 1.5, 2.0, 0.5);
    c.cell(Rgba::hex(0x6b4a3a), 12.0, my, 1.5, 0.5);
    c.cell(Rgba::hex(0xa08c72), 14.0, my + 0.5, 0.5, 1.0);
    if sip {
        c.eyes_closed(oy, true);
        return;
    }
    if blinking {
        c.eyes_closed(oy, false);
    } else {
        c.eyes_open(oy, if (f / 10) % 4 == 3 { 1.0 } else { 0.0 }, false);
    }
    // Steam: two wisps curling up from the mug, fading out.
    for off in [0u32, 7] {
        let q = ((f + off) % 14) as f32 / 14.0;
        let x = 12.5 + 0.6 * ((q * 2.0 + off as f32) * std::f32::consts::PI).sin();
        let y = my - 0.8 - q * 3.2;
        let a = if q < 0.2 { q / 0.2 } else { (1.0 - q) / 0.8 } * 0.6;
        c.cell(INK.alpha(a), x, y, 0.5, 1.0);
    }
}

/// How a mood plays: ms per frame, frames in one loop, and the frames after which it
/// blinks (130 ms with its eyes shut).
fn timing(mood: Mood) -> (u32, u32, &'static [u32]) {
    match mood {
        Mood::Running => (115, 4, &[]),
        Mood::Thinking => (170, 2 * BUBBLE, &[20, 50, 75]),
        Mood::Resting => (120, SLEEP, &[]),
        Mood::Idle => (900, 24, &[3, 8, 14, 19]),
        Mood::Exited => (0, 1, &[]),
        Mood::Waving => (140, 36, &[16]),
        Mood::Juggling(_) => (85, 20, &[]),
        Mood::Typing => (110, 48, &[]),
        Mood::Coffee => (150, SIPS, &[12]),
    }
}

/// Every frame of a mood's loop, with how long each stays up (ms).
pub fn animation(mood: Mood, accent: Rgba) -> Vec<(Canvas, u32)> {
    let (gap, n, blinks) = timing(mood);
    let mut out = vec![];
    for f in 0..n {
        out.push((draw(mood, f, false, accent), gap));
        if blinks.contains(&f) {
            out.push((draw(mood, f, true, accent), 130));
        }
    }
    out
}

/// kitty's graphics commands for one image, sent in pieces of at most 4096 bytes.
pub fn command(out: &mut String, keys: &str, data: &[u8]) {
    let b64 = base64::engine::general_purpose::STANDARD.encode(data);
    let chunks: Vec<&[u8]> = b64.as_bytes().chunks(4096).collect();
    if chunks.is_empty() {
        let _ = write!(out, "\x1b_G{keys};\x1b\\");
    }
    for (i, chunk) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        let head = if i == 0 { format!("{keys},m={more}") } else { format!("q=2,m={more}") };
        let _ = write!(out, "\x1b_G{head};{}\x1b\\", std::str::from_utf8(chunk).unwrap_or(""));
    }
}

/// Everything kitty needs to show an animation as image `id` in a box of `cols` × `rows`
/// cells: its frames, their timing, the loop, and a virtual placement for the
/// placeholders. Responses are off (q=2): the rail reads its stdin for keys.
pub fn upload(id: u32, frames: &[(Canvas, u32)], cols: u16, rows: u16) -> String {
    let mut out = String::new();
    let Some((first, gap0)) = frames.first() else { return out };
    command(&mut out, &format!("a=t,f=32,s={W},v={H},i={id},q=2"), &first.buf);
    for (frame, gap) in &frames[1..] {
        command(&mut out, &format!("a=f,i={id},f=32,s={W},v={H},z={gap},q=2"), &frame.buf);
    }
    if frames.len() > 1 {
        // The first frame's time, then loop forever.
        let _ = write!(out, "\x1b_Ga=a,i={id},r=1,z={gap0},q=2\x1b\\");
        let _ = write!(out, "\x1b_Ga=a,i={id},s=3,v=1,q=2\x1b\\");
    }
    let _ = write!(out, "\x1b_Ga=p,U=1,i={id},c={cols},r={rows},q=2\x1b\\");
    out
}

/// kitty's row and column marks for placeholder cells (the start of its table).
const DIACRITICS: [char; 8] = ['\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}', '\u{033F}'];
pub const PLACEHOLDER: char = '\u{10EEEE}';

/// Row `row` of image `id`'s placeholder, `cols` cells wide. Its foreground color must
/// be `id_color(id)`.
pub fn placeholder(row: usize, cols: usize) -> String {
    (0..cols.min(DIACRITICS.len())).map(|c| format!("{PLACEHOLDER}{}{}", DIACRITICS[row.min(DIACRITICS.len() - 1)], DIACRITICS[c])).collect()
}

/// The 24-bit color that names image `id` to kitty.
pub fn id_color(id: u32) -> (u8, u8, u8) {
    ((id >> 16) as u8, (id >> 8) as u8, id as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moods_follow_the_island() {
        assert_eq!(session_mood("working"), Mood::Running);
        assert_eq!(session_mood("needs_you"), Mood::Thinking);
        assert_eq!(session_mood("your_turn"), Mood::Resting);
        assert_eq!(session_mood("background"), Mood::Idle);
        assert_eq!(session_mood("exited"), Mood::Exited);
        assert_eq!(deck_mood([].into_iter()), Mood::Idle);
        assert_eq!(deck_mood(["working", "needs_you", "your_turn"].into_iter()), Mood::Waving);
        assert_eq!(deck_mood(["working", "background"].into_iter()), Mood::Juggling(2));
        assert_eq!(deck_mood(["working"; 5].into_iter()), Mood::Juggling(3));
        assert_eq!(deck_mood(["working", "your_turn"].into_iter()), Mood::Typing);
        assert_eq!(deck_mood(["your_turn", "exited"].into_iter()), Mood::Coffee);
    }

    #[test]
    fn the_standing_critter_is_the_islands() {
        let c = draw(Mood::Idle, 0, false, Rgba::hex(0x5fbf7a));
        // The antenna's light at sprite (6, 1), the body's corner at (1, 3) left empty,
        // the highlight at (3, 3), the eyes at (4, 4) and (8, 4), and nothing right of
        // column 12.
        let at = |x: usize, y: usize| c.pixel(x * PX, y * PX);
        assert_eq!(at(6, 1), Rgba::hex(0x5fbf7a));
        assert_eq!(at(1, 3).3, 0);
        assert_eq!(at(3, 3), BODY_LIGHT);
        assert_eq!(at(4, 4), EYE);
        assert_eq!(at(8, 4), EYE);
        assert_eq!(at(5, 4), BODY);
        assert!((12 * PX..W).all(|x| (0..H).all(|y| c.pixel(x, y).3 == 0)));
        // Exited: grey, eyes shut.
        let e = draw(Mood::Exited, 0, false, Rgba::hex(0x5fbf7a));
        assert_eq!(e.pixel(4 * PX, 4 * PX), Rgba::hex(0x7d6f70));
    }

    #[test]
    fn half_transparent_paint_blends() {
        let mut c = Canvas::default();
        c.fill(Rgba(255, 255, 255, 0).alpha(0.5), 0, 0, 1, 1);
        assert_eq!(c.pixel(0, 0), Rgba(255, 255, 255, 128));
        c.fill(Rgba::hex(0x000000), 0, 0, 1, 1);
        assert_eq!(c.pixel(0, 0), Rgba(0, 0, 0, 255));
        c.fill(Rgba(255, 255, 255, 0).alpha(0.5), 0, 0, 1, 1);
        assert_eq!(c.pixel(0, 0), Rgba(128, 128, 128, 255));
    }

    #[test]
    fn every_mood_moves_and_loops() {
        for mood in [Mood::Running, Mood::Thinking, Mood::Resting, Mood::Idle, Mood::Waving, Mood::Juggling(3), Mood::Typing, Mood::Coffee] {
            let a = animation(mood, DECK_ACCENT);
            assert!(a.len() > 1, "{mood:?}");
            assert!(a.windows(2).any(|w| w[0].0 != w[1].0), "{mood:?} moves");
            assert!(a.iter().all(|(_, gap)| *gap > 0));
            // The loop's last frame leads into its first: drawing one past the end is frame 0.
            let (_, n, _) = timing(mood);
            assert!(draw(mood, n, false, DECK_ACCENT) == a[0].0, "{mood:?} loops seamlessly");
        }
        assert_eq!(animation(Mood::Exited, DECK_ACCENT).len(), 1);
        // Blinks: shorter frames with the eyes shut.
        assert_eq!(animation(Mood::Idle, DECK_ACCENT).iter().filter(|(_, g)| *g == 130).count(), 4);
    }

    #[test]
    fn upload_speaks_kittys_graphics_protocol() {
        let frames = animation(Mood::Running, DECK_ACCENT);
        let s = upload(7, &frames, 2, 1);
        assert!(s.starts_with(&format!("\x1b_Ga=t,f=32,s={W},v={H},i=7,q=2,m=")));
        assert_eq!(s.matches("\x1b_Ga=f,i=7,").count(), 3, "three more frames");
        assert!(s.contains("\x1b_Ga=f,i=7,f=32,s=32,v=22,z=115,q=2,m="));
        assert!(s.contains("\x1b_Ga=a,i=7,r=1,z=115,q=2\x1b\\"));
        assert!(s.contains("\x1b_Ga=a,i=7,s=3,v=1,q=2\x1b\\"));
        assert!(s.ends_with("\x1b_Ga=p,U=1,i=7,c=2,r=1,q=2\x1b\\"));
        // Every escape is closed, and no piece carries more than 4096 bytes of data.
        assert_eq!(s.matches("\x1b_G").count(), s.matches("\x1b\\").count());
        assert!(s.split("\x1b_G").skip(1).all(|p| p.split(';').nth(1).map_or(0, |d| d.trim_end_matches("\x1b\\").len()) <= 4096));
        // A still critter: one frame, no animation.
        let still = upload(8, &animation(Mood::Exited, DECK_ACCENT), 2, 1);
        assert!(!still.contains("a=a,"));
    }

    #[test]
    fn placeholders_are_one_cell_each() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::style::Style;
        let p = placeholder(1, 3);
        assert_eq!(p, "\u{10EEEE}\u{030D}\u{0305}\u{10EEEE}\u{030D}\u{030D}\u{10EEEE}\u{030D}\u{030E}");
        // ratatui lays them out a cell each, the marks kept with their placeholder.
        let mut buf = Buffer::empty(Rect::new(0, 0, 5, 1));
        buf.set_string(0, 0, format!("{p}x"), Style::default());
        assert_eq!(buf[(0, 0)].symbol(), "\u{10EEEE}\u{030D}\u{0305}");
        assert_eq!(buf[(2, 0)].symbol(), "\u{10EEEE}\u{030D}\u{030E}");
        assert_eq!(buf[(3, 0)].symbol(), "x");
        assert_eq!(id_color(0x4E10C8), (0x4E, 0x10, 0xC8));
    }

    /// `CRITTER_UPLOAD=file cargo test critter_upload -- --ignored` writes what the rail
    /// sends kitty for a thinking critter, to try in a terminal.
    #[test]
    #[ignore]
    fn critter_upload() {
        let Ok(path) = std::env::var("CRITTER_UPLOAD") else { return };
        std::fs::write(path, upload(4242, &animation(Mood::Thinking, Rgba::hex(0xf5a524)), 4, 2)).unwrap();
    }

    /// `CRITTER_SHEET=dir cargo test critter_sheet -- --ignored` writes every mood's
    /// frames as raw RGBA strips, to look at.
    #[test]
    #[ignore]
    fn critter_sheet() {
        let Ok(dir) = std::env::var("CRITTER_SHEET") else { return };
        for (name, mood) in [("running", Mood::Running), ("thinking", Mood::Thinking), ("resting", Mood::Resting), ("idle", Mood::Idle), ("exited", Mood::Exited), ("waving", Mood::Waving), ("juggling", Mood::Juggling(3)), ("typing", Mood::Typing), ("coffee", Mood::Coffee)] {
            let frames = animation(mood, Rgba::hex(0x5fbf7a));
            let mut raw = vec![];
            for (f, _) in &frames {
                raw.extend_from_slice(&f.buf);
            }
            std::fs::write(format!("{dir}/{name}-{}.rgba", frames.len()), raw).unwrap();
        }
    }
}

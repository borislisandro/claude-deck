//! What the rail moves by the pixel, with kitty's graphics protocol: the lit half of a pane
//! on a drag's map, under the text, and the dragged session's critter, held under the
//! pointer. Each picture goes to kitty once; moving it is one short command.

use crate::critter::{self, Canvas, Mood, Rgba};
use std::fmt::Write as _;

/// The rail's other pictures (its critters) start at 0xC0DE00.
const LIT: u32 = 0xC0DD00;
const GHOST: u32 = 0xC0DD01;
/// The lit half's corners and its edge, in pixels.
const RADIUS: f64 = 9.0;
const EDGE: f64 = 2.0;

/// x, y, width, height, in the rail's pixels.
pub type Area = [f64; 4];

pub struct Pixels {
    /// A cell's size.
    pub cell: (f64, f64),
    /// The lit half's picture that kitty has: its size.
    lit: Option<(usize, usize)>,
    /// Where it is, as last said.
    lit_at: String,
    ghost: Option<(Mood, Rgba, usize)>,
    ghost_at: String,
    out: String,
}

impl Pixels {
    pub fn new(cell: (f64, f64)) -> Pixels {
        Pixels { cell, lit: None, lit_at: String::new(), ghost: None, ghost_at: String::new(), out: String::new() }
    }

    /// What there is to tell kitty since the last frame. The cursor stays where it was.
    pub fn take(&mut self) -> String {
        if self.out.is_empty() { String::new() } else { format!("\x1b7{}\x1b8", std::mem::take(&mut self.out)) }
    }

    /// Show the lit half at `at`, only what is inside `clip`. `most`: how big it may get on
    /// this map (a picture that size is made once, and cut to fit).
    pub fn lit(&mut self, at: Area, clip: Area, most: (f64, f64), fill: Rgba, edge: Rgba) {
        let size = (most.0.ceil().max(1.0) as usize, most.1.ceil().max(1.0) as usize);
        if self.lit != Some(size) {
            self.unlit();
            let keys = format!("a=t,f=32,s={},v={},i={LIT},q=2", size.0, size.1);
            critter::command(&mut self.out, &keys, &panel(size.0, size.1, fill, edge));
            self.lit = Some(size);
        }
        let mut said = String::new();
        for (p, (from, to)) in quarters(at, size).into_iter().enumerate() {
            match clipped(from, to, clip) {
                Some((from, to)) => self.place(&mut said, LIT, p + 1, from, to, -2),
                None => {
                    let _ = write!(said, "\x1b_Ga=d,d=i,i={LIT},p={},q=2\x1b\\", p + 1);
                }
            }
        }
        if said != self.lit_at {
            self.out.push_str(&said);
            self.lit_at = said;
        }
    }

    /// The light goes out; its picture too.
    pub fn unlit(&mut self) {
        if self.lit.take().is_some() {
            let _ = write!(self.out, "\x1b_Ga=d,d=I,i={LIT},q=2\x1b\\");
        }
        self.lit_at.clear();
    }

    /// The critter under the pointer, `at` its top middle.
    pub fn ghost(&mut self, at: (f64, f64), mood: Mood, accent: Rgba) {
        // About as big as on its card, in whole steps: a pixel critter with even pixels.
        let scale = ((2.0 * self.cell.1 / critter::H as f64).round() as usize).clamp(1, 6);
        if self.ghost != Some((mood, accent, scale)) {
            self.unghost();
            self.out.push_str(&upload(GHOST, &critter::animation(mood, accent), scale));
            self.ghost = Some((mood, accent, scale));
        }
        let (w, h) = ((critter::W * scale) as f64, (critter::H * scale) as f64);
        let mut said = String::new();
        self.place(&mut said, GHOST, 1, [0.0, 0.0, w, h], ((at.0 - w / 2.0).max(0.0), at.1.max(0.0)), -1);
        if said != self.ghost_at {
            self.out.push_str(&said);
            self.ghost_at = said;
        }
    }

    pub fn unghost(&mut self) {
        if self.ghost.take().is_some() {
            let _ = write!(self.out, "\x1b_Ga=d,d=I,i={GHOST},q=2\x1b\\");
        }
        self.ghost_at.clear();
    }

    /// The part `from` of a picture, its top left at the pixel `to`: from the cell that is
    /// in, that far into it. A placement said again moves there.
    fn place(&self, out: &mut String, id: u32, p: usize, from: Area, to: (f64, f64), z: i32) {
        let (cw, ch) = self.cell;
        let (col, row) = ((to.0 / cw).floor(), (to.1 / ch).floor());
        let _ = write!(
            out,
            "\x1b[{};{}H\x1b_Ga=p,i={id},p={p},x={},y={},w={},h={},X={},Y={},z={z},C=1,q=2\x1b\\",
            row + 1.0,
            col + 1.0,
            from[0],
            from[1],
            from[2],
            from[3],
            (to.0 - col * cw).floor(),
            (to.1 - row * ch).floor(),
        );
    }
}

/// `at` as the four corners of a picture of `size`: which part of it each is, and where it
/// goes. So one picture with round corners makes a rounded box of any smaller size.
fn quarters(at: Area, size: (usize, usize)) -> [(Area, (f64, f64)); 4] {
    let (iw, ih) = (size.0 as f64, size.1 as f64);
    let (x, y) = (at[0].round(), at[1].round());
    let (w, h) = ((at[0] + at[2]).round() - x, (at[1] + at[3]).round() - y);
    let (w, h) = (w.clamp(0.0, iw), h.clamp(0.0, ih));
    let (l, t) = ((w / 2.0).floor(), (h / 2.0).floor());
    let (r, b) = (w - l, h - t);
    [
        ([0.0, 0.0, l, t], (x, y)),
        ([iw - r, 0.0, r, t], (x + l, y)),
        ([0.0, ih - b, l, b], (x, y + t)),
        ([iw - r, ih - b, r, b], (x + l, y + t)),
    ]
}

/// What of a part of a picture is inside `clip`. None: nothing.
fn clipped(from: Area, to: (f64, f64), clip: Area) -> Option<(Area, (f64, f64))> {
    let (x0, y0) = (to.0.max(clip[0].ceil()), to.1.max(clip[1].ceil()));
    let (x1, y1) = ((to.0 + from[2]).min((clip[0] + clip[2]).floor()), (to.1 + from[3]).min((clip[1] + clip[3]).floor()));
    (x1 > x0 && y1 > y0).then(|| ([from[0] + x0 - to.0, from[1] + y0 - to.1, x1 - x0, y1 - y0], (x0, y0)))
}

/// A filled box with an edge and round corners, as RGBA.
fn panel(w: usize, h: usize, fill: Rgba, edge: Rgba) -> Vec<u8> {
    let (hw, hh) = (w as f64 / 2.0, h as f64 / 2.0);
    let r = RADIUS.min(hw).min(hh);
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            // How far this pixel's middle is inside the edge.
            let (dx, dy) = ((x as f64 + 0.5 - hw).abs() - (hw - r), (y as f64 + 0.5 - hh).abs() - (hh - r));
            let inside = r - dx.max(0.0).hypot(dy.max(0.0)) - dx.max(dy).min(0.0);
            let t = (inside - EDGE + 0.5).clamp(0.0, 1.0);
            let (red, green, blue) = crate::motion::mix((edge.0, edge.1, edge.2), (fill.0, fill.1, fill.2), t);
            out.extend([red, green, blue, ((inside + 0.5).clamp(0.0, 1.0) * 255.0) as u8]);
        }
    }
    out
}

/// A critter's animation, `scale` times as big.
fn upload(id: u32, frames: &[(Canvas, u32)], scale: usize) -> String {
    let (w, h) = (critter::W * scale, critter::H * scale);
    let grown = |c: &Canvas| -> Vec<u8> {
        let mut out = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let i = (y / scale * critter::W + x / scale) * 4;
                out.extend_from_slice(&c.buf[i..i + 4]);
            }
        }
        out
    };
    let mut out = String::new();
    let Some((first, gap)) = frames.first() else { return out };
    critter::command(&mut out, &format!("a=t,f=32,s={w},v={h},i={id},q=2"), &grown(first));
    for (frame, gap) in &frames[1..] {
        critter::command(&mut out, &format!("a=f,i={id},f=32,s={w},v={h},z={gap},q=2"), &grown(frame));
    }
    if frames.len() > 1 {
        let _ = write!(out, "\x1b_Ga=a,i={id},r=1,z={gap},q=2\x1b\\\x1b_Ga=a,i={id},s=3,v=1,q=2\x1b\\");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILL: Rgba = Rgba(1, 2, 3, 255);
    const LINE: Rgba = Rgba(9, 9, 9, 255);

    #[test]
    fn a_box_of_any_size_from_one_picture() {
        for at in [[3.4, 5.0, 101.0, 33.3], [0.0, 0.0, 200.0, 100.0], [7.0, 7.0, 1.0, 1.0]] {
            let q = quarters(at, (200, 100));
            let area: f64 = q.iter().map(|(f, _)| f[2] * f[3]).sum();
            let (w, h) = ((at[0] + at[2]).round() - at[0].round(), (at[1] + at[3]).round() - at[1].round());
            assert_eq!(area, w * h, "no gap and no overlap");
            // Its corners are the picture's.
            assert_eq!((q[0].0[0], q[0].0[1]), (0.0, 0.0));
            assert_eq!((q[3].0[0] + q[3].0[2], q[3].0[1] + q[3].0[3]), (200.0, 100.0));
            assert!(q.iter().all(|(f, _)| f[0] >= 0.0 && f[1] >= 0.0));
        }
    }

    #[test]
    fn only_what_is_in_sight() {
        let whole = [0.0, 0.0, 10.0, 10.0];
        assert_eq!(clipped(whole, (5.0, 5.0), [0.0, 0.0, 99.0, 99.0]), Some((whole, (5.0, 5.0))));
        assert_eq!(clipped(whole, (5.0, 5.0), [0.0, 8.0, 12.0, 99.0]), Some(([0.0, 3.0, 7.0, 7.0], (5.0, 8.0))));
        assert_eq!(clipped(whole, (5.0, 5.0), [20.0, 0.0, 9.0, 9.0]), None);
    }

    #[test]
    fn the_picture_goes_once_and_a_still_light_says_nothing() {
        let mut p = Pixels::new((10.0, 20.0));
        let clip = [0.0, 0.0, 400.0, 400.0];
        p.lit([25.0, 45.0, 100.0, 60.0], clip, (300.0, 200.0), FILL, LINE);
        let first = p.take();
        assert_eq!(first.matches("a=t").count(), 1);
        // The first corner: two cells and 5 pixels in, two lines and 5 pixels down.
        assert!(first.contains("\x1b[3;3H\x1b_Ga=p,i=12639488,p=1,x=0,y=0,w=50,h=30,X=5,Y=5,z=-2,C=1,q=2"), "{}", &first[first.len() - 500..]);
        p.lit([25.0, 45.0, 100.0, 60.0], clip, (300.0, 200.0), FILL, LINE);
        assert_eq!(p.take(), "");
        p.lit([26.0, 45.0, 100.0, 60.0], clip, (300.0, 200.0), FILL, LINE);
        let moved = p.take();
        assert!(!moved.contains("a=t") && moved.contains("a=p"));
        p.unlit();
        assert!(p.take().contains("a=d,d=I"));
        p.unlit();
        assert_eq!(p.take(), "", "once");
    }

    #[test]
    fn the_critter_follows_the_pointer() {
        let mut p = Pixels::new((10.0, 22.0));
        p.ghost((100.0, 50.0), Mood::Exited, LINE);
        let first = p.take();
        assert!(first.contains(&format!("s={},v={}", critter::W * 2, critter::H * 2)));
        p.ghost((101.0, 50.0), Mood::Exited, LINE);
        assert_eq!(p.take().matches("a=p").count(), 1);
        p.ghost((0.0, 0.0), Mood::Exited, LINE);
        assert!(p.take().contains("\x1b[1;1H"), "never off the left edge");
    }

    #[test]
    fn round_corners_and_an_edge() {
        let (w, h) = (40, 30);
        let b = panel(w, h, FILL, LINE);
        let at = |x: usize, y: usize| <[u8; 4]>::try_from(&b[(y * w + x) * 4..][..4]).unwrap();
        assert_eq!(at(0, 0)[3], 0);
        assert_eq!(at(w / 2, 0), [9, 9, 9, 255]);
        assert_eq!(at(0, h / 2), [9, 9, 9, 255]);
        assert_eq!(at(w / 2, h / 2), [1, 2, 3, 255]);
    }
}

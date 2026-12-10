//! The deck's own sounds, built into the binary (`assets/sounds/make_sounds.py`
//! renders them). A `sound_*` setting names one as "deck:<name>", or any sound file.

use std::path::PathBuf;

use crate::{config, paths};

/// Voice prompts start listening: a soft "ta-dam".
pub const LISTEN: &str = "deck:listen";
/// A session needs you (a question, a plan, a permission): a bright "bi-di-dip?" that
/// climbs and is left hanging.
pub const QUESTION: &str = "deck:question";
/// A session finished, your turn: a warm "ta-da-dum" that comes down and settles.
pub const DONE: &str = "deck:done";

const BUILTIN: [(&str, &str, &[u8]); 3] = [
    (LISTEN, "listen.wav", include_bytes!("assets/sounds/listen.wav")),
    (QUESTION, "question.wav", include_bytes!("assets/sounds/question.wav")),
    (DONE, "done.wav", include_bytes!("assets/sounds/done.wav")),
];

fn dir() -> PathBuf {
    paths::data_dir().join("sounds")
}

/// The file to play for a `sound_*` setting: a built-in sound is written out first
/// (again if an older binary left a different one). None: no such sound.
pub fn file(setting: &str) -> Option<PathBuf> {
    if let Some((_, name, bytes)) = BUILTIN.iter().find(|(id, ..)| *id == setting) {
        let p = dir().join(name);
        if std::fs::read(&p).ok().as_deref() != Some(*bytes) {
            std::fs::create_dir_all(dir()).ok()?;
            let tmp = p.with_extension("wav.tmp");
            std::fs::write(&tmp, bytes).ok()?;
            std::fs::rename(&tmp, &p).ok()?;
        }
        return Some(p);
    }
    let p = PathBuf::from(config::expand_tilde(setting));
    (!setting.is_empty() && !setting.starts_with("deck:") && p.exists()).then_some(p)
}

#[cfg(test)]
pub fn builtin_bytes(setting: &str) -> Option<&'static [u8]> {
    BUILTIN.iter().find(|(id, ..)| *id == setting).map(|(_, _, b)| *b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(wav: &[u8]) -> Vec<f64> {
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 48_000, "48 kHz");
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1, "mono");
        wav[44..].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c) as f64 / 32767.0).collect()
    }

    /// The loudest frequency (Hz) in a 60 ms stretch starting at `at` seconds,
    /// by a plain scan of the musical range: enough to follow a melody.
    fn pitch(x: &[f64], at: f64) -> f64 {
        let start = (at * 48_000.0) as usize;
        let seg = &x[start..start + 2880];
        (400..2000)
            .step_by(4)
            .map(|f| {
                let w = 2.0 * std::f64::consts::PI * f as f64 / 48_000.0;
                let (re, im) = seg.iter().enumerate().fold((0.0, 0.0), |(r, i), (n, v)| {
                    (r + v * (w * n as f64).cos(), i + v * (w * n as f64).sin())
                });
                (f as f64, re * re + im * im)
            })
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap()
            .0
    }

    #[test]
    fn the_question_climbs_and_the_finish_settles() {
        let q = samples(builtin_bytes(QUESTION).unwrap());
        let d = samples(builtin_bytes(DONE).unwrap());
        let (q0, q1) = (pitch(&q, 0.0), pitch(&q, 0.32));
        let (d0, d1) = (pitch(&d, 0.0), pitch(&d, 0.45));
        assert!(q1 > q0 * 1.4, "the question rises: {q0} -> {q1}");
        assert!(d1 < d0 * 0.75, "the finish comes down: {d0} -> {d1}");
        assert!(q1 > d0, "and sits higher: {q1} vs {d0}");
        // Short, and never loud.
        for (x, most) in [(&q, 0.8), (&d, 1.2)] {
            assert!((x.len() as f64 / 48_000.0) < most);
            assert!(x.iter().fold(0.0f64, |m, v| m.max(v.abs())) < 0.5);
        }
    }

    #[test]
    fn names_a_built_in_sound_or_a_file() {
        let home = std::env::temp_dir().join(format!("claude-deck-sounds-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let real = home.join("ding.oga");
        std::fs::write(&real, b"x").unwrap();
        assert_eq!(file(real.to_str().unwrap()), Some(real.clone()));
        assert_eq!(file(home.join("missing.oga").to_str().unwrap()), None);
        assert_eq!(file(""), None);
        assert_eq!(file("deck:nope"), None, "an unknown built-in is no sound");
        std::fs::remove_dir_all(&home).unwrap();
    }
}

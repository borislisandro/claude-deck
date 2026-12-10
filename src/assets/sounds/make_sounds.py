#!/usr/bin/env python3
"""Renders the deck's own sounds, all in one warm mallet voice:

  listen.wav    voice prompts start listening. A soft "ta-dam": two notes a fourth
                apart (E5, then A5 over a quiet E6), most of it gone in 300 ms, so
                the microphone doesn't take it for your voice.
  question.wav  a session needs you: a question, a plan to approve, a permission.
                A quick, bright "bi-di-dip?" that climbs (A5, C#6, E6) and tips up
                at the end like a raised eyebrow.
  done.wav      a session finished and it's your turn. A warm, unhurried
                "ta-da-dum" that comes down and settles (G5, E5, then C5 under a
                soft C6), lower and rounder than the question.

The question climbs and is left hanging; the finish comes down and lands home. So
the two are told apart without looking, in a different register and pace too.
Needs numpy:

    python3 src/assets/sounds/make_sounds.py src/assets/sounds
"""
import os
import sys
import wave

import numpy as np

RATE = 48_000


def note(freq, start, length, gain, decay, bend=0.0, bend_at=0.0, bend_len=0.06):
    """A warm mallet note: a sine with a softer octave and a brief inharmonic tick.
    `bend` semitones of upward glide, starting `bend_at` seconds into the note."""
    t = np.arange(int(length * RATE)) / RATE
    attack = 1 - np.exp(-t / 0.004)  # round, not clicky
    body = np.exp(-t / decay)
    if bend:
        ramp = np.clip((t - bend_at) / bend_len, 0, 1)
        ramp = ramp * ramp * (3 - 2 * ramp)  # smooth start and stop
        f = freq * 2 ** (bend * ramp / 12)
        phase = 2 * np.pi * np.cumsum(f) / RATE
    else:
        phase = 2 * np.pi * freq * t
    tone = (
        np.sin(phase)
        + 0.22 * np.sin(2 * phase) * np.exp(-t / (decay * 0.45))
        + 0.05 * np.sin(3.93 * phase) * np.exp(-t / 0.018)
    )
    out = np.zeros(int((start + length) * RATE))
    out[int(start * RATE):int(start * RATE) + len(t)] = gain * attack * body * tone
    return out


def finish(parts, cutoff, fade_s, level):
    """Mixes the notes, takes the edge off with a gentle one-pole low-pass, closes
    with a short fade, and sets the level (peak, of full scale)."""
    out = np.zeros(max(len(p) for p in parts))
    for p in parts:
        out[:len(p)] += p
    a = np.exp(-2 * np.pi * cutoff / RATE)
    y = np.empty_like(out)
    acc = 0.0
    for i, x in enumerate(out):
        acc = (1 - a) * x + a * acc
        y[i] = acc
    fade = int(fade_s * RATE)
    y[-fade:] *= np.linspace(1, 0, fade) ** 2
    y *= level / np.abs(y).max()
    return (y * 32767).astype("<i2")


def listen():
    return finish([
        note(659.26, 0.000, 0.30, 0.55, 0.070),  # ta
        note(880.00, 0.105, 0.42, 0.70, 0.105),  # dam
        note(1318.5, 0.105, 0.30, 0.10, 0.060),  # its shimmer
    ], cutoff=5200, fade_s=0.06, level=0.45)  # about -7 dBFS: present, not loud


def question():
    return finish([
        note(880.00, 0.000, 0.22, 0.45, 0.050),  # bi
        note(1108.7, 0.075, 0.22, 0.50, 0.055),  # di
        # dip? It lingers a little and rises a whole tone as it fades.
        note(1318.5, 0.150, 0.46, 0.62, 0.120, bend=2.0, bend_at=0.05, bend_len=0.14),
        note(2637.0, 0.150, 0.20, 0.06, 0.040),  # a glint over it
    ], cutoff=6000, fade_s=0.08, level=0.42)


def done():
    return finish([
        note(783.99, 0.000, 0.36, 0.42, 0.080),  # ta
        note(659.26, 0.120, 0.36, 0.46, 0.090),  # da
        note(523.25, 0.240, 0.80, 0.60, 0.240),  # dum: it rings on, settled
        note(1046.5, 0.240, 0.60, 0.16, 0.160),  # its octave
        note(783.99, 0.250, 0.50, 0.07, 0.140),  # and a soft fifth: a full chord
    ], cutoff=4200, fade_s=0.15, level=0.42)


SOUNDS = {"listen.wav": listen, "question.wav": question, "done.wav": done}

if __name__ == "__main__":
    out_dir = sys.argv[1] if len(sys.argv) > 1 else "."
    for name, render in SOUNDS.items():
        path = os.path.join(out_dir, name)
        with wave.open(path, "wb") as w:
            w.setnchannels(1)
            w.setsampwidth(2)
            w.setframerate(RATE)
            w.writeframes(render().tobytes())
        print(path)

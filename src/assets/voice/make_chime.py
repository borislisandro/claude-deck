#!/usr/bin/env python3
"""Renders listen.wav, the chime voice prompts play when they start listening.

A soft "ta-dam": two mallet notes a fourth apart (E5, then A5 over a quiet E6),
round attacks, no reverb wash, and most of it gone in 300 ms, so the microphone
doesn't take it for your voice. Needs numpy:

    python3 src/assets/voice/make_chime.py src/assets/voice/listen.wav
"""
import sys
import wave

import numpy as np

RATE = 48_000


def note(freq, start, length, gain, decay):
    """A warm mallet note: a sine with a softer octave and a brief inharmonic tick."""
    t = np.arange(int(length * RATE)) / RATE
    attack = 1 - np.exp(-t / 0.004)  # round, not clicky
    body = np.exp(-t / decay)
    tone = (
        np.sin(2 * np.pi * freq * t)
        + 0.22 * np.sin(2 * np.pi * 2 * freq * t) * np.exp(-t / (decay * 0.45))
        + 0.05 * np.sin(2 * np.pi * 3.93 * freq * t) * np.exp(-t / 0.018)
    )
    out = np.zeros(int((start + length) * RATE))
    out[int(start * RATE):int(start * RATE) + len(t)] = gain * attack * body * tone
    return out


def render():
    parts = [
        note(659.26, 0.000, 0.30, 0.55, 0.070),  # ta
        note(880.00, 0.105, 0.42, 0.70, 0.105),  # dam
        note(1318.5, 0.105, 0.30, 0.10, 0.060),  # its shimmer
    ]
    out = np.zeros(max(len(p) for p in parts))
    for p in parts:
        out[:len(p)] += p
    # A gentle one-pole low-pass takes the edge off, then a short fade closes it.
    a = np.exp(-2 * np.pi * 5200 / RATE)
    y = np.empty_like(out)
    acc = 0.0
    for i, x in enumerate(out):
        acc = (1 - a) * x + a * acc
        y[i] = acc
    fade = int(0.06 * RATE)
    y[-fade:] *= np.linspace(1, 0, fade) ** 2
    y *= 0.45 / np.abs(y).max()  # about -7 dBFS: present, not loud
    return (y * 32767).astype("<i2")


if __name__ == "__main__":
    path = sys.argv[1] if len(sys.argv) > 1 else "listen.wav"
    with wave.open(path, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(RATE)
        w.writeframes(render().tobytes())
    print(path)

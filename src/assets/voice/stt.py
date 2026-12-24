"""Speech to text for claude-deck's voice prompts (faster-whisper, offline).

Started by `claude-deck voice` the moment it starts listening, so the model loads
while you talk. Protocol, one JSON object per line:

    stdout  {"ready": true, "device": "cpu"}          once the model is loaded
    stdin   {"wav": "/path.wav", "hint": "words..."}  transcribe this
    stdout  {"text": "..."}  or  {"error": "..."}

`--warmup` loads (and so downloads) the model, then exits: `claude-deck voice setup`
uses it so the first prompt doesn't wait for a download.
"""

import argparse
import json
import os
import sys
import wave


def say(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def read_wav(path):
    """16-bit mono PCM (what claude-deck records) as float32 samples. Read here,
    not by faster-whisper, whose PyAV decoding breaks with newer PyAV releases."""
    import numpy as np

    with wave.open(path, "rb") as w:
        if w.getsampwidth() != 2 or w.getnchannels() != 1 or w.getframerate() != 16000:
            return path  # something else: let faster-whisper decode it
        raw = w.readframes(w.getnframes())
    return np.frombuffer(raw, dtype=np.int16).astype(np.float32) / 32768.0


def downloaded(name):
    """Where the model already is, so loading it asks no server; None before the download."""
    if os.path.isdir(name):
        return name
    try:
        from faster_whisper.utils import download_model

        return download_model(name, local_files_only=True)
    except Exception:
        return None


def load(name, device, threads):
    from faster_whisper import WhisperModel

    if device in ("auto", "cuda"):
        try:
            import numpy as np

            model = WhisperModel(name, device="cuda", compute_type="float16")
            # Loading succeeds without cuBLAS; the first transcription is what fails.
            list(model.transcribe(np.zeros(8000, dtype=np.float32), language="en")[0])
            return model, "cuda"
        except Exception as e:  # no CUDA runtime (cuBLAS/cuDNN): fall back quietly
            if device == "cuda":
                print(f"cuda unavailable: {e}", file=sys.stderr)
    return WhisperModel(name, device="cpu", compute_type="int8", cpu_threads=threads), "cpu"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--model", default="base.en")
    ap.add_argument("--language", default="en")
    ap.add_argument("--device", default="cpu")
    ap.add_argument("--warmup", action="store_true")
    args = ap.parse_args()

    threads = max(1, min(8, (os.cpu_count() or 4)))
    try:
        # Setup looks for a newer one; a prompt takes the one that is here.
        here = None if args.warmup else downloaded(args.model)
        try:
            model, device = load(here or args.model, args.device, threads)
        except Exception:
            if here in (None, args.model):
                raise
            model, device = load(args.model, args.device, threads)  # a download cut short
    except Exception as e:
        say({"error": f"could not load the {args.model} model: {e}"})
        return 1
    if args.warmup:
        say({"ready": True, "device": device})
        return 0
    say({"ready": True, "device": device})

    language = None if args.language in ("", "auto") else args.language
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
            segments, _ = model.transcribe(
                read_wav(req["wav"]),
                language=language,
                beam_size=5,
                vad_filter=True,
                condition_on_previous_text=False,
                initial_prompt=req.get("hint") or None,
            )
            text = " ".join(s.text.strip() for s in segments).strip()
            say({"text": text})
        except Exception as e:
            say({"error": str(e)})
    return 0


if __name__ == "__main__":
    sys.exit(main())

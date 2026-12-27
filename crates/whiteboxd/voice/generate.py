# /// script
# requires-python = ">=3.10,<3.13"
# dependencies = [
#   "kokoro>=0.9.4",
#   "torch<2.10",
#   "soundfile",
#   "scipy",
#   "numpy",
#   "en-core-web-sm @ https://github.com/explosion/spacy-models/releases/download/en_core_web_sm-3.8.0/en_core_web_sm-3.8.0-py3-none-any.whl",
# ]
#
# [tool.uv.sources]
# torch = { index = "pytorch-cpu" }
#
# [[tool.uv.index]]
# name = "pytorch-cpu"
# url = "https://download.pytorch.org/whl/cpu"
# explicit = true
# ///
"""Render crates/whiteboxd/voice/phrases.txt to 16 kHz mono WAVs with Kokoro-82M.

    uv run generate.py <out_dir> [--voice af_heart] [--speed 0.95] [--only id,id]

`cargo xtask voice` runs this (with HF_HOME under .sdk/) and then encodes the
WAVs to <id>.wbv. Post-processing: 24 kHz -> 16 kHz, trim silence to 80 ms,
peak-normalise to ~-6 dBFS, 10 ms fades.
"""

import argparse
import os
import sys
from pathlib import Path

import numpy as np
import soundfile as sf
from scipy.signal import resample_poly

SRC_RATE = 24_000
OUT_RATE = 16_000
PAD_S = 0.080
FADE_S = 0.010
PEAK = 16_000 / 32_768  # about -6 dBFS
SILENCE_REL = 10 ** (-40 / 20)  # samples below -40 dB re. peak count as silence


def read_phrases(path: Path) -> list[tuple[str, str]]:
    out = []
    for line in path.read_text().splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        pid, text = line.split("|", 1)
        out.append((pid.strip(), text.strip()))
    return out


def postprocess(audio: np.ndarray) -> np.ndarray:
    x = resample_poly(audio.astype(np.float64), 2, 3)  # 24k -> 16k
    peak = np.max(np.abs(x))
    if peak <= 0:
        raise ValueError("silent clip")
    loud = np.nonzero(np.abs(x) > peak * SILENCE_REL)[0]
    pad = int(PAD_S * OUT_RATE)
    start = max(loud[0] - pad, 0)
    end = min(loud[-1] + 1 + pad, len(x))
    x = x[start:end]
    # Keep 80 ms of (near-)silence on both ends even if the model gave less.
    lead = pad - (loud[0] - start)
    tail = pad - (end - loud[-1] - 1)
    x = np.concatenate([np.zeros(max(lead, 0)), x, np.zeros(max(tail, 0))])
    x *= PEAK / np.max(np.abs(x))
    n = int(FADE_S * OUT_RATE)
    ramp = np.linspace(0.0, 1.0, n)
    x[:n] *= ramp
    x[-n:] *= ramp[::-1]
    return np.clip(np.round(x * 32_768), -32_768, 32_767).astype(np.int16)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("out_dir", type=Path)
    ap.add_argument("--phrases", type=Path, default=Path(__file__).with_name("phrases.txt"))
    ap.add_argument("--voice", default="af_heart")
    ap.add_argument("--speed", type=float, default=0.95)
    ap.add_argument("--only", default="", help="comma-separated ids")
    args = ap.parse_args()

    from kokoro import KPipeline

    phrases = read_phrases(args.phrases)
    if args.only:
        keep = set(args.only.split(","))
        phrases = [p for p in phrases if p[0] in keep]
    args.out_dir.mkdir(parents=True, exist_ok=True)

    pipe = KPipeline(lang_code="a", repo_id="hexgrad/Kokoro-82M")  # American English
    for pid, text in phrases:
        chunks = [r.audio.numpy() for r in pipe(text, voice=args.voice, speed=args.speed) if r.audio is not None]
        if not chunks:
            print(f"{pid}: no audio", file=sys.stderr)
            return 1
        pcm = postprocess(np.concatenate(chunks))
        sf.write(args.out_dir / f"{pid}.wav", pcm, OUT_RATE, subtype="PCM_16")
        print(f"{pid}: {len(pcm) / OUT_RATE:.2f} s  {text}")
    return 0


if __name__ == "__main__":
    sys.exit(main())

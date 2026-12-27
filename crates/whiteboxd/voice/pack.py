"""Pack 16 kHz mono WAVs into the camera's .wbv voice clips.

    python3 pack.py <wav_dir> <out_dir>

Each <id>.wav (from generate.py) is encoded with ffmpeg's libopus (voip,
24 kb/s, 20 ms frames, 16 kHz mono) and the Opus packets are taken out of
the Ogg container into <id>.wbv: b"WBV1", then [u16 LE length][packet] per
frame. whiteboxd (src/voice.rs) decodes them with its own libopus.
"""

import struct
import subprocess
import sys
import tempfile
from pathlib import Path


def ogg_packets(data: bytes) -> list[bytes]:
    """The packets of an Ogg stream (one logical stream), in order."""
    packets, cur, i = [], b"", 0
    while i < len(data):
        if data[i : i + 4] != b"OggS":
            raise ValueError(f"no Ogg page at {i}")
        nseg = data[i + 26]
        lacing = data[i + 27 : i + 27 + nseg]
        body = i + 27 + nseg
        for n in lacing:
            cur += data[body : body + n]
            body += n
            if n < 255:
                packets.append(cur)
                cur = b""
        i = body
    if cur:
        packets.append(cur)
    return packets


def pack(wav: Path, out: Path) -> tuple[int, int]:
    with tempfile.TemporaryDirectory() as tmp:
        ogg = Path(tmp) / "clip.ogg"
        subprocess.run(
            ["ffmpeg", "-loglevel", "error", "-y", "-i", str(wav), "-ac", "1", "-ar", "16000",
             "-c:a", "libopus", "-application", "voip", "-b:a", "24k", "-vbr", "on",
             "-frame_duration", "20", "-compression_level", "10", str(ogg)],
            check=True,
        )
        packets = ogg_packets(ogg.read_bytes())
    if len(packets) < 3 or not packets[0].startswith(b"OpusHead") or not packets[1].startswith(b"OpusTags"):
        raise ValueError(f"{wav}: not an Opus stream")
    audio = packets[2:]
    body = b"".join(struct.pack("<H", len(p)) + p for p in audio)
    out.write_bytes(b"WBV1" + body)
    return len(audio), out.stat().st_size


def main() -> int:
    src, dst = Path(sys.argv[1]), Path(sys.argv[2])
    total = 0
    for wav in sorted(src.glob("*.wav")):
        frames, size = pack(wav, dst / f"{wav.stem}.wbv")
        total += size
        print(f"{wav.stem}: {frames * 0.02:.2f} s, {size} bytes")
    print(f"total {total} bytes")
    return 0


if __name__ == "__main__":
    sys.exit(main())

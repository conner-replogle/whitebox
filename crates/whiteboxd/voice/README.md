# Camera voice prompts

The camera has no screen, so during setup it says what it's doing through its
speaker (`src/voice.rs`, `src/onboard.rs`, `src/button.rs`).

* `phrases.txt`: the prompts, `<id>|<text>`. The ids are `Phrase` variants in
  `src/voice.rs` (a test checks they match).
* `<id>.wbv`: one clip per prompt. Format: `WBV1`, then `[u16 LE length][Opus
  packet]` per 20 ms frame, 16 kHz mono. Installed to
  `/usr/share/whitebox/voice/` by the firmware build (`firmware/post-build.sh`)
  and `cargo xtask install`. A missing clip plays as a tone instead.

Regenerate after editing `phrases.txt`: `cargo xtask voice` (or
`cargo xtask voice code_read,setup_ready` for some). It runs `generate.py`
under `uv` (Kokoro-82M, voice `af_heart`, 16 kHz, trimmed and normalised; the
model and Python packages are cached in `.sdk/voice/`), then `pack.py`
(ffmpeg's libopus, 24 kb/s voip). The WAVs stay in `.sdk/voice/wav/` to listen to.

Voice model: [hexgrad/Kokoro-82M](https://huggingface.co/hexgrad/Kokoro-82M),
Apache-2.0.

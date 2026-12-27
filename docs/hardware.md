# Ingenic T31 on thingino: how the hardware actually works

Everything here was verified on T31 hardware unless marked *unverified*.
Reference device: Ingenic T31X, GC2053 sensor, ATBM6031 Wi-Fi,
running thingino master.

## SoC, OS, toolchain

| | |
|---|---|
| CPU | XBurst1 single core, MIPS32r2 (reports `mips32r1` in /proc/cpuinfo; thingino builds `-march=mips32r2`), hard-float o32, FP32, legacy NaN |
| RAM | 128 MB: kernel `mem=99M`, `rmem=29M` reserved for ISP/encoder (`/dev/rmem`) |
| Flash | 16 MB NOR: boot 320K, env 64K, backup 64K, kernel 1600K, rootfs ~5.3M squashfs, data ~8.8M JFFS2 overlay (`/` is overlayfs) |
| Kernel | 3.10.14 (Ingenic vendor). **No `getrandom(2)`** (added in 3.17), no gpiochip cdev |
| libc | uClibc-ng 1.0.59. `libpthread.so.0` and `libdl.so.0` are symlinks to libc |
| Toolchain | thingino `xburst1_uclibc_gcc16` (gcc 16.2). Rust: custom target `targets/mipsel-thingino-linux-uclibc.json` (tier 3, `-Zbuild-std`). The built-in `mipsel-unknown-linux-uclibc` is **soft-float** and must not be used: it mismatches libimp/libc's hard-float ABI |
| Entropy | No HW RNG; `entropy_avail` sits ~160. AWS-LC (pulled in by str0m via dimpl/rcgen) blocks until ≥256 bits. Use pure-Rust crypto without AWS-LC, or credit entropy at boot (`seedrng`) |

## Video: libimp (Ingenic SDK 1.1.6)

Closed `libimp.so` (1.2 MB, built with gcc 5.4 / old uClibc) plus `libalog.so`
(logging). Against uClibc-ng 1.0.59 it needs **no shim**: every libc symbol it
imports resolves; only `imp_log_fun`/`IMP_Log_Get_Option` come from libalog.

### Bring-up order (what `imp` enforces)
1. `IMP_ISP_Open` → `IMP_ISP_AddSensor(&IMPSensorInfo)` → `IMP_ISP_EnableSensor()`
   (sensor info from `/proc/jz/sensor/sensor0/{name,i2c_addr,i2c_adapter}`: `gc2053`, `0x37`, `0`;
   tuning file `/etc/sensor/gc2053-t31.bin` is loaded by libimp)
2. `IMP_OSD_SetPoolSize` (only if OSD used; must precede System_Init)
3. `IMP_System_Init` → `IMP_ISP_EnableTuning`
4. FrameSource: `CreateChn` + `SetChnAttr` (NV12, scaler if output ≠ 1920×1080),
   `SetChnFifoAttr{maxdepth:0}`, `SetFrameDepth(0)`
5. Encoder: `CreateGroup`, `SetDefaultParam(profile, rc, w, h, fps, 1, gop, maxSameScene=2, initQP=-1, kbps)`,
   `CreateChn`, `RegisterChn(grp, chn)`
6. IVS (optional, on a second FrameSource): `CreateGroup`, `CreateMoveInterface`, `CreateChn`,
   `RegisterChn` — **must happen before that FrameSource is enabled or libimp aborts the process**
7. `IMP_System_Bind(FS → ENC grp)` / `(FS → IVS grp)`; must bind before enabling the source
8. `Encoder_StartRecvPic`, `IVS_StartRecvPic`, then `FrameSource_EnableChn`

Teardown is the reverse: StopRecvPic → FrameSource DisableChn → UnBind →
UnRegister → DestroyChn → DestroyGroup → FS DestroyChn → DisableTuning →
System_Exit → DisableSensor → DelSensor → ISP_Close. A clean teardown leaves the
hardware reusable by the next process (verified). **In-process re-init after
`System_Exit` is not trusted** (raptor re-execs itself), so `imp::System::init`
succeeds once per process.

### Getting frames (zero-copy)
* `IMP_Encoder_GetFd(chn)` returns a real **eventfd**: poll it for POLLIN, never `read()` it
  (GetStream consumes the counter). Verified: 150/150 frames arrived via poll, 0 timeouts.
* **Quirk:** `IMP_Encoder_GetStream(chn, &s, false)` still blocks on that eventfd's `read()`.
  `imp::Encoder::get_stream(false)` polls the fd with timeout 0 first.
* `IMPEncoderStream{virAddr, streamSize, pack*, packCount, seq}`; each
  `IMPEncoderPack{offset, length, timestamp(µs), frameEnd, nalType}`. Data is Annex-B with
  start codes at `virAddr + offset`. Every frame observed has been **contiguous** (no wrap),
  so a frame is one borrowed slice. `ReleaseStream` must get the same struct back, in order.
* Capture → userspace latency ≈ 10 ms. Keyframe = pack with H.264 NAL type 5; SPS(7)/PPS(8)
  precede every IDR.
* Runtime controls: `RequestIDR`, `SetChnBitRate(bps, maxbps)`, `SetChnGopLength`,
  `SetChnFrmRate`, `SetChnQp*`.
* Observed: with gop=60 the second IDR arrived at frame 120 (likely `uMaxSameSenceCnt`
  smart-GOP behaviour). Use `RequestIDR` on demand rather than relying on the GOP.

### ISP tuning
`IMP_ISP_Tuning_SetISPRunningMode(DAY|NIGHT)` (night = monochrome processing),
`GetAeLuma`, `GetTotalGain`, `GetEVAttr{ev, expr_us, ev_log2, again, dgain}`,
`SetHVFLIP`, `SetBrightness/Contrast/Saturation/Sharpness(u8, 128 neutral)`,
`SetAntiFlickerAttr`, `SetSensorFPS`. Exposure readings are meaningless for the
first second or so after start and after a mode switch.

### IVS motion
Vendor "move" detector inside libimp: `IMP_IVS_MoveParam{sense[52] 0..4, skipFrameCnt,
frameInfo.{width,height}, roiRect[52], roiRectCnt}` → result `IMP_IVS_MoveOutput{retRoi[52]}`
(0/1 per zone). Poll with `IMP_IVS_PollingResult(chn, ms)` (no fd), then `GetResult` /
`ReleaseResult`. Default: FrameSource 1 at 640×360@15, 4×4 grid, sensitivity 3,
skip 5. The first ~0.5 s after start reports near-full motion (AE settling).

### JPEG snapshots
A JPEG channel registers into the **same encoder group** as the H.264 channel
(`SetDefaultParam(PROFILE_JPEG, FIXQP, w, h, 1, 1, gop 0, 0, quality, 0)`, `CreateChn`,
`RegisterChn(videoGroup, chn)`; raptor uses chn 2). It must exist before the source is
enabled; `StartRecvPic` only while capturing. One pack = one complete JFIF file.
Measured: 1920×1080 q80 ≈ 220 KB in 37 ms, H.264 unaffected.

### Audio
Independent of `IMP_System_Init` (raptor's `rad` never calls it) and re-openable in-process.
* Mic: **AI device 1**, chn 0. `SetPubAttr{rate, 16-bit, MONO, frmNum, numPerFrm, chnCnt 1}` →
  `Enable` → `SetChnParam{usrFrmDepth}` → `EnableChn`. Read: `IMP_AI_PollingFrame(dev, chn, ms)`
  (no fd) then `GetFrame(NOBLOCK)` / `ReleaseFrame`. 16 kHz × 20 ms = 320-sample frames at 50/s.
  Default gain is low (room tone ≈ −48 dBFS); `SetVol` −30..120, `SetGain` 0..31.
* Speaker: **AO device 0**, chn 0, same attrs; `SendFrame(BLOCK|NOBLOCK)` copies PCM into
  libimp's ring. The amp GPIO is switched by the kernel driver.
* libimp prints `warn: shm_init,53shm init already` when audio opens; harmless.
* **Quirk:** `IMP_AI_PollingFrame(dev, chn, 0)` does *not* mean "don't wait": it blocks until
  the next frame (20–80 ms). `imp::AudioIn::read(0)` skips polling and calls
  `GetFrame(NOBLOCK)` instead (verified: exact 16 000 samples/s, never blocks).
* Noise suppression / AGC / HPF / AEC exist (`IMP_AI_Enable{Ns,Agc,Hpf,Aec}`) and need
  `libaudioProcess.so` (present on the device); not wrapped yet.

## Kernel-interface hardware (no libimp)

### Motors: `/dev/motor` (ingenic `motor.ko`, stepping done in-kernel on TCU timer 2)
Module params set GPIOs/limits at load (thingino `S59motor`):
`hmaxstep vmaxstep tcu_channels=2 hst1..4=51 57 53 52 vst1..4=63 62 61 59`.
ioctls are plain integers (not `_IOW`):

| cmd | nr | arg |
|---|---|---|
| STOP | 1 | — (decelerates, a few more steps may follow) |
| RESET | 2 | `{u32 x_max, y_max, x_cur, y_cur}` (zeros = sweep/home) |
| MOVE | 3 | `{i32 x, i32 y}` relative, non-blocking, clamped to 0..max |
| GET_STATUS | 4 | `{i32 x, y, status(0 stop/1 run), speed; u32 x_max, y_max}` |
| SPEED | 5 | `int` 1..2000 steps/s (default 900) |
| GOBACK | 6 | — (to centre) |

Pan max 3150, tilt max 1580 on this unit. Position is dead-reckoned (no endstops).
**Exclusive open** (second open = EBUSY): kill `motors-daemon` first.
**Never `rmmod motor` (or run `S59motor stop`) while anything holds `/dev/motor`**:
`motor_fops` lacks `.owner`, so rmmod succeeds and leaves the holder in unkillable D state
until a power cycle. Closing the fd stops the motors.

### IR-cut, IR LED, status LEDs, button
* sysfs GPIO only (`/sys/class/gpio`; 3.10 has no gpiochip cdev).
* IR-cut: H-bridge on GPIO **50 (A)** / **49 (B)**. Day: A=1 B=0; Night: A=0 B=1; hold
  **100 ms** then both 0 (10 ms is unreliable on some T31 units). Latching; never leave powered.
* IR 850 nm illuminator: GPIO **60**, active high.
* Status LEDs: `/sys/class/leds/led_b`, `led_r` (`brightness` 0/1).
* Reset button: `gpio-keys` → `/dev/input/event0`, `KEY_ENTER` (28), GPIO 6 active-low.
  whiteboxd reads it (button.rs): 5 s hold for setup mode, 20 s to factory-reset, with
  sounds from its own speaker. thingino-button is not in the image.
* Speaker amp GPIO 7 belongs to the audio driver (`audio spk_gpio=7`); do not touch.
* Watchdog: `/dev/watchdog` (busybox `watchdog -T 60` holds it today; stop it first).
  MIPS ioctl encoding: `KEEPALIVE = _IOR('W',5,int)`, `SETTIMEOUT = _IOWR('W',6,int)`,
  dir bits at 29 (READ=2, WRITE=4), size at 16.

## Process-level hazards (learned the hard way)

* **Never start a second libimp pipeline while another process holds it or is still tearing it
  down.** The new process's sensor registration gets EBUSY (`Failed to register i2c client gc2053
  at 0x37 (-16)`) and it sticks in D state inside `IMP_ISP_Open` until reboot. SIGKILL of a running
  pipeline releases the hardware asynchronously in the kernel, so "pid gone" is not "hardware free".
  Mitigations in the SDK: `T31Camera::open` refuses if any other process holds `/dev/tx-isp`,
  `isp-m0`, `avpu`, `rmem`, `framechan*` (or `/dev/dsp` for audio); `whiteboxd` holds an `flock`
  re-homed to fd ≥ 1000 so it is released after the hardware fds at exit, and waits for it at start.
* Install SIGTERM/SIGINT handlers after vendor init. With that, `whiteboxd` exits in ~1 s
  (camera teardown ≈ 0.77 s) and leaves every device free.
* Linux 3.10 randomness: `getrandom(2)` is missing. Two vendored crate patches cover it:
  `getrandom` 0.2 (ring/rustls) gains the `/dev/urandom` fallback for `target_env = "uclibc"`, and
  `str0m-rust-crypto` drops dimpl's `rcgen` (aws-lc-rs, which blocks on an entropy count the camera
  never reaches) for a pure-RustCrypto self-signed DTLS cert. getrandom 0.3/0.4 use the custom
  backend in `wb-os`.

## Stock thingino services that own hardware

| Service | Owns | Stop with |
|---|---|---|
| raptor (`rvd rad rsd rwd rod ric rhd`) | ISP/encoder/audio | `/etc/init.d/S31raptor stop` (+ `S32raptor-motion`) |
| `motors-daemon` | `/dev/motor` | `kill` (not `S59motor stop`, see above) |
| busybox `watchdog` | `/dev/watchdog` | `K99watchdog` |

`cargo xtask stop-stock` does the first two. A reboot restores everything.

## Measured performance (whiteboxd)

| Load | CPU (one core) |
|---|---|
| Opus encode, 16 kHz mono, complexity 3 | 8.6% (1.7 ms / 20 ms frame); decode 1% |
| whiteboxd, 1 viewer: 1080p30 H.264 ~2–3 Mbps + Opus, DTLS/SRTP (pure Rust) | 26–33% |
| WebRTC setup (offer → connected, LAN) | ~475 ms |

## Wi-Fi
ATBM6031 on SDIO. Signal −46 dBm here, yet ping RTT rose to 0.4–1.5 s during and after a
1080p WebRTC test (cause not yet determined; power save could not be toggled via
wireless extensions). Measure before assuming uplink headroom.

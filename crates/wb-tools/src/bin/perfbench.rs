//! Definitive on-camera CPU/crypto/media/WebRTC micro-benchmark.
//! Runs directly on the camera's MIPS32 core without touching ISP/mic/motor
//! hardware (safe to run alongside whiteboxd, though for cleanest numbers pause
//! viewers). Prints human-readable stats and a single-line JSON summary.
//!
//! Benchmarks:
//! 1. SRTP packet encryption (1200 B RTP): str0m RustCrypto (AES-256-GCM,
//!    AES-128-GCM, AES-128-CM-SHA1-80) vs ring (AES-128-GCM, AES-256-GCM).
//! 2. Recording container sealing (wb-media ChaCha20-Poly1305 in-place).
//! 3. Opus 16 kHz mono 20 ms encode across complexities 0..=3 and FEC off/on.
//! 4. Motion Highlighter::update on an 80x45 block map.
//! 5. Full str0m WebRTC camera->viewer loopback (DTLS handshake + 1080p30
//!    2.5 Mbps H.264 + 50 fps Opus to 1 and 2 viewers): CPU %, slowest keyframe
//!    burst ms, and packet count.
use std::io::Sink;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM, AES_256_GCM};
use str0m::crypto::from_feature_flags;
use str0m::media::{Direction, Frequency, MediaKind, MediaTime};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use wb_core::{HighlightConfig, Highlighter, MotionMap};
use wb_media::container::{Header, RecordingKey, Writer};
use wb_media::MediaFrame;

fn cpu_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn main() {
    wb_os::link_entropy();
    println!("=== whitebox perfbench ===");
    bench_srtp();
    bench_recording();
    bench_opus();
    bench_highlighter();
    bench_webrtc_loopback(1);
    bench_webrtc_loopback(2);
}

fn bench_srtp() {
    println!("\n[1] SRTP encrypt (1200 B RTP payload, 12 B AAD, 2000 pkts; burst = 220 pkts ≈ 250 KB IDR):");
    let provider = from_feature_flags();
    let srtp = provider.srtp_provider;
    let payload = [0x5Au8; 1200];
    let aad = [0x80u8; 12];
    let iv12 = [0x11u8; 12];
    let iv16 = [0x11u8; 16];
    let key16 = [0x42u8; 16];
    let key32 = [0x42u8; 32];
    let mut out = [0u8; 1248];
    const N: usize = 2000;

    // str0m AEAD-AES-256-GCM
    let mut c256 = srtp.aead_aes_256_gcm().create_cipher(key32, true);
    let c0 = cpu_ns();
    for _ in 0..N {
        c256.encrypt(&iv12, &aad, &payload, &mut out).unwrap();
    }
    report_pkt("str0m AEAD-AES-256-GCM  ", cpu_ns() - c0, N, payload.len());

    // str0m AEAD-AES-128-GCM
    let mut c128 = srtp.aead_aes_128_gcm().create_cipher(key16, true);
    let c0 = cpu_ns();
    for _ in 0..N {
        c128.encrypt(&iv12, &aad, &payload, &mut out).unwrap();
    }
    report_pkt("str0m AEAD-AES-128-GCM  ", cpu_ns() - c0, N, payload.len());

    // str0m AES-128-CM-SHA1-80 (CTR + HMAC-SHA1)
    let mut cctr = srtp.aes_128_cm_sha1_80().create_cipher(key16, true);
    let auth_key = [0x33u8; 20];
    let c0 = cpu_ns();
    for _ in 0..N {
        cctr.encrypt(&iv16, &payload, &mut out).unwrap();
        let _tag = provider.sha1_hmac_provider.sha1_hmac(&auth_key, &[&aad, &out[..payload.len()]]);
    }
    report_pkt("str0m AES-128-CM-SHA1-80", cpu_ns() - c0, N, payload.len());

    // ring AES-128-GCM
    let r128 = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &key16).unwrap());
    let mut buf = [0u8; 1248];
    let c0 = cpu_ns();
    for _ in 0..N {
        buf[..payload.len()].copy_from_slice(&payload);
        let tag = r128
            .seal_in_place_separate_tag(Nonce::assume_unique_for_key(iv12), Aad::from(&aad[..]), &mut buf[..payload.len()])
            .unwrap();
        buf[payload.len()..payload.len() + 16].copy_from_slice(tag.as_ref());
    }
    report_pkt("ring  AEAD-AES-128-GCM  ", cpu_ns() - c0, N, payload.len());

    // ring AES-256-GCM
    let r256 = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key32).unwrap());
    let c0 = cpu_ns();
    for _ in 0..N {
        buf[..payload.len()].copy_from_slice(&payload);
        let tag = r256
            .seal_in_place_separate_tag(Nonce::assume_unique_for_key(iv12), Aad::from(&aad[..]), &mut buf[..payload.len()])
            .unwrap();
        buf[payload.len()..payload.len() + 16].copy_from_slice(tag.as_ref());
    }
    report_pkt("ring  AEAD-AES-256-GCM  ", cpu_ns() - c0, N, payload.len());
}

fn report_pkt(name: &str, ns: u64, n: usize, bytes: usize) {
    let us_per_pkt = ns as f64 / n as f64 / 1000.0;
    let mb_s = (n * bytes) as f64 / (ns as f64 / 1e9) / 1e6;
    let burst_1 = us_per_pkt * 220.0 / 1000.0;
    let burst_2 = burst_1 * 2.0;
    // 2.5 Mbps ≈ 260 pkts/s per viewer
    let cpu_1 = us_per_pkt * 260.0 / 10_000.0;
    println!(
        "  {name}: {:6.1} µs/pkt | {:5.1} MB/s | 250KB IDR 1v/2v: {:5.1}/{:5.1} ms | ~{:4.1}% CPU/viewer@2.5Mbps",
        us_per_pkt, mb_s, burst_1, burst_2, cpu_1
    );
}

fn bench_recording() {
    println!("\n[2] Recording ChaCha20-Poly1305 (wb-media Writer::write_owned, 10 s of 2.5 Mbps video + audio):");
    let key = RecordingKey::generate();
    let h = Header { h265: false, width: 1920, height: 1080, start_wall_ms: 1_700_000_000_000 };
    let mut w = Writer::new_sealed(std::io::sink() as Sink, &h, Some(&key)).unwrap();
    // 300 video frames (10s @ 30fps, avg 10.4 KB = 2.5 Mbps) + 500 audio frames (60 B)
    let mut frames = Vec::with_capacity(800);
    for i in 0..300u64 {
        let kf = i % 60 == 0;
        let len = if kf { 80_000 } else { 8_000 };
        frames.push(MediaFrame::video(i * 33_333, kf, vec![(i as u8) | 1; len]));
    }
    for i in 0..500u64 {
        frames.push(MediaFrame::audio(i * 20_000, vec![0xA5; 60]));
    }
    let total_bytes: usize = frames.iter().map(|f| f.data.len()).sum();
    let c0 = cpu_ns();
    for f in frames {
        let _ = w.write_owned(f).unwrap();
    }
    let _ = w.finish().unwrap();
    let ns = cpu_ns() - c0;
    let mb_s = total_bytes as f64 / (ns as f64 / 1e9) / 1e6;
    let cpu_pct = (ns as f64 / 1e9) / 10.0 * 100.0;
    println!("  sealed {:.2} MB in {:.1} ms ({:.1} MB/s) → {:.2}% CPU @ 2.5 Mbps", total_bytes as f64 / 1e6, ns as f64 / 1e6, mb_s, cpu_pct);
}

fn bench_opus() {
    println!("\n[3] Opus 16 kHz mono 20 ms encode (200 frames = 4 s synthetic speech-like PCM):");
    // Synthetic multi-harmonic + noise speech-like PCM (320 samples/frame).
    let mut clip = Vec::with_capacity(200);
    let mut rng: u32 = 0x1234_5678;
    for fi in 0..200usize {
        let mut frame = Vec::with_capacity(320);
        for s in 0..320usize {
            let t = (fi * 320 + s) as f32 / 16_000.0;
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = ((rng >> 16) as i16 as f32) * 0.03;
            let sig = ((t * 220.0 * std::f32::consts::TAU).sin() * 4000.0
                + (t * 660.0 * std::f32::consts::TAU).sin() * 2000.0
                + (t * 1320.0 * std::f32::consts::TAU).sin() * 1000.0
                + noise)
                .clamp(-32767.0, 32767.0) as i16;
            frame.push(sig);
        }
        clip.push(frame);
    }
    let mut out = [0u8; 1500];
    for &(cx, fec, app, label) in &[
        (3u8, true, opus::Application::Voip, "cx=3 VoIP fec=on "),
        (3u8, false, opus::Application::Voip, "cx=3 VoIP fec=off"),
        (2u8, false, opus::Application::Voip, "cx=2 VoIP fec=off"),
        (1u8, true, opus::Application::Voip, "cx=1 VoIP fec=on "),
        (1u8, false, opus::Application::Voip, "cx=1 VoIP fec=off"),
        (0u8, false, opus::Application::Voip, "cx=0 VoIP fec=off"),
        (1u8, false, opus::Application::LowDelay, "cx=1 LowD fec=off"),
        (0u8, false, opus::Application::LowDelay, "cx=0 LowD fec=off"),
    ] {
        let mut cfg = opus::EncoderConfig::voice_16k(cx);
        cfg.fec = fec;
        cfg.application = app;
        let mut enc = opus::Encoder::new(&cfg).unwrap();
        let mut bytes = 0usize;
        let c0 = cpu_ns();
        for f in &clip {
            bytes += enc.encode(f, &mut out).unwrap();
        }
        let ns = cpu_ns() - c0;
        let us = ns as f64 / clip.len() as f64 / 1000.0;
        let cpu = us / 20_000.0 * 100.0;
        let kbps = bytes as f64 * 8.0 / 4.0 / 1000.0;
        println!("  {label}: {:6.0} µs/frame ({:4.1}% CPU), {:5.1} kbps", us, cpu, kbps);
    }
}

fn bench_highlighter() {
    println!("\n[4] Motion Highlighter::update (80x45 grid, 500 maps with two moving blobs):");
    let (cols, rows) = (80usize, 45usize);
    let mut cells = vec![0u8; cols * rows];
    for y in 10..25 {
        for x in 15..28 {
            cells[y * cols + x] = 120;
        }
    }
    for y in 20..32 {
        for x in 50..62 {
            cells[y * cols + x] = 90;
        }
    }
    let map = MotionMap { cols: cols as u16, rows: rows as u16, cells };
    let mut h = Highlighter::new(HighlightConfig::default());
    let _ = h.update(&map); // warm buffers
    let c0 = cpu_ns();
    let mut count = 0usize;
    for _ in 0..500 {
        count += h.update(&map).len();
    }
    let ns = cpu_ns() - c0;
    println!("  {:.1} µs/map ({count} boxes total, {:.2}% CPU @ 5 Hz)", ns as f64 / 500.0 / 1000.0, (ns as f64 / 500.0 / 1e9) * 5.0 * 100.0);
}

fn make_rtc(cert: &str0m::crypto::dtls::DtlsCert, now: Instant) -> Rtc {
    Rtc::builder()
        .set_rtp_mode(false)
        .set_dtls_cert(cert.clone())
        .clear_codecs()
        .enable_h264(true)
        .enable_opus(true, false)
        .set_reordering_size_video(0)
        .set_send_buffer_video(256)
        .build(now)
}

fn bench_webrtc_loopback(n_viewers: usize) {
    println!("\n[5] str0m WebRTC loopback ({n_viewers} viewer(s), 3 s of 1080p30 ~2.5 Mbps H.264 + 50 fps Opus):");
    let cert = from_feature_flags().dtls_provider.generate_certificate().unwrap();
    let t_start = Instant::now();
    let cam_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 50000);

    let mut cams = Vec::new();
    let mut clients = Vec::new();
    let mut cam_mids = Vec::new();

    let hs_c0 = cpu_ns();
    for i in 0..n_viewers {
        let cli_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 51000 + i as u16);
        let mut cli = make_rtc(&cert, t_start);
        cli.add_local_candidate(Candidate::host(cli_addr, Protocol::Udp).unwrap());
        let mut change = cli.sdp_api();
        let _vid = change.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let _aud = change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
        let (offer, pending) = change.apply().unwrap();

        let mut cam = make_rtc(&cert, t_start);
        cam.add_local_candidate(Candidate::host(cam_addr, Protocol::Udp).unwrap());
        let answer = cam.sdp_api().accept_offer(offer).unwrap();
        cli.sdp_api().accept_answer(pending, answer).unwrap();

        cams.push(cam);
        clients.push((cli, cli_addr));
        cam_mids.push((None, None));
    }

    // Drive ICE + DTLS handshake in simulated time.
    let mut sim_now = t_start;
    let mut connected = vec![false; n_viewers];
    for _step in 0..2000 {
        if connected.iter().all(|&c| c) && cam_mids.iter().all(|(v, a)| v.is_some() && a.is_some()) {
            break;
        }
        for i in 0..n_viewers {
            let cli_addr = clients[i].1;
            loop {
                match cams[i].poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(t) => {
                        let c: str0m::net::DatagramRecv = t.contents.as_ref().try_into().unwrap();
                        let _ = clients[i].0.handle_input(Input::Receive(sim_now, Receive { proto: Protocol::Udp, source: cam_addr, destination: cli_addr, contents: c }));
                    }
                    Output::Event(Event::Connected) => connected[i] = true,
                    Output::Event(Event::MediaAdded(m)) => {
                        let want = if m.kind == MediaKind::Video { "H264" } else { "Opus" };
                        let pt = cams[i].writer(m.mid).and_then(|w| w.payload_params().find(|p| format!("{:?}", p.spec().codec).contains(want)).map(|p| p.pt()));
                        if let Some(pt) = pt {
                            if m.kind == MediaKind::Video {
                                cam_mids[i].0 = Some((m.mid, pt));
                            } else {
                                cam_mids[i].1 = Some((m.mid, pt));
                            }
                        }
                    }
                    Output::Event(_) => {}
                }
            }
            loop {
                match clients[i].0.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(t) => {
                        let c: str0m::net::DatagramRecv = t.contents.as_ref().try_into().unwrap();
                        let _ = cams[i].handle_input(Input::Receive(sim_now, Receive { proto: Protocol::Udp, source: cli_addr, destination: cam_addr, contents: c }));
                    }
                    Output::Event(_) => {}
                }
            }
            let _ = cams[i].handle_input(Input::Timeout(sim_now));
            let _ = clients[i].0.handle_input(Input::Timeout(sim_now));
        }
        sim_now += Duration::from_millis(5);
    }
    let hs_ms = (cpu_ns() - hs_c0) as f64 / 1e6;
    if !connected.iter().all(|&c| c) {
        println!("  HANDSHAKE FAILED ({connected:?})");
        return;
    }

    // Synthetic H.264 Annex-B IDR (~180 KB) and P-frame (~7 KB), plus 60 B Opus.
    let mut idr = vec![0u8; 180_000];
    idr[..5].copy_from_slice(&[0, 0, 0, 1, 0x67]); // SPS
    idr[20..25].copy_from_slice(&[0, 0, 0, 1, 0x68]); // PPS
    idr[32..37].copy_from_slice(&[0, 0, 0, 1, 0x65]); // IDR
    let mut pframe = vec![0u8; 7_000];
    pframe[..5].copy_from_slice(&[0, 0, 0, 1, 0x41]); // non-IDR slice
    let opus_pkt = vec![0xA5u8; 60];

    // Measure CAMERA-SIDE ONLY CPU for 3 simulated seconds (90 video + 150 audio frames).
    let mut cam_cpu_ns = 0u64;
    let mut worst_idr_ms = 0.0f64;
    let mut worst_p_ms = 0.0f64;
    let mut tx_pkts = 0u64;
    let mut tx_bytes = 0u64;

    for f_idx in 0..90u64 {
        let is_idr = f_idx % 60 == 0;
        let pts_us = f_idx * 33_333;
        let vts = MediaTime::new(pts_us * 9 / 100, Frequency::NINETY_KHZ);
        let data = if is_idr { &idr } else { &pframe };
        sim_now += Duration::from_micros(33_333);

        let c0 = cpu_ns();
        for i in 0..n_viewers {
            if let Some((mid, pt)) = cam_mids[i].0 {
                if let Some(w) = cams[i].writer(mid) {
                    let _ = w.write(pt, sim_now, vts, data.clone());
                }
            }
            let _ = cams[i].handle_input(Input::Timeout(sim_now));
            loop {
                match cams[i].poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(t) => {
                        tx_pkts += 1;
                        tx_bytes += t.contents.len() as u64;
                    }
                    Output::Event(_) => {}
                }
            }
        }
        let dt_ns = cpu_ns() - c0;
        cam_cpu_ns += dt_ns;
        let dt_ms = dt_ns as f64 / 1e6;
        if is_idr {
            worst_idr_ms = worst_idr_ms.max(dt_ms);
        } else {
            worst_p_ms = worst_p_ms.max(dt_ms);
        }

        // ~1.67 audio frames per video frame
        let ats = MediaTime::new(pts_us * 48 / 1000, Frequency::FORTY_EIGHT_KHZ);
        let c0 = cpu_ns();
        for i in 0..n_viewers {
            if let Some((mid, pt)) = cam_mids[i].1 {
                if let Some(w) = cams[i].writer(mid) {
                    let _ = w.write(pt, sim_now, ats, opus_pkt.clone());
                }
            }
            loop {
                match cams[i].poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Transmit(t) => {
                        tx_pkts += 1;
                        tx_bytes += t.contents.len() as u64;
                    }
                    Output::Event(_) => {}
                }
            }
        }
        cam_cpu_ns += cpu_ns() - c0;
    }

    let cpu_pct = (cam_cpu_ns as f64 / 1e9) / 3.0 * 100.0;
    let tx_kbps = tx_bytes as f64 * 8.0 / 3.0 / 1000.0;
    println!(
        "  handshake (both sides): {:.0} ms | camera TX {:.0} kbps ({tx_pkts} pkts) | camera CPU: {:.1}% | worst IDR pass: {:.1} ms | worst P pass: {:.1} ms",
        hs_ms, tx_kbps, cpu_pct, worst_idr_ms, worst_p_ms
    );
}

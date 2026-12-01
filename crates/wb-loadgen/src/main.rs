//! wb-loadgen: stress test and benchmark whiteboxd end to end.
//!
//! Headless WebRTC viewers (str0m) connect through the real hub exactly like
//! the iPhone app, as a paired device (sealed signaling, docs/security.md),
//! while the camera's own stats are read over ssh. Each scenario runs in
//! phases; every phase prints a summary and the whole run is saved as JSON in
//! target/bench/.
//!
//!   cargo run -p wb-loadgen --release -- [options] <scenario> [arg]
//!
//! First make wb-loadgen a paired device (its keys: ~/.config/whitebox/loadgen):
//!   pair '<whitebox://pair link>'   from `cargo xtask pair` (becomes the owner)
//!   join '<whitebox://join link>'   from an owner's invite; waits for approval
//!   admin list | invite | approve <request id> [owner] | deny <request id> | revoke <device id>
//!
//! Scenarios:
//!   ramp [secs]       1..cap live viewers, then one more (must be refused: busy)
//!   cap [secs]        one live + one playback viewer fill the cap; one more is refused
//!   control [secs]    one viewer sending get_state every 25 ms: data-channel round trip
//!   playback [secs]   one live + one playback viewer at 1×, 4×, 8× with seeks every 6 s
//!   churn [cycles]    2 parallel viewers connecting, waiting for a frame, leaving
//!   soak [minutes]    alternating: live + seeking playback (5 min), live + churn in the 2nd slot
//!   all               ramp, cap, control, playback, churn (default lengths)
//! Options: --server URL (https://dash.whitebox.sh)  --camera ID (pan)  --ssh USER@HOST (root@192.168.0.162)
//!          --cap N (the camera's WB_MAX_VIEWERS, default 2)
mod camera;
mod device;
mod hub;
mod viewer;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use camera::{CamPhase, Camera};
use device::Device;
use viewer::{Mode, Plan, Report};

struct Ctx {
    device: Device,
    cam: Camera,
    /// The camera's viewer limit (WB_MAX_VIEWERS).
    cap: usize,
}

#[derive(Serialize)]
struct Phase {
    name: String,
    viewers: Vec<Report>,
    camera: CamPhase,
}

fn main() {
    // WB_LOADGEN_LOG=str0m=debug,dimpl=debug prints the WebRTC stack's own log.
    if let Ok(filter) = std::env::var("WB_LOADGEN_LOG") {
        tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::new(filter)).with_writer(std::io::stderr).init();
    }
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut opt = |name: &str, default: &str| -> String {
        match args.iter().position(|a| a == name) {
            Some(i) if i + 1 < args.len() => {
                let v = args.remove(i + 1);
                args.remove(i);
                v
            }
            _ => default.to_string(),
        }
    };
    let ssh = opt("--ssh", "root@192.168.0.162");
    let cap: usize = opt("--cap", "2").parse().unwrap_or(2);
    let scenario = args.first().cloned().unwrap_or_else(|| usage());
    let arg: Option<u64> = args.get(1).and_then(|a| a.parse().ok());

    match scenario.as_str() {
        "pair" | "join" => {
            let link = args.get(1).cloned().unwrap_or_else(|| usage());
            device::pair_or_join(&link, "wb-loadgen").unwrap_or_else(|e| fail(&e));
            return;
        }
        "admin" => return admin(&args[1..]),
        _ => {}
    }
    let device = Device::load().unwrap_or_else(|e| fail(&e));
    println!("device {} → camera '{}' at {}, via {ssh}", device.identity.id(), device.pinned.camera.name, device.pinned.server);
    let ctx = Ctx { device, cap, cam: Camera { ssh, run: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) } };

    let mut phases = Vec::new();
    match scenario.as_str() {
        "ramp" => ramp(&ctx, arg.unwrap_or(45), &mut phases),
        "cap" => cap_scenario(&ctx, arg.unwrap_or(30), &mut phases),
        "control" => control(&ctx, arg.unwrap_or(20), &mut phases),
        "playback" => playback(&ctx, arg.unwrap_or(30), &mut phases),
        "churn" => churn(&ctx, arg.unwrap_or(20), &mut phases),
        "soak" => soak(&ctx, arg.unwrap_or(30), &mut phases),
        "all" => {
            ramp(&ctx, 45, &mut phases);
            cap_scenario(&ctx, 30, &mut phases);
            control(&ctx, 20, &mut phases);
            playback(&ctx, 30, &mut phases);
            churn(&ctx, 20, &mut phases);
        }
        _ => usage(),
    }
    save(&scenario, &phases);
}

/// One device-management command over the control channel; prints the reply.
fn admin(args: &[String]) {
    let msg = match (args.first().map(String::as_str), args.get(1)) {
        (Some("list"), _) => wb_proto::ControlMsg::ListDevices,
        (Some("invite"), _) => wb_proto::ControlMsg::CreateInvite,
        (Some("approve"), Some(id)) => wb_proto::ControlMsg::ApproveJoin { request_id: id.clone(), owner: args.get(2).is_some_and(|a| a == "owner") },
        (Some("deny"), Some(id)) => wb_proto::ControlMsg::DenyJoin { request_id: id.clone() },
        (Some("revoke"), Some(id)) => wb_proto::ControlMsg::RevokeDevice { device_id: id.clone() },
        _ => usage(),
    };
    let device = Device::load().unwrap_or_else(|e| fail(&e));
    let invite = matches!(msg, wb_proto::ControlMsg::CreateInvite);
    let plan = Plan { admin: Some(msg), ..live(10) };
    let r = viewer::run(&device, "admin", &plan, &Arc::new(AtomicBool::new(false)));
    if let Some(e) = r.error {
        fail(&e);
    }
    if invite {
        let c = &device.pinned.camera;
        println!(
            "join link: whitebox://join?v=2&hub={}&cam={}&name={}&sig={}&kem={}&s=<secret above>&by=wb-loadgen",
            device.pinned.server, c.hub_id, c.name, c.sig_pub, c.kem_pub
        );
    }
}

fn usage() -> ! {
    eprintln!("usage: wb-loadgen [--ssh USER@HOST] [--cap N] <ramp|cap|control|playback|churn|soak|all> [arg]\n       wb-loadgen pair|join '<link>'\n       wb-loadgen admin list|invite|approve <id> [owner]|deny <id>|revoke <device id>");
    std::process::exit(2)
}

fn fail(e: &str) -> ! {
    eprintln!("wb-loadgen: {e}");
    std::process::exit(1)
}

fn live(secs: u64) -> Plan {
    Plan {
        mode: Mode::Live,
        duration: Duration::from_secs(secs),
        ping_every: Some(Duration::from_secs(1)),
        leave_after_first_frame: false,
        connect_timeout: Duration::from_secs(15),
        admin: None,
    }
}

/// Run viewers in parallel (started `stagger` apart), wrapped in a camera phase.
fn phase(ctx: &Ctx, name: &str, plans: Vec<(String, Plan, Duration)>) -> Phase {
    println!("\n── {name} ──");
    let mark = ctx.cam.mark(name);
    let stop = Arc::new(AtomicBool::new(false));
    let reports = thread::scope(|s| {
        let handles: Vec<_> = plans
            .into_iter()
            .map(|(vname, plan, delay)| {
                let stop = stop.clone();
                s.spawn(move || {
                    thread::sleep(delay);
                    viewer::run(&ctx.device, &vname, &plan, &stop)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("viewer thread")).collect::<Vec<_>>()
    });
    // Let the camera log one more stats line covering the end of the phase.
    thread::sleep(Duration::from_secs(11));
    let cam = ctx.cam.collect(name, mark);
    print_phase(&reports, &cam);
    Phase { name: name.into(), viewers: reports, camera: cam }
}

fn ramp(ctx: &Ctx, secs: u64, out: &mut Vec<Phase>) {
    for n in 1..=ctx.cap {
        let plans = (1..=n).map(|i| (format!("live{i}"), live(secs), Duration::from_millis(300 * i as u64))).collect();
        out.push(phase(ctx, &format!("ramp-{n}-viewers"), plans));
    }
    // Over the cap: one more arrives while the cap is full: it must be refused
    // (busy) and nobody already watching may be dropped.
    let mut plans: Vec<_> = (1..=ctx.cap).map(|i| (format!("live{i}"), live(secs), Duration::from_millis(300 * i as u64))).collect();
    plans.push((format!("late{}", ctx.cap + 1), live(secs / 2), Duration::from_secs(secs / 3)));
    out.push(phase(ctx, &format!("ramp-{}-over-cap", ctx.cap + 1), plans));
}

/// The cap counts every viewer, playback included: one live + one playback fill
/// a cap of 2, a third is refused, and the playback viewer gets no live stream.
fn cap_scenario(ctx: &Ctx, secs: u64, out: &mut Vec<Phase>) {
    let pb = Plan { mode: Mode::Playback { speed: 1.0, seek_every: None }, ..live(secs) };
    let mut plans = vec![("live".to_string(), live(secs), Duration::ZERO), ("play".to_string(), pb, Duration::from_millis(300))];
    for i in plans.len()..ctx.cap {
        plans.push((format!("live{}", i + 1), live(secs), Duration::from_millis(600)));
    }
    plans.push(("late".into(), live(secs / 2), Duration::from_secs(secs / 3)));
    out.push(phase(ctx, "cap-live+playback", plans));
}

fn control(ctx: &Ctx, secs: u64, out: &mut Vec<Phase>) {
    let plan = Plan { ping_every: Some(Duration::from_millis(25)), ..live(secs) };
    out.push(phase(ctx, "control-rtt", vec![("ctl".into(), plan, Duration::ZERO)]));
}

fn playback(ctx: &Ctx, secs: u64, out: &mut Vec<Phase>) {
    for speed in [1.0f32, 4.0, 8.0] {
        let pb = Plan { mode: Mode::Playback { speed, seek_every: Some(Duration::from_secs(6)) }, ..live(secs) };
        out.push(phase(
            ctx,
            &format!("playback-{speed}x"),
            vec![("live".into(), live(secs), Duration::ZERO), ("play".into(), pb, Duration::from_millis(300))],
        ));
    }
}

fn churn_plan() -> Plan {
    Plan { leave_after_first_frame: true, ping_every: None, ..live(0) }
}

fn churn(ctx: &Ctx, cycles: u64, out: &mut Vec<Phase>) {
    println!("\n── churn ({cycles} cycles × 2 parallel) ──");
    let name = "churn";
    let mark = ctx.cam.mark(name);
    let stop = Arc::new(AtomicBool::new(false));
    let reports: Vec<Report> = thread::scope(|s| {
        let hs: Vec<_> = (0..2)
            .map(|w| {
                let stop = stop.clone();
                s.spawn(move || {
                    (0..cycles)
                        .map(|c| {
                            let r = viewer::run(&ctx.device, &format!("churn{w}.{c}"), &churn_plan(), &stop);
                            thread::sleep(Duration::from_millis(200));
                            r
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().expect("churn thread")).collect()
    });
    thread::sleep(Duration::from_secs(11));
    let cam = ctx.cam.collect(name, mark);
    let ok = reports.iter().filter(|r| r.error.is_none() && r.first_frame_ms.is_some()).count();
    let mut ttff: Vec<f64> = reports.iter().filter_map(|r| r.first_frame_ms).collect();
    println!("sessions {} ok {} failed {} | time to first frame ms {}", reports.len(), ok, reports.len() - ok, pct(&mut ttff));
    for r in reports.iter().filter(|r| r.error.is_some()).take(5) {
        println!("  {}: {}", r.name, r.error.as_deref().unwrap_or_default());
    }
    println!("{}", cam.summary());
    for p in &cam.problems {
        println!("  ! {p}");
    }
    out.push(Phase { name: name.into(), viewers: reports, camera: cam });
}

fn soak(ctx: &Ctx, minutes: u64, out: &mut Vec<Phase>) {
    let started = Instant::now();
    let mut n = 0;
    while started.elapsed() < Duration::from_secs(minutes * 60) {
        n += 1;
        // Both slots busy: one live, one seeking playback.
        let secs = 300;
        let pb = Plan { mode: Mode::Playback { speed: 1.0, seek_every: Some(Duration::from_secs(20)) }, ..live(secs) };
        out.push(phase(
            ctx,
            &format!("soak-{n}-live+playback"),
            vec![("live".to_string(), live(secs), Duration::ZERO), ("play".to_string(), pb, Duration::from_millis(300))],
        ));
        // One steady viewer; the second slot churns (connect, first frame, leave).
        let mut plans = vec![("live".to_string(), live(120), Duration::ZERO)];
        for c in 0..10u64 {
            plans.push((format!("churn{c}"), churn_plan(), Duration::from_secs(5 + c * 11)));
        }
        out.push(phase(ctx, &format!("soak-{n}-live+churn"), plans));
    }
    let rss: Vec<String> = out.iter().filter_map(|p| p.camera.rss_kb_after).map(|v| v.to_string()).collect();
    println!("\nsoak: rss after each phase (kB): {}", rss.join(" → "));
}

/// "p50/p95/max" of a sample.
fn pct(v: &mut [f64]) -> String {
    if v.is_empty() {
        return "-".into();
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    format!("{:.0}/{:.0}/{:.0}", at(0.5), at(0.95), v[v.len() - 1])
}

fn print_phase(reports: &[Report], cam: &CamPhase) {
    for r in reports {
        if let Some(e) = &r.error {
            println!("  {:<7} ERROR {e}", r.name);
            continue;
        }
        let mut rtt = r.rtt_ms.clone();
        let mut seek = r.seek_ms.clone();
        let speed = if r.playback_speed.is_empty() {
            String::new()
        } else {
            format!(" | speed {}", r.playback_speed.iter().map(|s| format!("{s:.2}")).collect::<Vec<_>>().join(","))
        };
        println!(
            "  {:<7} answer {:.0} ms, connect {:.0} ms, first frame {:.0} ms | live {:.1} fps {:.0} kbps gap≤{:.0} ms, audio {:.0}/s | rec {:.1} fps {:.0} kbps{speed}{} | rtt p50/p95/max {} | loss {:.1}% nack {} pli {}{}{}",
            r.name,
            r.answer_ms.unwrap_or(f64::NAN),
            r.connect_ms.unwrap_or(f64::NAN),
            r.first_frame_ms.unwrap_or(f64::NAN),
            r.live_video.fps,
            r.live_video.kbps,
            r.live_video.max_gap_ms,
            r.live_audio.fps,
            r.rec_video.fps,
            r.rec_video.kbps,
            if seek.is_empty() { String::new() } else { format!(" | seek p50/p95/max {} ms", pct(&mut seek)) },
            pct(&mut rtt),
            r.max_loss * 100.0,
            r.nacks,
            r.plis,
            if r.dropped_by_camera { " | DROPPED by camera" } else { "" },
            if r.control_errors.is_empty() { String::new() } else { format!(" | control errors: {}", r.control_errors.join("; ")) },
        );
    }
    println!("  {}", cam.summary());
    for p in &cam.problems {
        println!("  ! {p}");
    }
}

fn save(scenario: &str, phases: &[Phase]) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/bench");
    let _ = std::fs::create_dir_all(&dir);
    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let path = dir.join(format!("loadgen-{scenario}-{ts}.json"));
    match serde_json::to_vec_pretty(phases).map(|b| std::fs::write(&path, b)) {
        Ok(Ok(())) => println!("\nsaved {}", path.display()),
        _ => eprintln!("could not save {}", path.display()),
    }
}

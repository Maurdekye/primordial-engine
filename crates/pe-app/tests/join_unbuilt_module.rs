//! A joiner and a module it never built (M2 F5; @fable-reviewer's owed row, api-eng/f5-live-plan.md section 6), as a
//! three-process test. A opens and C joins. B then joins by A's address, and right after B's `Admit` (B's console says
//! it was admitted) C commits a script, the blinking lamp, and attaches it. A sent B the world's scripts before B's
//! `JoinReady`, when this one didn't exist, and A holds its own script commits while a join it admitted is in flight;
//! C's aren't held. So the commit can land below the frame of the image B imports (at least a second past its
//! `Admit`), and the image then names a module B never built. B's build service sees it only in its imported world.
//!
//! What it shows: whether B's build service builds and loads the module from the imported world's source archive, and
//! whether B's replica then runs the script in step with the others. B and C read the Lamp's `Light.intensity` at final
//! frames; they must agree at every frame both read, each must see it on and off, and B must end with no script that
//! doesn't run there. The row prints the frames that place the commit against B's `Admit`, so a run whose commit missed
//! the window says so.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::*;
use serde_json::{Value, json};

/// The recorded lamp (pe-logic `tests/scripts/lamp-m1`), fixed as tests/light_blink.rs fixes it.
const RECORDED: &str = include_str!("../../pe-logic/tests/scripts/lamp-m1/src/lib.rs");
/// Final frames each agent reads before it reports.
const SAMPLES: usize = 40;

fn fixed() -> String {
    assert!(RECORDED.contains("components: [Blink]"), "the recorded lamp moved");
    RECORDED.replace("components: [Blink]", "components: [Blink, Light]")
}

/// Release only, as tests/light_blink.rs: a debug pe-app can't keep M1's world in real time.
/// `cargo test --release -p pe-app --test join_unbuilt_module`.
#[test]
#[cfg_attr(debug_assertions, ignore = "release only: a debug pe-app can't keep M1's world in real time")]
fn a_module_committed_below_the_joiner_s_image_runs_on_the_joiner_too() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("f5-unbuilt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the test's folder");
    let until = Instant::now() + LIMIT;

    let at = free_address();
    let (mut a, mut a_in, a_out) =
        start(&dir, "a", "unbuilt_agent", "idle", &["--open", "--arm-kick", "--listen", &at]);
    line_with(&a_out, ": open, this machine ", until, &dir);
    // C attaches a script to the Lamp, which came with the domain.
    strangers_are_admins(&mut a_in, &a_out, until, &dir);
    let (mut c, _c_in, _c_out) = start(&dir, "c", "unbuilt_agent", "author", &["--join", &at]);
    line_with(&a_out, " joined the session.", until, &dir);
    publish(&dir, "c-joined", "");
    // C's build of the lamp is cached before B dials, so its commit goes out within the window.
    wait_file(&dir, "c-ready", until);
    let (mut b, _b_in, b_out) = start(&dir, "b", "unbuilt_agent", "observer", &["--join", &at]);
    let admitted = line_containing(&b_out, ": admitted at frame ", until, &dir);
    publish(&dir, "admitted", &admitted);
    line_with(&a_out, " joined the session.", until, &dir);

    let author = result(&dir, "author", &mut [&mut a, &mut b, &mut c], until);
    let observer = result(&dir, "observer", &mut [&mut a, &mut b, &mut c], until);
    println!("B: {admitted}\nC's commit: {}\nC's attach: {}", author["commit"], author["bind"]);
    // The case this row is for: C's commit below B's image, whose frame is at least a second (60 frames) past B's
    // `Admit` (pe-app image.rs, fix (a)). A run whose commit came later tests nothing new, so it fails as such.
    let admit: u64 = (admitted.split(": admitted at frame ").nth(1))
        .and_then(|r| r.split(',').next())
        .and_then(|f| f.trim().parse().ok())
        .unwrap_or_else(|| panic!("no Admit frame in {admitted:?}"));
    let committed = author["commit"]["frame"].as_u64().unwrap_or_else(|| panic!("no commit frame: {author}"));
    assert!(
        committed < admit + 60,
        "C's commit at frame {committed} missed the window below B's image (B admitted at {admit}): run it again"
    );
    let samples = |v: &Value| -> Vec<(u64, f64)> {
        (v["samples"].as_array().into_iter().flatten())
            .map(|s| (s[0].as_u64().expect("a frame"), s[1].as_f64().expect("an intensity")))
            .collect()
    };
    let (sc, sb) = (samples(&author), samples(&observer));
    let at: BTreeMap<u64, f64> = sc.iter().copied().collect();
    for &(f, i) in &sb {
        if let Some(&j) = at.get(&f) {
            assert_eq!(i, j, "B and C differ at frame {f}: {author} {observer}");
        }
    }
    for (who, s) in [("C", &sc), ("B", &sb)] {
        for want in [0.0, 1.0] {
            assert!(s.iter().any(|&(_, i)| i == want), "{who} never read intensity {want}: {s:?}");
        }
    }
    let lines: Vec<String> = b_out.try_iter().collect();
    let runs = lines.iter().any(|l| l.contains("scripts: script ") && l.contains(" runs on this machine"));
    assert!(runs, "B's console never said the script runs\n{}", logs(&dir));
    for l in lines.iter().filter(|l| {
        l.contains("doesn't run on this machine")
            || l.contains("faulted at frame")
            || l.contains("waits for its module")
            || l.contains("replica: final reads")
    }) {
        println!("B said: {l}");
    }
    // While B lacks the lamp's module past its activation its final reads are held, and the hold ends once the module
    // is in and its re-step lands (@vdw-physics' first_unvouched; pe-app's FaultWorld forwarding the activations).
    // The hold is the module's: from its activation, or from the frame after it, the first that runs it (@design-reviewer).
    // One of another cause lies near B's present, seconds further on.
    let frame_after = |l: &str, text: &str| -> Option<u64> {
        let rest = l.split(text).nth(1)?;
        rest.chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()
    };
    let waited = (lines.iter().filter(|l| l.contains("waits for its module here")))
        .find_map(|l| frame_after(l, "active from frame "));
    if let Some(active) = waited {
        let held = lines
            .iter()
            .position(|l| frame_after(l, "replica: final reads held below frame ").is_some_and(|f| f <= active + 1));
        let ended =
            held.is_some_and(|at| lines[at..].iter().any(|l| l.contains("replica: final reads no longer held")));
        assert!(
            ended,
            "B lacked the module from frame {active}, but its final reads weren't held from there and released\n{}",
            logs(&dir)
        );
    } else {
        println!("B held the module by its activation: no hold to see in this run");
    }
}

/// (@engine-architect's condition on the activations' forward) The same commit, but B can't build: its build service's
/// folder can't be made, so its builds fail and the lamp's module never comes. A module that
/// won't come is a divergence, not a stall (the user's rule: a build failure is a divergence): past `T_module` (about
/// 23 s for the lamp) B signs its own roots again, its pairs with A and C go out of sync, and its player is told so.
/// B never stays at "catching up".
#[test]
#[cfg_attr(debug_assertions, ignore = "release only: a debug pe-app can't keep M1's world in real time")]
fn a_joiner_that_can_t_build_the_module_ends_out_of_sync_not_catching_up() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("f5-nobuild-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the test's folder");
    let until = Instant::now() + LIMIT;

    let at = free_address();
    let (mut a, mut a_in, a_out) =
        start(&dir, "a", "unbuilt_agent", "idle", &["--open", "--arm-kick", "--listen", &at]);
    line_with(&a_out, ": open, this machine ", until, &dir);
    // C attaches a script to the Lamp, which came with the domain.
    strangers_are_admins(&mut a_in, &a_out, until, &dir);
    let (mut c, _c_in, _c_out) = start(&dir, "c", "unbuilt_agent", "author", &["--join", &at]);
    line_with(&a_out, " joined the session.", until, &dir);
    publish(&dir, "c-joined", "");
    wait_file(&dir, "c-ready", until);
    // B's build service can't make its folder (a file stands where it goes, beside B's identity), so B's builds fail
    // here while its build identity stays the session's: a toolchain missing would refuse B's join as another build.
    std::fs::write(dir.join("b.seed.b"), b"not a folder").expect("the blocking file");
    let (mut b, _b_in, b_out) = start(&dir, "b", "unbuilt_agent", "parted", &["--join", &at]);
    let admitted = line_containing(&b_out, ": admitted at frame ", until, &dir);
    publish(&dir, "admitted", &admitted);
    line_with(&a_out, " joined the session.", until, &dir);

    let parted = result(&dir, "parted", &mut [&mut a, &mut b, &mut c], until);
    println!("B: {admitted}\nB's session at the end: {}", parted["session"]);
    let lines: Vec<String> = b_out.try_iter().collect();
    for l in lines.iter().filter(|l| l.contains("out of sync") || l.contains("Out of sync") || l.contains("scripts")) {
        println!("B said: {l}");
    }
    assert!(
        lines.iter().any(|l| l.contains("Out of sync with")),
        "B's player was never told its world parts from the others'\n{}",
        logs(&dir)
    );
}

/// The agents (module docs). Run on its own, without `PE_DEMO_ROLE`, it does nothing.
#[test]
fn unbuilt_agent() {
    let Some(role) = std::env::var_os("PE_DEMO_ROLE") else { return };
    let role = role.to_string_lossy().into_owned();
    let dir = PathBuf::from(std::env::var_os("PE_DEMO_DIR").expect("PE_DEMO_DIR"));
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
        rt.block_on(async {
            match role.as_str() {
                "idle" => json!({}),
                "author" => author(&dir).await,
                "observer" => observer().await,
                "parted" => parted().await,
                r => panic!("no role {r}"),
            }
        })
    }));
    match run {
        Ok(v) => publish(&dir, &format!("{role}.json"), &v.to_string()),
        Err(e) => {
            let msg = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()));
            publish(&dir, &format!("{role}.err"), &msg.unwrap_or_default());
            panic!("the {role} agent failed");
        }
    }
}

/// C: the lamp built ahead (`code_check`), then committed the moment B is admitted, and attached with a Light and a
/// Blink; then C's final readings of the Lamp's intensity.
async fn author(dir: &Path) -> Value {
    let c = connect().await;
    let lamp = lamp_id(&c).await;
    wait_file_async(dir, "c-joined").await;
    let check = match call(&c, "code_check", json!({"source": fixed()})).await {
        Ok(v) | Err(v) => v,
    };
    assert_eq!(check["ok"], true, "the lamp doesn't build: {check}");
    publish(dir, "c-ready", "");
    wait_file_async(dir, "admitted").await;
    let cursor = now(&c).await;
    let commit =
        apply(&c, json!({"label": "f5: the lamp", "ops": [{"op": "code", "id": "$lamp", "source": fixed()}]})).await;
    let script =
        commit["scripts"]["$lamp"]["id"].as_str().unwrap_or_else(|| panic!("no script id: {commit}")).to_string();
    let activated_at = activated(&c, cursor, &change(&commit)).await;
    let cursor = now(&c).await;
    let bind = apply(
        &c,
        json!({"label": "f5: the lamp blinks", "wait": "settled", "ops": [
            {"op": "attach", "script": script, "to": [lamp], "mode": "linked"},
            {"op": "add", "id": lamp, "component": "Light", "replace": true,
             "fields": {"kind": 0, "intensity": 1, "range": 3, "color": {"linear": [1, 0.8, 0.6]},
                        "inner_angle": 0, "outer_angle": 0}},
            {"op": "add", "id": lamp, "component": "Blink", "fields": {"period": 1, "phase": 0}},
        ]}),
    )
    .await;
    if bind["status"] != "settled" && !settled(&c, cursor, &change(&bind)).await {
        let session = call(&c, "session_info", json!({})).await;
        panic!("the attach never became final: {bind}\nsession: {session:?}");
    }
    let samples = read_light(&c, &lamp).await;
    json!({"lamp": lamp, "commit": commit, "activated": activated_at, "bind": bind, "samples": samples})
}

/// B: once all three are here and the Lamp blinks, its own final readings, and that no script fails to run here.
async fn observer() -> Value {
    let c = connect().await;
    let lamp = lamp_id(&c).await;
    let until = Instant::now() + Duration::from_secs(90);
    loop {
        let s = call(&c, "session_info", json!({})).await.expect("session_info");
        let here = s["members"].as_array().map_or(0, |m| m.iter().filter(|m| m["here"] == true).count());
        if here == 3 {
            break;
        }
        assert!(Instant::now() < until, "all three here: {s}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let samples = read_light(&c, &lamp).await;
    let session = call(&c, "session_info", json!({})).await.expect("session_info");
    assert!(session.get("scripts_not_running").is_none(), "B ends with a script not running: {session}");
    json!({"lamp": lamp, "samples": samples, "session": session})
}

/// B without a build service: once all three are here, until its pairs with the two others read desynced (its own
/// view, session_info's `members[].sync`), and that no member stays catching up. Its session then.
async fn parted() -> Value {
    let c = connect().await;
    let until = Instant::now() + Duration::from_secs(120);
    loop {
        let s = call(&c, "session_info", json!({})).await.expect("session_info");
        let members = s["members"].as_array().cloned().unwrap_or_default();
        let here = members.iter().filter(|m| m["here"] == true).count();
        let desynced = members.iter().filter(|m| m["sync"]["state"] == "desynced").count();
        if here == 3 && desynced == 2 {
            return json!({"session": s});
        }
        assert!(Instant::now() < until, "B's pairs never went out of sync with both others: {s}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The Lamp's `Light.intensity` at distinct final frames from two frames after the first that shows its `Blink`, until
/// [`SAMPLES`] are read with both values among them (tests/light_blink.rs). A script not running there is waited out
/// here, not failed at once: on B it may not run until B's build service loads its module.
async fn read_light(c: &Client, lamp: &str) -> Vec<(u64, f64)> {
    let until = Instant::now() + Duration::from_secs(240);
    let mut out: Vec<(u64, f64)> = Vec::new();
    let mut blink_from = None;
    // pe-api's final reads never go back (@engine-architect): each read's final frame at or past the last one.
    let mut last_final = 0;
    let mut said = Instant::now();
    loop {
        if said.elapsed() > Duration::from_secs(5) {
            progress(c, "light").await;
            said = Instant::now();
        }
        let q =
            match call(c, "world_query", json!({"where": {"id": lamp}, "fields": ["Light", "Blink"], "at": "settled"}))
                .await
            {
                Ok(q) | Err(q) => q,
            };
        let o = &q["objects"][0];
        if let Some(f) = q["frame"].as_u64() {
            assert!(f >= last_final, "a final read went back from frame {last_final} to {f}: {q}");
            last_final = f;
        }
        let running = o.get("scripts_not_running").is_none();
        if let (true, Some(f), Some(i), true) = (
            running,
            q["frame"].as_u64(),
            o["components"]["Light"]["intensity"].as_f64(),
            o["components"].get("Blink").is_some(),
        ) {
            let from = *blink_from.get_or_insert(f + 2);
            if f >= from && out.last().is_none_or(|&(g, _)| g != f) {
                out.push((f, i));
            }
        }
        let both = out.iter().any(|s| s.1 == 0.0) && out.iter().any(|s| s.1 == 1.0);
        if out.len() >= SAMPLES && both {
            return out;
        }
        assert!(Instant::now() < until, "the Lamp never blinked here; read {out:?}; last {q}");
        tokio::time::sleep(Duration::from_millis(37)).await;
    }
}

fn wait_file(dir: &Path, name: &str, until: Instant) {
    while !dir.join(name).exists() {
        assert!(Instant::now() < until, "no {name} in time\n{}", logs(dir));
        std::thread::sleep(Duration::from_millis(100));
    }
}

async fn wait_file_async(dir: &Path, name: &str) {
    let until = Instant::now() + LIMIT;
    while !dir.join(name).exists() {
        assert!(Instant::now() < until, "no {name} in time");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The first output line holding `text`, whole.
fn line_containing(rx: &std::sync::mpsc::Receiver<String>, text: &str, until: Instant, dir: &Path) -> String {
    loop {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(l) if l.contains(text) => return l,
            Ok(l) if l.contains("couldn't join") => panic!("the join failed: {l}\n{}", logs(dir)),
            Ok(_) => {}
            Err(e) => panic!("no line with {text:?} ({e})\n{}", logs(dir)),
        }
    }
}

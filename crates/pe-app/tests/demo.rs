//! M1's demo as the two-process acceptance test (app.md 6). A opens the ball pit headless and alone at a loopback
//! address; B joins by that address at the cut that admits it (app.md 4, "Joining from a cut"; "Join by address", the
//! only way in). Once A's console says B joined, an agent
//! on A commits a lamp script through MCP, binds it to the preset's Lamp with the script's `Blink`
//! and `Glow`, then commits a second version that glows blue instead of warm white, one brighter at each step. B's own
//! agent watches the Lamp through B's MCP and reads the frames around the change. `F` is the activation frame A's
//! `mine` reports, which every machine takes from final frames. The new code runs from `F + 1` (S6's
//! `ActivationNote::Activated`; logic.md 6.2 step 3), and a snapshot at frame f is the state before f is stepped
//! (app.md 3.1), so `F + 1` still shows warm white and `F + 2` is the first state the new code wrote, at brightness 2.
//! A machine that steps several frames at once shows an agent only the last of them (api.md 9.1), so `F + 1` or `F + 2`
//! may never have been shown. That is why the blue lamp counts: any blue frame says when the new code began. Last, A
//! replays its session from frame 0 (`--check-replay`, the console's `replay`; the plan's "the live run equals the
//! replay"), and the root at every signature frame A signed must be the signed one. The test drives pe-app through its
//! command line, its console and MCP only.
//!
//! Each agent is this test binary again: pe-app's `--agent` runs it with `demo_agent` as the one test, and with
//! `PE_DEMO_ROLE` (`author` on A, `observer` on B) and `PE_DEMO_DIR` passed through pe-app's environment. It writes
//! `<role>.json`, or `<role>.err` if it failed, in that folder, where the harness reads it. The folder keeps both
//! machines' output (`a.out.log`, `a.err.log`, and B's).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};

/// pe-logic's lamp; its "on" colour is the first version's.
const LAMP: &str = include_str!("../../pe-logic/tests/scripts/lamp/src/lib.rs");
const WARM: &str = "Glow { r: 1.0, g: 0.8, b: 0.6, intensity: 1.0 }";
/// The second version's "on" colour: one brighter at each step, from the first version's 1.
const BLUE: &str = "Glow { r: 0.2, g: 0.4, b: 1.0, intensity: me.glow.intensity + 1.0 }";
const WARM_RGBA: [f64; 4] = [1.0, 0.8, 0.6, 1.0];
/// Each pe-app's `--seconds`: a run that fails ends on its own by then, with its stats in its log.
const RUN_S: u64 = 150;
/// The whole demo's limit, from A's start.
const LIMIT: Duration = Duration::from_secs(RUN_S + 20);

type Client = RunningService<RoleClient, ()>;

/// Release only: a debug pe-app can't step M1's 500 balls in real time on a loaded machine, and pe-api refuses
/// edits (`not_ready`) while its replica is behind the present. `cargo test --release -p pe-app --test demo`.
#[test]
#[cfg_attr(debug_assertions, ignore = "release only: a debug pe-app can't keep M1's world in real time")]
fn an_agent_on_a_edits_the_lamp_and_b_sees_it_at_the_agreed_frame() {
    assert!(LAMP.contains(WARM), "the lamp's colour moved");
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("m1-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the demo's folder");
    let until = Instant::now() + LIMIT;

    let at = free_address();
    let (mut a, mut a_in, a_out) = start(&dir, "a", "author", &["--open", "--check-replay", "--listen", &at]);
    line_with(&a_out, ": open, this machine ", until, &dir);
    // B joins by A's address alone (the user's ruling, 11-29: no invites), as a guest, who only watches here. A's console
    // names the join as it starts.
    let (mut b, _b_in, _b_out) = start(&dir, "b", "observer", &["--join", &at]);
    line_with(&a_out, " is joining by your address…", until, &dir);
    // A's agent commits a script only once the join has ended (app.md 4, "A world with scripts: an M1 limit"): a
    // commit before the `Admit` fails the join, and one stamped between it and E leaves E's state holding a version
    // whose archive B's import doesn't carry. A's console says B joined at the new epoch's first final cut, after E.
    line_with(&a_out, " joined the session.", until, &dir);
    publish(&dir, "joined", "");

    let author = result(&dir, "author", &mut [&mut a, &mut b], until);
    let observer = result(&dir, "observer", &mut [&mut a, &mut b], until);
    let f2 = author["f2"].as_u64().unwrap_or_else(|| panic!("A's activation frame: {author}"));
    // The new code runs from F + 1 (logic.md 6.2 step 3), and a snapshot at frame f is the state before f is stepped
    // (app.md 3.1): F + 1 is the last warm state, and F + 2 the first one the new code wrote. Whichever frames B could
    // read, each shows just that.
    let seen = observer["seen"].as_array().unwrap_or_else(|| panic!("what B saw: {observer}"));
    for s in seen {
        let (f, g) = s[0].as_u64().zip(rgba(&s[1])).unwrap_or_else(|| panic!("{s}: {observer}"));
        assert!(
            is(g, glow_at(f, f2)),
            "B's Lamp at {f}, with F = {f2}: {g:?}, not {:?}: {author} {observer}",
            glow_at(f, f2)
        );
    }
    println!("B's Lamp around F = {f2}: {observer}");
    // The plan's "the live run equals the replay" (pe-app's `replay`): A replays its session from frame 0, B's join and
    // both versions of the lamp included, and the root at every signature frame A signed is the signed one.
    writeln!(a_in, "replay").and_then(|()| a_in.flush()).expect("A reads `replay`");
    println!("{}", replay_verdict(&a_out, until, &dir));
}

/// Waits for A's replay verdict (pe-app's `replay`), failing at once on a replay that differs or couldn't run.
fn replay_verdict(rx: &mpsc::Receiver<String>, until: Instant, dir: &Path) -> String {
    loop {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(l) if l.contains("replay: the live run equals the replay") => return l,
            Ok(l) if l.contains("replay: DIFFERS") || l.contains("replay: couldn't") => {
                panic!("A's replay: {l}\n{}", logs(dir))
            }
            Ok(_) => {}
            Err(e) => panic!("no replay verdict from A ({e})\n{}", logs(dir)),
        }
    }
}

/// The agents (module docs). Run on its own, without `PE_DEMO_ROLE`, it does nothing.
#[test]
fn demo_agent() {
    let Some(role) = std::env::var_os("PE_DEMO_ROLE") else { return };
    let role = role.to_string_lossy().into_owned();
    let dir = PathBuf::from(std::env::var_os("PE_DEMO_DIR").expect("PE_DEMO_DIR"));
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("a runtime");
        rt.block_on(async {
            match role.as_str() {
                "author" => author(&dir).await,
                "observer" => observer().await,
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

/// Writes `name` in `dir` whole or not at all: the harness polls for it, and must never read it half-written.
fn publish(dir: &Path, name: &str, text: &str) {
    let tmp = dir.join(format!("{name}.tmp"));
    std::fs::write(&tmp, text).expect("the agent's report");
    std::fs::rename(&tmp, dir.join(name)).expect("the agent's report, in place");
}

/// A, once B joined: commits the lamp, binds it to the Lamp, waits for the warm glow, commits the blue lamp and
/// reports the second version's activation frame, then checks A's final state glows blue after it.
async fn author(dir: &Path) -> Value {
    let c = connect().await;
    let lamp = lamp_id(&c).await;
    joined(dir).await;
    let cursor = now(&c).await;
    let o =
        apply(&c, json!({"label": "demo: the lamp script", "ops": [{"op": "code", "id": "$lamp", "source": LAMP}]}))
            .await;
    let script = o["scripts"]["$lamp"]["id"].as_str().unwrap_or_else(|| panic!("no script id: {o}")).to_string();
    let f1 = activated(&c, cursor, &change(&o)).await;
    // Bound to the Lamp, with the script's components: a period long enough that the Lamp stays on.
    let cursor = now(&c).await;
    let bind = apply(
        &c,
        json!({"label": "demo: the lamp glows", "wait": "settled", "ops": [
            {"op": "attach", "script": script, "to": [lamp], "mode": "linked"},
            {"op": "add", "id": lamp, "component": format!("Blink@{script}"),
             "fields": {"period": 1.0e6, "phase": 0.0, "near": 0.0}},
            {"op": "add", "id": lamp, "component": format!("Glow@{script}"),
             "fields": {"r": 0.0, "g": 0.0, "b": 0.0, "intensity": 0.0}},
        ]}),
    )
    .await;
    if bind["status"] != "settled" && !settled(&c, cursor, &change(&bind)).await {
        let session = call(&c, "session_info", json!({})).await;
        let history = call(&c, "history_list", json!({})).await;
        panic!("the bind never became final: {bind}\nsession: {session:?}\nhistory: {history:?}");
    }
    let warm = wait_glow(&c, &lamp, WARM_RGBA).await;
    let cursor = now(&c).await;
    let blue = LAMP.replacen(WARM, BLUE, 1);
    let o =
        apply(&c, json!({"label": "demo: a blue lamp", "ops": [{"op": "code", "id": script, "source": blue}]})).await;
    let f2 = activated(&c, cursor, &change(&o)).await;
    let until = Instant::now() + Duration::from_secs(60);
    // The first state the new code wrote is F + 2, as the observer checks (module doc): a final frame at F + 1, which
    // a cut lands on once in every interval, still shows warm white.
    let fin = loop {
        match glow(&c, &lamp, json!("settled")).await {
            Some((f, g)) if f > f2 + 1 => break (f, g),
            _ if Instant::now() > until => panic!("no final frame past F + 1 = {}", f2 + 1),
            _ => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    };
    assert!(is(fin.1, glow_at(fin.0, f2)), "A's final Lamp after F = {f2}: {fin:?}");
    json!({"lamp": lamp, "script": script, "f1": f1, "f2": f2, "warm_seen_at": warm, "final": [fin.0, fin.1]})
}

/// B: polls its own newest frames until the Lamp glows blue, then reads the frames between the last warm one and that one
/// (api.md 9.1, the last 2 s). `seen` is what the Lamp was at each frame it could read, the first of them warm and the
/// last blue; `never_shown` are the frames between that B's game stepped together with a later one.
async fn observer() -> Value {
    let c = connect().await;
    let lamp = lamp_id(&c).await;
    both_here(&c).await;
    let until = Instant::now() + Duration::from_secs(240);
    let mut last_warm = None;
    let mut said = Instant::now();
    loop {
        if said.elapsed() > Duration::from_secs(5) {
            progress(&c, "B").await;
            said = Instant::now();
        }
        assert!(Instant::now() < until, "B's Lamp never turned blue; last warm frame {last_warm:?}");
        match glow(&c, &lamp, json!("latest")).await {
            Some((frame, g)) if is(g, WARM_RGBA) => last_warm = Some((frame, g)),
            Some((frame, blue)) if is_blue(blue) => {
                let warm = last_warm.unwrap_or_else(|| panic!("blue at {frame} before any warm frame"));
                let (mut seen, mut never_shown) = (vec![warm], vec![]);
                for f in warm.0 + 1..frame {
                    match call(&c, "world_query", glow_query(&lamp, json!(f))).await {
                        Ok(q) => seen.push(parse_glow(&q).unwrap_or_else(|| panic!("no Glow at {f}: {q}"))),
                        Err(e) if e["code"] == "snapshot_gone" => never_shown.push(f),
                        Err(e) => panic!("the Lamp at {f}: {e}"),
                    }
                }
                seen.push((frame, blue));
                return json!({"seen": seen, "never_shown": never_shown});
            }
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// One line of where this machine is, on the agent's error output, which is pe-app's.
async fn progress(c: &Client, who: &str) {
    if let Ok(s) = call(c, "session_info", json!({})).await {
        let here = s["members"].as_array().map_or(0, |m| m.iter().filter(|m| m["here"] == true).count());
        eprintln!(
            "demo {who}: frame {} final {} health {} caught up {} here {here}",
            s["frame"], s["settled_frame"], s["health"], s["caught_up"]
        );
    }
}

async fn connect() -> Client {
    let path = std::env::var("PE_MCP_PIPE").expect("PE_MCP_PIPE");
    let token = std::env::var("PE_MCP_TOKEN").expect("PE_MCP_TOKEN");
    let pipe = pe_mcp::pipe::connect(&path).await.expect("pe-app's pipe");
    let conn = pe_mcp::pipe::client_handshake(pipe, &token).await.expect("the token handshake");
    ().serve(conn).await.expect("MCP's initialize")
}

/// One tool call's structured content; `Err` when the tool answered with an error.
async fn call(c: &Client, name: &str, args: Value) -> Result<Value, Value> {
    let mut p = CallToolRequestParams::new(name.to_string());
    if let Value::Object(m) = args {
        p = p.with_arguments(m);
    }
    let r = c.call_tool(p).await.unwrap_or_else(|e| panic!("{name}: transport error {e}"));
    let v = r.structured_content.unwrap_or(Value::Null);
    if r.is_error == Some(true) { Err(v) } else { Ok(v) }
}

/// Waits until this machine's `session_info` lists both members as here (pe-net's links): A opens alone, and B joins
/// it by its address at a cut (app.md 4, "Joining from a cut"; "Join by address", the only way in).
async fn both_here(c: &Client) {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let s = call(c, "session_info", json!({})).await.expect("session_info");
        let here = s["members"].as_array().map_or(0, |m| m.iter().filter(|m| m["here"] == true).count());
        if here == 2 {
            return;
        }
        assert!(Instant::now() < until, "both members here: {s}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Waits for the harness's word (`joined` in the demo's folder) that A's console said B joined: only then may A's agent
/// commit a script (the test's body).
async fn joined(dir: &Path) {
    let until = Instant::now() + LIMIT;
    while !dir.join("joined").exists() {
        assert!(Instant::now() < until, "A's console never said B joined");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The preset's Lamp (pe-world's preset, `names::LAMP`), named on every machine.
async fn lamp_id(c: &Client) -> String {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(q) = call(c, "world_query", json!({"where": {"name": "Lamp"}})).await
            && let Some(id) = q["objects"][0]["id"].as_str()
        {
            return id.to_string();
        }
        assert!(Instant::now() < until, "no Lamp");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `world_apply`, tried again while this machine catches up (`not_ready`), as an agent following `next` would.
async fn apply(c: &Client, tx: Value) -> Value {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let o = match call(c, "world_apply", tx.clone()).await {
            Ok(o) | Err(o) => o,
        };
        let code = o["refusal"]["code"].as_str().or(o["code"].as_str());
        if code == Some("not_ready") && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        // `queued` when this machine hasn't applied it within the call's local wait: `mine` reports the rest.
        assert!(matches!(o["status"].as_str(), Some("queued" | "accepted" | "settled")), "{tx}\n-> {o}");
        return o;
    }
}

fn change(o: &Value) -> String {
    o["change"].as_str().unwrap_or_else(|| panic!("no change: {o}")).to_string()
}

/// A watch cursor for now.
async fn now(c: &Client) -> Value {
    call(c, "world_watch", json!({})).await.expect("a watch cursor")["cursor"].clone()
}

/// Watches `mine` from `cursor` until `change`'s version activates: the activation frame (it runs from the next).
async fn activated(c: &Client, mut cursor: Value, change: &str) -> u64 {
    let until = Instant::now() + Duration::from_secs(120);
    loop {
        assert!(Instant::now() < until, "{change} never activated");
        progress(c, "A").await;
        let w = call(c, "world_watch", json!({"cursor": cursor, "wait_ms": 1000})).await.expect("watch");
        for o in w["mine"].as_array().into_iter().flatten() {
            if o["change"].as_str() == Some(change) {
                match o["activation"]["result"].as_str() {
                    Some("activated") => return o["activation"]["frame"].as_u64().expect("the activation frame"),
                    Some(other) => panic!("{change}: {other}: {o}"),
                    None => {}
                }
            }
        }
        cursor = w["cursor"].clone();
    }
}

/// Watches `mine` from `cursor` until `change` is final (true), or 60 s pass (false); any other end fails.
async fn settled(c: &Client, mut cursor: Value, change: &str) -> bool {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        if Instant::now() > until {
            return false;
        }
        progress(c, "A").await;
        let w = call(c, "world_watch", json!({"cursor": cursor, "wait_ms": 1000})).await.expect("watch");
        for o in w["mine"].as_array().into_iter().flatten() {
            if o["change"].as_str() == Some(change) {
                match o["status"].as_str() {
                    Some("settled") => return true,
                    Some("queued" | "accepted") => {}
                    _ => panic!("{change}: {o}"),
                }
            }
        }
        cursor = w["cursor"].clone();
    }
}

/// The Lamp's `Glow` at `at` and the frame read; `None` while it has none, or for a frame not kept.
async fn glow(c: &Client, lamp: &str, at: Value) -> Option<(u64, [f64; 4])> {
    parse_glow(&call(c, "world_query", glow_query(lamp, at)).await.ok()?)
}

fn glow_query(lamp: &str, at: Value) -> Value {
    json!({"where": {"id": lamp}, "fields": ["Glow"], "at": at})
}

fn parse_glow(q: &Value) -> Option<(u64, [f64; 4])> {
    let comps = q["objects"][0]["components"].as_object()?;
    let g = comps.iter().find(|(k, _)| k.starts_with("Glow")).map(|(_, v)| v)?;
    Some((q["frame"].as_u64()?, rgba(g)?))
}

/// The newest frame whose Lamp glows `want`. On failure, says what the Lamp has.
async fn wait_glow(c: &Client, lamp: &str, want: [f64; 4]) -> u64 {
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let q = match call(c, "world_query", json!({"where": {"id": lamp}, "fields": ["Glow"]})).await {
            Ok(q) | Err(q) => q,
        };
        if let Some((f, g)) = parse_glow(&q)
            && is(g, want)
        {
            return f;
        }
        if Instant::now() > until {
            let types = call(c, "world_query", json!({"where": {"id": lamp}})).await;
            panic!("the Lamp never glowed {want:?}; last Glow query: {q}; the Lamp: {types:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn rgba(g: &Value) -> Option<[f64; 4]> {
    if let Some(a) = g.as_array() {
        return Some([a.first()?.as_f64()?, a.get(1)?.as_f64()?, a.get(2)?.as_f64()?, a.get(3)?.as_f64()?]);
    }
    Some([g["r"].as_f64()?, g["g"].as_f64()?, g["b"].as_f64()?, g["intensity"].as_f64()?])
}

/// The Lamp in the state at frame `f`, when the blue version became the current one at the end of `f2`: warm white up to
/// `f2 + 1`, and from then on blue and one brighter for each frame the new code has stepped.
fn glow_at(f: u64, f2: u64) -> [f64; 4] {
    if f <= f2 + 1 { WARM_RGBA } else { [0.2, 0.4, 1.0, (f - f2) as f64] }
}

fn is_blue(c: [f64; 4]) -> bool {
    is([c[0], c[1], c[2], 0.0], [0.2, 0.4, 1.0, 0.0])
}

fn is(c: [f64; 4], want: [f64; 4]) -> bool {
    c.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3)
}

/// Ends the process when the test ends, passed or not.
struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// pe-app, headless, with the demo's agent; its output's lines go to `<name>.out.log` and the returned channel.
fn start(dir: &Path, name: &str, role: &str, args: &[&str]) -> (Proc, ChildStdin, mpsc::Receiver<String>) {
    let me = std::env::current_exe().expect("this test's path");
    let err = std::fs::File::create(dir.join(format!("{name}.err.log"))).expect("a log");
    // A loopback port of the OS's choosing, unless the caller names one (A, whose address B joins at).
    let listen: &[&str] = if args.contains(&"--listen") { &[] } else { &["--listen", "127.0.0.1:0"] };
    let mut child = Command::new(env!("CARGO_BIN_EXE_pe-app"))
        .args(["--headless", "--seconds"])
        .arg(RUN_S.to_string())
        .args(listen)
        .arg("--identity")
        .arg(dir.join(format!("{name}.seed")))
        .args(args)
        .args(["--mcp-pipe", "--agent"])
        .arg(&me)
        .args(["demo_agent", "--exact", "--nocapture", "--test-threads=1"])
        .env("PE_DEMO_ROLE", role)
        .env("PE_DEMO_DIR", dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(err)
        .spawn()
        .expect("pe-app starts");
    let stdin = child.stdin.take().expect("its input");
    let stdout = child.stdout.take().expect("its output");
    let mut log = std::fs::File::create(dir.join(format!("{name}.out.log"))).expect("a log");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = writeln!(log, "{line}");
            let _ = tx.send(line);
        }
    });
    (Proc(child), stdin, rx)
}

/// A loopback address with a UDP port free just now, for A to listen at and B to join at by address (app.md, "Join by
/// address"). Another program could take the port between this and A's bind; A would then fail to open, loudly.
fn free_address() -> String {
    let s = std::net::UdpSocket::bind("127.0.0.1:0").expect("a free port");
    format!("127.0.0.1:{}", s.local_addr().expect("its address").port())
}

/// Waits for an output line holding `text` anywhere: the agent pe-app starts shares its output, so a console line
/// may follow the agent's own "test demo_agent ... " on one line. A join that failed ends the wait at once.
fn line_with(rx: &mpsc::Receiver<String>, text: &str, until: Instant, dir: &Path) {
    loop {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(l) if l.contains(text) => return,
            Ok(l) if l.contains("couldn't join") => panic!("the join failed: {l}\n{}", logs(dir)),
            Ok(_) => {}
            Err(e) => panic!("no line with {text:?} ({e})\n{}", logs(dir)),
        }
    }
}

/// The agent's result for `role`, failing as soon as it fails or either pe-app ends.
fn result(dir: &Path, role: &str, procs: &mut [&mut Proc], until: Instant) -> Value {
    loop {
        if let Ok(text) = std::fs::read_to_string(dir.join(format!("{role}.json"))) {
            return serde_json::from_str(&text).unwrap_or_else(|e| panic!("{role}.json: {e}: {text}"));
        }
        if let Ok(why) = std::fs::read_to_string(dir.join(format!("{role}.err"))) {
            fail_after_exit(procs, dir, format!("the {role} agent failed: {why}"));
        }
        for (i, p) in procs.iter_mut().enumerate() {
            if let Ok(Some(status)) = p.0.try_wait() {
                panic!("pe-app {} ended early ({status})\n{}", ["A", "B"][i.min(1)], logs(dir));
            }
        }
        if Instant::now() > until {
            fail_after_exit(procs, dir, format!("no {role} result in time"));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Waits for both pe-apps to end on their own (`--seconds`), so their logs end with their stats, then fails.
fn fail_after_exit(procs: &mut [&mut Proc], dir: &Path, why: String) -> ! {
    let until = Instant::now() + Duration::from_secs(RUN_S + 30);
    while Instant::now() < until && procs.iter_mut().any(|p| matches!(p.0.try_wait(), Ok(None))) {
        std::thread::sleep(Duration::from_millis(500));
    }
    panic!("{why}\n{}", logs(dir));
}

/// The last lines of both machines' output.
fn logs(dir: &Path) -> String {
    let mut s = format!("logs in {}:", dir.display());
    for name in ["a.out.log", "a.err.log", "b.out.log", "b.err.log"] {
        let text = std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        let lines: Vec<_> = text.lines().collect();
        s += &format!(
            "\n--- {name} (last 40 of {})\n{}",
            lines.len(),
            lines[lines.len().saturating_sub(40)..].join("\n")
        );
    }
    s
}

//! The tower game's install (pe-app `tower`) with the game script built for real: phase 1 over a fresh tower world is
//! accepted (the script compiles and every system binds); the commit, made as phase 1 makes it and activated, leaves
//! the world asking for phase 2; and phase 2, filled against that world, is accepted too: the attach to all nine
//! fixtures and every role row, ids included. Both through pe-api's dry run with the real build service.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use pe_api::builds::{BuildRefused, Builds, Margin};
use pe_app::api::{Facts, Ports};
use pe_app::builds::{BuildConfig, Builder};
use pe_app::tower::{Step, archive, next, opener, transaction};
use pe_logic::build::Toolchain;
use pe_replica::logic::LogicRunner;
use pe_seams::test_util::{EntryBuilder, TestKeys};
use pe_seams::world_api::{ApplyOpts, Mode, Status, WorldApi};
use pe_seams::{Class, Frame, Hash, LineId, Outcome, Pos};
use pe_world::edit::{Actor, AssetTarget, Op, Transaction};
use pe_world::{BlobStore, WorldSnapshot, perm};

const LINE: LineId = LineId(Hash([7; 32]));

fn api_over(me: pe_seams::MemberKey, snap: Arc<WorldSnapshot>, builds: Arc<Builder>) -> Arc<dyn WorldApi> {
    let facts = Facts { world_name: "Tower".into(), line: LINE, rate: pe_seams::SimRate::DEFAULT, me: Some(me) };
    Ports::new(snap, facts, || {}).with_builds(builds).api()
}

fn tx(ops: Vec<Op>) -> Transaction {
    Transaction { inline: vec![], actor: Actor::Person, label: None, preconditions: vec![], ops, blobs: vec![] }
}

#[test]
fn both_phases_are_accepted_with_the_game_script_built_for_real() {
    let stack = pe_logic::Settings::default().thread_stack();
    std::thread::Builder::new().stack_size(stack).spawn(run).unwrap().join().unwrap();
}

fn run() {
    let keys = TestKeys::new(3, 2);
    let me = keys.key(0);
    let mut w = pe_world::preset::tower_on(LINE, 5, BlobStore::default(), Pos::ORIGIN, None);
    w.set_member(me, perm::EDITOR | perm::ADMIN);
    w.set_member(keys.key(1), perm::EDITOR);
    let config = BuildConfig {
        // A first build of the SDK in a cold folder can pass the author's 15 s margin; the margin isn't under test.
        margin: Duration::from_secs(3600),
        ..BuildConfig::new(
            Toolchain::current().unwrap_or_else(|e| panic!("{e}")),
            pe_logic::build::engine_sdk(),
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("b").join("tower-install"),
        )
    };
    let inbox = LogicRunner::with_defaults().expect("a runner").inbox();
    let builder = Arc::new(Builder::new(config, inbox).expect("a builder"));
    let dry = ApplyOpts { mode: Mode::DryRun, timeout_ms: Some(10_000), ..Default::default() };

    // Phase 1 over the fresh world: the real build compiles and binds the script.
    let snap = w.snapshot(Frame(0));
    assert_eq!(next(&snap), Some(Step::Commit));
    let api = api_over(me, snap.clone(), builder.clone());
    let o = api.apply(&opener(me), transaction(&snap, 1, None).expect("phase 1"), &dry).expect("an answer");
    assert_eq!(o.status, Status::Accepted, "phase 1: {:?}", o.refusal);

    // The commit as phase 1 makes it, attested by the other member and activated.
    let source = archive();
    let built = Builds::build(&*builder, &source, Instant::now() + Duration::from_secs(600)).expect("built");
    let v = Hash(pe_world::BlobRef::of(&source).hash);
    let tag = pe_world::script::tag_desc(&v);
    let mut components = built.components.clone();
    if !components.iter().any(|c| c.id() == tag.id()) {
        components.insert(0, tag);
    }
    let commit = tx(vec![
        Op::Register { components, modes: built.modes.clone() },
        Op::commit_script(AssetTarget::New(0), None, Bytes::from(source), built.toolchain, built.sdk, built.module, 1),
    ]);
    let run_by = |b: &mut EntryBuilder, w: &mut pe_world::World, t: Transaction| {
        let e = b.next(Class::Edit, Frame(1), Bytes::from(t.encode()));
        let (o, _) = w.apply_edit(Frame(1), &e);
        assert!(matches!(o, Outcome::Applied { .. }), "refused: {o:?}");
    };
    let (mut a, mut b) = (EntryBuilder::on_line(&keys, 0, LINE), EntryBuilder::on_line(&keys, 1, LINE));
    run_by(&mut a, &mut w, commit);
    let asset = *w.pending().keys().next().expect("pending");
    run_by(&mut b, &mut w, tx(vec![Op::AttestBuild { script: asset, version: v, module: built.module }]));
    assert_eq!(w.end_frame(Frame(1)).activated.len(), 1, "active");

    // Phase 2 against the active script: the attach and every row are accepted.
    w.set_frame(Frame(2));
    let snap = w.snapshot(Frame(2));
    assert_eq!(next(&snap), Some(Step::Attach(asset)));
    let api = api_over(me, snap.clone(), builder);
    let o = api.apply(&opener(me), transaction(&snap, 2, Some(&asset)).expect("phase 2"), &dry).expect("an answer");
    assert_eq!(o.status, Status::Accepted, "phase 2: {:?}", o.refusal);
}

/// The author's 15 s margin is for scripts people write. The game's own script has none, or a PC that takes longer could
/// never play the tower game: here with a margin no build meets.
#[test]
fn the_games_own_script_has_no_time_limit() {
    let stack = pe_logic::Settings::default().thread_stack();
    std::thread::Builder::new().stack_size(stack).spawn(no_limit).unwrap().join().unwrap();
}

fn no_limit() {
    let config = BuildConfig {
        margin: Duration::ZERO,
        ..BuildConfig::new(
            Toolchain::current().unwrap_or_else(|e| panic!("{e}")),
            pe_logic::build::engine_sdk(),
            PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("b").join("tower-limit"),
        )
    };
    let builder = Builder::new(config, LogicRunner::with_defaults().expect("a runner").inbox()).expect("a builder");
    let deadline = || Instant::now() + Duration::from_secs(600);
    let built = Builds::build(&builder, &archive(), deadline()).expect("the game's script is never too slow");
    assert!(built.build_ms > 0);
    // The same script with a comment added is one someone wrote.
    let edited = [pe_world::preset::tower::SCRIPT, "// edited"].concat();
    let theirs = pe_api::builds::archive_of(&edited).expect("it packs");
    let refused = Builds::build(&builder, &theirs, deadline());
    assert!(matches!(refused, Err(BuildRefused::Margin { which: Margin::Time, .. })), "{refused:?}");
}

/// M1 (@logic-eng's review): how long a first build of the game script takes in a cold folder, beside the author's
/// margin (`AUTHOR_MAX_BUILD`), which this script doesn't have. A measurement, run by name.
#[test]
#[ignore = "a measurement: run by name"]
fn a_cold_first_build_of_the_game_script_against_the_authors_margin() {
    let stack = pe_logic::Settings::default().thread_stack();
    std::thread::Builder::new().stack_size(stack).spawn(cold).unwrap().join().unwrap();
}

fn cold() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("b").join("tower-cold");
    let _ = std::fs::remove_dir_all(&dir);
    let config =
        BuildConfig::new(Toolchain::current().unwrap_or_else(|e| panic!("{e}")), pe_logic::build::engine_sdk(), dir);
    let margin = config.margin;
    let inbox = LogicRunner::with_defaults().expect("a runner").inbox();
    let builder = Builder::new(config, inbox).expect("a builder");
    let started = Instant::now();
    let built = Builds::build(&builder, &archive(), Instant::now() + Duration::from_secs(600));
    let took = started.elapsed();
    println!(
        "M1: cold first build {took:?} against a {margin:?} margin: {}",
        match &built {
            Ok(b) => format!("built, build_ms {}", b.build_ms),
            Err(e) => format!("refused: {e:?}"),
        }
    );
    let again = Instant::now();
    let warm = Builds::build(&builder, &archive(), Instant::now() + Duration::from_secs(600));
    println!(
        "M1: the same build again {:?}: {}",
        again.elapsed(),
        match &warm {
            Ok(b) => format!("built, build_ms {}", b.build_ms),
            Err(e) => format!("refused: {e:?}"),
        }
    );
}

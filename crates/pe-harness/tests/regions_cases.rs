//! The cases regions have to answer (`regions/cases.py`), a test each: sessions of the real game without a window, played
//! in real time over loopback. Ignored, since each takes one to three minutes and up to four games at once:
//!
//!     cargo test -p pe-harness --release --locked --test regions_cases -- --ignored a_ship_with_cargo
//!
//! They need Python 3. The game is built first, in release, unless PE_CASES_GAME names one that's built already. With
//! PE_CASES_RANGE=1 they play in a world with a range of one cell, where each player has only what's near.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock, PoisonError};

/// The game to play with, built once.
fn game() -> &'static Path {
    static GAME: OnceLock<PathBuf> = OnceLock::new();
    GAME.get_or_init(|| {
        if let Some(built) = std::env::var_os("PE_CASES_GAME") {
            return built.into();
        }
        let cargo = std::env::var_os("CARGO").unwrap_or("cargo".into());
        let built = Command::new(cargo)
            .args(["build", "--release", "--locked", "-p", "pe-app"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .status()
            .expect("cargo runs");
        assert!(built.success(), "the game doesn't build: {built}");
        target().join("release").join(format!("pe-app{}", std::env::consts::EXE_SUFFIX))
    })
}

/// The folder cargo builds into: this test lies in its `<profile>/deps`.
fn target() -> PathBuf {
    let me = std::env::current_exe().expect("a test has a path");
    me.ancestors().nth(3).expect("a test lies in <target>/<profile>/deps").to_owned()
}

/// Plays one case.
fn play(case: u32) {
    let range = std::env::var("PE_CASES_RANGE").unwrap_or("0".into());
    let good = run(&[&case.to_string(), "--range", &range], None);
    assert!(good, "case {case} is red: its checks are above, and each game's console in its folder");
}

/// Runs `cases.py`, and says whether all it played was good. One at a time: each case has several games that must keep up with real
/// time, and they share their ports. `regions`: how much of regions the games use, unless `PE_REGIONS` says it.
fn run(args: &[&str], regions: Option<&str>) -> bool {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let game = game();
    let python = if cfg!(windows) { "python" } else { "python3" };
    let mut cases = Command::new(python);
    if let (Some(all), None) = (regions, std::env::var_os("PE_REGIONS")) {
        cases.env("PE_REGIONS", all);
    }
    let ended = cases
        .arg("-u")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("regions").join("cases.py"))
        .arg(game)
        .args(args)
        .arg("--out")
        .arg(target().join("regions-cases"))
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .status()
        .expect("Python 3 runs");
    ended.success()
}

/// All cases with everything of regions on: with the range that new domains start with, and with the shortest one.
#[test]
#[ignore = "plays the real game for two hours"]
fn every_case_with_a_range() {
    let good = ["2", "1"].map(|range| run(&["--range", range], Some("2")));
    assert_eq!(good, [true; 2], "with a range of 2, and of 1: the red cases are above");
}

/// The first ones to play on a new build: a mistake in how the cases set their worlds up shows in a few minutes.
#[test]
#[ignore = "plays the real game for a quarter of an hour"]
fn the_first_cases_with_a_range() {
    let good = ["2", "1"].map(|range| run(&["27", "24", "26", "1", "6", "8", "12", "21", "--range", range], Some("2")));
    assert_eq!(good, [true; 2], "with a range of 2, and of 1: the red cases are above");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_1_2() {
    assert!(run(&["1", "--range", "2"], Some("2")), "case 1 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_2_2() {
    assert!(run(&["2", "--range", "2"], Some("2")), "case 2 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_3_2() {
    assert!(run(&["3", "--range", "2"], Some("2")), "case 3 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_4_2() {
    assert!(run(&["4", "--range", "2"], Some("2")), "case 4 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_5_2() {
    assert!(run(&["5", "--range", "2"], Some("2")), "case 5 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_6_2() {
    assert!(run(&["6", "--range", "2"], Some("2")), "case 6 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_7_2() {
    assert!(run(&["7", "--range", "2"], Some("2")), "case 7 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_8_2() {
    assert!(run(&["8", "--range", "2"], Some("2")), "case 8 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_9_2() {
    assert!(run(&["9", "--range", "2"], Some("2")), "case 9 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_10_2() {
    assert!(run(&["10", "--range", "2"], Some("2")), "case 10 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_11_2() {
    assert!(run(&["11", "--range", "2"], Some("2")), "case 11 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_12_2() {
    assert!(run(&["12", "--range", "2"], Some("2")), "case 12 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_13_2() {
    assert!(run(&["13", "--range", "2"], Some("2")), "case 13 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_14_2() {
    assert!(run(&["14", "--range", "2"], Some("2")), "case 14 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_15_2() {
    assert!(run(&["15", "--range", "2"], Some("2")), "case 15 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_16_2() {
    assert!(run(&["16", "--range", "2"], Some("2")), "case 16 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_17_2() {
    assert!(run(&["17", "--range", "2"], Some("2")), "case 17 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_18_2() {
    assert!(run(&["18", "--range", "2"], Some("2")), "case 18 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_19_2() {
    assert!(run(&["19", "--range", "2"], Some("2")), "case 19 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_20_2() {
    assert!(run(&["20", "--range", "2"], Some("2")), "case 20 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_21_2() {
    assert!(run(&["21", "--range", "2"], Some("2")), "case 21 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_22_2() {
    assert!(run(&["22", "--range", "2"], Some("2")), "case 22 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_23_2() {
    assert!(run(&["23", "--range", "2"], Some("2")), "case 23 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_24_2() {
    assert!(run(&["24", "--range", "2"], Some("2")), "case 24 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_25_2() {
    assert!(run(&["25", "--range", "2"], Some("2")), "case 25 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_26_2() {
    assert!(run(&["26", "--range", "2"], Some("2")), "case 26 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_27_2() {
    assert!(run(&["27", "--range", "2"], Some("2")), "case 27 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_28_2() {
    assert!(run(&["28", "--range", "2"], Some("2")), "case 28 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_29_2() {
    assert!(run(&["29", "--range", "2"], Some("2")), "case 29 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_30_2() {
    assert!(run(&["30", "--range", "2"], Some("2")), "case 30 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_31_2() {
    assert!(run(&["31", "--range", "2"], Some("2")), "case 31 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_32_2() {
    assert!(run(&["32", "--range", "2"], Some("2")), "case 32 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_33_2() {
    assert!(run(&["33", "--range", "2"], Some("2")), "case 33 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_34_2() {
    assert!(run(&["34", "--range", "2"], Some("2")), "case 34 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_35_2() {
    assert!(run(&["35", "--range", "2"], Some("2")), "case 35 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_36_2() {
    assert!(run(&["36", "--range", "2"], Some("2")), "case 36 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_37_2() {
    assert!(run(&["37", "--range", "2"], Some("2")), "case 37 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_38_2() {
    assert!(run(&["38", "--range", "2"], Some("2")), "case 38 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_39_2() {
    assert!(run(&["39", "--range", "2"], Some("2")), "case 39 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_40_2() {
    assert!(run(&["40", "--range", "2"], Some("2")), "case 40 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_41_2() {
    assert!(run(&["41", "--range", "2"], Some("2")), "case 41 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_42_2() {
    assert!(run(&["42", "--range", "2"], Some("2")), "case 42 is red");
}

/// Diagnosis, never lands.
#[test]
#[ignore = "diagnosis"]
fn one_43_2() {
    assert!(run(&["43", "--range", "2"], Some("2")), "case 43 is red");
}

macro_rules! cases {
    ($($name:ident = $case:literal,)*) => {$(
        #[test]
        #[ignore = "plays the real game for one to three minutes"]
        fn $name() {
            play($case);
        }
    )*};
}

cases! {
    two_falling_towers_far_apart = 1,
    walks_over_and_grabs_at_once = 2,
    arrives_far_away_while_their_line_is_late = 3,
    cut_off_for_two_minutes_and_acts_in_two_places = 4,
    a_ball_nobody_sees_is_found_later = 5,
    the_only_player_there_loses_power = 6,
    a_ship_with_cargo = 7,
    a_control_box_moves_a_far_gate = 8,
    a_heap_across_cells = 9,
    a_hundred_metres_a_second = 10,
    two_versions_of_one_place = 11,
    everybody_near_everybody = 12,
    one_hammer_used_in_two_places = 13,
    cut_off_through_many_places = 14,
    a_floor_that_arrives_late_stops_a_fall = 15,
    the_real_place_with_a_house_comes_back = 16,
    a_ball_into_a_place_not_here_yet = 17,
    walks_into_a_place_without_a_floor = 18,
    something_rolls_where_nobody_is = 19,
    one_group_in_two_places = 20,
    two_friends_in_the_mercaz = 21,
    falls_far_from_the_arrival = 22,
    carried_away_and_fetched = 23,
    looks_come_along = 24,
    two_worlds = 25,
    built_in_a_home = 26,
    somebody_walks_up_to_a_player = 27,
    somebody_walks_up_in_a_home_opened_again = 28,
    comes_back_at_once = 29,
    comes_back_at_once_among_three = 30,
    a_friend_joins_after_a_minute = 31,
    a_friend_joins_after_ten_minutes = 32,
    reaches_only_one_of_the_others = 33,
    two_far_apart_only_walk = 34,
    two_far_apart_only_wave = 35,
    two_far_apart_only_drop_boxes = 36,
    two_far_apart_beside_the_origin = 37,
    two_far_apart_with_the_origin_between = 38,
    a_friend_joins_while_one_is_very_far = 39,
    cut_off_for_a_moment_in_a_home = 40,
}

/// Those that say something only with regions on: with all of it and a range of 2, unless the environment says otherwise.
macro_rules! with_regions {
    ($($name:ident = $case:literal,)*) => {$(
        #[test]
        #[ignore = "plays the real game for one to twenty minutes"]
        fn $name() {
            let range = std::env::var("PE_CASES_RANGE").unwrap_or("2".into());
            let good = run(&[stringify!($case), "--range", &range], Some("2"));
            assert!(good, "case {} is red: its checks are above, and each game's console in its folder", $case);
        }
    )*};
}

with_regions! {
    a_home_from_v0_3_0 = 41,
    the_test_version_starts_for_the_first_time = 42,
    apart_for_five_minutes_in_a_home = 43,
    cut_off_right_after_joining = 44,
}

/// The cases read a game's faults from its console, by `regions/faults.txt`. A line that the game no longer says would make them
/// miss that fault, so each is looked for in its code: all pieces in one line of code that isn't a comment.
#[test]
fn the_game_still_says_each_line_that_a_case_takes_for_a_fault() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut code = String::new();
    for f in std::fs::read_dir(here.join("../pe-app/src")).expect("the game's code") {
        let f = f.expect("an entry").path();
        if f.extension().is_some_and(|e| e == "rs") {
            code += &std::fs::read_to_string(f).expect("a source file");
        }
    }
    let says = |line: &str| {
        code.lines().filter(|l| !l.trim_start().starts_with("//")).any(|l| {
            line.split(" ... ").try_fold(l, |rest, piece| rest.split_once(piece).map(|(_, after)| after)).is_some()
        })
    };
    let faults = std::fs::read_to_string(here.join("regions/faults.txt")).expect("the list");
    let lines: Vec<&str> = faults.lines().filter(|l| !l.starts_with('#')).collect();
    assert!(lines.len() >= 9, "{lines:?}");
    let gone: Vec<&&str> = lines.iter().filter(|l| !says(l)).collect();
    assert!(gone.is_empty(), "the game says these no longer: {gone:?}");
    assert!(!says("desync: ... signed three roots"), "a line that no game says");
}

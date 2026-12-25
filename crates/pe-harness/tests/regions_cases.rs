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

/// Diagnosis, never lands: a case with a range of 2, and where the games stood still in it.
fn stacks(case: &str) {
    let got = Command::new("sudo").args(["-n", "apt-get", "install", "-y", "-q", "gdb"]).status();
    println!("gdb: {got:?}");
    let good = run(&[case, "--range", "2"], Some("2"));
    let mut folders = vec![target().join("regions-cases")];
    while let Some(folder) = folders.pop() {
        for file in std::fs::read_dir(&folder).into_iter().flatten().flatten().map(|f| f.path()) {
            if file.is_dir() {
                folders.push(file);
            } else if file.file_name().is_some_and(|n| n == "console.txt") {
                println!("CONSOLE {}", file.display());
                let text = std::fs::read(&file).unwrap_or_default();
                for line in String::from_utf8_lossy(&text).lines() {
                    if ["STACK", "stall:", "return", "regions:", "WOKE"].iter().any(|w| line.contains(w)) {
                        println!("  {}", line.chars().take(320).collect::<String>());
                    }
                }
            } else if file.file_name().is_some_and(|n| n == "ticks.txt") {
                println!("TICKS over 200 ms in {}", file.display());
                let text = std::fs::read(&file).unwrap_or_default();
                for line in String::from_utf8_lossy(&text).lines().filter(|l| l.starts_with("long")) {
                    let ms = line.split(' ').find_map(|w| w.strip_prefix("tick_ms=")).and_then(|v| v.parse::<f64>().ok());
                    if ms.is_some_and(|ms| ms > 200.0) {
                        println!("  {}", line.chars().take(420).collect::<String>());
                    }
                }
            }
        }
    }
    println!("case {case} is {}", if good { "green" } else { "red" });
}

#[test]
#[ignore = "diagnosis"]
fn stacks_12() {
    stacks("12");
}

#[test]
#[ignore = "diagnosis"]
fn stacks_21() {
    stacks("21");
}

/// All cases with everything of regions on: with the range that new domains start with, and with the shortest one.
#[test]
#[ignore = "plays the real game for an hour and a half"]
fn every_case_with_a_range() {
    let good = ["2", "1"].map(|range| run(&["--range", range], Some("2")));
    assert_eq!(good, [true; 2], "with a range of 2, and of 1: the red cases are above");
}

/// The first ones to play on a new build: a mistake in how the cases set their worlds up shows in a few minutes.
#[test]
#[ignore = "plays the real game for a quarter of an hour"]
fn the_first_cases_with_a_range() {
    let good = ["2", "1"].map(|range| run(&["1", "6", "8", "12", "21", "--range", range], Some("2")));
    assert_eq!(good, [true; 2], "with a range of 2, and of 1: the red cases are above");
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

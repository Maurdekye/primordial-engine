//! A player's shader tried apart, before the game draws with it (render.md 6.3; pe-render's `trial.rs` draws it).
//!
//! - **The program is the game itself,** started again with [`FLAG`]: it opens no window, no world and no connection, tries
//!   one shader on the card the game draws with, says how that went in one line, and ends. What the driver made of the text
//!   it keeps for this program, so the game needn't wait for it a second time.
//! - **It has limits on its memory, its processors and its time, but no walls** (`pe_sandbox::start_limited`): a graphics
//!   driver can't be reached from inside any. It gets the text that `pe-shader-read` wrote in its sandbox and the game
//!   checked, which the same driver would otherwise compile in the game.
//! - **The game waits for the line, at most [`LONGEST`]** from when the trial has the card. Without one, the driver or its compiler broke on the shader or
//!   takes too long over it, and it isn't drawn.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use pe_render::custom::CustomShader;
use pe_render::faces::Read as How;
use pe_render::gpu::{Card, GpuContext};
use pe_render::trial::{Limits, try_out};
use pe_sandbox::start_limited;

/// The game's first argument for a trial; the card's name comes after it.
pub const FLAG: &str = "--try-shader";
/// How long a trial may take once it has the card [I]. No shader fails for being slow, but a driver's compiler may never end
/// over one, and the others wait for their turn: this is far longer than any we saw.
const LONGEST: Duration = Duration::from_secs(600);
/// How long it may take until it has the card [I].
const OPENING: Duration = Duration::from_secs(20);
/// A driver takes some hundred megabytes for itself.
const LIMITS: pe_sandbox::Limits = pe_sandbox::Limits { memory: 2 << 30, processors: 2 };
/// The longest line, bytes. A compiler repeats what the author wrote.
const MOST_LINE: usize = 4 << 10;
/// The trial's first line, once it has the graphics card and what to try: what goes wrong before that isn't the shader's doing.
const OPEN: &str = "open";
/// How often it is asked whether the trial is still wanted.
const POLL: Duration = Duration::from_millis(100);
/// The first number of what a trial is given: the program is the game's own, but may have been replaced meanwhile.
const VERSION: u32 = 1;

/// How a trial went.
#[derive(Clone, Debug, PartialEq)]
pub enum Tried {
    /// What a headset picture full of it takes, ms: solid, with holes, see-through.
    Fine([f32; 3]),
    /// It isn't to be drawn on this card: why.
    Not(String),
    /// The driver or the card gave up over it: the trial lost the card, or ended without a word.
    Broke(String),
    /// It took too long. That can be this machine's fault, if it was busy with something else.
    Late(String),
    /// Nothing could be tried on this machine: why. It says nothing about the shader.
    NotHere(String),
    /// It was cut off, since nobody wants to know any more.
    Stopped,
}

/// Has `program`, the game, try `shader` with `words` as its inputs on `card`. It waits for that, so it belongs on a thread
/// that may wait and that goes on living meanwhile. One at a time: the card is the game's too. It is cut off once `stop` says
/// so.
pub fn try_apart(program: &Path, card: Card, shader: &CustomShader, words: &[u32], stop: &dyn Fn() -> bool) -> Tried {
    try_within(program, card, shader, words, LONGEST, stop)
}

/// [`try_apart`] with another limit on its time, for the test of that.
#[doc(hidden)]
pub fn try_within(
    program: &Path,
    card: Card,
    shader: &CustomShader,
    words: &[u32],
    longest: Duration,
    stop: &dyn Fn() -> bool,
) -> Tried {
    let not_here = |e: &dyn std::fmt::Display| Tried::NotHere(e.to_string());
    let (theirs, mut ours) = match io::pipe() {
        Ok(p) => p,
        Err(e) => return not_here(&e),
    };
    #[cfg(windows)]
    let theirs = File::from(std::os::windows::io::OwnedHandle::from(theirs));
    #[cfg(unix)]
    let theirs = File::from(std::os::fd::OwnedFd::from(theirs));
    let mut child = match start_limited(program, &[FLAG.into(), card.to_string().into()], theirs, &LIMITS) {
        Ok(c) => c,
        Err(e) => return not_here(&e),
    };
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        return Tried::NotHere("the trial has no output".into());
    };
    // Each on a thread that ends with the child: a pipe that is full or empty keeps whoever is at it.
    let job = pack(shader, words);
    let (tell, told) = mpsc::channel();
    let threads = [
        std::thread::Builder::new().spawn(move || drop(ours.write_all(&job))),
        std::thread::Builder::new().spawn(move || heard(err)),
        std::thread::Builder::new().spawn(move || {
            let mut out = BufReader::new(out);
            loop {
                let mut line = String::new();
                let _ = out.by_ref().take(MOST_LINE as u64).read_line(&mut line);
                let more = line.trim_end() == OPEN;
                if tell.send(line).is_err() || !more {
                    return;
                }
            }
        }),
    ];
    if let Some(e) = threads.into_iter().find_map(Result::err) {
        return not_here(&e);
    }
    let mut end = Instant::now() + OPENING;
    let mut open = false;
    let line = loop {
        if stop() {
            child.kill();
            return Tried::Stopped;
        }
        match told.recv_timeout(POLL.min(end.saturating_duration_since(Instant::now()))) {
            Ok(l) if l.trim_end() == OPEN => (open, end) = (true, Instant::now() + longest),
            Ok(l) => break Some(l),
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < end => {}
            Err(_) => break None,
        }
    };
    let ended = match &line {
        Some(l) if l.ends_with('\n') => None,
        _ => child.wait(if line.is_some() { Duration::from_secs(1) } else { Duration::ZERO }).ok().flatten(),
    };
    child.kill();
    match line {
        Some(l) if l.ends_with('\n') => {
            said(l.trim_end()).unwrap_or_else(|| Tried::NotHere("the trial gave an answer that isn't one".into()))
        }
        None if ended.is_none() && !open => Tried::NotHere("the trial waited too long for the graphics card".into()),
        None if ended.is_none() => {
            Tried::Late(format!("this graphics card's driver takes longer than {} s over it", longest.as_secs()))
        }
        _ => {
            let code = ended.map_or("none".into(), |c| format!("{c:#x}"));
            if !open {
                return Tried::NotHere(format!("the trial ended before it had the graphics card (code {code})"));
            }
            Tried::Broke(format!(
                "this graphics card's driver fails on it, or takes too much memory for it (code {code})"
            ))
        }
    }
}

/// What the trial's driver and panics say goes to the game's log, not much of it. The rest is read too: a write to a pipe that
/// nobody reads would end the trial, and look like the shader's fault.
fn heard(err: File) {
    let mut err = BufReader::new(err);
    let first = err.by_ref().take(MOST_LINE as u64).lines().map_while(Result::ok);
    for line in first.filter(|l| !l.trim().is_empty()) {
        crate::err!("shaders: the trial says: {line}");
    }
    let _ = io::copy(&mut err, &mut io::sink());
}

/// What the program's line means.
fn said(line: &str) -> Option<Tried> {
    let (word, rest) = line.split_once(' ')?;
    match word {
        "fine" => {
            let took: Vec<f32> = rest.split(' ').map(|n| n.parse().ok()).collect::<Option<_>>()?;
            Some(Tried::Fine(took.try_into().ok()?))
        }
        "not" => Some(Tried::Not(rest.into())),
        "broke" => Some(Tried::Broke(rest.into())),
        "nothere" => Some(Tried::NotHere(rest.into())),
        _ => None,
    }
}

fn line_of(t: &Tried) -> String {
    let one_line = |s: &str| {
        let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        s[..s.floor_char_boundary(MOST_LINE - 64)].to_string()
    };
    match t {
        Tried::Fine([a, b, c]) => format!("fine {a} {b} {c}"),
        Tried::Not(why) => format!("not {}", one_line(why)),
        Tried::Broke(why) => format!("broke {}", one_line(why)),
        // These two are said by the game itself, never by the trial.
        Tried::Late(why) => format!("late {}", one_line(why)),
        Tried::Stopped => "stopped".into(),
        Tried::NotHere(why) => format!("nothere {}", one_line(why)),
    }
}

/// The program's whole work: `card` is its second argument. Returns its exit code.
pub fn serve(card: Option<&str>) -> i32 {
    let tried = tried(card);
    let done = io::stdout().write_all(format!("{}\n", line_of(&tried)).as_bytes()).and_then(|()| io::stdout().flush());
    i32::from(done.is_err())
}

fn tried(card: Option<&str>) -> Tried {
    let Some(card) = card.and_then(|c| c.parse::<Card>().ok()) else {
        return Tried::NotHere("the trial was told no graphics card".into());
    };
    let mut job = Vec::new();
    if let Err(e) = io::stdin().read_to_end(&mut job) {
        return Tried::NotHere(e.to_string());
    }
    let Some((shader, words)) = unpack(&job) else {
        return Tried::NotHere("the trial is of another version than the game".into());
    };
    match GpuContext::on_card(card) {
        Err(e) => Tried::NotHere(e.to_string()),
        // A pipe that is closed ends nothing here: whoever closed it ends this program.
        Ok(ctx) if writeln!(io::stdout(), "{OPEN}").and_then(|()| io::stdout().flush()).is_err() => {
            drop(ctx);
            Tried::NotHere("nobody listens to the trial".into())
        }
        Ok(ctx) => match try_out(ctx.clone(), shader, &words, Limits::default()) {
            Ok(took) => Tried::Fine(took),
            Err(why) if ctx.lost().is_some() => Tried::Broke(why),
            Err(why) => Tried::Not(why),
        },
    }
}

const HOWS: [How; 3] = [How::Colour, How::Values, How::Normal];

/// What a trial is given: numbers as four bytes with the lowest first, and the text to the end.
fn pack(s: &CustomShader, words: &[u32]) -> Vec<u8> {
    let how = |h: &How| HOWS.iter().position(|x| x == h).unwrap_or(0) as u32;
    let mut n = vec![VERSION, s.words, s.moves.into(), s.light.is_some().into(), s.light.unwrap_or(0)];
    n.push(s.images.len() as u32);
    n.extend(s.images.iter().map(how));
    n.push(words.len() as u32);
    n.extend(words);
    n.iter().flat_map(|n| n.to_le_bytes()).chain(s.text.bytes()).collect()
}

fn unpack(mut job: &[u8]) -> Option<(CustomShader, Vec<u32>)> {
    let mut number = || {
        let (n, rest) = job.split_first_chunk()?;
        job = rest;
        Some(u32::from_le_bytes(*n))
    };
    if number()? != VERSION {
        return None;
    }
    let (words, moves, lit, light) = (number()?, number()? == 1, number()? == 1, number()?);
    let images = (0..number()?).map(|_| HOWS.get(number()? as usize).copied()).collect::<Option<_>>()?;
    let given = (0..number()?).map(|_| number()).collect::<Option<_>>()?;
    let text = std::str::from_utf8(job).ok()?.to_string();
    Some((CustomShader { text, words, images, light: lit.then_some(light), moves }, given))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shader() -> CustomShader {
        CustomShader {
            text: "fn a() {}\n// ü".into(),
            words: 2,
            images: vec![How::Normal, How::Colour],
            light: Some(7),
            moves: true,
        }
    }

    #[test]
    fn a_job_comes_through_as_it_was() {
        let job = pack(&shader(), &[3, u32::MAX]);
        assert_eq!(unpack(&job), Some((shader(), vec![3, u32::MAX])));
        let numbers = job.len() - shader().text.len();
        (0..numbers).for_each(|n| assert_eq!(unpack(&job[..n]), None, "cut after {n}"));
        let mut other = job;
        other[0] ^= 1;
        assert_eq!(unpack(&other), None, "another version");
    }

    #[test]
    fn a_line_says_how_it_went() {
        for t in [
            Tried::Fine([0.5, 12.25, 3e6]),
            Tried::Not("no such function".into()),
            Tried::Broke("lost".into()),
            Tried::NotHere("no card".into()),
        ] {
            assert_eq!(said(&line_of(&t)), Some(t));
        }
        let long = Tried::Not(format!("a\nb\r{}", "ü".repeat(MOST_LINE)));
        let line = line_of(&long);
        assert!(line.starts_with("not a b ü") && line.len() < MOST_LINE, "one line, and all of it is read");
        for no in ["", "fine", "fine 1 2", "fine 1 2 3 4", "fine 1 2 x", "well 1"] {
            assert_eq!(said(no), None, "{no}");
        }
    }
}

//! An author's text read in a program of its own, `pe-shader-read`, which gives the finished shader back as plain data.
//!
//! - **Why:** naga can use up all memory or time on a short text before any check here sees it (lib.rs). There it costs the
//!   program its life and the player nothing: `pe-sandbox` starts it with limits on both, and with no file but the text.
//! - **The way there and back:** the text on its input; on its output the answer's length and the answer ([`answer`]),
//!   numbers as four bytes with the lowest first.
//! - **The answer is a stranger's** ([`crate::answer`]): the text could have taken the program over. So its lengths are
//!   limited before anything is kept, its inputs are checked as a commit's are, and its text is one that the game's own
//!   naga can read without its calls running deep.
//! - **What the game can't see** in it: whether the loops still pay for their turns, and whether a short constant would
//!   fill its memory when naga reads it again. naga has no unsafe code, so to take the program over a text would need a
//!   hole in Rust itself, and would then have won no more than a hung card or a full memory (@design-reviewer).

use std::io::{self, Read, Write};

use pe_world::shader::{ImageShape, ImageUse, Input, What};

use crate::scan::MAX_SOURCE;
use crate::{Fault, Finished, finish};

/// The longest word on what is wrong, bytes. naga repeats what the author wrote.
pub(crate) const MOST_WHY: usize = 4 << 10;
/// What an answer starts with: another version of the program than the game's isn't understood.
pub(crate) const VERSION: u32 = 1;

/// The program's whole work: reads a text and writes the answer.
pub fn serve(from: impl Read, mut to: impl Write) -> io::Result<()> {
    let mut text = Vec::new();
    // One more, so that a longer one is told so.
    from.take(MAX_SOURCE as u64 + 1).read_to_end(&mut text)?;
    let all = answer(&finish(&String::from_utf8_lossy(&text)));
    to.write_all(&(all.len() as u32).to_le_bytes())?;
    to.write_all(&all)?;
    to.flush()
}

/// The answer as bytes.
pub(crate) fn answer(done: &Result<Finished, Fault>) -> Vec<u8> {
    let mut out = Out(Vec::new());
    out.number(VERSION);
    match done {
        Err(f) => {
            [0, f.line, f.column].into_iter().for_each(|n| out.number(n));
            out.text(&f.what[..f.what.floor_char_boundary(MOST_WHY)]);
        }
        Ok(f) => {
            out.number(1);
            out.text(&f.about);
            out.number(f.inputs.len() as u32);
            f.inputs.iter().for_each(|i| out.input(i));
            [f.words, f.images, f.price, f.moves.into(), f.light.is_some().into(), f.light.unwrap_or(0)]
                .into_iter()
                .for_each(|n| out.number(n));
            out.text(&f.text);
        }
    }
    out.0
}

struct Out(Vec<u8>);

impl Out {
    fn number(&mut self, n: u32) {
        self.0.extend(n.to_le_bytes());
    }

    fn text(&mut self, s: &str) {
        self.number(s.len() as u32);
        self.0.extend(s.as_bytes());
    }

    fn numbers(&mut self, sort: u32, all: impl ExactSizeIterator<Item = u32>, range: Option<[u32; 2]>) {
        self.number(sort);
        self.number(all.len() as u32);
        all.for_each(|n| self.number(n));
        self.number(range.is_some().into());
        range.into_iter().flatten().for_each(|n| self.number(n));
    }

    fn input(&mut self, i: &Input) {
        self.text(&i.name);
        self.text(&i.about);
        match &i.what {
            What::F32 { default, color, range } => {
                let bits = default.iter().map(|x| x.to_bits());
                self.numbers(u32::from(*color), bits, range.map(|r| r.map(f32::to_bits)));
            }
            What::I32 { default, range } => {
                self.numbers(2, default.iter().map(|x| x.cast_unsigned()), range.map(|r| r.map(i32::cast_unsigned)));
            }
            What::U32 { default, range } => self.numbers(3, default.iter().copied(), *range),
            What::Bool { default } => self.numbers(4, default.iter().map(|x| u32::from(*x)), None),
            What::Image { read, shape } => {
                self.number(5);
                self.number(match read {
                    ImageUse::Color => 0,
                    ImageUse::Data => 1,
                    ImageUse::Normal => 2,
                });
                self.number(match shape {
                    ImageShape::Flat => 0,
                    ImageShape::Layers => 1,
                    ImageShape::Cube => 2,
                    ImageShape::Solid => 3,
                });
            }
        }
    }
}

#[cfg(feature = "host")]
pub use host::{Failed, read, read_within};

#[cfg(feature = "host")]
mod host {
    use std::fs::File;
    use std::path::Path;
    use std::sync::mpsc;
    use std::time::Duration;

    use pe_sandbox::{Limits, start};

    use super::*;
    use crate::MOST_WRITTEN;
    use crate::answer::Answer;

    /// The longest answer, bytes: the finished text and the inputs.
    const MOST_ANSWER: usize = MOST_WRITTEN + (1 << 20);
    /// How long reading a text may take [I]: a long one takes well under a second.
    const LONGEST: Duration = Duration::from_secs(10);
    /// 256 MiB of it is the room naga's calls may need (`STACK`), which Linux counts though it isn't used.
    const LIMITS: Limits = Limits { memory: 512 << 20, processors: 1 };

    /// Why there is no finished shader.
    #[derive(Clone, Debug, PartialEq)]
    pub enum Failed {
        /// The text is wrong there. It is on every machine.
        Text(Fault),
        /// It took more memory or time than it may, or the program broke on it. A machine that is very busy could come to
        /// this too, with a text that is right.
        Ended(String),
        /// Nothing could be read on this machine: why. It says nothing about the text.
        NotHere(String),
    }

    impl std::fmt::Display for Failed {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Failed::Text(fault) => fault.fmt(f),
                Failed::Ended(why) => f.write_str(why),
                Failed::NotHere(why) => write!(f, "shaders can't be read on this computer: {why}"),
            }
        }
    }

    /// Has `program`, the game's own `pe-shader-read`, read `text` in a sandbox. It waits for the answer, at most
    /// [`LONGEST`], so it belongs on a thread that may wait. One at a time: each takes a sandbox and half a gigabyte.
    pub fn read(program: &Path, text: &str) -> Result<Finished, Failed> {
        read_within(program, text, LONGEST)
    }

    /// [`read`] with another limit on its time, for the test of that.
    #[doc(hidden)]
    pub fn read_within(program: &Path, text: &str, longest: Duration) -> Result<Finished, Failed> {
        if text.len() > MAX_SOURCE {
            return Err(Failed::Text(crate::scan::fault_at(text, 0, "the text is longer than 256 KiB")));
        }
        let not_here = |e: &dyn std::fmt::Display| Failed::NotHere(e.to_string());
        let (theirs, mut ours) = io::pipe().map_err(|e| not_here(&e))?;
        #[cfg(windows)]
        let theirs = File::from(std::os::windows::io::OwnedHandle::from(theirs));
        #[cfg(unix)]
        let theirs = File::from(std::os::fd::OwnedFd::from(theirs));
        let mut child = start(program, &[], theirs, &LIMITS).map_err(|e| not_here(&e))?;
        let (Some(out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(Failed::NotHere("the program has no output".into()));
        };
        // Each on a thread that ends with the child: a pipe that is full or empty keeps whoever is at it.
        let text = text.as_bytes().to_vec();
        let threads = std::thread::Builder::new().spawn(move || drop(ours.write_all(&text)));
        let threads = threads.and(std::thread::Builder::new().spawn(move || drop(io::copy(&mut err, &mut io::sink()))));
        let (tell, told) = mpsc::channel();
        let threads = threads.and(std::thread::Builder::new().spawn(move || drop(tell.send(whole(out)))));
        threads.map_err(|e| not_here(&e))?;
        let answer = told.recv_timeout(longest);
        // It may have ended while something else still has its pipe, so its end is asked for apart from the answer.
        let ended = match &answer {
            Ok(Some(_)) => None,
            Ok(None) => child.wait(Duration::from_secs(1)).ok().flatten(),
            Err(_) => child.wait(Duration::ZERO).ok().flatten(),
        };
        child.kill();
        match answer {
            Ok(Some(all)) => Answer::check(&all)
                .ok_or_else(|| Failed::Ended("the shader's compiler gave an answer that isn't one".into()))?
                .map_err(Failed::Text),
            Err(_) if ended.is_none() => Err(Failed::Ended(format!(
                "reading it takes longer than {} s: use smaller constants",
                longest.as_secs()
            ))),
            _ => Err(Failed::Ended(format!(
                "reading it takes too much memory, or the shader's compiler failed on it: use smaller constants (code {})",
                ended.map_or("none".into(), |c| format!("{c:#x}"))
            ))),
        }
    }

    /// The whole answer, without waiting for the pipe's end; `None` if there is less of it, or it is too long.
    fn whole(mut out: File) -> Option<Vec<u8>> {
        let mut n = [0; 4];
        out.read_exact(&mut n).ok()?;
        let n = Some(u32::from_le_bytes(n) as usize).filter(|n| *n <= MOST_ANSWER)?;
        let mut all = Vec::new();
        out.take(n as u64).read_to_end(&mut all).ok()?;
        (all.len() == n).then_some(all)
    }
}

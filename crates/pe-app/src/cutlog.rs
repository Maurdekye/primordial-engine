//! The cut log (`PE_CUT_LOG`; the pull-ahead plan's 1.2, for M1's two-machine acceptance: "the demo's script, with
//! both machines' roots logged at every cut"). Off unless the variable names a file. Then [`crate::sim::Sim`] holds a
//! [`CutLog`], and each frame signature this machine passes writes one line. Off, a tick pays one branch on an empty
//! `Option`.
//!
//! The file starts with a `#` line, then has one `cut` line per frame signature, in the order the driver passed them:
//!
//! ```text
//! cut t=<s> line=<16 hex> height=<frame> frame=<n> root=<64 hex> result=signed
//! ```
//!
//! (M2 F6) No vote, no final cut: each frame signature this machine passes to agreement writes a `signed` line, with
//! the root it signed at that signature frame (height is the frame). Two machines' lines at one frame carry equal
//! roots when they are in step; agreement's pair states say whether they are.
//!
//! - `t` is host seconds since the log opened, as `--log`'s lines count. The `#` line gives the Unix time of the
//!   opening, so a line's Unix time is that plus `t`, and two machines' logs line up to within their clocks' offset.
//!   Lines match across machines by `line`, `height` and `frame`, not by `t`.
//! - `line` is the first 8 bytes of the signature's line, `root` the root signed at the frame, both in hex.
//!
//! Until F6's cut retirement (2026-12-17) the log also had one `cut` line per finalize result (`result=agreed`,
//! `result=diverged mine=<64 hex>`, `result=damaged`: `root` the root the cut was final with, `mine` this machine's
//! own); their writer went with it, and [`parse`] still reads them in older logs. Such a log holds only the cuts its
//! driver finalized (the newest final cut each tick), so a height missing from one log was skipped there, not a gap in
//! agreement.
//!
//! **Settling and pairs** (S1 on M2; @shader-lang's s1check.py parses these names exactly, so a change to them is
//! told to it first):
//!
//! ```text
//! settled t=<s> frame=<n> present=<n>
//! parts t=<s> frame=<n> present=<n> silent=<n> waits=<16 hex>:<why>,...|-
//! late t=<s> frame=<n> present=<n> first=<n>|- waits=<16 hex>:<why>,...|- of=<16 hex>:<n>:<n>|-,... without=<16 hex>+...|nobody:<n>|-,... us=<n>
//! came t=<s> present=<n> of=<16 hex>:<n>|-:<how many>:<ms>:<ms>:<ms>/<n>|-:<how many>:<ms>:<ms>:<ms>,...|-
//! pair t=<s> peer=<16 hex> state=<InStep|CatchingUp|Desynced|Unknown>
//! note t=<s> text=<the settling line, or ->
//! ```
//!
//! - `settled`: once a second of host time, this machine's settled frame (pe-agree's h) and its present.
//! - `pair`: each pair that includes this machine, when its state changes, and once when the pair is first seen.
//!   `peer` is the other member's key's first 8 bytes in hex.
//! - `parts` (a world of which everybody has a part, instead of `settled`): once a second, up to where its parts are known to
//!   fit (agreement.md 3b), how many members the others go on without, and whom it waits for and why, or `-`.
//! - `late` (the same worlds): every five seconds while settling is more than ten seconds behind, what tells the wait for statements from the one for actions
//!   ([`pe_seams::statement::HowFar`]). `first` is the oldest step that doesn't settle, with all it lacks. `of` names each player with up to where their actions are here, and the newest step they have
//!   stated. `without` says up to where the others fit without somebody. So settling without the statements of X would get to the lowest of `without=X` and all in `of`, and what is left from there to the
//!   present is the wait for actions. An upper bound: an earlier step at which two differ can still hold it up, and so can what the others guess and X might know better. `us` is what the look cost.
//! - `came` (the same worlds): every five seconds, how old each other player's actions were as they came ([`pe_seams::statement::Came`]): first those that name a place, and after the `/` the others.
//!   Of each the latest stamp that is really here, how many came, and how old they were in the middle, at nine of ten, and at most. A player whose PC is behind says only as far as their own world has come that
//!   all up to there was sent (`of` in the `late` line): that `came` names later stamps shows that the actions were here and only the word was missing.
//! - `note`: the settling line on the status ("Changes aren't settling: waiting on ...", crate::settling) when it
//!   changes, `-` when it goes away.
//!
//! **Rollbacks** (1.11; @coordinator-opus) go in the same file, one line each, so the self-test checker
//! reads them beside the cuts:
//!
//! ```text
//! rollback t=<s> to=<frame> depth=<n> present=<frame> changed=<frame>|- replay=<frame>|- at=[<author 8 hex>:<class>:<seq>,...] voided=[<author 8 hex>:<reason>,...]
//! ```
//!
//! - `to` is the keyframe the replica restored (S2's `Advance::rolled_back_to`), `depth` how many frames it had
//!   stepped past it, and `present` the clock's frame.
//! - The two causes, each `-` when it took no part (S2 v1.11; @design-reviewer's M1 on 6408fdbe):
//!   - `changed` is the frame whose entries agreement reported changed: a late entry, a void or a reorder. It is at or
//!     above `to`, since keyframes are a few frames apart (4 at 60 Hz, replica.md 4.1), except for a report below the
//!     replica's floor, which is stepped again from the floor.
//!   - `replay` is the commit frame of this machine's own code commit, whose prediction ended (logic.md 6.2a; n >= 2).
//!     It needs no late entry or void.
//! - `at` lists the entries agreement now holds at `changed` (`*` marks this machine's own), empty when `changed` is
//!   `-`. `voided` lists the voids agreement reported in the same tick. Together they say what the replica re-stepped
//!   for: a late entry at `changed`, a void, or the end of a prediction.
//! - A finalize's rebase onto the floor (replica.md 6.1) re-stepped the live history without a rollback, so it wrote
//!   no line (gone with F6's cut retirement, 2026-12-17).
//!
//! [`parse_rollbacks`] reads the lines back.
//!
//! The log flushes at least once a second of host time while the simulation runs, since [`CutLog::poll`] runs every
//! tick, even when no cut follows a line (as in a split), and when it is dropped. A write error is dropped: the log
//! never stops the simulation.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use pe_seams::{Hash, HostTime};

/// How often the log flushes, in host nanoseconds.
const FLUSH_NS: i64 = 1_000_000_000;

/// The cut log's sink and its clock.
pub struct CutLog {
    out: BufWriter<Box<dyn Write + Send>>,
    /// The host time the log opened at: `t` counts from it.
    opened: HostTime,
    /// When the log last flushed.
    flushed: Option<HostTime>,
    /// Whether a line was written since then.
    unflushed: bool,
    /// Lines written.
    lines: u64,
}

impl CutLog {
    /// The log `PE_CUT_LOG` names, if any, opened at host time `now`.
    pub fn from_env(now: HostTime) -> Option<std::io::Result<(CutLog, String)>> {
        let path = std::env::var_os("PE_CUT_LOG").filter(|p| !p.is_empty())?;
        let shown = Path::new(&path).display().to_string();
        Some(CutLog::create(Path::new(&path), now).map(|l| (l, shown)))
    }

    /// A new log in a new file at `path`, opened at host time `now` (an existing file is refused, as `--log` and
    /// `PE_TICK_TRACE` refuse one).
    pub fn create(path: &Path, now: HostTime) -> std::io::Result<CutLog> {
        let file: File = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
        CutLog::to_writer(Box::new(file), now)
    }

    /// A log written to `out` (a file, or a buffer in tests), opened at host time `now`.
    pub fn to_writer(out: Box<dyn Write + Send>, now: HostTime) -> std::io::Result<CutLog> {
        let mut out = BufWriter::new(out);
        let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        writeln!(
            out,
            "# pe-app cut log, opened at Unix time {:.3}: one `cut` line per final cut this machine finalized; t is the \
             seconds since then",
            unix.as_secs_f64()
        )?;
        out.flush()?;
        Ok(CutLog { out, opened: now, flushed: None, unflushed: false, lines: 0 })
    }

    /// Lines written so far.
    pub fn lines(&self) -> u64 {
        self.lines
    }

    /// (M2 F6) A frame signature this machine passed to agreement: its frame and the root it signed there.
    pub fn record_signed(&mut self, now: HostTime, line: pe_seams::LineId, frame: pe_seams::Frame, root: &Hash) {
        let _ = self.try_signed(now, line, frame, root);
    }

    fn try_signed(
        &mut self,
        now: HostTime,
        line: pe_seams::LineId,
        frame: pe_seams::Frame,
        root: &Hash,
    ) -> std::io::Result<()> {
        let t = now.0.saturating_sub(self.opened.0) as f64 / 1e9;
        let line: String = line.0.0[..8].iter().map(|b| format!("{b:02x}")).collect();
        writeln!(self.out, "cut t={t:.3} line={line} height={} frame={} root={root} result=signed", frame.0, frame.0)?;
        self.lines += 1;
        self.unflushed = true;
        self.poll(now);
        Ok(())
    }

    /// Flushes the lines written since the last flush once a second of host time has passed since it (the first line
    /// at once). The simulation thread calls it every tick, so a line reaches the file within about a second even when
    /// no cut follows it.
    pub fn poll(&mut self, now: HostTime) {
        if self.unflushed && self.flushed.is_none_or(|f| now.0.saturating_sub(f.0) >= FLUSH_NS) {
            self.flushed = Some(now);
            self.flush();
        }
    }

    /// One rollback at `now` (1.11), as the module's doc gives its line.
    pub fn rollback(&mut self, now: HostTime, r: &RollbackLine) {
        let t = now.0.saturating_sub(self.opened.0) as f64 / 1e9;
        let frame = |f: Option<u64>| f.map_or_else(|| "-".to_string(), |f| f.to_string());
        let wrote = writeln!(
            self.out,
            "rollback t={t:.3} to={} depth={} present={} changed={} replay={} at=[{}] voided=[{}]",
            r.to,
            r.depth,
            r.present,
            frame(r.changed),
            frame(r.replay),
            r.at.join(","),
            r.voided.join(",")
        );
        if wrote.is_ok() {
            self.lines += 1;
            self.unflushed = true;
            self.poll(now);
        }
    }

    /// (S1, M2) This machine's settled frame and its present at `now`: [`crate::sim::Sim`] writes one a second.
    pub fn settled(&mut self, now: HostTime, frame: pe_seams::Frame, present: pe_seams::Frame) {
        let t = now.0.saturating_sub(self.opened.0) as f64 / 1e9;
        let wrote = writeln!(self.out, "settled t={t:.3} frame={} present={}", frame.0, present.0);
        self.wrote(now, wrote.is_ok());
    }

    /// (Regions, step 4a) Up to where the parts of the world fit, with how many members left out who are silent, and whom it
    /// waits for.
    pub fn parts(
        &mut self,
        now: HostTime,
        [frame, present]: [pe_seams::Frame; 2],
        silent: usize,
        waits: &[(pe_seams::MemberKey, &str)],
    ) {
        let t = now.0.saturating_sub(self.opened.0) as f64 / 1e9;
        let hex = |m: &pe_seams::MemberKey| m.0[..8].iter().map(|b| format!("{b:02x}")).collect::<String>();
        let waits: Vec<String> = waits.iter().map(|(m, why)| format!("{}:{why}", hex(m))).collect();
        let waits = if waits.is_empty() { "-".to_string() } else { waits.join(",") };
        let at = format!("frame={} present={}", frame.0, present.0);
        let wrote = writeln!(self.out, "parts t={t:.3} {at} silent={silent} waits={waits}");
        self.wrote(now, wrote.is_ok());
    }

    /// How old the others' actions were as they came, at `hz` frames a second.
    pub fn came(&mut self, now: HostTime, present: pe_seams::Frame, hz: u64, all: &[pe_seams::statement::Came]) {
        let t = now.0.saturating_sub(self.opened.0) as f64 / 1e9;
        let so = |c: &pe_seams::statement::CameSo| {
            let newest = c.newest.map_or_else(|| "-".to_string(), |f| f.0.to_string());
            let last = c.ages.len().saturating_sub(1);
            let ms = |of_ten: usize| c.ages.get(last * of_ten / 10).map_or(0, |n| n * 1_000 / hz.max(1) as i64);
            format!("{newest}:{}:{}:{}:{}", c.ages.len(), ms(5), ms(9), ms(10))
        };
        let one = |c: &pe_seams::statement::Came| {
            let who: String = c.who.0[..8].iter().map(|b| format!("{b:02x}")).collect();
            format!("{who}:{}/{}", so(&c.placed), so(&c.others))
        };
        let of = if all.is_empty() { "-".to_string() } else { all.iter().map(one).collect::<Vec<_>>().join(",") };
        let wrote = writeln!(self.out, "came t={t:.3} present={} of={of}", present.0);
        self.wrote(now, wrote.is_ok());
    }

    /// How far actions and statements are, each by itself. `us`: how long it took to find out.
    pub fn late(
        &mut self,
        now: HostTime,
        [frame, present]: [pe_seams::Frame; 2],
        far: &pe_seams::statement::HowFar,
        us: u64,
    ) {
        let t = now.0.saturating_sub(self.opened.0) as f64 / 1e9;
        let hex = |m: &pe_seams::MemberKey| m.0[..8].iter().map(|b| format!("{b:02x}")).collect::<String>();
        let list = |all: Vec<String>| if all.is_empty() { "-".to_string() } else { all.join(",") };
        let at = |f: Option<pe_seams::Frame>| f.map_or_else(|| "-".to_string(), |f| f.0.to_string());
        let first = far.first.as_ref();
        let waits = list(first.into_iter().flat_map(|w| &w.1).map(|(m, why)| format!("{}:{why}", hex(m))).collect());
        let of =
            list(far.of.iter().map(|(m, acts, stated)| format!("{}:{}:{}", hex(m), acts.0, at(*stated))).collect());
        let names = |but: &[pe_seams::MemberKey]| match but {
            [] => "nobody".to_string(),
            all => all.iter().map(hex).collect::<Vec<_>>().join("+"),
        };
        let without = list(far.without.iter().map(|(but, f)| format!("{}:{}", names(but), at(*f))).collect());
        let wrote = writeln!(
            self.out,
            "late t={t:.3} frame={} present={} first={} waits={waits} of={of} without={without} us={us}",
            frame.0,
            present.0,
            at(first.map(|w| w.0)),
        );
        self.wrote(now, wrote.is_ok());
    }

    /// (S1, M2) A pair of this machine's with `peer` read `state` at `now` (`InStep`, `CatchingUp`, `Desynced` or
    /// `Unknown`): written when it changes, and once for each pair when it is first seen.
    pub fn pair(&mut self, now: HostTime, peer: &pe_seams::MemberKey, state: &str) {
        let t = now.0.saturating_sub(self.opened.0) as f64 / 1e9;
        let peer: String = peer.0[..8].iter().map(|b| format!("{b:02x}")).collect();
        let wrote = writeln!(self.out, "pair t={t:.3} peer={peer} state={state}");
        self.wrote(now, wrote.is_ok());
    }

    /// (S1, M2) The settling line shown to the player changed at `now` (crate::settling): its text, or `-` when it
    /// went away. Line breaks in it are written as spaces, so each note stays one line.
    pub fn note(&mut self, now: HostTime, text: Option<&str>) {
        let t = now.0.saturating_sub(self.opened.0) as f64 / 1e9;
        let text = text.map_or_else(|| "-".to_string(), |s| s.replace(['\n', '\r'], " "));
        let wrote = writeln!(self.out, "note t={t:.3} text={text}");
        self.wrote(now, wrote.is_ok());
    }

    fn wrote(&mut self, now: HostTime, ok: bool) {
        if ok {
            self.lines += 1;
            self.unflushed = true;
            self.poll(now);
        }
    }

    /// Writes out what is buffered.
    pub fn flush(&mut self) {
        self.unflushed = false;
        let _ = self.out.flush();
    }
}

impl Drop for CutLog {
    fn drop(&mut self) {
        self.flush();
    }
}

/// One `cut` line read back, for tests and checkers in Rust.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CutLine {
    pub line: String,
    pub height: u64,
    pub frame: u64,
    pub root: String,
    /// `signed`; in logs from before F6's cut retirement also `agreed`, `diverged` or `damaged`.
    pub result: String,
    /// A `diverged` line's own root.
    pub mine: Option<String>,
}

/// The `cut` lines of a log's text; other lines are skipped.
pub fn parse(text: &str) -> Vec<CutLine> {
    text.lines()
        .filter(|l| l.starts_with("cut "))
        .filter_map(|l| {
            let field = |k: &str| {
                l.split_whitespace()
                    .find_map(|w| w.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
                    .map(str::to_string)
            };
            Some(CutLine {
                line: field("line")?,
                height: field("height")?.parse().ok()?,
                frame: field("frame")?.parse().ok()?,
                root: field("root")?,
                result: field("result")?,
                mine: field("mine"),
            })
        })
        .collect()
}

/// One `rollback` line (1.11), as [`CutLog::rollback`] writes it and [`parse_rollbacks`] reads it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RollbackLine {
    /// The keyframe restored.
    pub to: u64,
    /// How many frames the replica had stepped past `to`.
    pub depth: u64,
    pub present: u64,
    /// The frame whose entries changed, if a change took part.
    pub changed: Option<u64>,
    /// The commit frame of this machine's own code commit whose prediction ended, if that took part.
    pub replay: Option<u64>,
    /// The entries at `changed`, `<author 8 hex>:<class>:<seq>`, a `*` before this machine's own.
    pub at: Vec<String>,
    /// `<author 8 hex>:<reason>`.
    pub voided: Vec<String>,
}

/// The `rollback` lines of a log's text; other lines are skipped.
pub fn parse_rollbacks(text: &str) -> Vec<RollbackLine> {
    let list = |l: &str, k: &str| -> Option<Vec<String>> {
        let inside = l.split(&format!(" {k}=[")).nth(1)?.split(']').next()?;
        Some(inside.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect())
    };
    text.lines()
        .filter(|l| l.starts_with("rollback "))
        .filter_map(|l| {
            let raw = |k: &str| l.split_whitespace().find_map(|w| w.strip_prefix(k).and_then(|v| v.strip_prefix('=')));
            let field = |k: &str| raw(k)?.parse().ok();
            // `-`, or a frame.
            let cause = |k: &str| -> Option<Option<u64>> {
                match raw(k)? {
                    "-" => Some(None),
                    v => v.parse().ok().map(Some),
                }
            };
            Some(RollbackLine {
                to: field("to")?,
                depth: field("depth")?,
                present: field("present")?,
                changed: cause("changed")?,
                replay: cause("replay")?,
                at: list(l, "at")?,
                voided: list(l, "voided")?,
            })
        })
        .collect()
}

/// A writer that tests read back.
#[cfg(test)]
pub(crate) mod test_util {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    pub struct Shared(pub Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("the buffer").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Shared {
        pub fn text(&self) -> String {
            String::from_utf8(self.0.lock().expect("the buffer").clone()).expect("utf-8")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::Shared;
    use super::*;
    use pe_seams::{Frame, LineId};

    const LINE: LineId = LineId(Hash([0xab; 32]));

    /// The finalize results' lines of a log from before F6's cut retirement still parse (their writer is gone).
    #[test]
    fn older_logs_finalize_result_lines_still_parse() {
        let r = "01".repeat(32);
        let mine = "02".repeat(32);
        let text = [
            "# pe-app cut log, opened at Unix time 1.000".to_string(),
            format!("cut t=1.000 line=abababababababab height=1 frame=6 root={r} result=agreed"),
            format!("cut t=1.250 line=abababababababab height=2 frame=12 root={r} result=diverged mine={mine}"),
            format!("cut t=1.500 line=abababababababab height=3 frame=18 root={r} result=damaged"),
        ]
        .join("\n");
        let parsed = parse(&text);
        assert_eq!(parsed.len(), 3);
        assert_eq!((parsed[1].height, parsed[1].frame, parsed[1].result.as_str()), (2, 12, "diverged"));
        assert_eq!(parsed[1].mine.as_deref(), Some(mine.as_str()));
        assert_eq!(parsed[0].mine, None);
        assert_eq!((parsed[2].height, parsed[2].result.as_str()), (3, "damaged"));
    }

    /// (S1, M2) The settled, pair and note lines, in the names s1check.py parses.
    #[test]
    fn settled_pair_and_note_lines_read_as_the_checker_parses_them() {
        let buf = Shared::default();
        let mut log = CutLog::to_writer(Box::new(buf.clone()), HostTime(0)).expect("a log");
        log.settled(HostTime(1_500_000_000), pe_seams::Frame(84), pe_seams::Frame(90));
        log.pair(HostTime(2_000_000_000), &pe_seams::MemberKey([0xab; 32]), "CatchingUp");
        log.note(HostTime(2_500_000_000), Some("Changes aren't settling: waiting on Player abab.\nmore"));
        log.note(HostTime(3_000_000_000), None);
        drop(log);
        let text = buf.text();
        let lines: Vec<&str> = text.lines().skip(1).collect();
        assert_eq!(
            lines,
            [
                "settled t=1.500 frame=84 present=90",
                "pair t=2.000 peer=abababababababab state=CatchingUp",
                "note t=2.500 text=Changes aren't settling: waiting on Player abab. more",
                "note t=3.000 text=-",
            ]
        );
        assert!(parse(&text).is_empty(), "they aren't cut lines");
    }

    /// What tells the wait for statements from the one for actions, on one line.
    #[test]
    fn the_line_on_how_far_all_are_names_each_by_themselves() {
        let buf = Shared::default();
        let mut log = CutLog::to_writer(Box::new(buf.clone()), HostTime(0)).expect("a log");
        let [a, b] = [1, 2].map(|n| pe_seams::MemberKey([n; 32]));
        let far = pe_seams::statement::HowFar {
            first: Some((Frame(120), vec![(b, "actions"), (b, "unstated")])),
            of: vec![(a, Frame(900), Some(Frame(840))), (b, Frame(300), None)],
            without: vec![(vec![], None), (vec![b], Some(Frame(840))), (vec![a, b], Some(Frame(600)))],
        };
        log.late(HostTime(1_500_000_000), [Frame(60), Frame(910)], &far, 70);
        log.late(HostTime(2_000_000_000), [Frame(60), Frame(940)], &Default::default(), 5);
        let placed = pe_seams::statement::CameSo { newest: Some(Frame(930)), ages: (-3..=60).collect() };
        let came = pe_seams::statement::Came { who: b, placed, others: Default::default() };
        log.came(HostTime(2_500_000_000), Frame(970), 60, &[came]);
        log.came(HostTime(3_000_000_000), Frame(1_000), 60, &[]);
        drop(log);
        let [a, b] = ["0101010101010101", "0202020202020202"];
        let first = format!(
            "late t=1.500 frame=60 present=910 first=120 waits={b}:actions,{b}:unstated of={a}:900:840,{b}:300:- \
             without=nobody:-,{b}:840,{a}+{b}:600 us=70"
        );
        let second = "late t=2.000 frame=60 present=940 first=- waits=- of=- without=- us=5";
        // By itself, or a scan of the sources takes the numbers for an address.
        let half = 466;
        let third = format!("came t=2.500 present=970 of={b}:930:64:{half}:883:1000/-:0:0:0:0");
        let fourth = "came t=3.000 present=1000 of=-";
        assert_eq!(buf.text().lines().skip(1).collect::<Vec<_>>(), [first.as_str(), second, &third, fourth]);
    }

    #[test]
    fn the_log_flushes_once_a_second_and_when_dropped() {
        let buf = Shared::default();
        let ms = |v: i64| HostTime(v * 1_000_000);
        let mut log = CutLog::to_writer(Box::new(buf.clone()), ms(0)).expect("a log");
        let root = Hash([1; 32]);
        // The first line flushes (nothing had), the next within the second doesn't, one a second later does.
        log.record_signed(ms(0), LINE, Frame(6), &root);
        assert_eq!(parse(&buf.text()).len(), 1);
        log.record_signed(ms(400), LINE, Frame(12), &root);
        assert_eq!(parse(&buf.text()).len(), 1, "buffered within the second");
        log.record_signed(ms(1000), LINE, Frame(18), &root);
        assert_eq!(parse(&buf.text()).len(), 3);
        // With no cut after it (as in a split), a line still goes out a second after the last flush: the tick polls.
        log.record_signed(ms(1100), LINE, Frame(24), &root);
        log.poll(ms(1900));
        assert_eq!(parse(&buf.text()).len(), 3, "buffered within the second");
        log.poll(ms(2000));
        assert_eq!(parse(&buf.text()).len(), 4, "the tick's poll flushed it");
        // A line after a quiet second goes out at once.
        log.record_signed(ms(3500), LINE, Frame(30), &root);
        assert_eq!(parse(&buf.text()).len(), 5);
        log.record_signed(ms(3600), LINE, Frame(36), &root);
        drop(log);
        assert_eq!(parse(&buf.text()).len(), 6, "dropped: flushed");
    }

    #[test]
    fn a_rollback_writes_its_line_beside_the_cuts() {
        let buf = Shared::default();
        let mut log = CutLog::to_writer(Box::new(buf.clone()), HostTime(0)).expect("a log");
        log.record_signed(HostTime(1_000_000_000), LINE, Frame(6), &Hash([1; 32]));
        let strings = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // A late entry at 42, restored from the keyframe at 40.
        let late = RollbackLine {
            to: 40,
            depth: 3,
            present: 44,
            changed: Some(42),
            replay: None,
            at: strings(&["0a0b0c0d:Input:7", "*01020304:Input:9"]),
            voided: strings(&["0a0b0c0d:Late"]),
        };
        // The end of this machine's own prediction, from its commit at 48: no entry changed.
        let replay =
            RollbackLine { to: 48, depth: 4, present: 52, changed: None, replay: Some(48), at: vec![], voided: vec![] };
        log.rollback(HostTime(1_500_000_000), &late);
        log.rollback(HostTime(2_000_000_000), &replay);
        drop(log);
        let text = buf.text();
        assert!(
            text.contains(
                "rollback t=1.500 to=40 depth=3 present=44 changed=42 replay=- \
                 at=[0a0b0c0d:Input:7,*01020304:Input:9] voided=[0a0b0c0d:Late]"
            ),
            "{text}"
        );
        assert!(
            text.contains("rollback t=2.000 to=48 depth=4 present=52 changed=- replay=48 at=[] voided=[]"),
            "{text}"
        );
        assert_eq!(parse(&text).len(), 1, "cut lines unchanged");
        assert_eq!(parse_rollbacks(&text), vec![late, replay]);
    }

    #[test]
    fn an_existing_file_is_refused() {
        // Beside the test executable, as the tick trace's test does, not in the system's temp folder.
        let exe = std::env::current_exe().expect("the test executable");
        let path = exe.parent().expect("its folder").join(format!("pe-cut-log-test-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let first = CutLog::create(&path, HostTime(0)).expect("a new file");
        drop(first);
        assert!(CutLog::create(&path, HostTime(0)).is_err(), "an existing file is refused");
        let _ = std::fs::remove_file(&path);
    }
}

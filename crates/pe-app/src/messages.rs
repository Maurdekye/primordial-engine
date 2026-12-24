//! Short messages between friends (the user, 2026-12-22: "Yes, messages after the keyboard"; design: @gnosarium-ux). Adding
//! someone lets them write to this player, not the other way round: a game takes only what players on its own list wrote.
//!
//! - **Over the line** they are part of what a game says to a friend all the time over their standing connection
//!   (crate::standing), of which only the newest matters: the messages the other hasn't confirmed, the oldest first, and
//!   the number of the last one received ([`Mail::block`]). So none is lost or doubled when a statement is replaced or the
//!   link drops.
//! - **A series:** one side's messages to one person are numbered, under a random name kept with them. A game that forgot
//!   its numbers starts another series, which the other side takes from its beginning, and a confirmation names the series
//!   it is about.
//! - **A mark:** a data folder that came back from a backup, or that two PCs write from, gives a number out twice. So every
//!   message has a random mark, and a confirmation names the last number and its mark. If that isn't what this side gave
//!   the number to, it starts another series too ([`Talk::restart`]). And whoever is told a number they have under another
//!   mark takes nothing of it until then. The mark stays with a message, so one that comes again is known by it.
//! - **Written first:** what is said comes from what is on the disk, so nothing is confirmed that a crash could still take,
//!   and a number once given out is never given again.
//! - **Waiting:** a message stays on the sender's PC until it is confirmed. It can be taken back until it went out once.
//! - **The files:** `messages/<key>.json` beside the friends list, one for each person, the last [`KEPT`] messages, for this
//!   machine's player only. One that can't be read is left as it is, and nothing is taken from that person meanwhile.
//! - **No text and no name in any log.** [`Message`] and what holds it print none.

use std::collections::BTreeSet;
use std::collections::btree_map::{BTreeMap, Entry};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pe_render::notices::StatusLine;
use pe_seams::MemberKey;
use serde_json::{Value, json};

use crate::recent::{hex32, unhex32};

/// The folder's name in the data folder.
pub const FOLDER: &str = "messages";
/// The longest message, in characters.
pub const MOST_CHARS: usize = 160;
/// The messages kept with one person, both sides' together.
pub const KEPT: usize = 200;
/// The most that wait for one person.
pub const MOST_WAITING: usize = 20;
/// The most bytes they take of what is said to one person.
pub const MAX_BLOCK: usize = 4096;
/// The largest file read: [`KEPT`] of the longest messages are well below it.
const MAX_FILE: u64 = 1 << 20;

/// How a block begins. No status card does ([`pe_net_crypto::status::MAGIC`]), so a build without messages takes it for a
/// card it can't read and passes over it.
const MAGIC: [u8; 4] = *b"PEm1";
/// A block's bytes before its messages, and each message's beside its text.
const HEAD: usize = 4 + 5 * 8;
const EACH: usize = 8 + 8 + 8 + 2;
/// How many of one person's series are remembered, for a player who writes from two PCs in turn.
const SERIES_KEPT: usize = 4;

type Series = [u8; 8];
type Mark = [u8; 8];

/// One message.
#[derive(Clone, PartialEq, Eq)]
pub struct Message {
    /// This player wrote it.
    pub mine: bool,
    n: u64,
    mark: Mark,
    /// When, by its sender's clock (unix s), never later than it got here.
    pub at_unix: u64,
    pub text: String,
    /// This player's, and not confirmed yet.
    pub waiting: bool,
    /// It was said once, so it may have got there.
    out: bool,
    /// Theirs, and not looked at yet.
    new: bool,
}

/// Never the text: logs are shared.
impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Message({}, mine {}, waiting {})", self.n, self.mine, self.waiting)
    }
}

impl Message {
    /// Whether it can still be taken back.
    pub fn held(&self) -> bool {
        self.waiting && !self.out
    }

    pub fn number(&self) -> u64 {
        self.n
    }

    fn size(&self) -> usize {
        EACH + self.text.len()
    }

    #[cfg(test)]
    pub fn test(mine: bool, n: u64, at_unix: u64, text: &str, waiting: bool) -> Message {
        Message { mine, n, mark: n.to_be_bytes(), at_unix, text: text.into(), waiting, out: false, new: false }
    }
}

/// What was received of one series.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Got {
    series: Series,
    up_to: u64,
    /// The marks of the last ones, the newest last: as many as may wait, so all that can come again.
    marks: Vec<Mark>,
}

/// Everything kept of one person's.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Talk {
    /// This player's series, and the last number given out in it.
    mine: Series,
    last: u64,
    /// The last of this player's they confirmed, and its mark; zeros for none.
    confirmed: (u64, Mark),
    /// Theirs, the one heard last at the end.
    theirs: Vec<Got>,
    list: Vec<Message>,
}

impl Talk {
    fn new() -> Result<Talk, String> {
        Ok(Talk { mine: random()?, last: 0, confirmed: Default::default(), theirs: Vec::new(), list: Vec::new() })
    }

    /// Another series, with what still waits in it. None of that is lost, and what they have already they know by its mark.
    fn restart(&mut self) -> Result<(), String> {
        (self.mine, self.last, self.confirmed) = (random()?, 0, Default::default());
        for m in self.list.iter_mut().filter(|m| m.waiting) {
            self.last += 1;
            m.n = self.last;
        }
        Ok(())
    }

    fn push(&mut self, m: Message) {
        self.list.push(m);
        // The oldest go, but none that still waits.
        while self.list.len() > KEPT {
            let at = self.list.iter().position(|m| !m.waiting).unwrap_or(0);
            self.list.remove(at);
        }
    }

    /// Those to say now: the oldest that wait, as many as a block holds.
    fn next(&self) -> impl Iterator<Item = &Message> {
        let mut room = MAX_BLOCK - HEAD;
        self.list.iter().filter(|m| m.waiting).take_while(move |m| {
            let fits = m.size() <= room;
            room = room.saturating_sub(m.size());
            fits
        })
    }

    /// What `block` changes: which of this player's messages they have, and if `friend`, what they wrote. Whether anything
    /// did, and whether something new is there to read.
    fn hear(&mut self, block: &Block, friend: bool, now_unix: u64) -> (bool, bool) {
        let (mut changed, mut news) = (false, false);
        let has = block.has_up_to;
        if block.has == Some(self.mine) && has != (0, Mark::default()) && has != self.confirmed {
            if self.list.iter().any(|m| m.waiting && m.out && (m.n, m.mark) == has) {
                (self.confirmed, changed) = (has, true);
                self.list.iter_mut().filter(|m| m.waiting && m.out && m.n <= has.0).for_each(|m| m.waiting = false);
            } else {
                // Not what this side gave that number to, or something it knows nothing of any more.
                changed = self.restart().is_ok();
            }
        }
        if !friend || block.list.is_empty() {
            return (changed, news);
        }
        match self.theirs.iter().position(|g| g.series == block.series) {
            Some(i) if i + 1 == self.theirs.len() => {}
            Some(i) => {
                changed = true;
                self.theirs[i..].rotate_left(1);
            }
            None => {
                changed = true;
                self.theirs.push(Got { series: block.series, up_to: 0, marks: Vec::new() });
                if self.theirs.len() > SERIES_KEPT {
                    self.theirs.remove(0);
                }
            }
        }
        let known: BTreeSet<Mark> = self.theirs.iter().flat_map(|g| g.marks.iter().copied()).collect();
        let Some(got) = self.theirs.last_mut() else { return (changed, news) };
        // A number that is here under another mark: they gave it out twice. Taking the later ones would confirm this one too.
        if block.list.iter().any(|m| m.n <= got.up_to && !got.marks.contains(&m.mark)) {
            return (changed, news);
        }
        let mut new = Vec::new();
        for m in &block.list {
            if m.n <= got.up_to {
                continue;
            }
            (got.up_to, changed) = (m.n, true);
            got.marks.push(m.mark);
            if got.marks.len() > MOST_WAITING {
                got.marks.remove(0);
            }
            let text = crate::player_name::tidy(&m.text, MOST_CHARS).filter(|_| !known.contains(&m.mark));
            new.extend(text.map(|text| Message {
                mine: false,
                n: m.n,
                mark: m.mark,
                at_unix: m.at.min(now_unix),
                text,
                waiting: false,
                out: false,
                new: true,
            }));
        }
        for m in new {
            self.push(m);
            news = true;
        }
        (changed, news)
    }

    fn to_text(&self) -> String {
        let one = |m: &Message| {
            json!({"mine": m.mine, "n": m.n, "mark": hex(&m.mark), "at": m.at_unix, "text": m.text,
                "waiting": m.waiting, "out": m.out, "new": m.new})
        };
        let list: Vec<Value> = self.list.iter().map(one).collect();
        let got = |g: &Got| json!({"series": hex(&g.series), "up_to": g.up_to, "marks": g.marks.iter().map(hex).collect::<Vec<_>>()});
        let theirs: Vec<Value> = self.theirs.iter().map(got).collect();
        json!({"version": 1, "mine": hex(&self.mine), "last": self.last, "confirmed": self.confirmed.0,
            "confirmed_mark": hex(&self.confirmed.1), "theirs": theirs, "list": list})
        .to_string()
    }

    /// `None` for anything that isn't whole.
    fn from_text(text: &str) -> Option<Talk> {
        let v: Value = serde_json::from_str(text).ok()?;
        if v["version"].as_u64()? != 1 {
            return None;
        }
        let one = |m: &Value| {
            Some(Message {
                mine: m["mine"].as_bool()?,
                n: m["n"].as_u64()?,
                mark: unhex(m["mark"].as_str()?)?,
                at_unix: m["at"].as_u64()?,
                text: m["text"].as_str()?.to_string(),
                waiting: m["waiting"].as_bool()?,
                out: m["out"].as_bool()?,
                new: m["new"].as_bool()?,
            })
        };
        let got = |g: &Value| {
            let marks = g["marks"].as_array()?.iter().map(|m| unhex(m.as_str()?)).collect::<Option<_>>()?;
            Some(Got { series: unhex(g["series"].as_str()?)?, up_to: g["up_to"].as_u64()?, marks })
        };
        Some(Talk {
            mine: unhex(v["mine"].as_str()?)?,
            last: v["last"].as_u64()?,
            confirmed: (v["confirmed"].as_u64()?, unhex(v["confirmed_mark"].as_str()?)?),
            theirs: v["theirs"].as_array()?.iter().map(got).collect::<Option<_>>()?,
            list: v["list"].as_array()?.iter().map(one).collect::<Option<_>>()?,
        })
    }
}

/// A series' name, or a message's mark.
fn random() -> Result<[u8; 8], String> {
    let mut b = [0; 8];
    pe_net_crypto::random::os().fill(&mut b).map_err(|_| "this PC gave no random numbers".to_string())?;
    Ok(b)
}

fn hex(s: &[u8; 8]) -> String {
    s.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<[u8; 8]> {
    let digits = s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit());
    u64::from_str_radix(s, 16).ok().filter(|_| digits).map(u64::to_be_bytes)
}

/// A message as it is said.
struct Said {
    n: u64,
    mark: Mark,
    at: u64,
    text: String,
}

/// What one side says of its messages (module doc).
struct Block {
    /// The series of the other's that was heard last, and the last number received in it with its mark.
    has: Option<Series>,
    has_up_to: (u64, Mark),
    /// This side's series and messages.
    series: Series,
    list: Vec<Said>,
}

impl Block {
    /// How a block begins; the other's series (zeros for none), its last number and that one's mark; this series and how many
    /// messages; each one's number, mark, time, length (2 bytes) and text. All numbers big-endian.
    fn encode(&self) -> Vec<u8> {
        let mut b = MAGIC.to_vec();
        b.extend(self.has.unwrap_or_default());
        b.extend(self.has_up_to.0.to_be_bytes());
        b.extend(self.has_up_to.1);
        b.extend(self.series);
        b.extend((self.list.len() as u64).to_be_bytes());
        for Said { n, mark, at, text } in &self.list {
            b.extend(n.to_be_bytes());
            b.extend(mark);
            b.extend(at.to_be_bytes());
            b.extend((text.len() as u16).to_be_bytes());
            b.extend(text.as_bytes());
        }
        b
    }

    fn decode(b: &[u8]) -> Option<Block> {
        fn take<const N: usize>(b: &mut &[u8]) -> Option<[u8; N]> {
            let (head, rest) = b.split_first_chunk::<N>()?;
            *b = rest;
            Some(*head)
        }
        if b.len() > MAX_BLOCK {
            return None;
        }
        let mut b = b.strip_prefix(&MAGIC)?;
        let has = Some(take::<8>(&mut b)?).filter(|s| *s != Series::default());
        let has_up_to = (u64::from_be_bytes(take(&mut b)?), take(&mut b)?);
        let series = take(&mut b)?;
        let mut list = Vec::new();
        for _ in 0..u64::from_be_bytes(take(&mut b)?) {
            let (n, mark) = (u64::from_be_bytes(take(&mut b)?), take(&mut b)?);
            let at = u64::from_be_bytes(take(&mut b)?);
            let long = usize::from(u16::from_be_bytes(take(&mut b)?));
            let (text, rest) = b.split_at_checked(long)?;
            list.push(Said { n, mark, at, text: String::from_utf8(text.to_vec()).ok()? });
            b = rest;
        }
        b.is_empty().then_some(Block { has, has_up_to, series, list })
    }
}

/// Whether `record`, one of those somebody said beside their cards, is their messages.
pub fn is_block(record: &[u8]) -> bool {
    record.starts_with(&MAGIC)
}

/// One person's, in memory and as the disk has it.
struct Kept {
    now: Talk,
    written: Option<Talk>,
    /// `now` isn't on the disk yet.
    dirty: bool,
    failed: Option<String>,
}

#[derive(Default)]
struct State {
    /// The folder, once it was read.
    dir: Option<PathBuf>,
    talks: BTreeMap<MemberKey, Kept>,
    /// Whose file couldn't be read.
    broken: BTreeSet<MemberKey>,
    /// Who wrote since [`Mail::take_arrived`].
    arrived: BTreeSet<MemberKey>,
}

impl State {
    /// `key`'s, a new one if there is none.
    fn open(&mut self, key: MemberKey) -> Result<&mut Kept, String> {
        if self.broken.contains(&key) {
            return Err("the file with these messages couldn't be read, so it is left as it is".into());
        }
        if self.dir.is_none() {
            return Err("your messages haven't been read yet".into());
        }
        Ok(match self.talks.entry(key) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(Kept { now: Talk::new()?, written: None, dirty: false, failed: None }),
        })
    }
}

/// What the page shows of one person's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    /// The oldest first.
    pub list: Vec<Message>,
    /// Why they can't be read or kept, if so.
    pub trouble: Option<String>,
}

/// This machine's messages (module doc), shared by the menu and the thread that talks to friends, which alone reads and
/// writes the files.
#[derive(Clone, Default)]
pub struct Mail(Arc<Mutex<State>>);

impl Mail {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn loaded(&self) -> bool {
        self.lock().dir.is_some()
    }

    /// Reads the files beside the friends list in `data`.
    pub fn load(&self, data: &Path) {
        let dir = data.join(FOLDER);
        let (mut talks, mut broken) = (BTreeMap::new(), BTreeSet::new());
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = e.file_name();
            let Some(key) = name.to_str().and_then(|n| n.strip_suffix(".json")).and_then(unhex32).map(MemberKey) else {
                continue;
            };
            let fits = e.metadata().is_ok_and(|m| m.len() <= MAX_FILE);
            let text = fits.then(|| std::fs::read_to_string(e.path()).ok()).flatten();
            match text.as_deref().and_then(Talk::from_text) {
                Some(t) => {
                    talks.insert(key, Kept { written: Some(t.clone()), now: t, dirty: false, failed: None });
                }
                None => {
                    crate::err!("messages: couldn't read those with {}. They are left as they are", who(key));
                    broken.insert(key);
                }
            }
        }
        let mut s = self.lock();
        (s.talks, s.broken, s.dir) = (talks, broken, Some(dir));
    }

    /// Writes what changed since the last time. The files are written without the lock: the menu never waits for the disk.
    pub fn flush(&self) {
        let (dir, due) = {
            let mut s = self.lock();
            let Some(dir) = s.dir.clone() else { return };
            let changed =
                |(key, k): (&MemberKey, &mut Kept)| std::mem::take(&mut k.dirty).then(|| (*key, k.now.clone()));
            (dir, s.talks.iter_mut().filter_map(changed).collect::<Vec<_>>())
        };
        for (key, talk) in due {
            let how = write(&dir, &key, &talk.to_text());
            let mut s = self.lock();
            let Some(k) = s.talks.get_mut(&key) else { continue };
            match how {
                Ok(()) => (k.written, k.failed) = (Some(talk), None),
                Err(e) => {
                    k.dirty = true;
                    if k.failed.replace(format!("couldn't be saved: {e}")).is_none() {
                        crate::err!("messages: couldn't write those with {}: {e}", who(key));
                    }
                }
            }
        }
    }

    /// Writes `raw` to `key`, for whom it waits from now on. `Err`: why not, for the page.
    pub fn send(&self, key: MemberKey, raw: &str, now_unix: u64) -> Result<(), String> {
        let text = crate::player_name::tidy(raw, MOST_CHARS).ok_or("there is nothing to send")?;
        let mut s = self.lock();
        let k = s.open(key)?;
        if k.now.list.iter().filter(|m| m.waiting).count() >= MOST_WAITING {
            return Err(format!("{MOST_WAITING} messages wait for them already"));
        }
        let mark = random()?;
        k.now.last += 1;
        let n = k.now.last;
        k.now.push(Message { mine: true, n, mark, at_unix: now_unix, text, waiting: true, out: false, new: false });
        k.dirty = true;
        Ok(())
    }

    /// Takes this player's message `n` to `key` back; `false` if it went out meanwhile.
    pub fn take_back(&self, key: MemberKey, n: u64) -> bool {
        let mut s = self.lock();
        let Some(k) = s.talks.get_mut(&key) else { return false };
        let before = k.now.list.len();
        k.now.list.retain(|m| !(m.mine && m.n == n && m.held()));
        let gone = k.now.list.len() < before;
        k.dirty |= gone;
        gone
    }

    /// Deletes the messages with `key` on this machine. The numbers stay, so nothing already received comes again.
    pub fn delete(&self, key: MemberKey) {
        if let Some(k) = self.lock().talks.get_mut(&key) {
            k.now.list.clear();
            k.dirty = true;
        }
    }

    /// `m` among the messages with `key`, as if it had come or been sent.
    #[cfg(test)]
    pub fn put(&self, key: MemberKey, m: Message) {
        self.lock().open(key).unwrap().now.push(m);
    }

    pub fn shown(&self, key: &MemberKey) -> Shown {
        let s = self.lock();
        match s.talks.get(key) {
            Some(k) => Shown { list: k.now.list.clone(), trouble: k.failed.clone() },
            None => {
                let trouble = s.broken.contains(key).then(|| "couldn't be read. The file is left as it is".to_string());
                Shown { list: Vec::new(), trouble }
            }
        }
    }

    /// How many each has written that weren't looked at yet.
    pub fn unread(&self) -> BTreeMap<MemberKey, usize> {
        let s = self.lock();
        let count = |k: &Kept| k.now.list.iter().filter(|m| m.new).count();
        s.talks.iter().map(|(key, k)| (*key, count(k))).filter(|(_, n)| *n > 0).collect()
    }

    /// The page shows `key`'s messages.
    pub fn read(&self, key: &MemberKey) {
        if let Some(k) = self.lock().talks.get_mut(key) {
            for m in k.now.list.iter_mut().filter(|m| m.new) {
                (m.new, k.dirty) = (false, true);
            }
        }
    }

    /// Who wrote since the last call, of those whose messages are still unread.
    fn take_arrived(&self) -> Vec<MemberKey> {
        let arrived = std::mem::take(&mut self.lock().arrived);
        if arrived.is_empty() {
            return Vec::new();
        }
        let unread = self.unread();
        arrived.into_iter().filter(|k| unread.contains_key(k)).collect()
    }

    /// `key`'s game said `block`; it is asked again and again, and only what is new in it counts. `friend`: this player
    /// added them, so what they write is taken.
    pub fn hear(&self, key: MemberKey, block: &[u8], friend: bool, now_unix: u64) {
        let Some(block) = Block::decode(block) else { return };
        let mut s = self.lock();
        if !s.talks.contains_key(&key) && !(friend && !block.list.is_empty()) {
            return;
        }
        let Ok(k) = s.open(key) else { return };
        let (changed, news) = k.now.hear(&block, friend, now_unix);
        k.dirty |= changed;
        if news {
            s.arrived.insert(key);
        }
    }

    /// `key` is connected and added this player: what waits goes out with the first [`Mail::block`] after the next
    /// [`Mail::flush`], and can't be taken back any more.
    pub fn going_out(&self, key: &MemberKey) {
        if let Some(k) = self.lock().talks.get_mut(key) {
            let due: BTreeSet<u64> = k.now.next().filter(|m| !m.out).map(|m| m.n).collect();
            for m in k.now.list.iter_mut().filter(|m| m.mine && due.contains(&m.n)) {
                (m.out, k.dirty) = (true, true);
            }
        }
    }

    /// What to say to `key` of the messages, from what is on the disk: which of theirs are here, if this player added them
    /// (`friend`), and those that wait for them, if they added this player (`added_me`). `None` if that is nothing.
    pub fn block(&self, key: &MemberKey, friend: bool, added_me: bool) -> Option<Vec<u8>> {
        let s = self.lock();
        let t = s.talks.get(key)?.written.as_ref()?;
        let got = t.theirs.last().filter(|_| friend);
        let has = got.map(|g| g.series);
        let has_up_to = got.map(|g| (g.up_to, g.marks.last().copied().unwrap_or_default())).unwrap_or_default();
        let due = t.next().filter(|m| added_me && m.out);
        let list: Vec<_> = due.map(|m| Said { n: m.n, mark: m.mark, at: m.at_unix, text: m.text.clone() }).collect();
        (has.is_some() || !list.is_empty()).then(|| Block { has, has_up_to, series: t.mine, list }.encode())
    }
}

/// By key in its short form, as every line of the log names a player.
fn who(key: MemberKey) -> String {
    crate::leave::player(key)
}

/// As the friends list's file is written: whole or not at all, and on Unix for its owner alone.
fn write(dir: &Path, key: &MemberKey, text: &str) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!("{}.tmp", hex32(&key.0)));
    // One left by an earlier run would keep the rights it was made with.
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(&tmp)?;
    io::Write::write_all(&mut f, text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, dir.join(format!("{}.json", hex32(&key.0))))
}

/// The line that somebody wrote, on the status line, which a headset shows too: never what they wrote, since others may see
/// this player's screen.
#[derive(Default)]
pub struct News {
    /// When each was told of last.
    told: BTreeMap<MemberKey, Instant>,
    until: Option<Instant>,
}

/// The line's name among the status line's warnings.
const NAME: &str = "message";
const SHOWS: Duration = Duration::from_secs(6);
/// The same person is told of at most this often.
const AGAIN: Duration = Duration::from_secs(60);

impl News {
    /// Looks at who wrote since the last look, at `at`.
    pub fn look(&mut self, status: &StatusLine, mail: &Mail, at: Instant) {
        self.told.retain(|_, t| at.saturating_duration_since(*t) < AGAIN);
        let new: Vec<MemberKey> = mail.take_arrived().into_iter().filter(|k| !self.told.contains_key(k)).collect();
        if let Some(k) = new.last() {
            let name = crate::player_name::dress(&crate::people_page::name(k));
            let line = match new.len() {
                1 => format!("{name} sent you a message. It's in Kin."),
                n => format!("{n} friends sent you messages. They're in Kin."),
            };
            status.set_warning(NAME, Some(&line));
            self.until = Some(at + SHOWS);
            self.told.extend(new.iter().map(|k| (*k, at)));
        }
        if self.until.is_some_and(|t| at >= t) {
            self.until = None;
            status.set_warning(NAME, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANN: MemberKey = MemberKey([0xa1; 32]);
    const BOB: MemberKey = MemberKey([0xb0; 32]);

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("pe-messages-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Folder(dir)
        }

        fn mail(&self, who: &str) -> Mail {
            let m = Mail::default();
            m.load(&self.0.join(who));
            m
        }

        fn file(&self, who: &str, key: &MemberKey) -> PathBuf {
            self.0.join(who).join(FOLDER).join(format!("{}.json", hex32(&key.0)))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn texts(m: &Mail, key: &MemberKey) -> Vec<String> {
        m.shown(key).list.into_iter().map(|m| m.text).collect()
    }

    /// One statement from `from`, the machine of `me`, to `to`, that of `them`: both added each other.
    fn say(from: &Mail, me: MemberKey, to: &Mail, them: MemberKey) {
        from.going_out(&them);
        from.flush();
        if let Some(b) = from.block(&them, true, true) {
            assert!(b.len() <= MAX_BLOCK);
            to.hear(me, &b, true, 1_000);
        }
    }

    fn wrote(series: u8, list: Vec<(u64, u64, String)>) -> Vec<u8> {
        let said = |(n, at, text): (u64, u64, String)| Said { n, mark: n.to_be_bytes(), at, text };
        let list = list.into_iter().map(said).collect();
        Block { has: None, has_up_to: Default::default(), series: [series; 8], list }.encode()
    }

    /// Each message arrives once, in order, however often a statement comes again, and is confirmed only from the disk.
    /// Red: a block made from memory confirms what a crash still takes.
    #[test]
    fn each_message_arrives_once_and_is_confirmed_once_it_is_written() {
        let dir = Folder::new("once");
        let (ann, bob) = (dir.mail("ann"), dir.mail("bob"));
        for t in ["one", "two", "three"] {
            ann.send(BOB, t, 900).unwrap();
        }
        say(&ann, ANN, &bob, BOB);
        say(&ann, ANN, &bob, BOB);
        assert_eq!(texts(&bob, &ANN), ["one", "two", "three"]);
        assert_eq!(bob.unread(), BTreeMap::from([(ANN, 3)]));
        assert_eq!(bob.block(&ANN, true, true), None, "nothing is confirmed that isn't on the disk");
        assert!(ann.shown(&BOB).list.iter().all(|m| m.waiting));
        // A crash here: the messages come again, and none was lost.
        let again = dir.mail("bob");
        say(&ann, ANN, &again, BOB);
        assert_eq!(texts(&again, &ANN).len(), 3);
        say(&again, BOB, &ann, ANN);
        assert!(ann.shown(&BOB).list.iter().all(|m| !m.waiting));
        ann.flush();
        assert_eq!(ann.block(&BOB, true, true), None, "nothing of Bob's to confirm, and nothing waits");
        again.read(&ANN);
        again.flush();
        let later = dir.mail("bob");
        assert_eq!((texts(&later, &ANN).len(), later.unread().len()), (3, 0), "kept, and looked at");
    }

    /// A game that forgot its numbers starts another series: its new message 1 isn't taken for the old one, and a late
    /// confirmation of the old series says nothing about it.
    /// Red: with one count for every series, the new message is never shown; with a bare number, it counts as received.
    #[test]
    fn a_new_series_counts_from_its_beginning() {
        let dir = Folder::new("series");
        let (ann, bob) = (dir.mail("ann"), dir.mail("bob"));
        for t in ["one", "two", "three"] {
            ann.send(BOB, t, 900).unwrap();
        }
        say(&ann, ANN, &bob, BOB);
        bob.flush();
        let late = bob.block(&ANN, true, true).unwrap();
        let ann = dir.mail("ann, on a new PC");
        ann.send(BOB, "four", 950).unwrap();
        ann.going_out(&BOB);
        ann.hear(BOB, &late, true, 1_000);
        assert!(ann.shown(&BOB).list[0].waiting, "the old series' confirmation");
        say(&ann, ANN, &bob, BOB);
        assert_eq!(texts(&bob, &ANN), ["one", "two", "three", "four"]);
        say(&bob, BOB, &ann, ANN);
        assert!(!ann.shown(&BOB).list[0].waiting);
    }

    /// A data folder that came back from a backup has lost count: none of its next messages is taken for one the other side
    /// has, whether they are fewer than it lost, as many, or more, and whoever speaks first. The one in the backup that had
    /// arrived doesn't come twice.
    /// Red: with the numbers alone compared, as many or more count as received though Bob never saw them; if Bob takes the
    /// later ones all the same, their confirmation covers the lost ones.
    #[test]
    fn a_folder_from_a_backup_starts_another_series() {
        for (new, bob_first) in (1..=5).flat_map(|n| [(n, true), (n, false)]) {
            let dir = Folder::new("backup");
            let (ann, bob) = (dir.mail("ann"), dir.mail("bob"));
            ann.send(BOB, "one", 900).unwrap();
            ann.flush();
            let backup = std::fs::read(dir.file("ann", &BOB)).unwrap();
            let mut expected = vec!["one".to_string()];
            for t in ["two", "three", "four"] {
                ann.send(BOB, t, 900).unwrap();
                expected.push(t.into());
            }
            say(&ann, ANN, &bob, BOB);
            say(&bob, BOB, &ann, ANN);
            std::fs::write(dir.file("ann", &BOB), backup).unwrap();
            let ann = dir.mail("ann");
            for i in 0..new {
                ann.send(BOB, &format!("new {i}"), 950).unwrap();
                expected.push(format!("new {i}"));
            }
            for turn in 0..4 {
                if turn > 0 || bob_first {
                    say(&bob, BOB, &ann, ANN);
                }
                say(&ann, ANN, &bob, BOB);
            }
            say(&bob, BOB, &ann, ANN);
            assert_eq!(texts(&bob, &ANN), expected, "{new} new, Bob first: {bob_first}");
            assert!(ann.shown(&BOB).list.iter().all(|m| !m.waiting));
        }
    }

    /// Ann writes from two PCs in turn, each with a series of its own. What Bob has from one doesn't come again after the
    /// other wrote, though its confirmation got lost.
    /// Red: with the newest series alone remembered, "one" arrives twice.
    #[test]
    fn two_pcs_of_one_player_write_in_turn() {
        let dir = Folder::new("two");
        let (one, two, bob) = (dir.mail("first pc"), dir.mail("second pc"), dir.mail("bob"));
        one.send(BOB, "one", 900).unwrap();
        say(&one, ANN, &bob, BOB);
        two.send(BOB, "two", 901).unwrap();
        say(&two, ANN, &bob, BOB);
        say(&one, ANN, &bob, BOB);
        assert_eq!(texts(&bob, &ANN), ["one", "two"]);
        say(&bob, BOB, &one, ANN);
        assert!(!one.shown(&BOB).list[0].waiting, "the series heard last is the one confirmed");
    }

    /// Only what players on one's own list write is taken, and nobody else hears whether it came. Once they are added, it is.
    /// This player's own messages go only to those who added them.
    #[test]
    fn only_a_friend_can_write() {
        let dir = Folder::new("grant");
        let (ann, bob) = (dir.mail("ann"), dir.mail("bob"));
        ann.send(BOB, "hello", 900).unwrap();
        ann.going_out(&BOB);
        ann.flush();
        assert_eq!(ann.block(&BOB, true, false), None, "Bob hasn't added Ann");
        let b = ann.block(&BOB, false, true).unwrap();
        bob.hear(ANN, &b, false, 1_000);
        bob.flush();
        assert!(texts(&bob, &ANN).is_empty() && bob.block(&ANN, false, true).is_none());
        bob.hear(ANN, &b, true, 1_000);
        bob.flush();
        assert_eq!(texts(&bob, &ANN), ["hello"]);
        assert!(bob.block(&ANN, true, false).is_some() && bob.block(&ANN, false, true).is_none());
        // Bob takes Ann off his list: their conversation is still here, and nothing more comes into it.
        ann.send(BOB, "again", 901).unwrap();
        ann.going_out(&BOB);
        ann.flush();
        let b = ann.block(&BOB, false, true).unwrap();
        bob.hear(ANN, &b, false, 1_001);
        assert_eq!(texts(&bob, &ANN), ["hello"], "not a friend any more");
        bob.hear(ANN, &b, true, 1_002);
        assert_eq!(texts(&bob, &ANN), ["hello", "again"], "the same block, once she is one again");
    }

    /// A message can be taken back until it was said once. Deleting forgets the texts and keeps the numbers.
    #[test]
    fn a_message_is_taken_back_only_while_it_never_went_out() {
        let dir = Folder::new("back");
        let (ann, bob) = (dir.mail("ann"), dir.mail("bob"));
        for t in ["one", "two"] {
            ann.send(BOB, t, 900).unwrap();
        }
        let n = |m: &Mail, i: usize| m.shown(&BOB).list[i].number();
        assert!(ann.take_back(BOB, n(&ann, 1)));
        say(&ann, ANN, &bob, BOB);
        assert_eq!(texts(&bob, &ANN), ["one"]);
        assert!(!ann.take_back(BOB, n(&ann, 0)), "it may be there already");
        ann.send(BOB, "three", 901).unwrap();
        say(&ann, ANN, &bob, BOB);
        assert_eq!(texts(&bob, &ANN), ["one", "three"], "its number wasn't given again");
        bob.delete(ANN);
        say(&ann, ANN, &bob, BOB);
        assert!(texts(&bob, &ANN).is_empty(), "what was deleted doesn't come again");
        bob.flush();
        assert!(!std::fs::read_to_string(dir.file("bob", &ANN)).unwrap().contains("three"));
    }

    /// The longest messages, as many as may wait, all get there, a block at a time and never over its limit. What a modified
    /// game sends is cut and cleaned, and a block that isn't whole is nothing.
    #[test]
    fn a_block_never_passes_its_limit() {
        let dir = Folder::new("limit");
        let (ann, bob) = (dir.mail("ann"), dir.mail("bob"));
        let long = |i: usize| char::from_digit(i as u32, 36).unwrap().to_string() + &"🦊".repeat(MOST_CHARS - 1);
        for i in 0..MOST_WAITING {
            ann.send(BOB, &long(i), 900).unwrap();
        }
        assert!(ann.send(BOB, "one more", 900).is_err());
        assert!(ann.send(BOB, " \u{202e} ", 900).is_err(), "nothing to read");
        for _ in 0..MOST_WAITING {
            say(&ann, ANN, &bob, BOB);
            say(&bob, BOB, &ann, ANN);
        }
        assert_eq!(texts(&bob, &ANN), (0..MOST_WAITING).map(long).collect::<Vec<_>>());
        assert!(ann.shown(&BOB).list.iter().all(|m| !m.waiting));

        let bad = wrote(3, vec![(1, u64::MAX, "a\u{202e}\n b".into())]);
        bob.hear(ANN, &bad, true, 1_000);
        let last = bob.shown(&ANN).list.pop().unwrap();
        assert_eq!((last.text.as_str(), last.at_unix), ("a b", 1_000));
        assert!(Block::decode(&bad).is_some() && (0..bad.len()).all(|n| Block::decode(&bad[..n]).is_none()));
        assert!(pe_net_crypto::status::StatusCard::verify(&bad).is_err() && is_block(&bad));
    }

    /// The last [`KEPT`] stay, and those that wait with them. A file that isn't whole is left alone, and nothing is taken from
    /// its sender.
    #[test]
    fn the_newest_are_kept_and_a_damaged_file_is_left_alone() {
        let dir = Folder::new("kept");
        let bob = dir.mail("bob");
        bob.send(ANN, "waits", 1).unwrap();
        let from = |n: u64| wrote(3, (n..n + 20).map(|n| (n, 5, format!("m{n}"))).collect());
        for i in 0..12 {
            bob.hear(ANN, &from(1 + 20 * i), true, 1_000);
        }
        let t = texts(&bob, &ANN);
        assert_eq!((t.len(), t[0].as_str(), t[KEPT - 1].as_str()), (KEPT, "waits", "m240"));
        bob.flush();
        let file = dir.file("bob", &ANN);
        let whole = std::fs::read(&file).unwrap();
        std::fs::write(&file, &whole[..whole.len() / 2]).unwrap();
        let bob = dir.mail("bob");
        assert!(bob.shown(&ANN).trouble.is_some() && bob.send(ANN, "x", 9).is_err());
        bob.hear(ANN, &from(300), true, 1_000);
        bob.flush();
        assert_eq!(bob.block(&ANN, true, true), None);
        assert_eq!(std::fs::read(&file).unwrap().len(), whole.len() / 2);
    }

    /// Somebody who writes is told of once a minute, without what they wrote, and not while their messages are being read.
    #[test]
    fn who_wrote_is_told_without_the_text() {
        let dir = Folder::new("news");
        let (bob, status, mut news, t0) = (dir.mail("bob"), StatusLine::default(), News::default(), Instant::now());
        let write = |n: u64| bob.hear(ANN, &wrote(3, vec![(n, 5, "a secret".into())]), true, 1_000);
        let mut says = |s: u64| {
            news.look(&status, &bob, t0 + Duration::from_secs(s));
            status.warnings().first().map(|w| w.to_string())
        };
        write(1);
        let line = says(0).expect("somebody wrote");
        assert!(line.ends_with(" sent you a message. It's in Kin.") && !line.contains("secret"), "{line}");
        assert_eq!(says(6), None);
        write(2);
        assert_eq!(says(30), None, "told of a moment ago");
        write(3);
        assert!(says(70).is_some());
        assert_eq!(says(80), None);
        write(4);
        bob.read(&ANN);
        assert_eq!(says(200), None, "being read");
        assert!(!format!("{:?}", bob.shown(&ANN)).contains("secret"));
    }
}

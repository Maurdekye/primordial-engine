//! Players' shaders on this machine (render.md 6.3; world-model.md 7.9c): from the block a domain has to the text the
//! renderer draws with, and the reader pe-api commits through (api.md 7.2).
//!
//! - **A text is only read by `pe-shader-read`,** in its sandbox, and only what comes back is compiled here.
//! - **Everyone's are drawn,** unless the player turned them off ([`SHOWN`]) or the game was started with less
//!   ([`DRAW_VAR`]). Where one isn't, the material's plain values are.
//! - **Each is tried apart first,** once for each graphics card, driver and version of the game ([`crate::shader_trial`]). On
//!   Windows the window and the headset are two cards here, since each has another interface to it.
//! - **None is turned off for being slow or for a reset of the card,** and none waits for a new commit because the game ended
//!   while it was in the picture. If the game ended during a shader's trial apart, or that took too long, it gets one more in a
//!   later run.
//! - **The renderer never waits for the disk:** what it reports is written by the thread that has the shaders read, and
//!   nothing is written while [`Inner::state`] is held.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::Instant;

use pe_render::custom::{CustomShader, CustomSource};
use pe_render::faces::Read;
use pe_render::gpu::Card;
use pe_render::wgpu::AdapterInfo;
use pe_seams::Hash;
use pe_shader::apart::Failed;
use pe_world::shader::{ImageUse, Input, Inputs, Shader, What};

use crate::look::MeshStore;
use crate::settings::Settings;
use crate::shader_trial::{Tried, try_apart};

/// The most shaders kept here. The renderer has its own copy of what it draws, so past this all are let go and read again if
/// asked for.
const MOST: usize = 256;

/// Set to `0`, it has the game draw no player's shader in this run; to `1`, only those that were committed on this machine.
pub const DRAW_VAR: &str = "PE_PLAYER_SHADERS";

/// The setting that turns them all off, at once and for later runs; on by default.
pub const SHOWN: &str = "shaders.players";

/// Whose shaders are drawn here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whose {
    Nobodys,
    /// Those committed on this machine.
    Ours,
    Everyones,
}

impl Whose {
    /// As [`DRAW_VAR`] says.
    pub fn from_env() -> Whose {
        Whose::said(std::env::var(DRAW_VAR).ok().as_deref())
    }

    fn said(value: Option<&str>) -> Whose {
        match value {
            Some("0") => Whose::Nobodys,
            Some("1") => Whose::Ours,
            _ => Whose::Everyones,
        }
    }
}

/// What shaders are read and tried with.
#[derive(Clone, Debug, Default)]
pub struct Programs {
    /// `pe-shader-read`, beside the game.
    pub read: Option<PathBuf>,
    /// The game itself.
    pub game: Option<PathBuf>,
}

impl Programs {
    pub fn here() -> Programs {
        let game = std::env::current_exe().ok();
        let name = format!("pe-shader-read{}", std::env::consts::EXE_SUFFIX);
        Programs { read: game.as_ref().map(|e| e.with_file_name(name)).filter(|p| p.is_file()), game }
    }
}

/// The players' shaders here. One for each run of the game, as its renderer is.
#[derive(Clone)]
pub struct PlayerShaders(Arc<Inner>);

struct Inner {
    blobs: MeshStore,
    programs: Programs,
    draws: Whose,
    /// Holds [`SHOWN`].
    settings: Settings,
    /// One text at a time: each takes a sandbox and half a gigabyte.
    reading: Mutex<()>,
    /// The renderer takes it in every picture, so whoever has it only looks and notes.
    state: Mutex<State>,
    /// Where the notes are written. Taken before `state`, never with it held.
    file: Mutex<NoteFile>,
}

#[derive(Default)]
struct State {
    here: HashMap<Hash, Stand>,
    notes: Notes,
    /// What the renderer draws with.
    card: Option<Card>,
    /// Goes up with each other card: what was begun for one says nothing of the next.
    round: u64,
    /// Those that the renderer has given up and that somebody committed anew since.
    again: Vec<Hash>,
    /// To the thread that has them read, started by the first; it ends with the last [`PlayerShaders`].
    work: Option<mpsc::Sender<Job>>,
    /// The game is closing: nothing more is begun or noted.
    closed: bool,
}

enum Job {
    /// Read and try a shader: its version, and its block.
    Try(Hash, Arc<[u8]>),
    /// Write what was noted.
    Write,
}

/// Why a shader isn't given to the renderer.
#[derive(Debug, PartialEq)]
enum No {
    /// For this reason, which is kept.
    Because(String),
    /// Its trial was cut off or was for another card: it is asked for anew.
    NotYet,
}

/// How a shader stands here.
enum Stand {
    Reading,
    Drawn(Arc<CustomShader>),
    /// Why it isn't drawn.
    Not(String),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

const OFF: &str = "drawing players' shaders is switched off";
const READING: &str = "it is being read and tried on this machine's graphics card";
const UNSEEN: &str = "nothing that has it has been in view on this machine yet";
const TURNED_OFF: &str = "players' shaders are turned off in this player's settings";
const NOT_OURS: &str = "it was committed on another computer, and this run of the game draws only this one's own";
const FAILED: &str = "its trial on this graphics card failed before; commit it again to see why";
const NO_CARD: &str = "this copy of the game can't try it on the graphics card first";
const NO_PROGRAM: &str = "this copy of the game has no pe-shader-read";

impl PlayerShaders {
    /// `blobs`: those of the domain being drawn. `notes`: the file that remembers which were committed here and how each
    /// did; without one that is forgotten with each run.
    pub fn new(
        blobs: MeshStore,
        programs: Programs,
        notes: Option<PathBuf>,
        draws: Whose,
        settings: Settings,
    ) -> PlayerShaders {
        let (notes, file) = Notes::load(notes);
        let state = Mutex::new(State { notes, ..State::default() });
        let (reading, file) = (Mutex::new(()), Mutex::new(file));
        PlayerShaders(Arc::new(Inner { blobs, programs, draws, settings, reading, state, file }))
    }

    /// The game closes by itself: what is still on trial isn't to blame for its end. A trial under way is ended, and nothing is
    /// noted any more. The next game may have the notes from here on, however long this one still takes to end.
    pub fn close(&self) {
        {
            let mut s = lock(&self.0.state);
            s.notes.stop_trials();
            s.closed = true;
            s.notes.closed = true;
        }
        self.0.flush();
        *lock(&self.0.file) = NoteFile::default();
    }

    /// Hands `job` to the thread, started by the first. False if there is none.
    fn send(&self, s: &mut State, job: Job) -> bool {
        let work = s.work.get_or_insert_with(|| start(Arc::downgrade(&self.0)));
        work.send(job).is_ok()
    }
}

impl Inner {
    fn off(&self) -> bool {
        self.settings.get_bool(SHOWN) == Some(false)
    }

    /// Writes down what was noted since the last time, and waits for the disk. Never on the render thread.
    fn flush(&self) {
        let mut file = lock(&self.file);
        let lines = std::mem::take(&mut lock(&self.state).notes.unwritten);
        if !lines.is_empty() {
            file.add(&lines);
        }
    }

    fn read(&self, text: &str) -> Result<pe_shader::Finished, Failed> {
        let program = self.programs.read.as_ref().ok_or_else(|| Failed::NotHere(NO_PROGRAM.into()))?;
        let _one = lock(&self.reading);
        pe_shader::apart::read(program, text)
    }

    /// What the renderer draws `block` with and the words of its defaults, or why it can't.
    fn make(&self, block: &[u8]) -> Result<(CustomShader, Vec<u32>), String> {
        let s = Shader::read(block)?;
        if s.helpers != pe_shader::HELPERS_VERSION {
            return Err("it was written for another version of the game".into());
        }
        Ok((drawable(&s, self.read(&s.text).map_err(|e| e.to_string())?)?, defaults(&s.inputs)))
    }

    /// Whether the renderer may have `shader`: it has drawn on this card before, or its trial goes well. Then the [`State::round`]
    /// that goes for.
    fn may_draw(&self, v: &Hash, shader: &CustomShader, words: &[u32]) -> Result<u64, No> {
        let (card, tag, round, was) = {
            let mut s = lock(&self.state);
            if s.closed {
                return Err(No::NotYet);
            }
            let was = s.notes.word(v);
            if was == Word::Fine {
                return Ok(s.round);
            }
            let (Some(card), Some(_)) = (s.card, &self.programs.game) else { return Err(No::Because(NO_CARD.into())) };
            // The line comes first: once the card has it, there may be no time for one.
            s.notes.write(if was == Word::Late { Word::ApartAgain } else { Word::Apart }, v);
            (card, s.notes.now(), s.round, was)
        };
        self.flush();
        let from = Instant::now();
        let stop = || {
            let s = lock(&self.state);
            s.closed || s.round != round || self.off()
        };
        let game = self.programs.game.as_ref().expect("seen above");
        let tried = try_apart(game, card, shader, words, &stop);

        let mut s = lock(&self.state);
        let word = left_by(&tried, was);
        let no = match tried {
            Tried::Fine([solid, holes, through]) => {
                if s.round == round && !s.closed {
                    let took = from.elapsed().as_secs_f32();
                    crate::out!(
                        "shaders: {} is fine here: a headset picture full of it takes {solid:.0} ms, {holes:.0} with holes, \
                         {through:.0} see-through (tried for {took:.1} s)",
                        short(v)
                    );
                    return Ok(round);
                }
                No::NotYet
            }
            Tried::Stopped => No::NotYet,
            Tried::Not(why) | Tried::Broke(why) | Tried::Late(why) => No::Because(why),
            Tried::NotHere(why) => No::Because(format!("{NO_CARD}: {why}")),
        };
        s.notes.write_on(tag, word, v);
        // Another card than it was tried on: that one hears of it only when it asks.
        Err(if s.round == round { no } else { No::NotYet })
    }

    /// The thread's work on one: read, tried, and given to the renderer or not.
    fn work(&self, v: Hash, block: &[u8]) {
        {
            let mut s = lock(&self.state);
            if s.closed || self.off() {
                // Asked for again once they are on.
                s.here.remove(&v);
                return;
            }
        }
        let made = self.make(block).map_err(No::Because);
        match made.and_then(|(shader, words)| Ok((self.may_draw(&v, &shader, &words)?, shader))) {
            Ok((round, shader)) => self.give(v, shader, round),
            Err(No::NotYet) => drop(lock(&self.state).here.remove(&v)),
            Err(No::Because(why)) => self.refuse(v, why),
        }
    }

    fn refuse(&self, v: Hash, why: String) {
        crate::err!("shaders: {} isn't drawn: {why}", short(&v));
        lock(&self.state).here.insert(v, Stand::Not(why));
    }

    /// Lets the renderer have it. Not if the card is another than in `round`.
    fn give(&self, v: Hash, shader: CustomShader, round: u64) {
        {
            let mut s = lock(&self.state);
            if s.closed || s.round != round {
                s.here.remove(&v);
                return;
            }
            s.notes.write(Word::Fine, &v);
        }
        self.flush();
        let mut s = lock(&self.state);
        // Unless the card changed, or the game closed, meanwhile.
        if !s.closed && s.round == round {
            s.here.insert(v, Stand::Drawn(Arc::new(shader)));
        } else {
            s.here.remove(&v);
        }
    }
}

fn short(v: &Hash) -> String {
    v.0[..4].iter().map(|b| format!("{b:02x}")).collect()
}

/// The finished text with what the block's list says, if the two agree. A list that came with another text would have the
/// numbers read in the wrong places. Their defaults aren't compared: two machines may round them differently, and the list
/// counts.
fn drawable(s: &Shader, f: pe_shader::Finished) -> Result<CustomShader, String> {
    let shape = |i: &Input| match &i.what {
        What::F32 { default, .. } => (0, default.len(), None),
        What::I32 { default, .. } => (1, default.len(), None),
        What::U32 { default, .. } => (2, default.len(), None),
        What::Bool { default } => (3, default.len(), None),
        What::Image { read, shape } => (4, 1, Some((*read, *shape))),
    };
    let list = s.inputs.list();
    let same = |(a, b): (&Input, &Input)| a.name == b.name && shape(a) == shape(b);
    if list.len() != f.inputs.len() || !list.iter().zip(&f.inputs).all(same) {
        return Err("its list of inputs isn't the one its text has".into());
    }
    let images = list.iter().filter_map(|i| match i.what {
        What::Image { read, .. } => Some(match read {
            ImageUse::Color => Read::Colour,
            ImageUse::Data => Read::Values,
            ImageUse::Normal => Read::Normal,
        }),
        _ => None,
    });
    Ok(CustomShader { images: images.collect(), text: f.text, words: f.words, light: f.light, moves: f.moves })
}

/// The word a trial leaves in the notes, where `was` stood before. One that is fine gets its word once the renderer has it.
fn left_by(tried: &Tried, was: Word) -> Word {
    match tried {
        // Not surely its doing: it gets one more.
        Tried::Broke(_) | Tried::Late(_) if was == Word::Late => Word::Failed,
        Tried::Broke(_) | Tried::Late(_) => Word::Late,
        Tried::Not(_) => Word::Failed,
        Tried::Fine(_) | Tried::Stopped | Tried::NotHere(_) => was,
    }
}

impl CustomSource for PlayerShaders {
    fn shader(&self, v: &Hash) -> Option<Arc<CustomShader>> {
        let mut s = lock(&self.0.state);
        match s.here.get(v) {
            Some(Stand::Drawn(shader)) => return Some(shader.clone()),
            Some(_) => return None,
            None => {}
        }
        if s.closed {
            return None;
        }
        // Its block comes with the domain, and may still be on its way.
        let block = self.0.blobs.store()?.get_by_hash(&v.0)?;
        if s.here.len() >= MOST {
            s.here.retain(|_, h| matches!(h, Stand::Reading));
        }
        let not = match (self.0.draws, s.notes.word(v)) {
            (Whose::Nobodys, _) => Some(OFF),
            (Whose::Ours, _) if !s.notes.ours(v) => Some(NOT_OURS),
            (_, Word::Failed) => Some(FAILED),
            _ => None,
        };
        if let Some(why) = not {
            s.here.insert(*v, Stand::Not(why.into()));
            return None;
        }
        s.here.insert(*v, Stand::Reading);
        if !self.send(&mut s, Job::Try(*v, block)) {
            s.here.insert(*v, Stand::Not("this computer has no room for one more thread".into()));
        }
        None
    }

    fn failed(&self, v: &Hash, why: &str) {
        let mut s = lock(&self.0.state);
        crate::err!("shaders: {} isn't drawn: {why}", short(v));
        s.here.insert(*v, Stand::Not(why.into()));
    }

    fn again(&self) -> Vec<Hash> {
        std::mem::take(&mut lock(&self.0.state).again)
    }

    fn off(&self) -> bool {
        self.0.off()
    }

    fn card(&self, card: &AdapterInfo) {
        let now = Card::of(card);
        let mut s = lock(&self.0.state);
        s.card = Some(now);
        let game = crate::net::source_part();
        if s.notes.card(&format!("{now} {} {} game {game}", card.driver.trim(), card.driver_info.trim())) {
            // Another card, driver or text of the engine's around the players': what was said before says nothing of it.
            s.round += 1;
            s.here.retain(|_, h| matches!(h, Stand::Reading));
            self.send(&mut s, Job::Write);
        }
    }
}

/// The words of a shader's defaults, in the order of its inputs.
fn defaults(inputs: &Inputs) -> Vec<u32> {
    let mut words = Vec::new();
    for i in inputs.list() {
        match &i.what {
            What::F32 { default, .. } => words.extend(default.iter().map(|x| x.to_bits())),
            What::I32 { default, .. } => words.extend(default.iter().map(|x| x.cast_unsigned())),
            What::U32 { default, .. } => words.extend(default),
            What::Bool { default } => words.extend(default.iter().map(|x| u32::from(*x))),
            What::Image { .. } => {}
        }
    }
    words
}

/// The thread that has shaders read and tried, one after the other, and writes down what was noted.
fn start(of: std::sync::Weak<Inner>) -> mpsc::Sender<Job> {
    let (tx, rx) = mpsc::channel::<Job>();
    let run = move || {
        for job in rx {
            let Some(inner) = of.upgrade() else { return };
            if let Job::Try(v, block) = job {
                inner.work(v, &block);
            }
            inner.flush();
        }
    };
    if let Err(e) = std::thread::Builder::new().name("pe-app shaders".into()).spawn(run) {
        crate::err!("shaders: no thread to read them ({e})");
    }
    tx
}

impl pe_api::shaders::Shaders for PlayerShaders {
    fn read(&self, name: &str, text: &str) -> Result<Vec<u8>, pe_api::shaders::ShaderRefused> {
        use pe_api::shaders::ShaderRefused;
        let whole = |what: String| ShaderRefused::Text { line: 0, column: 0, what };
        let f = self.0.read(text).map_err(|e| match e {
            Failed::Text(f) => ShaderRefused::Text { line: f.line, column: f.column, what: f.what },
            e => ShaderRefused::Unavailable(e.to_string()),
        })?;
        let inputs = Inputs::new(name, &f.about, f.inputs).map_err(|b| whole(format!("{:?}: {}", b.input, b.why)))?;
        let block = Shader { helpers: pe_shader::HELPERS_VERSION, inputs, text: text.into() }.pack();
        // What a commit would be refused for, said here with the reason.
        Shader::read(&block).map_err(whole)?;
        Ok(block)
    }

    fn guide(&self) -> Option<String> {
        self.0.programs.read.is_some().then(pe_shader::guide)
    }

    /// Its pipelines may still be on their way in the renderer; and whether its maker is hidden here isn't said.
    fn not_drawn(&self, v: &Hash) -> Option<String> {
        if self.0.off() {
            return Some(TURNED_OFF.into());
        }
        let s = lock(&self.0.state);
        let why = match s.here.get(v) {
            Some(Stand::Drawn(_)) => return None,
            Some(Stand::Not(why)) => return Some(why.clone()),
            Some(Stand::Reading) => READING,
            None if self.0.draws == Whose::Nobodys => OFF,
            None => UNSEEN,
        };
        Some(why.into())
    }

    fn committed(&self, block: &[u8]) {
        let v = Hash(pe_world::BlobRef::of(block).hash);
        {
            let mut s = lock(&self.0.state);
            s.notes.committed(&v);
            // Whatever kept it from being drawn before counts no more.
            if !matches!(s.here.get(&v), Some(Stand::Reading | Stand::Drawn(_))) {
                s.notes.write(Word::New, &v);
                if s.here.remove(&v).is_some() && s.again.len() < MOST {
                    s.again.push(v);
                }
            }
        }
        self.0.flush();
    }
}

/// How a shader did on one of this machine's cards. The last line about it counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Word {
    /// It wasn't tried.
    #[default]
    New,
    /// It is being tried apart.
    Apart,
    /// Its trial took too long, or the game ended meanwhile. It gets one more.
    Late,
    /// It is being tried apart once more.
    ApartAgain,
    /// The renderer has it.
    Fine,
    /// Its trial went wrong.
    Failed,
}

impl Word {
    const ALL: [(Word, &str); 6] = [
        (Word::New, "new"),
        (Word::Apart, "apart"),
        (Word::Late, "late"),
        (Word::ApartAgain, "apart-again"),
        (Word::Fine, "fine"),
        (Word::Failed, "failed"),
    ];

    /// What it means in the next run, if the game ended after it without closing.
    fn after_an_end(self) -> Word {
        match self {
            Word::Apart => Word::Late,
            Word::ApartAgain => Word::Failed,
            w => w,
        }
    }
}

/// Which shaders were committed on this machine and how each did here, by card. A file has a line for each thing learned:
/// `ours <64 hex>`, `card <16 hex> <text>` for a card, its driver and the version of the game, by the text's hash, and
/// `fine <64 hex> <16 hex>` for how one did on it.
#[derive(Default)]
struct Notes {
    /// Every shader that anything is known of, in the order it came.
    order: Vec<Hash>,
    known: HashSet<Hash>,
    ours: HashSet<Hash>,
    words: HashMap<(Hash, u64), Word>,
    /// The cards, the one that draws now last.
    cards: Vec<(u64, String)>,
    /// Lines that aren't in the file yet.
    unwritten: String,
    closed: bool,
}

/// The file of the [`Notes`]; without a place, or if another game on this machine has it, nothing is written.
#[derive(Default)]
struct NoteFile {
    at: Option<PathBuf>,
    /// Kept locked until this game closes. A second one would take this one's trials for ones that ended a game.
    _locked: Option<File>,
}

/// The most shaders remembered: far more than a domain has.
const MOST_NOTES: usize = 4096;
/// The most cards remembered: the window and the headset, each with the driver before the newest one.
const MOST_CARDS: usize = 4;

impl Notes {
    /// Reads the file and writes it anew with only what counts. A line that isn't one is passed over.
    fn load(at: Option<PathBuf>) -> (Notes, NoteFile) {
        let mut n = Notes::default();
        let Some(at) = at else { return (n, NoteFile::default()) };
        let beside =
            std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(at.with_extension("lock"));
        let locked = beside.ok().map(|f| (f.try_lock(), f));
        let theirs = matches!(locked, Some((Err(std::fs::TryLockError::WouldBlock), _)));
        let text = std::fs::read_to_string(&at).unwrap_or_default();
        for l in text.lines() {
            let _ = n.heard(l);
        }
        if theirs {
            crate::out!("shaders: another game runs on this computer, so this one notes nothing about them");
            return (n, NoteFile::default());
        }
        n.words.values_mut().for_each(|w| *w = w.after_an_end());
        // The oldest go first.
        n.cards.drain(..n.cards.len().saturating_sub(MOST_CARDS));
        let gone: HashSet<Hash> = n.order.drain(..n.order.len().saturating_sub(MOST_NOTES)).collect();
        n.ours.retain(|v| !gone.contains(v));
        n.known.retain(|v| !gone.contains(v));
        let cards = &n.cards;
        n.words.retain(|(v, c), _| !gone.contains(v) && (*c == 0 || cards.iter().any(|k| k.0 == *c)));
        let file = NoteFile { at: Some(at), _locked: locked.map(|l| l.1) };
        let whole = n.whole();
        if whole != text {
            file.write_whole(&whole);
        }
        (n, file)
    }

    /// One line of the file. `None` if it isn't one.
    fn heard(&mut self, line: &str) -> Option<()> {
        let (name, rest) = line.split_once(' ')?;
        let tag = |t: &str| (t.len() == 16).then(|| u64::from_str_radix(t, 16).ok()).flatten();
        if name == "card" {
            let (t, text) = rest.split_once(' ')?;
            self.draws_now(tag(t)?, text);
            return Some(());
        }
        let shader = |hex: &str| pe_api::resolve::parse_asset(&format!("a:{hex}")).map(Hash);
        if name == "ours" {
            let v = shader(rest)?;
            self.met(&v);
            self.ours.insert(v);
            return Some(());
        }
        let word = Word::ALL.into_iter().find(|(_, t)| *t == name)?.0;
        let (hex, t) = rest.split_once(' ')?;
        let (v, t) = (shader(hex)?, tag(t)?);
        self.met(&v);
        self.words.insert((v, t), word);
        Some(())
    }

    fn met(&mut self, v: &Hash) {
        if self.known.insert(*v) {
            self.order.push(*v);
        }
    }

    fn whole(&self) -> String {
        let mut text: String = self.cards.iter().map(|(t, c)| format!("card {t:016x} {c}\n")).collect();
        for v in &self.order {
            if self.ours.contains(v) {
                text += &format!("ours {}\n", hex(v));
            }
            for t in std::iter::once(0).chain(self.cards.iter().map(|c| c.0)) {
                if let Some(w) = self.words.get(&(*v, t)).filter(|w| **w != Word::New) {
                    text += &format!("{} {} {t:016x}\n", name(*w), hex(v));
                }
            }
        }
        text
    }

    /// The card that draws now, by its text's hash; 0 before the renderer has said.
    fn now(&self) -> u64 {
        self.cards.last().map_or(0, |c| c.0)
    }

    /// How it did on the card that draws now.
    fn word(&self, v: &Hash) -> Word {
        self.words.get(&(*v, self.now())).copied().unwrap_or_default()
    }

    fn ours(&self, v: &Hash) -> bool {
        self.ours.contains(v)
    }

    fn committed(&mut self, v: &Hash) {
        self.met(v);
        if !self.closed && self.ours.insert(*v) {
            self.unwritten += &format!("ours {}\n", hex(v));
        }
    }

    /// The game closes: a trial that it cuts off is as if it hadn't begun.
    fn stop_trials(&mut self) {
        let before = |w| match w {
            Word::Apart => Some(Word::New),
            Word::ApartAgain => Some(Word::Late),
            _ => None,
        };
        let cut: Vec<_> = self.words.iter().filter_map(|((v, t), w)| Some((*t, before(*w)?, *v))).collect();
        cut.iter().for_each(|(t, w, v)| self.write_on(*t, *w, v));
    }

    /// Notes how it did on the card that draws now.
    fn write(&mut self, word: Word, v: &Hash) {
        self.write_on(self.now(), word, v);
    }

    fn write_on(&mut self, card: u64, word: Word, v: &Hash) {
        if self.closed || self.words.get(&(*v, card)).copied().unwrap_or_default() == word {
            return;
        }
        self.met(v);
        self.words.insert((*v, card), word);
        self.unwritten += &format!("{} {} {card:016x}\n", name(word), hex(v));
    }

    /// The renderer draws with this card and driver, in this version of the game. Whether that is another than before.
    fn card(&mut self, text: &str) -> bool {
        let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let text = text.trim();
        let hash = pe_world::BlobRef::of(text.as_bytes()).hash;
        let tag = u64::from_be_bytes(*hash.first_chunk().expect("32 bytes")).max(1);
        if self.now() == tag {
            return false;
        }
        self.draws_now(tag, text);
        if !self.closed {
            self.unwritten += &format!("card {tag:016x} {text}\n");
        }
        true
    }

    fn draws_now(&mut self, tag: u64, text: &str) {
        self.cards.retain(|c| c.0 != tag);
        self.cards.push((tag, text.into()));
    }
}

impl NoteFile {
    /// The whole file anew, through one beside it, so that one that is cut off never takes its place.
    fn write_whole(&self, text: &str) {
        let Some(at) = &self.at else { return };
        let next = at.with_extension("new");
        if let Err(e) = std::fs::write(&next, text).and_then(|()| std::fs::rename(&next, at)) {
            crate::err!("shaders: the notes on them can't be tidied: {e}");
        }
    }

    fn add(&mut self, lines: &str) {
        let Some(at) = &self.at else { return };
        let file = std::fs::OpenOptions::new().create(true).append(true).open(at);
        let done = file.and_then(|mut f| f.write_all(lines.as_bytes()).and_then(|()| f.sync_data()));
        if let Err(e) = done {
            crate::err!("shaders: a note on one can't be written: {e}");
        }
    }
}

fn name(word: Word) -> &'static str {
    Word::ALL.into_iter().find(|(w, _)| *w == word).expect("each has a name").1
}

fn hex(v: &Hash) -> String {
    v.0.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_api::shaders::Shaders as _;
    use std::time::Duration;

    const LEAST: &str = "fn surface(p: Pixel) -> Surface { return surface_default(p); }\n";

    fn block(text: &str, list: Vec<Input>) -> Vec<u8> {
        let inputs = Inputs::new("Water", "", list).unwrap();
        Shader { helpers: pe_shader::HELPERS_VERSION, inputs, text: text.into() }.pack()
    }

    impl PlayerShaders {
        /// Why shader `v` isn't drawn here, once that is settled.
        fn why_not(&self, v: &Hash) -> Option<String> {
            self.not_drawn(v).filter(|why| why != READING && why != UNSEEN)
        }
    }

    /// Shaders over a domain that holds `blocks`, and each one's version.
    fn with(blocks: &[Vec<u8>], notes: Option<PathBuf>) -> (PlayerShaders, Vec<Hash>) {
        let (meshes, store) = (MeshStore::default(), pe_world::BlobStore::default());
        meshes.follow(&store);
        let v = blocks.iter().map(|b| Hash(store.put(b).hash)).collect();
        (PlayerShaders::new(meshes, Programs::default(), notes, Whose::Ours, Settings::in_memory()), v)
    }

    /// The notes' place in a test, gone with all beside it at the end.
    struct Temp(PathBuf);

    impl Drop for Temp {
        fn drop(&mut self) {
            for at in [self.0.clone(), self.0.with_extension("lock"), self.0.with_extension("new")] {
                let _ = std::fs::remove_file(at);
            }
        }
    }

    fn file(name: &str) -> Temp {
        Temp(std::env::temp_dir().join(format!("pe-app-shaders-{name}-{}", std::process::id())))
    }

    /// The game ends, without closing unless it has: what was noted is on the disk, and the next may have the file.
    fn over(s: PlayerShaders) {
        s.0.flush();
        let left = Arc::downgrade(&s.0);
        drop(s);
        let end = Instant::now() + Duration::from_secs(20);
        while left.strong_count() > 0 {
            assert!(Instant::now() < end, "its thread never ends");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn made() -> CustomShader {
        CustomShader { text: LEAST.into(), words: 0, images: vec![], light: None, moves: false }
    }

    /// What need not be the shader's doing gets it one more trial, not two; a refusal is final, and what says nothing of it
    /// leaves the word as it was.
    #[test]
    fn a_trial_that_went_wrong_by_chance_gets_one_more() {
        let why = String::new;
        for was in [Word::New, Word::Late] {
            let again = if was == Word::New { Word::Late } else { Word::Failed };
            for t in [Tried::Broke(why()), Tried::Late(why())] {
                assert_eq!(left_by(&t, was), again, "{t:?}");
            }
            for t in [Tried::Fine([1.0; 3]), Tried::Stopped, Tried::NotHere(why())] {
                assert_eq!(left_by(&t, was), was, "{t:?}");
            }
            assert_eq!(left_by(&Tried::Not(why()), was), Word::Failed);
        }
    }

    /// Gives `v` to the renderer, for the card that draws now.
    fn give(s: &PlayerShaders, v: Hash) {
        let round = lock(&s.0.state).round;
        s.0.give(v, made(), round);
    }

    fn adapter(driver: &str, backend: pe_render::wgpu::Backend) -> AdapterInfo {
        let mut a = AdapterInfo::new(pe_render::wgpu::DeviceType::DiscreteGpu, backend);
        (a.vendor, a.device, a.driver) = (0x10de, 0x2208, driver.into());
        a
    }

    /// Only what was committed here is even read; and what isn't here yet is asked for again.
    #[test]
    fn a_shader_from_elsewhere_isnt_drawn_until_it_is_committed_here() {
        let b = block(LEAST, vec![]);
        let (s, v) = with(std::slice::from_ref(&b), None);
        assert!(s.shader(&Hash([9; 32])).is_none() && s.why_not(&Hash([9; 32])).is_none(), "still on its way");
        assert!(s.shader(&v[0]).is_none());
        assert_eq!(s.why_not(&v[0]).as_deref(), Some(NOT_OURS));
        s.committed(&b);
        assert_eq!(s.not_drawn(&v[0]).as_deref(), Some(UNSEEN));
        assert!(s.shader(&v[0]).is_none());
        let end = Instant::now() + Duration::from_secs(20);
        while s.why_not(&v[0]).is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(s.why_not(&v[0]).unwrap().contains(NO_PROGRAM), "it was to be read");
    }

    /// Everyone's are drawn unless the game was started otherwise; and then not even one's own are read. Red: with nobody's
    /// as what an empty [`DRAW_VAR`] says.
    #[test]
    fn everyones_are_drawn_unless_the_game_was_started_otherwise() {
        assert_eq!([None, Some(""), Some("all"), Some("yes")].map(Whose::said), [Whose::Everyones; 4]);
        assert_eq!([Some("0"), Some("1")].map(Whose::said), [Whose::Nobodys, Whose::Ours]);
        let (meshes, store) = (MeshStore::default(), pe_world::BlobStore::default());
        meshes.follow(&store);
        let b = block(LEAST, vec![]);
        let v = Hash(store.put(&b).hash);
        let s = PlayerShaders::new(meshes, Programs::default(), None, Whose::Nobodys, Settings::in_memory());
        s.committed(&b);
        assert!(s.shader(&v).is_none());
        assert_eq!(s.why_not(&v).as_deref(), Some(OFF));
    }

    /// Turned off, none is read or tried, and none is blamed for it. Turned on again, each goes on where it was.
    #[test]
    fn the_setting_turns_them_all_off() {
        let b = block(LEAST, vec![]);
        let (s, v) = with(std::slice::from_ref(&b), None);
        s.committed(&b);
        let set = |on| s.0.settings.set(SHOWN, crate::settings::SettingValue::Bool(on)).unwrap();
        assert!(!s.off());
        set(false);
        assert!(s.off());
        assert_eq!(s.why_not(&v[0]).as_deref(), Some(TURNED_OFF));
        lock(&s.0.state).here.insert(v[0], Stand::Reading);
        set(true);
        assert_eq!(s.not_drawn(&v[0]).as_deref(), Some(READING));
        set(false);
        s.0.work(v[0], &b);
        set(true);
        assert!(s.why_not(&v[0]).is_none() && !lock(&s.0.state).here.contains_key(&v[0]), "it is asked for again");
        give(&s, v[0]);
        assert_eq!(s.not_drawn(&v[0]), None);
    }

    /// One that was in the picture when the game ended is drawn again in the next run, also if it was new then. Red: with a word
    /// for what the renderer has just got.
    #[test]
    fn a_shader_that_may_have_ended_the_game_is_drawn_again() {
        let at = file("again");
        let b = block(LEAST, vec![]);
        let (s, v) = with(std::slice::from_ref(&b), Some(at.0.clone()));
        s.committed(&b);
        give(&s, v[0]);
        assert!(s.shader(&v[0]).is_some());
        over(s);
        let (s, _) = with(std::slice::from_ref(&b), Some(at.0.clone()));
        assert_eq!(s.0.may_draw(&v[0], &made(), &[]), Ok(0), "without another trial");
        assert!(s.shader(&v[0]).is_none() && s.why_not(&v[0]).is_none_or(|why| why.contains(NO_PROGRAM)));
    }

    /// How a shader did is only true of the card and driver it was tried on, and is known again when that one draws again: the
    /// window and the headset take turns. Who committed it is known on every card.
    #[test]
    fn each_card_has_words_of_its_own() {
        let at = file("card");
        let v = [Hash([1; 32]), Hash([2; 32])];
        let known = |n: &Notes| v.map(|v| (n.ours(&v), n.word(&v)));
        let (window, headset) = ("dx12:10de:2208 NVIDIA 1.0", "vulkan:10de:2208 NVIDIA 1.0");
        {
            let (mut n, mut f) = Notes::load(Some(at.0.clone()));
            assert!(n.card(window) && !n.card(window), "the same");
            n.committed(&v[0]);
            n.write(Word::Failed, &v[0]);
            n.write(Word::Fine, &v[1]);
            f.add(&std::mem::take(&mut n.unwritten));
        }
        {
            let (mut n, mut f) = Notes::load(Some(at.0.clone()));
            assert!(!n.card(window));
            assert_eq!(known(&n), [(true, Word::Failed), (false, Word::Fine)]);
            assert!(n.card(headset));
            assert_eq!(known(&n), [(true, Word::New), (false, Word::New)]);
            n.write(Word::Late, &v[0]);
            f.add(&std::mem::take(&mut n.unwritten));
        }
        let (mut n, mut f) = Notes::load(Some(at.0.clone()));
        assert!(!n.card(headset));
        assert_eq!(known(&n), [(true, Word::Late), (false, Word::New)], "its trial took too long in VR");
        assert!(n.card(window));
        assert_eq!(known(&n), [(true, Word::Failed), (false, Word::Fine)]);
        // Only the last few are kept.
        (0..MOST_CARDS).for_each(|k| assert!(n.card(&format!("another {k}\n"))));
        f.add(&n.unwritten);
        drop(f);
        let (mut n, _f) = Notes::load(Some(at.0.clone()));
        assert!(n.card(window));
        assert_eq!(known(&n), [(true, Word::New), (false, Word::New)]);
    }

    /// What was given out for one card is only known of that one, and what is being tried on it says nothing of the next.
    #[test]
    fn another_card_starts_anew() {
        use pe_render::wgpu::Backend::{Dx12, Vulkan};
        let blocks: Vec<Vec<u8>> = (0..2).map(|k| block(&format!("{LEAST}// {k}"), vec![])).collect();
        let (s, v) = with(&blocks, None);
        s.card(&adapter("1.0", Dx12));
        let word = |v: &Hash| lock(&s.0.state).notes.word(v);
        give(&s, v[0]);
        assert!(s.shader(&v[0]).is_some());
        let round = lock(&s.0.state).round;
        s.card(&adapter("1.0", Dx12));
        assert!(s.shader(&v[0]).is_some() && lock(&s.0.state).round == round, "the same card made anew");
        s.card(&adapter("1.0", Vulkan));
        assert_ne!(lock(&s.0.state).round, round, "a trial for the old one counts no more");
        assert!(!matches!(lock(&s.0.state).here.get(&v[0]), Some(Stand::Drawn(_))), "it hasn't been tried on this one");
        assert_eq!(word(&v[0]), Word::New, "nor drawn there");
        s.0.give(v[1], made(), round);
        assert!(s.shader(&v[1]).is_none(), "the trial that let it through was on the other one");
        s.card(&adapter("1.0", Dx12));
        assert_eq!(word(&v[0]), Word::Fine, "it was there");
    }

    /// Whoever writes to the disk doesn't hold up the renderer, which asks and tells in the middle of a picture.
    #[test]
    fn the_renderer_never_waits_for_the_disk() {
        let at = file("disk");
        let blocks: Vec<Vec<u8>> = (0..2).map(|k| block(&format!("{LEAST}// {k}"), vec![])).collect();
        let (s, v) = with(&blocks, Some(at.0.clone()));
        blocks.iter().for_each(|b| s.committed(b));
        let writing = lock(&s.0.file);
        let (tell, told) = mpsc::channel();
        let render = s.clone();
        std::thread::spawn(move || {
            render.card(&adapter("1.0", pe_render::wgpu::Backend::Vulkan));
            render.shader(&v[0]);
            render.failed(&v[1], "no");
            let _ = tell.send(render.again());
        });
        assert!(told.recv_timeout(Duration::from_secs(10)).is_ok(), "it waits for the disk");
        drop(writing);
    }

    /// Once the game closes, a trial that ends well just then changes nothing: the next run would take its line for a game that
    /// ended over it.
    #[test]
    fn nothing_is_begun_or_noted_once_the_game_closes() {
        let at = file("closing");
        let blocks: Vec<Vec<u8>> = (0..2).map(|k| block(&format!("{LEAST}// {k}"), vec![])).collect();
        let (s, v) = with(&blocks, Some(at.0.clone()));
        blocks.iter().for_each(|b| s.committed(b));
        s.close();
        let before = std::fs::read_to_string(&at.0).unwrap();
        give(&s, v[0]);
        assert_eq!(s.0.may_draw(&v[1], &made(), &[]), Err(No::NotYet));
        assert!(v.iter().all(|v| s.shader(v).is_none()));
        let state = lock(&s.0.state);
        assert!(state.here.is_empty() && state.work.is_none());
        drop(state);
        s.0.flush();
        assert_eq!(std::fs::read_to_string(&at.0).unwrap(), before);
    }

    /// A second game on this computer knows what the first has noted, takes nothing of it for the end of a game, and writes
    /// nothing.
    #[test]
    fn a_second_game_leaves_the_notes_alone() {
        let at = file("two");
        let b = block(LEAST, vec![]);
        let (s, v) = with(std::slice::from_ref(&b), Some(at.0.clone()));
        lock(&s.0.state).notes.write(Word::Apart, &v[0]);
        s.0.flush();
        let before = std::fs::read_to_string(&at.0).unwrap();
        let (t, _) = with(std::slice::from_ref(&b), Some(at.0.clone()));
        assert_eq!(lock(&t.0.state).notes.word(&v[0]), Word::Apart);
        t.committed(&b);
        t.close();
        assert_eq!(std::fs::read_to_string(&at.0).unwrap(), before);
        over(t);
        over(s);
        let (s, _) = with(std::slice::from_ref(&b), Some(at.0.clone()));
        assert_eq!(lock(&s.0.state).notes.word(&v[0]), Word::Late, "that game ended over it");
    }

    /// A game started while the one before is still ending has the notes for itself. Red: `close` keeps the file.
    #[test]
    fn the_next_game_has_the_notes_once_this_one_closed() {
        let at = file("next");
        let blocks: Vec<Vec<u8>> = (0..2).map(|k| block(&format!("{LEAST}// {k}"), vec![])).collect();
        let (s, v) = with(&blocks, Some(at.0.clone()));
        s.committed(&blocks[0]);
        s.close();
        let (t, _) = with(&blocks, Some(at.0.clone()));
        t.committed(&blocks[1]);
        t.0.flush();
        let (n, _) = Notes::load(Some(at.0.clone()));
        assert_eq!(v.iter().map(|v| n.ours(v)).collect::<Vec<_>>(), [true, true], "what both committed is known");
        over(t);
        over(s);
    }

    /// A trial that was cut off, or took too long, is had once more in a later run and no more than that.
    #[test]
    fn a_trial_that_didn_t_end_is_had_once_more() {
        let at = file("late");
        let v = Hash([1; 32]);
        let next = |word: Word, close: bool| {
            {
                let (mut n, mut f) = Notes::load(Some(at.0.clone()));
                n.write(word, &v);
                if close {
                    n.stop_trials();
                }
                f.add(&n.unwritten);
            }
            Notes::load(Some(at.0.clone())).0.word(&v)
        };
        assert_eq!(next(Word::Apart, true), Word::New, "the player closed the game");
        assert_eq!(next(Word::Apart, false), Word::Late);
        assert_eq!(next(Word::ApartAgain, true), Word::Late);
        assert_eq!(next(Word::ApartAgain, false), Word::Failed);
    }

    /// The next of a player's shaders is tried however many of theirs failed. Red: with a count of those.
    #[test]
    fn each_shader_is_tried_whatever_became_of_the_others() {
        let blocks: Vec<Vec<u8>> = (0..8).map(|k| block(&format!("{LEAST}// {k}"), vec![])).collect();
        let (s, v) = with(&blocks, None);
        for (v, b) in v.iter().zip(&blocks) {
            s.0.work(*v, b);
            assert!(s.why_not(v).unwrap().contains(NO_PROGRAM), "it was to be read");
        }
    }

    /// The line for it in the settings file, written there by hand before the game starts, turns them all off: none is given to
    /// the renderer, read or tried.
    #[test]
    fn a_line_in_the_settings_file_turns_them_all_off() {
        let at = file("settings");
        std::fs::write(
            &at.0,
            "shaders.players = false
",
        )
        .unwrap();
        let (settings, skipped) = Settings::load(&at.0).unwrap();
        assert!(skipped.is_empty(), "{skipped:?}");
        let (meshes, store) = (MeshStore::default(), pe_world::BlobStore::default());
        meshes.follow(&store);
        let b = block(LEAST, vec![]);
        let v = Hash(store.put(&b).hash);
        let s = PlayerShaders::new(meshes, Programs::default(), None, Whose::Everyones, settings);
        assert!(s.off(), "the renderer draws none");
        s.0.work(v, &b);
        assert!(!lock(&s.0.state).here.contains_key(&v), "nor is it read");
        assert_eq!(s.not_drawn(&v).as_deref(), Some(TURNED_OFF));
    }

    /// Without a card to try it on, a shader isn't drawn; one that has drawn on it before needs no trial. One whose trial
    /// went wrong isn't tried again by itself.
    #[test]
    fn a_shader_is_tried_before_it_is_drawn() {
        let blocks: Vec<Vec<u8>> = (0..2).map(|k| block(&format!("{LEAST}// {k}"), vec![])).collect();
        let (s, v) = with(&blocks, None);
        assert_eq!(s.0.may_draw(&v[0], &made(), &[]), Err(No::Because(NO_CARD.into())));
        assert_eq!(lock(&s.0.state).notes.word(&v[0]), Word::New, "nothing was tried");
        lock(&s.0.state).notes.write(Word::Fine, &v[0]);
        assert_eq!(s.0.may_draw(&v[0], &made(), &[]), Ok(0));
        s.committed(&blocks[1]);
        lock(&s.0.state).notes.write(Word::Failed, &v[1]);
        assert!(s.shader(&v[1]).is_none());
        assert_eq!(s.why_not(&v[1]).as_deref(), Some(FAILED));
        s.committed(&blocks[1]);
        assert_eq!((s.why_not(&v[1]), lock(&s.0.state).notes.word(&v[1])), (None, Word::New), "it gets another try");
    }

    #[test]
    fn defaults_are_words_in_the_order_of_the_inputs() {
        let text = format!(
            "struct Inputs {{ a: vec2<f32>, b: bool, i: i32, u: u32 }}
const DEFAULTS = Inputs(vec2<f32>(1.0, 2.0), true, -1, 7u);
var t: texture_2d<f32>;
{LEAST}"
        );
        let f = pe_shader::finish(&text).unwrap();
        let words = defaults(&Inputs::new("Water", "", f.inputs).unwrap());
        assert_eq!(words, [1f32.to_bits(), 2f32.to_bits(), 1, u32::MAX, 7]);
        assert_eq!(words.len(), f.words as usize);
    }

    /// A list that isn't its text's would have the numbers read in the wrong places.
    #[test]
    fn a_list_that_isnt_its_texts_is_refused() {
        let text = format!("struct Inputs {{ a: f32, b: bool }}\nconst DEFAULTS = Inputs(1.0, true);\n{LEAST}");
        let f = pe_shader::finish(&text).unwrap();
        let of = |list: Vec<Input>| {
            let s = Shader { helpers: 1, inputs: Inputs::new("Water", "", list).unwrap(), text: text.clone() };
            drawable(&s, f.clone())
        };
        assert_eq!(of(f.inputs.clone()).unwrap().words, 2);
        let mut other = f.inputs.clone();
        if let What::F32 { default, .. } = &mut other[0].what {
            default[0] = 2.0;
        }
        assert!(of(other.clone()).is_ok(), "another default is the list's to say");
        other.swap(0, 1);
        assert!(of(other).is_err());
        assert!(of(f.inputs[..1].to_vec()).is_err());
    }

    #[test]
    fn a_text_without_the_program_is_no_mistake_of_the_authors() {
        let (s, _) = with(&[], None);
        assert!(matches!(s.read("Water", LEAST), Err(pe_api::shaders::ShaderRefused::Unavailable(_))));
    }

    #[test]
    fn notes_that_are_damaged_cost_only_themselves() {
        let at = file("notes");
        let (hex, none) = ("ab".repeat(32), "0".repeat(16));
        std::fs::write(
            &at.0,
            format!("ours {hex}\nnonsense\nours 12\nfine {hex}\nfailed {hex} 12\nfine {hex} {none}\n"),
        )
        .unwrap();
        let (n, _f) = Notes::load(Some(at.0.clone()));
        let v = Hash([0xab; 32]);
        assert_eq!((n.order.clone(), n.ours(&v), n.word(&v)), (vec![v], true, Word::Fine));
        assert_eq!(std::fs::read_to_string(&at.0).unwrap(), format!("ours {hex}\nfine {hex} {none}\n"));
    }
}

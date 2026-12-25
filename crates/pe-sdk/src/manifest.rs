//! The manifest (docs/spec/logic.md 3.2): what a script declares, encoded little-endian into a fixed buffer (v0 has
//! no allocator). pe-logic decodes it with [`crate::layout`]'s definitions.
//!
//! Encoding, all integers little-endian, a string is `u32 len` then UTF-8 bytes:
//! - `MANIFEST_MAGIC`, `u32 abi`, `u32 sdk`, `u32 batch_addr`, `u32 batch_cap`;
//! - (SDK 4) `u32` uses, each another script: the alias this script calls it by, then its asset id (32 bytes). A
//!   component of that script is named `alias.Component` in the lists below;
//! - `u32` components, each: name, `u32 size`, `u32 align`, `u32` fields, each: name, `u8 kind` (the kind's code,
//!   and a colour's space in the high three bits: [`crate::layout::field_byte`]), `u32 count`, `u32 offset`;
//! - `u32` systems, each: name, `u8 stage`, `u8 flags` ([`crate::layout::FLAG_CREATES`],
//!   [`crate::layout::FLAG_PHYSICS`], [`crate::layout::FLAG_MEMBERS`],
//!   [`crate::layout::FLAG_DRAWS`]), (SDK 4) `u8 context`
//!   ([`crate::layout::Context`]; the stage is 0 unless it is a step system), `u32` bound, each: component name, `u8
//!   access`, then (SDK 3, manifest v3) three field lists, the fields it reads, writes and reads as last step's
//!   (`prev`), each a `u32` count of ascending `u32` field indices, or the count [`EVERY_FIELD`] alone for every
//!   field, then (SDK 4) `u8 through` and, when 1, a `u32` index into this bound list and a `u32` field of it: the
//!   row is the one on the object that field names; `u32` reads_other, each a component name and (SDK 3) `u8 prev`;
//!   `u32` emits, each: event name, `u8 once_per_player`; (SDK 4) `u32` calls, each: the callee's alias, the method's
//!   name, its arguments and its results; and for a method, its own arguments and results. A list of values is a
//!   `u32` count, each value `u8 kind` and `u32 count`; (SDK 5) `u32` components whose change it waits for, each: name
//!   and a field list as above; (SDK 6) `u32` components it sets on other objects, each: name, then three field lists as
//!   for a bound one: the fields it reads, sets, and none;
//! - only when some field has a per-player mode (logic.md 7.4), so a script without any keeps its bytes: `u32`
//!   modes (at least 1), each: `u32 component` and `u32 field` (indices into the lists above, ascending), `u8 mode`
//!   (1 decoupled, 2 desynchronized), `u8 selector` ([`crate::component::Selector`]'s code; 0 when
//!   desynchronized).

use crate::component::{ComponentInfo, FieldDesc, FieldMode};
use crate::layout::{
    Access, Context, FLAG_CREATES, FLAG_DRAWS, FLAG_MEMBERS, FLAG_PHYSICS, FieldKind, MANIFEST_MAGIC, SDK_VERSION,
    Stage, field_byte,
};

/// Another script this one names (SDK 4): the alias it goes by here, and its asset id, which every version of it keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Use {
    pub alias: &'static str,
    pub asset: [u8; 32],
}

/// An asset id from its 64 hex digits, as `script!`'s `uses` takes it. Anything else doesn't compile.
pub const fn asset_id(hex: &str) -> [u8; 32] {
    const fn digit(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => panic!("a script's asset id is 64 hex digits"),
        }
    }
    let b = hex.as_bytes();
    assert!(b.len() == 64, "a script's asset id is 64 hex digits");
    let (mut out, mut i) = ([0; 32], 0);
    while i < 32 {
        out[i] = digit(b[2 * i]) << 4 | digit(b[2 * i + 1]);
        i += 1;
    }
    out
}

/// A method's arguments or results: each a kind and how many of it.
pub type Values = &'static [(FieldKind, u32)];

/// A method of another script a system calls (SDK 4), with the signature the caller expects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call {
    pub alias: &'static str,
    pub method: &'static str,
    pub args: Values,
    pub results: Values,
}

/// One system's declaration.
#[derive(Clone, Copy, Debug)]
pub struct SystemInfo {
    pub name: &'static str,
    /// A step system's stage; no other context has one.
    pub stage: Stage,
    pub context: Context,
    /// Components every bound object has, read or written, in the batch's column order.
    pub bound: &'static [(&'static str, Access)],
    /// The fields of each bound component it reads, writes and reads as last step's, parallel to `bound`. Empty: the
    /// whole component, read or written as its access says (manifests v1 and v2's grain).
    pub grain: &'static [Grain],
    pub reads_other: &'static [&'static str],
    /// Which `reads_other` components it reads as last step's (`prev`), parallel to it; empty: none.
    pub prev_other: &'static [bool],
    /// Event types it may emit, and whether each is once per player (else once for the world).
    pub emits: &'static [(&'static str, bool)],
    pub creates: bool,
    /// It may set velocities and place players (logic.md 3.2's `physics`).
    pub physics: bool,
    /// It reads the member list.
    pub members: bool,
    /// A per-frame system that places its objects in the picture.
    pub draws: bool,
    /// For a link's input read through a reference, the bound component (its index in `bound`) and the field of it that
    /// names the object, parallel to `bound`; empty: every row is the bound object's own.
    pub through: &'static [Option<(u32, u32)>],
    pub calls: &'static [Call],
    /// A method's own arguments and results.
    pub args: Values,
    pub results: Values,
    /// The fields of its bound components a step system waits for (SDK 5): it runs only on objects where one has changed.
    /// Empty: it runs in every step.
    pub when: &'static [(&'static str, Fields)],
    /// The components it sets on other objects (SDK 6), each with the fields it sets and those it only reads there.
    pub sets: &'static [(&'static str, Grain)],
}

impl SystemInfo {
    /// A step system that declares nothing: the base for a literal's fields left out.
    pub const EMPTY: SystemInfo = SystemInfo {
        name: "",
        stage: Stage::PrePhysics,
        context: Context::Step,
        bound: &[],
        grain: &[],
        reads_other: &[],
        prev_other: &[],
        emits: &[],
        creates: false,
        physics: false,
        members: false,
        draws: false,
        through: &[],
        calls: &[],
        args: &[],
        results: &[],
        when: &[],
        sets: &[],
    };
}

/// Whether a system of `context` may write what `grain` says it writes of component `name`: a per-frame system may write
/// only per-player fields, as far as the script knows them. That is for its own components; the mode of an engine's
/// field or another script's is set in the world, where the runner drops a write that may not be. A binding that writes
/// the whole component needs one such field.
pub const fn may_write_in(context: Context, name: &str, fields: &[FieldDesc], grain: &Grain) -> bool {
    if !matches!(context, Context::Frame) {
        return true;
    }
    let (b, mut k) = (name.as_bytes(), 0);
    while k < b.len() {
        if b[k] == b'.' {
            return true;
        }
        k += 1;
    }
    match grain.writes {
        Fields::All => {
            let mut i = 0;
            while i < fields.len() {
                if fields[i].mode.is_some() {
                    return true;
                }
                i += 1;
            }
            false
        }
        Fields::List(l) => {
            let mut i = 0;
            while i < l.len() {
                if fields[l[i] as usize].mode.is_none() {
                    return false;
                }
                i += 1;
            }
            true
        }
    }
}

/// The count that stands for every field of a component in a manifest v3 field list.
pub const EVERY_FIELD: u32 = u32::MAX;

/// Some fields of a component, or all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fields {
    All,
    /// Field indices, ascending, none twice.
    List(&'static [u32]),
}

impl Fields {
    pub const NONE: Fields = Fields::List(&[]);

    const fn has(&self, i: u32) -> bool {
        match self {
            Fields::All => true,
            Fields::List(l) => {
                let mut k = 0;
                while k < l.len() {
                    if l[k] == i {
                        return true;
                    }
                    k += 1;
                }
                false
            }
        }
    }

    const fn is_empty(&self) -> bool {
        matches!(self, Fields::List(l) if l.is_empty())
    }
}

/// Which fields of one bound component a system reads, writes, and reads as they were before this step's writes
/// (`prev`) (logic.md 3.5, manifest v3). A field is in at most one list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grain {
    pub reads: Fields,
    pub writes: Fields,
    pub prev: Fields,
}

impl Grain {
    /// A `read:` binding: `prev` says whether its fields are read as last step's.
    pub const fn read(prev: bool, fields: Fields) -> Grain {
        if prev {
            Grain { reads: Fields::NONE, writes: Fields::NONE, prev: fields }
        } else {
            Grain { reads: fields, writes: Fields::NONE, prev: Fields::NONE }
        }
    }

    /// A `write:` binding's field list. The system builds only if it writes some field and names none twice.
    pub const fn write(reads: &'static [u32], writes: &'static [u32], prev: &'static [u32]) -> Grain {
        assert!(!writes.is_empty(), "a write: binding's field list must mark some field `mut`");
        let g = Grain { reads: Fields::List(reads), writes: Fields::List(writes), prev: Fields::List(prev) };
        let mut k = 0;
        while k < reads.len() {
            assert!(!g.writes.has(reads[k]) && !g.prev.has(reads[k]), "a field is named twice");
            k += 1;
        }
        k = 0;
        while k < prev.len() {
            assert!(!g.writes.has(prev[k]), "a field is named twice");
            k += 1;
        }
        g
    }

    /// A whole component read or written, as manifests v1 and v2 declare it.
    pub const fn whole(access: Access) -> Grain {
        match access {
            Access::Read => Grain { reads: Fields::All, writes: Fields::NONE, prev: Fields::NONE },
            Access::Write => Grain { reads: Fields::NONE, writes: Fields::All, prev: Fields::NONE },
        }
    }

    /// Whether it names no field at all.
    pub const fn is_empty(&self) -> bool {
        self.reads.is_empty() && self.writes.is_empty() && self.prev.is_empty()
    }
}

/// The index of the field called `name` in `fields`; a system naming a field its component lacks doesn't build.
pub const fn field(fields: &[FieldDesc], name: &str) -> u32 {
    let mut i = 0;
    while i < fields.len() {
        let (a, b) = (fields[i].name.as_bytes(), name.as_bytes());
        if a.len() == b.len() {
            let mut k = 0;
            while k < a.len() && a[k] == b[k] {
                k += 1;
            }
            if k == a.len() {
                return i as u32;
            }
        }
        i += 1;
    }
    panic!("a system names a field its component doesn't have")
}

/// A link's reference `binding.name`: the binding's index among `own` (names and fields) and the field's in it. A
/// reference that isn't one object id of a binding of the link's own object doesn't build.
pub const fn reference(own: &[(&str, &[FieldDesc])], binding: &str, name: &str) -> (u32, u32) {
    let mut i = 0;
    while i < own.len() {
        let (a, b) = (own[i].0.as_bytes(), binding.as_bytes());
        let mut k = 0;
        while k < a.len() && k < b.len() && a[k] == b[k] {
            k += 1;
        }
        if k == a.len() && k == b.len() {
            let f = field(own[i].1, name);
            let desc = &own[i].1[f as usize];
            assert!(matches!(desc.kind, FieldKind::ObjectId) && desc.count == 1, "a reference is one object id");
            return (i as u32, f);
        }
        i += 1;
    }
    panic!("a reference names no binding of the link's own object")
}

/// `l` ascending; a field named twice doesn't build.
pub const fn sorted<const N: usize>(mut l: [u32; N]) -> [u32; N] {
    let mut i = 1;
    while i < N {
        let mut k = i;
        while k > 0 && l[k - 1] > l[k] {
            let t = l[k];
            l[k] = l[k - 1];
            l[k - 1] = t;
            k -= 1;
        }
        i += 1;
    }
    let mut i = 1;
    while i < N {
        assert!(l[i - 1] != l[i], "a field is named twice");
        i += 1;
    }
    l
}

/// Writes into a byte slice; reports overflow instead of panicking.
pub struct Writer<'a> {
    buf: &'a mut [u8],
    pub len: usize,
    pub overflow: bool,
}

impl<'a> Writer<'a> {
    pub fn new(buf: &'a mut [u8]) -> Self {
        Writer { buf, len: 0, overflow: false }
    }

    pub fn bytes(&mut self, b: &[u8]) {
        match self.buf.get_mut(self.len..self.len + b.len()) {
            Some(d) => {
                d.copy_from_slice(b);
                self.len += b.len();
            }
            None => self.overflow = true,
        }
    }

    pub fn u8(&mut self, v: u8) {
        self.bytes(&[v]);
    }

    pub fn u32(&mut self, v: u32) {
        self.bytes(&v.to_le_bytes());
    }

    pub fn str(&mut self, s: &str) {
        self.u32(s.len() as u32);
        self.bytes(s.as_bytes());
    }

    fn fields(&mut self, f: &Fields) {
        match f {
            Fields::All => self.u32(EVERY_FIELD),
            Fields::List(l) => {
                self.u32(l.len() as u32);
                l.iter().for_each(|&i| self.u32(i));
            }
        }
    }

    fn values(&mut self, v: Values) {
        self.u32(v.len() as u32);
        for &(kind, count) in v {
            self.u8(kind as u8);
            self.u32(count);
        }
    }
}

/// Encode a manifest into `buf`; returns its length, or `None` if it does not fit.
pub fn encode(
    buf: &mut [u8],
    abi: u32,
    batch: (u32, u32),
    uses: &[Use],
    components: &[ComponentInfo],
    systems: &[SystemInfo],
) -> Option<usize> {
    let mut w = Writer::new(buf);
    w.bytes(&MANIFEST_MAGIC);
    w.u32(abi);
    w.u32(SDK_VERSION);
    w.u32(batch.0);
    w.u32(batch.1);
    w.u32(uses.len() as u32);
    for u in uses {
        w.str(u.alias);
        w.bytes(&u.asset);
    }
    w.u32(components.len() as u32);
    for c in components {
        w.str(c.name);
        w.u32(c.size);
        w.u32(c.align);
        w.u32(c.fields.len() as u32);
        for f in c.fields {
            w.str(f.name);
            w.u8(field_byte(f.kind, f.color));
            w.u32(f.count);
            w.u32(f.offset);
        }
    }
    w.u32(systems.len() as u32);
    for s in systems {
        w.str(s.name);
        w.u8(if s.context == Context::Step { s.stage as u8 } else { 0 });
        w.u8(if s.creates { FLAG_CREATES } else { 0 }
            | if s.physics { FLAG_PHYSICS } else { 0 }
            | if s.members { FLAG_MEMBERS } else { 0 }
            | if s.draws { FLAG_DRAWS } else { 0 });
        w.u8(s.context as u8);
        w.u32(s.bound.len() as u32);
        for (i, (name, a)) in s.bound.iter().enumerate() {
            w.str(name);
            w.u8(*a as u8);
            let g = s.grain.get(i).copied().unwrap_or(Grain::whole(*a));
            for f in [g.reads, g.writes, g.prev] {
                w.fields(&f);
            }
            match s.through.get(i).copied().flatten() {
                None => w.u8(0),
                Some((bound, field)) => {
                    w.u8(1);
                    w.u32(bound);
                    w.u32(field);
                }
            }
        }
        w.u32(s.reads_other.len() as u32);
        for (i, name) in s.reads_other.iter().enumerate() {
            w.str(name);
            w.u8(s.prev_other.get(i).copied().unwrap_or(false) as u8);
        }
        w.u32(s.emits.len() as u32);
        for (name, per_player) in s.emits {
            w.str(name);
            w.u8(*per_player as u8);
        }
        w.u32(s.calls.len() as u32);
        for c in s.calls {
            w.str(c.alias);
            w.str(c.method);
            w.values(c.args);
            w.values(c.results);
        }
        if s.context == Context::Method {
            w.values(s.args);
            w.values(s.results);
        }
        w.u32(s.when.len() as u32);
        for (name, fields) in s.when {
            w.str(name);
            w.fields(fields);
        }
        w.u32(s.sets.len() as u32);
        for (name, g) in s.sets {
            w.str(name);
            for f in [g.reads, g.writes, g.prev] {
                w.fields(&f);
            }
        }
    }
    let modes = || {
        (components.iter().enumerate())
            .flat_map(|(i, c)| c.fields.iter().enumerate().map(move |(j, f)| (i, j, f.mode)))
            .filter_map(|(i, j, m)| m.map(|m| (i, j, m)))
    };
    let n = modes().count();
    if n > 0 {
        w.u32(n as u32);
        for (i, j, m) in modes() {
            w.u32(i as u32);
            w.u32(j as u32);
            let (mode, selector) = match m {
                FieldMode::Decoupled(s) => (1, s as u8),
                FieldMode::Desynchronized => (2, 0),
            };
            w.u8(mode);
            w.u8(selector);
        }
    }
    if w.overflow { None } else { Some(w.len) }
}

//! The manifest (docs/spec/logic.md 3.2): what a script declares, encoded little-endian into a fixed buffer (v0 has
//! no allocator). pe-logic decodes it with [`crate::layout`]'s definitions.
//!
//! Encoding, all integers little-endian, a string is `u32 len` then UTF-8 bytes:
//! - `MANIFEST_MAGIC`, `u32 abi`, `u32 sdk`, `u32 batch_addr`, `u32 batch_cap`;
//! - `u32` components, each: name, `u32 size`, `u32 align`, `u32` fields, each: name, `u8 kind` (the kind's code,
//!   and a colour's space in the high three bits: [`crate::layout::field_byte`]), `u32 count`, `u32 offset`;
//! - `u32` systems, each: name, `u8 stage`, `u8 flags` ([`crate::layout::FLAG_CREATES`],
//!   [`crate::layout::FLAG_PHYSICS`]), `u32` bound, each: component name, `u8 access`, then (SDK 3, manifest v3)
//!   three field lists, the fields it reads, writes and reads as last step's (`prev`), each a `u32` count of
//!   ascending `u32` field indices, or the count [`EVERY_FIELD`] alone for every field; `u32` reads_other, each a
//!   component name and (SDK 3) `u8 prev`; `u32` emits, each: event name, `u8 once_per_player`;
//! - only when some field has a per-player mode (logic.md 7.4), so a script without any keeps its bytes: `u32`
//!   modes (at least 1), each: `u32 component` and `u32 field` (indices into the lists above, ascending), `u8 mode`
//!   (1 decoupled, 2 desynchronized), `u8 selector` ([`crate::component::Selector`]'s code; 0 when
//!   desynchronized).

use crate::component::{ComponentInfo, FieldDesc, FieldMode};
use crate::layout::{Access, FLAG_CREATES, FLAG_PHYSICS, MANIFEST_MAGIC, SDK_VERSION, Stage, field_byte};

/// One system's declaration.
#[derive(Clone, Copy, Debug)]
pub struct SystemInfo {
    pub name: &'static str,
    pub stage: Stage,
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
}

/// Encode a manifest into `buf`; returns its length, or `None` if it does not fit.
pub fn encode(
    buf: &mut [u8],
    abi: u32,
    batch: (u32, u32),
    components: &[ComponentInfo],
    systems: &[SystemInfo],
) -> Option<usize> {
    let mut w = Writer::new(buf);
    w.bytes(&MANIFEST_MAGIC);
    w.u32(abi);
    w.u32(SDK_VERSION);
    w.u32(batch.0);
    w.u32(batch.1);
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
        w.u8(s.stage as u8);
        w.u8(if s.creates { FLAG_CREATES } else { 0 } | if s.physics { FLAG_PHYSICS } else { 0 });
        w.u32(s.bound.len() as u32);
        for (i, (name, a)) in s.bound.iter().enumerate() {
            w.str(name);
            w.u8(*a as u8);
            let g = s.grain.get(i).copied().unwrap_or(Grain::whole(*a));
            for f in [g.reads, g.writes, g.prev] {
                match f {
                    Fields::All => w.u32(EVERY_FIELD),
                    Fields::List(l) => {
                        w.u32(l.len() as u32);
                        for &i in l {
                            w.u32(i);
                        }
                    }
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

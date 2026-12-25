//! The binary layout shared by a script (the guest) and pe-logic (the host): the batch header, the field kinds, the
//! command records and the manifest's encoding (docs/spec/logic.md 3.2, 3.3). Both sides use these definitions, so
//! there is one source of truth.

/// The manifest's first four bytes.
pub const MANIFEST_MAGIC: [u8; 4] = *b"PEM1";

/// pe-sdk's version, recorded in the manifest and pinned under the SDK hash in `CommitScript`.
pub const SDK_VERSION: u32 = 6;

/// The most components one system may bind.
pub const MAX_BOUND: usize = 8;

/// Size and maximum count of query records in one host call.
pub const NEAR_BYTES: usize = 32;
pub const MAX_NEAR: usize = 256;

/// The flags of `query_near_with`. Any other bit faults the call.
pub mod near {
    /// What is switched off counts too: an object, or the component that is searched for.
    pub const INCLUDE_DISABLED: u32 = 1;
}

/// Alignment of the batch area and of every column in it.
pub const BATCH_ALIGN: usize = 16;

/// The batch header, at the start of the batch area. Offsets are from the start of the area.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BatchHeader {
    pub frame: u64,
    /// The domain's seed.
    pub seed: u64,
    /// The world's simulation rate.
    pub rate_hz: u32,
    /// Rows in this batch.
    pub n: u32,
    /// Offset of the `n` object ids (16 bytes each), sorted by id.
    pub ids: u32,
    /// Offset and capacity in bytes of the command buffer; `cmd_len` is what the guest wrote.
    pub cmd: u32,
    pub cmd_cap: u32,
    pub cmd_len: u32,
    /// Offset of each bound component's column, in the order of the system's `bound` list.
    pub columns: [u32; MAX_BOUND],
    /// 1 if a pure link that drives something the system reads has objects waiting for their turn (logic.md 3.7).
    pub late: u32,
    /// Offset of the rows' [`Mark`]s; 0 if the host wants none.
    pub marks: u32,
}

pub const HEADER_BYTES: usize = core::mem::size_of::<BatchHeader>();

impl BatchHeader {
    /// The header's bytes: its fields in order, little-endian (repr(C) of integers has no padding).
    pub fn to_bytes(&self) -> [u8; HEADER_BYTES] {
        let mut b = [0u8; HEADER_BYTES];
        b[0..8].copy_from_slice(&self.frame.to_le_bytes());
        b[8..16].copy_from_slice(&self.seed.to_le_bytes());
        let words = [self.rate_hz, self.n, self.ids, self.cmd, self.cmd_cap, self.cmd_len];
        for (k, w) in words.iter().chain(&self.columns).chain(&[self.late, self.marks]).enumerate() {
            b[16 + 4 * k..20 + 4 * k].copy_from_slice(&w.to_le_bytes());
        }
        b
    }

    pub fn from_bytes(b: &[u8; HEADER_BYTES]) -> BatchHeader {
        let w = |k: usize| u32::from_le_bytes(b[16 + 4 * k..20 + 4 * k].try_into().unwrap());
        let mut columns = [0u32; MAX_BOUND];
        for (k, c) in columns.iter_mut().enumerate() {
            *c = w(6 + k);
        }
        BatchHeader {
            frame: u64::from_le_bytes(b[0..8].try_into().unwrap()),
            seed: u64::from_le_bytes(b[8..16].try_into().unwrap()),
            rate_hz: w(0),
            n: w(1),
            ids: w(2),
            cmd: w(3),
            cmd_cap: w(4),
            cmd_len: w(5),
            columns,
            late: w(6 + MAX_BOUND),
            marks: w(7 + MAX_BOUND),
        }
    }
}

/// What the guest notes about each row of a step system's batch, so that the host knows what each one cost and gave
/// (logic.md 4.5), and which was running when a call failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    /// The fuel left as the row's body began, and as it ended. The metering pass writes both. Of a row that isn't done
    /// the second is what the host put there ([`Mark::NOT_YET`]).
    pub fuel: [i64; 2],
    /// `cmd_len` as it ended.
    pub cmd_end: u32,
}

pub const MARK_BYTES: usize = 24;
/// Where `cmd_end` sits in a mark.
pub const MARK_CMD_AT: usize = 16;

impl Mark {
    /// What the host writes over both before a call: no fuel that is left is this low.
    pub const NOT_YET: i64 = i64::MIN;

    pub fn from_bytes(b: &[u8; MARK_BYTES]) -> Mark {
        let at = |k: usize| i64::from_le_bytes(b[8 * k..8 * k + 8].try_into().unwrap());
        Mark { fuel: [at(0), at(1)], cmd_end: at(2) as u32 }
    }
}

/// Where `cmd_len` sits in the header: the host reads it back after a call.
pub const CMD_LEN_AT: usize = core::mem::offset_of!(BatchHeader, cmd_len);

/// The kind of a component field, as the store knows it (pe-sim `FieldKind`, plus `Pos` from WS-world, logic.md 9).
/// Codes stay below 32: the manifest's field byte keeps a colour's space in its high three bits ([`field_byte`]).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    U8 = 1,
    U16 = 2,
    U32 = 3,
    U64 = 4,
    I8 = 5,
    I16 = 6,
    I32 = 7,
    I64 = 8,
    /// Must be finite.
    F32 = 9,
    /// Must be finite.
    F64 = 10,
    /// One byte, 0 or 1.
    Bool = 11,
    /// An object id, 16 bytes (pe-seams `ObjectId`).
    ObjectId = 12,
    /// A position: three `i64` chunk indices and three `f64` offsets, 48 bytes (logic.md 8).
    Pos = 13,
    MemberKey = 14,
    Hash = 15,
}

impl FieldKind {
    pub const fn size(self) -> u32 {
        match self {
            FieldKind::U8 | FieldKind::I8 | FieldKind::Bool => 1,
            FieldKind::U16 | FieldKind::I16 => 2,
            FieldKind::U32 | FieldKind::I32 | FieldKind::F32 => 4,
            FieldKind::U64 | FieldKind::I64 | FieldKind::F64 => 8,
            FieldKind::ObjectId => 16,
            FieldKind::Pos => 48,
            FieldKind::MemberKey | FieldKind::Hash => 32,
        }
    }

    pub const fn align(self) -> u32 {
        match self {
            FieldKind::MemberKey | FieldKind::Hash => 1,
            FieldKind::ObjectId | FieldKind::Pos => 8,
            _ => self.size(),
        }
    }

    pub const fn from_code(c: u8) -> Option<FieldKind> {
        Some(match c {
            1 => FieldKind::U8,
            2 => FieldKind::U16,
            3 => FieldKind::U32,
            4 => FieldKind::U64,
            5 => FieldKind::I8,
            6 => FieldKind::I16,
            7 => FieldKind::I32,
            8 => FieldKind::I64,
            9 => FieldKind::F32,
            10 => FieldKind::F64,
            11 => FieldKind::Bool,
            12 => FieldKind::ObjectId,
            13 => FieldKind::Pos,
            14 => FieldKind::MemberKey,
            15 => FieldKind::Hash,
            _ => return None,
        })
    }
}

/// The colour space of a field that holds a colour (pe-sim `ColorSpace`; world-model.md 3.6). The only one is linear
/// light with sRGB (Rec. 709) primaries and straight alpha in a fourth element. It changes nothing about the floats;
/// it tells a reader, the WorldApi among them, how they are meant. Only on 3 or 4 `F32` elements.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorSpace {
    LinearSrgb = 1,
}

impl ColorSpace {
    pub const fn from_code(c: u8) -> Option<ColorSpace> {
        match c {
            1 => Some(ColorSpace::LinearSrgb),
            _ => None,
        }
    }
}

/// A field's kind and colour space as the manifest's one byte, as pe-world's kind byte holds them (world-model.md
/// 6.6): the kind's code in the low five bits, the space's code (0 for none) in the high three. An unmarked field's
/// byte is its kind's code alone, as before the mark.
pub const fn field_byte(kind: FieldKind, color: Option<ColorSpace>) -> u8 {
    assert!((kind as u8) < 32, "a kind code takes five bits of the field byte");
    let space = match color {
        Some(c) => c as u8,
        None => 0,
    };
    kind as u8 | space << 5
}

/// Splits a [`field_byte`]; `None` for an unknown kind or space.
pub const fn split_field_byte(b: u8) -> Option<(FieldKind, Option<ColorSpace>)> {
    let Some(kind) = FieldKind::from_code(b & 0x1f) else { return None };
    let color = match b >> 5 {
        0 => None,
        c => match ColorSpace::from_code(c) {
            Some(s) => Some(s),
            None => return None,
        },
    };
    Some((kind, color))
}

/// A frame stage a system runs in (pe-seams `Stage`, N1). Only the two logic stages take systems.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    PrePhysics = 1,
    PostPhysics = 2,
}

/// When and where a system's code runs (logic.md 7.6, SDK 4). Only a step system declares a [`Stage`]; the others'
/// stage byte is 0.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Context {
    /// Every step, on every machine.
    #[default]
    Step = 0,
    /// A pure link: when one of its inputs changed.
    Link = 1,
    /// Local draw: every display frame, on one player's machine.
    Frame = 2,
    /// An exposed method: when another script's system calls it.
    Method = 3,
}

impl Context {
    pub const fn from_code(c: u8) -> Option<Context> {
        Some(match c {
            0 => Context::Step,
            1 => Context::Link,
            2 => Context::Frame,
            3 => Context::Method,
            _ => return None,
        })
    }
}

/// The most values a method takes or returns, and the most bytes they may fill, each way (SDK 4).
pub const MAX_VALUES: usize = 16;
pub const MAX_VALUE_BYTES: u32 = 64;

/// The end of a method's batch area: [`MAX_VALUE_BYTES`] of arguments, then as many of results. Each value's fields'
/// bytes follow the last one's, with no padding, and the rest is zero.
pub const VALUES_BYTES: usize = 2 * MAX_VALUE_BYTES as usize;

/// How a system's bound component is accessed.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read = 0,
    Write = 1,
}

/// The kinds of command record (3.3, step 3). A record is `kind: u32, len: u32`, then `len` payload bytes, padded to
/// 8 bytes.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Payload: the creating row's index in the batch (u32), the template component's name length (u32) and bytes,
    /// then its row. The new object's id is derived by the host from the creating object, the frame and how many
    /// objects that object has created in the frame (pe-core `ObjectId::spawned`), so it is the same on every
    /// machine.
    Create = 1,
    /// Payload: the object id (16 bytes), the calling row's index in the batch (u32), 4 zero bytes. [`DESTROY_LEN`] bytes.
    Destroy = 2,
    /// Payload: the emitting row's index in the batch (u32), the event type's index in the system's `emits` list
    /// (u32), then its bytes.
    Emit = 3,
    /// Copy an object's subtree as a new root (a `creates` command; world-model.md 7.9). Payload: the copying row's
    /// index in the batch (u32, which names the spawner the new ids derive from), 4 zero bytes, the source's id (16),
    /// the new root's position (a `Pos`'s row: chunk `[i64; 3]` then local `[f64; 3]`), its rotation (`[f32; 4]`, a
    /// unit quaternion `[x, y, z, w]`), then the linear (m/s) and angular (rad/s) velocity every dynamic body of the
    /// copy starts with (`[f32; 3]` each, world frame; angular about each body's own centre of mass). [`COPY_LEN`]
    /// bytes.
    Copy = 4,
    /// Set an existing dynamic body's velocity (a `physics` command). Payload: the object's id (16), then its linear
    /// (m/s) and angular (rad/s) velocity (`[f32; 3]` each, world frame, at its centre of mass). [`VELOCITY_LEN`]
    /// bytes.
    SetVelocity = 5,
    /// Put a player body's feet at a position, at rest (a `physics` command; world-model.md 8.2). Payload: the
    /// body's id (16), the feet's position (a `Pos`'s row), then the calling row's index in the batch (u32) and 4 zero
    /// bytes. [`PLACE_LEN`] bytes.
    PlacePlayer = 6,
    /// Place the bound row's object in this display frame's picture (a per-frame system that declares `draws`; logic.md
    /// 7.5). Payload: the row's index in the batch (u32), a [`draw_space`] (u32), the followed object's id (16, zero
    /// unless one is followed), a position (a `Pos`'s row, the origin's unless the space is the world), then an offset
    /// (`[f32; 3]`, m), a rotation (`[f32; 4]`, a quaternion `[x, y, z, w]`) and a scale (`[f32; 3]`, a factor on the
    /// object's own). [`DRAW_LEN`] bytes.
    Draw = 7,
    /// Set fields of another object's component (logic.md 3.3b). Payload: the calling row's index in the batch (u32), the
    /// component's index in the system's `sets` (u32), the object's id (16), then the whole row ([`SET_ROW_AT`]), of which
    /// the host takes the fields the system declares with `mut`.
    Set = 8,
}

/// What a [`Command::Draw`] is relative to.
pub mod draw_space {
    /// Where the frame would draw the object anyway.
    pub const OWN: u32 = 0;
    /// The world: the position, which the offset moves along world axes.
    pub const WORLD: u32 = 1;
    /// Where the frame draws the followed object: its position only, the offset along world axes.
    pub const OF_POSITION: u32 = 2;
    /// The same, with its rotation: the offset is in the followed object's space, unscaled.
    pub const OF_POSE: u32 = 3;
    /// The same, with its scale too.
    pub const OF_SCALED: u32 = 4;
}

/// The payload length of a [`Command::Draw`] record.
pub const DRAW_LEN: usize = 8 + 16 + 48 + 12 + 16 + 12;

/// Where the row begins in a [`Command::Set`] record's payload.
pub const SET_ROW_AT: usize = 8 + 16;
/// The payload length of a [`Command::Destroy`] record.
pub const DESTROY_LEN: usize = 16 + 8;
/// The payload length of a [`Command::Copy`] record.
pub const COPY_LEN: usize = 8 + 16 + 48 + 16 + 12 + 12;
/// The payload length of a [`Command::SetVelocity`] record.
pub const VELOCITY_LEN: usize = 16 + 12 + 12;
/// The payload length of a [`Command::PlacePlayer`] record.
pub const PLACE_LEN: usize = 16 + 48 + 8;

/// A system's flags byte in the manifest (logic.md 3.2): bit 0 `creates` (create, destroy and copy), bit 1 `physics`
/// (set a velocity, place a player). A manifest from before `physics` has 0 or 1 there, so it decodes unchanged.
/// Bit 2 `members` (it reads the member list) is SDK 4's.
pub const FLAG_CREATES: u8 = 1;
pub const FLAG_PHYSICS: u8 = 2;
pub const FLAG_MEMBERS: u8 = 4;
/// Bit 3 `draws` (a per-frame system that places its objects in the picture), SDK 4's too.
pub const FLAG_DRAWS: u8 = 8;

pub const COMMAND_HEADER: usize = 8;

/// What the host's `for_set` returns (logic.md 3.3b). Every one is the same on every machine.
pub mod set {
    pub const OK: i32 = 0;
    /// The object is gone, or was made only in this call.
    pub const GONE: i32 = 1;
    /// It has no such component.
    pub const MISSING: i32 = 2;
    /// It doesn't carry the script's tag.
    pub const NOT_MARKED: i32 = 3;
    /// A guest made the object the call runs on, and somebody else this one (world-model.md 7.8a).
    pub const NOT_YOURS: i32 = 4;
}

/// What the host's `call` returns (logic.md 3.8). Every one is the same on every machine.
pub mod call {
    pub const OK: i32 = 0;
    /// The object is gone, doesn't run the method's script, or lacks a component the method binds.
    pub const GONE: i32 = 1;
    /// No such script runs, or it has no such method with these arguments and results.
    pub const NO_METHOD: i32 = 2;
    /// The method's script is stopped by a fault, this call's or an earlier one.
    pub const STOPPED: i32 = 3;
    /// The method writes a component of the object that a running caller writes too.
    pub const BUSY: i32 = 4;
    /// The scripts call each other in a circle, and this call is the one that closes it.
    pub const CIRCLE: i32 = 5;
    /// Too many scripts deep.
    pub const TOO_DEEP: i32 = 6;
    /// The object is there, but no script runs on it, since it is switched off or in a folder; or the method's script is off
    /// there, or a component of its own that the method binds.
    pub const OFF: i32 = 7;
}

/// Status codes `pe_run` returns; any other non-zero value is the script's own.
pub mod status {
    pub const OK: i32 = 0;
    /// The system index is not in the manifest.
    pub const NO_SYSTEM: i32 = -1;
    /// The batch header names a column outside the batch area, or a misaligned one.
    pub const BAD_BATCH: i32 = -2;
    /// The command buffer is full.
    pub const COMMANDS_FULL: i32 = -3;
    /// A row's commands didn't fit behind those of the rows before it: it has done nothing yet, and runs again as the
    /// first of a new call (logic.md 3.3).
    pub const AGAIN: i32 = -4;
}

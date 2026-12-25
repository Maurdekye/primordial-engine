//! The repair lane's messages (divergence.md 11.3), on S4's `Lane::Repair`.
//!
//! Unsigned: every record a reply carries is checked against the signed root by the receiving replica's `import_signed`
//! (or a history job's check, `rerun_from_signed`) before anything is applied, by the nodes above it. Those the requester
//! fetched and checked on the way down, so no reply repeats them. Decoding never panics
//! and never allocates more than the input could hold: any byte string is either a message or a [`DecodeError`] (plan
//! 4.1).

use std::collections::BTreeSet;
use std::sync::Arc;

use bytes::Bytes;
use pe_seams::cubes::is_cube;
use pe_seams::holding::{HeldRun, Holds};
use pe_seams::presence::{Zone, read_cell, write_cell};
use pe_seams::returning::{Kept, Reached};
use pe_seams::statement::Short;
use pe_seams::{
    CellIs, CellKey, ChainHead, ChainId, CubeNode, DomainId, EntryRef, Frame, Hash, LeafKey, LineId, MemberKey, Near,
    Nibbles, Node, ObjectId, PhysicsImage, Placed, Pos, Record, SignedEntry, TreePath,
};

use crate::apart::{ApartAsk, MAX_CUBES, Offered, Said, Word};
use crate::cells::{ANSWER_PIECE, CellAsk, CellsProof, MAX_ACTS, MAX_CELLS, Says};
use crate::ended::{End, MOST};
use crate::image::{ImageRefusal, MAX_SIG, Nonce};
use crate::loads::{GROUP, MAX_ASKED, MOST_IN_GROUP, PART_MOST};
use crate::merging::{MAX_MEMBER_ENTRY, MAX_ROW_MEMBERS, MAX_ROWS, MergeRow, MergeState};

/// 2: a record reply carries the inline blobs its records' rows reference (inline blobs phase 3b). 3: blobs up to
/// [`MAX_BLOB`]; what does not fit a reply is named in it and pulled: blobs by hash, records over the reply budget in
/// numbered pieces (divergence.md 4.2, step 3; @coordinator-opus). Tags 15-17 (M2 F5's image at a signed frame,
/// [`crate::image`]) were added within 3, and tag 18 (M3 A8's merge reports, [`crate::merging`]) within 4, as were
/// the paths and the node of a domain's physics (`TreePath::Physics`, `Statics`, `Groups`; `Node::Physics`): the signed
/// value changed with them, so a build without them is refused before it could be asked. 4 (M2 F6): every message is
/// keyed by a [`Key`], the line and a frame, not a cut; v0.1.3's refresh tags 12-14 are gone (the frame signatures
/// replace the refresh). 5: requests are numbered, several at once; an object comes with the descent instead of its leaf
/// node; records come without the nodes above them. 6 (regions, step 2): an offer says where the asker stands, and a pull may
/// ask for what lies near a place (tag 21) and for things by their ids (tag 22). 7 (regions, step 3c): cells are asked for and
/// given (tags 24 and 25), a whole domain in parts (tags 39 and 40), and what was noted or happened while two sides were apart (tags 32 and 33). Tags 28 to 31 are for whoever
/// stores places they aren't in ([`crate::storing`]).
const VERSION: u8 = 7;
/// The most bytes of a [`Zone`]: 33 cells, each a level and three numbers of up to 19 bytes.
const MAX_ZONE: usize = 2_048;
/// Most items in one message.
pub const MAX_ITEMS: usize = 4096;
/// Most children of one trie node: one per nibble.
pub const MAX_CHILDREN: usize = 16;
/// Children of a cube, one in each octant.
pub const MAX_OCTANTS: usize = 8;
/// What a thing has from above it, at most: its place in the world, and one member.
pub const MAX_FROM_ABOVE: usize = 256;
/// Largest record a reply carries whole. A source sends whole only records within its reply budget (1 MiB by
/// default), and names a longer one ([`Large`]) for the requester to pull in pieces.
pub const MAX_RECORD: usize = 16 << 20;
/// Longest record a name may claim: `R_max` (divergence.md 4.2). A piece can't be checked until the whole record is
/// assembled, so the claimed length is what the requester would buffer; pe-world refuses any edit that would take a
/// record past the same number (world-model.md 6.6, @coordinator-opus).
pub const R_MAX: usize = 256 << 20;
/// One piece of a pulled record: piece `i` is the record's bytes `[i * PIECE, (i + 1) * PIECE)`, the last one shorter.
pub const PIECE: usize = 64 << 10;
/// Largest blob: an inline blob (1 to 256 bytes) or a carried simulation blob (257 bytes to 960 KiB, a `SimBlobRef`
/// field's mesh or hull; world-model.md 3.4). pe-world's `inline::MAX_CARRIED_BLOB`, which pe-diverge (sans-IO, over
/// pe-seams only) doesn't depend on; a test keeps the two equal.
pub const MAX_BLOB: usize = 960 * 1024;
/// Most bytes the blobs one record reply names may claim in all. The names are the source's unchecked claim until the
/// blobs arrive and hash, and the requester pulls what they name.
pub const MAX_NAMED: usize = R_MAX;
/// Largest physics image (about 2.5 kB per body before compression [V file 02]: room for 25,000 bodies).
pub const MAX_IMAGE: usize = 64 << 20;

/// (M2 F6) What every repair-lane message names, with a root: the session's line and a frame (an image's signed frame).
/// There are no cuts to key by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key {
    pub line: LineId,
    pub frame: Frame,
}

impl Key {
    pub fn new(line: LineId, frame: Frame) -> Key {
        Key { line, frame }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    /// The nodes at these paths. Where an object is all there is under a path, its record is wanted instead
    /// ([`Msg::RecordReply`]), unless the path says otherwise ([`Reach`]).
    /// `re` numbers a request; every reply to it names it.
    NodeRequest {
        at: Key,
        root: Hash,
        re: u32,
        paths: Vec<(TreePath, Reach)>,
    },
    /// An answer is several replies where one would be too long, each saying which it is: they may arrive in any order, and
    /// what the whole answer left open is asked for again.
    NodeReply {
        at: Key,
        root: Hash,
        re: u32,
        part: Part,
        nodes: Vec<(TreePath, Node)>,
    },
    /// Everything below these paths that lies near a place. Of a cube or a cell that doesn't, only the hash its parent names it
    /// by comes, with the parent. Answered as a [`Msg::NodeRequest`] is, in about `most` bytes: over a slow line a long answer
    /// would hold up what the asker comes to need meanwhile.
    NearRequest {
        at: Key,
        root: Hash,
        re: u32,
        most: u32,
        near: Near,
        paths: Vec<TreePath>,
    },
    /// The things that these objects are or belong to, whole, with the nodes from the domain's objects down to each: whoever
    /// has walked part of the tree knows neither where they lie nor what is on the way. Answered likewise.
    ThingsRequest {
        at: Key,
        root: Hash,
        re: u32,
        ids: Vec<ObjectId>,
    },
    RecordRequest {
        at: Key,
        root: Hash,
        re: u32,
        keys: Vec<LeafKey>,
    },
    RecordReply {
        at: Key,
        root: Hash,
        re: u32,
        part: Part,
        records: Vec<Carried>,
        /// Records too long to carry: each named with its length, pulled with [`Msg::PieceRequest`].
        large: Vec<Large>,
        /// Blobs these records' rows reference, as far as the sender has them (S2 v1.8 `Tree::export_blobs`), and as
        /// many as fit the reply. Unchecked here: the importing replica checks each against the rows it imports.
        blobs: Vec<Bytes>,
        /// The rest of those blobs, named, to be pulled with [`Msg::BlobRequest`].
        named: Vec<Named>,
    },
    /// Blobs a record reply named: each with the record that references it, which the source checks.
    BlobRequest {
        at: Key,
        root: Hash,
        wants: Vec<(LeafKey, Hash)>,
    },
    BlobReply {
        at: Key,
        root: Hash,
        blobs: Vec<Bytes>,
    },
    /// Pieces `first..first + count` of a record a reply named as [`Large`].
    PieceRequest {
        at: Key,
        root: Hash,
        key: LeafKey,
        first: u32,
        count: u32,
    },
    /// Pieces `first..` of a record, in order: each [`PIECE`] long but the record's last.
    PieceReply {
        at: Key,
        root: Hash,
        key: LeafKey,
        first: u32,
        pieces: Vec<Bytes>,
    },
    PhysicsRequest {
        at: Key,
        root: Hash,
    },
    PhysicsReply {
        at: Key,
        root: Hash,
        image: PhysicsImage,
    },
    /// (Isolation Invariance, step 18) The physics of these bodies' groups at this root ([`Replica::physics_part`]), for a
    /// member that has the rest itself. None named: only what the world steps by.
    ///
    /// [`Replica::physics_part`]: pe_seams::Replica::physics_part
    GroupsRequest {
        at: Key,
        root: Hash,
        ids: Vec<ObjectId>,
    },
    /// At most [`MAX_IMAGE`] bytes, opaque here: the replica that asked checks the whole it makes with them.
    GroupsReply {
        at: Key,
        root: Hash,
        part: Bytes,
    },
    /// The sender does not hold this root (released, or never held).
    NotHeld {
        at: Key,
        root: Hash,
    },
    /// The sender holds the root but is over its serving budget for this peer: ask the same source again after
    /// `retry_after_us` microseconds. Never a fault, but a source that keeps answering it is rotated (divergence.md
    /// 4.2, step 2). `re` is the number of the request it answers, zero for one that has none.
    Busy {
        at: Key,
        root: Hash,
        re: u32,
        retry_after_us: u64,
    },
    /// M2 F5 (a joiner, [`crate::image`]): the sender asks for the receiver's image at the newest frame it keeps at or
    /// below `at.frame` on `at.line`; `root` is zero.
    /// `at_least`: no image below this frame (a join's own `Admit` stamp, @engine-architect's fix (a)); `None` for any.
    ImageAsk {
        at: Key,
        root: Hash,
        at_least: Option<Frame>,
    },
    /// M2 F5 (a donor): its image at `at.frame`, whose root is `root`, signed (`sig`, opaque, at
    /// most [`MAX_SIG`] bytes), with the heads of the set at that frame and each head's chain nonce. The image's parts
    /// are then pulled under the same key, as a repair's are.
    ImageAt {
        at: Key,
        root: Hash,
        sig: Vec<u8>,
        heads: Vec<(ChainHead, Nonce)>,
        /// Where the asker's body stands in it.
        stands: Option<Pos>,
    },
    /// M2 F5 (a donor): the ask at or below `at.frame` is refused; `root` is zero.
    ImageRefused {
        at: Key,
        root: Hash,
        why: ImageRefusal,
    },
    /// (M3 A8, 1c-4) The chains the sender is merging, as of `at.frame`, its present; `root` is zero ([`crate::merging`]).
    Merging {
        at: Key,
        root: Hash,
        rows: Vec<MergeRow>,
    },
    /// (Regions, step 4; [`crate::ended`]) How did these entries of mine end, in a place I've left? `at` is the sender's
    /// present; `root` is zero.
    EndedAsk {
        at: Key,
        root: Hash,
        entries: Vec<EntryRef>,
    },
    /// How they stand where the sender is; `root` is zero.
    EndedTold {
        at: Key,
        root: Hash,
        ends: Vec<(EntryRef, End)>,
    },
    /// (Regions, step 3c) Cells wanted as of the frame `at` names, or only their hashes ([`crate::cells`]). `root` is zero, as in
    /// the answer.
    CellsRequest {
        at: Key,
        root: Hash,
        re: u32,
        only_hashes: bool,
        /// An older copy will do: nobody has these cells as they are now. With `only_hashes` only how old it is is wanted.
        old: bool,
        /// (Regions, step S) To be stored by somebody who isn't there: of frame 0, for the newest that the giver has. It goes under a
        /// tag of its own (30), so that it can be counted apart.
        far: bool,
        /// What of a cube comes with it.
        zone: Zone,
        cells: Vec<CellAsk>,
        /// What the asker has of that frame only as a guess: it comes along as it is.
        guessed: Vec<ObjectId>,
        /// About how many bytes may come, 0 for any number.
        most: u32,
    },
    /// Its answer, in pieces: `says` has a word for each cell in the order asked and comes with the first, as does what the giver
    /// signs for those it has.
    CellsReply {
        at: Key,
        root: Hash,
        re: u32,
        part: Part,
        says: Vec<Says>,
        proof: Option<CellsProof>,
        bytes: Bytes,
    },
    /// (Regions) Parts of a whole domain, by their names in the list that the receiver gave in answer to request `re` ([`crate::loads`]). `root` is zero, as in the answer.
    PartsAsk {
        at: Key,
        root: Hash,
        re: u32,
        parts: Vec<Short>,
    },
    /// Some of them, one after the other: their bytes say which. `lens`: how long each is; if `bytes` are fewer than that, they are packed. Without any the sender doesn't keep what it gave
    /// with that request any more.
    PartsGiven {
        at: Key,
        root: Hash,
        re: u32,
        lens: Vec<u32>,
        bytes: Bytes,
    },
    /// (Regions, step S) What has changed at the receiver's since the state they told of last, which was of `since`; or how the list goes on that
    /// they began as of a frame, after a cell ([`crate::storing`]). `at` and `root` say nothing. `call`: nothing is asked; the sender is about to
    /// leave, and wants to be asked now.
    StoreAsk {
        at: Key,
        root: Hash,
        re: u32,
        since: Option<Frame>,
        on: Option<(Frame, CellKey)>,
        call: bool,
    },
    /// Its answer, of the frame `at` names. `all`: these are all cells that hold anything there, since the state of `since` isn't kept any
    /// more. `more`: the list goes on.
    StoreSays {
        at: Key,
        root: Hash,
        re: u32,
        all: bool,
        more: bool,
        cells: Vec<CellIs>,
    },
    /// These cells are on the sender's disk as the receiver has them, each with the hash of what lies in it. `at` names the frame of a list
    /// of all cells if everything that the receiver had then is there too, and else 0.
    Stored {
        at: Key,
        root: Hash,
        cells: Vec<(CellKey, Hash)>,
    },
    /// (Regions, step 5) Cells the sender gave are others now, since something came late that lies before what was given
    /// ([`crate::cells::Cells::tell_changed`]). `at` is the frame at which it noticed; `root` is zero.
    CellsChanged {
        at: Key,
        root: Hash,
        cells: Vec<CellKey>,
    },
    /// (Regions, step 4) What was noted, or happened in some places, in `of`'s game from the frame on that `at` names, while the two
    /// sides were apart ([`crate::apart`]); of a game of theirs that had ended with `old`. `root` is zero, as in the answer.
    ApartRequest {
        at: Key,
        root: Hash,
        re: u32,
        of: MemberKey,
        old: Option<Frame>,
        ask: ApartAsk,
    },
    /// Its answer, in pieces: `word` comes with the first, and only then.
    ApartReply {
        at: Key,
        root: Hash,
        re: u32,
        part: Part,
        word: Option<Word>,
        bytes: Bytes,
    },
    /// (Regions, step 4) Where things went while the joining was worked out that goes in as of the frame `at` names; `None` while the sender is still at
    /// it ([`crate::course`]). `root` is zero.
    Went {
        at: Key,
        root: Hash,
        went: Option<Vec<Reached>>,
    },
    /// (Regions, step 4) The sender gave up working out a joining, and its side's version stays in these cells ([`crate::course`]). `at` names the frame
    /// as of which it went in there, and `root` is zero. Many cells take several.
    Stays {
        at: Key,
        root: Hash,
        kept: Kept,
    },
    /// (Regions, step 4) The sender has these real states of cells that were used without them, each with its hash and the domain's step it is of, and
    /// offers them, or says that it has got them by now from the one it is sent to ([`crate::apart`]). `root` is zero.
    Copies {
        at: Key,
        root: Hash,
        got: bool,
        copies: Vec<Offered>,
    },
    /// (Every player holds the whole domain) Compares the places in which nobody was for a while, as of the frame that `at` names, with the hash over all of the sender's: these cubes of
    /// the receiver's, or which of these cells they can't vouch for ([`crate::quiet`]).
    QuietAsk {
        at: Key,
        root: Hash,
        re: u32,
        cubes: Vec<CellKey>,
        cells: Vec<CellKey>,
    },
    /// Its answer, with the hash over all of its sender's, zero if they haven't got that state: each of the cubes in which something lies, none if the two hashes are the same, and
    /// those of the cells.
    QuietSays {
        at: Key,
        root: Hash,
        re: u32,
        nodes: Vec<(CellKey, CubeNode)>,
        unsure: Vec<CellKey>,
    },
}

/// The most cells one [`Msg::Went`] names: beyond that, whatever is disputed is worked out anyway.
pub const MAX_WENT: usize = 1 << 14;

/// How much of the tree a path asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The node there, or the record where an object is all there is under it.
    Node = 0,
    /// Only the node: the asker has objects there, and may have that one too.
    Bare = 1,
    /// Everything below, as far as one answer goes: the asker has none of it, and needn't wait a round trip for each level.
    Below = 2,
    /// The node there, and along with it the nodes nearest below all the paths, as many as fit into a short answer. The asker
    /// has a tree of its own, and only that says what it lacks; but by cell there are many levels, and a round trip for each
    /// takes long on a slow line.
    Near = 3,
}

/// Which of an answer's replies this one is: `i` of `of`, from 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part {
    pub i: u32,
    pub of: u32,
}

impl Part {
    /// An answer in one reply.
    pub const ONLY: Part = Part { i: 0, of: 1 };
}

/// Most replies one answer is split into.
pub const MAX_PARTS: u32 = 1 << 16;

/// A record as a reply carries it: its key and its canonical bytes (pe-world's).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Carried {
    pub key: LeafKey,
    pub bytes: Bytes,
}

/// A record a reply names instead of carrying: its bytes are pulled in pieces, and checked only once assembled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Large {
    pub key: LeafKey,
    /// The record's length: claimed, at most [`R_MAX`].
    pub len: usize,
    /// An object's hash ([`Node::Leaf`]), checked at once against what its parent names. Zero for a table or the config.
    pub hash: Hash,
}

/// A blob a reply names instead of carrying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Named {
    /// The record whose rows reference it.
    pub key: LeafKey,
    pub hash: Hash,
    /// Its length: claimed, at most [`MAX_BLOB`]. The requester sizes its requests by it.
    pub len: usize,
}

/// The number of pieces a record of `len` bytes is pulled in.
pub fn pieces_of(len: usize) -> usize {
    len.div_ceil(PIECE)
}

/// The length of piece `i` of a record of `len` bytes (0 past its last).
pub fn piece_len(len: usize, i: usize) -> usize {
    len.saturating_sub(i.saturating_mul(PIECE)).min(PIECE)
}

/// Why a message was not encoded: something in it is over a limit, which the receiver's decoder would refuse.
/// Nothing is truncated: the sender learns it, and sends less.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncodeError {
    TooMany,
    TooLong,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    Version,
    Tag,
    Truncated,
    TooMany,
    TooLong,
    Trailing,
}

/// A place is never NaN.
impl Eq for Msg {}

impl Msg {
    /// The key and root every message names.
    pub fn head(&self) -> (Key, Hash) {
        match self {
            Msg::NodeRequest { at, root, .. }
            | Msg::NodeReply { at, root, .. }
            | Msg::NearRequest { at, root, .. }
            | Msg::ThingsRequest { at, root, .. }
            | Msg::RecordRequest { at, root, .. }
            | Msg::RecordReply { at, root, .. }
            | Msg::BlobRequest { at, root, .. }
            | Msg::BlobReply { at, root, .. }
            | Msg::PieceRequest { at, root, .. }
            | Msg::PieceReply { at, root, .. }
            | Msg::PhysicsRequest { at, root }
            | Msg::PhysicsReply { at, root, .. }
            | Msg::GroupsRequest { at, root, .. }
            | Msg::GroupsReply { at, root, .. }
            | Msg::NotHeld { at, root }
            | Msg::Busy { at, root, .. }
            | Msg::ImageAsk { at, root, .. }
            | Msg::ImageAt { at, root, .. }
            | Msg::ImageRefused { at, root, .. }
            | Msg::Merging { at, root, .. }
            | Msg::EndedAsk { at, root, .. }
            | Msg::EndedTold { at, root, .. }
            | Msg::CellsRequest { at, root, .. }
            | Msg::CellsReply { at, root, .. }
            | Msg::PartsAsk { at, root, .. }
            | Msg::PartsGiven { at, root, .. }
            | Msg::StoreAsk { at, root, .. }
            | Msg::StoreSays { at, root, .. }
            | Msg::Stored { at, root, .. }
            | Msg::CellsChanged { at, root, .. }
            | Msg::ApartRequest { at, root, .. }
            | Msg::ApartReply { at, root, .. }
            | Msg::Copies { at, root, .. }
            | Msg::Stays { at, root, .. }
            | Msg::QuietAsk { at, root, .. }
            | Msg::QuietSays { at, root, .. }
            | Msg::Went { at, root, .. } => (*at, *root),
        }
    }

    pub fn encode(&self) -> Result<Bytes, EncodeError> {
        let mut w = vec![VERSION];
        let (at, root) = self.head();
        w.push(match self {
            Msg::NodeRequest { .. } => 0,
            Msg::NodeReply { .. } => 1,
            Msg::RecordRequest { .. } => 2,
            Msg::RecordReply { .. } => 3,
            Msg::PhysicsRequest { .. } => 4,
            Msg::PhysicsReply { .. } => 5,
            Msg::NotHeld { .. } => 6,
            Msg::Busy { .. } => 7,
            Msg::BlobRequest { .. } => 8,
            Msg::BlobReply { .. } => 9,
            Msg::PieceRequest { .. } => 10,
            Msg::PieceReply { .. } => 11,
            Msg::ImageAsk { .. } => 15,
            Msg::ImageAt { .. } => 16,
            Msg::ImageRefused { .. } => 17,
            Msg::Merging { .. } => 18,
            Msg::GroupsRequest { .. } => 19,
            Msg::GroupsReply { .. } => 20,
            Msg::EndedAsk { .. } => 26,
            Msg::EndedTold { .. } => 27,
            Msg::NearRequest { .. } => 21,
            Msg::ThingsRequest { .. } => 22,
            Msg::CellsChanged { .. } => 36,
            Msg::CellsRequest { far: false, .. } => 24,
            Msg::StoreAsk { .. } => 28,
            Msg::StoreSays { .. } => 29,
            Msg::CellsRequest { far: true, .. } => 30,
            Msg::Stored { .. } => 31,
            Msg::CellsReply { .. } => 25,
            Msg::ApartRequest { .. } => 32,
            Msg::ApartReply { .. } => 33,
            Msg::Went { .. } => 34,
            Msg::Copies { .. } => 37,
            Msg::Stays { .. } => 38,
            Msg::QuietAsk { .. } => 41,
            Msg::QuietSays { .. } => 42,
            Msg::PartsAsk { .. } => 39,
            Msg::PartsGiven { .. } => 40,
        });
        put_at(&mut w, &at);
        w.extend_from_slice(&root.0);
        match self {
            Msg::NodeRequest { re, paths, .. } => {
                w.extend_from_slice(&re.to_le_bytes());
                put_count(&mut w, paths.len())?;
                for (p, reach) in paths {
                    put_path(&mut w, p);
                    w.push(*reach as u8);
                }
            }
            Msg::NodeReply { re, part, nodes, .. } => {
                w.extend_from_slice(&re.to_le_bytes());
                put_part(&mut w, part)?;
                put_count(&mut w, nodes.len())?;
                for (p, n) in nodes {
                    put_path(&mut w, p);
                    put_node(&mut w, n)?;
                }
            }
            Msg::NearRequest { re, most, near, paths, .. } => {
                w.extend_from_slice(&re.to_le_bytes());
                w.extend_from_slice(&most.to_le_bytes());
                near.at.encode(&mut w);
                w.extend_from_slice(&near.metres.to_le_bytes());
                w.extend_from_slice(&near.eighths.to_le_bytes());
                put_count(&mut w, paths.len())?;
                paths.iter().for_each(|p| put_path(&mut w, p));
            }
            Msg::ThingsRequest { re, ids, .. } => {
                w.extend_from_slice(&re.to_le_bytes());
                put_count(&mut w, ids.len())?;
                ids.iter().for_each(|id| w.extend_from_slice(&id.to_u128().to_le_bytes()));
            }
            Msg::RecordRequest { re, keys, .. } => {
                w.extend_from_slice(&re.to_le_bytes());
                put_count(&mut w, keys.len())?;
                for k in keys {
                    put_key(&mut w, k);
                }
            }
            Msg::RecordReply { re, part, records, large, blobs, named, .. } => {
                w.extend_from_slice(&re.to_le_bytes());
                put_part(&mut w, part)?;
                put_count(&mut w, records.len())?;
                for r in records {
                    if r.bytes.len() > MAX_RECORD {
                        return Err(EncodeError::TooLong);
                    }
                    put_key(&mut w, &r.key);
                    put_bytes(&mut w, &r.bytes);
                }
                put_count(&mut w, large.len())?;
                for l in large {
                    if l.len == 0 || l.len > R_MAX {
                        return Err(EncodeError::TooLong);
                    }
                    put_key(&mut w, &l.key);
                    w.extend_from_slice(&(l.len as u32).to_le_bytes());
                    w.extend_from_slice(&l.hash.0);
                }
                put_blobs(&mut w, blobs, MAX_BLOB)?;
                put_count(&mut w, named.len())?;
                if named.iter().map(|n| n.len).sum::<usize>() > MAX_NAMED {
                    return Err(EncodeError::TooLong);
                }
                for n in named {
                    if n.len == 0 || n.len > MAX_BLOB {
                        return Err(EncodeError::TooLong);
                    }
                    put_key(&mut w, &n.key);
                    w.extend_from_slice(&n.hash.0);
                    w.extend_from_slice(&(n.len as u32).to_le_bytes());
                }
            }
            Msg::BlobRequest { wants, .. } => {
                put_count(&mut w, wants.len())?;
                for (k, h) in wants {
                    put_key(&mut w, k);
                    w.extend_from_slice(&h.0);
                }
            }
            Msg::BlobReply { blobs, .. } => put_blobs(&mut w, blobs, MAX_BLOB)?,
            Msg::PieceRequest { key, first, count, .. } => {
                if *count as usize > MAX_ITEMS {
                    return Err(EncodeError::TooMany);
                }
                put_key(&mut w, key);
                w.extend_from_slice(&first.to_le_bytes());
                w.extend_from_slice(&count.to_le_bytes());
            }
            Msg::PieceReply { key, first, pieces, .. } => {
                put_key(&mut w, key);
                w.extend_from_slice(&first.to_le_bytes());
                put_blobs(&mut w, pieces, PIECE)?;
            }
            Msg::PhysicsReply { image, .. } => {
                if image.bytes.len() > MAX_IMAGE {
                    return Err(EncodeError::TooLong);
                }
                w.extend_from_slice(&image.domain.0.to_le_bytes());
                w.extend_from_slice(&image.frame.0.to_le_bytes());
                w.extend_from_slice(&image.global.0);
                put_bytes(&mut w, &image.bytes);
            }
            Msg::GroupsRequest { ids, .. } => {
                put_count(&mut w, ids.len())?;
                for id in ids {
                    w.extend_from_slice(&id.to_u128().to_le_bytes());
                }
            }
            Msg::GroupsReply { part, .. } => {
                if part.len() > MAX_IMAGE {
                    return Err(EncodeError::TooLong);
                }
                put_bytes(&mut w, part);
            }
            Msg::Busy { re, retry_after_us, .. } => {
                w.extend_from_slice(&re.to_le_bytes());
                w.extend_from_slice(&retry_after_us.to_le_bytes());
            }
            Msg::ImageAt { sig, heads, stands, .. } => {
                if sig.len() > MAX_SIG {
                    return Err(EncodeError::TooLong);
                }
                put_bytes(&mut w, sig);
                put_count(&mut w, heads.len())?;
                for (h, nonce) in heads {
                    put_head(&mut w, h);
                    w.extend_from_slice(nonce);
                }
                w.push(u8::from(stands.is_some()));
                stands.iter().for_each(|p| p.encode(&mut w));
            }
            Msg::ImageRefused { why, .. } => match why {
                ImageRefusal::NotHeld => w.push(0),
                ImageRefusal::Busy { retry_after_us } => {
                    w.push(1);
                    w.extend_from_slice(&retry_after_us.to_le_bytes());
                }
                ImageRefusal::NotPresent => w.push(2),
                ImageRefusal::InParts => w.push(4),
                ImageRefusal::NotYet { retry_after_us } => {
                    w.push(3);
                    w.extend_from_slice(&retry_after_us.to_le_bytes());
                }
            },
            Msg::ImageAsk { at_least, .. } => match at_least {
                None => w.push(0),
                Some(f) => {
                    w.push(1);
                    w.extend_from_slice(&f.0.to_le_bytes());
                }
            },
            Msg::StoreAsk { re, since, on, call, .. } => {
                w.extend_from_slice(&re.to_le_bytes());
                w.push(u8::from(since.is_some()) | u8::from(on.is_some()) << 1 | u8::from(*call) << 2);
                since.iter().for_each(|f| w.extend_from_slice(&f.0.to_le_bytes()));
                if let Some((f, after)) = on {
                    w.extend_from_slice(&f.0.to_le_bytes());
                    put_cube(&mut w, after);
                }
            }
            Msg::StoreSays { re, all, more, cells, .. } => {
                if cells.len() > MAX_CELLS {
                    return Err(EncodeError::TooMany);
                }
                w.extend_from_slice(&re.to_le_bytes());
                w.push(u8::from(*all) | u8::from(*more) << 1);
                put_count(&mut w, cells.len())?;
                for c in cells {
                    put_cube(&mut w, &c.cell);
                    w.push(u8::from(c.sure));
                    w.extend_from_slice(&c.hash.0);
                }
            }
            Msg::Stored { cells, .. } => {
                if cells.len() > MAX_CELLS {
                    return Err(EncodeError::TooMany);
                }
                put_count(&mut w, cells.len())?;
                for (cell, hash) in cells {
                    put_cube(&mut w, cell);
                    w.extend_from_slice(&hash.0);
                }
            }
            Msg::CellsRequest { re, only_hashes, old, zone, cells, guessed, most, .. } => {
                if cells.len() > MAX_CELLS || guessed.len() > MAX_ITEMS {
                    return Err(EncodeError::TooMany);
                }
                w.extend_from_slice(&re.to_le_bytes());
                w.push(u8::from(*only_hashes) | u8::from(*old) << 1);
                w.extend_from_slice(&most.to_le_bytes());
                let mut near = Vec::new();
                zone.encode(&mut near);
                put_bytes(&mut w, &near);
                put_count(&mut w, cells.len())?;
                for c in cells {
                    put_cube(&mut w, &c.cell);
                    w.push(u8::from(c.within) | u8::from(c.have.is_some()) << 1);
                    w.extend_from_slice(c.have.as_ref().map_or(&[][..], |h| &h.0));
                }
                put_count(&mut w, guessed.len())?;
                guessed.iter().for_each(|id| w.extend_from_slice(&id.to_u128().to_le_bytes()));
            }
            Msg::PartsAsk { re, parts, .. } => {
                if parts.len() > MAX_ASKED {
                    return Err(EncodeError::TooMany);
                }
                w.extend_from_slice(&re.to_le_bytes());
                put_count(&mut w, parts.len())?;
                parts.iter().for_each(|p| w.extend_from_slice(&p.0));
            }
            Msg::PartsGiven { re, lens, bytes, .. } => {
                if lens.len() > MOST_IN_GROUP {
                    return Err(EncodeError::TooMany);
                }
                if bytes.len() > PART_MOST {
                    return Err(EncodeError::TooLong);
                }
                w.extend_from_slice(&re.to_le_bytes());
                put_count(&mut w, lens.len())?;
                lens.iter().for_each(|n| w.extend_from_slice(&n.to_le_bytes()));
                put_bytes(&mut w, bytes);
            }
            Msg::CellsChanged { cells, .. } => {
                if cells.len() > MAX_CELLS {
                    return Err(EncodeError::TooMany);
                }
                put_count(&mut w, cells.len())?;
                cells.iter().for_each(|c| put_cube(&mut w, c));
            }
            Msg::ApartRequest { re, of, old, ask, .. } => {
                w.extend_from_slice(&re.to_le_bytes());
                w.extend_from_slice(&of.0);
                w.push(u8::from(old.is_some()));
                old.iter().for_each(|f| w.extend_from_slice(&f.0.to_le_bytes()));
                match ask {
                    ApartAsk::Noted => w.push(0),
                    ApartAsk::Worked => w.push(2),
                    ApartAsk::Copy { cell, hash } => {
                        w.push(3);
                        put_cube(&mut w, cell);
                        w.extend_from_slice(&hash.0);
                    }
                    ApartAsk::Past { to, cubes } => {
                        if cubes.len() > MAX_CUBES {
                            return Err(EncodeError::TooMany);
                        }
                        w.push(1);
                        w.extend_from_slice(&to.0.to_le_bytes());
                        put_count(&mut w, cubes.len())?;
                        for (cell, within) in cubes {
                            put_cube(&mut w, cell);
                            w.push(u8::from(*within));
                        }
                    }
                }
            }
            Msg::Went { went, .. } => {
                w.push(u8::from(went.is_some()));
                let all: &[Reached] = went.as_deref().unwrap_or(&[]);
                if all.iter().map(|g| g.disputed.len() + g.reached.len()).sum::<usize>() > MAX_WENT {
                    return Err(EncodeError::TooMany);
                }
                put_count(&mut w, all.len())?;
                for g in all {
                    for cells in [&g.disputed, &g.reached] {
                        put_count(&mut w, cells.len())?;
                        cells.iter().for_each(|c| write_cell(&mut w, c));
                    }
                }
            }
            Msg::QuietAsk { re, cubes, cells, .. } => {
                if cubes.len() > crate::quiet::AT_ONCE || cells.len() > crate::quiet::MOST {
                    return Err(EncodeError::TooMany);
                }
                w.extend_from_slice(&re.to_le_bytes());
                for all in [cubes, cells] {
                    put_count(&mut w, all.len())?;
                    all.iter().for_each(|c| put_cube(&mut w, c));
                }
            }
            Msg::QuietSays { re, nodes, unsure, .. } => {
                if nodes.len() > crate::quiet::AT_ONCE || unsure.len() > crate::quiet::MOST {
                    return Err(EncodeError::TooMany);
                }
                w.extend_from_slice(&re.to_le_bytes());
                put_count(&mut w, nodes.len())?;
                for (c, n) in nodes {
                    put_cube(&mut w, c);
                    put_node(&mut w, &Node::Cube(n.clone()))?;
                }
                put_count(&mut w, unsure.len())?;
                unsure.iter().for_each(|c| put_cube(&mut w, c));
            }
            Msg::Stays { kept, .. } => {
                w.extend_from_slice(&kept.parted.0.0.to_le_bytes());
                w.extend_from_slice(&kept.parted.1.0);
                w.push(u8::from(kept.first));
                put_count(&mut w, kept.against.len())?;
                kept.against.iter().for_each(|m| w.extend_from_slice(&m.0));
                put_count(&mut w, kept.cells.len())?;
                kept.cells.iter().for_each(|c| write_cell(&mut w, c));
            }
            Msg::Copies { got, copies, .. } => {
                w.push(u8::from(*got));
                put_count(&mut w, copies.len())?;
                for o in copies {
                    write_cell(&mut w, &o.cell);
                    w.extend_from_slice(&o.hash.0);
                    w.extend_from_slice(&o.step.to_le_bytes());
                    w.extend_from_slice(&o.bytes.0);
                }
            }
            Msg::ApartReply { re, part, word, bytes, .. } => {
                if bytes.len() > ANSWER_PIECE {
                    return Err(EncodeError::TooLong);
                }
                w.extend_from_slice(&re.to_le_bytes());
                put_part(&mut w, part)?;
                match word {
                    None => w.push(0),
                    Some(Word::Not) => w.push(1),
                    Some(Word::NotYet) => w.push(2),
                    Some(Word::Here(said)) => {
                        w.push(3);
                        put_said(&mut w, said)?;
                    }
                }
                put_bytes(&mut w, bytes);
            }
            Msg::CellsReply { re, part, says, proof, bytes, .. } => {
                if says.len() > MAX_CELLS {
                    return Err(EncodeError::TooMany);
                }
                if bytes.len() > ANSWER_PIECE || proof.as_ref().is_some_and(|p| p.sig.len() > MAX_SIG) {
                    return Err(EncodeError::TooLong);
                }
                w.extend_from_slice(&re.to_le_bytes());
                put_part(&mut w, part)?;
                put_count(&mut w, says.len())?;
                for s in says {
                    match s {
                        Says::Here(h) => {
                            w.push(0);
                            w.extend_from_slice(&h.0);
                        }
                        Says::Same => w.push(1),
                        Says::NotWhole => w.push(2),
                        Says::NotKept => w.push(3),
                        Says::NotYet => w.push(4),
                        Says::TooMuch => w.push(7),
                        Says::NoRoom => w.push(8),
                        Says::Guess(h) => {
                            w.push(6);
                            w.extend_from_slice(&h.0);
                        }
                        Says::Older(f) => {
                            w.push(5);
                            w.extend_from_slice(&f.0.to_le_bytes());
                        }
                    }
                }
                w.push(u8::from(proof.is_some()));
                if let Some(p) = proof {
                    w.extend_from_slice(&p.set.0);
                    w.extend_from_slice(&p.rest.0);
                    if p.acts.len() > MAX_ACTS {
                        return Err(EncodeError::TooMany);
                    }
                    put_count(&mut w, p.acts.len())?;
                    for (who, acts) in &p.acts {
                        w.extend_from_slice(&who.0);
                        w.extend_from_slice(&acts.0);
                    }
                    put_bytes(&mut w, &p.sig);
                }
                put_bytes(&mut w, bytes);
            }
            Msg::Merging { rows, .. } => {
                if rows.len() > MAX_ROWS {
                    return Err(EncodeError::TooMany);
                }
                put_count(&mut w, rows.len())?;
                for row in rows {
                    put_row(&mut w, row)?;
                }
            }
            Msg::EndedAsk { entries, .. } => {
                if entries.len() > MOST {
                    return Err(EncodeError::TooMany);
                }
                put_count(&mut w, entries.len())?;
                entries.iter().for_each(|e| w.extend_from_slice(&e.0.0));
            }
            Msg::EndedTold { ends, .. } => {
                if ends.len() > 2 * MOST {
                    return Err(EncodeError::TooMany);
                }
                put_count(&mut w, ends.len())?;
                for (e, end) in ends {
                    w.extend_from_slice(&e.0.0);
                    put_end(&mut w, end);
                }
            }
            Msg::PhysicsRequest { .. } | Msg::NotHeld { .. } => {}
        }
        Ok(Bytes::from(w))
    }

    pub fn decode(bytes: &[u8]) -> Result<Msg, DecodeError> {
        let mut r = Reader { b: bytes };
        if r.u8()? != VERSION {
            return Err(DecodeError::Version);
        }
        let tag = r.u8()?;
        let at = r.at()?;
        let root = r.hash()?;
        let msg = match tag {
            0 => {
                let re = r.u32()? as u32;
                let n = r.count(2)?;
                let mut paths = Vec::with_capacity(n);
                for _ in 0..n {
                    let (path, reach) = (r.path()?, r.u8()?);
                    let all = [Reach::Node, Reach::Bare, Reach::Below, Reach::Near];
                    let reach = all.get(usize::from(reach)).ok_or(DecodeError::Tag)?;
                    paths.push((path, *reach));
                }
                Msg::NodeRequest { at, root, re, paths }
            }
            1 => {
                let (re, part) = (r.u32()? as u32, r.part()?);
                let n = r.count(2)?;
                let mut nodes = Vec::with_capacity(n);
                for _ in 0..n {
                    nodes.push((r.path()?, r.node()?));
                }
                Msg::NodeReply { at, root, re, part, nodes }
            }
            2 => {
                let re = r.u32()? as u32;
                let n = r.count(1)?; // the smallest key, `Config`, is one byte
                let mut keys = Vec::with_capacity(n);
                for _ in 0..n {
                    keys.push(r.key()?);
                }
                Msg::RecordRequest { at, root, re, keys }
            }
            3 => {
                let (re, part) = (r.u32()? as u32, r.part()?);
                let n = r.count(1 + 4)?; // key, bytes length
                let mut records = Vec::with_capacity(n);
                for _ in 0..n {
                    records.push(Carried { key: r.key()?, bytes: r.bytes(MAX_RECORD)? });
                }
                let n = r.count(1 + 4 + 32)?; // key, length, hash
                let mut large = Vec::with_capacity(n);
                for _ in 0..n {
                    let key = r.key()?;
                    let len = r.u32()?;
                    if len == 0 || len > R_MAX {
                        return Err(DecodeError::TooLong);
                    }
                    large.push(Large { key, len, hash: r.hash()? });
                }
                let blobs = r.blobs(MAX_BLOB)?;
                let n = r.count(1 + 32 + 4)?; // key, hash, length
                let mut named = Vec::with_capacity(n);
                let mut total = 0usize;
                for _ in 0..n {
                    let (key, hash, len) = (r.key()?, r.hash()?, r.u32()?);
                    total += len;
                    if len == 0 || len > MAX_BLOB || total > MAX_NAMED {
                        return Err(DecodeError::TooLong);
                    }
                    named.push(Named { key, hash, len });
                }
                Msg::RecordReply { at, root, re, part, records, large, blobs, named }
            }
            8 => {
                let n = r.count(1 + 32)?; // key, hash
                let mut wants = Vec::with_capacity(n);
                for _ in 0..n {
                    wants.push((r.key()?, r.hash()?));
                }
                Msg::BlobRequest { at, root, wants }
            }
            9 => Msg::BlobReply { at, root, blobs: r.blobs(MAX_BLOB)? },
            10 => {
                let (key, first, count) = (r.key()?, r.u32()? as u32, r.u32()? as u32);
                if count as usize > MAX_ITEMS {
                    return Err(DecodeError::TooMany);
                }
                Msg::PieceRequest { at, root, key, first, count }
            }
            11 => Msg::PieceReply { at, root, key: r.key()?, first: r.u32()? as u32, pieces: r.blobs(PIECE)? },
            4 => Msg::PhysicsRequest { at, root },
            5 => {
                let domain = DomainId(r.u64()?);
                let frame = Frame(r.u64()?);
                let global = r.hash()?;
                let bytes = r.bytes(MAX_IMAGE)?;
                Msg::PhysicsReply { at, root, image: PhysicsImage { domain, frame, global, bytes } }
            }
            19 => {
                let n = r.count(16)?;
                let mut ids = Vec::with_capacity(n);
                for _ in 0..n {
                    ids.push(ObjectId::from_u128(r.u128()?));
                }
                Msg::GroupsRequest { at, root, ids }
            }
            20 => Msg::GroupsReply { at, root, part: r.bytes(MAX_IMAGE)? },
            21 => {
                let (re, most) = (r.u32()? as u32, r.u32()? as u32);
                let near = Near { at: r.pos()?, metres: r.u32()? as u32, eighths: r.u32()? as u32 };
                let n = r.count(1)?; // the shortest path, the world's
                let paths = (0..n).map(|_| r.path()).collect::<Result<_, _>>()?;
                Msg::NearRequest { at, root, re, most, near, paths }
            }
            36 => {
                let n = r.count(49)?; // a cell
                if n > MAX_CELLS {
                    return Err(DecodeError::TooMany);
                }
                Msg::CellsChanged { at, root, cells: (0..n).map(|_| r.cube()).collect::<Result<_, _>>()? }
            }
            39 => {
                let (re, n) = (r.u32()? as u32, r.count(16)?);
                if n > MAX_ASKED {
                    return Err(DecodeError::TooMany);
                }
                let parts = (0..n).map(|_| Ok(Short(r.u128()?.to_le_bytes())));
                Msg::PartsAsk { at, root, re, parts: parts.collect::<Result<_, DecodeError>>()? }
            }
            40 => {
                let (re, n) = (r.u32()? as u32, r.count(4)?);
                if n > MOST_IN_GROUP {
                    return Err(DecodeError::TooMany);
                }
                let lens = (0..n).map(|_| Ok(r.u32()? as u32)).collect::<Result<Vec<_>, DecodeError>>()?;
                // What they unpack to, before anything is unpacked.
                if lens.iter().any(|n| *n as usize > PART_MOST)
                    || lens.iter().map(|n| *n as usize).sum::<usize>() > GROUP
                {
                    return Err(DecodeError::TooLong);
                }
                Msg::PartsGiven { at, root, re, lens, bytes: r.bytes(PART_MOST)? }
            }
            28 => {
                let (re, flags) = (r.u32()? as u32, r.flags(7)?);
                let since = if flags & 1 != 0 { Some(Frame(r.u64()?)) } else { None };
                let on = if flags & 2 != 0 { Some((Frame(r.u64()?), r.cube()?)) } else { None };
                Msg::StoreAsk { at, root, re, since, on, call: flags & 4 != 0 }
            }
            29 => {
                let (re, flags, n) = (r.u32()? as u32, r.flags(3)?, r.count(82)?); // a cell, whether it is sure, and its hash
                if n > MAX_CELLS {
                    return Err(DecodeError::TooMany);
                }
                let mut cells = Vec::with_capacity(n);
                for _ in 0..n {
                    let (cell, sure) = (r.cube()?, r.flags(1)? == 1);
                    cells.push(CellIs { cell, hash: r.hash()?, sure });
                }
                Msg::StoreSays { at, root, re, all: flags & 1 != 0, more: flags & 2 != 0, cells }
            }
            31 => {
                let n = r.count(81)?; // a cell and its hash
                if n > MAX_CELLS {
                    return Err(DecodeError::TooMany);
                }
                let cells = (0..n).map(|_| Ok((r.cube()?, r.hash()?))).collect::<Result<_, DecodeError>>()?;
                Msg::Stored { at, root, cells }
            }
            24 | 30 => {
                let (re, flags, most, near) = (r.u32()? as u32, r.flags(3)?, r.u32()? as u32, r.bytes(MAX_ZONE)?);
                let (only_hashes, old) = (flags & 1 != 0, flags & 2 != 0);
                let mut near = &near[..];
                let zone = Zone::decode(&mut near).filter(|_| near.is_empty()).ok_or(DecodeError::Tag)?;
                let n = r.count(50)?; // a cell and its flags
                if n > MAX_CELLS {
                    return Err(DecodeError::TooMany);
                }
                let mut cells = Vec::with_capacity(n);
                for _ in 0..n {
                    let (cell, flags) = (r.cube()?, r.flags(3)?);
                    let have = if flags & 2 != 0 { Some(r.hash()?) } else { None };
                    cells.push(CellAsk { cell, within: flags & 1 != 0, have });
                }
                let n = r.count(16)?;
                let guessed = (0..n).map(|_| r.u128().map(ObjectId::from_u128)).collect::<Result<_, _>>()?;
                Msg::CellsRequest { at, root, re, only_hashes, old, far: tag == 30, zone, cells, guessed, most }
            }
            32 => {
                let (re, of) = (r.u32()? as u32, MemberKey(r.hash()?.0));
                let old = if r.flags(1)? == 1 { Some(Frame(r.u64()?)) } else { None };
                let ask = match r.u8()? {
                    0 => ApartAsk::Noted,
                    2 => ApartAsk::Worked,
                    3 => ApartAsk::Copy { cell: r.cube()?, hash: r.hash()? },
                    1 => {
                        let (to, n) = (Frame(r.u64()?), r.count(50)?); // a cell, and whether with all in it
                        if to < at.frame {
                            return Err(DecodeError::Tag); // nobody asks for a time that ends before it begins
                        }
                        if n > MAX_CUBES {
                            return Err(DecodeError::TooMany);
                        }
                        let mut cubes = Vec::with_capacity(n);
                        for _ in 0..n {
                            cubes.push((r.cube()?, r.flags(1)? == 1));
                        }
                        ApartAsk::Past { to, cubes }
                    }
                    _ => return Err(DecodeError::Tag),
                };
                Msg::ApartRequest { at, root, re, of, old, ask }
            }
            34 => {
                let said = r.flags(1)? == 1;
                let n = r.count(4)?;
                let (mut all, mut left) = (Vec::with_capacity(n), MAX_WENT);
                for _ in 0..n {
                    let mut cells = || -> Result<BTreeSet<CellKey>, DecodeError> {
                        let n = r.count(4)?;
                        left = left.checked_sub(n).ok_or(DecodeError::TooMany)?;
                        (0..n).map(|_| r.cell()).collect()
                    };
                    all.push(Reached { disputed: cells()?, reached: cells()? });
                }
                if !said && !all.is_empty() {
                    return Err(DecodeError::Tag);
                }
                Msg::Went { at, root, went: said.then_some(all) }
            }
            41 => {
                let (re, n) = (r.u32()? as u32, r.count(49)?); // a cube
                if n > crate::quiet::AT_ONCE {
                    return Err(DecodeError::TooMany);
                }
                let cubes = (0..n).map(|_| r.cube()).collect::<Result<_, _>>()?;
                let n = r.count(49)?; // a cell
                if n > crate::quiet::MOST {
                    return Err(DecodeError::TooMany);
                }
                Msg::QuietAsk { at, root, re, cubes, cells: (0..n).map(|_| r.cube()).collect::<Result<_, _>>()? }
            }
            42 => {
                let (re, n) = (r.u32()? as u32, r.count(50)?); // a cube and the least of a node
                if n > crate::quiet::AT_ONCE {
                    return Err(DecodeError::TooMany);
                }
                let mut nodes = Vec::with_capacity(n);
                for _ in 0..n {
                    match (r.cube()?, r.node()?) {
                        (c, Node::Cube(node)) => nodes.push((c, node)),
                        _ => return Err(DecodeError::Tag),
                    }
                }
                let n = r.count(49)?; // a cell
                if n > crate::quiet::MOST {
                    return Err(DecodeError::TooMany);
                }
                Msg::QuietSays { at, root, re, nodes, unsure: (0..n).map(|_| r.cube()).collect::<Result<_, _>>()? }
            }
            38 => {
                let (parted, first) = ((Frame(r.u64()?), MemberKey(r.hash()?.0)), r.flags(1)? == 1);
                let against = (0..r.count(32)?).map(|_| Ok(MemberKey(r.hash()?.0)));
                let against = against.collect::<Result<_, DecodeError>>()?;
                let cells = (0..r.count(4)?).map(|_| r.cell()).collect::<Result<_, DecodeError>>()?;
                Msg::Stays { at, root, kept: Kept { of: at.frame, parted, first, against, cells } }
            }
            37 => {
                let (got, n) = (r.flags(1)? == 1, r.count(73)?);
                let copies =
                    (0..n).map(|_| Ok(Offered { cell: r.cell()?, hash: r.hash()?, step: r.u64()?, bytes: r.hash()? }));
                Msg::Copies { at, root, got, copies: copies.collect::<Result<_, DecodeError>>()? }
            }
            33 => {
                let (re, part) = (r.u32()? as u32, r.part()?);
                let word = match r.u8()? {
                    0 => None,
                    1 => Some(Word::Not),
                    2 => Some(Word::NotYet),
                    3 => Some(Word::Here(r.said()?)),
                    _ => return Err(DecodeError::Tag),
                };
                Msg::ApartReply { at, root, re, part, word, bytes: r.bytes(ANSWER_PIECE)? }
            }
            25 => {
                let (re, part, n) = (r.u32()? as u32, r.part()?, r.count(1)?);
                if n > MAX_CELLS {
                    return Err(DecodeError::TooMany);
                }
                let mut says = Vec::with_capacity(n);
                for _ in 0..n {
                    says.push(match r.u8()? {
                        0 => Says::Here(r.hash()?),
                        1 => Says::Same,
                        2 => Says::NotWhole,
                        3 => Says::NotKept,
                        4 => Says::NotYet,
                        5 => Says::Older(Frame(r.u64()?)),
                        6 => Says::Guess(r.hash()?),
                        7 => Says::TooMuch,
                        8 => Says::NoRoom,
                        _ => return Err(DecodeError::Tag),
                    });
                }
                let proof = match r.flags(1)? {
                    0 => None,
                    _ => {
                        let (set, rest, n) = (r.hash()?, r.hash()?, r.count(48)?);
                        if n > MAX_ACTS {
                            return Err(DecodeError::TooMany);
                        }
                        let one = |_| {
                            let who = pe_seams::MemberKey(r.hash()?.0);
                            Ok((who, pe_seams::statement::Short(r.u128()?.to_le_bytes())))
                        };
                        let acts: Vec<_> = (0..n).map(one).collect::<Result<_, DecodeError>>()?;
                        Some(CellsProof { set, rest, acts, sig: r.bytes(MAX_SIG)?.to_vec() })
                    }
                };
                Msg::CellsReply { at, root, re, part, says, proof, bytes: r.bytes(ANSWER_PIECE)? }
            }
            22 => {
                let re = r.u32()? as u32;
                let n = r.count(16)?;
                let ids = (0..n).map(|_| r.u128().map(ObjectId::from_u128)).collect::<Result<_, _>>()?;
                Msg::ThingsRequest { at, root, re, ids }
            }
            6 => Msg::NotHeld { at, root },
            7 => Msg::Busy { at, root, re: r.u32()? as u32, retry_after_us: r.u64()? },
            15 => {
                let at_least = match r.u8()? {
                    0 => None,
                    1 => Some(Frame(r.u64()?)),
                    _ => return Err(DecodeError::Tag),
                };
                Msg::ImageAsk { at, root, at_least }
            }
            16 => {
                let sig = r.bytes(MAX_SIG)?.to_vec();
                let n = r.count(32 + 32 + 8 + 32 + 32)?;
                let mut heads = Vec::with_capacity(n);
                for _ in 0..n {
                    let head = r.head()?;
                    heads.push((head, r.hash()?.0));
                }
                let stands = match r.u8()? {
                    0 => None,
                    1 => Some(r.pos()?),
                    _ => return Err(DecodeError::Tag),
                };
                Msg::ImageAt { at, root, sig, heads, stands }
            }
            17 => {
                let why = match r.u8()? {
                    0 => ImageRefusal::NotHeld,
                    1 => ImageRefusal::Busy { retry_after_us: r.u64()? },
                    2 => ImageRefusal::NotPresent,
                    3 => ImageRefusal::NotYet { retry_after_us: r.u64()? },
                    4 => ImageRefusal::InParts,
                    _ => return Err(DecodeError::Tag),
                };
                Msg::ImageRefused { at, root, why }
            }
            18 => {
                let n = r.count(ROW_LEAST)?;
                if n > MAX_ROWS {
                    return Err(DecodeError::TooMany);
                }
                let rows = (0..n).map(|_| r.row()).collect::<Result<_, _>>()?;
                Msg::Merging { at, root, rows }
            }
            26 => {
                let n = r.count(32)?;
                if n > MOST {
                    return Err(DecodeError::TooMany);
                }
                let entries = (0..n).map(|_| Ok(EntryRef(r.hash()?))).collect::<Result<_, _>>()?;
                Msg::EndedAsk { at, root, entries }
            }
            27 => {
                let n = r.count(32 + 1)?;
                if n > 2 * MOST {
                    return Err(DecodeError::TooMany);
                }
                let ends = (0..n).map(|_| Ok((EntryRef(r.hash()?), r.end()?))).collect::<Result<_, _>>()?;
                Msg::EndedTold { at, root, ends }
            }
            _ => return Err(DecodeError::Tag),
        };
        if !r.b.is_empty() {
            return Err(DecodeError::Trailing);
        }
        Ok(msg)
    }
}

// ---- writing: the ladder never builds more than the limits allow; anything over a limit is refused -------------

/// What a history holds, and the signature under it.
fn put_said(w: &mut Vec<u8>, said: &Said) -> Result<(), EncodeError> {
    let Said { holds, sig } = said;
    if sig.len() > MAX_SIG {
        return Err(EncodeError::TooLong);
    }
    w.push(u8::from(holds.until.is_some()) | u8::from(holds.stopped) << 1);
    w.extend_from_slice(&holds.until.unwrap_or_default().0.to_le_bytes());
    put_count(w, holds.heads.len())?;
    for h in &holds.heads {
        put_head(w, h);
    }
    put_count(w, holds.but.len())?;
    for b in &holds.but {
        w.extend_from_slice(&b.chain.0.0);
        [b.from, b.to, b.stamp.0].iter().for_each(|v| w.extend_from_slice(&v.to_le_bytes()));
    }
    put_bytes(w, sig);
    Ok(())
}

fn put_part(w: &mut Vec<u8>, part: &Part) -> Result<(), EncodeError> {
    if part.of > MAX_PARTS || part.i >= part.of {
        return Err(EncodeError::TooMany);
    }
    w.extend_from_slice(&part.i.to_le_bytes());
    w.extend_from_slice(&part.of.to_le_bytes());
    Ok(())
}

/// A count, then each blob with its length, each at most `max` bytes.
fn put_blobs(w: &mut Vec<u8>, blobs: &[Bytes], max: usize) -> Result<(), EncodeError> {
    put_count(w, blobs.len())?;
    for b in blobs {
        if b.len() > max {
            return Err(EncodeError::TooLong);
        }
        put_bytes(w, b);
    }
    Ok(())
}

/// The least a [`MergeRow`] takes: with the shortest state, and no membership entry.
const ROW_LEAST: usize = 32 + 32 + 3 * 8 + 1 + 2 * 8 + 4 + 2;

fn put_row(w: &mut Vec<u8>, row: &MergeRow) -> Result<(), EncodeError> {
    w.extend_from_slice(&row.author.0);
    w.extend_from_slice(&row.chain.0.0);
    for n in [row.first, row.last, row.have] {
        w.extend_from_slice(&n.to_le_bytes());
    }
    match row.state {
        MergeState::Receiving => w.push(0),
        MergeState::Rerunning => w.push(1),
        MergeState::Done { at } => {
            w.push(2);
            w.extend_from_slice(&at.0.to_le_bytes());
        }
        MergeState::Cant => w.push(3),
    }
    w.extend_from_slice(&row.to_come.to_le_bytes());
    w.extend_from_slice(&row.left.to_le_bytes());
    w.extend_from_slice(&row.restarts.to_le_bytes());
    if row.members.len() > MAX_ROW_MEMBERS {
        return Err(EncodeError::TooMany);
    }
    put_count(w, row.members.len())?;
    for e in &row.members {
        let e = e.encode();
        if e.len() > MAX_MEMBER_ENTRY {
            return Err(EncodeError::TooLong);
        }
        put_bytes(w, &e);
    }
    Ok(())
}

/// A chain head: its chain, author, sequence number and entry.
fn put_end(w: &mut Vec<u8>, end: &End) {
    match end {
        End::Waiting => w.push(0),
        End::Applied { settled } => {
            w.push(1);
            w.extend_from_slice(&settled.0.to_le_bytes());
        }
        End::Refused { settled, why, object } => {
            w.push(if object.is_some() { 3 } else { 2 });
            w.extend_from_slice(&settled.0.to_le_bytes());
            w.push(*why);
            if let Some(o) = object {
                w.extend_from_slice(&o.to_u128().to_le_bytes());
            }
        }
        End::Unknown => w.push(4),
    }
}

fn put_head(w: &mut Vec<u8>, h: &ChainHead) {
    w.extend_from_slice(&h.chain.0.0);
    w.extend_from_slice(&h.author.0);
    w.extend_from_slice(&h.seq.to_le_bytes());
    w.extend_from_slice(&h.entry.0.0);
}

fn put_count(w: &mut Vec<u8>, n: usize) -> Result<(), EncodeError> {
    if n > MAX_ITEMS {
        return Err(EncodeError::TooMany);
    }
    w.extend_from_slice(&(n as u16).to_le_bytes());
    Ok(())
}

pub(crate) fn put_at(w: &mut Vec<u8>, c: &Key) {
    w.extend_from_slice(&c.line.0.0);
    w.extend_from_slice(&c.frame.0.to_le_bytes());
}

fn put_nibbles(w: &mut Vec<u8>, n: &Nibbles) {
    w.push(n.len() as u8);
    w.extend_from_slice(n.as_slice());
}

fn put_path(w: &mut Vec<u8>, p: &TreePath) {
    match p {
        TreePath::World => w.push(0),
        TreePath::Tables => w.push(1),
        TreePath::Domain(d) => {
            w.push(2);
            w.extend_from_slice(&d.0.to_le_bytes());
        }
        TreePath::Objects { domain, prefix } => {
            w.push(3);
            w.extend_from_slice(&domain.0.to_le_bytes());
            put_nibbles(w, prefix);
        }
        TreePath::Physics(d) => {
            w.push(4);
            w.extend_from_slice(&d.0.to_le_bytes());
        }
        TreePath::Statics { domain, prefix } => {
            w.push(5);
            w.extend_from_slice(&domain.0.to_le_bytes());
            put_nibbles(w, prefix);
        }
        TreePath::Groups { domain, prefix } => {
            w.push(6);
            w.extend_from_slice(&domain.0.to_le_bytes());
            put_nibbles(w, prefix);
        }
        TreePath::Placed { domain, at } => {
            w.push(7);
            w.extend_from_slice(&domain.0.to_le_bytes());
            put_placed(w, at);
        }
    }
}

fn put_placed(w: &mut Vec<u8>, at: &Placed) {
    match at {
        Placed::Root => w.push(0),
        Placed::Cubes(cube) => {
            w.push(1);
            put_cube(w, cube);
        }
        Placed::Cell(cell) => {
            w.push(2);
            put_cube(w, cell);
        }
        Placed::Things { cell, prefix } => {
            w.push(3);
            put_cube(w, cell);
            put_nibbles(w, prefix);
        }
        Placed::Thing(id) => {
            w.push(4);
            w.extend_from_slice(&id.to_u128().to_le_bytes());
        }
        Placed::Parts { thing, prefix } => {
            w.push(5);
            w.extend_from_slice(&thing.to_u128().to_le_bytes());
            put_nibbles(w, prefix);
        }
        Placed::Nowhere(prefix) => {
            w.push(6);
            put_nibbles(w, prefix);
        }
        Placed::Left { table, prefix } => {
            w.push(7);
            w.push(*table);
            put_nibbles(w, prefix);
        }
        Placed::Gone { cell, prefix } => {
            w.push(8);
            put_cube(w, cell);
            put_nibbles(w, prefix);
        }
    }
}

/// The encoded size of a cube: its level, and its three coordinates.
const CUBE_SIZE: usize = 1 + 3 * 16;

fn put_cube(w: &mut Vec<u8>, cube: &CellKey) {
    // Every level there is fits (-60 to 65).
    w.push(cube.level as i8 as u8);
    for c in cube.c {
        w.extend_from_slice(&c.to_le_bytes());
    }
}

pub(crate) fn put_bytes(w: &mut Vec<u8>, b: &[u8]) {
    w.extend_from_slice(&(b.len() as u32).to_le_bytes());
    w.extend_from_slice(b);
}

pub(crate) fn put_key(w: &mut Vec<u8>, k: &LeafKey) {
    match k {
        LeafKey::Object(id) => {
            w.push(0);
            w.extend_from_slice(&id.to_u128().to_le_bytes());
        }
        LeafKey::Table(t) => {
            w.push(1);
            w.push(*t);
        }
        LeafKey::Physics(d) => {
            w.push(2);
            w.extend_from_slice(&d.0.to_le_bytes());
        }
        LeafKey::Config => w.push(3),
        LeafKey::Placed(id) => {
            w.push(4);
            w.extend_from_slice(&id.to_u128().to_le_bytes());
        }
        LeafKey::Rows { table, id } => {
            w.push(5);
            w.push(*table);
            w.extend_from_slice(&id.to_u128().to_le_bytes());
        }
    }
}

fn put_hashes(w: &mut Vec<u8>, hs: &[Hash]) -> Result<(), EncodeError> {
    put_count(w, hs.len())?;
    for h in hs {
        w.extend_from_slice(&h.0);
    }
    Ok(())
}

fn put_node(w: &mut Vec<u8>, node: &Node) -> Result<(), EncodeError> {
    match node {
        Node::World { frame, config, tables, domains } => {
            w.push(0);
            w.extend_from_slice(&frame.0.to_le_bytes());
            w.extend_from_slice(&config.0);
            w.extend_from_slice(&tables.0);
            put_count(w, domains.len())?;
            for (d, h) in domains {
                w.extend_from_slice(&d.0.to_le_bytes());
                w.extend_from_slice(&h.0);
            }
        }
        Node::Tables(hs) => {
            w.push(1);
            put_hashes(w, hs)?;
        }
        Node::Domain { domain, objects, physics } => {
            w.push(2);
            w.extend_from_slice(&domain.0.to_le_bytes());
            w.extend_from_slice(&objects.0);
            w.extend_from_slice(&physics.0);
        }
        Node::Inner { prefix, children } => {
            if children.len() > MAX_CHILDREN {
                return Err(EncodeError::TooMany);
            }
            w.push(3);
            put_nibbles(w, prefix);
            w.push(children.len() as u8);
            for (n, h) in children {
                w.push(*n);
                w.extend_from_slice(&h.0);
            }
        }
        Node::Leaf { id, object_hash } => {
            w.push(4);
            w.extend_from_slice(&id.to_u128().to_le_bytes());
            w.extend_from_slice(&object_hash.0);
        }
        Node::Empty => w.push(5),
        Node::Physics { world, statics, groups } => {
            w.push(6);
            for h in [world, statics, groups] {
                w.extend_from_slice(&h.0);
            }
        }
        Node::Placed { cells, nowhere, left } => {
            w.push(7);
            w.extend_from_slice(&cells.0);
            w.extend_from_slice(&nowhere.0);
            put_count(w, left.len())?;
            for (table, h) in left {
                w.push(*table);
                w.extend_from_slice(&h.0);
            }
        }
        Node::Cube(n) => {
            if n.children.len() > MAX_OCTANTS {
                return Err(EncodeError::TooMany);
            }
            w.push(8);
            put_cube(w, &n.cube);
            w.push(u8::from(n.cell.is_some()));
            w.extend(n.cell.iter().flat_map(|h| h.0));
            w.push(n.children.len() as u8);
            for (o, h) in &n.children {
                w.push(*o);
                w.extend_from_slice(&h.0);
            }
        }
        Node::Cell { things, gone } => {
            w.push(9);
            w.extend_from_slice(&things.0);
            w.extend_from_slice(&gone.0);
        }
        Node::Thing { id, own, from_above, parts } => {
            if from_above.len() > MAX_FROM_ABOVE {
                return Err(EncodeError::TooLong);
            }
            w.push(10);
            w.extend_from_slice(&id.to_u128().to_le_bytes());
            w.extend_from_slice(&own.0);
            put_bytes(w, from_above);
            w.extend_from_slice(&parts.0);
        }
    }
    Ok(())
}

pub(crate) fn put_record(w: &mut Vec<u8>, r: &Record) -> Result<(), EncodeError> {
    if r.bytes.len() > MAX_RECORD {
        return Err(EncodeError::TooLong);
    }
    put_key(w, &r.key);
    put_bytes(w, &r.bytes);
    put_count(w, r.proof.len())?;
    for n in &r.proof {
        put_node(w, n)?;
    }
    Ok(())
}

/// The encoded size of a node, for splitting replies by bytes.
pub fn node_size(n: &Node) -> usize {
    1 + match n {
        Node::World { domains, .. } => 8 + 64 + 2 + 40 * domains.len(),
        Node::Tables(hs) => 2 + 32 * hs.len(),
        Node::Domain { .. } => 8 + 64,
        Node::Inner { prefix, children } => 1 + prefix.len() + 1 + 33 * children.len(),
        Node::Leaf { .. } => 16 + 32,
        Node::Empty => 0,
        Node::Physics { .. } => 96,
        Node::Placed { left, .. } => 64 + 2 + 33 * left.len(),
        Node::Cube(n) => CUBE_SIZE + 1 + 32 * usize::from(n.cell.is_some()) + 1 + 33 * n.children.len(),
        Node::Cell { .. } => 64,
        Node::Thing { from_above, .. } => 16 + 64 + 4 + from_above.len(),
    }
}

/// The encoded size of a path.
pub fn path_size(p: &TreePath) -> usize {
    match p {
        TreePath::World | TreePath::Tables => 1,
        TreePath::Domain(_) | TreePath::Physics(_) => 9,
        TreePath::Objects { prefix, .. } | TreePath::Statics { prefix, .. } | TreePath::Groups { prefix, .. } => {
            10 + prefix.len()
        }
        TreePath::Placed { at, .. } => {
            let place = match at {
                Placed::Root | Placed::Nowhere(_) => 0,
                Placed::Cubes(_) | Placed::Cell(_) | Placed::Things { .. } | Placed::Gone { .. } => CUBE_SIZE,
                Placed::Thing(_) | Placed::Parts { .. } => 16,
                Placed::Left { .. } => 1,
            };
            10 + place + at.prefix().map_or(0, |p| 1 + p.len())
        }
    }
}

/// The encoded size of a key, at most.
pub const KEY_SIZE: usize = 2 + 16;

/// The encoded size of a record with the nodes above it, as the replay evidence has it.
pub fn record_size(r: &Record) -> usize {
    KEY_SIZE + 4 + r.bytes.len() + 2 + r.proof.iter().map(|n| node_size(n)).sum::<usize>()
}

/// A blob's (or a piece's) encoded size in a reply: its length prefix and its bytes.
pub fn blob_size(b: &[u8]) -> usize {
    4 + b.len()
}

/// The encoded size of a [`Carried`] record, for splitting replies by bytes.
pub fn carried_size(r: &Carried) -> usize {
    KEY_SIZE + 4 + r.bytes.len()
}

/// The encoded size of a [`Large`] name.
pub const LARGE_SIZE: usize = KEY_SIZE + 4 + 32;

/// The encoded size of a [`Named`] blob.
pub const NAMED_SIZE: usize = KEY_SIZE + 32 + 4;

// ---- reading: every read checks what is left first -----------------------------------------------------------------

pub(crate) struct Reader<'a> {
    pub(crate) b: &'a [u8],
}

impl<'a> Reader<'a> {
    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        if self.b.len() < n {
            return Err(DecodeError::Truncated);
        }
        let (head, rest) = self.b.split_at(n);
        self.b = rest;
        Ok(head)
    }
    pub(crate) fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }
    fn part(&mut self) -> Result<Part, DecodeError> {
        let part = Part { i: self.u32()? as u32, of: self.u32()? as u32 };
        if part.of > MAX_PARTS || part.i >= part.of {
            return Err(DecodeError::TooMany);
        }
        Ok(part)
    }
    fn u16(&mut self) -> Result<usize, DecodeError> {
        let s = self.take(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]) as usize)
    }
    /// A byte that is at most `most`.
    fn flags(&mut self, most: u8) -> Result<u8, DecodeError> {
        Some(self.u8()?).filter(|v| *v <= most).ok_or(DecodeError::Tag)
    }
    pub(crate) fn u32(&mut self) -> Result<usize, DecodeError> {
        let s = self.take(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
    }
    pub(crate) fn u64(&mut self) -> Result<u64, DecodeError> {
        let mut a = [0u8; 8];
        a.copy_from_slice(self.take(8)?);
        Ok(u64::from_le_bytes(a))
    }
    pub(crate) fn u128(&mut self) -> Result<u128, DecodeError> {
        let mut a = [0u8; 16];
        a.copy_from_slice(self.take(16)?);
        Ok(u128::from_le_bytes(a))
    }
    pub(crate) fn hash(&mut self) -> Result<Hash, DecodeError> {
        let mut a = [0u8; 32];
        a.copy_from_slice(self.take(32)?);
        Ok(Hash(a))
    }
    pub(crate) fn at(&mut self) -> Result<Key, DecodeError> {
        Ok(Key { line: LineId(self.hash()?), frame: Frame(self.u64()?) })
    }
    fn row(&mut self) -> Result<MergeRow, DecodeError> {
        let (author, chain) = (MemberKey(self.hash()?.0), ChainId(self.hash()?));
        let (first, last, have) = (self.u64()?, self.u64()?, self.u64()?);
        let state = match self.u8()? {
            0 => MergeState::Receiving,
            1 => MergeState::Rerunning,
            2 => MergeState::Done { at: Frame(self.u64()?) },
            3 => MergeState::Cant,
            _ => return Err(DecodeError::Tag),
        };
        let (to_come, left, restarts) = (self.u64()?, self.u64()?, self.u32()? as u32);
        let n = self.count(4)?;
        if n > MAX_ROW_MEMBERS {
            return Err(DecodeError::TooMany);
        }
        let mut members = Vec::with_capacity(n);
        for _ in 0..n {
            // Not verified here: the driver checks each signature before it counts.
            members.push(SignedEntry::decode(&self.bytes(MAX_MEMBER_ENTRY)?).map_err(|_| DecodeError::Tag)?);
        }
        Ok(MergeRow { author, chain, first, last, have, state, to_come, left, restarts, members })
    }

    fn end(&mut self) -> Result<End, DecodeError> {
        Ok(match self.u8()? {
            0 => End::Waiting,
            1 => End::Applied { settled: Frame(self.u64()?) },
            with @ (2 | 3) => {
                let (settled, why) = (Frame(self.u64()?), self.u8()?);
                let object = if with == 3 { Some(ObjectId::from_u128(self.u128()?)) } else { None };
                End::Refused { settled, why, object }
            }
            4 => End::Unknown,
            _ => return Err(DecodeError::Tag),
        })
    }

    fn said(&mut self) -> Result<Said, DecodeError> {
        let (flags, frame) = (self.flags(3)?, Frame(self.u64()?));
        // One that stopped did so at some frame, and one that goes on has none.
        if flags == 2 || flags == 0 && frame != Frame(0) {
            return Err(DecodeError::Tag);
        }
        let n = self.count(32 + 32 + 8 + 32)?;
        let mut heads = Vec::with_capacity(n);
        for _ in 0..n {
            heads.push(self.head()?);
        }
        let n = self.count(32 + 8 + 8 + 8)?;
        let mut but = Vec::with_capacity(n);
        for _ in 0..n {
            let (chain, from, to) = (ChainId(self.hash()?), self.u64()?, self.u64()?);
            but.push(HeldRun { chain, from, to, stamp: Frame(self.u64()?) });
        }
        let holds = Holds { until: (flags & 1 != 0).then_some(frame), stopped: flags & 2 != 0, heads, but };
        Ok(Said { holds, sig: self.bytes(MAX_SIG)?.to_vec() })
    }

    fn head(&mut self) -> Result<ChainHead, DecodeError> {
        let chain = ChainId(self.hash()?);
        let author = MemberKey(self.hash()?.0);
        let seq = self.u64()?;
        let entry = EntryRef(self.hash()?);
        Ok(ChainHead { chain, author, seq, entry })
    }

    /// A count of items each at least `min` bytes long, refused if the input cannot hold them.
    pub(crate) fn count(&mut self, min: usize) -> Result<usize, DecodeError> {
        let n = self.u16()?;
        if n > MAX_ITEMS {
            return Err(DecodeError::TooMany);
        }
        if n.saturating_mul(min) > self.b.len() {
            return Err(DecodeError::Truncated);
        }
        Ok(n)
    }
    /// A count, then each blob with its length, each at most `max` bytes.
    fn blobs(&mut self, max: usize) -> Result<Vec<Bytes>, DecodeError> {
        let n = self.count(4)?; // a blob's length
        let mut blobs = Vec::with_capacity(n);
        for _ in 0..n {
            blobs.push(self.bytes(max)?);
        }
        Ok(blobs)
    }
    pub(crate) fn bytes(&mut self, max: usize) -> Result<Bytes, DecodeError> {
        let n = self.u32()?;
        if n > max {
            return Err(DecodeError::TooLong);
        }
        Ok(Bytes::copy_from_slice(self.take(n)?))
    }
    fn nibbles(&mut self) -> Result<Nibbles, DecodeError> {
        let n = self.u8()? as usize;
        if n > Nibbles::MAX {
            return Err(DecodeError::TooLong);
        }
        Nibbles::new(self.take(n)?.to_vec()).ok_or(DecodeError::Tag)
    }
    fn path(&mut self) -> Result<TreePath, DecodeError> {
        match self.u8()? {
            0 => Ok(TreePath::World),
            1 => Ok(TreePath::Tables),
            2 => Ok(TreePath::Domain(DomainId(self.u64()?))),
            3 => Ok(TreePath::Objects { domain: DomainId(self.u64()?), prefix: self.nibbles()? }),
            4 => Ok(TreePath::Physics(DomainId(self.u64()?))),
            5 => Ok(TreePath::Statics { domain: DomainId(self.u64()?), prefix: self.nibbles()? }),
            6 => Ok(TreePath::Groups { domain: DomainId(self.u64()?), prefix: self.nibbles()? }),
            7 => Ok(TreePath::Placed { domain: DomainId(self.u64()?), at: self.placed()? }),
            _ => Err(DecodeError::Tag),
        }
    }
    fn placed(&mut self) -> Result<Placed, DecodeError> {
        let id = |r: &mut Self| r.u128().map(ObjectId::from_u128);
        match self.u8()? {
            0 => Ok(Placed::Root),
            1 => Ok(Placed::Cubes(self.cube()?)),
            2 => Ok(Placed::Cell(self.cube()?)),
            3 => Ok(Placed::Things { cell: self.cube()?, prefix: self.nibbles()? }),
            4 => Ok(Placed::Thing(id(self)?)),
            5 => Ok(Placed::Parts { thing: id(self)?, prefix: self.nibbles()? }),
            6 => Ok(Placed::Nowhere(self.nibbles()?)),
            7 => Ok(Placed::Left { table: self.u8()?, prefix: self.nibbles()? }),
            8 => Ok(Placed::Gone { cell: self.cube()?, prefix: self.nibbles()? }),
            _ => Err(DecodeError::Tag),
        }
    }
    fn pos(&mut self) -> Result<Pos, DecodeError> {
        let (pos, used) = Pos::decode(self.b).map_err(|_| DecodeError::Tag)?;
        self.take(used)?;
        Ok(pos)
    }
    /// A cube there is: with any other the tree's own arithmetic would go past its bounds.
    /// As [`write_cell`] has it.
    fn cell(&mut self) -> Result<CellKey, DecodeError> {
        read_cell(&mut self.b).ok_or(DecodeError::Tag)
    }
    fn cube(&mut self) -> Result<CellKey, DecodeError> {
        let level = i32::from(self.u8()? as i8);
        let mut c = [0; 3];
        for c in &mut c {
            *c = self.u128()? as i128;
        }
        Some(CellKey { level, c }).filter(is_cube).ok_or(DecodeError::Tag)
    }
    pub(crate) fn key(&mut self) -> Result<LeafKey, DecodeError> {
        match self.u8()? {
            0 => Ok(LeafKey::Object(ObjectId::from_u128(self.u128()?))),
            1 => Ok(LeafKey::Table(self.u8()?)),
            2 => Ok(LeafKey::Physics(DomainId(self.u64()?))),
            3 => Ok(LeafKey::Config),
            4 => Ok(LeafKey::Placed(ObjectId::from_u128(self.u128()?))),
            5 => Ok(LeafKey::Rows { table: self.u8()?, id: ObjectId::from_u128(self.u128()?) }),
            _ => Err(DecodeError::Tag),
        }
    }
    fn node(&mut self) -> Result<Node, DecodeError> {
        match self.u8()? {
            0 => {
                let frame = Frame(self.u64()?);
                let config = self.hash()?;
                let tables = self.hash()?;
                let n = self.count(40)?;
                let mut domains = Vec::with_capacity(n);
                for _ in 0..n {
                    domains.push((DomainId(self.u64()?), self.hash()?));
                }
                Ok(Node::World { frame, config, tables, domains })
            }
            1 => {
                let n = self.count(32)?;
                let mut hs = Vec::with_capacity(n);
                for _ in 0..n {
                    hs.push(self.hash()?);
                }
                Ok(Node::Tables(hs))
            }
            2 => Ok(Node::Domain { domain: DomainId(self.u64()?), objects: self.hash()?, physics: self.hash()? }),
            3 => {
                let prefix = self.nibbles()?;
                let n = self.u8()? as usize;
                if n > MAX_CHILDREN {
                    return Err(DecodeError::TooMany);
                }
                let mut children = Vec::with_capacity(n);
                for _ in 0..n {
                    children.push((self.u8()?, self.hash()?));
                }
                Ok(Node::Inner { prefix, children })
            }
            4 => Ok(Node::Leaf { id: ObjectId::from_u128(self.u128()?), object_hash: self.hash()? }),
            5 => Ok(Node::Empty),
            6 => Ok(Node::Physics { world: self.hash()?, statics: self.hash()?, groups: self.hash()? }),
            7 => {
                let (cells, nowhere) = (self.hash()?, self.hash()?);
                let n = self.count(33)?;
                let left = (0..n).map(|_| Ok((self.u8()?, self.hash()?))).collect::<Result<_, DecodeError>>()?;
                Ok(Node::Placed { cells, nowhere, left })
            }
            8 => {
                let cube = self.cube()?;
                let cell = match self.u8()? {
                    0 => None,
                    1 => Some(self.hash()?),
                    _ => return Err(DecodeError::Tag),
                };
                let n = self.u8()? as usize;
                if n > MAX_OCTANTS {
                    return Err(DecodeError::TooMany);
                }
                let children = (0..n).map(|_| Ok((self.u8()?, self.hash()?))).collect::<Result<_, DecodeError>>()?;
                Ok(Node::Cube(CubeNode { cube, cell, children }))
            }
            9 => Ok(Node::Cell { things: self.hash()?, gone: self.hash()? }),
            10 => Ok(Node::Thing {
                id: ObjectId::from_u128(self.u128()?),
                own: self.hash()?,
                from_above: self.bytes(MAX_FROM_ABOVE)?.to_vec(),
                parts: self.hash()?,
            }),
            _ => Err(DecodeError::Tag),
        }
    }
    pub(crate) fn record(&mut self) -> Result<Record, DecodeError> {
        let key = self.key()?;
        let bytes = self.bytes(MAX_RECORD)?;
        let n = self.count(1)?;
        let mut proof = Vec::with_capacity(n);
        for _ in 0..n {
            proof.push(Arc::new(self.node()?));
        }
        Ok(Record { key, bytes, proof })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> Key {
        Key { line: LineId(Hash([9; 32])), frame: Frame(99) }
    }

    fn somewhere() -> Pos {
        Pos::ORIGIN.checked_add(pe_seams::Offset([1.5, -2_000.25, 1e9])).expect("in range")
    }

    fn nib(v: &[u8]) -> Nibbles {
        Nibbles::new(v.to_vec()).unwrap()
    }

    /// A row in each state, one with a membership entry.
    fn merge_rows() -> Vec<MergeRow> {
        let keys = pe_seams::test_util::TestKeys::new(5, 2);
        let mut b = pe_seams::test_util::EntryBuilder::new(&keys, 1);
        let kick = pe_seams::Remove { key: keys.key(0), reason: pe_seams::RemoveReason::Admin }.encode();
        let kick = b.next(pe_seams::Class::Protocol, Frame(40), kick);
        let states =
            [MergeState::Receiving, MergeState::Rerunning, MergeState::Done { at: Frame(900) }, MergeState::Cant];
        let row = |(i, state): (usize, MergeState)| MergeRow {
            author: keys.key(1),
            chain: b.chain(),
            first: 7,
            last: 5_000,
            have: 4_000 + i as u64,
            state,
            to_come: 1_000,
            left: 77,
            restarts: 3,
            members: if i == 1 { vec![kick.clone()] } else { vec![] },
        };
        states.into_iter().enumerate().map(row).collect()
    }

    /// More rows, or more membership entries in one, than a report may carry are refused at both ends.
    #[test]
    fn a_merge_report_over_its_limits_is_refused() {
        let rows = merge_rows();
        let many = vec![rows[0].clone(); MAX_ROWS + 1];
        let msg = |rows| Msg::Merging { at: at(), root: Hash::ZERO, rows };
        assert_eq!(msg(many).encode(), Err(EncodeError::TooMany));
        let members = vec![rows[1].members[0].clone(); MAX_ROW_MEMBERS + 1];
        assert_eq!(msg(vec![MergeRow { members, ..rows[0].clone() }]).encode(), Err(EncodeError::TooMany));
        let whole = msg(vec![rows[0].clone(); MAX_ROWS]).encode().unwrap();
        assert!(Msg::decode(&whole).is_ok());
        for cut in [whole.len() - 1, whole.len() / 2] {
            assert_eq!(Msg::decode(&whole[..cut]), Err(DecodeError::Truncated));
        }
    }

    const TOP: CellKey = CellKey { level: pe_seams::cubes::TOP_LEVEL, c: [0; 3] };
    const CELL: CellKey = CellKey { level: -3, c: [-1, 5, 1 << 60] };

    fn placed(at: Placed) -> (TreePath, Reach) {
        (TreePath::Placed { domain: DomainId(0), at }, Reach::Node)
    }

    /// A cube there isn't is refused as it arrives, whatever its level: whoever asks for one mustn't stop a player's game.
    /// Red with any of them let in.
    #[test]
    fn a_cube_there_is_not_is_refused() {
        let ask = |level, c| {
            let paths = vec![placed(Placed::Cubes(CellKey { level, c }))];
            Msg::decode(&Msg::NodeRequest { at: at(), root: Hash([1; 32]), re: 7, paths }.encode().expect("encodes"))
        };
        for cube in [TOP, CELL, CellKey { level: 64, c: [-1, 0, -1] }] {
            assert!(ask(cube.level, cube.c).is_ok(), "{cube:?}");
        }
        for (level, x) in [(65, 1), (64, 2), (66, 0), (-61, 0), (127, 0), (-60, i128::MAX), (3, i128::MIN)] {
            assert_eq!(ask(level, [x, 0, 0]), Err(DecodeError::Tag), "{level} {x}");
        }
    }

    fn samples() -> Vec<Msg> {
        let d = DomainId(0);
        vec![
            Msg::NodeRequest {
                at: at(),
                root: Hash([1; 32]),
                re: 7,
                paths: vec![
                    (TreePath::World, Reach::Below),
                    (TreePath::Tables, Reach::Node),
                    (TreePath::Domain(d), Reach::Near),
                    (TreePath::Objects { domain: d, prefix: nib(&[3, 4]) }, Reach::Bare),
                    (TreePath::Physics(d), Reach::Node),
                    (TreePath::Statics { domain: d, prefix: nib(&[1]) }, Reach::Node),
                    (TreePath::Groups { domain: d, prefix: nib(&[2, 0xf]) }, Reach::Node),
                    placed(Placed::Root),
                    placed(Placed::Cubes(TOP)),
                    placed(Placed::Cell(CELL)),
                    placed(Placed::Things { cell: CELL, prefix: nib(&[7]) }),
                    placed(Placed::Gone { cell: CELL, prefix: nib(&[7, 1]) }),
                    placed(Placed::Thing(ObjectId::from_u128(9))),
                    placed(Placed::Parts { thing: ObjectId::from_u128(9), prefix: nib(&[1, 2, 3]) }),
                    placed(Placed::Nowhere(nib(&[]))),
                    placed(Placed::Left { table: 4, prefix: nib(&[5]) }),
                ],
            },
            Msg::NodeReply {
                at: at(),
                root: Hash([2; 32]),
                re: 8,
                part: Part { i: 2, of: 3 },
                nodes: vec![
                    (
                        TreePath::World,
                        Node::World {
                            frame: Frame(99),
                            config: Hash([1; 32]),
                            tables: Hash([2; 32]),
                            domains: vec![(d, Hash([3; 32]))],
                        },
                    ),
                    (TreePath::Tables, Node::Tables(vec![Hash([4; 32]), Hash([5; 32])])),
                    (TreePath::Domain(d), Node::Domain { domain: d, objects: Hash([6; 32]), physics: Hash([7; 32]) }),
                    (
                        TreePath::Objects { domain: d, prefix: nib(&[]) },
                        Node::Inner { prefix: nib(&[0, 0, 1]), children: vec![(0, Hash([5; 32])), (9, Hash([6; 32]))] },
                    ),
                    (
                        TreePath::Objects { domain: d, prefix: nib(&[9, 1]) },
                        Node::Leaf { id: ObjectId::from_u128(77), object_hash: Hash([7; 32]) },
                    ),
                    (TreePath::Objects { domain: d, prefix: nib(&[2]) }, Node::Empty),
                    (
                        TreePath::Physics(d),
                        Node::Physics { world: Hash([1; 32]), statics: Hash([2; 32]), groups: Hash([3; 32]) },
                    ),
                    (
                        placed(Placed::Root).0,
                        Node::Placed {
                            cells: Hash([1; 32]),
                            nowhere: Hash([2; 32]),
                            left: vec![(4, Hash([3; 32])), (9, Hash([4; 32]))],
                        },
                    ),
                    (
                        placed(Placed::Cubes(TOP)).0,
                        Node::Cube(CubeNode {
                            cube: CELL,
                            cell: Some(Hash([4; 32])),
                            children: vec![(0, Hash([5; 32])), (7, Hash([6; 32]))],
                        }),
                    ),
                    (
                        placed(Placed::Cubes(TOP)).0,
                        Node::Cube(CubeNode { cube: TOP, cell: None, children: vec![(3, Hash([5; 32]))] }),
                    ),
                    (placed(Placed::Cell(CELL)).0, Node::Cell { things: Hash([7; 32]), gone: Hash([8; 32]) }),
                    (
                        placed(Placed::Thing(ObjectId::from_u128(9))).0,
                        Node::Thing {
                            id: ObjectId::from_u128(9),
                            own: Hash([8; 32]),
                            from_above: vec![1; 150],
                            parts: Hash([9; 32]),
                        },
                    ),
                ],
            },
            Msg::RecordRequest {
                at: at(),
                root: Hash([3; 32]),
                re: u32::MAX,
                keys: vec![
                    LeafKey::Object(ObjectId::from_u128(5)),
                    LeafKey::Table(1),
                    LeafKey::Object(ObjectId::from_u128(u128::MAX)),
                    LeafKey::Config,
                    LeafKey::Placed(ObjectId::from_u128(5)),
                    LeafKey::Rows { table: 10, id: ObjectId::from_u128(6) },
                ],
            },
            Msg::RecordReply {
                at: at(),
                root: Hash([4; 32]),
                re: 9,
                part: Part { i: 0, of: MAX_PARTS },
                records: vec![Carried {
                    key: LeafKey::Object(ObjectId::from_u128(5)),
                    bytes: Bytes::from_static(&[9, 9, 9]),
                }],
                large: vec![Large { key: LeafKey::Table(4), len: 5 << 20, hash: Hash([2; 32]) }],
                blobs: vec![Bytes::from_static(b"a name"), Bytes::from(vec![7; 300])],
                named: vec![
                    Named { key: LeafKey::Object(ObjectId::from_u128(5)), hash: Hash([5; 32]), len: MAX_BLOB },
                    Named { key: LeafKey::Table(4), hash: Hash([6; 32]), len: 257 },
                ],
            },
            Msg::BlobRequest {
                at: at(),
                root: Hash([11; 32]),
                wants: vec![
                    (LeafKey::Object(ObjectId::from_u128(5)), Hash([5; 32])),
                    (LeafKey::Table(4), Hash([6; 32])),
                ],
            },
            Msg::BlobReply { at: at(), root: Hash([12; 32]), blobs: vec![Bytes::from(vec![1; 257])] },
            Msg::PieceRequest { at: at(), root: Hash([13; 32]), key: LeafKey::Table(4), first: 3, count: 16 },
            Msg::PieceReply {
                at: at(),
                root: Hash([14; 32]),
                key: LeafKey::Table(4),
                first: 3,
                pieces: vec![Bytes::from(vec![2; 40]), Bytes::from_static(b"end")],
            },
            Msg::PhysicsRequest { at: at(), root: Hash([5; 32]) },
            Msg::PhysicsReply {
                at: at(),
                root: Hash([6; 32]),
                image: PhysicsImage {
                    domain: DomainId(0),
                    frame: Frame(99),
                    global: Hash([7; 32]),
                    bytes: Bytes::from_static(b"img"),
                },
            },
            Msg::GroupsRequest { at: at(), root: Hash([16; 32]), ids: Vec::new() },
            Msg::GroupsRequest {
                at: at(),
                root: Hash([16; 32]),
                ids: vec![ObjectId::from_u128(5), ObjectId::from_u128(u128::MAX)],
            },
            Msg::GroupsReply { at: at(), root: Hash([17; 32]), part: Bytes::from_static(b"groups") },
            Msg::NotHeld { at: at(), root: Hash([8; 32]) },
            Msg::Busy { at: at(), root: Hash([9; 32]), re: 3, retry_after_us: 12_345 },
            // One key of one byte: the decoder's size check must allow it (found by the pacing test).
            Msg::RecordRequest { at: at(), root: Hash([10; 32]), re: 0, keys: vec![LeafKey::Config] },
            // v0.1.3's joiner refresh at n = 2.
            // M2 F5's image at a signed frame.
            Msg::ImageAsk { at: Key::new(LineId(Hash([9; 32])), Frame(1_200)), root: Hash::ZERO, at_least: None },
            Msg::ImageAsk {
                at: Key::new(LineId(Hash([9; 32])), Frame(1_200)),
                root: Hash::ZERO,
                at_least: Some(Frame(1_100)),
            },
            Msg::ImageAt {
                at: Key::new(LineId(Hash([9; 32])), Frame(1_190)),
                root: Hash([15; 32]),
                sig: vec![3; MAX_SIG],
                heads: vec![
                    (
                        ChainHead {
                            chain: ChainId(Hash([11; 32])),
                            author: MemberKey([12; 32]),
                            seq: 7,
                            entry: EntryRef(Hash([13; 32])),
                        },
                        [16; 32],
                    ),
                    (
                        ChainHead {
                            chain: ChainId(Hash([17; 32])),
                            author: MemberKey([18; 32]),
                            seq: 0,
                            entry: EntryRef(Hash([19; 32])),
                        },
                        [20; 32],
                    ),
                ],
                stands: Some(somewhere()),
            },
            Msg::NearRequest {
                at: at(),
                root: Hash([18; 32]),
                re: 5,
                most: 250_000,
                near: Near { at: somewhere(), metres: 16, eighths: Near::ALL },
                paths: vec![
                    TreePath::World,
                    TreePath::Placed { domain: DomainId(0), at: Placed::Cubes(CellKey { level: 3, c: [0, -1, 2] }) },
                ],
            },
            Msg::ThingsRequest {
                at: at(),
                root: Hash([19; 32]),
                re: u32::MAX,
                ids: vec![ObjectId::from_u128(5), ObjectId::from_u128(u128::MAX)],
            },
            Msg::ImageRefused { at: at(), root: Hash::ZERO, why: ImageRefusal::NotHeld },
            Msg::ImageRefused { at: at(), root: Hash::ZERO, why: ImageRefusal::InParts },
            Msg::ImageRefused { at: at(), root: Hash::ZERO, why: ImageRefusal::Busy { retry_after_us: 77 } },
            Msg::ImageRefused { at: at(), root: Hash::ZERO, why: ImageRefusal::NotPresent },
            Msg::ImageRefused { at: at(), root: Hash::ZERO, why: ImageRefusal::NotYet { retry_after_us: 100_000 } },
            Msg::Merging { at: at(), root: Hash::ZERO, rows: vec![] },
            Msg::CellsRequest {
                at: at(),
                root: Hash::ZERO,
                re: 7,
                only_hashes: false,
                old: true,
                far: false,
                zone: Zone {
                    centres: pe_seams::presence::Centres::of(pe_seams::Pos::ORIGIN, -9).expect("a place"),
                    cells: 3,
                },
                cells: vec![
                    CellAsk { cell: CellKey { level: -5, c: [3, -1, 0] }, within: false, have: None },
                    CellAsk { cell: CellKey { level: 2, c: [0, 0, -1] }, within: true, have: Some(Hash([4; 32])) },
                ],
                guessed: vec![ObjectId::from_u128(77)],
                most: 262_144,
            },
            Msg::CellsReply {
                at: at(),
                root: Hash::ZERO,
                re: 7,
                part: Part { i: 0, of: 2 },
                says: vec![
                    Says::Here(Hash([5; 32])),
                    Says::Same,
                    Says::NotWhole,
                    Says::NotKept,
                    Says::NotYet,
                    Says::Older(Frame(77)),
                    Says::Guess(Hash([4; 32])),
                    Says::TooMuch,
                    Says::NoRoom,
                ],
                proof: Some(CellsProof {
                    set: Hash([6; 32]),
                    rest: Hash([7; 32]),
                    acts: vec![(MemberKey([1; 32]), pe_seams::statement::Short([2; 16]))],
                    sig: vec![9; 64],
                }),
                bytes: Bytes::from_static(b"an arrival"),
            },
            Msg::CellsReply {
                at: at(),
                root: Hash::ZERO,
                re: 7,
                part: Part { i: 1, of: 2 },
                says: vec![],
                proof: None,
                bytes: Bytes::new(),
            },
            Msg::Merging { at: at(), root: Hash::ZERO, rows: merge_rows() },
            Msg::CellsRequest {
                at: at(),
                root: Hash::ZERO,
                re: 8,
                only_hashes: false,
                old: false,
                far: true,
                zone: Zone {
                    centres: pe_seams::presence::Centres::of(pe_seams::Pos::ORIGIN, -5).expect("a place"),
                    cells: 0,
                },
                cells: vec![CellAsk { cell: CellKey { level: -5, c: [3, -1, 0] }, within: false, have: None }],
                guessed: vec![],
                most: 0,
            },
            Msg::StoreAsk { at: at(), root: Hash::ZERO, re: 1, since: None, on: None, call: true },
            Msg::QuietAsk {
                at: at(),
                root: Hash([6; 32]),
                re: 3,
                cubes: vec![pe_seams::cubes::EVERYTHING, CellKey { level: -5, c: [3, -1, 0] }],
                cells: vec![CellKey { level: 2, c: [0, 0, -1] }],
            },
            Msg::QuietSays {
                at: at(),
                root: Hash([7; 32]),
                re: 3,
                nodes: vec![(
                    pe_seams::cubes::EVERYTHING,
                    CubeNode { cube: CellKey { level: 2, c: [0, 0, -1] }, cell: Some(Hash([5; 32])), children: vec![] },
                )],
                unsure: vec![CellKey { level: 2, c: [0, 0, -1] }],
            },
            Msg::StoreAsk {
                at: at(),
                root: Hash::ZERO,
                re: 2,
                since: Some(Frame(70)),
                on: Some((Frame(77), CellKey { level: -5, c: [3, -1, 0] })),
                call: false,
            },
            Msg::StoreSays {
                at: at(),
                root: Hash::ZERO,
                re: 2,
                all: true,
                more: false,
                cells: vec![CellIs { cell: CellKey { level: 2, c: [0, 0, -1] }, hash: Hash([3; 32]), sure: true }],
            },
            Msg::Stored {
                at: at(),
                root: Hash::ZERO,
                cells: vec![(CellKey { level: -5, c: [3, -1, 0] }, Hash([4; 32]))],
            },
            Msg::EndedAsk { at: at(), root: Hash::ZERO, entries: vec![EntryRef(Hash([21; 32])); MOST] },
            Msg::EndedTold {
                at: at(),
                root: Hash::ZERO,
                ends: [
                    End::Waiting,
                    End::Applied { settled: Frame(1_250) },
                    End::Refused { settled: Frame(1_251), why: 3, object: None },
                    End::Refused { settled: Frame(1_252), why: 4, object: Some(ObjectId::from_u128(77)) },
                    End::Unknown,
                ]
                .map(|end| (EntryRef(Hash([22; 32])), end))
                .into(),
            },
            Msg::Copies { at: at(), root: Hash::ZERO, got: true, copies: vec![] },
            Msg::Copies {
                at: at(),
                root: Hash::ZERO,
                got: false,
                copies: vec![Offered {
                    cell: CellKey { level: -5, c: [7, -1, 0] },
                    hash: Hash([9; 32]),
                    step: 1 << 40,
                    bytes: Hash([3; 32]),
                }],
            },
            Msg::Stays {
                at: at(),
                root: Hash::ZERO,
                kept: Kept {
                    of: at().frame,
                    parted: (Frame(1 << 33), MemberKey([5; 32])),
                    first: true,
                    against: [MemberKey([6; 32]), MemberKey([7; 32])].into(),
                    cells: [CellKey { level: 1, c: [-3, 0, 2] }, CellKey { level: -4, c: [9; 3] }].into(),
                },
            },
            Msg::PartsAsk { at: at(), root: Hash::ZERO, re: 9, parts: vec![Short([1; 16]), Short([2; 16])] },
            Msg::PartsGiven {
                at: at(),
                root: Hash::ZERO,
                re: 9,
                lens: vec![2, 4],
                bytes: Bytes::from_static(b"a part"),
            },
            Msg::PartsGiven { at: at(), root: Hash::ZERO, re: 9, lens: vec![], bytes: Bytes::new() },
            Msg::Went { at: at(), root: Hash::ZERO, went: None },
            Msg::Went { at: at(), root: Hash::ZERO, went: Some(vec![]) },
            Msg::Went {
                at: at(),
                root: Hash::ZERO,
                went: Some(vec![Reached {
                    disputed: [CellKey { level: 1, c: [-3, 0, 2] }].into(),
                    reached: [CellKey { level: -4, c: [9; 3] }, CellKey { level: 0, c: [1 << 40, 0, -1] }].into(),
                }]),
            },
            Msg::CellsChanged {
                at: at(),
                root: Hash::ZERO,
                cells: vec![CellKey { level: -5, c: [3, -1, 0] }, CellKey { level: 2, c: [0, 0, -1] }],
            },
            Msg::ApartRequest {
                at: at(),
                root: Hash::ZERO,
                re: 3,
                of: MemberKey([8; 32]),
                old: None,
                ask: ApartAsk::Noted,
            },
            Msg::ApartRequest {
                at: at(),
                root: Hash::ZERO,
                re: 5,
                of: MemberKey([8; 32]),
                old: None,
                ask: ApartAsk::Worked,
            },
            Msg::ApartRequest {
                at: at(),
                root: Hash::ZERO,
                re: 6,
                of: MemberKey([8; 32]),
                old: None,
                ask: ApartAsk::Copy { cell: CellKey { level: -5, c: [7, -1, 0] }, hash: Hash([9; 32]) },
            },
            Msg::ApartRequest {
                at: at(),
                root: Hash::ZERO,
                re: 4,
                of: MemberKey([8; 32]),
                old: Some(Frame(700)),
                ask: ApartAsk::Past {
                    to: Frame(999),
                    cubes: vec![(CellKey { level: 1, c: [-3, 0, 2] }, true), (CellKey { level: -4, c: [9; 3] }, false)],
                },
            },
            Msg::ApartReply {
                at: at(),
                root: Hash::ZERO,
                re: 4,
                part: Part { i: 0, of: 2 },
                word: Some(Word::Here(Said {
                    holds: Holds {
                        until: Some(Frame(7)),
                        stopped: true,
                        heads: vec![ChainHead {
                            chain: ChainId(Hash([1; 32])),
                            author: MemberKey([2; 32]),
                            seq: 5,
                            entry: EntryRef(Hash([3; 32])),
                        }],
                        but: vec![HeldRun { chain: ChainId(Hash([1; 32])), from: 2, to: 4, stamp: Frame(3) }],
                    },
                    sig: vec![6; 64],
                })),
                bytes: Bytes::from_static(b"a history"),
            },
            apart_reply(Part { i: 1, of: 2 }, None, b"the rest"),
            apart_reply(Part::ONLY, Some(Word::NotYet), b""),
            apart_reply(Part::ONLY, Some(Word::Not), b""),
        ]
    }

    fn apart_reply(part: Part, word: Option<Word>, bytes: &'static [u8]) -> Msg {
        Msg::ApartReply { at: at(), root: Hash::ZERO, re: 5, part, word, bytes: Bytes::from_static(bytes) }
    }

    #[test]
    fn every_message_round_trips() {
        for m in samples() {
            assert_eq!(Msg::decode(&m.encode().unwrap()), Ok(m));
        }
        // At the limits: a blob at the carried class's cap, a piece at its length, and a record named at `R_MAX`.
        let at_cap = [
            Msg::BlobReply { at: at(), root: Hash::ZERO, blobs: vec![Bytes::from(vec![8; MAX_BLOB])] },
            Msg::PieceReply {
                at: at(),
                root: Hash::ZERO,
                key: LeafKey::Config,
                first: 0,
                pieces: vec![Bytes::from(vec![3; PIECE])],
            },
            Msg::RecordReply {
                at: at(),
                root: Hash::ZERO,
                re: 1,
                part: Part::ONLY,
                records: vec![],
                large: vec![Large { key: LeafKey::Config, len: R_MAX, hash: Hash::ZERO }],
                blobs: vec![Bytes::from(vec![8; MAX_BLOB])],
                named: vec![],
            },
        ];
        for m in at_cap {
            assert_eq!(Msg::decode(&m.encode().unwrap()), Ok(m));
        }
    }

    /// Whoever asks for a history that ends before it begins isn't heard: what looks it up would panic. Red without the check: then it is read
    /// as it is.
    #[test]
    fn nobody_asks_for_a_time_that_ends_before_it_begins() {
        let asks = |to: u64| Msg::ApartRequest {
            at: at(),
            root: Hash::ZERO,
            re: 4,
            of: MemberKey([8; 32]),
            old: None,
            ask: ApartAsk::Past { to: Frame(to), cubes: vec![(CellKey { level: 1, c: [-3, 0, 2] }, true)] },
        };
        let from = at().frame.0;
        for (to, heard) in [(0, false), (from - 1, false), (from, true), (u64::MAX, true)] {
            let m = asks(to);
            let said = if heard { Ok(m.clone()) } else { Err(DecodeError::Tag) };
            assert_eq!(Msg::decode(&m.encode().unwrap()), said, "up to {to}");
        }
    }

    #[test]
    fn pieces_cover_a_record_exactly() {
        assert_eq!((pieces_of(1), piece_len(1, 0), piece_len(1, 1)), (1, 1, 0));
        assert_eq!((pieces_of(PIECE), piece_len(PIECE, 0)), (1, PIECE));
        let len = 3 * PIECE + 5;
        assert_eq!(pieces_of(len), 4);
        assert_eq!((0..4).map(|i| piece_len(len, i)).sum::<usize>(), len);
        assert_eq!(piece_len(len, 3), 5);
        assert_eq!(pieces_of(R_MAX), R_MAX / PIECE);
        assert!(pieces_of(R_MAX) <= MAX_ITEMS, "a whole record fits one piece request's count");
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        for valid in samples().iter().map(|m| m.encode().unwrap().to_vec()) {
            for n in 0..valid.len() {
                let _ = Msg::decode(&valid[..n]);
            }
            for _ in 0..3000 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let mut b = valid.clone();
                let i = (x as usize) % b.len();
                b[i] = (x >> 32) as u8;
                let _ = Msg::decode(&b);
            }
        }
        for _ in 0..10_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let len = (x >> 40) as usize % 300;
            let noise: Vec<u8> = (0..len).map(|k| (x.rotate_left(k as u32) & 0xff) as u8).collect();
            let _ = Msg::decode(&noise);
        }
    }

    #[test]
    fn over_limit_messages_are_refused_not_truncated() {
        let wide = Msg::NodeReply {
            at: at(),
            root: Hash::ZERO,
            re: 0,
            part: Part::ONLY,
            nodes: vec![(
                TreePath::World,
                Node::Inner { prefix: nib(&[]), children: (0..=MAX_CHILDREN as u8).map(|n| (n, Hash::ZERO)).collect() },
            )],
        };
        assert_eq!(wide.encode(), Err(EncodeError::TooMany));
        let many =
            Msg::RecordRequest { at: at(), root: Hash::ZERO, re: 0, keys: vec![LeafKey::Table(1); MAX_ITEMS + 1] };
        assert_eq!(many.encode(), Err(EncodeError::TooMany));
        let entry = EntryRef(Hash([21; 32]));
        let asked = Msg::EndedAsk { at: at(), root: Hash::ZERO, entries: vec![entry; MOST + 1] };
        assert_eq!(asked.encode(), Err(EncodeError::TooMany));
        let told = Msg::EndedTold { at: at(), root: Hash::ZERO, ends: vec![(entry, End::Unknown); 2 * MOST + 1] };
        assert_eq!(told.encode(), Err(EncodeError::TooMany));
        let reply = |large: Vec<Large>, blobs: Vec<Bytes>, named: Vec<Named>| Msg::RecordReply {
            at: at(),
            root: Hash::ZERO,
            re: 0,
            part: Part::ONLY,
            records: vec![],
            large,
            blobs,
            named,
        };
        assert_eq!(reply(vec![], vec![Bytes::from(vec![0; MAX_BLOB + 1])], vec![]).encode(), Err(EncodeError::TooLong));
        let big = Large { key: LeafKey::Config, len: R_MAX + 1, hash: Hash::ZERO };
        assert_eq!(reply(vec![big], vec![], vec![]).encode(), Err(EncodeError::TooLong));
        let named = |i: u8, len: usize| Named { key: LeafKey::Config, hash: Hash([i; 32]), len };
        assert_eq!(reply(vec![], vec![], vec![named(1, MAX_BLOB + 1)]).encode(), Err(EncodeError::TooLong));
        // Each name within the class, but more than `MAX_NAMED` claimed in all.
        let over: Vec<Named> = (0..=MAX_NAMED / MAX_BLOB)
            .map(|i| Named { key: LeafKey::Config, hash: Hash::plain(&i.to_le_bytes()), len: MAX_BLOB })
            .collect();
        assert_eq!(reply(vec![], vec![], over).encode(), Err(EncodeError::TooLong));
        let piece = Msg::PieceReply {
            at: at(),
            root: Hash::ZERO,
            key: LeafKey::Config,
            first: 0,
            pieces: vec![Bytes::from(vec![0; PIECE + 1])],
        };
        assert_eq!(piece.encode(), Err(EncodeError::TooLong));
        let count = MAX_ITEMS as u32 + 1;
        let wide = Msg::PieceRequest { at: at(), root: Hash::ZERO, key: LeafKey::Config, first: 0, count };
        assert_eq!(wide.encode(), Err(EncodeError::TooMany));
    }

    /// The decoder refuses what the encoder would: here, claims past the limits written by a sender that skipped
    /// its own checks.
    #[test]
    fn a_claim_past_the_limits_is_refused_by_the_decoder() {
        let reply = |large: Vec<Large>, named: Vec<Named>| {
            Msg::RecordReply {
                at: at(),
                root: Hash::ZERO,
                re: 0,
                part: Part::ONLY,
                records: vec![],
                large,
                blobs: vec![],
                named,
            }
            .encode()
            .unwrap()
            .to_vec()
        };
        // A large record of length 1, its length field patched to `R_MAX + 1`: the bytes after the header are
        // version, tag, key (40), root (32), the request's number (4), part (8), records count (2), large count (2), key
        // (Config: 1).
        let mut b = reply(vec![Large { key: LeafKey::Config, len: 1, hash: Hash::ZERO }], vec![]);
        let off = 2 + 40 + 32 + 4 + 8 + 2 + 2 + 1;
        b[off..off + 4].copy_from_slice(&(R_MAX as u32 + 1).to_le_bytes());
        assert_eq!(Msg::decode(&b), Err(DecodeError::TooLong));
        // A named blob of length 1, its length (the last four bytes) patched to `MAX_BLOB + 1`.
        let mut b = reply(vec![], vec![Named { key: LeafKey::Config, hash: Hash::ZERO, len: 1 }]);
        let off = b.len() - 4;
        b[off..].copy_from_slice(&(MAX_BLOB as u32 + 1).to_le_bytes());
        assert_eq!(Msg::decode(&b), Err(DecodeError::TooLong));
        // A name of length 0 claims nothing to pull.
        let mut b = reply(vec![], vec![Named { key: LeafKey::Config, hash: Hash::ZERO, len: 1 }]);
        let off = b.len() - 4;
        b[off..].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(Msg::decode(&b), Err(DecodeError::TooLong));
        // A piece longer than `PIECE`.
        let ok = Msg::PieceReply {
            at: at(),
            root: Hash::ZERO,
            key: LeafKey::Config,
            first: 0,
            pieces: vec![Bytes::from_static(b"x")],
        };
        let mut b = ok.encode().unwrap().to_vec();
        let off = b.len() - 5;
        b[off..off + 4].copy_from_slice(&((PIECE as u32) + 1).to_le_bytes());
        b.truncate(off + 4);
        b.extend(std::iter::repeat_n(0u8, PIECE + 1));
        assert_eq!(Msg::decode(&b), Err(DecodeError::TooLong));
    }

    #[test]
    fn a_blob_longer_than_the_carried_class_is_refused_by_the_decoder() {
        let ok = Msg::RecordReply {
            at: at(),
            root: Hash::ZERO,
            re: 0,
            part: Part::ONLY,
            records: vec![],
            large: vec![],
            blobs: vec![Bytes::from_static(b"x")],
            named: vec![],
        };
        let mut b = ok.encode().unwrap().to_vec();
        // The one blob's length field is the 7 bytes before the end (then its byte and the names' count): make it
        // 960 KiB + 1 and append the bytes.
        let off = b.len() - 7;
        b[off..off + 4].copy_from_slice(&((MAX_BLOB as u32) + 1).to_le_bytes());
        b.truncate(off + 4);
        b.extend(std::iter::repeat_n(0u8, MAX_BLOB + 1));
        b.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(Msg::decode(&b), Err(DecodeError::TooLong));
    }

    #[test]
    fn the_largest_blob_is_pe_world_s_carried_class() {
        assert_eq!(MAX_BLOB, pe_world::inline::MAX_CARRIED_BLOB);
    }

    /// pe-world refuses an edit that would take a record past the same `R_max` (world-model.md 6.6), so no honest
    /// record is refused here.
    #[test]
    fn r_max_is_pe_world_s_record_cap() {
        assert_eq!(R_MAX, pe_world::tree::MAX_RECORD_BYTES);
    }

    /// M2 F5: a signature past [`MAX_SIG`] is refused by both ends, and an unknown refusal is no message.
    #[test]
    fn an_image_offer_s_signature_is_capped_and_a_refusal_s_reason_known() {
        let long = Msg::ImageAt { at: at(), root: Hash::ZERO, sig: vec![1; MAX_SIG + 1], heads: vec![], stands: None };
        assert_eq!(long.encode(), Err(EncodeError::TooLong));
        let mut b = Msg::ImageAt { at: at(), root: Hash::ZERO, sig: vec![1; MAX_SIG], heads: vec![], stands: None }
            .encode()
            .unwrap()
            .to_vec();
        // The signature's length field, just after the head: one more than the cap, and the bytes to match.
        let off = 2 + 32 + 8 + 32;
        b[off..off + 4].copy_from_slice(&(MAX_SIG as u32 + 1).to_le_bytes());
        b.insert(off + 4, 1);
        assert_eq!(Msg::decode(&b), Err(DecodeError::TooLong));
        let mut r =
            Msg::ImageRefused { at: at(), root: Hash::ZERO, why: ImageRefusal::NotPresent }.encode().unwrap().to_vec();
        *r.last_mut().unwrap() = 5;
        assert_eq!(Msg::decode(&r), Err(DecodeError::Tag));
    }

    #[test]
    fn a_huge_count_is_refused_without_allocating() {
        let mut b = vec![VERSION, 2];
        b.extend_from_slice(&[0; 32 + 8 + 32]);
        b.extend_from_slice(&u16::MAX.to_le_bytes());
        assert!(Msg::decode(&b).is_err());
    }
}

//! Resolved edits to pe-world's edit payload (api.md 9.2 steps 2-4, 11 S1): the `Transaction` the simulation thread
//! submits, with this API's versions as `ObjectVersion` preconditions and each `Copy` carrying the size resolved.
//!
//! Mapped: the preconditions, `delete`, `reparent`, `duplicate`, `set` of plain fields encoded through the schema
//! (numbers, bools, object refs, member keys, entry ids, hashes, and fixed-length lists of them; a link to an object the
//! change makes is a `SetLink`), `add` (a whole row:
//! zeros, then the fields given), `remove` on an existing object's row (by its instance tag), and `create`: a
//! `Name` row (its text a blob, returned for the store) and whole component rows, or, from a template, a `Copy` of
//! it, then the name and per-field sets on the copy. Not yet: blob fields, `Transform.position` (converted op by op
//! against the state at that op, api.md 4.4), `Transform` in an add or create, a `remove` of a row this change
//! adds, and `code`. Those fail the call as `internal`
//! "not yet", so nothing is ever sent wrong.

use std::collections::BTreeMap;
use std::sync::Arc;

use pe_core::{Offset, Pos};
use pe_seams::world_api::{
    ApiError, ErrorCode, FieldDiff, Json, MemberId, ObjRef, ObjectBrief, ObjectId, Refusal, RefusalCode, Version,
};
use pe_sim::{FieldKind, LinkType};
use pe_world::components::{BuiltinMesh, Collider, RigidBody, ids};
use pe_world::default_body::{self, Conflict, Made, Said};
use pe_world::edit::{Actor, AssetTarget, Op, Precondition, Row, Target, Transaction};
use pe_world::{BlobRef, WorldSnapshot};

use crate::links;
use crate::names::Names;
use crate::ports::LinkOn;
use crate::resolve::{Obj, ROp, Resolved, Script, asset_text};
use crate::world::{WorldView, parse_version};

fn target(o: Obj) -> Target {
    match o {
        Obj::Existing(id) => Target::Existing(id.into()),
        Obj::New(k) => Target::New(k),
    }
}

fn refusal(code: RefusalCode, message: impl Into<String>) -> Box<Refusal> {
    Box::new(Refusal {
        code,
        message: message.into(),
        op: None,
        object: None,
        field: None,
        read: None,
        now: None,
        winner: None,
        next: None,
        details: None,
    })
}

/// A precondition's version must be one this API gave out (`v:<entry>.<op>`); anything else is refused.
fn version(v: &Version) -> Result<pe_seams::Version, Box<Refusal>> {
    parse_version(v).ok_or_else(|| {
        refusal(
            RefusalCode::Invalid,
            format!("{:?} is not a version this world gave out; read the object again, or use \"any\".", v.0),
        )
    })
}

fn not_yet(i: usize, what: &str) -> Unmapped {
    Unmapped::Failed(ApiError::new(ErrorCode::Internal, format!("Op {i}: {what} isn't wired to the world yet.")))
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    let mut out = [0u8; 32];
    for (k, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * k..2 * k + 2], 16).ok()?;
    }
    Some(out)
}

/// One element of a field, little-endian as pe-world stores it; `Err` names what was expected.
fn encode_one(kind: FieldKind, v: &Json) -> Result<Vec<u8>, &'static str> {
    let int = |lo: i128, hi: i128| -> Result<i128, &'static str> {
        let n = v.as_i64().map(i128::from).or_else(|| v.as_u64().map(i128::from)).ok_or("an integer")?;
        if n < lo || n > hi { Err("an integer in the field's range") } else { Ok(n) }
    };
    let float = || v.as_f64().filter(|x| x.is_finite()).ok_or("a finite number");
    Ok(match kind {
        FieldKind::U8 => vec![int(0, u8::MAX as i128)? as u8],
        FieldKind::U16 => (int(0, u16::MAX as i128)? as u16).to_le_bytes().to_vec(),
        FieldKind::U32 => (int(0, u32::MAX as i128)? as u32).to_le_bytes().to_vec(),
        FieldKind::U64 => (int(0, u64::MAX as i128)? as u64).to_le_bytes().to_vec(),
        FieldKind::I8 => vec![int(i8::MIN as i128, i8::MAX as i128)? as i8 as u8],
        FieldKind::I16 => (int(i16::MIN as i128, i16::MAX as i128)? as i16).to_le_bytes().to_vec(),
        FieldKind::I32 => (int(i32::MIN as i128, i32::MAX as i128)? as i32).to_le_bytes().to_vec(),
        FieldKind::I64 => (int(i64::MIN as i128, i64::MAX as i128)? as i64).to_le_bytes().to_vec(),
        FieldKind::F32 => {
            let x = float()? as f32;
            if !x.is_finite() {
                return Err("a number within f32's range");
            }
            x.to_le_bytes().to_vec()
        }
        FieldKind::F64 => float()?.to_le_bytes().to_vec(),
        FieldKind::Bool => vec![v.as_bool().ok_or("true or false")? as u8],
        FieldKind::ObjectRef => {
            let id: pe_core::ObjectId = match v {
                Json::Null => pe_core::ObjectId::from_u128(0),
                Json::String(t) => ObjectId::parse(t).ok_or("an object id (o:...) or null")?.into(),
                _ => return Err("an object id (o:...) or null"),
            };
            // pe-world reads the field with bytemuck, so write the id's own byte layout.
            bytemuck::bytes_of(&id).to_vec()
        }
        FieldKind::MemberKey => {
            let t = v.as_str().ok_or("a member id (m:...)")?;
            let m = MemberId::parse(t).ok_or("a member id (m:...)")?;
            m.0.to_vec()
        }
        FieldKind::EntryRef => {
            let t = v.as_str().ok_or("an entry id (e:...)")?;
            pe_seams::world_api::EntryId::parse(t).ok_or("an entry id (e:...)")?.0.to_vec()
        }
        FieldKind::Hash => hex32(v.as_str().ok_or("64 hex digits")?).ok_or("64 hex digits")?.to_vec(),
        FieldKind::BlobRef | FieldKind::SimBlobRef | FieldKind::Pos => return Err("not yet"),
    })
}

/// The component names on one target object: the frame's names and the scripts attached to it, those an earlier op of
/// this change attaches or detaches included (`crate::names`; ruling).
struct On<'a> {
    names: &'a Names,
    attached: Vec<pe_world::script::AssetId>,
    /// The change itself, whose `$name`s a link may hold.
    change: &'a Resolved,
}

impl On<'_> {
    /// The component `name` names on the object, or the refusal's text.
    fn desc<'s>(&self, snap: &'s WorldSnapshot, name: &str) -> Result<&'s pe_sim::ComponentDesc, String> {
        let c = self.names.resolve_on(&self.attached, name).map_err(|e| e.message(name))?;
        snap.component_desc(c).ok_or_else(|| format!("There is no component {name:?}."))
    }

    /// What the text of a link names: an object by id, or one this change makes by its `$name`, before or after the op
    /// (world-model.md 7.1: `SetLink`). `None`: neither.
    fn link(&self, text: &str) -> Option<Result<Target, (RefusalCode, String)>> {
        if !text.starts_with('$') {
            return ObjectId::parse(text).map(|o| Ok(Target::Existing(o.into())));
        }
        Some(match self.change.refs.get(text) {
            Some(k) => Ok(Target::New(*k)),
            None if self.change.script_refs.contains_key(text) => {
                Err((RefusalCode::Invalid, format!("{text} is a script this change creates, not an object.")))
            }
            None => Err((RefusalCode::InChange, format!("it names {text}, which this change doesn't create."))),
        })
    }

    /// Whether `key` is the engine's `Name.text`, which takes the name as a string (api.md 5.3).
    fn is_name_text(&self, snap: &WorldSnapshot, key: &str) -> bool {
        key.split_once('.').is_some_and(|(comp, field)| field == "text" && self.is_name(snap, comp))
    }

    /// Whether component `comp` resolves to the engine's `Name`.
    fn is_name(&self, snap: &WorldSnapshot, comp: &str) -> bool {
        let name = snap.component("Name").map(|d| d.id());
        self.desc(snap, comp).is_ok_and(|d| Some(d.id()) == name)
    }

    /// `key` (`Component.field`) with the engine's Transform named `Transform`, if its component resolves to it.
    fn is_transform(&self, snap: &WorldSnapshot, key: &str) -> Option<String> {
        let (comp, field) = key.split_once('.')?;
        let d = self.desc(snap, comp).ok()?;
        (d.id() == pe_sim::ComponentId::TRANSFORM).then(|| format!("Transform.{field}"))
    }
}

/// A blob field's value (see [`set_field`]): its reference, with its bytes put in `carry`, or why not. The bytes given
/// for a field that takes a file are the file's own: they go in as its manifest and its chunks (`pe_world::file`), without
/// what a picture says about whoever took it (`pe_world::private`).
fn blob_value(
    snap: &WorldSnapshot,
    key: &str,
    f: &pe_sim::FieldDesc,
    v: &Json,
    carry: &mut Carry,
) -> Result<BlobRef, String> {
    use pe_world::file::{self, MAX_FILE, Manifest};
    use pe_world::private::Told;
    let forms = || format!("{key} takes {}.", links::blob_forms(f));
    // A drawn mesh may be a built-in one, by name.
    if let Some(name) = v.as_str().filter(|_| f.link == Some(LinkType::Mesh)) {
        return links::builtin(name).map(BuiltinMesh::blob).ok_or_else(forms);
    }
    let Some(o) = v.as_object() else { return Err(forms()) };
    let (sim, files) = (f.kind == FieldKind::SimBlobRef, file::takes_files(f));
    let built_in = |r: &BlobRef| f.link == Some(LinkType::Mesh) && BuiltinMesh::named(r).is_some();
    let right = |head: &[u8]| match f.link.and_then(|t| links::wrong_kind(t, head)) {
        Some(why) => Err(format!("{key} {why}.")),
        None => Ok(()),
    };
    let mut keys: Vec<&str> = o.keys().map(String::as_str).collect();
    keys.sort_unstable();
    match keys.as_slice() {
        ["bytes"] => {
            let s = o["bytes"].as_str().ok_or_else(forms)?;
            let bytes =
                base64(s).ok_or_else(|| format!("{key}'s bytes aren't base64 (the standard alphabet, padded)."))?;
            let max = if files { MAX_FILE as usize } else { BLOB_MAX };
            if bytes.len() > max {
                let what = if files { "file" } else { "blob" };
                return Err(format!("A {what} is at most {max} bytes; this one is {}.", bytes.len()));
            }
            let r = BlobRef::of(&bytes);
            if built_in(&r) {
                return Ok(r);
            }
            right(&bytes)?;
            if !files {
                carry.add(r, &bytes, sim);
                return Ok(r);
            }
            let parts = pe_world::BlobStore::default();
            let (r, _, told) = file::take_in_told(&mut &bytes[..], &parts).map_err(|e| match e {
                file::FileError::Unclear => format!(
                    "{key}: that picture can't be read to its end, so what it may say about where and by whom it was made \
                     can't be taken out. Save it anew and give that."
                ),
                _ => forms(),
            })?;
            if matches!(told, Told::MayTell | Told::Unlooked) {
                carry.may_tell.push(key.to_string());
            }
            let manifest = parts.get(&r).expect("just made");
            let m = Manifest::decode(&manifest, MAX_FILE).expect("just made");
            carry.chunks.extend(m.chunks().map(|c| parts.get(&c).expect("just made").to_vec()));
            carry.add(r, &manifest, sim);
            Ok(r)
        }
        ["hash", "len"] => {
            let hash = o["hash"].as_str().and_then(hex32).ok_or_else(forms)?;
            let len = o["len"].as_u64().ok_or_else(forms)?;
            let r = BlobRef { hash, len };
            if built_in(&r) {
                return Ok(r);
            }
            let Some(bytes) = snap.blob(&r).filter(|_| !r.is_none()) else {
                return Err(format!(
                    "This machine doesn't hold blob {} ({len} B), so no other member could fetch it; give its bytes instead.",
                    o["hash"].as_str().unwrap_or_default()
                ));
            };
            if files {
                let m = Manifest::decode(&bytes, MAX_FILE).ok_or_else(|| {
                    format!("{key} takes a file, and that blob isn't one; give the file's bytes instead.")
                })?;
                match m.chunks().next().map(|c| snap.blob(&c)) {
                    // Its bytes aren't all here yet: another member has them, and the field draws or plays nothing if
                    // they turn out to be of another kind.
                    Some(None) => carry.unchecked.push(key.to_string()),
                    Some(Some(head)) => right(&head)?,
                    None => right(&[])?,
                }
            } else {
                right(&bytes)?;
            }
            carry.add(r, &bytes, sim);
            Ok(r)
        }
        _ => Err(forms()),
    }
}

/// Standard base64 (RFC 4648 4), padded, with no whitespace, and the bits padding drops zero, so each byte string
/// has one encoding: `None` for anything else.
fn base64(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if !b.len().is_multiple_of(4) {
        return None;
    }
    let val = |c: u8| -> Option<u32> {
        Some(u32::from(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        }))
    };
    let quads = b.len() / 4;
    let mut out = Vec::with_capacity(quads * 3);
    for (k, q) in b.chunks(4).enumerate() {
        let pad = q.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && k + 1 != quads) {
            return None;
        }
        let mut n = 0u32;
        for &c in &q[..4 - pad] {
            n = (n << 6) | val(c)?;
        }
        n <<= 6 * pad as u32;
        let three = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
        if (pad == 1 && three[2] != 0) || (pad == 2 && three[1] != 0) {
            return None;
        }
        out.extend_from_slice(&three[..3 - pad]);
    }
    Some(out)
}

/// Whether `name` is written as the engine's Transform (bare or qualified): for [`Dirty`], which only needs to know
/// that a placement may change (a bare name a script also declares is refused when it maps).
fn transform_name(name: &str) -> bool {
    name == "Transform" || name == "Transform@engine"
}

/// The blobs one change writes (W7, blobs.md; api.md 5.3): every reference with its bytes, which go into this
/// machine's store before the entry is submitted, and which of them a simulation field holds, so those over 256 B ride
/// in the entry as carried blobs ([`inline_with`]).
#[derive(Debug, Default)]
struct Carry {
    refs: Vec<BlobRef>,
    bytes: Vec<Vec<u8>>,
    sim: std::collections::BTreeSet<BlobRef>,
    /// The chunks of the files it brings (`pe_world::file`): into this machine's store with the rest, but no row names
    /// them, so they are in neither list above and never in the entry. The other members fetch them.
    chunks: Vec<Vec<u8>>,
    /// The fields given a file this machine hasn't got the bytes of, so nobody checked what kind it is.
    unchecked: Vec<String>,
    /// The fields given a file that may still say who made it, when and where.
    may_tell: Vec<String>,
    /// The links set to an object that must have a component when the change is done.
    needs: Vec<Need>,
}

/// A link of field `key`, set by resolved op `op`, to `to`, which must have `component`.
#[derive(Debug)]
struct Need {
    op: usize,
    key: String,
    to: Target,
    component: pe_sim::ComponentId,
}

impl Carry {
    fn add(&mut self, r: BlobRef, bytes: &[u8], sim: bool) {
        if !self.refs.contains(&r) {
            self.refs.push(r);
            self.bytes.push(bytes.to_vec());
        }
        if sim {
            self.sim.insert(r);
        }
    }
}

/// The longest blob the API writes (W7, blobs.md 4): the longest the other members fetch (`pe_blobs::MAX_BLOB`), 16
/// MiB less a `Have`'s 42-byte header, so every blob a change names can be fetched.
pub const BLOB_MAX: usize = 16 * 1024 * 1024 - 42;

/// `Component.field` = `v` as pe-world's `SetField` on `id`, or, where `v` names an object this change makes, one
/// `SetLink` for each of the field's links.
fn set_field(
    snap: &WorldSnapshot,
    on: &On,
    i: usize,
    id: Target,
    key: &str,
    v: &Json,
    carry: &mut Carry,
) -> Result<Vec<Op>, Unmapped> {
    let bad = |message: String| {
        let mut f = refusal(RefusalCode::Invalid, message);
        f.op = Some(i as u32);
        f.field = Some(key.to_string());
        if let Target::Existing(o) = id {
            f.object = snap.info(o).map(|x| ObjectBrief { id: o.into(), name: x.name.unwrap_or_default() });
        }
        Unmapped::Refused(f)
    };
    let (comp, field) = key.split_once('.').ok_or_else(|| bad(format!("{key:?} isn't Component.field.")))?;
    let desc = on.desc(snap, comp).map_err(bad)?;
    let transform = desc.id() == pe_sim::ComponentId::TRANSFORM;
    // Rotations are written as the stored quaternion, from either form (api.md 4.4).
    if transform && (field == "rotation_deg" || field == "rotation_quat") {
        let n: Option<Vec<f64>> = v.as_array().and_then(|a| a.iter().map(Json::as_f64).collect());
        let q = match (field, n.as_deref()) {
            ("rotation_deg", Some(&[x, y, z])) if [x, y, z].iter().all(|f| f.is_finite()) => {
                crate::world::quat_from_euler_deg([x, y, z])
            }
            ("rotation_quat", Some(&[x, y, z, w])) => {
                let l = (x * x + y * y + z * z + w * w).sqrt();
                if !(l.is_finite() && l > 1e-6) {
                    return Err(bad(format!("{key} must not be zero.")));
                }
                [x / l, y / l, z / l, w / l].map(|c| c as f32)
            }
            ("rotation_deg", _) => return Err(bad(format!("{key} takes [x, y, z] in degrees."))),
            _ => return Err(bad(format!("{key} takes [x, y, z, w]."))),
        };
        return set_field(snap, on, i, id, "Transform@engine.rot", &serde_json::json!(q), carry);
    }
    if transform && (field == "pos" || field == "chunk") {
        return Err(bad("Set Transform.position, in a named frame, rather than the stored pos and chunk.".into()));
    }
    let (index, f) = desc
        .fields()
        .iter()
        .enumerate()
        .find(|(_, f)| f.name == field && !f.name.starts_with('_'))
        .ok_or_else(|| bad(format!("{comp} has no field {field:?}.")))?;
    // A blob field (an asset's content: a mesh, a hull, a material; api.md 5.3, W7) takes `null` for none, its
    // default; `{"bytes": base64}`, whose bytes go into this machine's store; `{"hash", "len"}`, a blob the store
    // already holds, as a query shows it, so a query's output can be given back as it is; or, for a drawn mesh, the name
    // of a built-in one. A machine names only blobs it holds, so the other members can fetch them from it (blobs.md 2).
    if matches!(f.kind, FieldKind::BlobRef | FieldKind::SimBlobRef) {
        let value = if v.is_null() {
            vec![0u8; f.kind.size() as usize * f.count as usize]
        } else if f.count != 1 {
            return Err(bad(format!("{key} is a list of blobs, which the API can't set yet; give null for none.")));
        } else {
            let r = blob_value(snap, key, f, v, carry).map_err(bad)?;
            let mut value = r.hash.to_vec();
            value.extend_from_slice(&r.len.to_le_bytes());
            value
        };
        return Ok(vec![Op::SetField { id, component: desc.id(), instance: 0, field: index as u16, value }]);
    }
    // A colour field takes a colour, never a bare list (api.md 4.4; ruling).
    if f.color.is_some() {
        let c = crate::colour::encode(v, f.count as usize).map_err(|why| bad(format!("{key}: {why}")))?;
        let value = c.iter().flat_map(|x| x.to_le_bytes()).collect();
        return Ok(vec![Op::SetField { id, component: desc.id(), instance: 0, field: index as u16, value }]);
    }
    // A shader, by its id or by the $name of the one this change commits, whose id nobody knows yet.
    if f.link == Some(LinkType::Shader) {
        let forms =
            || bad(format!("{key} takes a shader's id (a:...), the $name of one this change commits, or null."));
        let (component, field) = (desc.id(), index as u16);
        let asset = match v {
            Json::Null => [0; 32],
            Json::String(name) if name.starts_with('$') => {
                let of = |k: &u32| {
                    let it = |o: &ROp| matches!(o, ROp::Shader { script: Script::New(n), .. } if n == k);
                    on.change.ops.iter().any(it).then_some(AssetTarget::New(*k))
                };
                let Some(to) = on.change.script_refs.get(name).and_then(of) else {
                    let mut e = bad(format!("{key}: it names {name}, a shader this change doesn't commit."));
                    if let Unmapped::Refused(r) = &mut e {
                        r.code = RefusalCode::InChange;
                    }
                    return Err(e);
                };
                return Ok(vec![Op::SetAsset { id, component, instance: 0, field, to }]);
            }
            Json::String(a) => crate::resolve::parse_asset(a).ok_or_else(forms)?,
            _ => return Err(forms()),
        };
        return Ok(vec![Op::SetField { id, component, instance: 0, field, value: asset.to_vec() }]);
    }
    let items: Vec<&Json> = match (f.count, v) {
        (1, v) => vec![v],
        (n, Json::Array(a)) if a.len() == n as usize => a.iter().collect(),
        (n, _) => return Err(bad(format!("{key} takes a list of {n} values."))),
    };
    if f.link == Some(LinkType::Material) {
        let to = items.iter().filter_map(|v| on.link(v.as_str()?)?.ok());
        carry.needs.extend(to.map(|to| Need { op: i, key: key.to_string(), to, component: ids::MATERIAL }));
    }
    // A row's bytes can't say "the object this change makes", so a field that names one is set link by link, all of its
    // links alike: none of them is then written twice.
    if f.kind == FieldKind::ObjectRef && items.iter().any(|v| v.as_str().is_some_and(|s| s.starts_with('$'))) {
        let (component, field) = (desc.id(), index as u16);
        return (0u32..)
            .zip(items)
            .map(|(element, v)| {
                let to = match v {
                    Json::Null => Target::Root,
                    v => (v.as_str().and_then(|s| on.link(s)))
                        .ok_or_else(|| bad(format!("{key} takes {}.", links::object_forms(f))))?
                        .map_err(|(code, why)| {
                            let mut f = bad(format!("{key}: {why}"));
                            if let Unmapped::Refused(r) = &mut f {
                                r.code = code;
                            }
                            f
                        })?,
                };
                Ok(Op::SetLink { id, component, instance: 0, field, element, to })
            })
            .collect();
    }
    let mut bytes = Vec::with_capacity(f.kind.size() as usize * items.len());
    for it in items {
        match encode_one(f.kind, it) {
            Ok(b) => bytes.extend(b),
            Err("not yet") => return Err(not_yet(i, &format!("setting {key} (a blob or position field)"))),
            Err(_) if f.kind == FieldKind::ObjectRef => {
                return Err(bad(format!("{key} takes {}.", links::object_forms(f))));
            }
            Err(want) => return Err(bad(format!("{key} takes {want}."))),
        }
    }
    Ok(vec![Op::SetField { id, component: desc.id(), instance: 0, field: index as u16, value: bytes }])
}

/// What earlier ops of the same change do to placements, so a position is never converted against a frame they
/// change (@chunks-reviewer's Medium on 6f508e18). Positions convert against the base snapshot (api.md 4.4), so a
/// write whose frame, or `relative_to` object, an earlier op moves or re-frames is `not_yet` rather than wrong.
#[derive(Default)]
struct Dirty {
    /// Objects whose Transform an earlier op writes, adds or removes, or which it re-parents.
    moved: std::collections::HashSet<(bool, u128)>,
    /// Objects whose frame an earlier op changes: re-parented, or gaining or losing a Transform.
    reframed: std::collections::HashSet<(bool, u128)>,
}

/// Attaches and detaches by target ([`tkey`]), in op order.
/// Rows a change has added (`true`) or removed so far, by target key and component (api.md 5.3's `add` check).
type RowsNow = std::collections::HashMap<((bool, u128), pe_sim::ComponentId), bool>;
type Tagged = std::collections::HashMap<(bool, u128), Vec<([u8; 32], bool)>>;

fn tkey(t: Target) -> Option<(bool, u128)> {
    match t {
        Target::Existing(o) => Some((false, o.to_u128())),
        Target::New(k) => Some((true, u128::from(k))),
        Target::Root => None,
    }
}

impl Dirty {
    /// `o` or any of its ancestors in the base snapshot is moved earlier in the change.
    fn chain_moved(&self, snap: &WorldSnapshot, o: pe_core::ObjectId) -> bool {
        std::iter::successors(Some(o), |x| snap.parent(*x)).any(|a| self.moved.contains(&(false, a.to_u128())))
    }

    /// `o` or any of its ancestors in the base snapshot is re-framed earlier in the change.
    fn chain_reframed(&self, snap: &WorldSnapshot, o: pe_core::ObjectId) -> bool {
        std::iter::successors(Some(o), |x| snap.parent(*x)).any(|a| self.reframed.contains(&(false, a.to_u128())))
    }

    fn note(&mut self, op: &ROp) {
        let mut mark = |t: &Obj, reframe: bool| {
            if let Some(k) = tkey(target(*t)) {
                self.moved.insert(k);
                if reframe {
                    self.reframed.insert(k);
                }
            }
        };
        match op {
            ROp::Reparent { target: t, .. } => mark(t, true),
            ROp::Set { target: t, fields }
                if fields.keys().any(|k| k.split_once('.').is_some_and(|(c, _)| transform_name(c))) =>
            {
                mark(t, false)
            }
            ROp::Add { target: t, component, .. } | ROp::Remove { target: t, component }
                if transform_name(component) =>
            {
                mark(t, true)
            }
            _ => {}
        }
    }
}

/// The nearest ancestor of `id` with a `Transform`: its frame (pe-sim), or `None` for a root placement.
fn frame_of(snap: &WorldSnapshot, id: pe_core::ObjectId) -> Option<pe_core::ObjectId> {
    let mut at = snap.parent(id);
    while let Some(p) = at {
        if snap.components_on(p).contains(&pe_sim::ComponentId::TRANSFORM) {
            return Some(p);
        }
        at = snap.parent(p);
    }
    None
}

/// Where an object sits for a position write: its frame (`None`: a root placement) and its parent in the base
/// snapshot, where the walk for earlier ops starts. A new object's parent is its create's or copy's (@chunks-reviewer's
/// Low on c783ed96: walking from the frame misses a Transform-less parent in between).
#[derive(Clone, Copy)]
struct Place {
    frame: Option<pe_core::ObjectId>,
    parent: Option<pe_core::ObjectId>,
}

/// Three finite numbers.
fn num3(j: Option<&Json>) -> Option<[f64; 3]> {
    let a = j?.as_array()?;
    let v: Vec<f64> = a.iter().map(Json::as_f64).collect::<Option<_>>()?;
    <[f64; 3]>::try_from(v).ok().filter(|x| x.iter().all(|f| f.is_finite()))
}

/// `Transform.position` = `v` on `id` (api.md 4.4), as pe-world field writes carrying the frame-relative value: a
/// child's `pos` in its frame, or a root's exact `chunk` and `pos`. `place` is `id`'s frame and parent. The
/// value is an exact `{"pos": {"chunk": ["i", "j", "k"], "offset": [x, y, z]}}`, or `{"relative_to": f, "offset":
/// [x, y, z]}` with `f` one of `"parent"` (the default; refused for a root), an object or `"me"` (in its space:
/// rotation and scale applied, the inverse of what a query reports), or `"world_origin"`. Converted here, on the
/// author's machine, with pe-sim's own `compose` and `local_in`.
fn set_position(
    view: &WorldView,
    snap: &WorldSnapshot,
    i: usize,
    id: Target,
    place: Place,
    v: &Json,
    dirty: &Dirty,
) -> Result<Vec<Op>, Unmapped> {
    use pe_sim::transform::{POS_LIMIT, ROOT_CHUNK_LIMIT};
    let frame = place.frame;
    use pe_sim::{Transform, WorldTransform};
    let bad = |message: String| {
        let mut f = refusal(RefusalCode::Invalid, message);
        f.op = Some(i as u32);
        f.field = Some("Transform.position".into());
        if let Target::Existing(o) = id {
            f.object = snap.info(o).map(|x| ObjectBrief { id: o.into(), name: x.name.unwrap_or_default() });
        }
        Unmapped::Refused(f)
    };
    let range = || bad("That position is outside the world's range.".into());
    if let Target::Existing(o) = id
        && !snap.components_on(o).contains(&pe_sim::ComponentId::TRANSFORM)
    {
        let name = snap.name(o).unwrap_or_else(|| "This object".into());
        return Err(bad(format!("{name} has no Transform; add one first.")));
    }
    let desc = snap.component("Transform").ok_or_else(|| bad("The world has no Transform component.".into()))?;
    let index = |n: &str| desc.fields().iter().position(|f| f.name == n).map(|x| x as u16);
    let (Some(chunk_i), Some(pos_i)) = (index("chunk"), index("pos")) else {
        return Err(bad("This world's Transform has no chunk and pos.".into()));
    };
    let unit = |pos: [f64; 3]| Transform { chunk: [0; 3], pos, rot: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3], _pad: 0 };
    enum Want {
        /// An offset in `id`'s own frame, as stored.
        Local([f64; 3]),
        World(Pos),
    }
    let want = if let Some(p) = v.get("pos") {
        let chunk: Option<Vec<i64>> = p
            .get("chunk")
            .and_then(Json::as_array)
            .and_then(|a| a.iter().map(|c| c.as_str().and_then(|s| s.parse().ok()).or_else(|| c.as_i64())).collect());
        let (Some(chunk), Some(offset)) = (chunk.and_then(|c| <[i64; 3]>::try_from(c).ok()), num3(p.get("offset")))
        else {
            return Err(bad(
                "An exact pos is {\"chunk\": [\"i\", \"j\", \"k\"], \"offset\": [x, y, z]} (chunk indices as strings)."
                    .into(),
            ));
        };
        Want::World(Pos::at_chunk(chunk).and_then(|c| c.checked_add(Offset(offset))).map_err(|_| range())?)
    } else {
        let Some(off) = num3(v.get("offset")) else {
            return Err(bad(
                "A position is {\"relative_to\": frame, \"offset\": [x, y, z]} or an exact {\"pos\": ...}.".into(),
            ));
        };
        match v.get("relative_to").and_then(Json::as_str).unwrap_or("parent") {
            "parent" => match frame {
                Some(_) => Want::Local(off),
                None => {
                    let name = match id {
                        Target::Existing(o) => snap.name(o).unwrap_or_else(|| "This object".into()),
                        _ => "The new object".into(),
                    };
                    return Err(bad(format!("{name} has no parent; name a frame.")));
                }
            },
            "world_origin" => Want::World(Pos::ORIGIN.checked_add(Offset(off)).map_err(|_| range())?),
            r if r.starts_with('$') => {
                return Err(not_yet(i, "a position relative to an object made in this change"));
            }
            r => {
                let Some(Some(f)) = view.frame_of(&ObjRef(r.into())) else {
                    return Err(bad(format!("relative_to {r:?} names no single object.")));
                };
                if dirty.chain_moved(snap, f) {
                    return Err(not_yet(i, "a position relative to an object an earlier op in this change moves"));
                }
                let fw = snap.world_transform(f).ok_or_else(|| bad(format!("{r} has no place in the world.")))?;
                Want::World(fw.compose(&unit(off)).ok_or_else(range)?.pos)
            }
        }
    };
    // An earlier op that re-frames the object (re-parents it or an ancestor, or adds or removes a Transform on the
    // way) makes any write wrong; one that only moves the frame matters only to a value converted from the world
    // (@chunks-reviewer's optional Low on c783ed96).
    let reframed = tkey(id).is_some_and(|k| dirty.reframed.contains(&k))
        || place.parent.is_some_and(|p| dirty.chain_reframed(snap, p));
    let moved = place.parent.is_some_and(|p| dirty.chain_moved(snap, p));
    if reframed || (moved && matches!(want, Want::World(_))) {
        return Err(not_yet(i, "a position for an object whose frame an earlier op in this change moves or changes"));
    }
    let (chunk, pos) = match (want, frame) {
        (Want::Local(off), _) => ([0; 3], off),
        (Want::World(p), None) => {
            let t = WorldTransform { pos: p, rot: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3] }.local_in(None);
            (t.chunk, t.pos)
        }
        (Want::World(p), Some(f)) => {
            let fw = snap.world_transform(f).ok_or_else(|| bad("Its frame has no place in the world.".into()))?;
            ([0; 3], WorldTransform { pos: p, rot: fw.rot, scale: fw.scale }.local_in(Some(&fw)).pos)
        }
    };
    if pos.iter().any(|x| !x.is_finite() || x.abs() > POS_LIMIT) || chunk.iter().any(|c| c.abs() > ROOT_CHUNK_LIMIT) {
        return Err(range());
    }
    let mut ops = vec![];
    if frame.is_none() {
        let value = chunk.iter().flat_map(|c| c.to_le_bytes()).collect();
        ops.push(Op::SetField { id, component: desc.id(), instance: 0, field: chunk_i, value });
    }
    let value = pos.iter().flat_map(|x| x.to_le_bytes()).collect();
    ops.push(Op::SetField { id, component: desc.id(), instance: 0, field: pos_i, value });
    Ok(ops)
}

/// The refusal of an `add` on a component objects already have (api.md 5.3): each object that has it, with its
/// current values when the object exists, so the caller sees what replacing it would lose.
fn already_has(view: &WorldView, op: u32, hit: &[Obj], component: &str, c: pe_sim::ComponentId) -> Box<Refusal> {
    use crate::ports::Snapshot as _;
    let which = if hit.len() == 1 {
        "The object already has".to_string()
    } else {
        format!("{} objects already have", hit.len())
    };
    let off = |o: ObjectId| view.names().off_alone(view.snapshot(), o.into(), c);
    // A list leaves it out then, so the caller may not know of it.
    let but = if hit.iter().any(|t| matches!(t, Obj::Existing(o) if off(*o))) { ", switched off" } else { "" };
    let mut f = refusal(
        RefusalCode::Invalid,
        format!(
            "{which} a {component:?} component{but}; `add` would replace it, resetting every field not given. Nothing was changed."
        ),
    );
    f.op = Some(op);
    f.field = Some(component.to_string());
    f.next = Some(format!(
        "Use `set` to change some of its fields, or repeat the `add` with `replace: true` to replace the whole {component:?} component."
    ));
    let objects: Vec<Json> = hit
        .iter()
        .map(|t| match t {
            Obj::Existing(o) => {
                let mut j = serde_json::json!({ "id": o.to_string() });
                if let Some(x) = view.info(*o) {
                    j["name"] = Json::String(x.name);
                }
                if off(*o) {
                    j["off"] = Json::Bool(true);
                }
                if let Some(current) = view.fields_by_id(*o, c, &ObjRef("parent".into())) {
                    j["current"] = serde_json::json!(current);
                }
                j
            }
            Obj::New(k) => serde_json::json!({ "new": k }),
        })
        .collect();
    if let Some(Obj::Existing(o)) = hit.first() {
        f.object = view.info(*o).map(|x| ObjectBrief { id: *o, name: x.name });
    }
    f.details = Some(serde_json::json!({ "component": component, "objects": objects }));
    f
}

/// A whole row of `component` for `t`: zeros, then each given field encoded at its offset; and the links to objects this
/// change makes, which are empty in the row and set by their own ops after it.
fn whole_row(
    snap: &WorldSnapshot,
    on: &On,
    i: usize,
    t: Target,
    component: &str,
    fields: &BTreeMap<String, Json>,
    carry: &mut Carry,
) -> Result<(Row, Vec<Op>), Unmapped> {
    let desc = on.desc(snap, component).map_err(|m| {
        let mut f = refusal(RefusalCode::Invalid, m);
        f.op = Some(i as u32);
        Unmapped::Refused(f)
    })?;
    if desc.id() == pe_sim::ComponentId::TRANSFORM {
        return Err(not_yet(i, "a Transform row in an add or create"));
    }
    let (mut writes, mut links) = (Vec::with_capacity(fields.len()), vec![]);
    for (k, v) in fields {
        for op in set_field(snap, on, i, t, &format!("{component}.{k}"), v, carry)? {
            match op {
                Op::SetField { field, value, .. } => {
                    writes.push((desc.fields()[field as usize].offset as usize, value));
                }
                link => links.push(link),
            }
        }
    }
    let put = |mut bytes: Vec<u8>| -> Vec<u8> {
        for (at, value) in &writes {
            bytes[*at..*at + value.len()].copy_from_slice(value);
        }
        bytes
    };
    let given = |f: &str| fields.contains_key(f);
    // One of an object's components given in part is filled from its defaults (api.md 5.3), not from zeros, which switch
    // it off: a body from its kind's (a dynamic one, the kind if none is given, falls, rolls and can be grabbed; a static
    // one can't be grabbed).
    let start = match desc.id() {
        ids::RIGID_BODY if given("kind") => {
            let kind = put(vec![0u8; desc.size()]);
            let kind = u32::from_le_bytes(kind[..4].try_into().expect("a Body starts with its kind"));
            bytemuck::bytes_of(&RigidBody::default_of(kind)).to_vec()
        }
        // A density given for a collider is its own.
        ids::COLLIDER if given("density") && !given("own_density") => {
            bytemuck::bytes_of(&Collider { own_density: 1, ..Collider::default() }).to_vec()
        }
        c => pe_world::components::default_row(c, given).unwrap_or_else(|| desc.new_row()),
    };
    let bytes = put(start);
    Ok((Row { component: desc.id(), instance: 0, bytes }, links))
}

/// One object this change makes, for the physics default (api.md 5.3, `pe_world::default_body`).
struct MadeObj {
    new: u32,
    parent: Target,
    name: String,
    /// The op that made it, for a refusal.
    op: u32,
    shape: Option<u32>,
    said: Said,
}

/// The kind of shape a Collider row makes solid; `None` for one that is switched off, which counts as no collider.
fn solid_kind(row: &Row) -> Option<u32> {
    let c: Collider = bytemuck::try_pod_read_unaligned(&row.bytes).ok()?;
    (c.active != 0).then_some(c.kind)
}

/// `o`'s body, if it has one that is switched on.
pub(crate) fn body_on(snap: &WorldSnapshot, o: pe_core::ObjectId) -> Option<RigidBody> {
    bytemuck::try_pod_read_unaligned::<RigidBody>(snap.raw_row(o, ids::RIGID_BODY)?).ok().filter(|b| b.active != 0)
}

/// The default bodies of the objects `made` (`pe_world::default_body::bodies`), by `new` index, or the refusal of
/// an object turned off under a body.
fn default_bodies(snap: &WorldSnapshot, made: &[MadeObj]) -> Result<Vec<(u32, RigidBody)>, Unmapped> {
    let index: std::collections::HashMap<u32, usize> = made.iter().enumerate().map(|(i, m)| (m.new, i)).collect();
    // One that is switched off counts as absent.
    let has_body = |o: pe_core::ObjectId| body_on(snap, o).is_some();
    let input: Vec<Made> = made
        .iter()
        .map(|m| {
            let (parent, covered) = match m.parent {
                Target::New(p) => match index.get(&p) {
                    Some(&j) => (Some(j), false),
                    // Under an object inside a copied subtree: its own rows decide, and one of the copy's objects
                    // may have a body, so nothing is added by default (the author can give a Body).
                    None => (None, true),
                },
                Target::Existing(o) => {
                    let mut at = Some(o);
                    let mut covered = false;
                    while let Some(x) = at {
                        if has_body(x) {
                            covered = true;
                            break;
                        }
                        at = snap.parent(x);
                    }
                    (None, covered)
                }
                Target::Root => (None, false),
            };
            Made { parent, covered, shape: m.shape, said: m.said }
        })
        .collect();
    match default_body::bodies(&input) {
        Ok(bodies) => Ok(made.iter().zip(bodies).filter_map(|(m, b)| b.map(|b| (m.new, b))).collect()),
        Err(Conflict { off, body }) => {
            let m = &made[off];
            let above = match body {
                Some(j) => {
                    format!("{:?}, which gets a body by default for the shapes this change puts under it", made[j].name)
                }
                None => "an object above it that has a body (or, inside a copy this change makes, may have one)".into(),
            };
            Err(refused_at(
                m.op,
                RefusalCode::Invalid,
                format!(
                    "{:?} turns physics off (\"Body\": null), but its shape would join the body of {above}. Turn \
                     physics off there too, or make {:?} somewhere else (api.md 5.3).",
                    m.name, m.name
                ),
            ))
        }
    }
}

/// The longest name, in UTF-8 bytes (api.md 5.3; ruling): under pe-world's inline class (256 B), so a
/// name's bytes always travel inside the entry that sets it and every machine can show it.
pub const NAME_MAX: usize = 255;
/// The most inline bytes (names, and the manifests of files up to 7 MiB, blobs.md 2a) one change may carry, its undo's
/// included (api.md 5.3; rulings): a folder of eight such songs and more (@coordinator-opus, v0.3.0). pe-world's own cap is twice this, so an undo whose old values grew through a race still fits.
pub const INLINE_MAX: usize = 8 * 1024;
/// The most carried bytes (simulation blobs over 256 B: meshes and hulls, world-model.md 3.4) one change may carry, its
/// undo's included (@coordinator-opus): pe-world's own cap is 960 KiB (`MAX_CARRIED_BYTES`), so an undo
/// whose old values grew through a race still fits.
pub const CARRIED_MAX: usize = 768 * 1024;

/// (Q6) Whether one insert of content whose rows reference `blobs` (each once, with whether a simulation field holds
/// it) fits one change, by the insert's own rules below: every simulation blob travels in the entry
/// (`pe_world::inline::is_carried`), its names' bytes and its carried bytes are within [`INLINE_MAX`] and
/// [`CARRIED_MAX`], and any other blob is one the other members can fetch ([`BLOB_MAX`]). Why not, if not. A caller that knows only the references (a browse list, which says whether a
/// root's copy can be placed) judges by this without the bytes.
pub fn insert_fits(blobs: &[(BlobRef, bool)]) -> Result<(), String> {
    let (mut names, mut carried) = (0u64, 0u64);
    for (b, sim) in blobs {
        if b.is_none() || b.len == 0 {
            continue;
        }
        if !pe_world::inline::is_carried(b, *sim) {
            if *sim || b.len > BLOB_MAX as u64 {
                return Err("a mesh or a file too large for one change".into());
            }
            continue;
        }
        if b.len > pe_world::inline::MAX_INLINE_BLOB as u64 {
            carried += b.len;
        } else {
            names += b.len;
        }
    }
    for (what, n, limit) in [("names", names, INLINE_MAX), ("meshes or hulls", carried, CARRIED_MAX)] {
        if n > limit as u64 {
            return Err(format!("{n} bytes of {what}, more than the {limit} one change may"));
        }
    }
    Ok(())
}

/// The bytes among `blobs` that travel in the entry (world-model.md 3.4, `pe_world::inline::is_carried`): the
/// inline-class ones, and those over 256 B a simulation field holds (`sim`), each once, in ascending order of hash. A
/// display blob over 256 B stays in this machine's store, and the other members fetch it (W7, blobs.md).
pub fn inline_with(blobs: &[Vec<u8>], sim: &std::collections::BTreeSet<BlobRef>) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = blobs
        .iter()
        .filter(|b| {
            let r = BlobRef::of(b);
            pe_world::inline::is_carried(&r, sim.contains(&r))
        })
        .cloned()
        .collect();
    out.sort_by_key(|b| BlobRef::of(b).hash);
    out.dedup_by_key(|b| BlobRef::of(b).hash);
    out
}

/// The bytes of the inline-class blobs among `blobs` (names), each once, in ascending order of hash: the one
/// encoding pe-world takes for `Transaction::inline` (world-model.md 3.4).
pub fn inline_of(blobs: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> =
        blobs.iter().filter(|b| pe_world::inline::is_inline(&BlobRef::of(b))).cloned().collect();
    out.sort_by_key(|b| BlobRef::of(b).hash);
    out.dedup_by_key(|b| BlobRef::of(b).hash);
    out
}

/// A name's rules (api.md 5.1), for a create's name and for every name an insert's content brings.
fn name_ok(op: u32, text: &str) -> Result<(), Unmapped> {
    if text.len() > NAME_MAX {
        return Err(refused_at(
            op,
            RefusalCode::Invalid,
            format!("A name is at most {NAME_MAX} bytes of UTF-8; this one is {}.", text.len()),
        ));
    }
    // An empty text would be a zero-length blob, not pe-world's none, so a reader finds no text; and a `/` would make
    // the object unreachable by path, which addresses by names (api.md 5.1; world-model's review).
    if text.is_empty() || text.contains('/') {
        return Err(refused_at(
            op,
            RefusalCode::Invalid,
            "A name is not empty and has no `/` (paths are made of names).".into(),
        ));
    }
    Ok(())
}

/// The `Name` row for `text`, checked against [`NAME_MAX`], with its bytes added once to the change's blobs.
fn named(
    snap: &WorldSnapshot,
    i: usize,
    op: u32,
    text: &str,
    blob_refs: &mut Vec<BlobRef>,
    blobs: &mut Vec<Vec<u8>>,
) -> Result<Row, Unmapped> {
    name_ok(op, text)?;
    let (row, r) = name_row(snap, i, text)?;
    if !blob_refs.contains(&r) {
        blob_refs.push(r);
        blobs.push(text.as_bytes().to_vec());
    }
    Ok(row)
}

/// The `Name` row for `text`, and the blob it refers to.
fn name_row(snap: &WorldSnapshot, i: usize, text: &str) -> Result<(Row, BlobRef), Unmapped> {
    let desc = snap.component("Name").ok_or_else(|| not_yet(i, "naming (the world has no Name component)"))?;
    let f = desc.fields().iter().find(|f| f.name == "text").ok_or_else(|| not_yet(i, "naming"))?;
    let r = BlobRef::of(text.as_bytes());
    let mut bytes = vec![0u8; desc.size()];
    let at = f.offset as usize;
    bytes[at..at + 32].copy_from_slice(&r.hash);
    bytes[at + 32..at + 40].copy_from_slice(&r.len.to_le_bytes());
    Ok((Row { component: desc.id(), instance: 0, bytes }, r))
}

/// pe-world's payload for one change, and the blob bytes it refers to, which the caller puts in the blob store
/// before the entry is submitted.
#[derive(Debug)]
pub struct WorldEdit {
    pub tx: Transaction,
    pub blobs: Vec<Vec<u8>>,
    /// For each of `tx.ops`, the index of the API transaction's op it came from, to name it in a refusal.
    pub op_of: Vec<u32>,
    /// A recorded inverse (revert): its inline bytes may reach pe-world's cap, not [`INLINE_MAX`], and its own undo
    /// isn't predicted (ruling).
    pub undo: bool,
    /// The fields an `add` with `replace: true` changes on a component the object had, old -> new (api.md 5.3).
    pub replaced: Vec<FieldDiff>,
    /// What its author probably didn't mean, in sentences (`crate::notes`): the outcome's `notes`.
    pub notes: Vec<String>,
}

/// Why a resolved change has no pe-world payload: the change is refused, or the call can't serve it yet.
#[derive(Debug)]
pub enum Unmapped {
    Refused(Box<Refusal>),
    Failed(ApiError),
}

/// pe-world's payload for a resolved change, from `actor`, with values encoded through `snap`'s schema.
/// `me` is the caller's head object, for positions given relative to `"me"`.
pub fn to_world(
    r: &Resolved,
    actor: Actor,
    snap: &Arc<WorldSnapshot>,
    me: Option<ObjectId>,
) -> Result<WorldEdit, Unmapped> {
    to_world_built(r, actor, snap, (me, None), FromSource::default())
}

fn refused_at(op: u32, code: RefusalCode, message: String) -> Unmapped {
    let mut f = refusal(code, message);
    f.op = Some(op);
    Unmapped::Refused(f)
}

/// An `invalid` refusal of op `op`, with what to do about it in `next`.
fn refused_next(op: u32, message: &str, next: &str) -> Unmapped {
    let mut f = refusal(RefusalCode::Invalid, message);
    (f.op, f.next) = (Some(op), Some(next.into()));
    Unmapped::Refused(f)
}

/// The tag of `script`, which attach and detach write (world-model.md 7.9; ruling): its active version's or, while none
/// runs, its idle entry's (logic.md 6.2c). Or why there is none: a voided first version has nothing to wait for.
fn tag_of(snap: &WorldSnapshot, script: &Script, op: u32) -> Result<(pe_sim::ComponentId, [u8; 32]), Unmapped> {
    let a = match script {
        // One this change adds is attached by its own `code` op's tag; without that op it names nothing.
        Script::New(_) => {
            return Err(refused_at(
                op,
                RefusalCode::Invalid,
                "This change doesn't add that script before this.".into(),
            ));
        }
        Script::Existing(a) => a,
    };
    let row = snap.modules().get(a).map(|m| (m.v(), &m.components));
    let Some((v, components)) = row.or_else(|| snap.idle_scripts().get(a).map(|i| (i.v(), &i.components))) else {
        return Err(match snap.pending().get(a) {
            Some(_) => refused_at(
                op,
                RefusalCode::Invalid,
                "The script's first version was voided, so there is nothing to attach: commit it again.".into(),
            ),
            None => refused_at(op, RefusalCode::NotFound, format!("There's no script {}.", asset_text(a))),
        });
    };
    if is_shader(snap, a) {
        let why = "This is a shader. An object uses it through its Material, not by having it attached.";
        return Err(refused_at(op, RefusalCode::Invalid, why.into()));
    }
    let tag = pe_world::script::script_component_id(&v, pe_world::script::TAG_NAME, vec![])
        .filter(|c| components.contains(c))
        .ok_or_else(|| {
            Unmapped::Failed(ApiError::new(ErrorCode::Internal, "The script's tag isn't in its version."))
        })?;
    Ok((tag, *a))
}

/// Said where nothing can read a shader.
pub const NO_SHADERS: &str = "This machine can't read shaders, so it can't commit one.";

/// Whether the world holds `a`'s data for some version: a running one, or an idle entry's.
fn has_data(snap: &WorldSnapshot, a: &pe_world::script::AssetId) -> bool {
    snap.modules().contains_key(a) || snap.idle_scripts().contains_key(a)
}

/// Whether `a` is a player's shader (world-model.md 7.9c).
fn is_shader(snap: &WorldSnapshot, a: &pe_world::script::AssetId) -> bool {
    snap.idle_scripts().get(a).is_some_and(|i| i.kind == pe_world::script::Kind::Shader)
}

/// The name the next version of shader `a` has unless its author gives another: its component's.
pub fn shader_name(snap: &WorldSnapshot, a: &pe_world::script::AssetId) -> Option<String> {
    let i = snap.idle_scripts().get(a)?;
    Some(snap.component_desc(*i.components.first()?)?.name().to_string())
}

/// The refusals of a change's script ops that need no build, run before `apply` builds (a build can take up to the
/// 15 s margin): any while the domain's scripts are held back, an unknown script, a new one in a domain that has no room for it, or an attach or detach with no
/// version to tag, in the world or from a `code` op before it.
pub fn precheck_scripts(r: &Resolved, snap: &WorldSnapshot, by: pe_core::MemberKey) -> Result<(), Unmapped> {
    // The script a `code` op of this change commits while the world holds no data of it: its own tag is the one to write.
    let mut first: Option<Script> = None;
    for (i, op) in r.ops.iter().enumerate() {
        let at = r.op_of.get(i).copied().unwrap_or(i as u32);
        match op {
            ROp::Code { .. } | ROp::Shader { .. } if snap.scripts_held().is_some() => {
                let admin = snap.perms(by).is_some_and(|p| p & pe_world::perm::ADMIN != 0);
                return Err(Unmapped::Refused(Box::new(crate::outcome::scripts_held(Some(at), Some(admin)))));
            }
            ROp::Code { script: Script::Existing(a), .. } if !snap.knows_script(a) => {
                return Err(refused_at(at, RefusalCode::NotFound, format!("There's no script {}.", asset_text(a))));
            }
            ROp::Shader { script: Script::Existing(a), .. } if !snap.knows_script(a) => {
                return Err(refused_at(at, RefusalCode::NotFound, format!("There's no shader {}.", asset_text(a))));
            }
            ROp::Shader { script: Script::Existing(a), .. } if has_data(snap, a) && !is_shader(snap, a) => {
                let why = "This is a script, not a shader: commit it with `code`.";
                return Err(refused_at(at, RefusalCode::Invalid, why.into()));
            }
            ROp::Code { script: Script::Existing(a), .. } if is_shader(snap, a) => {
                let why = "This is a shader, not a script: commit it with `shader`.";
                return Err(refused_at(at, RefusalCode::Invalid, why.into()));
            }
            ROp::Code { script, .. } | ROp::Shader { script, .. } => {
                let known = match script {
                    Script::Existing(a) => Some(a),
                    Script::New(_) => None,
                };
                if !snap.script_fits(known) {
                    let limit = pe_world::script::MAX_SCRIPTS as u32;
                    return Err(Unmapped::Refused(Box::new(crate::outcome::too_many_scripts(Some(at), limit))));
                }
                if matches!(op, ROp::Code { .. }) && known.is_none_or(|a| !has_data(snap, a)) {
                    first = Some(*script);
                }
            }
            ROp::Tag { script, on: true, .. } if first == Some(*script) => {}
            ROp::Tag { script, .. } => {
                tag_of(snap, script, at)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// The children of the objects that are there, as this change has moved them so far: where an `index` counts, and where the
/// place between two of them is taken ([`pe_sim::SimStore::place_at`]). What the change makes stands at the end.
struct Order(pe_sim::SimStore);

/// Siblings that have to make room, with their new places.
type Moved = Vec<(pe_core::ObjectId, pe_sim::Place)>;

impl Order {
    /// Where `child` goes to stand at `index` under `parent` (`None`: at the end), and who has to move for it. `None` for a
    /// parent that isn't there yet.
    fn place(&self, child: &Obj, parent: Target, index: usize) -> Option<(Option<pe_sim::Place>, Moved)> {
        let parent = match parent {
            Target::Existing(p) => p,
            Target::Root => return Some((None, Vec::new())),
            Target::New(_) => return None,
        };
        let child = match child {
            Obj::Existing(o) => (*o).into(),
            Obj::New(_) => pe_core::ObjectId::NONE,
        };
        if index >= self.0.children(parent).filter(|&c| c != child).count() {
            return Some((None, Vec::new()));
        }
        let (place, moved) = self.0.place_at(parent, child, index);
        Some((Some(place), moved))
    }

    fn moved(&mut self, id: Target, parent: Target, place: Option<pe_sim::Place>) {
        if let Target::Existing(id) = id {
            let to = if let Target::Existing(p) = parent { Some(p) } else { None };
            // One the world refuses, such as a circle, is refused with the edit.
            let _ = self.0.set_parent(id, to, place);
        }
    }
}

/// What this machine made of a change's source before there is an entry: the build of its `code` op, or the block of its
/// `shader` op.
#[derive(Clone, Copy, Default)]
pub struct FromSource<'a> {
    pub built: Option<&'a crate::builds::Built>,
    pub block: Option<&'a [u8]>,
}

/// [`to_world`], with what was made of the change's source (api.md 7: compiled once, at submission).
pub fn to_world_built(
    r: &Resolved,
    actor: Actor,
    snap: &Arc<WorldSnapshot>,
    (me, who): (Option<ObjectId>, Option<MemberId>),
    made: FromSource,
) -> Result<WorldEdit, Unmapped> {
    let FromSource { built, block } = made;
    let refused = |op: u32, code: RefusalCode, message: String| {
        let mut f = refusal(code, message);
        f.op = Some(op);
        Unmapped::Refused(f)
    };
    let view = match who {
        Some(who) => WorldView::of(snap.clone(), me, who),
        None => WorldView::new(snap.clone(), me),
    };
    // Each new object's frame, for a position set in the same change: its create's parent (or that parent's own
    // frame). A copy's inner objects, or a parent created in this change, have no known frame yet.
    let mut new_place: std::collections::HashMap<u32, Place> = Default::default();
    let mut order = Order(snap.store().clone());
    let has_transform = |o: pe_core::ObjectId| snap.components_on(o).contains(&pe_sim::ComponentId::TRANSFORM);
    let place_for = |t: Target, new_place: &std::collections::HashMap<u32, Place>| match t {
        Target::Existing(o) => Some(Place { frame: frame_of(snap, o), parent: snap.parent(o) }),
        Target::New(k) => new_place.get(&k).copied(),
        Target::Root => None,
    };
    // A new object's place under `parent`, when that is known before the change runs.
    let place_under = |parent: Target| match parent {
        Target::Existing(p) if has_transform(p) => Some(Place { frame: Some(p), parent: Some(p) }),
        Target::Existing(p) => Some(Place { frame: frame_of(snap, p), parent: Some(p) }),
        Target::Root => Some(Place { frame: None, parent: None }),
        Target::New(_) => None,
    };
    let mut carry = Carry::default();
    let mut preconditions = Vec::with_capacity(r.preconditions.len());
    for (id, v) in &r.preconditions {
        preconditions
            .push(Precondition::ObjectVersion { id: (*id).into(), is: version(v).map_err(Unmapped::Refused)? });
    }
    preconditions.extend(r.deletes.iter().map(|(id, is)| Precondition::Children { id: (*id).into(), is: *is }));
    let mut ops = Vec::with_capacity(r.ops.len());
    // The script this change commits, with its version's tag, when what the change attaches later carries that one: a
    // local version is current at once (logic.md 7.5), and a first version's components take tags while it waits (6.2c).
    let mut own_tag: Option<(Script, pe_sim::ComponentId)> = None;
    let mut op_of: Vec<u32> = Vec::with_capacity(r.ops.len());
    let mut prev = 0u32;
    let mut dirty = Dirty::default();
    let mut last: Option<&ROp> = None;
    // Earlier attaches and detaches of this change, by target, in order: they count for a later op's names.
    let mut tagged: Tagged = Default::default();
    // Which rows this change has added or removed so far, by target and component, and what each new object was
    // copied from: whether a later `add` would replace a row (api.md 5.3).
    let mut rows_now: RowsNow = Default::default();
    let mut replaced: Vec<FieldDiff> = vec![];
    let mut copied: std::collections::HashMap<u32, pe_core::ObjectId> = Default::default();
    // The objects this change makes (or copies), for the physics default.
    let mut made: Vec<MadeObj> = vec![];
    // The objects a `create` or an `add` gives a Collider.
    let mut solid: Vec<Target> = vec![];
    let has_row = |rows_now: &RowsNow, copied: &std::collections::HashMap<u32, pe_core::ObjectId>, t, c| {
        if let Some(k) = tkey(t)
            && let Some(b) = rows_now.get(&(k, c))
        {
            return *b;
        }
        let from = match t {
            Target::Existing(o) => Some(o),
            Target::New(k) => copied.get(&k).copied(),
            Target::Root => None,
        };
        from.is_some_and(|o| snap.components_on(o).contains(&c))
    };
    let names = view.names();
    let on_for = |t: Target, tagged: &Tagged| {
        let mut attached = match t {
            Target::Existing(o) => names.attached(snap, o),
            _ => vec![],
        };
        for (a, on) in tkey(t).and_then(|k| tagged.get(&k)).into_iter().flatten() {
            attached.retain(|x| x != a);
            if *on {
                attached.push(*a);
            }
        }
        On { names, attached, change: r }
    };
    for (i, op) in r.ops.iter().enumerate() {
        // What the previous op did to placements and attachments (done here, so `continue` arms count too).
        if let Some(p) = last.replace(op) {
            dirty.note(p);
            if let ROp::Tag { script: Script::Existing(a), target: t, on } = p
                && let Some(k) = tkey(target(*t))
            {
                tagged.entry(k).or_default().push((*a, *on));
            }
        }
        // The ops the previous resolved op pushed came from its source op (done here, so `continue` arms count too).
        op_of.resize(ops.len(), prev);
        prev = r.op_of.get(i).copied().unwrap_or(i as u32);
        ops.push(match op {
            ROp::Delete { target: t } => Op::Delete { id: target(*t) },
            ROp::Reparent { target: t, parent, index, keep_world } => {
                if let Obj::Existing(o) = t {
                    ops.extend(crate::notes::keep_density(snap, (*o).into(), target(*parent)));
                }
                let (id, parent) = (target(*t), target(*parent));
                let (place, moved) = match index {
                    Some(k) => order.place(t, parent, *k as usize).ok_or_else(|| {
                        let m = "An `index` counts the children the parent already has. This parent is new in this change, so leave `index` out: its children stand in the order the change puts them there.";
                        refused(prev, RefusalCode::InChange, m.into())
                    })?,
                    None => (None, Vec::new()),
                };
                ops.push(Op::Reparent { id, parent, index: place, keep_world: *keep_world });
                order.moved(id, parent, place);
                for (c, p) in moved {
                    ops.push(Op::Reparent { id: Target::Existing(c), parent, index: Some(p), keep_world: false });
                    order.moved(Target::Existing(c), parent, Some(p));
                }
                continue;
            }
            ROp::Copy { source, new, parent, size, of } => {
                if let Some(p) = place_under(target(*parent)) {
                    new_place.insert(*new, p);
                }
                if let Obj::Existing(o) = source {
                    copied.insert(*new, (*o).into());
                }
                let body = matches!(source, Obj::Existing(o) if snap.components_on((*o).into()).contains(&ids::RIGID_BODY));
                let said = if body { Said::Given } else { Said::Kept };
                let name = format!("copy ${new}");
                made.push(MadeObj { new: *new, parent: target(*parent), name, op: prev, shape: None, said });
                Op::Copy { source: target(*source), new: *new, parent: target(*parent), index: None, size: *size, of: *of }
            }
            ROp::Link { target: t, link: LinkOn { component, field, element }, to } => Op::SetLink {
                id: target(*t),
                component: *component,
                instance: 0,
                field: *field,
                element: *element,
                to: target(*to),
            },
            ROp::Set { target: t, fields } => {
                // One SetField per field, in field-name order (the map's), all on the same object; a position is
                // converted to the object's frame first.
                let on = on_for(target(*t), &tagged);
                for (k, v) in fields {
                    if on.is_name_text(snap, k) {
                        // A rename: the Name row for the new text, its bytes carried inline (api.md 5.3).
                        let Some(text) = v.as_str() else {
                            return Err(refused_at(
                                prev,
                                RefusalCode::Invalid,
                                format!("{k} takes the name as a string."),
                            ));
                        };
                        let row = named(snap, i, prev, text, &mut carry.refs, &mut carry.bytes)?;
                        ops.push(Op::SetRow { id: target(*t), row });
                        continue;
                    }
                    if on.is_transform(snap, k).as_deref() == Some("Transform.position") {
                        let Some(place) = place_for(target(*t), &new_place) else {
                            return Err(not_yet(
                                i,
                                "setting the position of an object inside a copy made in this change",
                            ));
                        };
                        ops.extend(set_position(&view, snap, i, target(*t), place, v, &dirty)?);
                    } else {
                        ops.extend(set_field(snap, &on, i, target(*t), k, v, &mut carry)?);
                    }
                }
                continue;
            }
            ROp::Create { new, size, parent, name, template, components: given } => {
                if let Some(p) = place_under(target(*parent)) {
                    new_place.insert(*new, p);
                }
                let name_row = named(snap, i, prev, name, &mut carry.refs, &mut carry.bytes)?;
                let me = Target::New(*new);
                let on = on_for(me, &tagged);
                // A `Name` among the components (as a query shows one) may only repeat `name`: the name is given once.
                // `"Body": null` turns physics off (api.md 5.3); no other component takes null.
                let mut off = false;
                let mut components: BTreeMap<String, BTreeMap<String, Json>> = BTreeMap::new();
                for (c, fields) in given {
                    match fields {
                        Some(f) => {
                            components.insert(c.clone(), f.clone());
                        }
                        None if on.desc(snap, c).is_ok_and(|d| d.id() == ids::RIGID_BODY) => off = true,
                        None => {
                            return Err(refused_at(
                                prev,
                                RefusalCode::Invalid,
                                format!(
                                    "Only Body takes null in a create's components, to turn physics off; give {c} \
                                     its fields, or leave it out."
                                ),
                            ));
                        }
                    }
                }
                if off && template.is_some() {
                    return Err(refused_at(
                        prev,
                        RefusalCode::Invalid,
                        "A create from a template keeps the template's rows, its Body included; \"Body\": null is for \
                         a plain create."
                            .into(),
                    ));
                }
                if let Some(c) = components.keys().find(|c| on.is_name(snap, c)).cloned() {
                    let given = components.remove(&c).unwrap_or_default();
                    if given.iter().any(|(k, v)| k != "text" || v.as_str() != Some(name.as_str())) {
                        return Err(refused_at(
                            prev,
                            RefusalCode::Invalid,
                            format!(
                                "A create's name is its `name`; leave {c} out of `components`, or give the same text."
                            ),
                        ));
                    }
                }
                let components = &components;
                // The components given as field writes after the object exists: a template's, or a Transform.
                let writes: Vec<_> = match template {
                    None => {
                        // A Transform starts at the parent's origin (a root's at the world's), and its fields are
                        // then written as on any object, so a position can be given in any frame (api.md 5.3).
                        let mut rows = vec![name_row];
                        let (mut writes, mut links) = (vec![], vec![]);
                        for (c, fields) in components {
                            if on.desc(snap, c).is_ok_and(|d| d.id() == pe_sim::ComponentId::TRANSFORM) {
                                let bytes = bytemuck::bytes_of(&pe_sim::Transform::IDENTITY).to_vec();
                                rows.push(Row { component: pe_sim::ComponentId::TRANSFORM, instance: 0, bytes });
                                writes.push((c, fields));
                            } else {
                                let (row, l) = whole_row(snap, &on, i, me, c, fields, &mut carry)?;
                                rows.push(row);
                                links.extend(l);
                            }
                        }
                        for r in &rows {
                            rows_now.insert(((true, u128::from(*new)), r.component), true);
                        }
                        let shape = rows.iter().find(|r| r.component == ids::COLLIDER).and_then(solid_kind);
                        if shape.is_some() {
                            solid.push(me);
                        }
                        let said = match (rows.iter().any(|r| r.component == ids::RIGID_BODY), off) {
                            (true, _) => Said::Given,
                            (false, true) => Said::Off,
                            (false, false) => Said::Unsaid,
                        };
                        let (name, op) = (name.clone(), prev);
                        made.push(MadeObj { new: *new, parent: target(*parent), name, op, shape, said });
                        ops.push(Op::Create { new: *new, parent: target(*parent), index: None, rows });
                        ops.extend(links);
                        writes
                    }
                    Some(tpl) => {
                        // The copy brings the template's rows; the name replaces its Name row, and the components
                        // given are field writes on the copy.
                        copied.insert(*new, (*tpl).into());
                        // A template's copy keeps the template's rows (@world-model).
                        let body = snap.components_on((*tpl).into()).contains(&ids::RIGID_BODY);
                        let said = if body { Said::Given } else { Said::Kept };
                        let (name, op) = (name.clone(), prev);
                        made.push(MadeObj { new: *new, parent: target(*parent), name, op, shape: None, said });
                        let source = Target::Existing((*tpl).into());
                        // A template is no group, so what it counts for is what is in it.
                        let of = pe_world::edit::copied_mark(&snap.copied_with((*tpl).into(), *size as usize + 1));
                        ops.push(Op::Copy { source, new: *new, parent: target(*parent), index: None, size: *size, of });
                        ops.push(Op::SetRow { id: me, row: name_row });
                        components.iter().collect()
                    }
                };
                for (c, fields) in writes {
                    for (k, v) in fields {
                        let key = format!("{c}.{k}");
                        if on.is_transform(snap, &key).as_deref() == Some("Transform.position") {
                            let Some(place) = new_place.get(new).copied() else {
                                return Err(not_yet(i, "a position under a parent made in this change"));
                            };
                            ops.extend(set_position(&view, snap, i, me, place, v, &dirty)?);
                        } else {
                            ops.extend(set_field(snap, &on, i, me, &key, v, &mut carry)?);
                        }
                    }
                }
                continue;
            }
            ROp::Insert { new, size: _, parent, content, components } => {
                // The bytes this insert's own blobs add, against the change's caps (outcome.rs checks the whole
                // change later; this says why an insert, which can't be split, is too large).
                let (mut names_bytes, mut carried) = (0usize, 0usize);
                // One `Create` per item (api.md 5.3.1a): the top under `parent`, at the parent's origin until a
                // `Transform` write in `components` places it; the rest under their own parents, as the content keeps
                // them. Every blob a row references travels inline, so the content needs no store of its own.
                let under = parent.map_or(Target::Root, target);
                if let Some(p) = place_under(under) {
                    new_place.insert(*new, p);
                }
                for (k, item) in content.items.iter().enumerate() {
                    let k = k as u32;
                    let at = new + k;
                    let p = match item.parent {
                        None => under,
                        Some(q) => Target::New(new + q),
                    };
                    let mut rows = Vec::with_capacity(item.rows.len());
                    for (c, bytes) in &item.rows {
                        // A starter object's provenance (pe-world's `Starter`) means nothing in a domain without
                        // it: the row is left out there. Any other component the domain lacks refuses the insert.
                        if *c == pe_world::components::ids::STARTER && snap.component_desc(*c).is_none() {
                            continue;
                        }
                        // A domain's settings (its `World settings` root's rows) are its own and no object a player
                        // carries: none comes in with content, said before the component check, which a domain
                        // without them would answer in component numbers (the coordinator's ruling 12-17).
                        // The invited list is on that root too. It isn't one of `SETTINGS`, since it is never there alone.
                        use pe_world::components::ids::{INVITED, SETTINGS};
                        if SETTINGS.contains(c) || *c == INVITED {
                            return Err(refused_at(
                                prev,
                                RefusalCode::Invalid,
                                "These are a domain's World settings: they stay with it and can't be added here."
                                    .into(),
                            ));
                        }
                        let Some(desc) = snap.component_desc(*c) else {
                            return Err(refused_at(
                                prev,
                                RefusalCode::Invalid,
                                format!(
                                    "This domain has no component #{:x}, which the content uses; it can't hold this \
                                     object.",
                                    c.0
                                ),
                            ));
                        };
                        let mut bytes = bytes.clone();
                        if k == 0 && *c == pe_sim::ComponentId::TRANSFORM {
                            let t: pe_sim::Transform = bytemuck::try_pod_read_unaligned(&bytes).map_err(|_| {
                                refused_at(
                                    prev,
                                    RefusalCode::Invalid,
                                    "The content's top transform is malformed.".into(),
                                )
                            })?;
                            let t = pe_sim::Transform { chunk: [0; 3], pos: [0.0; 3], ..t };
                            bytes = bytemuck::bytes_of(&t).to_vec();
                        }
                        // A name the content brings keeps the rules a create's name keeps. A name whose blob the
                        // content doesn't carry is refused below as such.
                        if *c == pe_world::components::ids::NAME {
                            let r = pe_world::inline::row_blobs(desc, &bytes).unwrap_or_default();
                            if let Some(t) = r.first().and_then(|(b, _)| content.blobs.get(&b.hash)) {
                                name_ok(prev, std::str::from_utf8(t).unwrap_or(""))?;
                            }
                        }
                        for pe_world::inline::Named { r: b, sim, file } in pe_world::inline::named(desc, &bytes) {
                            // The empty blob, like none, is on every machine and travels with nothing; so is a
                            // built-in mesh.
                            if b.len == 0 || BuiltinMesh::named(&b).is_some() {
                                continue;
                            }
                            if carry.refs.contains(&b) {
                                carry.add(b, &[], sim);
                                continue;
                            }
                            let Some(data) = content.blobs.get(&b.hash) else {
                                return Err(refused_at(
                                    prev,
                                    RefusalCode::Invalid,
                                    "The content references a blob it doesn't carry.".into(),
                                ));
                            };
                            // A file's manifest may be longer than an entry takes: it stays in the store, as its
                            // chunks do, and the other members fetch them (blobs.md 2a).
                            if file {
                                let file = pe_world::file::Manifest::decode(data, pe_world::file::MAX_FILE);
                                for r in file.iter().flat_map(|m| m.chunks()) {
                                    // Content made on this machine may leave them out: they are in the store already.
                                    match content.blobs.get(&r.hash) {
                                        Some(bytes) => carry.chunks.push(bytes.clone()),
                                        None if snap.blob_store().get(&r).is_some() => {}
                                        None => {
                                            return Err(refused_at(
                                                prev,
                                                RefusalCode::Invalid,
                                                "The content names a file whose bytes aren't all here.".into(),
                                            ));
                                        }
                                    }
                                }
                            }
                            // A drawn mesh stays in the store too, however large. Physics needs a collision mesh on
                            // every machine when the edit applies, so that one must fit the entry.
                            if !pe_world::inline::is_carried(&b, sim) {
                                if sim || b.len > BLOB_MAX as u64 {
                                    return Err(refused_at(
                                        prev,
                                        RefusalCode::TooLarge,
                                        "This object has a mesh too large for one change.".into(),
                                    ));
                                }
                                carry.add(b, data, sim);
                                continue;
                            }
                            if data.len() > pe_world::inline::MAX_INLINE_BLOB {
                                carried += data.len();
                            } else {
                                names_bytes += data.len();
                            }
                            carry.add(b, data, sim);
                        }
                        rows_now.insert(((true, u128::from(at)), *c), true);
                        let bytes = pe_world::content::Content::unlinked(*c, &bytes);
                        rows.push(Row { component: *c, instance: 0, bytes });
                    }
                    ops.push(Op::Create { new: at, parent: p, index: None, rows });
                }
                // Its links to its own objects: content keeps their places, and a row can't.
                for k in 0..content.items.len() as u32 {
                    ops.extend(content.links_of(k).into_iter().map(|(component, field, element, to)| Op::SetLink {
                        id: Target::New(new + k),
                        component,
                        instance: 0,
                        field,
                        element,
                        to: Target::New(new + to),
                    }));
                }
                let caps = [
                    (
                        names_bytes,
                        INLINE_MAX,
                        "This folder holds too many files and names to move at once. Move it in smaller parts.".into(),
                    ),
                    (
                        carried,
                        CARRIED_MAX,
                        format!(
                            "This object's subtree carries {carried} bytes of meshes or hulls, more than the \
                             {CARRIED_MAX} one change may; it can't be inserted in one change yet."
                        ),
                    ),
                ];
                for (n, limit, why) in caps {
                    if n > limit {
                        let mut f = refusal(RefusalCode::TooLarge, why);
                        f.op = Some(prev);
                        f.details = Some(serde_json::json!({ "limit": limit, "bytes": n }));
                        return Err(Unmapped::Refused(f));
                    }
                }
                let me = Target::New(*new);
                let on = on_for(me, &tagged);
                for (c, fields) in components {
                    // `null` (none of the component, physics off for a Body) means something only in a create's
                    // `components`: an insert's write fields on its top and add or drop no rows (api.md 5.3.1a).
                    let Some(fields) = fields else {
                        return Err(refused_at(
                            prev,
                            RefusalCode::Invalid,
                            format!(
                                "An insert's components write fields on its top object, so {c} can't be null there;                                  the content's rows are kept as they are."
                            ),
                        ));
                    };
                    for (k, v) in fields {
                        let key = format!("{c}.{k}");
                        if on.is_transform(snap, &key).as_deref() == Some("Transform.position") {
                            let Some(place) = new_place.get(new).copied() else {
                                return Err(not_yet(i, "a position under a parent made in this change"));
                            };
                            ops.extend(set_position(&view, snap, i, me, place, v, &dirty)?);
                        } else {
                            ops.extend(set_field(snap, &on, i, me, &key, v, &mut carry)?);
                        }
                    }
                }
                continue;
            }
            ROp::Add { target: t, component, fields, replace } => {
                let on = on_for(target(*t), &tagged);
                let c = on
                    .desc(snap, component)
                    .map_err(|m| {
                        let mut f = refusal(RefusalCode::Invalid, m);
                        f.op = Some(i as u32);
                        Unmapped::Refused(f)
                    })?
                    .id();
                // `add` writes a whole row, so on a component the object has (its preset's, its template's, a copied
                // one, or one this change added) it would reset every field not given: refused unless asked, before
                // the row is built, naming every object of the op that has it (api.md 5.3; F6 of the M1 redo).
                let has = has_row(&rows_now, &copied, target(*t), c);
                if has && !replace {
                    let mut hit = vec![*t];
                    for (j, later) in r.ops.iter().enumerate().skip(i + 1) {
                        if r.op_of.get(j).copied().unwrap_or(j as u32) != prev {
                            break;
                        }
                        if let ROp::Add { target: u, component: uc, .. } = later
                            && uc == component
                            && has_row(&rows_now, &copied, target(*u), c)
                        {
                            hit.push(*u);
                        }
                    }
                    return Err(Unmapped::Refused(already_has(&view, prev, &hit, component, c)));
                }
                let (row, links) = whole_row(snap, &on, i, target(*t), component, fields, &mut carry)?;
                if c == ids::COLLIDER && solid_kind(&row).is_some() {
                    solid.push(target(*t));
                }
                // A Collider or Body added to an object made in this change counts for the physics default as if the
                // create had given it (api.md 5.3).
                if let Obj::New(k) = t
                    && let Some(m) = made.iter_mut().find(|m| m.new == *k)
                {
                    if c == ids::COLLIDER {
                        m.shape = solid_kind(&row);
                    } else if c == ids::RIGID_BODY {
                        m.said = Said::Given;
                    }
                }
                if let Obj::Existing(o) = t
                    && !replace
                {
                    // The row must still be as this change read it when the entry applies: absent (the zero version),
                    // or, after a remove in this change, the row that remove names. Kept whatever `if_version` says
                    // and through a re-send, so two plain adds racing can't overwrite each other (api.md 5.3).
                    let is = snap.row_version_of((*o).into(), c);
                    let p = Precondition::Version { id: (*o).into(), component: c, instance: 0, is };
                    if !preconditions.contains(&p) {
                        preconditions.push(p);
                    }
                }
                if has {
                    // A replace: what it changes, old -> new, for the outcome's `diff.set` (api.md 5.3).
                    let from = match t {
                        Obj::Existing(o) => Some(*o),
                        Obj::New(k) => copied.get(k).map(|o| ObjectId::from(*o)),
                    };
                    let untouched = tkey(target(*t)).is_none_or(|k| !rows_now.contains_key(&(k, c)));
                    if let Some(from) = from.filter(|_| untouched)
                        && let Some(before) = view.fields_by_id(from, c, &ObjRef("parent".into()))
                        && let Some(after) = view.row_json(from, c, &row.bytes)
                    {
                        let shown = names.shown_on(&on.attached, c).unwrap_or_else(|| component.clone());
                        let id = match t {
                            Obj::Existing(o) => ObjRef(o.to_string()),
                            Obj::New(k) => ObjRef(
                                r.refs
                                    .iter()
                                    .find(|(_, v)| **v == *k)
                                    .map_or_else(|| format!("${k}"), |(n, _)| n.clone()),
                            ),
                        };
                        for (k, b) in &before {
                            // A field with a link to an object this change makes shows as it was given.
                            let given = links.iter().any(|l| match l {
                                Op::SetLink { field, .. } | Op::SetAsset { field, .. } => {
                                    snap.component_desc(c).is_some_and(|d| d.fields()[usize::from(*field)].name == *k)
                                }
                                _ => false,
                            });
                            let a = if given { fields.get(k) } else { after.get(k) }.cloned().unwrap_or(Json::Null);
                            if a != *b {
                                replaced.push(FieldDiff {
                                    id: id.clone(),
                                    field: format!("{shown}.{k}"),
                                    before: b.clone(),
                                    after: a,
                                });
                            }
                        }
                    }
                }
                if let Some(k) = tkey(target(*t)) {
                    rows_now.insert((k, c), true);
                }
                ops.push(Op::SetRow { id: target(*t), row });
                ops.extend(links);
                continue;
            }
            ROp::Remove { target: t, component } => {
                let Obj::Existing(o) = t else { return Err(not_yet(i, "removing a row this change adds")) };
                let on = on_for(target(*t), &tagged);
                let desc = on.desc(snap, component).map_err(|m| {
                    let mut f = refusal(RefusalCode::Invalid, m);
                    f.op = Some(i as u32);
                    Unmapped::Refused(f)
                })?;
                if let Some(k) = tkey(target(*t)) {
                    rows_now.insert((k, desc.id()), false);
                }
                match snap.row_tag_of((*o).into(), desc.id()) {
                    Some(tag) => Op::RemoveRow { id: target(*t), component: desc.id(), instance: 0, tag },
                    None => {
                        let mut f =
                            refusal(RefusalCode::NotFound, format!("The object has no {component:?} component."));
                        f.op = Some(i as u32);
                        f.object =
                            snap.info((*o).into()).map(|x| ObjectBrief { id: *o, name: x.name.unwrap_or_default() });
                        return Err(Unmapped::Refused(f));
                    }
                }
            }
            ROp::Code { script, if_version, source, confirm_local } => {
                let Some(b) = built else {
                    return Err(Unmapped::Failed(ApiError::new(
                        ErrorCode::Unavailable,
                        "This machine has no build service, so it can't commit scripts.",
                    )));
                };
                let archive = crate::builds::archive_of(source)
                    .map_err(|e| refused(prev, RefusalCode::Invalid, format!("The source can't be packed: {e}")))?;
                let (target, base) = match script {
                    Script::New(k) => (AssetTarget::New(*k), None),
                    Script::Existing(a) => {
                        let current = snap.modules().get(a).map(|m| m.version);
                        if !snap.knows_script(a) {
                            return Err(refused(
                                prev,
                                RefusalCode::NotFound,
                                format!("There's no script {}.", asset_text(a)),
                            ));
                        }
                        // The caller's base, else the current version; pe-world refuses a stale one with the
                        // winner (`stale_version`, api.md 7).
                        let base = match if_version {
                            Some(v) => Some(version(v).map_err(Unmapped::Refused)?),
                            None => current,
                        };
                        (AssetTarget::Existing(*a), base)
                    }
                };
                // A script turns local by what its code uses, so its author hears of it before it happens (logic.md 7.1
                // point 5): from then on each player's machine runs it for that player only.
                let shared = |a: &pe_world::script::AssetId| snap.modules().get(a).is_some_and(|m| !m.local);
                if b.local && !confirm_local && matches!(script, Script::Existing(a) if shared(a)) {
                    return Err(refused_next(
                        prev,
                        "This makes the script local, because it uses local_user, elapsed_s, published or a Frame \
                         system: each player's own machine would run it, for that player only, and it could write \
                         only that player's own values.",
                        "If that's what you want, commit again with \"confirm_local\": true. To keep the script \
                         shared, move that code to a script of its own.",
                    ));
                }
                // Its components, the tag included, registered under the commit (world-model.md 7.9), then the
                // commit; `activate_at` is set by the submitting machine's step 2 (api.md 7).
                ops.push(Op::Register { components: b.components.clone(), modes: b.modes.clone() });
                let v = pe_core::Hash(pe_world::BlobRef::of(&archive).hash);
                let commit = Op::commit_script(target, base, archive.into(), b.toolchain, b.sdk, b.module, 0);
                let first = !matches!(script, Script::Existing(a) if has_data(snap, a));
                if b.local || first {
                    own_tag = Some((*script, pe_world::script::tag_desc(&v).id()));
                }
                ops.push(if b.local { commit.as_local() } else { commit });
                continue;
            }
            ROp::Shader { script, if_version, .. } => {
                let Some(block) = block else {
                    return Err(Unmapped::Failed(ApiError::new(ErrorCode::Unavailable, NO_SHADERS)));
                };
                let (target, base) = match script {
                    Script::New(k) => (AssetTarget::New(*k), None),
                    // The caller's base, else the current version, as for a script.
                    Script::Existing(a) => {
                        let base = match if_version {
                            Some(v) => Some(version(v).map_err(Unmapped::Refused)?),
                            None => snap.idle_scripts().get(a).map(|i| i.version),
                        };
                        (AssetTarget::Existing(*a), base)
                    }
                };
                Op::commit_shader(target, base, block.to_vec().into())
            }
            ROp::RemoveScript { script, if_version } => {
                if !snap.has_script(script) {
                    let message = if snap.knows_script(script) {
                        "This script was already removed from the domain.".into()
                    } else {
                        format!("There's no script {}.", asset_text(script))
                    };
                    return Err(refused(prev, RefusalCode::NotFound, message));
                }
                let base = match if_version {
                    Some(v) => version(v).map_err(Unmapped::Refused)?,
                    None => crate::removal::version_to_name(snap, script).ok_or_else(|| {
                        Unmapped::Failed(ApiError::new(ErrorCode::Internal, "The script has no version."))
                    })?,
                };
                Op::RemoveScript { script: *script, base }
            }
            ROp::Tag { script, target: t, on } => {
                if let Some((_, tag)) = own_tag.filter(|(s, _)| *on && s == script) {
                    ops.push(Op::SetRow { id: target(*t), row: Row { component: tag, instance: 0, bytes: vec![] } });
                    continue;
                }
                // A local version's re-key has already moved the old tag's rows, so a detach here would find none to
                // remove, and a script's first version is on nothing yet.
                if own_tag.is_some_and(|(s, _)| s == *script) {
                    return Err(refused_next(
                        prev,
                        "The `code` op before this gives the script a version that is on no object yet, so this detach \
                         would remove nothing.",
                        "Put the detach before the `code` op, or in a change of its own.",
                    ));
                }
                let (tag, a) = tag_of(snap, script, prev)?;
                if *on {
                    Op::SetRow { id: target(*t), row: Row { component: tag, instance: 0, bytes: vec![] } }
                } else {
                    // The script's other rows stay (api.md 7).
                    let Obj::Existing(o) = t else {
                        return Err(not_yet(i, "detaching from an object this change makes"));
                    };
                    let Some(row) = snap.row_tag_of((*o).into(), tag) else {
                        return Err(refused(
                            prev,
                            RefusalCode::NotFound,
                            format!("The object isn't attached to script {}.", asset_text(&a)),
                        ));
                    };
                    Op::RemoveRow { id: target(*t), component: tag, instance: 0, tag: row }
                }
            }
        });
    }
    op_of.resize(ops.len(), prev);
    // The physics default (api.md 5.3): each made object that gets a body by default gets its row in its create, so
    // the entry carries it and no machine decides it again.
    for (new, body) in default_bodies(snap, &made)? {
        let create = ops.iter_mut().find_map(|o| match o {
            Op::Create { new: n, rows, .. } if *n == new => Some(rows),
            _ => None,
        });
        if let Some(rows) = create {
            rows.push(Row { component: ids::RIGID_BODY, instance: 0, bytes: bytemuck::bytes_of(&body).to_vec() });
        }
    }
    let has = |t: Target, c: pe_sim::ComponentId| has_row(&rows_now, &copied, t, c);
    let name = |t: Target| match t {
        Target::Existing(o) => snap.name(o).map_or_else(|| "An object".into(), |n| format!("{n:?}")),
        Target::New(k) => {
            made.iter().find(|m| m.new == k).map_or_else(|| "A new object".into(), |m| format!("{:?}", m.name))
        }
        Target::Root => "The world".into(),
    };
    if let Some(n) = carry.needs.iter().find(|n| !has(n.to, n.component)) {
        let what = snap.component_desc(n.component).map_or("component", |d| d.name());
        let mut f = refusal(RefusalCode::Invalid, format!("{} names {}, which has no {what}.", n.key, name(n.to)));
        f.op = Some(r.op_of.get(n.op).copied().unwrap_or(n.op as u32));
        f.field = Some(n.key.clone());
        f.next = Some(format!("Add a {what} to it, or name an object that has one."));
        return Err(Unmapped::Refused(f));
    }
    let from = |t: Target| match t {
        Target::Existing(o) => Some(o),
        Target::New(k) => copied.get(&k).copied(),
        Target::Root => None,
    };
    let after = crate::notes::After { snap, ops: &ops, has: &has, from: &from, name: &name };
    let mut notes = after.notes(&solid);
    notes.extend(carry.unchecked.iter().map(|key| {
        format!("This machine doesn't have the bytes of the file given for {key} yet, so its type wasn't checked.")
    }));
    notes.extend(
        carry
            .may_tell
            .iter()
            .map(|key| format!("The file given for {key} is shared as it is. It may say who made it, when and where.")),
    );
    let inline = inline_with(&carry.bytes, &carry.sim);
    let Carry { refs, bytes: mut blobs, chunks, .. } = carry;
    blobs.extend(chunks);
    let tx = Transaction { inline, actor, label: Some(r.label.clone()), preconditions, ops, blobs: refs };
    Ok(WorldEdit { tx, blobs, op_of, undo: false, replaced, notes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve::resolve_tx;
    use crate::world::{WorldView, version_text};
    use pe_core::{EntryRef, Frame, Hash, MemberKey, Offset, Pos};
    use pe_seams::world_api::Transaction as ApiTx;
    use pe_sim::Transform;
    use pe_world::components::{Light, Name, body_kind, light_kind};
    use pe_world::{BlobStore, World};
    use serde_json::json;
    use std::sync::Arc;

    const ALICE: MemberKey = MemberKey([1; 32]);

    fn id(n: u128) -> pe_core::ObjectId {
        pe_core::ObjectId::from_u128(n)
    }
    fn ver(b: u8, op: u32) -> pe_seams::Version {
        pe_seams::Version { entry: EntryRef(Hash([b; 32])), op }
    }
    fn tx(ops: Json) -> ApiTx {
        serde_json::from_value(json!({ "label": "edit things", "ops": ops })).unwrap()
    }

    /// A Table (root) with a Lamp and a Ball under it; the Ball has a Body. Plus a Shelf root.
    fn world() -> (Arc<WorldSnapshot>, WorldView) {
        world_with(|_| {})
    }

    /// [`world`], with `more` run on it before the snapshot.
    fn world_with(more: impl FnOnce(&mut World)) -> (Arc<WorldSnapshot>, WorldView) {
        let mut w = World::new(7, BlobStore::default());
        for (n, name, parent) in
            [(10, "Table", None), (20, "Lamp", Some(10)), (30, "Ball", Some(10)), (40, "Shelf", None)]
        {
            let text = w.blobs().put(name.as_bytes());
            w.create(id(n), parent.map(id), ALICE, ver(n as u8, 0)).unwrap();
            let t = match parent {
                None => Transform::at(Pos::ORIGIN.checked_add(Offset([n as f64, 0.0, 0.0])).unwrap()),
                Some(_) => Transform::local([0.0, 1.0, 0.0]),
            };
            w.insert(id(n), t).unwrap();
            w.insert(id(n), Name { text }).unwrap();
        }
        w.insert(id(30), RigidBody { kind: body_kind::DYNAMIC, friction: 0.5, grabbable: 1, ..Default::default() })
            .unwrap();
        more(&mut w);
        w.set_frame(Frame(9));
        let s = w.snapshot(Frame(9));
        (s.clone(), WorldView::new(s, None))
    }

    fn resolved(v: &WorldView, ops: Json) -> Resolved {
        resolve_tx(v, &tx(ops), &|_| None).map_err(|e| e.message).unwrap()
    }

    /// The f64 or i64 triple a SetField writes.
    fn f3(op: &Op) -> [f64; 3] {
        let Op::SetField { value, .. } = op else { panic!("{op:?}") };
        let v: Vec<f64> = value.chunks(8).map(|b| f64::from_le_bytes(b.try_into().unwrap())).collect();
        v.try_into().unwrap()
    }
    fn i3(op: &Op) -> [i64; 3] {
        let Op::SetField { value, .. } = op else { panic!("{op:?}") };
        let v: Vec<i64> = value.chunks(8).map(|b| i64::from_le_bytes(b.try_into().unwrap())).collect();
        v.try_into().unwrap()
    }
    fn near(a: [f64; 3], b: [f64; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9)
    }
    fn set_pos(s: &Arc<WorldSnapshot>, v: &WorldView, obj: &str, value: Json) -> Result<Vec<Op>, Unmapped> {
        let r = resolved(v, json!([{"op": "set", "id": obj, "field": "Transform.position", "value": value}]));
        to_world(&r, Actor::Person, s, None).map(|e| e.tx.ops)
    }

    #[test]
    fn a_position_is_written_in_the_objects_own_frame() {
        let (s, v) = world();
        // A child, in its parent's frame: stored as given.
        let ops = set_pos(&s, &v, "/Table/Lamp", json!({"relative_to": "parent", "offset": [0.0, 2.0, 0.0]})).unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(f3(&ops[0]), [0.0, 2.0, 0.0]);
        // A child, at the Shelf (Table at x=10, Shelf at x=40): 30 m along the Table's x.
        let ops = set_pos(&s, &v, "/Table/Lamp", json!({"relative_to": "/Shelf", "offset": [0.0, 0.0, 0.0]})).unwrap();
        assert!(near(f3(&ops[0]), [30.0, 0.0, 0.0]), "{:?}", f3(&ops[0]));
        // A root, from the world origin: its exact chunk and offset, together.
        let ops = set_pos(&s, &v, "/Table", json!({"relative_to": "world_origin", "offset": [5.0, 0.0, 0.0]})).unwrap();
        assert_eq!(ops.len(), 2);
        let p = Pos::at_chunk(i3(&ops[0])).unwrap().checked_add(Offset(f3(&ops[1]))).unwrap();
        assert!(near((p - Pos::ORIGIN).0, [5.0, 0.0, 0.0]));
        // A root, as an exact pos.
        let shelf = Pos::ORIGIN.checked_add(Offset([40.0, 0.0, 0.0])).unwrap();
        let c = shelf.chunk_index();
        let exact = json!({"pos": {"chunk": c.map(|x| x.to_string()), "offset": [1.0, 2.0, 3.0]}});
        let ops = set_pos(&s, &v, "/Shelf", exact).unwrap();
        assert_eq!(i3(&ops[0]), c);
        assert!(near(f3(&ops[1]), [1.0, 2.0, 3.0]));
        // A root has no parent frame.
        let e = set_pos(&s, &v, "/Table", json!({"offset": [0.0, 0.0, 0.0]}));
        assert!(matches!(e, Err(Unmapped::Refused(f)) if f.message.contains("has no parent")));
        // Bad shapes and the stored fields themselves are refused as invalid.
        assert!(matches!(set_pos(&s, &v, "/Table/Lamp", json!({"offset": [1.0]})), Err(Unmapped::Refused(_))));
        let r =
            resolved(&v, json!([{"op": "set", "id": "/Table", "field": "Transform.pos", "value": [0.0, 0.0, 0.0]}]));
        assert!(
            matches!(to_world(&r, Actor::Person, &s, None), Err(Unmapped::Refused(f)) if f.code == RefusalCode::Invalid)
        );
    }

    #[test]
    fn a_rotation_is_written_as_the_stored_quaternion_from_either_form() {
        let (s, v) = world();
        let set = |field: &str, value: Json| {
            let r = resolved(&v, json!([{"op": "set", "id": "/Table/Lamp", "field": field, "value": value}]));
            to_world(&r, Actor::Person, &s, None).map(|e| e.tx.ops)
        };
        let quat = |op: &Op| -> (u16, Vec<f32>) {
            let Op::SetField { field, value, .. } = op else { panic!("{op:?}") };
            (*field, value.chunks(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect())
        };
        let rot_index = s.component("Transform").unwrap().fields().iter().position(|f| f.name == "rot").unwrap();
        let (field, q) = quat(&set("Transform.rotation_deg", json!([0.0, 90.0, 0.0])).unwrap()[0]);
        assert_eq!(field as usize, rot_index);
        let h = std::f32::consts::FRAC_1_SQRT_2;
        assert!((q[1] - h).abs() < 1e-6 && (q[3] - h).abs() < 1e-6 && q[0].abs() < 1e-6 && q[2].abs() < 1e-6, "{q:?}");
        assert!(matches!(set("Transform.rotation_deg", json!([1.0, 2.0])), Err(Unmapped::Refused(_))));
        assert!(matches!(set("Transform.rotation_quat", json!([0.0, 0.0, 0.0, 0.0])), Err(Unmapped::Refused(_))));
        let (_, q) = quat(&set("Transform.rotation_quat", json!([0.0, 0.0, 0.0, 2.0])).unwrap()[0]);
        assert_eq!(q, vec![0.0, 0.0, 0.0, 1.0], "normalized");
    }

    #[test]
    fn a_position_is_not_yet_when_an_earlier_op_moves_its_frame() {
        let (s, v) = world();
        let not_yet = |ops: Json| {
            let r = resolved(&v, ops);
            matches!(to_world(&r, Actor::Person, &s, None), Err(Unmapped::Failed(e)) if e.code == ErrorCode::Internal)
        };
        let at = json!({"relative_to": "world_origin", "offset": [5.0, 0.0, 0.0]});
        // Re-parented first, then placed.
        assert!(not_yet(json!([
            {"op": "reparent", "id": "/Table/Lamp", "parent": "/Shelf"},
            {"op": "set", "id": "/Table/Lamp", "field": "Transform.position", "value": at}
        ])));
        // Its frame moved first.
        assert!(not_yet(json!([
            {"op": "set", "id": "/Table", "field": "Transform.position", "value": at},
            {"op": "set", "id": "/Table/Lamp", "field": "Transform.position", "value": at}
        ])));
        // Relative to an object moved first, or made in this change.
        assert!(not_yet(json!([
            {"op": "set", "id": "/Shelf", "field": "Transform.position", "value": at},
            {"op": "set", "id": "/Table/Lamp", "field": "Transform.position", "value": {"relative_to": "/Shelf", "offset": [0.0, 0.0, 0.0]}}
        ])));
        assert!(not_yet(json!([
            {"op": "create", "as": "$c", "parent": "/Shelf", "name": "c"},
            {"op": "set", "id": "/Table/Lamp", "field": "Transform.position", "value": {"relative_to": "$c", "offset": [0.0, 0.0, 0.0]}}
        ])));
        // A new object under a Transform-less parent (its frame: the Table), whose parent is re-parented first.
        let (s2, v2) = world_with(|w| {
            let text = w.blobs().put(b"Group");
            w.create(id(50), Some(id(10)), ALICE, ver(50, 0)).unwrap();
            w.insert(id(50), Name { text }).unwrap();
        });
        let r = resolved(
            &v2,
            json!([
                {"op": "create", "as": "$cup", "parent": "/Table/Group", "name": "Cup"},
                {"op": "reparent", "id": "/Table/Group", "parent": "/Shelf"},
                {"op": "set", "id": "$cup", "field": "Transform.position", "value": {"relative_to": "parent", "offset": [0.0, 1.0, 0.0]}}
            ]),
        );
        assert!(
            matches!(to_world(&r, Actor::Person, &s2, None), Err(Unmapped::Failed(e)) if e.code == ErrorCode::Internal)
        );
        // A frame that only moved leaves a parent-relative write right: it is stored as given.
        let r = resolved(
            &v,
            json!([
                {"op": "set", "id": "/Table", "field": "Transform.position", "value": at},
                {"op": "set", "id": "/Table/Lamp", "field": "Transform.position", "value": {"relative_to": "parent", "offset": [0.0, 1.0, 0.0]}}
            ]),
        );
        let ops = to_world(&r, Actor::Person, &s, None).unwrap().tx.ops;
        assert_eq!(f3(ops.last().unwrap()), [0.0, 1.0, 0.0]);
        // A later op, or an unrelated earlier one, is fine.
        let r = resolved(
            &v,
            json!([
                {"op": "set", "id": "/Table/Lamp", "field": "Transform.position", "value": at},
                {"op": "set", "id": "/Shelf", "field": "Transform.position", "value": at}
            ]),
        );
        assert!(to_world(&r, Actor::Person, &s, None).is_ok());
    }

    #[test]
    fn a_new_object_is_placed_in_its_parents_frame_in_the_same_change() {
        let (s, v) = world();
        let r = resolved(
            &v,
            json!([
                {"op": "create", "as": "$cup", "parent": "/Table", "name": "Cup"},
                {"op": "set", "id": "$cup", "field": "Transform.position", "value": {"relative_to": "/Shelf", "offset": [0.0, 1.0, 0.0]}}
            ]),
        );
        let ops = to_world(&r, Actor::Person, &s, None).unwrap().tx.ops;
        let last = ops.last().unwrap();
        assert!(matches!(last, Op::SetField { id: Target::New(0), .. }));
        assert!(near(f3(last), [30.0, 1.0, 0.0]));
    }

    #[test]
    fn structural_ops_and_preconditions_map_to_pe_world() {
        let (s, v) = world();
        let r = resolved(
            &v,
            json!([
                {"op": "duplicate", "id": "/Table", "parent": "/Shelf", "as": "$t"},
                {"op": "reparent", "id": "/Shelf", "parent": "/Table/Lamp"},
                {"op": "delete", "id": "/Table/Ball"},
            ]),
        );
        let w = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap().tx;
        assert_eq!(w.label.as_deref(), Some("edit things"));
        let e = |n: u128| Target::Existing(id(n));
        let of = pe_world::edit::copied_mark(&s.copied_with(id(10), 4));
        assert_eq!(
            w.ops,
            [
                Op::Copy { source: e(10), new: 0, parent: e(40), index: None, size: 3, of },
                Op::Reparent { id: e(40), parent: e(20), index: None, keep_world: true },
                Op::Delete { id: e(30) },
            ]
        );
        // The Table (duplicated), the Shelf (reparented) and the Ball (deleted), each at its base version, exactly
        // as pe-world has it; a parent gets none. And the Ball with nothing put under it since.
        assert_eq!(
            w.preconditions,
            [
                Precondition::ObjectVersion { id: id(10), is: ver(10, 0) },
                Precondition::ObjectVersion { id: id(40), is: ver(40, 0) },
                Precondition::ObjectVersion { id: id(30), is: ver(30, 0) },
                Precondition::Children { id: id(30), is: 0 },
            ]
        );
        let _ = version_text(&ver(1, 0));
    }

    #[test]
    fn set_encodes_fields_through_the_schema() {
        let (s, v) = world();
        let r = resolved(
            &v,
            json!([{"op": "set", "id": "/Table/Ball", "fields": {"Body.friction": 0.25, "Body.grabbable": false}}]),
        );
        let w = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap().tx;
        let desc = s.component("Body").unwrap();
        let idx = |n: &str| desc.fields().iter().position(|f| f.name == n).unwrap() as u16;
        let fr = &desc.fields()[idx("friction") as usize];
        let want = match fr.kind {
            FieldKind::F32 => 0.25f32.to_le_bytes().to_vec(),
            FieldKind::F64 => 0.25f64.to_le_bytes().to_vec(),
            k => panic!("{k:?}"),
        };
        assert_eq!(w.ops.len(), 2);
        assert_eq!(
            w.ops[0],
            Op::SetField {
                id: Target::Existing(id(30)),
                component: desc.id(),
                instance: 0,
                field: idx("friction"),
                value: want
            }
        );
        assert!(
            matches!(&w.ops[1], Op::SetField { field, value, .. } if *field == idx("grabbable") && value.iter().all(|b| *b == 0))
        );
    }

    /// A colour field (api.md 4.4; ruling): hex in through pe-sdk's table, a bare list refused, and a
    /// read shows hex only when exact.
    #[test]
    fn colours_are_written_and_read_as_colours() {
        use crate::ports::Snapshot as _;
        use pe_sdk::color::srgb8_to_linear;
        use pe_world::components::Standard;
        let red = [srgb8_to_linear(0xd2), srgb8_to_linear(0x2b), srgb8_to_linear(0x2b), 1.0];
        let (s, v) = world_with(|w| {
            w.insert(id(30), Standard { color: red, emissive: [4.0, 0.0, 0.0], ..Default::default() }).unwrap();
        });
        // Read: color is exactly #d22b2b; an over-1 emissive has no hex, so it reads as linear.
        let f = v.fields(id(30).into(), "Standard", &ObjRef("parent".into())).unwrap();
        assert_eq!((f["color"].clone(), f["emissive"].clone()), (json!("#d22b2b"), json!({"linear": [4.0, 0.0, 0.0]})));
        // Write: hex and srgb through the table; linear exact.
        let r = resolved(
            &v,
            json!([{"op": "set", "id": "/Table/Ball", "fields": {"Standard.color": "#2b5bd280", "Standard.emissive": {"linear": [0.5, 0, 0]}}}]),
        );
        let w = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap().tx;
        let want = |c: &[f32]| -> Vec<u8> { c.iter().flat_map(|x| x.to_le_bytes()).collect() };
        let values: Vec<Vec<u8>> = w
            .ops
            .iter()
            .map(|o| if let Op::SetField { value, .. } = o { value.clone() } else { panic!("{o:?}") })
            .collect();
        let blue = [srgb8_to_linear(0x2b), srgb8_to_linear(0x5b), srgb8_to_linear(0xd2), 128.0 / 255.0];
        assert_eq!(values, vec![want(&blue), want(&[0.5, 0.0, 0.0])]);
        // A bare list says no colour space: refused on its field, naming the forms.
        let r =
            resolved(&v, json!([{"op": "set", "id": "/Table/Ball", "field": "Standard.color", "value": [1, 0, 0, 1]}]));
        match to_world(&r, Actor::Person, &s, None) {
            Err(Unmapped::Refused(f)) => {
                assert_eq!((f.code, f.field.as_deref()), (RefusalCode::Invalid, Some("Standard.color")));
                assert!(f.message.contains("#rrggbb") && f.message.contains("bare list"), "{}", f.message);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn create_plain_and_from_a_template() {
        let (s, v) = world();
        let r = resolved(
            &v,
            json!([{"op": "create", "as": "$cup", "parent": "/Table", "name": "Cup", "components": {"Body": {"friction": 0.25}}}]),
        );
        let e = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap();
        let cup = BlobRef::of(b"Cup");
        assert_eq!(e.tx.blobs, [cup]);
        assert_eq!(e.blobs, [b"Cup".to_vec()]);
        // The name's bytes ride inside the entry (world-model.md 3.4).
        assert_eq!(e.tx.inline, [b"Cup".to_vec()]);
        let Op::Create { new: 0, parent, index: None, rows } = &e.tx.ops[0] else { panic!("{:?}", e.tx.ops) };
        assert_eq!(*parent, Target::Existing(id(10)));
        assert_eq!(rows[0].component, s.component("Name").unwrap().id());
        assert_eq!(&rows[0].bytes[..32], cup.hash);
        assert_eq!(rows[1].component, s.component("Body").unwrap().id());
        // From a template under /Templates.
        let mut w = World::new(7, BlobStore::default());
        for (n, name, parent) in [(1u128, "Templates", None), (2, "box", Some(1)), (3, "Floor", None)] {
            let text = w.blobs().put(name.as_bytes());
            w.create(id(n), parent.map(id), ALICE, ver(n as u8, 0)).unwrap();
            w.insert(id(n), Name { text }).unwrap();
        }
        w.insert(id(2), RigidBody { kind: body_kind::DYNAMIC, friction: 0.5, grabbable: 1, ..Default::default() })
            .unwrap();
        let s2 = w.snapshot(Frame(1));
        let v2 = WorldView::new(s2.clone(), None);
        let r = resolved(
            &v2,
            json!([{"op": "create", "parent": "/Floor", "name": "Red box", "template": "box", "components": {"Body": {"friction": 0.9}}}]),
        );
        let e = to_world(&r, Actor::Person, &s2, None).map_err(|e| format!("{e:?}")).unwrap();
        let (src, of) = (Target::Existing(id(2)), pe_world::edit::copied_mark(&[id(2)]));
        assert_eq!(
            e.tx.ops[0],
            Op::Copy { source: src, new: 0, parent: Target::Existing(id(3)), index: None, size: 1, of }
        );
        let name_id = s2.component("Name").unwrap().id();
        assert!(matches!(&e.tx.ops[1], Op::SetRow { id: Target::New(0), row } if row.component == name_id));
        assert!(matches!(&e.tx.ops[2], Op::SetField { id: Target::New(0), .. }));
        assert_eq!(e.blobs, [b"Red box".to_vec()]);
    }

    #[test]
    fn add_and_remove_rows() {
        let (s, v) = world();
        let r = resolved(
            &v,
            json!([
                {"op": "add", "id": "/Table/Lamp", "component": "Body", "fields": {"friction": 0.75, "grabbable": true}},
                {"op": "remove", "id": "/Table/Ball", "component": "Body"},
            ]),
        );
        let w = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap().tx;
        let desc = s.component("Body").unwrap();
        let Op::SetRow { id: t, row } = &w.ops[0] else { panic!("{:?}", w.ops[0]) };
        assert_eq!(
            (*t, row.component, row.instance, row.bytes.len()),
            (Target::Existing(id(20)), desc.id(), 0, desc.size())
        );
        let off = |n: &str| desc.fields().iter().find(|f| f.name == n).unwrap().offset as usize;
        assert_eq!(&row.bytes[off("friction")..off("friction") + 4], 0.75f32.to_le_bytes());
        assert_eq!(row.bytes[off("grabbable")], 1);
        let tag = s.row_tag(id(30), "Body").unwrap();
        assert_eq!(w.ops[1], Op::RemoveRow { id: Target::Existing(id(30)), component: desc.id(), instance: 0, tag });
        // A component the object lacks is not_found.
        let r = resolved(&v, json!([{"op": "remove", "id": "/Table/Lamp", "component": "Body"}]));
        assert!(
            matches!(to_world(&r, Actor::Person, &s, None), Err(Unmapped::Refused(f)) if f.code == RefusalCode::NotFound)
        );
    }

    /// [`world`] with the M1 preset's lamp light on the Lamp (intensity 40, range 8) and a Body on it too.
    fn lit() -> (Arc<WorldSnapshot>, WorldView) {
        world_with(|w| {
            let light = Light {
                kind: light_kind::POINT,
                intensity: 40.0,
                range: 8.0,
                color: [1.0, 0.95, 0.85],
                ..Default::default()
            };
            w.insert(id(20), light).unwrap();
            w.insert(id(20), RigidBody { kind: body_kind::STATIC, friction: 0.25, ..Default::default() }).unwrap();
        })
    }

    fn refused_by(s: &Arc<WorldSnapshot>, v: &WorldView, ops: Json) -> Box<Refusal> {
        match to_world(&resolved(v, ops), Actor::Person, s, None) {
            Err(Unmapped::Refused(f)) => f,
            other => panic!("{other:?}"),
        }
    }

    fn row_pre(e: &WorldEdit) -> Vec<(pe_core::ObjectId, pe_sim::ComponentId, pe_seams::Version)> {
        e.tx.preconditions
            .iter()
            .filter_map(|p| match p {
                Precondition::Version { id, component, is, .. } => Some((*id, *component, *is)),
                _ => None,
            })
            .collect()
    }

    /// F6 of the M1 redo: `add Light` on the preset lamp replaced its light without a word. Now it is refused, with
    /// the current values, unless `replace: true`, which says old -> new (api.md 5.3).
    #[test]
    fn add_on_a_component_the_object_has_is_refused_unless_replace() {
        let (s, v) = lit();
        let light = s.component("Light").unwrap().id();
        let add_light = json!({"op": "add", "id": "/Table/Lamp", "component": "Light",
            "fields": {"kind": 0, "intensity": 1.0, "range": 3.0, "color": {"linear": [1.0, 0.8, 0.6]}}});
        let f = refused_by(&s, &v, json!([add_light]));
        assert_eq!((f.code, f.op, f.field.as_deref()), (RefusalCode::Invalid, Some(0), Some("Light")), "{}", f.message);
        assert!(f.message.contains("already has a \"Light\" component"), "{}", f.message);
        assert!(f.next.as_deref().unwrap().contains("replace: true"));
        assert_eq!(f.object.as_ref().map(|o| o.name.as_str()), Some("Lamp"));
        let d = f.details.unwrap();
        assert_eq!(d["objects"][0]["current"]["intensity"], json!(40.0), "{d}");
        assert_eq!(d["objects"][0]["current"]["range"], json!(8.0), "{d}");
        // `replace: true` replaces it: no row guard, and the outcome's diff says old -> new.
        let mut replace = add_light.clone();
        replace["replace"] = json!(true);
        let e =
            to_world(&resolved(&v, json!([replace])), Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap();
        assert!(matches!(&e.tx.ops[0], Op::SetRow { row, .. } if row.component == light));
        assert!(row_pre(&e).is_empty());
        let diff = |f: &str| e.replaced.iter().find(|d| d.field == f).map(|d| (d.before.clone(), d.after.clone()));
        assert_eq!(diff("Light.intensity"), Some((json!(40.0), json!(1.0))), "{:?}", e.replaced);
        assert_eq!(diff("Light.range"), Some((json!(8.0), json!(3.0))));
        assert_eq!(diff("Light.kind"), None, "unchanged fields aren't listed");
        // Every object has a Transform: a clean `invalid`, never the unsupported whole-Transform row.
        let f = refused_by(&s, &v, json!([{"op": "add", "id": "/Table/Ball", "component": "Transform"}]));
        assert_eq!((f.code, f.field.as_deref()), (RefusalCode::Invalid, Some("Transform")));
        // A selector: one object that has it refuses the whole change, and every such object is named.
        let f = refused_by(
            &s,
            &v,
            json!([{"op": "add", "where": {"child_of": "/Table"}, "max": 10, "component": "Body", "fields": {"friction": 0.9}}]),
        );
        assert!(f.message.starts_with("2 objects already have"), "{}", f.message);
        let names: Vec<_> =
            f.details.unwrap()["objects"].as_array().unwrap().iter().map(|o| o["name"].clone()).collect();
        assert_eq!(names, [json!("Lamp"), json!("Ball")]);
        // On an object without it: added, guarded by the zero version (absent), whatever if_version says.
        let body = s.component("Body").unwrap().id();
        let e = to_world(
            &resolved(&v, json!([{"op": "add", "id": "/Table", "component": "Body", "if_version": "any"}])),
            Actor::Person,
            &s,
            None,
        )
        .unwrap();
        assert_eq!(row_pre(&e), [(id(10), body, pe_world::GENESIS)]);
        assert!(e.replaced.is_empty());
    }

    /// "Already has" is the row as the op finds it: earlier ops of the change, a create's rows, a template's and a
    /// copy's count (coordinator, item 1).
    #[test]
    fn already_has_follows_the_change_and_its_copies() {
        let (s, v) = world_with(|w| {
            for (n, name, parent) in [(1u128, "Templates", None), (2, "box", Some(1))] {
                let text = w.blobs().put(name.as_bytes());
                w.create(id(n), parent.map(id), ALICE, ver(n as u8, 0)).unwrap();
                w.insert(id(n), Name { text }).unwrap();
            }
            w.insert(id(2), RigidBody { kind: body_kind::DYNAMIC, friction: 0.5, ..Default::default() }).unwrap();
        });
        let body = s.component("Body").unwrap().id();
        let add = |id: &str| json!({"op": "add", "id": id, "component": "Body", "fields": {"friction": 0.1}});
        // Two adds in one change: the second finds the first's row.
        let f = refused_by(&s, &v, json!([add("/Table/Lamp"), add("/Table/Lamp")]));
        assert_eq!((f.code, f.op), (RefusalCode::Invalid, Some(1)));
        // A create's components, a template's rows and a duplicate's rows.
        let create = json!({"op": "create", "parent": "/Table", "name": "c", "as": "$c", "components": {"Body": {}}});
        assert_eq!(refused_by(&s, &v, json!([create, add("$c")])).op, Some(1));
        let from_tpl = json!({"op": "create", "parent": "/Table", "name": "t", "as": "$t", "template": "box"});
        assert_eq!(refused_by(&s, &v, json!([from_tpl, add("$t")])).op, Some(1));
        let dup = json!({"op": "duplicate", "id": "/Table/Ball", "as": "$d", "parent": "/Table"});
        assert_eq!(refused_by(&s, &v, json!([dup, add("$d")])).op, Some(1));
        // Removed earlier in the change: added again, guarded by the removed row's version, so a stale remove can't
        // turn the add into an overwrite.
        let r = resolved(&v, json!([{"op": "remove", "id": "/Table/Ball", "component": "Body"}, add("/Table/Ball")]));
        let e = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap();
        let pre = row_pre(&e);
        assert_eq!(pre.len(), 1);
        assert_eq!((pre[0].0, pre[0].1), (id(30), body));
        // The fixture's rows were inserted, never edited, so their version is the zero one too; an edited row's is its
        // edit's (pe-world's Version precondition compares either).
        assert_eq!(pre[0].2, s.row_version_of(id(30), body));
    }

    /// Two plain adds racing from one read: the first applies, the second is refused `stale_version` and the first's
    /// values stay; a replace's undo restores the old row (coordinator, items 2 and 3).
    #[test]
    fn racing_plain_adds_keep_the_winner_and_a_replace_undoes() {
        let (s, v) = world_with(|w| w.set_member(ALICE, pe_world::perm::EDITOR));
        let draft = pe_world::Draft {
            author: ALICE,
            line: pe_core::LineId(Hash([7; 32])),
            chain: pe_core::ChainId(Hash([9; 32])),
            seq: 1,
        };
        let add = |friction: f64| {
            let r = resolved(
                &v,
                json!([{"op": "add", "id": "/Table/Lamp", "component": "Body", "fields": {"friction": friction}, "if_version": "any"}]),
            );
            (to_world(&r, Actor::Person, &s, None).unwrap(), r)
        };
        // `if_version: "any"`, so no object version guards them: only the row guard can tell them apart.
        let ((first, _), (second, r2)) = (add(0.25), add(0.75));
        assert!(second.tx.preconditions.iter().all(|p| matches!(p, Precondition::Version { .. })));
        let (o, after) = s.dry_run_state(Frame(10), &draft, &first.tx);
        assert!(matches!(o, pe_seams::Outcome::Applied { .. }), "{o:?}");
        let friction = |snap: &WorldSnapshot| {
            snap.fields(id(20), "Body").unwrap().into_iter().find(|(k, _)| k == "friction").map(|(_, v)| v)
        };
        assert_eq!(friction(&after), Some(pe_world::Value::F(0.25)));
        let o = crate::outcome::dry_run(&after, &r2, &second, &pe_world::Draft { seq: 2, ..draft });
        let f = o.refusal.expect("the second add is refused");
        assert_eq!(f.code, RefusalCode::StaleVersion);
        assert!(f.message.contains("Someone added a \"Body\" component"), "{}", f.message);
        assert_eq!(friction(&after), Some(pe_world::Value::F(0.25)));
        // A replace, then its undo: the old row is back.
        let (s, v) = world_with(|w| {
            w.set_member(ALICE, pe_world::perm::EDITOR);
            let light = Light { kind: light_kind::POINT, intensity: 40.0, range: 8.0, ..Default::default() };
            w.insert(id(20), light).unwrap();
        });
        let r = resolved(
            &v,
            json!([{"op": "add", "id": "/Table/Lamp", "component": "Light", "replace": true, "fields": {"intensity": 1.0}}]),
        );
        let e = to_world(&r, Actor::Person, &s, None).unwrap();
        let (o, after) = s.dry_run_state(Frame(10), &draft, &e.tx);
        let pe_seams::Outcome::Applied { inverse: Some(inverse), .. } = o else { panic!("{o:?}") };
        let intensity = |snap: &WorldSnapshot| {
            snap.fields(id(20), "Light").unwrap().into_iter().find(|(k, _)| k == "intensity").map(|(_, v)| v)
        };
        assert_eq!(intensity(&after), Some(pe_world::Value::F(1.0)));
        let undo = Transaction::decode(&inverse).unwrap();
        let (o, back) = after.dry_run_state(Frame(11), &pe_world::Draft { seq: 3, ..draft }, &undo);
        assert!(matches!(o, pe_seams::Outcome::Applied { .. }), "{o:?}");
        assert_eq!(intensity(&back), Some(pe_world::Value::F(40.0)));
        // And the outcome reports the replace.
        let o = crate::outcome::dry_run(&s, &r, &e, &draft);
        let set = o.diff.expect("a diff").set;
        assert!(
            set.iter().any(|d| d.field == "Light.range" && d.before == json!(8.0) && d.after == json!(0.0)),
            "{set:?}"
        );
    }

    /// api.md 5.3.1a (@api-eng's review): an insert applied for real makes the subtree under its parent, the top
    /// placed by its position write with its stored rotation kept and a child's rows as the content holds them, and
    /// its undo removes the whole subtree. Where the top goes is named (`parent` or `root: true`, one of the two); a
    /// name the content brings keeps a create's rules; and a subtree over a change's caps says it can't be inserted.
    #[test]
    fn an_inserted_subtree_applies_and_its_undo_removes_it_whole() {
        use pe_sim::Component as _;
        use pe_world::content::Builder;
        let (s, v) = world_with(|w| w.set_member(ALICE, pe_world::perm::EDITOR));
        let draft = pe_world::Draft {
            author: ALICE,
            line: pe_core::LineId(Hash([7; 32])),
            chain: pe_core::ChainId(Hash([9; 32])),
            seq: 1,
        };
        let row = |c: pe_sim::ComponentId, bytes: &[u8]| pe_world::edit::Row {
            component: c,
            instance: 0,
            bytes: bytes.to_vec(),
        };
        let turned = Transform {
            rot: [0.0, std::f32::consts::FRAC_1_SQRT_2, 0.0, std::f32::consts::FRAC_1_SQRT_2],
            ..Transform::local([0.0; 3])
        };
        let body = RigidBody { kind: body_kind::DYNAMIC, friction: 0.25, grabbable: 1, ..Default::default() };
        let mut b = Builder::default();
        let top = b.top(&[row(pe_sim::ComponentId::TRANSFORM, bytemuck::bytes_of(&turned))], "Crate");
        b.child(
            top,
            &[
                row(pe_sim::ComponentId::TRANSFORM, bytemuck::bytes_of(&Transform::local([0.0, 0.5, 0.0]))),
                row(RigidBody::ID, bytemuck::bytes_of(&body)),
            ],
            "Ball",
        );
        let content = b.finish();
        let at = json!({"relative_to": "parent", "offset": [0.0, 2.0, 0.0]});
        let r = resolved(
            &v,
            json!([{"op": "insert", "as": "$c", "parent": "/Shelf", "content": content.to_text(),
                "components": {"Transform": {"position": at}}}]),
        );
        let e = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap();
        let (o, after) = s.dry_run_state(Frame(10), &draft, &e.tx);
        let pe_seams::Outcome::Applied { created, inverse: Some(inverse), .. } = o else { panic!("{o:?}") };
        assert_eq!(created.len(), 2);
        let (crate_id, ball) = (created[0], created[1]);
        assert_eq!(after.parent(crate_id), Some(id(40)), "the top is under the shelf");
        assert_eq!(after.parent(ball), Some(crate_id), "the child under the top");
        assert_eq!(after.name(crate_id).as_deref(), Some("Crate"));
        let shelf = after.world_transform(id(40)).unwrap();
        let placed = after.world_transform(crate_id).unwrap();
        let up = after.offset_in(crate_id, Some(id(40))).unwrap();
        assert!(near(up.0, [0.0, 2.0, 0.0]), "{up:?} (shelf {shelf:?}, top {placed:?})");
        // The shelf is unturned, so the top's world rotation is its stored one.
        let kept = placed.rot.iter().zip(turned.rot).all(|(a, b)| (a - b).abs() < 1e-6);
        assert!(kept, "the stored rotation is kept: {:?}", placed.rot);
        let ball_body = after.fields(ball, "Body").unwrap();
        assert_eq!(
            Some(ball_body),
            s.decode_row_of(RigidBody::ID, bytemuck::bytes_of(&body)),
            "a child's rows unchanged"
        );
        let undo = Transaction::decode(&inverse).unwrap();
        let (o, back) = after.dry_run_state(Frame(11), &pe_world::Draft { seq: 2, ..draft }, &undo);
        assert!(matches!(o, pe_seams::Outcome::Applied { .. }), "{o:?}");
        assert!(!back.exists(crate_id) && !back.exists(ball), "the undo removes the whole subtree");
        assert_eq!(back.all().len(), s.all().len());

        // Where the top goes: neither, or both, is refused before anything else.
        let text = content.to_text();
        let refused = |ops: Json| resolve_tx(&v, &tx(ops), &|_| None).err().map(|f| (f.code, f.message));
        for op in [
            json!({"op": "insert", "content": text}),
            json!({"op": "insert", "content": text, "parent": "/Shelf", "root": true}),
        ] {
            let (code, msg) = refused(json!([op])).expect("refused");
            assert_eq!(code, RefusalCode::Invalid);
            assert!(msg.contains("\"root\": true"), "{msg}");
        }
        assert!(refused(json!([{"op": "insert", "content": text, "root": true}])).is_none(), "a root on purpose");
        let (code, msg) = refused(json!([{"op": "insert", "content": "pe1c:zz", "root": true}])).unwrap();
        assert_eq!(code, RefusalCode::Invalid);
        assert!(msg.contains("lower-case hex") && !msg.contains("Malformed"), "words, not Debug: {msg}");

        // (12-17, the coordinator's ruling) A domain's settings (`World settings`: its Limits, Access or Invited row)
        // never come in with content, said in words rather than as a component this domain lacks. Red for Invited without
        // its own check: "no component #12".
        use pe_world::components::{Access, Invited, Limits, ids};
        for (c, bytes) in [
            (ids::LIMITS, bytemuck::bytes_of(&Limits { max_shapes: 900 }).to_vec()),
            (ids::ACCESS, bytemuck::bytes_of(&Access::default()).to_vec()),
            (ids::INVITED, bytemuck::bytes_of(&<Invited as bytemuck::Zeroable>::zeroed()).to_vec()),
        ] {
            let mut b = Builder::default();
            b.top(
                &[row(pe_sim::ComponentId::TRANSFORM, bytemuck::bytes_of(&Transform::local([0.0; 3]))), row(c, &bytes)],
                "World settings",
            );
            let ops = json!([{"op": "insert", "parent": "/Shelf", "content": b.finish().to_text()}]);
            match to_world(&resolved(&v, ops), Actor::Person, &s, None) {
                Err(Unmapped::Refused(f)) => {
                    assert_eq!((f.code, f.op), (RefusalCode::Invalid, Some(0)), "{c:?}");
                    assert!(f.message.contains("World settings") && !f.message.contains('#'), "{}", f.message);
                }
                other => panic!("{c:?}: {other:?}"),
            }
        }

        // A name the content brings keeps a create's rules.
        for bad in ["", "a/b"] {
            let mut b = Builder::default();
            b.top(&[], bad);
            let ops = json!([{"op": "insert", "parent": "/Shelf", "content": b.finish().to_text()}]);
            match to_world(&resolved(&v, ops), Actor::Person, &s, None) {
                Err(Unmapped::Refused(f)) => {
                    assert_eq!((f.code, f.op), (RefusalCode::Invalid, Some(0)), "{bad:?}");
                    assert!(f.message.contains("no `/`"), "{}", f.message);
                }
                other => panic!("{bad:?}: {other:?}"),
            }
        }

        // Over the caps: 300 distinct names are past the change's 8 KiB of names; 4,100 objects are past its edits.
        let mut b = Builder::default();
        let top = b.top(&[], "Box of names");
        for k in 0..300 {
            b.child(top, &[], &format!("a rather long name, number {k:03}"));
        }
        let ops = json!([{"op": "insert", "parent": "/Shelf", "content": b.finish().to_text()}]);
        match to_world(&resolved(&v, ops), Actor::Person, &s, None) {
            Err(Unmapped::Refused(f)) => {
                assert_eq!(f.code, RefusalCode::TooLarge);
                assert!(f.message.contains("too many files and names to move at once"), "{}", f.message);
                let d = f.details.expect("the count");
                assert_eq!(d["limit"], json!(INLINE_MAX));
                assert!(d["bytes"].as_u64().unwrap() > INLINE_MAX as u64, "{d}");
            }
            other => panic!("{other:?}"),
        }
        let mut b = Builder::default();
        let top = b.top(&[], "Crate");
        for _ in 0..4_100 {
            b.child(top, &[], "Ball");
        }
        let ops = json!([{"op": "insert", "parent": "/Shelf", "content": b.finish().to_text()}]);
        let (code, msg) = refused(ops).expect("refused");
        assert_eq!(code, RefusalCode::TooLarge);
        assert!(msg.contains("4101 objects") && msg.contains("too many parts"), "{msg}");
    }

    /// An imported model goes in with its links, and its drawn mesh, too long for an entry, into the store: the outcome
    /// after a dry run holds each link to the new objects.
    #[test]
    fn an_insert_keeps_its_links_and_brings_a_large_drawn_mesh() {
        use pe_world::components::{Material, Renderer, Standard};
        use pe_world::content::Builder;
        let (s, v) = world_with(|w| {
            w.set_member(ALICE, pe_world::perm::EDITOR);
            let paint = w.insert(id(20), Material::default());
            paint.unwrap();
            w.insert(id(20), Standard::default()).unwrap();
            for n in [10, 30] {
                let r = Renderer { mesh: BuiltinMesh::Box.blob(), material: id(20), ..Default::default() };
                w.insert(id(n), r).unwrap();
            }
        });
        let table = s.object_content(id(10), Pos::ORIGIN, Some(ALICE)).expect("the Table's content");
        let insert = |c: &pe_world::content::Content| {
            let r = resolved(&v, json!([{"op": "insert", "parent": "/Shelf", "content": c.to_text()}]));
            to_world(&r, Actor::Person, &s, None)
        };
        let e = insert(&table).map_err(|e| format!("{e:?}")).expect("it goes in");
        let links = e.tx.ops.iter().filter(|o| matches!(o, Op::SetLink { id: Target::New(_), to: Target::New(_), .. }));
        assert_eq!(links.count(), 2, "{:?}", e.tx.ops);
        assert!(e.tx.inline.iter().all(|b| BuiltinMesh::named(&BlobRef::of(b)).is_none()), "no built-in mesh travels");
        let draft = pe_world::Draft {
            author: ALICE,
            line: pe_core::LineId(Hash([7; 32])),
            chain: pe_core::ChainId(Hash([9; 32])),
            seq: 1,
        };
        let (o, after) = s.dry_run_state(Frame(10), &draft, &e.tx);
        let pe_seams::Outcome::Applied { created, .. } = o else { panic!("{o:?}") };
        let named = |n: &str| *created.iter().find(|o| after.name(**o).as_deref() == Some(n)).expect("made");
        for user in ["Table", "Ball"] {
            let row: Renderer = bytemuck::pod_read_unaligned(after.raw_row(named(user), ids::RENDERER).unwrap());
            assert_eq!(row.material, named("Lamp"), "{user}: the copy's own material");
        }
        // A drawn mesh past an entry's size, as an .obj's surface is; a collision mesh past it is refused.
        let mesh = file_of(&pe_mesh::DISPLAY_MAGIC, 2 << 20, 5);
        let model = |c: pe_sim::ComponentId, bytes: &dyn Fn(BlobRef) -> Vec<u8>| {
            let mut b = Builder::default();
            let r = b.blob(&mesh);
            b.top(&[Row { component: c, instance: 0, bytes: bytes(r) }], "Model");
            b.finish()
        };
        let drawn = model(ids::RENDERER, &|mesh| bytemuck::bytes_of(&Renderer { mesh, ..Default::default() }).to_vec());
        let e = insert(&drawn).map_err(|e| format!("{e:?}")).expect("it goes in");
        assert!(e.tx.blobs.contains(&BlobRef::of(&mesh)) && e.blobs.contains(&mesh));
        assert!(e.tx.inline.iter().all(|b| b.len() < 100), "only its name is in the entry");
        assert_eq!(insert_fits(&[(BlobRef::of(&mesh), false)]), Ok(()));
        let solid = model(ids::COLLIDER, &|mesh| bytemuck::bytes_of(&Collider { mesh, ..Default::default() }).to_vec());
        assert!(matches!(insert(&solid), Err(Unmapped::Refused(f)) if f.code == RefusalCode::TooLarge));
        assert!(insert_fits(&[(BlobRef::of(&mesh), true)]).is_err());
    }

    /// (v0.3.0; @coordinator-opus) A folder of eight songs just under 7 MiB, each with the longest manifest that
    /// travels in the entry (236 bytes, blobs.md 2a), and the list that plays them, goes in as one change and out again as
    /// one undo. 40 such songs don't, said in plain words.
    #[test]
    fn a_folder_of_eight_songs_is_inserted_and_undone_in_one_change() {
        use pe_world::components::{File, Playlist, file_kind, ids};
        use pe_world::content::Builder;
        let (s, v) = world_with(|w| w.set_member(ALICE, pe_world::perm::EDITOR));
        let row = |c: pe_sim::ComponentId, bytes: &[u8]| pe_world::edit::Row {
            component: c,
            instance: 0,
            bytes: bytes.to_vec(),
        };
        // The songs differ in their last piece only, so the store holds little. The content leaves the pieces out, as a
        // file brought in on this machine does.
        let start = vec![0u8; 6 << 20];
        let song = |k: u8| {
            let mut bytes = std::io::Read::chain(&start[..], std::io::Read::take(std::io::repeat(k), 1000));
            let (content, len) = pe_world::file::take_in(&mut bytes, s.blob_store()).expect("taken in");
            assert_eq!((content.len, len), (236, (6 << 20) + 1000), "the longest manifest that travels in the entry");
            File { content, len, kind: file_kind::SOUND, ..Default::default() }
        };
        let folder = |n: u8| {
            let songs: Vec<File> = (0..n).map(song).collect();
            let mut list = Playlist::default();
            for (k, f) in songs.iter().take(Playlist::MAX_CLIPS).enumerate() {
                (list.clips[k], list.lengths[k]) = (f.content, 1_000_000);
            }
            let mut b = Builder::default();
            let top = b.top(&[row(ids::PLAYLIST, bytemuck::bytes_of(&list))], "Album");
            for (k, f) in songs.iter().enumerate() {
                b.child(top, &[row(ids::FILE, bytemuck::bytes_of(f))], &format!("Song {k}.flac"));
            }
            let mut c = b.finish();
            for f in &songs {
                c.blobs.insert(f.content.hash, s.blob_store().get(&f.content).expect("its manifest").to_vec());
            }
            (songs, c)
        };
        let insert = |c: &pe_world::content::Content| {
            let r = resolved(&v, json!([{"op": "insert", "parent": "/Shelf", "content": c.to_text()}]));
            to_world(&r, Actor::Person, &s, None).map(|e| (r, e))
        };
        let (songs, album) = folder(8);
        let (r, e) = insert(&album).map_err(|e| format!("{e:?}")).expect("eight songs in one change");
        let names: usize = e.tx.inline.iter().map(Vec::len).sum();
        assert!(names > 8 * 236 && names <= INLINE_MAX, "{names} bytes, past the old 1 KiB");
        let draft = pe_world::Draft {
            author: ALICE,
            line: pe_core::LineId(Hash([7; 32])),
            chain: pe_core::ChainId(Hash([9; 32])),
            seq: 1,
        };
        assert!(crate::outcome::dry_run(&s, &r, &e, &draft).refusal.is_none());
        let (o, after) = s.dry_run_state(Frame(10), &draft, &e.tx);
        let pe_seams::Outcome::Applied { created, inverse: Some(inverse), .. } = o else { panic!("{o:?}") };
        assert_eq!(created.len(), 9);
        for (&id, f) in created[1..].iter().zip(&songs) {
            let held = after.fields(id, "File").expect("a file").into_iter().find(|(k, _)| k == "content");
            let want = s.decode_row_of(ids::FILE, bytemuck::bytes_of(f)).unwrap();
            assert_eq!(held, want.into_iter().find(|(k, _)| k == "content"));
        }
        let undo = Transaction::decode(&inverse).unwrap();
        let (o, back) = after.dry_run_state(Frame(11), &pe_world::Draft { seq: 2, ..draft }, &undo);
        assert!(matches!(o, pe_seams::Outcome::Applied { .. }), "{o:?}");
        assert!(created.iter().all(|&id| !back.exists(id)), "the undo removes the whole folder");
        match insert(&folder(40).1) {
            Err(Unmapped::Refused(f)) => {
                assert_eq!(f.code, RefusalCode::TooLarge);
                assert!(f.message.contains("too many files and names to move at once"), "{}", f.message);
            }
            other => panic!("40 songs: {:?}", other.map(|_| ())),
        }
    }

    /// The M1 recordings' `create`s gave a query's output back (`"material": null`, `"Name": {"text": …}`) and were
    /// refused as "not wired": a blob field takes null for none, and Name.text names (api.md 5.3).
    #[test]
    fn blob_fields_take_null_and_name_text_names() {
        let (s, v) = world();
        // A rename: the Name row with the new text, its bytes carried inline.
        let r = resolved(&v, json!([{"op": "set", "id": "/Table/Ball", "field": "Name.text", "value": "Red ball"}]));
        let e = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap();
        let name_id = s.component("Name").unwrap().id();
        assert!(
            matches!(&e.tx.ops[0], Op::SetRow { id: Target::Existing(o), row } if *o == id(30) && row.component == name_id)
        );
        assert_eq!(e.tx.inline, [b"Red ball".to_vec()]);
        // A non-string name, and a name past NAME_MAX, are invalid.
        let f = |ops: Json| match to_world(&resolved(&v, ops), Actor::Person, &s, None) {
            Err(Unmapped::Refused(f)) => f.code,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            f(json!([{"op": "set", "id": "/Table/Ball", "field": "Name.text", "value": 3}])),
            RefusalCode::Invalid
        );
        for bad in ["", "a/b"] {
            assert_eq!(
                f(json!([{"op": "set", "id": "/Table/Ball", "field": "Name.text", "value": bad}])),
                RefusalCode::Invalid,
                "{bad:?}"
            );
        }
        let long = "n".repeat(NAME_MAX + 1);
        assert_eq!(
            f(json!([{"op": "set", "id": "/Table/Ball", "field": "Name.text", "value": long}])),
            RefusalCode::Invalid
        );
        // A create carrying a query's Name (same text) and a null blob: accepted; another text is refused.
        let create = |text: &str| {
            json!([{"op": "create", "parent": "/Table", "name": "Cube", "components": {
                "Name": {"text": text}, "Collider": {"kind": 1, "size": [0.1, 0.1, 0.1], "mesh": null}}}])
        };
        let e = to_world(&resolved(&v, create("Cube")), Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap();
        let Op::Create { rows, .. } = &e.tx.ops[0] else { panic!("{:?}", e.tx.ops) };
        assert_eq!(rows.iter().filter(|r| r.component == name_id).count(), 1, "one Name row");
        assert_eq!(f(create("Other")), RefusalCode::Invalid);
        // Any other blob value: invalid, never an internal error.
        let r = resolved(&v, json!([{"op": "set", "id": "/Table/Ball", "field": "Collider.mesh", "value": "b:00"}]));
        match to_world(&r, Actor::Person, &s, None) {
            Err(Unmapped::Refused(f)) => assert!(f.message.contains("or null"), "{}", f.message),
            Err(Unmapped::Failed(e)) if e.code == ErrorCode::Internal => panic!("still not wired: {}", e.message),
            other => panic!("{other:?}"),
        }
    }

    /// The agent-tooling item: "double the balls" is one op, each source copied `count` times, `step` apart.
    #[test]
    fn a_bulk_duplicate_copies_each_source_count_times_step_apart() {
        let (s, v) = world_with(|w| {
            w.insert(id(20), RigidBody { kind: body_kind::DYNAMIC, friction: 0.5, ..Default::default() }).unwrap();
        });
        // The Lamp and the Ball (both under the Table, at its local [0, 1, 0]), two copies each, 0.5 m apart in x.
        let r = resolved(
            &v,
            json!([{"op": "duplicate", "where": {"child_of": "/Table"}, "max": 10, "count": 2, "step": [0.5, 0.0, 0.0]}]),
        );
        assert_eq!(r.new_count, 4);
        let e = to_world(&r, Actor::Person, &s, None).map_err(|e| format!("{e:?}")).unwrap();
        let copies: Vec<_> = e.tx.ops.iter().filter(|o| matches!(o, Op::Copy { .. })).collect();
        assert_eq!(copies.len(), 4);
        assert!(
            matches!(copies[0], Op::Copy { source: Target::Existing(o), parent: Target::Existing(p), .. } if *o == id(20) && *p == id(10))
        );
        // Each copy's position, in the Table's frame: the source's [0, 1, 0] plus k steps.
        let xs: Vec<[f64; 3]> = e.tx.ops.iter().filter(|o| matches!(o, Op::SetField { .. })).map(f3).collect();
        assert_eq!(xs.len(), 4, "{:?}", e.tx.ops);
        for (x, want) in xs.iter().zip([[0.5, 1.0, 0.0], [1.0, 1.0, 0.0], [0.5, 1.0, 0.0], [1.0, 1.0, 0.0]]) {
            assert!(near(*x, want), "{x:?} != {want:?}");
        }
        // `as` names one copy only; count is 1..=1000.
        let refused = |ops: Json| resolve_tx(&v, &tx(ops), &|_| None).map(|_| ()).unwrap_err().code;
        assert_eq!(
            refused(json!([{"op": "duplicate", "id": "/Table/Ball", "as": "$b", "count": 2}])),
            RefusalCode::Invalid
        );
        assert_eq!(refused(json!([{"op": "duplicate", "id": "/Table/Ball", "count": 0}])), RefusalCode::Invalid);
        // Without step: one copy where its source is, as before.
        let r = resolved(&v, json!([{"op": "duplicate", "id": "/Table/Ball", "as": "$b"}]));
        let e = to_world(&r, Actor::Person, &s, None).unwrap();
        assert_eq!(e.tx.ops.len(), 1);
    }

    #[test]
    fn object_refs_and_keys_encode_as_pe_world_reads_them() {
        let o = id(0x1234_5678_9abc_def0_1122_3344_5566_7788);
        let b = encode_one(FieldKind::ObjectRef, &json!(ObjectId::from(o).to_string())).unwrap();
        assert_eq!(bytemuck::pod_read_unaligned::<pe_core::ObjectId>(&b), o);
        let none = encode_one(FieldKind::ObjectRef, &Json::Null).unwrap();
        assert!(bytemuck::pod_read_unaligned::<pe_core::ObjectId>(&none).is_none());
        let m = encode_one(FieldKind::MemberKey, &json!(MemberId::from(ALICE).to_string())).unwrap();
        assert_eq!(m, ALICE.0);
        assert_eq!(encode_one(FieldKind::U16, &json!(70_000)), Err("an integer in the field's range"));
        assert_eq!(encode_one(FieldKind::F32, &json!(1e300)), Err("a number within f32's range"));
        assert_eq!(encode_one(FieldKind::I8, &json!(-128)).unwrap(), [0x80]);
    }

    /// A `$name` in a link field is the object this change makes, made before the op or after it, in a `create`'s
    /// components, a `set` and an `add`; the row itself holds no made-up id. An id alone stays a plain write.
    #[test]
    fn a_link_may_name_an_object_the_change_makes() {
        use pe_world::test_util::{link_desc, register_links};
        let c = link_desc().id();
        let (s, v) = world_with(register_links);
        let ops = |ops: Json| {
            let r = resolved(&v, ops);
            to_world(&r, Actor::Person, &s, None).map(|e| e.tx.ops)
        };
        let lamp = || json!(ObjectId::from(id(20)).to_string());
        let link = |id, field, element, to| Op::SetLink { id, component: c, instance: 0, field, element, to };
        let cup = |k| json!({"op": "create", "as": k, "parent": "/Table", "name": "Cup"});
        let made = ops(json!([
            {"op": "create", "as": "$a", "parent": "/Table", "name": "User",
             "components": {"Links": {"to": "$b", "two": [lamp(), "$a"]}}},
            cup("$b"),
            {"op": "set", "id": "/Shelf", "field": "Links.to", "value": "$b"},
        ]))
        .unwrap();
        let Op::Create { rows, .. } = &made[0] else { panic!("{made:?}") };
        let row = rows.iter().find(|r| r.component == c).expect("its row");
        assert!(row.bytes.iter().all(|b| *b == 0), "no link in the row");
        let (a, b) = (Target::New(0), Target::New(1));
        assert_eq!(made[1..4], [link(a, 0, 0, b), link(a, 1, 0, Target::Existing(id(20))), link(a, 1, 1, a)]);
        assert!(matches!(made[4], Op::Create { new: 1, .. }), "{made:?}");
        assert_eq!(made[5..], [link(Target::Existing(id(40)), 0, 0, b)]);
        // A whole row added, its links after it; one emptied beside a new one.
        let added = ops(json!([cup("$b"), {"op": "add", "id": "/Shelf", "component": "Links",
            "fields": {"two": [null, "$b"]}}]))
        .unwrap();
        let shelf = Target::Existing(id(40));
        assert!(matches!(&added[1], Op::SetRow { id, row } if *id == shelf && row.component == c), "{added:?}");
        assert_eq!(added[2..], [link(shelf, 1, 0, Target::Root), link(shelf, 1, 1, Target::New(0))]);
        // By id: a plain write of the field, as before.
        let plain = ops(json!([{"op": "set", "id": "/Shelf", "field": "Links.to", "value": lamp()}])).unwrap();
        assert!(matches!(&plain[..], [Op::SetField { value, .. }] if *value == bytemuck::bytes_of(&id(20))));
        // Refused, saying what the field takes.
        for (value, code, says) in [
            (json!("$nobody"), RefusalCode::InChange, "doesn't create"),
            (json!("/Table/Lamp"), RefusalCode::Invalid, "Links.to takes the id (o:...) of an object, the $name"),
            (json!(7), RefusalCode::Invalid, "or null."),
        ] {
            let Err(Unmapped::Refused(f)) =
                ops(json!([{"op": "set", "id": "/Shelf", "field": "Links.to", "value": value}]))
            else {
                panic!("not refused: {value}")
            };
            assert_eq!((f.code, f.field.as_deref()), (code, Some("Links.to")), "{}", f.message);
            assert!(f.message.contains(says), "{}", f.message);
        }
    }

    #[test]
    fn bad_values_are_refused_and_unwired_ops_fail() {
        let (s, v) = world();
        let refused = |ops: Json, field: &str| {
            let r = resolved(&v, ops);
            match to_world(&r, Actor::Person, &s, None) {
                Err(Unmapped::Refused(f)) => {
                    assert_eq!(
                        (f.code, f.op, f.field.as_deref()),
                        (RefusalCode::Invalid, Some(0), Some(field)),
                        "{}",
                        f.message
                    )
                }
                other => panic!("{other:?}"),
            }
        };
        refused(
            json!([{"op": "set", "id": "/Table/Ball", "field": "Body.friction", "value": "fast"}]),
            "Body.friction",
        );
        refused(json!([{"op": "set", "id": "/Table/Ball", "field": "Body.nope", "value": 1}]), "Body.nope");
        refused(json!([{"op": "set", "id": "/Table/Ball", "field": "Nope.x", "value": 1}]), "Nope.x");
        refused(json!([{"op": "set", "id": "/Table/Ball", "field": "Body.grabbable", "value": 300}]), "Body.grabbable");
        let failed = |ops: Json| {
            let r = resolved(&v, ops);
            assert!(
                matches!(to_world(&r, Actor::Person, &s, None), Err(Unmapped::Failed(e)) if e.code == ErrorCode::Internal)
            );
        };
        // A whole Transform row isn't written yet; on an object with a Transform (every one) `add` is refused first.
        refused(
            json!([{"op": "add", "id": "/Table/Ball", "component": "Transform", "fields": {"scale": [1, 1, 1]}}]),
            "Transform",
        );
        failed(
            json!([{"op": "add", "id": "/Table/Ball", "component": "Transform", "replace": true, "fields": {"scale": [1, 1, 1]}}]),
        );
        // A create without a template takes a Transform: a default row, then its fields as writes.
        let r = resolved(
            &v,
            json!([{"op": "create", "parent": "/Table", "name": "x", "components": {"Transform": {"scale": [2, 2, 2]}}}]),
        );
        let w = to_world(&r, Actor::Person, &s, None).expect("mapped");
        let Op::Create { rows, .. } = &w.tx.ops[0] else { panic!("{:?}", w.tx.ops) };
        assert!(rows.iter().any(|r| r.component == pe_sim::ComponentId::TRANSFORM), "{rows:?}");
        assert!(matches!(w.tx.ops[1], Op::SetField { .. }), "{:?}", w.tx.ops);
        // A version this API didn't give out.
        let m = crate::query::mem::Mem::pit(0);
        let r = resolve_tx(&m, &tx(json!([{"op": "delete", "id": "/Table"}])), &|_| None).unwrap();
        assert!(
            matches!(to_world(&r, Actor::Person, &s, None), Err(Unmapped::Refused(f)) if f.code == RefusalCode::Invalid)
        );
    }

    fn hx(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// Standard padded base64, for the blob tests.
    fn b64(bytes: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for c in bytes.chunks(3) {
            let n = c.iter().enumerate().fold(0u32, |n, (k, b)| n | u32::from(*b) << (16 - 8 * k));
            for k in 0..4 {
                out.push(if k <= c.len() { A[(n >> (18 - 6 * k) & 63) as usize] as char } else { '=' });
            }
        }
        out
    }

    #[test]
    fn base64_reads_one_encoding_of_each_byte_string() {
        for n in 0..8 {
            let bytes: Vec<u8> = (0..n).map(|i| (i * 89 + 7) as u8).collect();
            assert_eq!(base64(&b64(&bytes)).as_deref(), Some(&bytes[..]), "{n} bytes");
        }
        for bad in ["A", "AB=", "A===", "AA=A", "AB==AAAA", "AB c", "AB==", "AAB="] {
            // "AB==" and "AAB=" leave padded bits set: B is 000001, so "AB==" isn't "AA==".
            assert_eq!(base64(bad), None, "{bad:?}");
        }
        assert_eq!(base64("AA==").as_deref(), Some(&[0u8][..]));
    }

    /// `magic`, then bytes that differ from one `step` to another, `n` in all.
    fn file_of(magic: &[u8], n: u32, step: u32) -> Vec<u8> {
        magic.iter().copied().chain((magic.len() as u32..n).map(|i| (i * step % 241) as u8)).collect()
    }
    /// A PNG's parts with nonsense in them, `n` bytes in all.
    fn picture_of(n: u32, step: u32) -> Vec<u8> {
        let part = |kind, n: u32| [&(n - 12).to_be_bytes()[..], &file_of(kind, n - 4, step)].concat();
        let end = b"\0\0\0\0IEND\xaeB`\x82";
        [&b"\x89PNG\r\n\x1a\n"[..], &part(b"IHDR", 25), &part(b"IDAT", n - 45), end].concat()
    }

    /// W7 (api.md 5.3, blobs.md): a collision mesh over 256 B given as bytes rides in the entry (carried); a drawn one goes
    /// into the store but not the entry, for the other members to fetch; a picture goes in as a file, its manifest and its
    /// chunks; a blob the store holds can be named by hash, and one it lacks can't.
    #[test]
    fn a_blob_field_takes_its_bytes_or_the_hash_of_a_blob_this_machine_holds() {
        use pe_world::file::{MAX_FILE, Manifest};
        let held = file_of(&pe_mesh::DISPLAY_MAGIC, 700, 5);
        let (s, v) = world_with(|w| {
            w.blobs().put(&held);
        });
        let (hull, picture) = (file_of(&pe_mesh::HULL_MAGIC, 776, 3), picture_of(5000, 7));
        let ops = json!([
            {"op": "add", "id": "/Table/Ball", "component": "Collider", "fields": {"mesh": {"bytes": b64(&hull)}}},
            {"op": "add", "id": "/Table/Lamp", "component": "Standard", "fields": {"color_map": {"bytes": b64(&picture)}}},
            {"op": "add", "id": "/Shelf", "component": "Renderer",
             "fields": {"mesh": {"hash": hx(&BlobRef::of(&held).hash), "len": 700}}}
        ]);
        let e = to_world(&resolved(&v, ops), Actor::Person, &s, None).unwrap();
        let [_, manifest, _, _] = &e.blobs[..] else { panic!("{} blobs", e.blobs.len()) };
        assert_eq!(e.blobs, [hull.clone(), manifest.clone(), held.clone(), picture.clone()], "all go into the store");
        assert_eq!(e.tx.inline, inline_of_all(&[&hull, manifest]), "a drawn mesh isn't in the entry");
        let refs: Vec<BlobRef> = e.blobs[..3].iter().map(|b| BlobRef::of(b)).collect();
        assert_eq!(e.tx.blobs, refs, "the picture's bytes are named by its manifest alone");
        let m = Manifest::decode(manifest, MAX_FILE).expect("a file");
        assert_eq!((m.len(), m.chunks().collect::<Vec<_>>()), (5000, vec![BlobRef::of(&picture)]));
        let Op::SetRow { row, .. } = &e.tx.ops[0] else { panic!("{:?}", e.tx.ops[0]) };
        let c: Collider = bytemuck::pod_read_unaligned(&row.bytes);
        assert_eq!((c.mesh, c.active, c.size), (refs[0], 1, [0.5; 3]), "the rest from its defaults");
        // A blob this machine doesn't hold can't be named by hash.
        let missing = json!([{"op": "add", "id": "/Shelf", "component": "Renderer",
            "fields": {"mesh": {"hash": hx(&[9; 32]), "len": 10}}}]);
        let f = refused_by(&s, &v, missing);
        assert_eq!(f.code, RefusalCode::Invalid);
        assert!(f.message.contains("doesn't hold blob"), "{}", f.message);
        // Nor anything else: bytes that aren't base64, other keys, a bare string, another built-in mesh.
        let bad = [json!({"bytes": "not base64!"}), json!({"bytes": "AA==", "len": 1}), json!("AA=="), json!("cone")];
        for value in bad {
            let f = refused_by(
                &s,
                &v,
                json!([{"op": "add", "id": "/Shelf", "component": "Renderer", "fields": {"mesh": value}}]),
            );
            assert_eq!(f.code, RefusalCode::Invalid, "{value}");
        }
        // `null` is still none, and a built-in mesh needs no bytes, by name or as another query's hash.
        let flat = BuiltinMesh::Flat.blob();
        for (value, mesh) in [
            (Json::Null, BlobRef::NONE),
            (json!("flat"), flat),
            (json!({"hash": hx(&flat.hash), "len": flat.len}), flat),
        ] {
            let ops = json!([{"op": "add", "id": "/Shelf", "component": "Renderer", "fields": {"mesh": value}}]);
            let e = to_world(&resolved(&v, ops), Actor::Person, &s, None).unwrap();
            let Op::SetRow { row, .. } = &e.tx.ops[0] else { panic!("{:?}", e.tx.ops[0]) };
            let r: pe_world::components::Renderer = bytemuck::pod_read_unaligned(&row.bytes);
            assert_eq!((r.mesh, e.tx.blobs.len(), e.blobs.len(), e.tx.inline.len()), (mesh, 0, 0, 0));
        }
    }

    fn inline_of_all(blobs: &[&Vec<u8>]) -> Vec<Vec<u8>> {
        let mut out: Vec<Vec<u8>> = blobs.iter().map(|b| b.to_vec()).collect();
        out.sort_by_key(|b| BlobRef::of(b).hash);
        out
    }

    /// A file of the wrong kind is refused with what it is, given by its bytes or named by its hash. One whose bytes
    /// aren't here yet goes through, with a note.
    #[test]
    fn a_link_refuses_the_wrong_kind_of_file_and_says_when_it_can_t_tell() {
        let (picture, song) = (picture_of(400, 7), file_of(b"fLaC", 400, 3));
        let (mut held, mut away) = (BlobRef::NONE, BlobRef::NONE);
        let (s, v) = world_with(|w| {
            let take = |store: &BlobStore, f: &[u8]| pe_world::file::take_in(&mut &f[..], store).unwrap().0;
            held = take(w.blobs(), &song);
            // Only this one's manifest is here.
            let other = BlobStore::default();
            away = take(&other, &song[..300]);
            w.blobs().put(&other.get(&away).unwrap());
            w.insert(id(20), pe_world::components::Standard::default()).unwrap();
        });
        let named = |r: BlobRef| json!({"hash": hx(&r.hash), "len": r.len});
        let set =
            |field: &str, value: Json| json!([{"op": "set", "id": "/Table/Lamp", "field": field, "value": value}]);
        for (field, value, says) in [
            ("Standard.color_map", json!({"bytes": b64(&song)}), "takes a Texture2D, and this is a sound."),
            ("Standard.color_map", named(held), "takes a Texture2D, and this is a sound."),
            ("Standard.color_map", named(BlobRef::of(b"Lamp")), "takes a file, and that blob isn't one"),
        ] {
            let f = refused_by(&s, &v, set(field, value));
            assert_eq!((f.code, f.field.as_deref()), (RefusalCode::Invalid, Some(field)));
            assert!(f.message.contains(says), "{}", f.message);
        }
        for (component, says) in [
            ("Renderer", "Renderer.mesh takes a Mesh, and this is a picture."),
            ("Collider", "Collider.mesh takes a CollisionMesh, and this is a picture."),
        ] {
            let f = refused_by(
                &s,
                &v,
                json!([{"op": "add", "id": "/Shelf", "component": component,
                "fields": {"mesh": {"bytes": b64(&picture)}}}]),
            );
            assert_eq!(f.message, says);
        }
        let e = to_world(&resolved(&v, set("Standard.color_map", named(away))), Actor::Person, &s, None).unwrap();
        assert!(e.notes[..].iter().any(|n| n.contains("its type wasn't checked")), "{:?}", e.notes);
        let e = to_world(
            &resolved(&v, set("Standard.color_map", json!({"bytes": b64(&picture)}))),
            Actor::Person,
            &s,
            None,
        );
        assert_eq!(e.unwrap().notes, [""; 0]);
        // A song's own notes stay in it, and whoever gave it reads so.
        let e = to_world(&resolved(&v, set("Sound.asset", json!({"bytes": b64(&song)}))), Actor::Person, &s, None);
        let notes = e.unwrap().notes;
        assert!(notes.iter().any(|n| n.contains("Sound.asset is shared as it is")), "{notes:?}");
    }

    /// `Renderer.material` takes an object with a `Material`, one this change makes or gives one to as well.
    #[test]
    fn a_renderer_names_only_an_object_with_a_material() {
        use pe_world::components::Material;
        let (s, v) = world_with(|w| w.insert(id(20), Material::default()).unwrap());
        let at = |n| json!(ObjectId::from(id(n)).to_string());
        let paint = |to: Json| {
            json!({"op": "add", "id": "/Shelf", "component": "Renderer",
            "fields": {"mesh": "box", "material": to}})
        };
        let ok =
            |ops: Json| to_world(&resolved(&v, ops), Actor::Person, &s, None).map(|_| ()).map_err(|e| format!("{e:?}"));
        ok(json!([paint(at(20))])).unwrap();
        ok(json!([paint(Json::Null)])).unwrap();
        ok(json!([paint(at(10)), {"op": "add", "id": "/Table", "component": "Material"}])).unwrap();
        let make = |c: Json| json!({"op": "create", "as": "$m", "parent": "/Shelf", "name": "Paint", "components": c});
        ok(json!([paint(json!("$m")), make(json!({"Material": {}, "Standard": {}}))])).unwrap();
        for (ops, who) in [
            (json!([paint(at(10))]), "\"Table\""),
            (json!([make(json!({})), paint(json!("$m"))]), "\"Paint\""),
            (json!([{"op": "remove", "id": "/Table/Lamp", "component": "Material"}, paint(at(20))]), "\"Lamp\""),
        ] {
            let last = ops.as_array().unwrap().len() as u32 - 1;
            let f = refused_by(&s, &v, ops);
            assert_eq!(f.message, format!("Renderer.material names {who}, which has no Material."));
            assert_eq!((f.op, f.field.as_deref()), (Some(last), Some("Renderer.material")));
        }
    }

    /// How far things are there can be set in a domain that never had a range, once the game has such domains; before that nobody
    /// could join it, and there is no such component.
    #[test]
    fn a_range_is_set_where_there_was_none() {
        use pe_world::components::{Access, SimRange};
        let ops = || json!([{"op": "add", "id": "/Shelf", "component": "SimRange", "fields": {"cells": 2}}]);
        let settings = |w: &mut World| w.set_access(id(40), Access::default()).unwrap();
        let (s, v) = world_with(settings);
        let f = refused_by(&s, &v, ops());
        assert!(f.message.contains("no component"), "{}", f.message);
        crate::names::HERE.set(true);
        let (s, v) = world_with(settings);
        let e = to_world(&resolved(&v, ops()), Actor::Person, &s, None).unwrap();
        let Op::SetRow { row, .. } = &e.tx.ops[0] else { panic!("{:?}", e.tx.ops[0]) };
        assert_eq!(
            (row.component, &row.bytes[..]),
            (ids::SIM_RANGE, bytemuck::bytes_of(&SimRange { cells: 2, largest: 0 }))
        );
        // Where the domain has no settings there is nothing to set.
        let (s, v) = world_with(|_| {});
        assert!(refused_by(&s, &v, ops()).message.contains("no component"));
        crate::names::HERE.set(false);
    }

    /// What probably isn't meant is said and never refused.
    #[test]
    fn a_change_that_probably_isn_t_meant_says_so() {
        use pe_world::components::{Renderer, Standard};
        let (s, v) = world_with(|w| {
            w.insert(id(20), Collider::default()).unwrap();
            w.insert(id(20), Renderer { mesh: BuiltinMesh::Box.blob(), ..Default::default() }).unwrap();
            w.insert(id(20), Standard { metalness: 0.0, roughness: 0.5, ..Default::default() }).unwrap();
        });
        let notes = |ops: Json| to_world(&resolved(&v, ops), Actor::Person, &s, None).unwrap().notes;
        let set = |fields: Json| notes(json!([{"op": "set", "id": "/Table/Lamp", "fields": fields}]));
        let one = |got: Vec<String>, says: &str| assert!(got.len() == 1 && got[0].contains(says), "{says}: {got:?}");
        let none = |got: Vec<String>| assert_eq!(got, [""; 0]);
        let map = json!({"bytes": b64(&picture_of(300, 7))});
        one(set(json!({"Collider.size": [1, 1, 1]})), "It is still drawn at its old size");
        one(set(json!({"Renderer.size": [1, 1, 1]})), "It is still solid at its old size");
        none(set(json!({"Renderer.size": [1, 1, 1], "Collider.size": [1, 1, 1]})));
        none(set(json!({"Renderer.size": [0.5, 0.5, 0.5]})));
        one(set(json!({"Collider.density": 700})), "counts only while own_density is on");
        none(set(json!({"Collider.density": 700, "Collider.own_density": true})));
        one(set(json!({"Standard.metalness_map": map})), "metalness is 0, so its metalness_map changes nothing");
        none(set(json!({"Standard.metalness_map": map, "Standard.metalness": 1})));
        none(set(json!({"Standard.roughness_map": map})));
        // Solid and never drawn, unless something it was made with draws it.
        let wall = |c: Json| json!({"op": "create", "as": "$w", "parent": "/Shelf", "name": "Wall", "components": c});
        one(notes(json!([wall(json!({"Collider": shape(1)}))])), "\"Wall\" is solid, but nothing draws it");
        none(notes(json!([wall(json!({"Collider": shape(1), "Renderer": {}}))])));
        none(notes(json!([wall(json!({"Collider": {"active": false}}))])));
        none(notes(json!([wall(json!({"Collider": shape(1)})),
            {"op": "create", "parent": "$w", "name": "Paint", "components": {"Renderer": {}}}])));
        one(
            notes(json!([wall(json!({"Collider": shape(1)})),
            {"op": "add", "id": "/Shelf", "component": "Collider"}])),
            "2 objects are solid",
        );
    }

    /// A part that goes under another body keeps what it weighs, and its own parts too; one in its own body, one with its
    /// own density, and a move inside the same body change nothing.
    #[test]
    fn a_part_moved_under_another_body_keeps_its_density() {
        use pe_sim::Component as _;
        let (s, v) = world_with(|w| {
            w.insert(id(10), RigidBody { density: 700.0, ..Default::default() }).unwrap();
            w.insert(id(40), RigidBody { density: 50.0, ..Default::default() }).unwrap();
            for (n, parent, own) in [(50, 20, 0), (60, 20, 1), (70, 10, 0)] {
                w.create(id(n), Some(id(parent)), ALICE, ver(n as u8, 0)).unwrap();
                w.insert(id(n), Collider { own_density: own, ..Default::default() }).unwrap();
            }
            w.insert(id(20), Collider::default()).unwrap();
        });
        let moved = |what: u128, to: &str| {
            let at = ObjectId::from(id(what)).to_string();
            let ops = json!([{"op": "reparent", "id": at, "parent": to}]);
            let e = to_world(&resolved(&v, ops), Actor::Person, &s, None).unwrap();
            assert!(matches!(e.tx.ops.last(), Some(Op::Reparent { .. })), "{:?}", e.tx.ops);
            let at = |f: &str| Collider::fields().iter().position(|x| x.name == f).unwrap() as u16;
            let mut set: Vec<(u128, u16, Vec<u8>)> = e.tx.ops[..e.tx.ops.len() - 1]
                .iter()
                .map(|o| match o {
                    Op::SetField { id: Target::Existing(o), component, field, value, .. }
                        if *component == ids::COLLIDER =>
                    {
                        (o.to_u128(), *field, value.clone())
                    }
                    o => panic!("{o:?}"),
                })
                .collect();
            set.sort();
            let want = move |n| [(n, at("density"), 700f32.to_le_bytes().to_vec()), (n, at("own_density"), vec![1])];
            (set, want)
        };
        let (set, want) = moved(20, "/Shelf");
        assert_eq!(set, [want(20), want(50)].concat(), "the one with its own density keeps it anyway");
        let (set, want) = moved(20, "/Table/Ball");
        assert_eq!(set, [want(20), want(50)].concat(), "the Ball has a body of its own, of 300");
        assert_eq!(moved(30, "/Shelf").0, [], "its own body moves with it");
        assert_eq!(moved(50, "/Table").0, [], "the same body");
    }

    /// The Body rows of the first op, a Create, and of any SetRow on its object.
    fn body_rows(e: &WorldEdit) -> Vec<RigidBody> {
        let mut out = vec![];
        for op in &e.tx.ops {
            let rows: Vec<&Row> = match op {
                Op::Create { rows, .. } => rows.iter().collect(),
                Op::SetRow { row, .. } => vec![row],
                _ => vec![],
            };
            out.extend(
                rows.into_iter()
                    .filter(|r| r.component == ids::RIGID_BODY)
                    .map(|r| bytemuck::pod_read_unaligned::<RigidBody>(&r.bytes)),
            );
        }
        out
    }

    fn mapped(ops: Json) -> Result<WorldEdit, Unmapped> {
        let (s, v) = world();
        to_world(&resolved(&v, ops), Actor::Person, &s, None)
    }

    fn the_body(e: &WorldEdit, new: u32) -> Option<RigidBody> {
        e.tx.ops.iter().find_map(|o| match o {
            Op::Create { new: n, rows, .. } if *n == new => {
                rows.iter().find(|r| r.component == ids::RIGID_BODY).map(|r| bytemuck::pod_read_unaligned(&r.bytes))
            }
            _ => None,
        })
    }

    fn shape(kind: u32) -> Json {
        json!({"kind": kind, "size": [0.1, 0.1, 0.1]})
    }

    #[test]
    fn a_shape_made_through_the_api_is_dynamic_by_default_and_a_mesh_static() {
        use pe_world::components::shape_kind::{BOX, MESH};
        let e = mapped(
            json!([{"op": "create", "parent": "/Shelf", "name": "Cube", "components": {"Collider": shape(BOX)}}]),
        )
        .unwrap();
        assert_eq!(body_rows(&e), [RigidBody::DYNAMIC_DEFAULT]);
        let e = mapped(
            json!([{"op": "create", "parent": "/Shelf", "name": "Rock", "components": {"Collider": shape(MESH)}}]),
        )
        .unwrap();
        assert_eq!(body_rows(&e), [RigidBody::STATIC_DEFAULT]);
        // No shape, no body: a folder, a lamp.
        let e = mapped(json!([{"op": "create", "parent": "/Shelf", "name": "Folder"}])).unwrap();
        assert!(body_rows(&e).is_empty());
    }

    #[test]
    fn body_null_turns_physics_off_and_no_other_component_takes_null() {
        let e = mapped(json!([{"op": "create", "parent": "/Shelf", "name": "Ghost", "components": {
            "Collider": shape(1), "Body": null}}]))
        .unwrap();
        assert!(body_rows(&e).is_empty());
        let r =
            mapped(json!([{"op": "create", "parent": "/Shelf", "name": "Ghost", "components": {"Collider": null}}]));
        assert!(
            matches!(r, Err(Unmapped::Refused(f)) if f.code == RefusalCode::Invalid && f.message.contains("Only Body"))
        );
    }

    #[test]
    fn a_shape_under_a_body_joins_it_and_gets_none() {
        // /Table/Ball has a body.
        let e = mapped(
            json!([{"op": "create", "parent": "/Table/Ball", "name": "Bump", "components": {"Collider": shape(1)}}]),
        )
        .unwrap();
        assert!(body_rows(&e).is_empty());
        // Under a body given in the same change.
        let e = mapped(json!([
            {"op": "create", "as": "$a", "parent": "/Shelf", "name": "A", "components": {"Collider": shape(1), "Body": {"kind": 0}}},
            {"op": "create", "parent": "$a", "name": "B", "components": {"Collider": shape(2)}}
        ]))
        .unwrap();
        assert_eq!(body_rows(&e), [RigidBody::STATIC_DEFAULT]);
    }

    #[test]
    fn a_model_made_in_one_change_is_one_body_on_its_topmost_object() {
        let e = mapped(json!([
            {"op": "create", "as": "$m", "parent": "/Shelf", "name": "Model"},
            {"op": "create", "parent": "$m", "name": "Seat", "components": {"Collider": shape(1)}},
            {"op": "create", "parent": "$m", "name": "Leg", "components": {"Collider": shape(3)}}
        ]))
        .unwrap();
        assert_eq!(the_body(&e, 0), Some(RigidBody::DYNAMIC_DEFAULT));
        assert_eq!((the_body(&e, 1), the_body(&e, 2)), (None, None));
    }

    #[test]
    fn a_shape_turned_off_under_a_default_body_is_refused_naming_both() {
        let r = mapped(json!([
            {"op": "create", "as": "$m", "parent": "/Shelf", "name": "Model"},
            {"op": "create", "parent": "$m", "name": "Seat", "components": {"Collider": shape(1)}},
            {"op": "create", "parent": "$m", "name": "Glow", "components": {"Collider": shape(2), "Body": null}}
        ]));
        let Err(Unmapped::Refused(f)) = r else { panic!("{r:?}") };
        assert_eq!((f.code, f.op), (RefusalCode::Invalid, Some(2)));
        assert!(f.message.contains("\"Glow\"") && f.message.contains("\"Model\""), "{}", f.message);
        // Turned off on the model too: each part decides for itself.
        let e = mapped(json!([
            {"op": "create", "as": "$m", "parent": "/Shelf", "name": "Model", "components": {"Body": null}},
            {"op": "create", "parent": "$m", "name": "Seat", "components": {"Collider": shape(1)}},
            {"op": "create", "parent": "$m", "name": "Glow", "components": {"Collider": shape(2), "Body": null}}
        ]))
        .unwrap();
        assert_eq!((the_body(&e, 0), the_body(&e, 1), the_body(&e, 2)), (None, Some(RigidBody::DYNAMIC_DEFAULT), None));
    }

    #[test]
    fn a_body_or_shape_given_in_part_is_filled_from_the_defaults() {
        let body = |fields: Json| {
            let e = mapped(json!([{"op": "create", "parent": "/Shelf", "name": "X", "components": {"Collider": shape(1), "Body": fields}}]))
                .unwrap();
            body_rows(&e)
        };
        assert_eq!(body(json!({"kind": 2})), [RigidBody::DYNAMIC_DEFAULT]);
        assert_eq!(body(json!({"friction": 0.25})), [RigidBody { friction: 0.25, ..RigidBody::DYNAMIC_DEFAULT }]);
        assert_eq!(body(json!({"kind": 0})), [RigidBody::STATIC_DEFAULT]);
        let e =
            mapped(json!([{"op": "create", "parent": "/Shelf", "name": "X", "components": {"Collider": shape(1)}}]))
                .unwrap();
        let Op::Create { rows, .. } = &e.tx.ops[0] else { panic!() };
        let s: Collider =
            bytemuck::pod_read_unaligned(&rows.iter().find(|r| r.component == ids::COLLIDER).unwrap().bytes);
        assert_eq!((s.kind, s.own_density, s.active, s.size), (1, 0, 1, [0.1, 0.1, 0.1]));
    }

    #[test]
    fn a_shape_added_in_the_same_change_counts_and_one_added_later_doesn_t() {
        let e = mapped(json!([
            {"op": "create", "as": "$c", "parent": "/Shelf", "name": "Cube"},
            {"op": "add", "id": "$c", "component": "Collider", "fields": shape(1)}
        ]))
        .unwrap();
        assert_eq!(the_body(&e, 0), Some(RigidBody::DYNAMIC_DEFAULT));
        // A Body added in the same change is the author's: no default on top.
        let e = mapped(json!([
            {"op": "create", "as": "$c", "parent": "/Shelf", "name": "Cube", "components": {"Collider": shape(1)}},
            {"op": "add", "id": "$c", "component": "Body", "fields": {"kind": 1}}
        ]))
        .unwrap();
        assert_eq!(body_rows(&e), [RigidBody { kind: 1, ..RigidBody::DYNAMIC_DEFAULT }]);
        // A later change's add of a Collider to an existing object adds no body.
        let e = mapped(json!([{"op": "add", "id": "/Shelf", "component": "Collider", "fields": shape(1)}])).unwrap();
        assert!(body_rows(&e).is_empty());
    }
}

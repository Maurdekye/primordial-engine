//! pe-api's snapshot port over pe-world's published frame (api.md 3, 4.4, 9.1): `WorldSnapshot` read through the
//! narrow `Snapshot` trait, with field values in the API's JSON forms and versions in their opaque text form.
//!
//! - Ids convert one to one (pe-seams' `From`s). Versions are `"v:"`, the entry's 64 hex digits, `"."` and the op
//!   index; `version_text` and `parse_version` are inverse, so a precondition goes back to pe-world exactly.
//! - Positions never come out as plain numbers (api.md 4.4). A root's `Transform.position` is its exact `"pos"`
//!   (chunk indices as decimal strings, the in-chunk offset as numbers); a child's is an offset from its parent.
//!   Asked for another frame (an object, `"me"`, `"world_origin"`), it is pe-world's `offset_in` from that frame,
//!   and the result names the frame it used.
//! - pe-world's field names are the API's, except `Transform.pos`, which the API calls `position`, and
//!   `Transform.rot`, which comes out as `rotation_deg` (Euler angles in Unity's order, applied Z, then X, then Y,
//!   each in [0, 360) as Unity's `eulerAngles`) and `rotation_quat` (`[x, y, z, w]`), api.md 4.4.

use std::collections::BTreeMap;
use std::sync::Arc;

use pe_core::{EntryRef, Hash, Offset, Pos};
use pe_seams::world_api::{EntryId, Frame, Json, MemberId, ObjRef, ObjectId, Version};
use pe_world::{BlobRef, Value, WorldSnapshot};
use serde_json::json;

use crate::names::Names;
use crate::part::Part;
use crate::ports::{Link, LinkOn, ObjInfo, Snapshot};
use crate::query::{Named, resolve};
use crate::reach::Reach;

/// The API's text form of a pe-world version: `v:<entry hex>.<op>`.
pub fn version_text(v: &pe_seams::Version) -> Version {
    Version(format!("v:{}.{}", hex(&v.entry.0.0), v.op))
}

/// The inverse of `version_text`; `None` for anything else (including `"any"`).
pub fn parse_version(v: &Version) -> Option<pe_seams::Version> {
    let (h, op) = v.0.strip_prefix("v:")?.split_once('.')?;
    if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    let mut e = [0u8; 32];
    for (i, b) in e.iter_mut().enumerate() {
        *b = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
    }
    // ASCII digits only (u32's parser would take a leading `+`), no leading zeros: one text per version.
    if op.is_empty() || !op.bytes().all(|b| b.is_ascii_digit()) || (op.len() > 1 && op.starts_with('0')) {
        return None;
    }
    Some(pe_seams::Version { entry: EntryRef(Hash(e)), op: op.parse().ok()? })
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// An exact position as api.md 4.4's `"pos"`: chunk indices as decimal strings, the in-chunk offset as numbers.
pub fn pos_json(p: &Pos) -> Json {
    let c = p.chunk_index();
    let local = Pos::at_chunk(c).map(|o| (*p - o).0).unwrap_or([0.0; 3]);
    json!({ "pos": { "chunk": c.map(|x| x.to_string()), "offset": local } })
}

fn offset_json(frame: &str, o: &Offset) -> Json {
    json!({ "relative_to": frame, "offset": o.0 })
}

fn blob_json(r: &Option<BlobRef>) -> Json {
    match r {
        None => Json::Null,
        Some(r) => match crate::links::builtin_name(r) {
            Some(name) => json!(name),
            None => json!({ "hash": hex(&r.hash), "len": r.len }),
        },
    }
}

/// A field value in the API's JSON (positions are handled by the caller, who knows the frame). `f32`: the field is
/// stored as f32, so its floats print in their shortest f32 form (api.md 4.4: `0.65`, not `0.6499999761581421`), which
/// parses back to the same bits.
fn value_json(v: &Value, f32: bool) -> Json {
    match v {
        Value::U(x) => json!(x),
        Value::I(x) => json!(x),
        Value::F(x) if f32 => json!((*x as f32).to_string().parse::<f64>().unwrap_or(*x)),
        Value::F(x) => json!(x),
        Value::Bool(x) => json!(x),
        Value::Object(o) => o.map_or(Json::Null, |id| json!(ObjectId::from(id).to_string())),
        Value::Blob(r) | Value::SimBlob(r) => blob_json(r),
        Value::Pos(p) => pos_json(p),
        Value::Offset(o) => offset_json("parent", o),
        Value::Member(m) => json!(MemberId::from(*m).to_string()),
        Value::Entry(e) => json!(EntryId::from(*e).to_string()),
        Value::Hash(h) => json!(hex(&h.0)),
        Value::List(vs) => Json::Array(vs.iter().map(|v| value_json(v, f32)).collect()),
    }
}

/// A unit quaternion `[x, y, z, w]` as Euler angles in degrees, in Unity's order: the rotation applies Z, then X,
/// then Y (q = qy·qx·qz), each in [0, 360). At gimbal lock (X = ±90°) Z is 0 and Y takes the whole turn.
pub fn euler_deg(q: [f32; 4]) -> [f64; 3] {
    let [x, y, z, w] = q.map(f64::from);
    let n = (x * x + y * y + z * z + w * w).sqrt();
    let (x, y, z, w) = if n > 0.0 { (x / n, y / n, z / n, w / n) } else { (0.0, 0.0, 0.0, 1.0) };
    // The rotation matrix's entries this needs (row, column).
    let m12 = 2.0 * (y * z - w * x);
    let (m02, m22) = (2.0 * (x * z + w * y), 1.0 - 2.0 * (x * x + y * y));
    let (m10, m11) = (2.0 * (x * y + w * z), 1.0 - 2.0 * (x * x + z * z));
    let (m00, m20) = (1.0 - 2.0 * (y * y + z * z), 2.0 * (x * z - w * y));
    let ax = (-m12).clamp(-1.0, 1.0).asin();
    let (ay, az) = if m12.abs() < 1.0 - 1e-9 { (m02.atan2(m22), m10.atan2(m11)) } else { ((-m20).atan2(m00), 0.0) };
    [ax, ay, az].map(|r| {
        let d = r.to_degrees().rem_euclid(360.0);
        // Round away float noise so 90 reads as 90, and keep 360 as 0.
        let d = (d * 1e9).round() / 1e9;
        if d >= 360.0 { 0.0 } else { d }
    })
}

/// Euler angles in degrees, in Unity's order (Z, then X, then Y: q = qy·qx·qz), as a unit quaternion `[x, y, z, w]`:
/// the inverse of [`euler_deg`], computed in `f64`.
pub fn quat_from_euler_deg(e: [f64; 3]) -> [f32; 4] {
    let half = |d: f64| (d.to_radians() / 2.0).sin_cos();
    let ((sx, cx), (sy, cy), (sz, cz)) = (half(e[0]), half(e[1]), half(e[2]));
    let mul = |a: [f64; 4], b: [f64; 4]| {
        let ([ax, ay, az, aw], [bx, by, bz, bw]) = (a, b);
        [
            aw * bx + ax * bw + ay * bz - az * by,
            aw * by - ax * bz + ay * bw + az * bx,
            aw * bz + ax * by - ay * bx + az * bw,
            aw * bw - ax * bx - ay * by - az * bz,
        ]
    };
    let q = mul(mul([0.0, sy, 0.0, cy], [sx, 0.0, 0.0, cx]), [0.0, 0.0, sz, cz]);
    q.map(|c| c as f32)
}

/// One published pe-world frame as pe-api's `Snapshot`, for one caller (whose head `"me"` names). In a part of a world it
/// shows what that player has of it and nothing else ([`crate::part`]).
#[derive(Clone)]
pub struct WorldView {
    snap: Arc<WorldSnapshot>,
    me: Option<ObjectId>,
    names: Arc<Names>,
    part: Option<Arc<Part>>,
}

impl WorldView {
    /// All that this machine has, for its own use.
    pub fn new(snap: Arc<WorldSnapshot>, me: Option<ObjectId>) -> WorldView {
        let names = Arc::new(Names::new(&snap));
        WorldView { snap, me, names, part: None }
    }

    /// What `who` has of it, whose head is `me`: every answer to a caller is from this.
    pub fn of(snap: Arc<WorldSnapshot>, me: Option<ObjectId>, who: MemberId) -> WorldView {
        let part = Part::of(&snap, Some(who.into())).map(Arc::new);
        WorldView { part, ..WorldView::new(snap, me) }
    }

    /// The same where somebody may lack a part of the domain ([`Part::within`]).
    #[cfg(test)]
    pub(crate) fn within(snap: Arc<WorldSnapshot>, me: Option<ObjectId>, who: MemberId) -> WorldView {
        let part = Part::within(&snap, Some(who.into())).map(Arc::new);
        WorldView { part, ..WorldView::new(snap, me) }
    }

    /// The same, with when each object that isn't here was last.
    pub(crate) fn knowing(mut self, seen: &Arc<crate::seen::Seen>) -> WorldView {
        if let Some(p) = self.part.as_mut().and_then(Arc::get_mut) {
            p.seen = Some(seen.clone());
        }
        self
    }

    /// Whether the caller has `x`, which this machine has.
    fn shows(&self, x: ObjectId) -> bool {
        self.part.as_ref().is_none_or(|p| p.shows(x))
    }

    fn shown(&self, all: impl IntoIterator<Item = pe_core::ObjectId>) -> Vec<ObjectId> {
        all.into_iter().map(ObjectId::from).filter(|x| self.shows(*x)).collect()
    }

    /// Object `id`'s component `c` (by id), as a query shows it; `None` if it has no such row.
    pub(crate) fn fields_by_id(
        &self,
        id: ObjectId,
        c: pe_sim::ComponentId,
        frame: &ObjRef,
    ) -> Option<BTreeMap<String, Json>> {
        let rows = self.snap.fields_of(id.into(), c)?;
        self.fields_json(id, c, rows, frame)
    }

    /// A whole row of `c` (not `Transform`) as a query would show it on object `id`: what an `add` writes.
    pub(crate) fn row_json(
        &self,
        id: ObjectId,
        c: pe_sim::ComponentId,
        bytes: &[u8],
    ) -> Option<BTreeMap<String, Json>> {
        let rows = self.snap.decode_row_of(c, bytes)?;
        self.fields_json(id, c, rows, &ObjRef("parent".into()))
    }

    /// The fields `rows` hold, of component `c` on object `id`, as a query shows them (api.md 4.4): a place in
    /// `frame`, a colour as hex or linear, a rotation in degrees and as a quaternion.
    fn fields_json(
        &self,
        id: ObjectId,
        c: pe_sim::ComponentId,
        rows: Vec<(String, Value)>,
        frame: &ObjRef,
    ) -> Option<BTreeMap<String, Json>> {
        let transform = c == pe_sim::ComponentId::TRANSFORM;
        let desc = self.snap.component_desc(c)?;
        let is_f32 = |name: &str| desc.fields().iter().any(|f| f.name == name && f.kind == pe_sim::FieldKind::F32);
        let is_shader =
            |name: &str| desc.fields().iter().any(|f| f.name == name && f.link == Some(pe_sim::LinkType::Shader));
        let is_colour = |name: &str| desc.fields().iter().any(|f| f.name == name && f.color.is_some());
        let mut out = BTreeMap::new();
        for (name, v) in rows {
            let place = transform && name == "pos";
            let j = match (&v, place) {
                // The place in the frame asked for; "parent" (the default) keeps the stored form.
                (Value::Pos(_) | Value::Offset(_), true) if frame.0 != "parent" => {
                    match self.frame_of(frame).and_then(|f| self.snap.offset_in(id.into(), f)) {
                        Some(o) => offset_json(&frame.0, &o),
                        None => Json::Null,
                    }
                }
                // A colour reads as hex when exact, else linear (api.md 4.4; ruling, item 4).
                (Value::List(vs), _) if is_colour(&name) => {
                    let c: Vec<f32> =
                        vs.iter().filter_map(|x| if let Value::F(f) = x { Some(*f as f32) } else { None }).collect();
                    crate::colour::decode(&c)
                }
                // As `set` takes it.
                (Value::Hash(h), _) if is_shader(&name) => match h.0 {
                    a if a == [0; 32] => Json::Null,
                    a => json!(crate::resolve::asset_text(&a)),
                },
                _ => value_json(&v, is_f32(&name)),
            };
            if transform
                && name == "rot"
                && let Value::List(vs) = &v
            {
                let q: Vec<f32> =
                    vs.iter().filter_map(|x| if let Value::F(f) = x { Some(*f as f32) } else { None }).collect();
                if let Ok(q) = <[f32; 4]>::try_from(q) {
                    out.insert("rotation_deg".to_string(), json!(euler_deg(q)));
                    out.insert("rotation_quat".to_string(), json!(q));
                    continue;
                }
            }
            out.insert(if place { "position".to_string() } else { name }, j);
        }
        Some(out)
    }

    /// The snapshot this view reads.
    pub fn snapshot(&self) -> &WorldSnapshot {
        &self.snap
    }

    /// This frame's component names (`crate::names`).
    pub fn names(&self) -> &Names {
        &self.names
    }

    /// The component `name` names on object `id`, by the scripts attached to it.
    fn component_on(&self, id: pe_core::ObjectId, name: &str) -> Option<pe_sim::ComponentId> {
        self.names.resolve_on(&self.names.attached(&self.snap, id), name).ok()
    }

    /// The frame `r` names, as pe-world's `offset_in` takes it: `Some(None)` for the world origin, `Some(Some(id))`
    /// for an object (or `"me"`), `None` if it names nothing.
    pub(crate) fn frame_of(&self, r: &ObjRef) -> Option<Option<pe_core::ObjectId>> {
        match r.0.as_str() {
            "world_origin" => Some(None),
            "me" => self.me.map(|m| Some(m.into())),
            _ => match resolve(self, r) {
                Named::One(id) => Some(Some(id.into())),
                _ => None,
            },
        }
    }
}

impl Snapshot for WorldView {
    fn frame(&self) -> Frame {
        self.snap.frame().0
    }
    fn attached(&self, id: ObjectId) -> Vec<pe_world::script::AssetId> {
        self.names.attached(&self.snap, id.into())
    }
    fn cell(&self, id: ObjectId) -> Option<String> {
        self.part.as_ref()?.cell_of(id).map(|c| crate::part::cell_name(&c))
    }
    fn copied_with(&self, id: ObjectId, most: usize) -> Vec<ObjectId> {
        self.snap.copied_with(id.into(), most).into_iter().map(ObjectId::from).collect()
    }
    fn links(&self, id: ObjectId) -> Vec<Link> {
        const LINK: usize = std::mem::size_of::<pe_core::ObjectId>();
        let (x, store) = (pe_core::ObjectId::from(id), self.snap.store());
        let mut out = vec![];
        // Not those of a script's earlier version, whose rows can outlast it: no edit may write them.
        for desc in store.registry().iter().filter(|d| self.names.visible(d.id())) {
            let mut fields =
                desc.fields().iter().zip(0..).filter(|(f, _)| f.kind == pe_sim::FieldKind::ObjectRef).peekable();
            if fields.peek().is_none() {
                continue;
            }
            let Some(row) = store.get_raw(desc.id(), x) else { continue };
            for (f, field) in fields {
                for element in 0..f.count {
                    let at = f.offset as usize + element as usize * LINK;
                    let to = row.get(at..at + LINK).and_then(|b| bytemuck::try_pod_read_unaligned(b).ok());
                    let Some(to) = to.and_then(pe_core::ObjectId::some) else { continue };
                    if matches!(self.snap.find(to), pe_world::here::Found::Gone { .. } | pe_world::here::Found::Never) {
                        continue;
                    }
                    let on = LinkOn { component: desc.id(), field, element };
                    out.push(Link { on, to: to.into(), shared: f.link == Some(pe_sim::LinkType::Material) });
                }
            }
        }
        out
    }
    fn is_link(&self, field: &str) -> bool {
        let Some((component, field)) = field.split_once('.') else { return false };
        let named = self.names.resolve_all(component).unwrap_or_default();
        let registry = self.snap.store().registry();
        named
            .iter()
            .filter_map(|c| registry.get(*c))
            .any(|d| d.fields().iter().any(|f| f.name == field && f.kind == pe_sim::FieldKind::ObjectRef))
    }
    fn reach(&self) -> Option<&dyn Reach> {
        self.part.as_deref().map(|p| p as &dyn Reach)
    }
    fn me(&self) -> Option<ObjectId> {
        self.me
    }
    fn final_frame(&self) -> Frame {
        self.snap.final_frame().0
    }
    fn roots(&self) -> Vec<ObjectId> {
        self.shown(self.snap.roots())
    }
    fn all(&self) -> Vec<ObjectId> {
        self.shown(self.snap.all())
    }
    fn info(&self, id: ObjectId) -> Option<ObjInfo> {
        let i = self.snap.info(id.into()).filter(|_| self.shows(id))?;
        let o = id.into();
        let attached = self.names.attached(&self.snap, o);
        let shown = |c: &pe_sim::ComponentId| self.names.shown_on(&attached, *c);
        let on = self.names.on(&self.snap, o);
        Some(ObjInfo {
            id,
            name: i.name.unwrap_or_default(),
            parent: i.parent.map(ObjectId::from),
            version: version_text(&i.version),
            creator: i.creator.into(),
            held_by: i.held_by.map(MemberId::from),
            protected_by: i.protected_by.map(MemberId::from),
            off_types: on.iter().filter(|c| self.names.off_alone(&self.snap, o, **c)).filter_map(shown).collect(),
            types: on.iter().filter_map(shown).collect(),
        })
    }
    fn off(&self, id: ObjectId) -> bool {
        self.snap.off(id.into())
    }
    fn children(&self, id: ObjectId) -> Vec<ObjectId> {
        self.shown(self.snap.children(id.into()))
    }
    fn children_mark(&self, id: ObjectId) -> u128 {
        self.snap.children_mark(id.into())
    }
    fn fields(&self, id: ObjectId, component: &str, frame: &ObjRef) -> Option<BTreeMap<String, Json>> {
        let c = self.component_on(id.into(), component)?;
        self.fields_by_id(id, c, frame)
    }
    fn projected(&self, id: ObjectId, name: &str, frame: &ObjRef) -> Vec<(String, BTreeMap<String, Json>)> {
        // Keyed as the object's `types` name it, however it was asked (api.md 4.3, "Responses"), so two requests for
        // one component meet at one key.
        let attached = self.names.attached(&self.snap, id.into());
        let forms = match self.names.resolve_on(&attached, name) {
            Err(crate::names::NameError::Ambiguous(forms)) => forms,
            Ok(c) => vec![self.names.shown_on(&attached, c).unwrap_or_else(|| name.to_string())],
            _ => vec![name.to_string()],
        };
        forms.into_iter().filter_map(|k| self.fields(id, &k, frame).map(|f| (k, f))).collect()
    }
    fn has(&self, info: &ObjInfo, name: &str, disabled: bool) -> bool {
        let id = info.id.into();
        let there = |c: &pe_sim::ComponentId| {
            self.snap.row_tag_of(id, *c).is_some() && (disabled || !self.names.off_alone(&self.snap, id, *c))
        };
        self.names.resolve_all(name).is_ok_and(|cs| cs.iter().any(there))
    }
    fn distance(&self, a: ObjectId, b: &ObjRef) -> Option<f64> {
        let other: pe_core::ObjectId = match b.0.as_str() {
            "me" => self.me?.into(),
            _ => match resolve(self, b) {
                Named::One(id) => id.into(),
                _ => return None,
            },
        };
        self.snap.distance(a.into(), other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{select, walk_path};
    use pe_core::{Frame as CoreFrame, MemberKey};
    use pe_seams::world_api::Selector;
    use pe_sim::Transform;

    /// An f32 field prints its shortest f32 form, which parses back to the same bits; an f64 field keeps every digit.
    #[test]
    fn f32_fields_print_their_shortest_form() {
        let x = 0.65f32;
        assert_eq!(value_json(&Value::F(x as f64), true), json!(0.65));
        assert_eq!(value_json(&Value::F(x as f64), true).as_f64().map(|v| v as f32), Some(x));
        assert_eq!(value_json(&Value::F(x as f64), false), json!(x as f64));
        let list = Value::List(vec![Value::F(0.1f32 as f64), Value::F(1.0)]);
        assert_eq!(value_json(&list, true), json!([0.1, 1.0]));
    }

    #[test]
    fn euler_degrees_round_trip_and_turn_the_unity_way() {
        for e in [[30.0, 45.0, 60.0], [0.0, 90.0, 0.0], [10.0, 200.0, 350.0], [0.0, 0.0, 0.0]] {
            let back = euler_deg(quat_from_euler_deg(e));
            let same = e.iter().zip(back).all(|(a, b)| ((a - b + 540.0f64).rem_euclid(360.0) - 180.0).abs() < 1e-4);
            assert!(same, "{e:?} -> {back:?}");
        }
        // +90 about +y takes +z to +x (api.md 4.4).
        let v = pe_sim::transform::rotate(quat_from_euler_deg([0.0, 90.0, 0.0]), [0.0, 0.0, 1.0]);
        assert!((v[0] - 1.0).abs() < 1e-6 && v[2].abs() < 1e-6, "{v:?}");
    }
    use pe_world::components::{Name, Protection};
    use pe_world::{BlobStore, World};

    fn id(n: u128) -> pe_core::ObjectId {
        pe_core::ObjectId::from_u128(n)
    }
    fn aid(n: u128) -> ObjectId {
        id(n).into()
    }
    const ALICE: MemberKey = MemberKey([1; 32]);

    fn ver(b: u8, op: u32) -> pe_seams::Version {
        pe_seams::Version { entry: EntryRef(Hash([b; 32])), op }
    }
    fn at(x: f64, y: f64, z: f64) -> Pos {
        Pos::ORIGIN.checked_add(Offset([x, y, z])).unwrap()
    }

    /// A table at (5, 0, 0) (root, protected by Alice), a lamp 1 m above it, and the caller's head at (5, 1.6, 2).
    fn view() -> WorldView {
        let mut w = World::new(7, BlobStore::default());
        let table = w.blobs().put(b"Table");
        let lamp = w.blobs().put(b"Lamp");
        let head = w.blobs().put(b"Head");
        w.create(id(10), None, ALICE, ver(1, 0)).unwrap();
        w.insert(id(10), Transform::at(at(5.0, 0.0, 0.0))).unwrap();
        w.insert(id(10), Name { text: table }).unwrap();
        w.insert(id(10), Protection { owner: ALICE }).unwrap();
        w.create(id(30), Some(id(10)), ALICE, ver(1, 1)).unwrap();
        w.insert(id(30), Transform::local([0.0, 1.0, 0.0])).unwrap();
        w.insert(id(30), Name { text: lamp }).unwrap();
        w.create(id(40), None, ALICE, ver(2, 0)).unwrap();
        w.insert(id(40), Transform::at(at(5.0, 1.6, 2.0))).unwrap();
        w.insert(id(40), Name { text: head }).unwrap();
        w.set_frame(CoreFrame(9));
        WorldView::new(w.snapshot(CoreFrame(4)), Some(aid(40)))
    }

    fn quat_mul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
        let [ax, ay, az, aw] = a;
        let [bx, by, bz, bw] = b;
        [
            aw * bx + ax * bw + ay * bz - az * by,
            aw * by - ax * bz + ay * bw + az * bx,
            aw * bz + ax * by - ay * bx + az * bw,
            aw * bw - ax * bx - ay * by - az * bz,
        ]
    }
    fn axis(i: usize, deg: f64) -> [f64; 4] {
        let h = deg.to_radians() / 2.0;
        let mut q = [0.0, 0.0, 0.0, h.cos()];
        q[i] = h.sin();
        q
    }
    /// Unity's Quaternion.Euler(x, y, z): q = qy * qx * qz.
    fn unity(x: f64, y: f64, z: f64) -> [f32; 4] {
        quat_mul(quat_mul(axis(1, y), axis(0, x)), axis(2, z)).map(|c| c as f32)
    }

    #[test]
    fn rotations_come_out_as_unity_euler_degrees() {
        let close = |a: [f64; 3], b: [f64; 3]| {
            a.iter().zip(b).all(|(x, y)| ((x - y + 180.0).rem_euclid(360.0) - 180.0).abs() < 1e-3)
        };
        assert_eq!(euler_deg([0.0, 0.0, 0.0, 1.0]), [0.0, 0.0, 0.0]);
        // +90 about +y, the spec's example (takes +z to +x).
        assert!(close(euler_deg(unity(0.0, 90.0, 0.0)), [0.0, 90.0, 0.0]));
        for (x, y, z) in [(20.0, 30.0, 10.0), (-45.0, 170.0, 300.0), (10.0, 0.0, 250.0), (89.0, 12.0, 34.0)] {
            assert!(close(euler_deg(unity(x, y, z)), [x, y, z]), "{x} {y} {z}: {:?}", euler_deg(unity(x, y, z)));
        }
        // Gimbal lock: X = 90 keeps the same rotation with Z folded into Y.
        let g = euler_deg(unity(90.0, 30.0, 0.0));
        assert!(close(g, [90.0, 30.0, 0.0]), "{g:?}");
        // Each angle in [0, 360).
        assert!(euler_deg(unity(-10.0, -20.0, -30.0)).iter().all(|d| (0.0..360.0).contains(d)));
    }

    #[test]
    fn versions_round_trip_as_text() {
        let v = ver(0xab, 7);
        let t = version_text(&v);
        assert_eq!(t.0, format!("v:{}.7", "ab".repeat(32)));
        assert_eq!(parse_version(&t), Some(v));
        for bad in [
            "any",
            "v:ab.7",
            &format!("v:{}.07", "ab".repeat(32)),
            &format!("v:{}.", "AB".repeat(32)),
            &format!("v:{}.+7", "ab".repeat(32)),
        ] {
            assert_eq!(parse_version(&Version(bad.to_string())), None, "{bad}");
        }
    }

    #[test]
    fn the_port_reads_pe_world() {
        let v = view();
        assert_eq!((v.frame(), v.final_frame()), (9, 4));
        assert_eq!(v.roots(), [aid(10), aid(40)]);
        assert_eq!(v.children(aid(10)), [aid(30)]);
        let t = v.info(aid(10)).unwrap();
        assert_eq!((t.name.as_str(), t.parent), ("Table", None));
        assert_eq!(t.version, version_text(&ver(1, 0)));
        assert_eq!(t.protected_by, Some(MemberId::from(ALICE)));
        assert_eq!(v.info(aid(30)).unwrap().protected_by, Some(MemberId::from(ALICE)));
        // Paths and selectors work over it as over the test snapshot.
        assert_eq!(walk_path(&v, "/Table/Lamp"), [aid(30)]);
        assert_eq!(select(&v, Some(&Selector::Has("Protection".into()))), [aid(10)]);
    }

    #[test]
    fn positions_come_out_in_the_frame_asked_for() {
        let v = view();
        let p =
            |id: u128, frame: &str| v.fields(aid(id), "Transform", &ObjRef(frame.into())).unwrap()["position"].clone();
        // A root: its exact pos. A child: an offset from its parent.
        assert_eq!(p(10, "parent"), json!({"pos": {"chunk": ["0", "0", "0"], "offset": [5.0, 0.0, 0.0]}}));
        assert_eq!(p(30, "parent"), json!({"relative_to": "parent", "offset": [0.0, 1.0, 0.0]}));
        // Other frames, named in the result.
        assert_eq!(p(30, "world_origin"), json!({"relative_to": "world_origin", "offset": [5.0, 1.0, 0.0]}));
        assert_eq!(p(30, "/Table"), json!({"relative_to": "/Table", "offset": [0.0, 1.0, 0.0]}));
        let me = p(30, "me");
        assert_eq!(me["relative_to"], "me");
        let o: Vec<f64> = me["offset"].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect();
        assert!((o[0] - 0.0).abs() < 1e-9 && (o[1] + 0.6).abs() < 1e-9 && (o[2] + 2.0).abs() < 1e-9, "{o:?}");
        // Rotations: degrees and the quaternion.
        let t = v.fields(aid(30), "Transform", &ObjRef("parent".into())).unwrap();
        assert_eq!(t["rotation_deg"], json!([0.0, 0.0, 0.0]));
        assert_eq!(t["rotation_quat"], json!([0.0, 0.0, 0.0, 1.0]));
        assert!(!t.contains_key("rot"));
        // A frame that names nothing gives null, not a number.
        assert_eq!(p(30, "/Nope"), Json::Null);
        // Distances, from an object and from "me".
        assert!((v.distance(aid(30), &ObjRef("/Table".into())).unwrap() - 1.0).abs() < 1e-9);
        assert!((v.distance(aid(30), &ObjRef("me".into())).unwrap() - (0.36f64 + 4.0).sqrt()).abs() < 1e-9);
    }
}

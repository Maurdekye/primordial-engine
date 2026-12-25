//! The manifest, decoded and checked (docs/spec/logic.md 3.2). The encoding is pe-sdk's [`pe_sdk::manifest`].

/// A binding's access, a field's or value's kind, a system's stage and its context, as a manifest gives them.
pub use pe_sdk::layout::{Access, Context, FieldKind, Stage};
use pe_sdk::layout::{
    BATCH_ALIGN, ColorSpace, FLAG_CREATES, FLAG_DRAWS, FLAG_MEMBERS, FLAG_PHYSICS, MANIFEST_MAGIC, MAX_BOUND,
    MAX_VALUE_BYTES, MAX_VALUES, split_field_byte,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub kind: FieldKind,
    pub count: u32,
    pub offset: u32,
    /// The field's colour space when it holds a colour (world-model.md 3.6).
    pub color: Option<ColorSpace>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Component {
    pub name: String,
    pub size: u32,
    pub align: u32,
    pub fields: Vec<Field>,
}

/// Another script this one names (SDK 4): its alias here and its asset id, which every version of it keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Use {
    pub alias: String,
    pub asset: [u8; 32],
}

/// A method of another script a system calls (SDK 4), with the signature it expects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// Its script, by its index in [`Manifest::uses`].
    pub uses: usize,
    pub method: String,
    pub args: Values,
    pub results: Values,
}

/// A method's arguments or results: each a kind and how many of it.
pub type Values = Vec<(FieldKind, u32)>;

/// One of a script's exported functions: a step system, or (SDK 4) a pure link, a per-frame system or a method.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct System {
    pub name: String,
    pub context: Context,
    /// A step system's stage; none for the other contexts.
    pub stage: Option<Stage>,
    /// It may create, destroy and copy objects.
    pub creates: bool,
    /// It may set velocities and place players (logic.md 3.2).
    pub physics: bool,
    /// It reads the member list (SDK 4).
    pub members: bool,
    /// It places its objects in the picture: a per-frame system only.
    pub draws: bool,
    pub bound: Vec<(String, Access)>,
    /// For a link's input read through a reference, the binding (its index in `bound`) and the field of it that names
    /// the object, parallel to `bound`; `None` for the bound object's own row.
    pub through: Vec<Option<(usize, usize)>>,
    /// The fields of each bound component it reads, writes and reads as last step's, parallel to `bound` (3.5).
    /// Manifests v1 and v2 give the whole component, as its access says.
    pub grain: Vec<Grain>,
    pub reads_other: Vec<String>,
    /// Which `reads_other` components it reads as last step's (`prev`), parallel to it.
    pub prev_other: Vec<bool>,
    pub emits: Vec<(String, bool)>,
    pub calls: Vec<Call>,
    /// A method's own arguments and results; empty for the other contexts.
    pub args: Values,
    pub results: Values,
    /// The fields it waits for (SDK 5), by component: it runs only on objects where one has changed. Empty: in every step.
    pub when: Vec<(String, Fields)>,
    /// What it sets on other objects (SDK 6; logic.md 3.3b), by component: the fields it sets, and those it only reads.
    pub sets: Vec<(String, Grain)>,
}

impl System {
    /// Whether the world keeps what it last saw on each object.
    pub fn has_mark(&self) -> bool {
        self.context == Context::Link || !self.when.is_empty()
    }
}

/// Some fields of a component, by index, or all of them (manifest v3; pe-sdk's `Fields`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fields {
    All,
    /// Ascending, none twice.
    List(Vec<u32>),
}

impl Fields {
    pub fn none() -> Fields {
        Fields::List(Vec::new())
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Fields::List(l) if l.is_empty())
    }

    pub fn has(&self, i: u32) -> bool {
        match self {
            Fields::All => true,
            Fields::List(l) => l.binary_search(&i).is_ok(),
        }
    }

    /// The indices, given the component's field count.
    pub fn indices(&self, n: u32) -> Vec<u32> {
        match self {
            Fields::All => (0..n).collect(),
            Fields::List(l) => l.clone(),
        }
    }
}

/// Which fields of one bound component a system reads, writes, and reads as they were before this step's script
/// writes (`prev`); a field is in at most one list (3.5, manifest v3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grain {
    pub reads: Fields,
    pub writes: Fields,
    pub prev: Fields,
}

impl Grain {
    /// A whole component read or written, as manifests v1 and v2 declare it.
    pub fn whole(access: Access) -> Grain {
        match access {
            Access::Read => Grain { reads: Fields::All, writes: Fields::none(), prev: Fields::none() },
            Access::Write => Grain { reads: Fields::none(), writes: Fields::All, prev: Fields::none() },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub abi: u32,
    pub sdk: u32,
    /// The batch area's address in the module's memory, and its size.
    pub batch_addr: u32,
    pub batch_cap: u32,
    /// The other scripts it names (SDK 4). A component of one is `alias.Component` in the lists below.
    pub uses: Vec<Use>,
    pub components: Vec<Component>,
    pub systems: Vec<System>,
    /// The per-player modes its components declare (logic.md 7.4), ascending by (component, field).
    pub modes: Vec<DeclaredMode>,
    /// The bytes it was decoded from, so it can cross a seam as plain data and be decoded again (the commit's order
    /// preview, logic.md 3.5).
    pub bytes: std::sync::Arc<[u8]>,
}

/// A per-player mode a script's own component declares on one of its fields (logic.md 7.4): `#[decoupled]` or
/// `#[desynchronized]` in pe-sdk's `component!`. pe-world's codes: `mode` 1 decoupled, 2 desynchronized; `selector`
/// 0 latest, 1 any, 2 all, 3 sum, 4 average, 5 min, 6 max, 8 holder, 9 owner (never 7, a named member, which a
/// schema can't express), and 0 when desynchronized. Whether the field may be per-player and the selector reads its
/// kind is pe-world's check, at the commit's `Register`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeclaredMode {
    /// Indices into [`Manifest::components`] and that component's fields.
    pub component: usize,
    pub field: usize,
    pub mode: u8,
    pub selector: u8,
}

/// Why a manifest was refused: the API's `Manifest` diagnostic kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestError(pub String);

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "manifest: {}", self.0)
    }
}

impl std::error::Error for ManifestError {}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], ManifestError> {
        let s = self.b.get(self.at..self.at + n).ok_or_else(|| ManifestError("truncated".into()))?;
        self.at += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, ManifestError> {
        Ok(self.take(1)?[0])
    }
    /// A manifest v3 field list (pe-sdk's `EVERY_FIELD`, or ascending indices below `n` when the component is
    /// declared; an undeclared one is refused at bind).
    fn fields(&mut self, n: Option<u32>, at: &str) -> Result<Fields, ManifestError> {
        let k = self.u32()?;
        if k == pe_sdk::manifest::EVERY_FIELD {
            return Ok(Fields::All);
        }
        let k = if k <= 256 { k } else { return Err(ManifestError(format!("{at}: too many fields ({k})"))) };
        let mut l: Vec<u32> = Vec::new();
        for _ in 0..k {
            let f = self.u32()?;
            if l.last().is_some_and(|&p| p >= f) || n.is_some_and(|n| f >= n) {
                return Err(ManifestError(format!("{at}: field {f} out of order, twice or not in the component")));
            }
            l.push(f);
        }
        Ok(Fields::List(l))
    }

    fn u32(&mut self) -> Result<u32, ManifestError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn count(&mut self, max: u32, what: &str) -> Result<u32, ManifestError> {
        let n = self.u32()?;
        if n > max { Err(ManifestError(format!("{n} {what}, more than {max}"))) } else { Ok(n) }
    }
    fn str(&mut self) -> Result<String, ManifestError> {
        let n = self.count(256, "bytes in a name")? as usize;
        let s = std::str::from_utf8(self.take(n)?).map_err(|_| ManifestError("a name is not UTF-8".into()))?;
        if !is_ident(s) {
            return Err(ManifestError(format!("{s:?} is not a name")));
        }
        Ok(s.to_string())
    }

    /// A component's name: an identifier (the script's own), `pe.` and an identifier (an engine component, which
    /// `pe_sdk::engine` declares; logic.md 3.2), or another script's alias in `uses`, `.` and an identifier (that
    /// script's component). A script's own name can never contain a `.`.
    fn component_name(&mut self, uses: &[Use]) -> Result<String, ManifestError> {
        let n = self.count(256, "bytes in a name")? as usize;
        let s = std::str::from_utf8(self.take(n)?).map_err(|_| ManifestError("a name is not UTF-8".into()))?;
        let bare = match s.split_once('.') {
            None => s,
            Some((of, c)) if format!("{of}.") == ENGINE_PREFIX || uses.iter().any(|u| u.alias == of) => c,
            Some(_) => return Err(ManifestError(format!("{s:?} names no script in `uses`"))),
        };
        if !is_ident(bare) || pe_world::script::is_kept_for_it(s) {
            return Err(ManifestError(format!("{s:?} is not a component name")));
        }
        Ok(s.to_string())
    }

    /// The other scripts an SDK 4 manifest names.
    fn uses(&mut self) -> Result<Vec<Use>, ManifestError> {
        let mut uses: Vec<Use> = Vec::new();
        for _ in 0..self.count(64, "uses")? {
            let alias = self.str()?;
            let asset = self.take(32)?.try_into().expect("32 bytes");
            if format!("{alias}.") == ENGINE_PREFIX {
                return Err(ManifestError(format!("uses {alias}: the engine's own name")));
            }
            if uses.iter().any(|u| u.alias == alias) {
                return Err(ManifestError(format!("uses {alias} twice")));
            }
            uses.push(Use { alias, asset });
        }
        Ok(uses)
    }

    /// A method's arguments or results (SDK 4), within the limits on their number and bytes.
    fn values(&mut self, at: &str) -> Result<Values, ManifestError> {
        let mut out = Values::new();
        let mut bytes = 0u32;
        for _ in 0..self.count(MAX_VALUES as u32, "values")? {
            let kind = self.u8()?;
            let kind = FieldKind::from_code(kind).ok_or_else(|| ManifestError(format!("{at}: unknown kind {kind}")))?;
            let count = self.u32()?;
            bytes = (kind.size().checked_mul(count)).and_then(|b| bytes.checked_add(b)).unwrap_or(u32::MAX);
            if count == 0 || bytes > MAX_VALUE_BYTES {
                return Err(ManifestError(format!("{at}: values take 1 to {MAX_VALUE_BYTES} bytes")));
            }
            out.push((kind, count));
        }
        Ok(out)
    }
}

/// Decode and check a manifest the module returned.
pub fn decode(b: &[u8]) -> Result<Manifest, ManifestError> {
    let mut r = Reader { b, at: 0 };
    if r.take(4)? != MANIFEST_MAGIC {
        return Err(ManifestError("bad magic".into()));
    }
    let abi = r.u32()?;
    let sdk = r.u32()?;
    if !matches!(sdk, 1..=6) {
        return Err(ManifestError(format!("unsupported SDK version {sdk}")));
    }
    let batch_addr = r.u32()?;
    let batch_cap = r.u32()?;
    if !(batch_addr as usize).is_multiple_of(BATCH_ALIGN) {
        return Err(ManifestError("the batch area is not 16-aligned".into()));
    }
    let uses = if sdk >= 4 { r.uses()? } else { Vec::new() };
    let mut components = Vec::new();
    for _ in 0..r.count(256, "components")? {
        let name = r.component_name(&uses)?;
        let size = r.u32()?;
        let align = r.u32()?;
        let mut fields = Vec::new();
        for _ in 0..r.count(256, "fields")? {
            let fname = r.str()?;
            let (kind, color) = split_field_byte(r.u8()?)
                .ok_or_else(|| ManifestError(format!("{name}.{fname}: unknown kind or colour space")))?;
            if sdk == 1 && matches!(kind, FieldKind::MemberKey | FieldKind::Hash) {
                return Err(ManifestError(format!("{name}.{fname}: field kind requires SDK 2")));
            }
            let count = r.u32()?;
            let offset = r.u32()?;
            fields.push(Field { name: fname, kind, count, offset, color });
        }
        check_layout(&name, size, align, &fields)?;
        if components.iter().any(|c: &Component| c.name == name) {
            return Err(ManifestError(format!("component {name} declared twice")));
        }
        components.push(Component { name, size, align, fields });
    }
    let mut systems = Vec::new();
    for _ in 0..r.count(64, "systems")? {
        let name = r.str()?;
        let stage = r.u8()?;
        // The flags byte: bit 0 `creates`, bit 1 `physics`, bits 2 `members` and 3 `draws` (SDK 4; pe-sdk `FLAG_*`); a manifest from
        // before `physics` has 0 or 1, so it decodes as it did. Any other bit is refused.
        let flags = r.u8()?;
        let known = FLAG_CREATES | FLAG_PHYSICS | if sdk >= 4 { FLAG_MEMBERS | FLAG_DRAWS } else { 0 };
        if flags & !known != 0 {
            return Err(ManifestError(format!("system {name}: unknown flags {flags:#04x}")));
        }
        let context = if sdk >= 4 { r.u8()? } else { 0 };
        let context = Context::from_code(context)
            .ok_or_else(|| ManifestError(format!("system {name}: unknown context {context}")))?;
        let stage = match (context, stage) {
            (Context::Step, 1) => Some(Stage::PrePhysics),
            (Context::Step, 2) => Some(Stage::PostPhysics),
            (Context::Step, s) => return Err(ManifestError(format!("system {name}: unknown stage {s}"))),
            (_, 0) => None,
            (_, s) => return Err(ManifestError(format!("system {name}: stage {s}, but only a step system has one"))),
        };
        let (creates, physics) = (flags & FLAG_CREATES != 0, flags & FLAG_PHYSICS != 0);
        let (members, draws) = (flags & FLAG_MEMBERS != 0, flags & FLAG_DRAWS != 0);
        let mut bound: Vec<(String, Access)> = Vec::new();
        let mut grain = Vec::new();
        let mut through: Vec<Option<(usize, usize)>> = Vec::new();
        for _ in 0..r.count(MAX_BOUND as u32, "bound components")? {
            let c = r.component_name(&uses)?;
            let a = match r.u8()? {
                0 => Access::Read,
                1 => Access::Write,
                _ => return Err(ManifestError(format!("system {name}: bad access"))),
            };
            let g = if sdk >= 3 {
                let n = components.iter().find(|k: &&Component| k.name == c).map(|k| k.fields.len() as u32);
                let at = format!("system {name}, {c}");
                let g = Grain { reads: r.fields(n, &at)?, writes: r.fields(n, &at)?, prev: r.fields(n, &at)? };
                check_grain(&g, a, &at)?;
                g
            } else {
                Grain::whole(a)
            };
            let t = match if sdk >= 4 { r.u8()? } else { 0 } {
                0 => None,
                1 => Some((r.u32()? as usize, r.u32()? as usize)),
                t => return Err(ManifestError(format!("system {name}, {c}: bad reference byte {t}"))),
            };
            if bound.iter().zip(&through).any(|((b, _), x)| *b == c && *x == t) {
                return Err(ManifestError(format!("system {name} binds {c} twice")));
            }
            bound.push((c, a));
            grain.push(g);
            through.push(t);
        }
        check_references(&name, context, &components, &bound, &grain, &through)?;
        let mut reads_other = Vec::new();
        let mut prev_other = Vec::new();
        for _ in 0..r.count(64, "reads")? {
            reads_other.push(r.component_name(&uses)?);
            prev_other.push(if sdk >= 3 {
                match r.u8()? {
                    0 => false,
                    1 => true,
                    p => return Err(ManifestError(format!("system {name}: bad prev byte {p}"))),
                }
            } else {
                false
            });
        }
        let mut emits = Vec::new();
        for _ in 0..r.count(64, "events")? {
            let e = r.str()?;
            let per_player = r.u8()? == 1;
            emits.push((e, per_player));
        }
        if systems.iter().any(|s: &System| s.name == name) {
            return Err(ManifestError(format!("system {name} declared twice")));
        }
        let mut calls = Vec::new();
        let (mut args, mut results) = (Values::new(), Values::new());
        if sdk >= 4 {
            for _ in 0..r.count(64, "calls")? {
                let (alias, method) = (r.str()?, r.str()?);
                let at = format!("system {name}, call of {alias}::{method}");
                let of = (uses.iter().position(|u| u.alias == alias))
                    .ok_or_else(|| ManifestError(format!("{at}: `uses` names no {alias}")))?;
                let call = Call { uses: of, method, args: r.values(&at)?, results: r.values(&at)? };
                if calls.iter().any(|c: &Call| c.uses == of && c.method == call.method) {
                    return Err(ManifestError(format!("{at}: declared twice")));
                }
                calls.push(call);
            }
            if context == Context::Method {
                let at = format!("method {name}");
                (args, results) = (r.values(&at)?, r.values(&at)?);
            }
        }
        let mut when: Vec<(String, Fields)> = Vec::new();
        if sdk >= 5 {
            for _ in 0..r.count(MAX_BOUND as u32, "components it waits for")? {
                let c = r.component_name(&uses)?;
                let n = components.iter().find(|k: &&Component| k.name == c).map(|k| k.fields.len() as u32);
                let fields = r.fields(n, &format!("system {name}, when {c}"))?;
                when.push((c, fields));
            }
            check_when(&name, context, &components, &bound, &grain, &when)?;
        }
        let mut sets: Vec<(String, Grain)> = Vec::new();
        if sdk >= 6 {
            for _ in 0..r.count(MAX_BOUND as u32, "components it sets")? {
                let c = r.component_name(&uses)?;
                let n = components.iter().find(|k: &&Component| k.name == c).map(|k| k.fields.len() as u32);
                let at = format!("system {name}, sets {c}");
                let g = Grain { reads: r.fields(n, &at)?, writes: r.fields(n, &at)?, prev: r.fields(n, &at)? };
                check_grain(&g, Access::Write, &at)?;
                if !g.prev.is_empty() {
                    return Err(ManifestError(format!("{at}: it can't read last step's values")));
                }
                if sets.iter().any(|(b, _)| *b == c) {
                    return Err(ManifestError(format!("{at}: listed twice")));
                }
                sets.push((c, g));
            }
        }
        let s = System {
            name,
            context,
            stage,
            creates,
            physics,
            members,
            draws,
            bound,
            through,
            grain,
            reads_other,
            prev_other,
            emits,
            calls,
            args,
            results,
            when,
            sets,
        };
        check_context(&s)?;
        systems.push(s);
    }
    // Per-frame code makes the whole script one player's (logic.md 7.5), and no other script can call into that.
    let has = |c: Context| systems.iter().find(|s| s.context == c);
    if let (Some(f), Some(m)) = (has(Context::Frame), has(Context::Method)) {
        return Err(ManifestError(format!("method {}: a script with per-frame code ({}) has none", m.name, f.name)));
    }
    // The per-player modes, only when some field has one (pe-sdk writes no empty section).
    let mut modes: Vec<DeclaredMode> = Vec::new();
    if r.at != b.len() {
        // pe-world's cap, so a module whose `Register` no machine could decode is refused here, with a reason.
        let n = r.count(pe_world::per_player::MAX_DECLARED as u32, "per-player modes")?;
        if n == 0 {
            return Err(ManifestError("an empty per-player modes section".into()));
        }
        for _ in 0..n {
            let (component, field) = (r.u32()? as usize, r.u32()? as usize);
            let (mode, selector) = (r.u8()?, r.u8()?);
            let c = (components.get(component))
                .ok_or_else(|| ManifestError(format!("a per-player mode on component {component}, not declared")))?;
            let at = || format!("{}.{field}", c.name);
            if !is_own(&c.name) || field >= c.fields.len() {
                return Err(ManifestError(format!(
                    "a per-player mode on {}: not a field of a script's component",
                    at()
                )));
            }
            let fits = match mode {
                1 => matches!(selector, 0..=6 | 8 | 9),
                2 => selector == 0,
                _ => false,
            };
            if !fits {
                return Err(ManifestError(format!("{}: mode {mode} with selector {selector}", at())));
            }
            if modes.last().is_some_and(|l| (l.component, l.field) >= (component, field)) {
                return Err(ManifestError(format!("{}: per-player modes out of order or twice", at())));
            }
            modes.push(DeclaredMode { component, field, mode, selector });
        }
    }
    if r.at != b.len() {
        return Err(ManifestError("trailing bytes".into()));
    }
    components.extend(marks(&systems));
    components.push(stops());
    Ok(Manifest { abi, sdk, batch_addr, batch_cap, uses, components, systems, modes, bytes: b.into() })
}

/// A system that waits for a change (logic.md 3.5b): a step system, for fields it reads or writes on the bound object
/// itself, each component once.
fn check_when(
    system: &str,
    context: Context,
    components: &[Component],
    bound: &[(String, Access)],
    grain: &[Grain],
    when: &[(String, Fields)],
) -> Result<(), ManifestError> {
    for (k, (c, fields)) in when.iter().enumerate() {
        let bad = |why: &str| Err(ManifestError(format!("system {system}, when {c}: {why}")));
        if context != Context::Step {
            return bad("only a step system waits for a change");
        }
        if when[..k].iter().any(|(b, _)| b == c) {
            return bad("listed twice");
        }
        if c == crate::pose::NAME {
            return bad("a pose changes with every object above; wait for a field a pure link drives from it");
        }
        let Some(g) = bound.iter().position(|(b, _)| b == c).map(|i| &grain[i]) else {
            return bad("the system neither reads nor writes it");
        };
        if fields.is_empty() {
            return bad("no field");
        }
        // A component the script doesn't list is refused at bind, by name.
        let all = components.iter().find(|k| k.name == *c).map_or(0, |k| k.fields.len() as u32);
        if (0..all).any(|f| fields.has(f) && !g.reads.has(f) && !g.writes.has(f)) {
            return bad("it waits for a field it neither reads nor writes");
        }
    }
    Ok(())
}

/// The component a script has without declaring it when it has systems that run only where something changed (pure links,
/// logic.md 3.7, and those that wait for a change, 3.5b): what each last saw on an object, [`crate::run`]'s to write. It
/// comes last, one field for each such system under its name, so that a new version of the script takes the marks over by
/// name.
fn marks(systems: &[System]) -> Option<Component> {
    let links = systems.iter().filter(|s| s.has_mark());
    let field = |(k, s): (usize, &System)| Field {
        name: s.name.clone(),
        kind: FieldKind::U32,
        count: 4,
        offset: MARK * k as u32,
        color: None,
    };
    let fields: Vec<Field> = links.enumerate().map(field).collect();
    let size = MARK * fields.len() as u32;
    (size > 0).then(|| Component { name: pe_world::script::MARKS_NAME.into(), size, align: 4, fields })
}

/// The component every script has without declaring it, for the mark on an object it is stopped on (logic.md 3.6;
/// [`crate::run::Stopped`]).
fn stops() -> Component {
    let field = |name: &str, kind, offset| Field { name: name.into(), kind, count: 1, offset, color: None };
    let fields =
        vec![field("step", FieldKind::U64, 0), field("fault", FieldKind::U32, 8), field("system", FieldKind::U32, 12)];
    Component { name: pe_world::script::STOPS_NAME.into(), size: 16, align: 8, fields }
}

/// The bytes of one mark.
pub(crate) const MARK: u32 = 16;

/// What each context may declare (SDK 4; logic.md 3.2, 7.6).
fn check_context(s: &System) -> Result<(), ManifestError> {
    let prev = s.grain.iter().any(|g| !g.prev.is_empty()) || s.prev_other.contains(&true);
    if s.draws && s.context != Context::Frame {
        return Err(ManifestError(format!(
            "{} places its objects in the picture, which only a per-frame system can",
            s.name
        )));
    }
    let writes = s.bound.iter().any(|(_, a)| *a == Access::Write);
    // An object's pose is composed from its own `Transform` and its ancestors'. Any field of it counts, scale too: the
    // same link on a parent moves its children.
    let poses_itself = s.bound.iter().zip(&s.through).any(|((c, _), t)| t.is_none() && c == crate::pose::NAME)
        && s.bound.iter().any(|(c, a)| *a == Access::Write && c == TRANSFORM);
    let (what, bad): (&str, &[(bool, &str)]) = match s.context {
        Context::Step => return Ok(()),
        // Its outputs are a function of its declared inputs and nothing else.
        Context::Link => (
            "pure link",
            &[
                (s.creates, "creates objects"),
                (s.physics, "sets velocities"),
                (!s.sets.is_empty(), "sets other objects' fields"),
                (s.members, "reads the member list"),
                (!s.reads_other.is_empty(), "reads other objects without a reference"),
                (!s.emits.is_empty(), "emits events"),
                (!s.calls.is_empty(), "calls methods"),
                (!writes, "writes nothing"),
                (poses_itself, "reads its own object's pose and writes its Transform"),
            ],
        ),
        // It writes its own player's values only, and has no step for a `prev` to look back to.
        Context::Frame => (
            "per-frame system",
            &[
                (s.creates, "creates objects"),
                (s.physics, "sets velocities"),
                (!s.sets.is_empty(), "sets other objects' fields"),
                (!s.emits.is_empty(), "emits events"),
                (!s.calls.is_empty(), "calls methods"),
                (prev, "reads last step's values"),
            ],
        ),
        // It runs at its caller's place in the step, so `prev` would promise an order it doesn't choose.
        Context::Method => ("method", &[(prev, "reads last step's values")]),
    };
    match bad.iter().find(|(b, _)| *b) {
        Some((_, why)) => Err(ManifestError(format!("{what} {} {why}, which it can't", s.name))),
        None => Ok(()),
    }
}

/// A link's inputs read through a reference: each names a field its own object's row holds one object id in, and that
/// the link reads, so what it sees is a function of its declared inputs.
fn check_references(
    system: &str,
    context: Context,
    components: &[Component],
    bound: &[(String, Access)],
    grain: &[Grain],
    through: &[Option<(usize, usize)>],
) -> Result<(), ManifestError> {
    for ((c, a), t) in bound.iter().zip(through) {
        let Some((of, field)) = *t else { continue };
        let bad = |why: &str| Err(ManifestError(format!("system {system}, {c}: {why}")));
        if context != Context::Link {
            return bad("only a pure link reads through a reference");
        }
        if *a != Access::Read {
            return bad("a link writes its own object only");
        }
        if through.get(of) != Some(&None) {
            return bad("the reference isn't in a row of the link's own object");
        }
        if !grain[of].reads.has(field as u32) {
            return bad("the link doesn't read the reference it goes through");
        }
        // A component the script doesn't list is refused at bind, by name.
        if let Some(k) = components.iter().find(|k| k.name == bound[of].0) {
            let f = k.fields.get(field);
            if !f.is_some_and(|f| f.kind == FieldKind::ObjectId && f.count == 1) {
                return bad("the reference isn't one object id");
            }
        }
    }
    Ok(())
}

/// The store's layout rules, checked here so a bad declaration is refused at submission: fields inside the row,
/// aligned to their kind, not overlapping, and no padding (a row is exactly its fields, so its bytes are defined).
/// A binding's field lists, checked (3.5): no field in two lists, a whole-component list alone, a read binding writes
/// nothing, a write binding writes some field.
fn check_grain(g: &Grain, a: Access, at: &str) -> Result<(), ManifestError> {
    let lists = [&g.reads, &g.writes, &g.prev];
    let all = lists.iter().filter(|f| matches!(f, Fields::All)).count();
    if all > 1 || (all == 1 && lists.iter().filter(|f| !f.is_empty()).count() > 1) {
        return Err(ManifestError(format!("{at}: every field, and some field again")));
    }
    for (i, x) in lists.iter().enumerate() {
        if let Fields::List(l) = x {
            for f in l {
                if lists.iter().enumerate().any(|(k, y)| k != i && y.has(*f)) {
                    return Err(ManifestError(format!("{at}: field {f} is named twice")));
                }
            }
        }
    }
    match a {
        Access::Read if !g.writes.is_empty() => Err(ManifestError(format!("{at}: a read binding writes a field"))),
        Access::Write if g.writes.is_empty() => Err(ManifestError(format!("{at}: a write binding writes no field"))),
        _ => Ok(()),
    }
}

/// The prefix of an engine component's name in a manifest (`pe.Light`): `pe_sdk::engine` declares them.
pub const ENGINE_PREFIX: &str = "pe.";

/// The engine's transform, which an object's pose is composed from ([`crate::pose`]).
const TRANSFORM: &str = "pe.Transform";

/// Whether a component's name in a manifest is one the script declares itself: not the engine's (`pe.Light`), nor
/// another script's (`door.Hinge`, SDK 4). Only these are registered with its commit and get ids from its version. So
/// is where its marks are kept (`pe_world::script::is_kept_for_it`), though no script declares it.
pub fn is_own(name: &str) -> bool {
    !name.contains('.') || pe_world::script::is_kept_for_it(name)
}

/// Whether it is another script's (`door.Hinge`, SDK 4): neither the script's own nor the engine's.
pub fn is_theirs(name: &str) -> bool {
    !is_own(name) && !name.starts_with(ENGINE_PREFIX)
}

fn is_ident(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn check_layout(name: &str, size: u32, align: u32, fields: &[Field]) -> Result<(), ManifestError> {
    let bad = |m: String| Err(ManifestError(format!("component {name}: {m}")));
    if !align.is_power_of_two() || align > 16 || !size.is_multiple_of(align) {
        return bad(format!("size {size} and alignment {align} do not fit"));
    }
    let mut spans: Vec<(u32, u32, &str)> = Vec::new();
    for f in fields {
        let el = f.kind.size();
        let a = f.kind.align();
        let len = el.checked_mul(f.count).filter(|&l| l > 0);
        let Some(len) = len else { return bad(format!("{}: count {}", f.name, f.count)) };
        if f.offset % a != 0 || f.offset.checked_add(len).is_none_or(|e| e > size) {
            return bad(format!("{}: offset {} does not fit", f.name, f.offset));
        }
        // pe-sim's registration refuses it too; here the author reads why (world-model.md 3.6).
        if f.color.is_some() && !(f.kind == FieldKind::F32 && (f.count == 3 || f.count == 4)) {
            return bad(format!("{}: a colour is 3 or 4 f32 elements", f.name));
        }
        spans.push((f.offset, f.offset + len, &f.name));
    }
    spans.sort();
    let mut at = 0;
    for (a, b, n) in &spans {
        if *a != at {
            return bad(if *a < at { format!("{n} overlaps") } else { format!("padding before {n}") });
        }
        at = *b;
    }
    if at != size {
        return bad(format!("padding at the end ({} of {size} bytes used)", at));
    }
    Ok(())
}

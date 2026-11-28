//! The manifest, decoded and checked (docs/spec/logic.md 3.2). The encoding is pe-sdk's [`pe_sdk::manifest`].

use pe_sdk::layout::{
    Access, BATCH_ALIGN, ColorSpace, FLAG_CREATES, FLAG_PHYSICS, FieldKind, MANIFEST_MAGIC, MAX_BOUND, Stage,
    split_field_byte,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct System {
    pub name: String,
    pub stage: Stage,
    /// It may create, destroy and copy objects.
    pub creates: bool,
    /// It may set velocities and place players (logic.md 3.2).
    pub physics: bool,
    pub bound: Vec<(String, Access)>,
    pub reads_other: Vec<String>,
    pub emits: Vec<(String, bool)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub abi: u32,
    pub sdk: u32,
    /// The batch area's address in the module's memory, and its size.
    pub batch_addr: u32,
    pub batch_cap: u32,
    pub components: Vec<Component>,
    pub systems: Vec<System>,
    /// The per-player modes its components declare (logic.md 7.4), ascending by (component, field).
    pub modes: Vec<DeclaredMode>,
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

    /// A component's name: an identifier (the script's own), or `pe.` and an identifier (an engine component, which
    /// `pe_sdk::engine` declares; logic.md 3.2). A script's own name can never contain a `.`.
    fn component_name(&mut self) -> Result<String, ManifestError> {
        let n = self.count(256, "bytes in a name")? as usize;
        let s = std::str::from_utf8(self.take(n)?).map_err(|_| ManifestError("a name is not UTF-8".into()))?;
        if !is_ident(s.strip_prefix(ENGINE_PREFIX).unwrap_or(s)) {
            return Err(ManifestError(format!("{s:?} is not a component name")));
        }
        Ok(s.to_string())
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
    if !matches!(sdk, 1 | 2) {
        return Err(ManifestError(format!("unsupported SDK version {sdk}")));
    }
    let batch_addr = r.u32()?;
    let batch_cap = r.u32()?;
    if !(batch_addr as usize).is_multiple_of(BATCH_ALIGN) {
        return Err(ManifestError("the batch area is not 16-aligned".into()));
    }
    let mut components = Vec::new();
    for _ in 0..r.count(256, "components")? {
        let name = r.component_name()?;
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
        let stage = match r.u8()? {
            1 => Stage::PrePhysics,
            2 => Stage::PostPhysics,
            s => return Err(ManifestError(format!("system {name}: unknown stage {s}"))),
        };
        // The flags byte: bit 0 `creates`, bit 1 `physics` (pe-sdk `FLAG_*`); a manifest from before `physics` has 0
        // or 1, so it decodes as it did. Any other bit is refused.
        let flags = r.u8()?;
        if flags & !(FLAG_CREATES | FLAG_PHYSICS) != 0 {
            return Err(ManifestError(format!("system {name}: unknown flags {flags:#04x}")));
        }
        let (creates, physics) = (flags & FLAG_CREATES != 0, flags & FLAG_PHYSICS != 0);
        let mut bound = Vec::new();
        for _ in 0..r.count(MAX_BOUND as u32, "bound components")? {
            let c = r.component_name()?;
            let a = match r.u8()? {
                0 => Access::Read,
                1 => Access::Write,
                _ => return Err(ManifestError(format!("system {name}: bad access"))),
            };
            if bound.iter().any(|(b, _): &(String, Access)| *b == c) {
                return Err(ManifestError(format!("system {name} binds {c} twice")));
            }
            bound.push((c, a));
        }
        let mut reads_other = Vec::new();
        for _ in 0..r.count(64, "reads")? {
            reads_other.push(r.component_name()?);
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
        systems.push(System { name, stage, creates, physics, bound, reads_other, emits });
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
            if c.name.starts_with(ENGINE_PREFIX) || field >= c.fields.len() {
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
    Ok(Manifest { abi, sdk, batch_addr, batch_cap, components, systems, modes })
}

/// The store's layout rules, checked here so a bad declaration is refused at submission: fields inside the row,
/// aligned to their kind, not overlapping, and no padding (a row is exactly its fields, so its bytes are defined).
/// The prefix of an engine component's name in a manifest (`pe.Light`): `pe_sdk::engine` declares them.
pub const ENGINE_PREFIX: &str = "pe.";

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

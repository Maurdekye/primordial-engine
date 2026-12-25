//! Components a script declares (docs/spec/logic.md 3.2). [`component!`](crate::component!) makes a `#[repr(C)]`
//! struct whose layout the store checks against its own rules, and its description for the manifest.

use crate::layout::{ColorSpace, FieldKind};
use crate::space::{OffsetFrom, Pos, Saved};

/// A type a component field may have. Arrays of a scalar are one field with a count. `Offset` is deliberately not a
/// field type: a saved offset must name its reference, so it is an [`OffsetFrom<Own>`](crate::space::OffsetFrom) or
/// an `OffsetFrom<Parent>` (logic.md 8).
pub trait Field: Copy {
    /// As [`Component::__pe_made`].
    #[doc(hidden)]
    fn __pe_made();
    const KIND: FieldKind;
    const COUNT: u32;
    #[doc(hidden)]
    fn decode(_: &[u8]) -> Option<Self> {
        None
    }
    /// Its bytes as a row has them, into exactly the space they fill.
    #[doc(hidden)]
    fn encode(&self, out: &mut [u8]);
    /// The colour space, for a type that holds a colour ([`LinearRgb`], [`LinearRgba`]).
    const COLOR: Option<ColorSpace> = None;
}

pub use crate::color::{LinearRgb, LinearRgba};

impl Field for LinearRgb {
    fn __pe_made() {}
    const KIND: FieldKind = FieldKind::F32;
    const COUNT: u32 = 3;
    const COLOR: Option<ColorSpace> = Some(ColorSpace::LinearSrgb);
    fn decode(bytes: &[u8]) -> Option<Self> {
        Some(Self(<[f32; 3]>::decode(bytes)?))
    }
    fn encode(&self, out: &mut [u8]) {
        self.0.encode(out);
    }
}

impl Field for LinearRgba {
    fn __pe_made() {}
    fn decode(bytes: &[u8]) -> Option<Self> {
        Some(Self(<[f32; 4]>::decode(bytes)?))
    }
    fn encode(&self, out: &mut [u8]) {
        self.0.encode(out);
    }
    const KIND: FieldKind = FieldKind::F32;
    const COUNT: u32 = 4;
    const COLOR: Option<ColorSpace> = Some(ColorSpace::LinearSrgb);
}

/// Three `f32` in the store. The space it is relative to is in the type, so a script reads it back as the
/// `Offset<Own>` or `Offset<Parent>` it saved.
impl<S: Saved> Field for OffsetFrom<S> {
    fn __pe_made() {}
    fn decode(bytes: &[u8]) -> Option<Self> {
        let [x, y, z] = <[f32; 3]>::decode(bytes)?;
        Some(crate::space::Offset::new(x, y, z).into())
    }
    fn encode(&self, out: &mut [u8]) {
        self.get().to_array().encode(out);
    }
    const KIND: FieldKind = FieldKind::F32;
    const COUNT: u32 = 3;
}

/// An object id, as the store keeps it (16 bytes, 8-aligned like the store's 8-byte kinds).
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ObjectId(pub [u8; 16]);

/// A member's public key.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemberKey(pub [u8; 32]);

/// A 256-bit digest.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hash(pub [u8; 32]);

macro_rules! scalar {
    ($($t:ty => $k:ident : $decode:expr, $encode:expr);* $(;)?) => {
        $(
            impl Field for $t {
                fn __pe_made() {}
                const KIND: FieldKind = FieldKind::$k;
                const COUNT: u32 = 1;
                fn decode(bytes: &[u8]) -> Option<Self> { ($decode)(bytes) }
                fn encode(&self, out: &mut [u8]) { out.copy_from_slice(&($encode)(*self)) }
            }
            impl<const N: usize> Field for [$t; N] {
                fn __pe_made() {}
                const KIND: FieldKind = FieldKind::$k;
                const COUNT: u32 = N as u32;
                fn decode(bytes: &[u8]) -> Option<Self> {
                    let mut values = [<$t>::decode(&[0; <$t as Field>::KIND.size() as usize])?; N];
                    let size = Self::KIND.size() as usize;
                    for (i, value) in values.iter_mut().enumerate() {
                        *value = <$t>::decode(bytes.get(i * size..)?.get(..size)?)?;
                    }
                    Some(values)
                }
                fn encode(&self, out: &mut [u8]) {
                    for (value, out) in self.iter().zip(out.chunks_exact_mut(<$t as Field>::KIND.size() as usize)) {
                        value.encode(out);
                    }
                }
            }
        )*
    };
}

scalar!(
    u8 => U8: |b: &[u8]| Some(u8::from_le_bytes(b.try_into().ok()?)), u8::to_le_bytes;
    u16 => U16: |b: &[u8]| Some(u16::from_le_bytes(b.try_into().ok()?)), u16::to_le_bytes;
    u32 => U32: |b: &[u8]| Some(u32::from_le_bytes(b.try_into().ok()?)), u32::to_le_bytes;
    u64 => U64: |b: &[u8]| Some(u64::from_le_bytes(b.try_into().ok()?)), u64::to_le_bytes;
    i8 => I8: |b: &[u8]| Some(i8::from_le_bytes(b.try_into().ok()?)), i8::to_le_bytes;
    i16 => I16: |b: &[u8]| Some(i16::from_le_bytes(b.try_into().ok()?)), i16::to_le_bytes;
    i32 => I32: |b: &[u8]| Some(i32::from_le_bytes(b.try_into().ok()?)), i32::to_le_bytes;
    i64 => I64: |b: &[u8]| Some(i64::from_le_bytes(b.try_into().ok()?)), i64::to_le_bytes;
    f32 => F32: |b: &[u8]| {
        let v = f32::from_le_bytes(b.try_into().ok()?);
        v.is_finite().then_some(v)
    }, f32::to_le_bytes;
    f64 => F64: |b: &[u8]| {
        let v = f64::from_le_bytes(b.try_into().ok()?);
        v.is_finite().then_some(v)
    }, f64::to_le_bytes;
    bool => Bool: |b: &[u8]| match b { [0] => Some(false), [1] => Some(true), _ => None }, |v: bool| [v as u8];
    ObjectId => ObjectId: |b: &[u8]| Some(ObjectId(b.try_into().ok()?)), |v: ObjectId| v.0;
    Pos => Pos: |b: &[u8]| Pos::from_root_row(
        <[i64; 3]>::decode(b.get(..24)?)?,
        <[f64; 3]>::decode(b.get(24..)?)?,
    ).ok(), |v: Pos| {
        let ((chunk, local), mut row) = (v.to_root_row(), [0; 48]);
        chunk.encode(&mut row[..24]);
        local.encode(&mut row[24..]);
        row
    };
    MemberKey => MemberKey: |b: &[u8]| Some(MemberKey(b.try_into().ok()?)), |v: MemberKey| v.0;
    Hash => Hash: |b: &[u8]| Some(Hash(b.try_into().ok()?)), |v: Hash| v.0;
);

/// One field of a component, for the manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldDesc {
    pub name: &'static str,
    pub kind: FieldKind,
    pub count: u32,
    pub offset: u32,
    /// Set by the field's type: [`LinearRgb`] and [`LinearRgba`] are colours.
    pub color: Option<ColorSpace>,
    /// Its per-player mode on every object (logic.md 7.4), from a `#[decoupled]` or `#[desynchronized]` attribute
    /// in [`component!`](crate::component!); `None`: synchronized, the default.
    pub mode: Option<FieldMode>,
}

/// A per-player field's mode, declared in a component's schema (logic.md 7.4). A schema-declared mode holds on every
/// object; an edit can set a field's mode on one object too (pe-world's `SetFieldMode`). The mode is not part of
/// the component's description or id, so changing it re-keys nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldMode {
    /// Each player publishes their own value; a shared script's plain read gives the selector's result.
    Decoupled(Selector),
    /// Each player keeps their own value and never publishes it; a shared script reads the shared value.
    Desynchronized,
}

/// What a shared script's plain read of a decoupled field gives (logic.md 7.4). Codes are pe-world's. A selector
/// naming one player isn't here: a schema can't know a player, so only an edit on one object can set one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Selector {
    /// The most recent published value (the default).
    Latest = 0,
    /// A bool: whether any player's value is true.
    Any = 1,
    /// A bool: whether every player's value is true.
    All = 2,
    /// Numbers: the sum over players.
    Sum = 3,
    /// Numbers: the mean over players.
    Average = 4,
    Min = 5,
    Max = 6,
    /// The value of the player holding the object.
    Holder = 8,
    /// The value of the object's owner.
    Owner = 9,
}

#[doc(hidden)]
pub fn decode_field<F: Field>(bytes: &[u8], offset: usize) -> Option<F> {
    let len = (F::KIND.size() as usize).checked_mul(F::COUNT as usize)?;
    F::decode(bytes.get(offset..)?.get(..len)?)
}

/// A component type. Only [`component!`](crate::component!) makes one.
pub trait Component: Copy + 'static {
    /// Keeps a script from writing one by hand: this name isn't available to it (pe-logic's `own_files`). Such a type could
    /// hold a reference, and a row's bytes would then say what it points to.
    #[doc(hidden)]
    fn __pe_made();
    const NAME: &'static str;
    const FIELDS: &'static [FieldDesc];
    #[doc(hidden)]
    fn decode_row(_: &[u8]) -> Option<Self> {
        None
    }
    const SIZE: u32 = core::mem::size_of::<Self>() as u32;
    const ALIGN: u32 = core::mem::align_of::<Self>() as u32;
}

/// A component's description, as a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComponentInfo {
    pub name: &'static str,
    pub size: u32,
    pub align: u32,
    pub fields: &'static [FieldDesc],
}

pub const fn info<C: Component>() -> ComponentInfo {
    ComponentInfo { name: C::NAME, size: C::SIZE, align: C::ALIGN, fields: C::FIELDS }
}

/// Declares a component: a `#[repr(C)]` struct of [`Field`] types. A field of type [`LinearRgb`] or [`LinearRgba`] is
/// marked a colour. A field may carry one per-player mode (logic.md 7.4): `#[decoupled]` (the latest value),
/// `#[decoupled(sum)]` with a selector (`latest`, `any`, `all`, `sum`, `average`, `min`, `max`, `holder`, `owner`),
/// or `#[desynchronized]`. These attributes go into the manifest, not onto the struct.
///
/// ```
/// pe_sdk::component! {
///     /// How a lamp blinks.
///     pub struct Blink { period: f32, phase: f32, near: f32 }
/// }
/// use pe_sdk::component::Component;
/// assert_eq!(Blink::NAME, "Blink");
/// assert_eq!(Blink::FIELDS[1].offset, 4);
///
/// pe_sdk::component! {
///     /// A glow, in linear light.
///     pub struct Glow { color: pe_sdk::component::LinearRgb, intensity: f32 }
/// }
/// assert_eq!(Glow::FIELDS[0].color, Some(pe_sdk::layout::ColorSpace::LinearSrgb));
/// assert_eq!(Glow::FIELDS[1].color, None);
///
/// pe_sdk::component! {
///     /// A vote each player casts.
///     pub struct Vote {
///         /// Whether this player is in.
///         #[decoupled(any)]
///         ready: bool,
///         #[desynchronized]
///         hue: f32,
///         count: u32,
///     }
/// }
/// use pe_sdk::component::{FieldMode, Selector};
/// assert_eq!(Vote::FIELDS[0].mode, Some(FieldMode::Decoupled(Selector::Any)));
/// assert_eq!(Vote::FIELDS[1].mode, Some(FieldMode::Desynchronized));
/// assert_eq!(Vote::FIELDS[2].mode, None);
/// ```
///
/// A field takes one mode: two mode attributes on it don't compile.
/// ```compile_fail
/// pe_sdk::component! {
///     pub struct Both { #[decoupled] #[desynchronized] x: f32 }
/// }
/// ```
/// ```compile_fail
/// pe_sdk::component! {
///     pub struct Twice { #[decoupled(sum)] #[decoupled] x: f32 }
/// }
/// ```
///
/// **Another script's component** (logic.md 7.5) is declared as `alias.Name`, with the fields that script gives it, and
/// `script!`'s `uses` says which script the alias is. Its fields' per-player modes are that script's to declare.
/// ```
/// pe_sdk::component! {
///     pub struct dial.Dial { angle: f32 }
/// }
/// use pe_sdk::component::Component;
/// assert_eq!(Dial::NAME, "dial.Dial");
/// ```
/// ```compile_fail
/// pe_sdk::component! {
///     pub struct dial.Dial { #[decoupled] angle: f32 }
/// }
/// ```
#[macro_export]
macro_rules! component {
    ($(#[$m:meta])* $vis:vis struct $alias:ident . $name:ident { $($(#[$fm:meta])* $f:ident : $t:ty),* $(,)? }) => {
        $(#[$m])*
        #[repr(C)]
        #[derive(Clone, Copy, Debug, PartialEq)]
        $vis struct $name { $($(#[$fm])* pub $f: $t,)* }

        $crate::__pe_component! { $name, concat!(stringify!($alias), ".", stringify!($name)), $($f: $t [])* }
    };
    ($(#[$m:meta])* $vis:vis struct $name:ident { $($(#[$($fm:tt)*])* $f:ident : $t:ty),* $(,)? }) => {
        $crate::__pe_struct! { @f [$(#[$m])* ; $vis $name] [] [] $($(#[$($fm)*])* $f : $t,)* }

        $crate::__pe_component! { $name, stringify!($name), $($f: $t [$([$($fm)*])*])* }
    };
}

/// [`component!`]'s description of a struct, under the name its manifest gives it.
#[doc(hidden)]
#[macro_export]
macro_rules! __pe_component {
    ($name:ident, $named:expr, $($f:ident : $t:ty [$($mode:tt)*])*) => {
        impl $crate::component::Component for $name {
            fn __pe_made() {}
            fn decode_row(bytes: &[u8]) -> Option<Self> {
                Some(Self {
                    $($f: $crate::component::decode_field::<$t>(
                        bytes, ::core::mem::offset_of!($name, $f),
                    )?,)*
                })
            }
            const NAME: &'static str = $named;
            const FIELDS: &'static [$crate::component::FieldDesc] = &[
                $($crate::component::FieldDesc {
                    name: stringify!($f),
                    kind: <$t as $crate::component::Field>::KIND,
                    count: <$t as $crate::component::Field>::COUNT,
                    offset: ::core::mem::offset_of!($name, $f) as u32,
                    color: <$t as $crate::component::Field>::COLOR,
                    mode: $crate::__pe_mode!($($mode)*),
                }),*
            ];
        }
    };
}

/// [`component!`]'s struct: each field keeps its attributes but the per-player modes, which only the manifest
/// carries.
#[doc(hidden)]
#[macro_export]
macro_rules! __pe_struct {
    (@f $h:tt [$($done:tt)*] [$($keep:tt)*] #[decoupled $($x:tt)*] $($rest:tt)*) => {
        $crate::__pe_struct! { @f $h [$($done)*] [$($keep)*] $($rest)* }
    };
    (@f $h:tt [$($done:tt)*] [$($keep:tt)*] #[desynchronized $($x:tt)*] $($rest:tt)*) => {
        $crate::__pe_struct! { @f $h [$($done)*] [$($keep)*] $($rest)* }
    };
    (@f $h:tt [$($done:tt)*] [$($keep:tt)*] #[$($a:tt)*] $($rest:tt)*) => {
        $crate::__pe_struct! { @f $h [$($done)*] [$($keep)* #[$($a)*]] $($rest)* }
    };
    (@f $h:tt [$($done:tt)*] [$($keep:tt)*] $f:ident : $t:ty, $($rest:tt)*) => {
        $crate::__pe_struct! { @f $h [$($done)* $($keep)* pub $f: $t,] [] $($rest)* }
    };
    (@f [$(#[$m:meta])* ; $vis:vis $name:ident] [$($done:tt)*] []) => {
        $(#[$m])*
        #[repr(C)]
        #[derive(Clone, Copy, Debug, PartialEq)]
        $vis struct $name { $($done)* }
    };
}

/// A field's per-player mode from its attributes (logic.md 7.4): its `#[decoupled]`, `#[decoupled(selector)]` or
/// `#[desynchronized]`, else `None`. A second mode attribute on the field doesn't compile.
#[doc(hidden)]
#[macro_export]
macro_rules! __pe_mode {
    () => { ::core::option::Option::None };
    ([decoupled] $($r:tt)*) => {
        $crate::__pe_one_mode!(
            ::core::option::Option::Some($crate::component::FieldMode::Decoupled($crate::component::Selector::Latest));
            $($r)*
        )
    };
    ([decoupled($s:ident)] $($r:tt)*) => {
        $crate::__pe_one_mode!(
            ::core::option::Option::Some($crate::component::FieldMode::Decoupled($crate::__pe_selector!($s)));
            $($r)*
        )
    };
    ([desynchronized] $($r:tt)*) => {
        $crate::__pe_one_mode!(::core::option::Option::Some($crate::component::FieldMode::Desynchronized); $($r)*)
    };
    ([$($other:tt)*] $($r:tt)*) => { $crate::__pe_mode!($($r)*) };
}

/// `$mode`, after checking that no attribute in the rest is a second mode.
#[doc(hidden)]
#[macro_export]
macro_rules! __pe_one_mode {
    ($mode:expr ;) => { $mode };
    ($mode:expr ; [decoupled $($x:tt)*] $($r:tt)*) => {
        compile_error!("a field takes one per-player mode: #[decoupled], #[decoupled(selector)] or #[desynchronized]")
    };
    ($mode:expr ; [desynchronized $($x:tt)*] $($r:tt)*) => {
        compile_error!("a field takes one per-player mode: #[decoupled], #[decoupled(selector)] or #[desynchronized]")
    };
    ($mode:expr ; [$($other:tt)*] $($r:tt)*) => { $crate::__pe_one_mode!($mode ; $($r)*) };
}

/// A selector's name in `#[decoupled(...)]`.
#[doc(hidden)]
#[macro_export]
macro_rules! __pe_selector {
    (latest) => {
        $crate::component::Selector::Latest
    };
    (any) => {
        $crate::component::Selector::Any
    };
    (all) => {
        $crate::component::Selector::All
    };
    (sum) => {
        $crate::component::Selector::Sum
    };
    (average) => {
        $crate::component::Selector::Average
    };
    (min) => {
        $crate::component::Selector::Min
    };
    (max) => {
        $crate::component::Selector::Max
    };
    (holder) => {
        $crate::component::Selector::Holder
    };
    (owner) => {
        $crate::component::Selector::Owner
    };
    ($other:ident) => {
        compile_error!(concat!(
            "unknown selector `",
            stringify!($other),
            "`: latest, any, all, sum, average, min, max, holder or owner"
        ))
    };
}

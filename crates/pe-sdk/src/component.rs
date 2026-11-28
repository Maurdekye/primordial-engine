//! Components a script declares (docs/spec/logic.md 3.2). [`component!`](crate::component!) makes a `#[repr(C)]`
//! struct whose layout the store checks against its own rules, and its description for the manifest.

use crate::layout::{ColorSpace, FieldKind};
use crate::space::{OffsetFrom, Pos, Saved};

/// A type a component field may have. Arrays of a scalar are one field with a count. `Offset` is deliberately not a
/// field type: a saved offset must name its reference, so it is an [`OffsetFrom<Own>`](crate::space::OffsetFrom) or
/// an `OffsetFrom<Parent>` (logic.md 8).
pub trait Field: Copy {
    const KIND: FieldKind;
    const COUNT: u32;
    #[doc(hidden)]
    fn decode(_: &[u8]) -> Option<Self> {
        None
    }
    /// The colour space, for a type that holds a colour ([`LinearRgb`], [`LinearRgba`]).
    const COLOR: Option<ColorSpace> = None;
}

pub use crate::color::{LinearRgb, LinearRgba};

impl Field for LinearRgb {
    const KIND: FieldKind = FieldKind::F32;
    const COUNT: u32 = 3;
    const COLOR: Option<ColorSpace> = Some(ColorSpace::LinearSrgb);
    fn decode(bytes: &[u8]) -> Option<Self> {
        Some(Self(<[f32; 3]>::decode(bytes)?))
    }
}

impl Field for LinearRgba {
    fn decode(bytes: &[u8]) -> Option<Self> {
        Some(Self(<[f32; 4]>::decode(bytes)?))
    }
    const KIND: FieldKind = FieldKind::F32;
    const COUNT: u32 = 4;
    const COLOR: Option<ColorSpace> = Some(ColorSpace::LinearSrgb);
}

/// Three `f32` in the store. The space it is relative to is in the type, so a script reads it back as the
/// `Offset<Own>` or `Offset<Parent>` it saved.
impl<S: Saved> Field for OffsetFrom<S> {
    fn decode(bytes: &[u8]) -> Option<Self> {
        let [x, y, z] = <[f32; 3]>::decode(bytes)?;
        Some(crate::space::Offset::new(x, y, z).into())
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
    ($($t:ty => $k:ident : $decode:expr),* $(,)?) => {
        $(
            impl Field for $t {
                const KIND: FieldKind = FieldKind::$k;
                const COUNT: u32 = 1;
                fn decode(bytes: &[u8]) -> Option<Self> { ($decode)(bytes) }
            }
            impl<const N: usize> Field for [$t; N] {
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
            }
        )*
    };
}

scalar!(
    u8 => U8: |b: &[u8]| Some(u8::from_le_bytes(b.try_into().ok()?)),
    u16 => U16: |b: &[u8]| Some(u16::from_le_bytes(b.try_into().ok()?)),
    u32 => U32: |b: &[u8]| Some(u32::from_le_bytes(b.try_into().ok()?)),
    u64 => U64: |b: &[u8]| Some(u64::from_le_bytes(b.try_into().ok()?)),
    i8 => I8: |b: &[u8]| Some(i8::from_le_bytes(b.try_into().ok()?)),
    i16 => I16: |b: &[u8]| Some(i16::from_le_bytes(b.try_into().ok()?)),
    i32 => I32: |b: &[u8]| Some(i32::from_le_bytes(b.try_into().ok()?)),
    i64 => I64: |b: &[u8]| Some(i64::from_le_bytes(b.try_into().ok()?)),
    f32 => F32: |b: &[u8]| {
        let v = f32::from_le_bytes(b.try_into().ok()?);
        v.is_finite().then_some(v)
    },
    f64 => F64: |b: &[u8]| {
        let v = f64::from_le_bytes(b.try_into().ok()?);
        v.is_finite().then_some(v)
    },
    bool => Bool: |b: &[u8]| match b { [0] => Some(false), [1] => Some(true), _ => None },
    ObjectId => ObjectId: |b: &[u8]| Some(ObjectId(b.try_into().ok()?)),
    Pos => Pos: |b: &[u8]| Pos::from_root_row(
        <[i64; 3]>::decode(b.get(..24)?)?,
        <[f64; 3]>::decode(b.get(24..)?)?,
    ).ok(),
    MemberKey => MemberKey: |b: &[u8]| Some(MemberKey(b.try_into().ok()?)),
    Hash => Hash: |b: &[u8]| Some(Hash(b.try_into().ok()?)),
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
}

#[doc(hidden)]
pub fn decode_field<F: Field>(bytes: &[u8], offset: usize) -> Option<F> {
    let len = (F::KIND.size() as usize).checked_mul(F::COUNT as usize)?;
    F::decode(bytes.get(offset..)?.get(..len)?)
}

/// A component type.
pub trait Component: Copy + 'static {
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
/// marked a colour.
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
/// ```
#[macro_export]
macro_rules! component {
    ($(#[$m:meta])* $vis:vis struct $name:ident { $($(#[$fm:meta])* $f:ident : $t:ty),* $(,)? }) => {
        $(#[$m])*
        #[repr(C)]
        #[derive(Clone, Copy, Debug, PartialEq)]
        $vis struct $name { $($(#[$fm])* pub $f: $t),* }

        impl $crate::component::Component for $name {
            fn decode_row(bytes: &[u8]) -> Option<Self> {
                Some(Self {
                    $($f: $crate::component::decode_field::<$t>(
                        bytes, ::core::mem::offset_of!($name, $f),
                    )?,)*
                })
            }
            const NAME: &'static str = stringify!($name);
            const FIELDS: &'static [$crate::component::FieldDesc] = &[
                $($crate::component::FieldDesc {
                    name: stringify!($f),
                    kind: <$t as $crate::component::Field>::KIND,
                    count: <$t as $crate::component::Field>::COUNT,
                    offset: ::core::mem::offset_of!($name, $f) as u32,
                    color: <$t as $crate::component::Field>::COLOR,
                }),*
            ];
        }
    };
}

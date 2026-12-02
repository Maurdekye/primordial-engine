//! Pinned cycle breaks (logic.md 3.5; the user's rule of 2026-11-29: where a cycle of script reads breaks is
//! "determinsitic and controllable by the player"; design ruled by @coordinator-opus on 2026-12-01, after
//! @fable-reviewer).
//!
//! A row names one read: a script asset's system (by name) reading a component, or one field of it (by name). While
//! the row says [`PinRow::Cut`], the order cuts a cycle through that read there, so the system reads it one step late,
//! and the default rule (oldest first) breaks whatever cycle is left. A row that names no read on a cycle does nothing
//! until one forms. [`PinRow::Kept`] is the third state beside "no row": the world keeps the read this step where the
//! script's own `prev` would read it as last step's, the way a field mode's object row overrides its component-wide
//! row. A field row selects the writers of its field in the reader's cycle (logic.md 3.5).
//!
//! The table is world state, set by `SetCycleBreak` edits through the log like any edit: no machine and no player holds
//! authority over it, and every replica orders the same frame the same way. Rows are keyed by the script's asset, so a
//! new version keeps them, and a version's activation moves a row on one of its own components to the new component of
//! the same name ([`crate::World`]'s re-key); a renamed system, component or field no longer matches its row.

use std::collections::BTreeMap;

use pe_sim::ComponentId;

use crate::script::AssetId;

/// At most this many rows in a world: a `SetCycleBreak` that would add one more is refused, the same on every machine.
pub const MAX_PINS: usize = 256;
/// A system name's length in bytes, 1 to this.
pub const MAX_SYSTEM_NAME: usize = 64;
/// A field name's length in bytes, 1 to this.
pub const MAX_FIELD_NAME: usize = 64;

/// The byte between a row's system name and its field name in the key: never in UTF-8, so the split is unambiguous.
const FIELD_MARK: u8 = 0xFF;

/// One read, a row's key. Rows are stored and hashed in the order of their encoded bytes ([`PinKey::bytes`],
/// world-model.md 6.6), which isn't the order they apply in (logic.md 3.5): the order code sorts them for that.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PinKey {
    pub script: AssetId,
    pub component: ComponentId,
    pub system: String,
    /// One field of the component, by name; `None`: every field the reader reads.
    pub field: Option<String>,
}

impl PinKey {
    /// The key's bytes: `asset (32) ‖ component u128 BE ‖ system name`, then `0xFF ‖ field name` for a field row, so
    /// a row without a field has the bytes it had before field rows existed.
    pub fn bytes(&self) -> Vec<u8> {
        let mut key = self.script.to_vec();
        key.extend_from_slice(&self.component.0.to_be_bytes());
        key.extend_from_slice(self.system.as_bytes());
        if let Some(f) = &self.field {
            key.push(FIELD_MARK);
            key.extend_from_slice(f.as_bytes());
        }
        key
    }
}

impl PartialOrd for PinKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// By the encoded bytes, so the table's iteration order is the order its entries hash in.
impl Ord for PinKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.bytes().cmp(&other.bytes())
    }
}

/// A row's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinRow {
    /// Cut a cycle through this read here.
    Cut,
    /// Keep this read this step where the script's own `prev` would read it as last step's; the default rule may still
    /// cut it on a cycle.
    Kept,
}

/// The table: every row, in key order.
pub type Pins = BTreeMap<PinKey, PinRow>;

/// Whether `name` can be a row's system name: 1 to [`MAX_SYSTEM_NAME`] bytes.
pub fn valid_system(name: &str) -> bool {
    (1..=MAX_SYSTEM_NAME).contains(&name.len())
}

/// Whether `name` can be a row's field name: 1 to [`MAX_FIELD_NAME`] bytes.
pub fn valid_field(name: &str) -> bool {
    (1..=MAX_FIELD_NAME).contains(&name.len())
}

/// The table's entries (world-model.md 6.6): key [`PinKey::bytes`], value one byte, 1 for [`PinRow::Cut`] and 0 for
/// [`PinRow::Kept`], in the keys' byte order.
pub fn entries(pins: &Pins) -> Vec<(Vec<u8>, Vec<u8>)> {
    pins.iter().map(|(k, r)| (k.bytes(), vec![u8::from(*r == PinRow::Cut)])).collect()
}

/// The table from its entries, or `None` for any entry [`entries`] wouldn't write, or more than [`MAX_PINS`].
pub fn from_entries(entries: &[(&[u8], &[u8])]) -> Option<Pins> {
    if entries.len() > MAX_PINS {
        return None;
    }
    let mut pins = Pins::new();
    for (k, v) in entries {
        if k.len() < 48 {
            return None;
        }
        let script: AssetId = k[..32].try_into().ok()?;
        let component = ComponentId(u128::from_be_bytes(k[32..48].try_into().ok()?));
        let rest = &k[48..];
        let (system, field) = match rest.iter().position(|&b| b == FIELD_MARK) {
            None => (rest, None),
            Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        };
        let system = String::from_utf8(system.to_vec()).ok()?;
        let field = match field {
            None => None,
            Some(f) => Some(String::from_utf8(f.to_vec()).ok().filter(|f| valid_field(f))?),
        };
        let row = match v {
            [1] => PinRow::Cut,
            [0] => PinRow::Kept,
            _ => return None,
        };
        if !valid_system(&system) || pins.insert(PinKey { script, component, system, field }, row).is_some() {
            return None;
        }
    }
    Some(pins)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(script: u8, component: u128, system: &str) -> PinKey {
        PinKey { script: [script; 32], component: ComponentId(component), system: system.into(), field: None }
    }

    #[test]
    fn the_table_round_trips_in_key_order() {
        let mut pins = Pins::new();
        pins.insert(key(2, 8, "walk"), PinRow::Cut);
        pins.insert(key(1, 1025, "a"), PinRow::Kept);
        pins.insert(key(1, 8, "zz"), PinRow::Cut);
        pins.insert(key(1, 8, "z"), PinRow::Cut);
        let e = entries(&pins);
        let mut sorted = e.clone();
        sorted.sort();
        assert_eq!(e, sorted, "the map's order is the bytes' order");
        let borrowed: Vec<(&[u8], &[u8])> = e.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        assert_eq!(from_entries(&borrowed), Some(pins));
    }

    #[test]
    fn a_malformed_entry_is_refused() {
        let ok = entries(&Pins::from([(key(1, 8, "walk"), PinRow::Cut)])).remove(0);
        let bad = |k: &[u8], v: &[u8]| from_entries(&[(k, v)]).is_none();
        assert!(!bad(&ok.0, &ok.1));
        assert!(bad(&ok.0, &[2]), "a value is 0 or 1");
        assert!(bad(&ok.0[..48], &ok.1), "a name has a byte at least");
        assert!(bad(&[ok.0[..48].to_vec(), vec![b'x'; MAX_SYSTEM_NAME + 1]].concat(), &ok.1), "a name fits");
        assert!(bad(&[ok.0[..48].to_vec(), vec![0xff]].concat(), &ok.1), "a name is UTF-8");
        let many: Vec<(Vec<u8>, Vec<u8>)> =
            entries(&(0..=MAX_PINS as u128).map(|c| (key(1, c, "s"), PinRow::Cut)).collect());
        let many: Vec<(&[u8], &[u8])> = many.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        assert_eq!(from_entries(&many), None, "past the cap");
    }

    fn field_key(script: u8, component: u128, system: &str, field: &str) -> PinKey {
        PinKey { field: Some(field.into()), ..key(script, component, system) }
    }

    /// Field rows keep the table in its bytes' order (world-model.md 6.6), the prefix case included: system "a" with a
    /// field sorts after system "ab" by bytes, though before it by fields. A field-less row keeps its old bytes.
    #[test]
    fn field_rows_keep_the_bytes_order_and_round_trip() {
        let mut pins = Pins::new();
        pins.insert(key(1, 8, "ab"), PinRow::Cut);
        pins.insert(field_key(1, 8, "a", "hp"), PinRow::Kept);
        pins.insert(key(1, 8, "a"), PinRow::Cut);
        pins.insert(field_key(1, 8, "a", "max"), PinRow::Cut);
        let e = entries(&pins);
        let mut sorted = e.clone();
        sorted.sort();
        assert_eq!(e, sorted, "the map's order is the bytes' order");
        let systems: Vec<String> =
            pins.keys().map(|k| format!("{}{}", k.system, k.field.as_deref().unwrap_or(""))).collect();
        assert_eq!(systems, ["a", "ab", "ahp", "amax"]);
        let borrowed: Vec<(&[u8], &[u8])> = e.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        assert_eq!(from_entries(&borrowed), Some(pins));
        let old = [[1u8; 32].to_vec(), 8u128.to_be_bytes().to_vec(), b"ab".to_vec()].concat();
        assert_eq!(key(1, 8, "ab").bytes(), old, "a field-less row's bytes are as before field rows");
    }

    #[test]
    fn a_malformed_field_is_refused() {
        let ok = entries(&Pins::from([(field_key(1, 8, "walk", "hp"), PinRow::Cut)])).remove(0);
        let bad = |k: &[u8]| from_entries(&[(k, &ok.1[..])]).is_none();
        assert!(!bad(&ok.0));
        let at = ok.0.len() - 2;
        assert!(bad(&ok.0[..at]), "a mark with no field after it");
        assert!(bad(&[ok.0[..at].to_vec(), vec![b'x'; MAX_FIELD_NAME + 1]].concat()), "a field fits");
        assert!(bad(&[ok.0[..at].to_vec(), vec![0xC3]].concat()), "a field is UTF-8");
        assert!(bad(&[ok.0[..48].to_vec(), vec![0xFF], b"hp".to_vec()].concat()), "a system has a byte at least");
    }
}

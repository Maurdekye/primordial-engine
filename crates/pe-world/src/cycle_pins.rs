//! Pinned cycle breaks (logic.md 3.5; the user's rule of 2026-11-29: where a cycle of script reads breaks is
//! "determinsitic and controllable by the player"; design ruled by @coordinator-opus on 2026-12-01, after
//! @fable-reviewer).
//!
//! A row names one read: a script asset's system (by name) reading a component. While the row says [`PinRow::Cut`],
//! the order cuts a cycle through that read there, so the system reads the component one step late, and the default
//! rule (oldest first) breaks whatever cycle is left. A row that names no read on a cycle does nothing until one forms.
//! [`PinRow::Kept`] is the third state beside "no row": the world keeps the read even where a script's own `prev` would
//! cut it (manifest v3, later), the way a field mode's object row overrides its component-wide row.
//!
//! The table is world state, set by `SetCycleBreak` edits through the log like any edit: no machine and no player holds
//! authority over it, and every replica orders the same frame the same way. Rows are keyed by the script's asset, so a
//! new version keeps them; a renamed system no longer matches its row.

use std::collections::BTreeMap;

use pe_sim::ComponentId;

use crate::script::AssetId;

/// At most this many rows in a world: a `SetCycleBreak` that would add one more is refused, the same on every machine.
pub const MAX_PINS: usize = 256;
/// A system name's length in bytes, 1 to this.
pub const MAX_SYSTEM_NAME: usize = 64;

/// One read, a row's key: in key order (asset, component, name), which is the order pins apply in.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PinKey {
    pub script: AssetId,
    pub component: ComponentId,
    pub system: String,
}

/// A row's value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinRow {
    /// Cut a cycle through this read here.
    Cut,
    /// Never cut this read by a pin of the script's own (`prev`, manifest v3); the default rule still may.
    Kept,
}

/// The table: every row, in key order.
pub type Pins = BTreeMap<PinKey, PinRow>;

/// Whether `name` can be a row's system name: 1 to [`MAX_SYSTEM_NAME`] bytes.
pub fn valid_system(name: &str) -> bool {
    (1..=MAX_SYSTEM_NAME).contains(&name.len())
}

/// The table's entries (world-model.md 6.6): key `asset (32) ‖ component u128 BE ‖ name bytes`, value one byte, 1 for
/// [`PinRow::Cut`] and 0 for [`PinRow::Kept`]. The fixed-width prefix makes the bytes' order the keys' order.
pub fn entries(pins: &Pins) -> Vec<(Vec<u8>, Vec<u8>)> {
    pins.iter()
        .map(|(k, r)| {
            let mut key = k.script.to_vec();
            key.extend_from_slice(&k.component.0.to_be_bytes());
            key.extend_from_slice(k.system.as_bytes());
            (key, vec![u8::from(*r == PinRow::Cut)])
        })
        .collect()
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
        let system = String::from_utf8(k[48..].to_vec()).ok()?;
        let row = match v {
            [1] => PinRow::Cut,
            [0] => PinRow::Kept,
            _ => return None,
        };
        if !valid_system(&system) || pins.insert(PinKey { script, component, system }, row).is_some() {
            return None;
        }
    }
    Some(pins)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(script: u8, component: u128, system: &str) -> PinKey {
        PinKey { script: [script; 32], component: ComponentId(component), system: system.into() }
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
}

//! The id-free digest's diagnostic view, for showing where two worlds differ: L4's graft check compares a world after a
//! group's write-back with a full replay's this way.
//!
//! It reads L1's encoding (`box3d_rust::id_free`, the one [`PhysicsWorld::physics_hash`] hashes), so the view and the
//! hash can't name different fields. Each part is one record: its key as readable text (class letter and the record's
//! keys in hex), its bytes after the key in hex. A group's membership is a part of its own.

use box3d_rust::id_free::record_key_len;

use crate::world::PhysicsWorld;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A record's part: its key as text (unique across the world) and its value.
fn part(group: Option<u128>, record: &[u8]) -> (Vec<u8>, String) {
    let class = record.first().copied().unwrap_or(0);
    let n = record_key_len(class).min(record.len());
    let letter = match class {
        1 => 'b',
        2 => 's',
        3 => 'c',
        4 => 'j',
        5 => 'i',
        6 => 'w',
        _ => '?',
    };
    // An island's and the world's records have no keys of their own: an island's is its group's.
    let key = match (class, group) {
        (5, Some(g)) => format!("{letter}{g:032x}"),
        _ => format!("{letter}{}", hex(&record[1..n])),
    };
    (key.into_bytes(), hex(&record[n..]))
}

impl PhysicsWorld {
    /// The id-free encoding's parts, sorted by key: every record keyed by object ids, joint keys and a shape's place on
    /// its body, never by Box3D's pool ids or array slots, plus each group's members (`m` and its key). A world that
    /// can't be encoded gives one part naming why.
    pub fn id_free_parts(&self) -> Vec<(Vec<u8>, String)> {
        let e = match self.id_free_encoding(&[]) {
            Ok(e) => e,
            Err(err) => return vec![(b"!".to_vec(), format!("{err:?}"))],
        };
        let mut parts: Vec<(Vec<u8>, String)> = Vec::new();
        for g in &e.groups {
            let key = g.members[0];
            parts.push((
                format!("m{key:032x}").into_bytes(),
                g.members.iter().map(|m| format!("{m:032x}")).collect::<Vec<_>>().join(","),
            ));
            parts.extend(g.records.iter().map(|r| part(Some(key), r)));
        }
        parts.extend(e.statics.iter().flat_map(|s| &s.records).chain(&e.shared).map(|r| part(None, r)));
        parts.sort();
        parts
    }

    /// The first 8 bytes of [`Self::physics_hash`] (0 if the world can't be encoded), for logs.
    pub fn id_free_digest(&self) -> u64 {
        self.physics_hash().map_or(0, |h| u64::from_le_bytes(h[..8].try_into().expect("8 bytes")))
    }
}

/// The keys at which two worlds' [`PhysicsWorld::id_free_parts`] differ (missing on either side, or another value),
/// at most `limit` of them, as text.
pub fn id_free_differences(a: &[(Vec<u8>, String)], b: &[(Vec<u8>, String)], limit: usize) -> Vec<String> {
    let am: std::collections::BTreeMap<&[u8], &str> = a.iter().map(|(k, v)| (k.as_slice(), v.as_str())).collect();
    let bm: std::collections::BTreeMap<&[u8], &str> = b.iter().map(|(k, v)| (k.as_slice(), v.as_str())).collect();
    let mut out = Vec::new();
    for k in am.keys().chain(bm.keys()).collect::<std::collections::BTreeSet<_>>() {
        if am.get(k) != bm.get(k) {
            out.push(String::from_utf8_lossy(k).into_owned());
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

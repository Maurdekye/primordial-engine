//! Per-player modes a schema declares (logic.md 7.4): `#[decoupled]` and `#[desynchronized]` in pe-sdk's
//! `component!` reach the manifest's mode section, and pe-logic reads them back. A schema without any writes the
//! manifest it wrote before, and the mode is not in the component's id.

use pe_core::Hash;
use pe_logic::manifest::{self, DeclaredMode};
use pe_sdk::component::info;
use pe_sim::ComponentId;

pe_sdk::component! {
    /// A vote: each player's readiness, a hue each keeps to themselves, and a shared count.
    pub struct Vote {
        #[desynchronized]
        hue: f32,
        count: u32,
        /// Whether this player is in.
        #[decoupled(any)]
        ready: bool,
        // The manifest refuses padding, so the bytes after the bool are fields too.
        seat: u8,
        round: u16,
    }
}

mod plain {
    pe_sdk::component! {
        /// The same component with no modes.
        pub struct Vote { hue: f32, count: u32, ready: bool, seat: u8, round: u16 }
    }
}

pe_sdk::component! {
    /// Another component, its first field decoupled with the default selector.
    pub struct Dial { #[decoupled] turn: f32 }
}

const BATCH: (u32, u32) = (1 << 16, 1 << 12);

fn bytes(components: &[pe_sdk::component::ComponentInfo]) -> Vec<u8> {
    let mut buf = vec![0u8; 4096];
    let n = pe_sdk::manifest::encode(&mut buf, 1, BATCH, &[], components, &[]).expect("it fits");
    buf.truncate(n);
    buf
}

#[test]
fn declared_modes_reach_the_manifest_and_stay_out_of_the_id() {
    let m = manifest::decode(&bytes(&[info::<Vote>(), info::<Dial>()])).expect("the manifest");
    let d = |component, field, mode, selector| DeclaredMode { component, field, mode, selector };
    assert_eq!(m.modes, vec![d(0, 0, 2, 0), d(0, 2, 1, 1), d(1, 0, 1, 0)]);
    // Without modes the section is absent, and the rest of the manifest is the same bytes.
    let plain = bytes(&[info::<plain::Vote>()]);
    assert!(manifest::decode(&plain).expect("the manifest").modes.is_empty());
    let with = bytes(&[info::<Vote>()]);
    assert_eq!(with.len(), plain.len() + 4 + 2 * 10);
    assert_eq!(&with[..plain.len()], &plain[..]);
    // The descriptions, and so the ids, don't see a mode (@shader-reviewer).
    let a = manifest::decode(&with).expect("the manifest");
    let b = manifest::decode(&plain).expect("the manifest");
    let desc = |m: &manifest::Manifest| pe_logic::run::component_desc(&m.components[0], ComponentId(1 << 40)).unwrap();
    let v = Hash([7; 32]);
    let id = |d: &pe_sim::ComponentDesc| pe_world::script_component_id(&v, "Vote", d.fields().to_vec());
    assert_eq!(id(&desc(&a)), id(&desc(&b)));
}

#[test]
fn a_mode_section_out_of_order_or_out_of_range_is_refused() {
    let good = bytes(&[info::<Vote>()]);
    let at = good.len() - 2 * 10;
    let refused = |patch: &dyn Fn(&mut Vec<u8>)| {
        let mut b = good.clone();
        patch(&mut b);
        manifest::decode(&b).is_err()
    };
    assert!(refused(&|b| b[at + 4..at + 8].copy_from_slice(&9u32.to_le_bytes())), "field 9 of 5");
    assert!(refused(&|b| b[at..at + 4].copy_from_slice(&1u32.to_le_bytes())), "component 1 of 1");
    assert!(refused(&|b| b[at + 14..at + 18].copy_from_slice(&0u32.to_le_bytes())), "field 0 twice");
    assert!(refused(&|b| b[at + 19] = 7), "a named member");
    assert!(refused(&|b| b[at + 9] = 3), "desynchronized with a selector");
    assert!(refused(&|b| b.extend_from_slice(&[0; 4])), "trailing bytes");
    // More than pe-world's `Register` decodes (@world-model's L1): the count alone is refused, with its reason.
    let mut b = good.clone();
    b[at - 4..at].copy_from_slice(&65u32.to_le_bytes());
    let e = manifest::decode(&b).expect_err("65 modes");
    assert!(e.to_string().contains("65 per-player modes, more than 64"), "{e}");
}

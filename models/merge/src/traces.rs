//! Traces for merge engine v1 (plan 4.1 rule 2): model inputs with the model's merge result, one per line, which
//! pe-diverge's merge v1 must reproduce exactly on the same toy world (its tests include [`crate::world`] by path).
//!
//! A line is `<input> | <expected>`, every field `name=value`, separated by spaces:
//! - input: `eo=` main's final entries `stamp.author.seq.op.V|L` (`;`-separated), `eo2=` and `et=` entries
//!   `stamp.author.seq.op`, `w=` the witnessed ids `author.seq`, `c=` the contact frame or `-`, `t=` the tie bits;
//! - expected: `adm=` the ids applied in `W`, `ret=` every returning entry `author.seq:code` (`M<outcome>`,
//!   `R<reason>`, `A` after the merge point), `pb=` the put-backs `author.seq@frame`, `ov=` the overridden ids,
//!   then `s1=` and `sa=`, the states at `F_M` and `A`: [`fnv`] of their `Debug` form, spaces removed, in hex.
//!
//! Ops are written in `Debug` form with spaces removed, e.g. `WriteIf(P,1,0)`.

use std::collections::BTreeMap;

use crate::enumerate::{Profile, for_each};
use crate::merge::{Entry, Id, Input, Merged, Mutation, Returning, Verdict, merge};

fn squeeze(s: String) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// 64-bit FNV-1a, to keep the states short in the file.
pub fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3))
}

fn state(w: &impl std::fmt::Debug) -> String {
    format!("{:016x}", fnv(&squeeze(format!("{w:?}"))))
}

fn entry(e: &Entry) -> String {
    format!("{}.{}.{}.{}", e.stamp, e.author, e.seq, squeeze(format!("{:?}", e.op)))
}

fn id((a, s): &Id) -> String {
    format!("{a}.{s}")
}

fn list<T>(items: impl IntoIterator<Item = T>, f: impl Fn(T) -> String) -> String {
    let v: Vec<String> = items.into_iter().map(f).collect();
    if v.is_empty() { "-".into() } else { v.join(";") }
}

/// An input's line.
pub fn input_line(i: &Input) -> String {
    format!(
        "eo={} eo2={} et={} w={} c={} t={} r={}",
        list(&i.e_o, |(e, v)| format!("{}.{}", entry(e), if *v == Verdict::Valid { "V" } else { "L" })),
        list(&i.e_o2, entry),
        list(&i.e_t, entry),
        list(&i.witnessed, id),
        i.contact.map_or("-".to_string(), |c| c.to_string()),
        i.tie,
        list(&i.reissues, |(r, o)| format!("{}>{}", id(r), id(o))),
    ) + &i.landing.as_ref().map_or(String::new(), |l| format!(" l={}:{}", l.frame, squeeze(format!("{:?}", l.edits))))
}

/// A returning entry's code.
pub fn code(r: &Returning) -> String {
    match r {
        Returning::MergedIn(o) => format!("M{}", squeeze(format!("{o:?}"))),
        Returning::Refused(reason) => format!("R{}", squeeze(format!("{reason:?}"))),
        Returning::Reissued(r) => format!("I{}", id(r)),
        Returning::Dropped => "D".into(),
        Returning::AfterMergePoint => "A".into(),
    }
}

/// A result's line.
pub fn expected_line(m: &Merged) -> String {
    format!(
        "adm={} ret={} pb={} ov={} s1={} sa={}",
        list(&m.adm, id),
        list(&m.returning, |(k, r)| format!("{}:{}", id(k), code(r))),
        list(&m.put_backs, |p| format!("{}@{}", id(&p.entry), p.frame)),
        list(&m.overridden, id),
        state(&m.s1),
        state(m.line.last().expect("the merged line")),
    )
}

/// The traces: every `stride`-th input of tier 1, and of the chains profile every input with a put-back at a
/// stride of its own, plus a stride of the rest. `AfterMergePoint` is outside the profiles (their stamps stay below
/// `F_M`); merge v1's unit tests cover it. Returns the lines and a count of each returning code's kind, so a sample
/// that misses a kind shows it.
pub fn sample(tier1_stride: usize, chains_stride: usize) -> (Vec<String>, BTreeMap<String, u64>) {
    let mut lines = Vec::new();
    let mut kinds: BTreeMap<String, u64> = BTreeMap::new();
    let mut take = |i: &Input, lines: &mut Vec<String>| {
        let m = merge(i, Mutation::None);
        for r in m.returning.values() {
            *kinds.entry(code(r).chars().take(1).collect()).or_default() += 1;
        }
        if !m.overridden.is_empty() {
            *kinds.entry("overridden".into()).or_default() += 1;
        }
        if !m.put_backs.is_empty() {
            *kinds.entry("put-back".into()).or_default() += 1;
        }
        if m.put_backs.len() > 1 {
            *kinds.entry("put-backs".into()).or_default() += 1;
        }
        lines.push(format!("{} | {}", input_line(i), expected_line(&m)));
    };
    for_each(&Profile::tier1(), 0, tier1_stride, |i| take(i, &mut lines));
    let (mut n2, mut n) = (0usize, 0usize);
    for_each(&Profile::chains(), 0, 1, |i| {
        let m = merge(i, Mutation::None);
        if !m.put_backs.is_empty() {
            n2 += 1;
            if n2 % chains_stride == 0 {
                take(i, &mut lines);
            }
        } else {
            n += 1;
            if n % (chains_stride * 20) == 0 {
                take(i, &mut lines);
            }
        }
    });
    (lines, kinds)
}

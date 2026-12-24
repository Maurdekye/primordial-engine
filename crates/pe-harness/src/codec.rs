//! The key-value world's wire format: author u32, frame u64, op count u16, then each op as a tag and its fields. An
//! entry's payload carries it ([`crate::kvrep::payload`]).

use crate::kv::Op;
use crate::net::NodeId;
use crate::trace::Frame;

fn encode_op(op: &Op) -> Vec<u8> {
    let mut b = Vec::new();
    match *op {
        Op::Create { obj } => {
            b.push(1);
            b.extend(obj.to_le_bytes());
        }
        Op::Delete { obj } => {
            b.push(2);
            b.extend(obj.to_le_bytes());
        }
        Op::Set { obj, field, value } => {
            b.push(3);
            b.extend(obj.to_le_bytes());
            b.extend(field.to_le_bytes());
            b.extend(value.to_le_bytes());
        }
        Op::Add { obj, field, delta } => {
            b.push(4);
            b.extend(obj.to_le_bytes());
            b.extend(field.to_le_bytes());
            b.extend(delta.to_le_bytes());
        }
        Op::DefineRole { role, perms } => b.extend([5, role, perms]),
        Op::SetRole { member, role } => {
            b.push(6);
            b.extend(member.to_le_bytes());
            b.push(role);
        }
    }
    b
}

pub fn encode(author: NodeId, frame: Frame, ops: &[Op]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(author.to_le_bytes());
    b.extend(frame.to_le_bytes());
    b.extend((ops.len() as u16).to_le_bytes());
    for op in ops {
        b.extend(encode_op(op));
    }
    b
}

struct Rd<'a>(&'a [u8]);

impl Rd<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (h, t) = self.0.split_at_checked(N)?;
        self.0 = t;
        h.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        self.take::<1>().map(|b| b[0])
    }
}

pub fn decode(bytes: &[u8]) -> Option<(NodeId, Frame, Vec<Op>)> {
    let mut r = Rd(bytes);
    let author = u32::from_le_bytes(r.take()?);
    let frame = u64::from_le_bytes(r.take()?);
    let n = u16::from_le_bytes(r.take()?);
    let mut ops = Vec::with_capacity(usize::from(n).min(64));
    for _ in 0..n {
        let op = match r.u8()? {
            1 => Op::Create { obj: u128::from_le_bytes(r.take()?) },
            2 => Op::Delete { obj: u128::from_le_bytes(r.take()?) },
            3 => Op::Set {
                obj: u128::from_le_bytes(r.take()?),
                field: u16::from_le_bytes(r.take()?),
                value: i64::from_le_bytes(r.take()?),
            },
            4 => Op::Add {
                obj: u128::from_le_bytes(r.take()?),
                field: u16::from_le_bytes(r.take()?),
                delta: i64::from_le_bytes(r.take()?),
            },
            5 => Op::DefineRole { role: r.u8()?, perms: r.u8()? },
            6 => Op::SetRole { member: u32::from_le_bytes(r.take()?), role: r.u8()? },
            _ => return None,
        };
        ops.push(op);
    }
    r.0.is_empty().then_some((author, frame, ops))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_round_trips_and_rejects_junk() {
        let ops = vec![
            Op::Create { obj: 5 },
            Op::Set { obj: 5, field: 2, value: -9 },
            Op::Add { obj: 5, field: 2, delta: 3 },
            Op::DefineRole { role: 1, perms: 0 },
            Op::SetRole { member: 3, role: 1 },
            Op::Delete { obj: 5 },
        ];
        let b = encode(7, 42, &ops);
        assert_eq!(decode(&b), Some((7, 42, ops)));
        assert_eq!(decode(&b[..b.len() - 1]), None);
        let mut long = b.clone();
        long.push(0);
        assert_eq!(decode(&long), None);
        assert_eq!(decode(&[0xFF; 3]), None);
        let mut bad_tag = encode(1, 1, &[Op::Create { obj: 1 }]);
        bad_tag[14] = 99;
        assert_eq!(decode(&bad_tag), None);
    }
}

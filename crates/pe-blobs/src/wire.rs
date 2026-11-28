//! The Bulk lane's messages (blobs.md). Every message is a format byte, a kind byte and its body, with
//! exactly one encoding: a count is implied by the length, and any byte left over is a fault.

use bytes::{BufMut, Bytes, BytesMut};
use pe_world::BlobRef;

/// The format byte every message starts with.
pub const FORMAT: u8 = 1;
/// One reference on the wire: its hash and its length (little-endian).
pub const REF_BYTES: usize = 40;
/// The header of a [`Msg::Have`]: format, kind and the reference.
pub const HAVE_HEADER: usize = 2 + REF_BYTES;

const WANT: u8 = 1;
const HAVE: u8 = 2;
const LACK: u8 = 3;

/// One Bulk message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Msg {
    /// "Send me these": at most `Params::max_want` references, none twice.
    Want(Vec<BlobRef>),
    /// One blob's bytes, for a reference the receiver asked for.
    Have { r: BlobRef, bytes: Bytes },
    /// "I won't send these now". `busy` means this member holds them but its budget for the asker is spent, so
    /// asking again later may work; otherwise it doesn't hold them, or its world doesn't name them.
    Lack { busy: bool, refs: Vec<BlobRef> },
}

/// Why a message could not be read: the sender's fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    Format,
    Kind,
    Length,
    /// A reference is `BlobRef::NONE`, or a list names one twice.
    BadRef,
}

/// A `Have` straight from the blob's bytes, copying them once (into the message), as serving needs.
pub fn encode_have(r: &BlobRef, bytes: &[u8]) -> Bytes {
    let mut b = BytesMut::with_capacity(HAVE_HEADER + bytes.len());
    b.put_u8(FORMAT);
    b.put_u8(HAVE);
    put_ref(&mut b, r);
    b.put_slice(bytes);
    b.freeze()
}

impl Msg {
    pub fn encode(&self) -> Bytes {
        let mut b = BytesMut::new();
        b.put_u8(FORMAT);
        match self {
            Msg::Want(refs) => {
                b.put_u8(WANT);
                refs.iter().for_each(|r| put_ref(&mut b, r));
            }
            Msg::Have { r, bytes } => return encode_have(r, bytes),
            Msg::Lack { busy, refs } => {
                b.put_u8(LACK);
                b.put_u8(u8::from(*busy));
                refs.iter().for_each(|r| put_ref(&mut b, r));
            }
        }
        b.freeze()
    }

    /// Reads one message. A `Have`'s bytes are a slice of `bytes`, not a copy.
    pub fn decode(bytes: &Bytes) -> Result<Msg, WireError> {
        match bytes.first() {
            Some(&FORMAT) => {}
            _ => return Err(WireError::Format),
        }
        match bytes.get(1) {
            Some(&WANT) => Ok(Msg::Want(refs(&bytes[2..])?)),
            Some(&HAVE) => {
                let r = get_ref(bytes.get(2..HAVE_HEADER).ok_or(WireError::Length)?);
                if r.is_none() {
                    return Err(WireError::BadRef);
                }
                let body = bytes.slice(HAVE_HEADER..);
                if body.len() as u64 != r.len {
                    return Err(WireError::Length);
                }
                Ok(Msg::Have { r, bytes: body })
            }
            Some(&LACK) => {
                let busy = match bytes.get(2) {
                    Some(0) => false,
                    Some(1) => true,
                    _ => return Err(WireError::Length),
                };
                Ok(Msg::Lack { busy, refs: refs(&bytes[3..])? })
            }
            _ => Err(WireError::Kind),
        }
    }
}

fn put_ref(b: &mut BytesMut, r: &BlobRef) {
    b.put_slice(&r.hash);
    b.put_u64_le(r.len);
}

fn get_ref(b: &[u8]) -> BlobRef {
    BlobRef { hash: b[..32].try_into().expect("40 bytes"), len: u64::from_le_bytes(b[32..40].try_into().expect("40")) }
}

/// A list of at least one reference, none `NONE` and none twice.
fn refs(b: &[u8]) -> Result<Vec<BlobRef>, WireError> {
    if b.is_empty() || !b.len().is_multiple_of(REF_BYTES) {
        return Err(WireError::Length);
    }
    let out: Vec<BlobRef> = b.as_chunks::<REF_BYTES>().0.iter().map(|r| get_ref(r)).collect();
    let mut seen = std::collections::BTreeSet::new();
    if out.iter().any(|r| r.is_none() || !seen.insert(r.hash)) {
        return Err(WireError::BadRef);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &[u8]) -> BlobRef {
        BlobRef::of(s)
    }

    #[test]
    fn each_message_reads_back_as_written() {
        let blob = Bytes::from_static(b"a mesh to draw");
        for m in [
            Msg::Want(vec![r(b"a"), r(b"b")]),
            Msg::Have { r: r(&blob), bytes: blob.clone() },
            Msg::Lack { busy: true, refs: vec![r(b"c")] },
            Msg::Lack { busy: false, refs: vec![r(b"c"), r(b"d")] },
        ] {
            assert_eq!(Msg::decode(&m.encode()), Ok(m));
        }
    }

    #[test]
    fn a_message_has_one_encoding() {
        let want = Msg::Want(vec![r(b"a")]).encode();
        let mut extra = want.to_vec();
        extra.push(0);
        assert_eq!(Msg::decode(&Bytes::from(extra)), Err(WireError::Length));
        assert_eq!(Msg::decode(&want.slice(..want.len() - 1)), Err(WireError::Length));
        assert_eq!(Msg::decode(&Bytes::from_static(&[FORMAT, WANT])), Err(WireError::Length));
        assert_eq!(Msg::decode(&Bytes::from_static(&[2, WANT])), Err(WireError::Format));
        assert_eq!(Msg::decode(&Bytes::from_static(&[FORMAT, 9])), Err(WireError::Kind));
        let mut busy2 = Msg::Lack { busy: true, refs: vec![r(b"a")] }.encode().to_vec();
        busy2[2] = 2;
        assert_eq!(Msg::decode(&Bytes::from(busy2)), Err(WireError::Length));
        // A Have whose bytes are not its reference's length.
        let mut have = Msg::Have { r: r(b"abc"), bytes: Bytes::from_static(b"abc") }.encode().to_vec();
        have.push(b'd');
        assert_eq!(Msg::decode(&Bytes::from(have)), Err(WireError::Length));
    }

    #[test]
    fn a_list_names_each_blob_once_and_never_none() {
        assert_eq!(Msg::decode(&Msg::Want(vec![r(b"a"), r(b"a")]).encode()), Err(WireError::BadRef));
        assert_eq!(Msg::decode(&Msg::Want(vec![BlobRef::NONE]).encode()), Err(WireError::BadRef));
        let none = Msg::Have { r: BlobRef::NONE, bytes: Bytes::new() }.encode();
        assert_eq!(Msg::decode(&none), Err(WireError::BadRef));
    }
}

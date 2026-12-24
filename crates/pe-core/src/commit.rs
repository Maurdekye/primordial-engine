//! 256-bit commitments (world-model.md 6.1): BLAKE3, the only hash that may appear in a cut, a vote, a root or an
//! id. XXH64 ([`crate::hash`]) stays for non-commitment uses only.
//!
//! Every use is domain-separated: [`Hasher::new`] takes a context string (`"pe.object"`, `"pe.leaf"`, ...), which
//! is BLAKE3's key-derivation mode, so a hash made for one purpose can never equal one made for another. The spec's
//! notation `BLAKE3("pe.object" ‖ a ‖ b)` means `Hasher::new("pe.object")` fed `a` then `b`. Every field fed in is
//! fixed-length or length-prefixed by the caller, so the encoding is unambiguous.

use core::cell::RefCell;
use core::fmt;

use blake3::hazmat::{ContextKey, HasherExt, hash_derive_key_context};

/// A 256-bit BLAKE3 hash.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Hash(pub [u8; 32]);

impl Hash {
    pub const ZERO: Hash = Hash([0; 32]);

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The hash of `bytes` under the context `context`.
    pub fn of(context: &str, bytes: &[u8]) -> Hash {
        let mut h = Hasher::new(context);
        h.write(bytes);
        h.finish()
    }

    /// The hash of plain bytes with no context: only for content addressing (a blob's name, 3.4) and the origin
    /// entry, whose definitions are plain BLAKE3.
    pub fn plain(bytes: &[u8]) -> Hash {
        Hash(*blake3::hash(bytes).as_bytes())
    }
}

impl fmt::Debug for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in &self.0[..8] {
            write!(f, "{b:02x}")?;
        }
        write!(f, "…")
    }
}

impl fmt::Display for Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in &self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

/// A domain-separated streaming BLAKE3 hasher.
#[derive(Clone)]
pub struct Hasher(blake3::Hasher);

/// How many contexts' keys each thread keeps at once. Two that share a place take turns there, each derived anew.
const KEPT: usize = 256;

/// A context and its key.
type Kept = Option<(Box<str>, ContextKey)>;

thread_local! {
    /// The keys BLAKE3 derives from a context, each at a place its bytes give: a hash of its own that every use would
    /// otherwise begin with, as long as the small nodes of a tree themselves.
    static KEYS: RefCell<[Kept; KEPT]> = const { RefCell::new([const { None }; KEPT]) };
}

fn context_key(context: &str) -> ContextKey {
    let place = context.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(usize::from(b))) % KEPT;
    let kept = KEYS.try_with(|keys| {
        let kept = &mut keys.borrow_mut()[place];
        match kept {
            Some((of, key)) if **of == *context => *key,
            _ => kept.insert((context.into(), hash_derive_key_context(context))).1,
        }
    });
    // While a thread ends its keys may be gone already.
    kept.unwrap_or_else(|_| hash_derive_key_context(context))
}

impl Hasher {
    pub fn new(context: &str) -> Self {
        Hasher(blake3::Hasher::new_from_context_key(&context_key(context)))
    }

    pub fn write(&mut self, bytes: &[u8]) -> &mut Self {
        self.0.update(bytes);
        self
    }

    pub fn write_u8(&mut self, v: u8) -> &mut Self {
        self.write(&[v])
    }

    pub fn write_u16(&mut self, v: u16) -> &mut Self {
        self.write(&v.to_le_bytes())
    }

    pub fn write_u32(&mut self, v: u32) -> &mut Self {
        self.write(&v.to_le_bytes())
    }

    pub fn write_u64(&mut self, v: u64) -> &mut Self {
        self.write(&v.to_le_bytes())
    }

    pub fn write_u128(&mut self, v: u128) -> &mut Self {
        self.write(&v.to_le_bytes())
    }

    pub fn write_hash(&mut self, h: &Hash) -> &mut Self {
        self.write(&h.0)
    }

    /// Writes a length prefix (`u64` LE) and then the bytes, for variable-length fields.
    pub fn write_len_prefixed(&mut self, bytes: &[u8]) -> &mut Self {
        self.write_u64(bytes.len() as u64);
        self.write(bytes)
    }

    pub fn finish(&self) -> Hash {
        Hash(*self.0.finalize().as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contexts_separate() {
        assert_ne!(Hash::of("pe.a", b"x"), Hash::of("pe.b", b"x"));
        assert_ne!(Hash::of("pe.a", b"x"), Hash::plain(b"x"));
        let mut h = Hasher::new("pe.a");
        h.write(b"x");
        assert_eq!(h.finish(), Hash::of("pe.a", b"x"));
    }

    /// A hash is the one BLAKE3 gives with the context's key derived anew: random input of every length up to a few blocks, in
    /// one piece and in several, with more contexts in turn than there are places for. Red without a look at whose key it is.
    #[test]
    fn a_kept_key_is_the_context_s_own() {
        let mut x = 7u64;
        let mut next = move || {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            x >> 33
        };
        for round in 0..6_000 {
            let context = format!("pe.test.{}", next() % 800);
            let bytes: Vec<u8> = (0..round % 300).map(|_| next() as u8).collect();
            let own = Hash(*blake3::Hasher::new_derive_key(&context).update(&bytes).finalize().as_bytes());
            assert_eq!(Hash::of(&context, &bytes), own, "{context}, {} bytes", bytes.len());
            let (a, b) = bytes.split_at(next() as usize % (bytes.len() + 1));
            assert_eq!(Hasher::new(&context).write(a).write(b).finish(), own, "{context}, in two");
        }
    }

    #[test]
    fn plain_matches_reference_vector() {
        // BLAKE3 of the empty input, from the BLAKE3 test vectors.
        assert_eq!(Hash::plain(b"").to_string(), "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262");
    }

    /// A hash made while its thread ends is right too, whichever of the thread's values goes first. Red (the process ends)
    /// where the kept keys have to be there.
    #[test]
    fn a_hash_is_made_while_a_thread_ends() {
        struct AtTheEnd(RefCell<Option<std::sync::mpsc::Sender<Hash>>>);
        impl Drop for AtTheEnd {
            fn drop(&mut self) {
                let sender = self.0.take().expect("given at the start");
                sender.send(Hash::of("pe.test.end", b"x")).expect("somebody waits");
            }
        }
        thread_local! {
            static BEFORE: AtTheEnd = const { AtTheEnd(RefCell::new(None)) };
            static AFTER: AtTheEnd = const { AtTheEnd(RefCell::new(None)) };
        }
        let (sender, made) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            BEFORE.with(|b| *b.0.borrow_mut() = Some(sender.clone()));
            let own = Hash::of("pe.test.end", b"x");
            AFTER.with(|a| *a.0.borrow_mut() = Some(sender));
            own
        });
        let own = thread.join().expect("it ends well");
        assert_eq!(made.iter().collect::<Vec<_>>(), [own, own]);
    }
}

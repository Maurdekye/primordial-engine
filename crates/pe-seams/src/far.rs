//! (Regions: every player holds the whole domain) What somebody says of the places they are in to those who
//! aren't there.
//!
//! - **Where nobody is, time stands still.** Such a place changes only by signed edits, and everybody gets those: everybody's copy of it is right.
//!   Of the places somebody is in the others get an [`Answer`] now and then, and at once when they need one.
//! - **A copy is what follows from all answers and all edits, in the order of their frames.** So an answer counts as of its own frame, however late
//!   it comes, and the edits from that frame on are judged again on what it says, with all that they change. An edit's result never has a
//!   frame of its own.
//! - **One row for each thing.** That a thing doesn't lie in a place that an answer has whole says only that it isn't there. It is deleted if the
//!   answer has its tombstone.
//!
//! Whoever gives an answer decides nothing: they have the newer state, and that is all.

use crate::ids::{CellKey, Frame, Hash, MemberKey, ObjectId};

/// What an answer says of one place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceIs {
    /// All that lies in it comes along, also what is fixed or rests, and its tombstones. With this hash over it.
    Here(Hash),
    /// The same, but something of it is a guess at the giver's. It is newer than an old copy, and no more certain.
    Guess(Hash),
    /// As in the asker's copy as of the frame that they named: that one is right as of the answer's.
    Same,
}

/// Somebody's word on the places they are in, checked for who gave it and for its hashes, and for nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub from: MemberKey,
    /// All of it is the state at the start of this frame: with all before it, and without any edit stamped with it. The giver has everybody's
    /// edits from before it, or else calls it a guess.
    pub at: Frame,
    /// With this one all is in that has changed at the giver's from this frame up to `at`, 0 for all there is: the ones before it brought it, and it may
    /// bring nothing itself. `None` for places by themselves.
    pub since: Option<Frame>,
    /// Places, each by itself and not with what is smaller in it, in order: those that changed since the asker's last answer, or those they asked for.
    pub places: Vec<(CellKey, PlaceIs)>,
    /// Things that lie in none of `places` and come along all the same, in order:
    /// - what the giver stepped last and nobody steps now, wherever it lies: only they know where it stopped;
    /// - what an edit changed that went by something the giver stepped since the answer before: who holds an old copy of that comes to another
    ///   result, and nobody would ever put it right.
    pub also: Vec<ObjectId>,
    /// The things and tombstones of all of these, with their rows and what the physics has of them: the replica's own bytes
    /// ([`crate::presence::walking::Gave::bytes`]).
    pub bytes: Vec<u8>,
}

impl Answer {
    /// Whether it has the form that [`Self`] speaks of. Whatever doesn't is thrown away whole.
    pub fn is_well_formed(&self) -> bool {
        let places = self.places.windows(2).all(|w| w[0].0 < w[1].0);
        let brings = self.places.iter().any(|(_, is)| *is != PlaceIs::Same) || !self.also.is_empty();
        let on = self.since.is_none_or(|n| n < self.at);
        on && places && self.also.windows(2).all(|w| w[0] < w[1]) && brings != self.bytes.is_empty()
    }
}

/// Which of two states of `thing` as of the same frame counts, where both are as good: that of whoever has the lower one of these. Everybody comes to the same,
/// and nobody wins every time.
pub fn lot(who: &MemberKey, thing: ObjectId, at: Frame) -> [u8; 32] {
    let mut h = blake3::Hasher::new_derive_key("primordial-engine 2026-12-25 which of two equal states counts");
    h.update(&who.0).update(&thing.to_u128().to_le_bytes()).update(&at.0.to_le_bytes());
    *h.finalize().as_bytes()
}

/// What became of an [`Answer`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WentIn {
    /// Things that are another now, came or went.
    pub things: usize,
    /// Edits that were judged again, and those of them that came out differently.
    pub judged: usize,
    pub differed: usize,
    /// Things that it names and that are a guess here, but run here: they were left as they are. The answer has them as of its own frame, and only
    /// from there on can they be put right.
    pub guesses: Vec<ObjectId>,
    /// The running world goes back to this frame: an edit came out differently for something that runs here.
    pub back_to: Option<Frame>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lot_falls_differently_for_other_things_and_frames() {
        let [a, b] = [1, 2].map(|k| MemberKey([k; 32]));
        let first = |x: u128, f| lot(&a, ObjectId::from_u128(x), Frame(f)) < lot(&b, ObjectId::from_u128(x), Frame(f));
        let (things, frames) = ((0..64).filter(|x| first(*x, 300)).count(), (0..64).filter(|f| first(7, *f)).count());
        assert!((16..48).contains(&things) && (16..48).contains(&frames), "{things}, {frames}");
    }

    #[test]
    fn an_answer_names_everything_once_and_brings_what_it_names() {
        let cell = |x| CellKey { level: 0, c: [x, 0, 0] };
        let here = PlaceIs::Here(Hash::ZERO);
        let whole = Answer {
            from: MemberKey([1; 32]),
            at: Frame(600),
            since: Some(Frame(300)),
            places: vec![(cell(1), here), (cell(2), PlaceIs::Same)],
            also: vec![ObjectId::from_u128(3), ObjectId::from_u128(4)],
            bytes: vec![1],
        };
        assert!(whole.is_well_formed());
        let other = |f: &dyn Fn(&mut Answer)| {
            let mut a = whole.clone();
            f(&mut a);
            a.is_well_formed()
        };
        assert!(!other(&|a| a.places.swap(0, 1)) && !other(&|a| a.places[1].0 = cell(1)));
        assert!(!other(&|a| a.also[1] = a.also[0]));
        assert!(!other(&|a| a.since = Some(a.at)), "nothing can have changed since");
        assert!(!other(&|a| a.bytes.clear()), "it names what it doesn't bring");
        // Only places that are the same: nothing comes along.
        let same = |a: &mut Answer| (a.places, a.also) = (vec![(cell(2), PlaceIs::Same)], vec![]);
        assert!(!other(&same));
        assert!(other(&|a| {
            same(a);
            a.bytes.clear();
        }));
    }
}

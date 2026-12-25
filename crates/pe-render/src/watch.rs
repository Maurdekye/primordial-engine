//! Finds the player's shader that makes pictures slow, and turns it off (render.md 6.3).
//!
//! What a shader costs shows in the picture alone: how close a thing is, how many lie behind or on each other, how many
//! shadows and lamps there are. The renderer times each whole picture on the graphics card (`FrameStats::gpu_ms`), so while
//! those times are fine, this does nothing. When one after the other is too long, no player's shader is drawn for a moment,
//! which says what the picture takes without them. Then they come back one by one, and the one that costs the most of a
//! picture that is too long again is turned off. If the picture is as slow without any, they aren't to blame.

use std::collections::{BTreeSet, HashMap};

use pe_seams::Hash;

/// The longest a picture may take, ms, until the renderer is told how long it has [I]: one and a half at 60 a second.
const LIMIT: f32 = 25.0;
/// So many in a row that take longer start the search [I].
const SLOW: u32 = 15;
/// The times that come after a change are still of pictures before it: so many aren't counted.
const SETTLE: u32 = 5;
/// So many are measured for each step; the middle one counts [I].
const MEASURE: usize = 7;
/// After a search that found none to blame, so many pictures go by before the next [I]: it can be seen.
const REST: u32 = 3_000;

pub(crate) struct Watch {
    /// The longest a picture may take, ms.
    limit: f32,
    /// Those turned off, and what they cost, ms.
    off: HashMap<Hash, f32>,
    stage: Stage,
}

enum Stage {
    /// All are drawn but those turned off.
    Open {
        slow: u32,
        rest: u32,
    },
    Search(Search),
}

#[derive(Default)]
struct Search {
    /// Those not drawn yet.
    waiting: BTreeSet<Hash>,
    /// Those drawn again, and what each costs.
    on: Vec<(Hash, f32)>,
    /// The one being tried.
    trying: Option<Hash>,
    /// What a picture took before that, ms.
    before: f32,
    skip: u32,
    times: Vec<f32>,
    found: bool,
}

impl Default for Watch {
    fn default() -> Self {
        Watch { limit: LIMIT, off: HashMap::new(), stage: Stage::Open { slow: 0, rest: 0 } }
    }
}

impl Watch {
    /// `period`: the time from one picture to the next, ms. One that takes half as long again is too slow.
    pub fn set_period(&mut self, period: f32) {
        if period.is_finite() && period > 0.0 {
            self.limit = period * 1.5;
        }
    }

    /// Whether `shader` may be drawn now. Where it isn't, its things have their plain values.
    pub fn draws(&self, shader: &Hash) -> bool {
        !self.off.contains_key(shader)
            && match &self.stage {
                Stage::Open { .. } => true,
                Stage::Search(s) => s.trying == Some(*shader) || s.on.iter().any(|(h, _)| h == shader),
            }
    }

    pub fn forget(&mut self, shader: &Hash) {
        self.off.remove(shader);
    }

    /// The next picture has things with the shaders `here`, and an earlier one is known to have taken `ms`. Returns the shader
    /// this turns off, and what it cost.
    pub fn picture(&mut self, here: &BTreeSet<Hash>, ms: Option<f32>) -> Option<(Hash, f32)> {
        let ms = ms?;
        let limit = self.limit;
        match &mut self.stage {
            Stage::Open { rest, .. } if *rest > 0 => {
                *rest -= 1;
                None
            }
            Stage::Open { slow, .. } => {
                let waiting: BTreeSet<Hash> = here.iter().filter(|h| !self.off.contains_key(*h)).copied().collect();
                *slow = if ms > limit && !waiting.is_empty() { *slow + 1 } else { 0 };
                if *slow >= SLOW {
                    self.stage = Stage::Search(Search { waiting, skip: SETTLE, ..Search::default() });
                }
                None
            }
            Stage::Search(s) => {
                if s.skip > 0 {
                    s.skip -= 1;
                    return None;
                }
                // It went out of the picture: it says nothing.
                let gone = s.trying.is_some_and(|t| !here.contains(&t));
                if !gone {
                    s.times.push(ms);
                    if s.times.len() < MEASURE {
                        return None;
                    }
                }
                s.times.sort_by(f32::total_cmp);
                let now = s.times.get(s.times.len() / 2).copied().unwrap_or(s.before);
                s.times.clear();
                let mut blamed = None;
                match s.trying.take() {
                    // As slow without any of them.
                    None if now > limit => {
                        self.stage = Stage::Open { slow: 0, rest: REST };
                        return None;
                    }
                    None => s.before = now,
                    Some(t) if gone => {
                        s.waiting.insert(t);
                    }
                    Some(t) => {
                        s.on.push((t, now - s.before));
                        s.before = now;
                        let most = (0..s.on.len()).max_by(|a, b| s.on[*a].1.total_cmp(&s.on[*b].1));
                        // A picture that is only just over by what each adds a little to is nobody's fault.
                        if let Some(k) = most.filter(|k| now > limit && s.on[*k].1 > limit / 10.0) {
                            let (shader, cost) = s.on.swap_remove(k);
                            s.before = now - cost;
                            s.found = true;
                            self.off.insert(shader, cost);
                            blamed = Some((shader, cost));
                        }
                    }
                }
                // Whatever came into view meanwhile is tried too.
                let known = |h: &&Hash| !self.off.contains_key(*h) && !s.on.iter().any(|(o, _)| o == *h);
                s.waiting.extend(here.iter().filter(known));
                let next = s.waiting.iter().find(|h| here.contains(*h)).copied();
                match next {
                    Some(h) => {
                        s.waiting.remove(&h);
                        (s.trying, s.skip) = (Some(h), SETTLE);
                    }
                    None => self.stage = Stage::Open { slow: 0, rest: if s.found { 0 } else { REST } },
                }
                blamed
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    fn id(k: u8) -> Hash {
        Hash([k; 32])
    }

    /// A graphics card whose times come back three pictures later, and wobble a little.
    struct Card {
        watch: Watch,
        /// What a picture takes without any player's shader, and what each adds, ms.
        plain: f32,
        costs: Vec<(u8, f32)>,
        late: VecDeque<f32>,
        n: u32,
    }

    impl Card {
        fn new(plain: f32, costs: &[(u8, f32)]) -> Card {
            Card { watch: Watch::default(), plain, costs: costs.to_vec(), late: VecDeque::new(), n: 0 }
        }

        /// Draws `n` pictures; what was turned off, in order.
        fn draw(&mut self, n: u32) -> Vec<u8> {
            let here: BTreeSet<Hash> = self.costs.iter().map(|(k, _)| id(*k)).collect();
            let mut off = Vec::new();
            for _ in 0..n {
                self.n += 1;
                let ms = if self.late.len() == 3 { self.late.pop_front() } else { None };
                off.extend(self.watch.picture(&here, ms).map(|(h, _)| h.0[0]));
                let drawn = self.costs.iter().filter(|(k, _)| self.watch.draws(&id(*k)));
                let wobble = 1.0 + 0.04 * (self.n as f32 * 2.3).sin();
                self.late.push_back((self.plain + drawn.map(|c| c.1).sum::<f32>()) * wobble);
            }
            off
        }

        fn drawn(&self) -> Vec<u8> {
            self.costs.iter().map(|c| c.0).filter(|k| self.watch.draws(&id(*k))).collect()
        }
    }

    #[test]
    fn the_slow_one_is_turned_off_and_the_others_stay() {
        let mut c = Card::new(6.0, &[(1, 0.5), (2, 90.0), (3, 2.0)]);
        assert_eq!(c.draw(400), [2]);
        assert_eq!(c.drawn(), [1, 3]);
        assert!(c.draw(2_000).is_empty(), "and that is that");
        // It gets slow later: a thing comes close.
        c.costs[0].1 = 60.0;
        assert_eq!(c.draw(400), [1]);
        assert_eq!(c.drawn(), [3]);
    }

    /// Together they are too much: the costliest go until the rest fits.
    #[test]
    fn many_that_are_too_much_together_go_from_the_costliest_on() {
        let mut c = Card::new(5.0, &[(1, 9.0), (2, 11.0), (3, 7.0), (4, 1.0)]);
        assert_eq!(c.draw(400), [2]);
        assert_eq!(c.drawn(), [1, 3, 4]);
    }

    /// A slow world isn't a shader's fault, and nobody sees them flicker for it all the time.
    #[test]
    fn a_picture_that_is_as_slow_without_them_turns_none_off() {
        let mut c = Card::new(40.0, &[(1, 0.5), (2, 1.0)]);
        let mut held = 0;
        for _ in 0..3_000 {
            assert!(c.draw(1).is_empty());
            held += u32::from(c.drawn().len() < 2);
        }
        assert!((1..60).contains(&held), "{held} pictures without them");
        // Just over by what each adds a little to.
        let mut c = Card::new(24.0, &[(1, 1.0), (2, 1.0)]);
        assert!(c.draw(3_000).is_empty());
        assert_eq!(c.drawn(), [1, 2]);
    }

    /// A single slow picture, a fast one and no reading at all start nothing. Nor do they if no player's shader is there.
    #[test]
    fn nothing_happens_while_pictures_are_fast() {
        let mut w = Watch::default();
        let here: BTreeSet<Hash> = [id(1)].into();
        for k in 0..1_000 {
            let ms = [Some(200.0), Some(3.0), None][k % 3];
            assert!(w.picture(&here, ms).is_none() && w.draws(&id(1)));
        }
        for _ in 0..1_000 {
            assert!(w.picture(&BTreeSet::new(), Some(200.0)).is_none() && w.draws(&id(1)));
        }
    }

    /// One that leaves the picture while it is tried is neither blamed nor lost, and the search ends.
    #[test]
    fn one_that_leaves_the_picture_is_tried_when_it_is_back() {
        let mut c = Card::new(6.0, &[(1, 90.0)]);
        c.draw(3 + SLOW + SETTLE + MEASURE as u32 + 3);
        assert!(matches!(&c.watch.stage, Stage::Search(s) if s.trying == Some(id(1))));
        let was = std::mem::take(&mut c.costs);
        assert!(c.draw(50).is_empty());
        assert!(matches!(c.watch.stage, Stage::Open { .. }) && c.watch.draws(&id(1)));
        c.costs = was;
        assert_eq!(c.draw(REST + 200), [1]);
    }

    /// A headset has less time for a picture than a window.
    #[test]
    fn the_limit_follows_the_display() {
        let costs = [(1, 14.0)];
        let mut c = Card::new(5.0, &costs);
        assert!(c.draw(1_000).is_empty());
        let mut c = Card::new(5.0, &costs);
        c.watch.set_period(1000.0 / 90.0);
        assert_eq!(c.draw(400), [1]);
        c.watch.set_period(f32::NAN);
        assert!((c.watch.limit - 16.67).abs() < 0.01);
    }
}

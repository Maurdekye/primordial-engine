//! (Regions, step 4; divergence.md 4.5j) Somebody asks for this machine's history. To gather it takes as long as it is: 0.3 s for a cut of 20 s,
//! seconds for one of some minutes, and in the tick everything here stood still for it. So it is done on a thread beside, one after the
//! other, from what this machine kept as it began. Whoever asks waits for it as for any answer.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use pe_diverge::ApartOf;
use pe_seams::MemberKey;
use pe_seams::holding::Holds;
use pe_seams::returning::GivesPast;

/// Who asked, and with which request.
type Asker = (MemberKey, u32);

struct UnderWay {
    asker: Asker,
    what: ApartOf,
    /// What this machine's world held as it began: that is what is signed.
    holds: Holds,
    said: Receiver<Option<Vec<u8>>>,
}

#[derive(Default)]
pub(super) struct Giving {
    waits: VecDeque<(Asker, ApartOf)>,
    now: Option<UnderWay>,
}

impl Giving {
    pub(super) fn add(&mut self, asker: Asker, what: ApartOf) {
        self.waits.push_back((asker, what));
    }

    /// The one that is under way, once it is gathered: `None` for its bytes if there is nothing to give.
    pub(super) fn gathered(&mut self) -> Option<(Asker, ApartOf, Holds, Option<Vec<u8>>)> {
        let bytes = match self.now.as_ref()?.said.try_recv() {
            Ok(bytes) => bytes,
            Err(TryRecvError::Empty) => return None,
            // It didn't start, or it panicked.
            Err(TryRecvError::Disconnected) => None,
        };
        self.now.take().map(|n| (n.asker, n.what, n.holds, bytes))
    }

    /// Which one is to begin now, if none is under way. Whoever has gone isn't waited for.
    pub(super) fn next(&mut self, linked: &[MemberKey]) -> Option<(Asker, ApartOf)> {
        self.waits.retain(|((who, _), _)| linked.contains(who));
        if self.now.is_some() { None } else { self.waits.pop_front() }
    }

    pub(super) fn begin(&mut self, asker: Asker, what: ApartOf, holds: Holds, gathers: GivesPast) {
        let (says, said) = channel();
        let run = move || {
            crate::world::lower_priority();
            let begun = std::time::Instant::now();
            let bytes = gathers();
            println!("DBG a history of {:?} bytes took {:?}", bytes.as_ref().map(Vec::len), begun.elapsed());
            drop(says.send(bytes));
        };
        drop(std::thread::Builder::new().name("history".into()).spawn(run));
        self.now = Some(UnderWay { asker, what, holds, said });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use pe_diverge::ApartAsk;
    use pe_seams::Frame;

    use super::*;

    const A: MemberKey = MemberKey([1; 32]);
    const B: MemberKey = MemberKey([2; 32]);

    fn past(to: u64) -> ApartOf {
        ApartOf { of: A, old: None, from: Frame(60), ask: ApartAsk::Past { to: Frame(to), cubes: Vec::new() } }
    }

    fn come(g: &mut Giving) -> (Asker, Option<Frame>, Option<Vec<u8>>) {
        for _ in 0..2_000 {
            if let Some((asker, _, holds, bytes)) = g.gathered() {
                return (asker, holds.until, bytes);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("it never came");
    }

    /// What takes long is waited for without standing still, and only then the next one begins. One that comes to nothing, also by a panic, is told of. For
    /// whoever has gone nothing begins. Red with it gathered where it begins, and with two under way.
    #[test]
    fn a_history_is_gathered_beside() {
        let mut g = Giving::default();
        let (go, waits) = channel::<()>();
        let holds = |f: u64| Holds { until: Some(Frame(f)), ..Holds::default() };
        g.add((A, 1), past(90));
        g.add((B, 2), past(91));
        g.add((A, 3), past(92));
        assert_eq!(g.next(&[A, B]), Some(((A, 1), past(90))));
        let slow = move || waits.recv_timeout(Duration::from_secs(20)).ok().map(|()| vec![1]);
        g.begin((A, 1), past(90), holds(90), Box::new(slow));
        assert!(g.gathered().is_none() && g.next(&[A, B]).is_none(), "it isn't there yet");
        go.send(()).expect("it is under way");
        assert_eq!(come(&mut g), ((A, 1), Some(Frame(90)), Some(vec![1])));
        assert_eq!(g.next(&[A]), Some(((A, 3), past(92))), "B has gone");
        g.begin((A, 3), past(92), holds(92), Box::new(|| None));
        assert_eq!(come(&mut g), ((A, 3), Some(Frame(92)), None));
        g.begin((A, 4), past(93), holds(93), Box::new(|| panic!("on purpose")));
        assert_eq!(come(&mut g), ((A, 4), Some(Frame(93)), None));
        assert!(g.next(&[A]).is_none() && g.gathered().is_none());
    }
}

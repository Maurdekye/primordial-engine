//! Regions, step 3a: a machine that holds only the places near its player, through the calls made for it. It knows of the
//! rest of the world only what it is told.
//!
//! **What it stands on:** a step says where it looked ([`pe_physics::Looked`]). Whatever looked into a place that isn't here
//! is open from then on, with all it may have acted on. Everything else is the whole world's, bit for bit, provided that
//! those who compute what comes in from elsewhere tell of it.
//!
//! The test plays the other half (step 3b): the map of places, the arrivals, the rollbacks and the drops. The calls one by
//! one are in `loading_parts.rs`.

use std::collections::{BTreeMap, BTreeSet};

#[path = "common/field.rs"]
mod field;

use field::{CARRY, LEGGED, LIFT, Random, add_hand, build, chosen, drive_led, field, grab, moves, step};
use pe_physics::{
    BodyDesc, BodyKind, Bounds, Geometry, GroupedImage, Keyframe, Look, Looked, ObjectId, PhysicsConfig, PhysicsError,
    PhysicsWorld, Push,
};

/// The side of a place, m, and how far around the player places are held.
const SIDE: f32 = 4.0;
const RANGE: f32 = 7.0;
/// How far anything here moves in a frame, at most, with room: a place is here only with a strip this wide around it.
const STRIP: f32 = 1.2;
const KEPT: usize = 40;
/// A push arrives at most this many frames late, and a place comes as it was at most this many frames ago.
const LATE: u32 = 12;

fn grouped(k: &Keyframe) -> &GroupedImage {
    let Keyframe::Grouped(g) = k else { panic!("by group") };
    g
}

fn save(pw: &mut PhysicsWorld, prev: Option<&Keyframe>) -> Keyframe {
    pw.save_by_group(prev).unwrap().0
}

fn world_of(state: &GroupedImage, like: &PhysicsWorld) -> PhysicsWorld {
    let key = Keyframe::Grouped(state.clone());
    PhysicsWorld::from_keyframe_with(*like.config(), &key, &like.registry_snapshot()).unwrap()
}

// ---- places ---------------------------------------------------------------------------------------------------------------

/// A column of the world, SIDE wide.
type Place = (i32, i32);

fn widened(b: &Bounds, by: f32) -> Bounds {
    Bounds { lower: b.lower.map(|x| x - by), upper: b.upper.map(|x| x + by) }
}

/// The places a box reaches into, `by` wider on every side.
fn places(b: &Bounds, by: f32) -> BTreeSet<Place> {
    let b = widened(b, by);
    let at = |x: f32| (x.clamp(-60.0, 60.0) / SIDE).floor() as i32;
    let (x, z) = (at(b.lower[0])..=at(b.upper[0]), at(b.lower[2])..=at(b.upper[2]));
    x.flat_map(|x| z.clone().map(move |z| (x, z))).collect()
}

/// The places within `range` of the player at frame `f`, who walks a circle.
fn near(f: usize, range: f32) -> BTreeSet<Place> {
    let (sin, cos) = pe_core::dmath::sin_cos(f as f32 * 0.012);
    let (x, z) = (9.0 * cos, 9.0 * sin);
    places(&Bounds { lower: [x - range, 0.0, z - range], upper: [x + range, 0.0, z + range] }, 0.0)
}

// ---- the whole world ------------------------------------------------------------------------------------------------------

/// A push stamped `at` that the machine with a part hears of at `heard`.
struct Late {
    at: usize,
    heard: usize,
    on: ObjectId,
    push: Push,
}

/// A static body's box, from what it is made of.
fn static_box(d: &BodyDesc) -> Bounds {
    let Geometry::Box { half_extents: h } = d.shapes[0].geometry else { panic!("a box") };
    let c = d.position.map(|x| x as f32);
    Bounds { lower: std::array::from_fn(|k| c[k] - h[k]), upper: std::array::from_fn(|k| c[k] + h[k]) }
}

/// Pushes in the first 40 of every 60 frames, all heard before the next ones begin.
fn pushes(r: &mut Random, made_of: &BTreeMap<ObjectId, BodyDesc>, frames: usize, fast: bool) -> Vec<Late> {
    let ids: Vec<ObjectId> = made_of.iter().filter(|(_, d)| d.kind == BodyKind::Dynamic).map(|(&m, _)| m).collect();
    let mut late = Vec::new();
    for at in (0..frames).filter(|f| f % 60 < 40) {
        for _ in 0..r.below(4) {
            let on = ids[r.below(ids.len() as u32) as usize];
            let mass = if matches!(made_of[&on].shapes[0].geometry, Geometry::Box { .. }) { 102.4 } else { 0.84 };
            let speed = if fast { 25.0 + 20.0 * r.signed() } else { 4.0 + 3.0 * r.signed() };
            let (sin, cos) = pe_core::dmath::sin_cos(r.signed() * std::f32::consts::PI);
            let push = Push::Impulse([cos * speed * mass, r.signed().max(0.0) * 2.0 * mass, sin * speed * mass]);
            late.push(Late { at, heard: at + r.below(LATE + 1) as usize, on, push });
        }
    }
    late
}

/// What this machine is wrong about, and knows that it is: the lift goes elsewhere, or the player with the hand does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Astray {
    #[default]
    Nothing,
    Lift,
    Player,
}

impl Astray {
    fn of(self, pw: &PhysicsWorld) -> Option<ObjectId> {
        let m = match self {
            Astray::Nothing => return None,
            Astray::Lift => LIFT,
            Astray::Player => LEGGED,
        };
        pw.has_body(m).then_some(m)
    }
}

/// What is here of a grab whose other half isn't: nobody can say here what becomes of it.
fn half_a_grab(pw: &PhysicsWorld, chose: Option<ObjectId>) -> Vec<ObjectId> {
    match chose.map(|m| (m, pw.has_body(m), pw.has_body(CARRY))) {
        Some((m, true, false)) => vec![m],
        Some((_, false, true)) => vec![CARRY, LEGGED],
        _ => Vec::new(),
    }
}

/// Everything done to `pw` before the step from frame `f`: the hand takes hold of what it `chose`, and `pushes`.
fn act<'a>(
    pw: &mut PhysicsWorld,
    f: usize,
    astray: Astray,
    chose: Option<ObjectId>,
    pushes: impl Iterator<Item = &'a Late>,
) {
    drive_led(pw, f, if astray == Astray::Player { 1.0 } else { 0.0 });
    if astray.of(pw) == Some(LIFT) {
        pw.set_velocity(LIFT, [0.0, 0.0, 1.5], [0.0; 3]).unwrap();
    }
    grab(pw, f, chose);
    for p in pushes {
        if pw.has_body(p.on) {
            pw.push(p.on, p.push).unwrap();
        }
    }
}

/// The machine that has everything, with every push at its frame.
struct Whole {
    pw: PhysicsWorld,
    made_of: BTreeMap<ObjectId, BodyDesc>,
    /// At the start of each frame.
    states: Vec<Keyframe>,
    boxes: Vec<BTreeMap<ObjectId, Bounds>>,
    /// Where the step from each frame looked.
    looked: Vec<Looked>,
    /// What the hand took hold of before it.
    chosen: Vec<Option<ObjectId>>,
}

impl Whole {
    fn step(&mut self, late: &[Late], first: &Keyframe) {
        let f = self.states.len();
        let state = save(&mut self.pw, Some(self.states.last().unwrap_or(first)));
        self.states.push(state);
        self.boxes.push(self.pw.body_boxes());
        self.chosen.push(chosen(&self.pw, f));
        act(&mut self.pw, f, Astray::Nothing, self.chosen[f], late.iter().filter(|p| p.at == f));
        step(&mut self.pw, f);
        self.looked.push(self.pw.take_looked());
    }

    /// `ids` out of the state at the start of frame `f`, and what comes along: their groups, and the hand with its player, who
    /// needn't be one group. That is the caller's to see to.
    fn only(&self, f: usize, ids: &[ObjectId]) -> (GroupedImage, Vec<ObjectId>) {
        let state = grouped(&self.states[f]);
        let (part, along) = state.only(ids).unwrap();
        if !state.holds(CARRY) || part.holds(CARRY) == part.holds(LEGGED) {
            return (part, along);
        }
        let both: Vec<ObjectId> = part.objects().chain([CARRY, LEGGED]).collect::<BTreeSet<_>>().into_iter().collect();
        let part = state.only(&both).unwrap().0;
        let along = part.objects().filter(|m| !ids.contains(m)).collect();
        (part, along)
    }

    /// Everything that reaches into the place `c` or its strip at the start of frame `f`.
    fn place(&self, c: Place, f: usize) -> Vec<ObjectId> {
        let moving = self.boxes[f].iter().filter(|(_, b)| places(b, STRIP).contains(&c)).map(|(&m, _)| m);
        let fixed = self.made_of.iter().filter(|(m, d)| !moves(**m) && places(&static_box(d), STRIP).contains(&c));
        moving.chain(fixed.map(|(&m, _)| m)).collect()
    }
}

// ---- the machine that has a part ------------------------------------------------------------------------------------------

/// The rules, or one of the ways to break them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    Right,
    /// What looked into a place that isn't here isn't open.
    LooksUnasked,
    /// Nobody tells of what I hold and is open.
    OpenUntold,
    /// They tell of it only when it left its box, not when it met something.
    MeetingUntold,
    /// That (if they do tell, what is open is right again before it can have passed on anything), and only what looked there
    /// itself is open, not what it touches.
    Unspread,
    /// That, and the lift, which is open, passes nothing on.
    LiftPassesNothing,
    /// Nobody tells of what comes in.
    Untold,
    /// A place stepped up to the present alone is laid beside mine though something met on the way.
    MetUnseen,
    /// Nobody tells of what comes in (else that brings back what is missing), and what was dropped goes out of the kept states
    /// too.
    DroppedFromStates,
}

#[derive(Clone)]
struct State {
    key: Keyframe,
    open: BTreeSet<ObjectId>,
    here: BTreeSet<Place>,
}

#[derive(Default, Debug)]
struct Counts {
    /// Bodies compared with the whole world's, those that differed, and those passed over because they were open.
    compared: usize,
    wrong: usize,
    open: usize,
    /// Bodies of the whole world in a place that is here which aren't held.
    absent: usize,
    rollbacks: usize,
    /// Places that came and were laid beside mine, and those stepped again together with mine.
    beside: usize,
    together: usize,
    told: usize,
    drops: usize,
    most_held: usize,
    /// Steps in which the hand held something in the whole world, and the same here.
    held: usize,
    carried: usize,
    /// A checksum of every compared body, equal on every system.
    bits: u64,
}

struct Part<'a> {
    how: How,
    astray: Astray,
    late: &'a [Late],
    pw: PhysicsWorld,
    empty: Keyframe,
    now: State,
    kept: BTreeMap<usize, State>,
    /// Every place that came, and as of which frame.
    came: Vec<(usize, Place)>,
    counts: Counts,
}

impl Part<'_> {
    /// The state kept before frame `f`.
    fn before(&self, f: usize) -> &Keyframe {
        f.checked_sub(1).and_then(|b| self.kept.get(&b)).map_or(&self.empty, |s| &s.key)
    }

    /// `ids` as the whole world has them at the start of frame `f`, where this world is, in place of what is held of them.
    /// Its groups may cut across mine, so what mine have more comes too.
    fn take(&mut self, whole: &Whole, f: usize, mut ids: BTreeSet<ObjectId>) {
        let prev = self.before(f).clone();
        let mine = save(&mut self.pw, Some(&prev));
        let mine = grouped(&mine);
        let part = loop {
            let (part, along) = whole.only(f, &ids.iter().copied().collect::<Vec<_>>());
            ids.extend(along);
            let mixed = ids.iter().filter_map(|&m| mine.group_of(m)).flat_map(|g| g.members.iter().copied());
            let more: Vec<ObjectId> = mixed.filter(|m| !ids.contains(m)).collect();
            if more.is_empty() {
                break part;
            }
            assert!(matches!(mine.replaced(&part, &[]), Err(PhysicsError::ReachNotClosed(_))));
            ids.extend(more);
        };
        let moving: Vec<ObjectId> = part.objects().filter(|&m| moves(m)).collect();
        if moving.iter().all(|&m| !self.pw.has_body(m)) {
            // Nothing of it is here: straight into the running world, which gives the same as through the states.
            let both = mine.with(&part).unwrap();
            let got = self.pw.put_in(&part).unwrap();
            assert_eq!(got.boxes.iter().map(|b| b.0).collect::<Vec<_>>(), moving);
            assert_eq!(Some(self.pw.physics_hash().unwrap()), both.physics_hash(), "put in as laid beside");
            // Something open may be anywhere.
            let open = |(a, b): &(ObjectId, ObjectId)| self.now.open.contains(a) || self.now.open.contains(b);
            assert!(self.how != How::Right || got.missed.iter().all(open), "{got:?}");
        } else {
            self.pw.restore_keyframe(&Keyframe::Grouped(mine.replaced(&part, &[]).unwrap())).unwrap();
        }
        self.now.open.retain(|m| !ids.contains(m));
    }

    /// Whatever comes into my places, or meets something of mine, in the step from `f`: whoever computed it tells, also of
    /// what I hold and is open, since it may be elsewhere here than I think.
    fn tell(&mut self, whole: &Whole, f: usize) {
        while !matches!(self.how, How::Untold | How::DroppedFromStates) {
            let boxes = self.pw.body_boxes();
            let open_told = !matches!(self.how, How::OpenUntold | How::Unspread | How::LiftPassesNothing);
            let comes = |l: &&Look| {
                let looked = widened(&l.bounds, STRIP);
                (!self.pw.has_body(l.object) || (open_told && self.now.open.contains(&l.object)))
                    && (!places(&looked, 0.0).is_disjoint(&self.now.here)
                        || boxes.values().any(|b| b.overlaps(&looked)))
            };
            let mut new: BTreeSet<ObjectId> = whole.looked[f].looks.iter().filter(comes).map(|l| l.object).collect();
            if open_told && self.how != How::MeetingUntold {
                let met = whole.looked[f].met();
                new.extend(met.into_iter().filter(|m| self.now.open.contains(m)));
            }
            if new.is_empty() {
                return;
            }
            self.counts.told += new.len();
            self.take(whole, f, new);
        }
    }

    /// Frame `f`, as known at `now`.
    fn frame(&mut self, whole: &Whole, f: usize, now: usize) {
        for (_, c) in self.came.clone().into_iter().filter(|(t, _)| *t == f) {
            if self.now.here.insert(c) {
                self.take(whole, f, whole.place(c, f).into_iter().collect());
            }
        }
        self.tell(whole, f);
        let prev = self.before(f).clone();
        self.now.key = save(&mut self.pw, Some(&prev));
        self.kept.insert(f, self.now.clone());
        self.counts.most_held = self.counts.most_held.max(self.pw.body_count());
        let pushes = self.late.iter().filter(|p| p.at == f && p.heard <= now);
        act(&mut self.pw, f, self.astray, whole.chosen[f], pushes);
        step(&mut self.pw, f);
        let looked = self.pw.take_looked();
        if self.how != How::LooksUnasked {
            let out = looked.looks.iter().filter(|l| l.opens && !places(&l.bounds, 0.0).is_subset(&self.now.here));
            self.now.open.extend(out.map(|l| l.object));
        }
        self.now.open.extend(self.astray.of(&self.pw));
        self.now.open.extend(half_a_grab(&self.pw, whole.chosen[f]));
        if self.how != How::Unspread {
            let passes = |m: &ObjectId| self.how != How::LiftPassesNothing || *m != LIFT;
            let open: Vec<ObjectId> = self.now.open.iter().copied().filter(passes).collect();
            self.now.open.extend(self.pw.joined_to(&open, &looked));
        }
    }

    fn back_to(&mut self, whole: &Whole, g: usize, now: usize) {
        self.now = self.kept[&g].clone();
        self.pw.restore_keyframe(&self.now.key).unwrap();
        (g..now).for_each(|t| self.frame(whole, t, now));
    }

    /// The place `c` comes, as it was at the start of frame `f`, stepped up to `now` alone. What is new to me in it is laid
    /// beside mine, frame by frame, if nothing of that came out uncertain; else everything goes back to `f`.
    fn arrive(&mut self, whole: &Whole, c: Place, f: usize, now: usize) {
        self.came.push((f, c));
        let (part, _) = whole.only(f, &whole.place(c, f));
        let theirs: Vec<ObjectId> = part.objects().collect();
        let mut alone = world_of(&part, &whole.pw);
        alone.set_looking(true);
        let mut states = vec![Keyframe::Grouped(part)];
        // What looked out of the place, and all it may have acted on: more was there than here.
        let mut open = BTreeSet::new();
        for t in f..now {
            let pushes = self.late.iter().filter(|p| p.at == t && p.heard <= now);
            act(&mut alone, t, self.astray, whole.chosen[t], pushes);
            step(&mut alone, t);
            let looked = alone.take_looked();
            let out =
                looked.looks.iter().filter(|l| l.opens && !places(&l.bounds, 0.0).is_subset(&BTreeSet::from([c])));
            open.extend(out.map(|l| l.object));
            open.extend(self.astray.of(&alone));
            open.extend(half_a_grab(&alone, whole.chosen[t]));
            open = alone.joined_to(&open.into_iter().collect::<Vec<_>>(), &looked);
            let state = save(&mut alone, states.last());
            states.push(state);
        }
        // Held in how many of my states since, and now.
        let held = |m: ObjectId| {
            (f..now).filter(|t| grouped(&self.kept[t].key).holds(m)).count() + usize::from(self.pw.has_body(m))
        };
        let new: Vec<ObjectId> = theirs.iter().copied().filter(|&m| held(m) == 0).collect();
        let whole_time = |m: ObjectId| {
            held(m) == now - f + 1 && !self.now.open.contains(&m) && (f..now).all(|t| !self.kept[&t].open.contains(&m))
        };
        let clear = theirs.iter().all(|m| new.contains(m) || !moves(*m) || whole_time(*m));
        // Somebody may tell of what came into it meanwhile.
        let told = (f..now).any(|t| {
            let mut looks = whole.looked[t].looks.iter().filter(|l| !theirs.contains(&l.object));
            looks.any(|l| places(&l.bounds, STRIP).contains(&c))
        });
        let certain = !told && new.iter().all(|m| !open.contains(m));
        // Its new things at each frame, unless one of their groups holds one of mine.
        let parts: Option<Vec<GroupedImage>> = states
            .iter()
            .map(|k| grouped(k).only(&new).unwrap())
            .map(|(part, along)| along.iter().all(|&m| !moves(m)).then_some(part))
            .collect();
        if let Some(parts) = parts.filter(|_| (clear && certain) || self.how == How::MetUnseen) {
            self.counts.beside += usize::from(new.iter().any(|&m| moves(m)));
            for (t, part) in (f..now).zip(&parts) {
                let s = self.kept.get_mut(&t).unwrap();
                s.key = Keyframe::Grouped(grouped(&s.key).with(part).unwrap());
                s.here.insert(c);
            }
            let got = self.pw.put_in(parts.last().unwrap()).unwrap();
            // Something open of mine may be anywhere.
            let open = |(a, b): &(ObjectId, ObjectId)| self.now.open.contains(a) || self.now.open.contains(b);
            assert!(self.how != How::Right || got.missed.iter().all(open), "{got:?}");
            self.now.here.insert(c);
        } else {
            self.counts.together += 1;
            self.back_to(whole, f, now);
        }
    }

    /// Lets go of the places out of range, with every group that reaches into none that stays.
    fn drop_far(&mut self, now: usize) {
        let near = near(now, RANGE);
        self.now.here.retain(|c| near.contains(c));
        let boxes = self.pw.body_boxes();
        let mut stays: Vec<ObjectId> =
            boxes.iter().filter(|(_, b)| !places(b, STRIP).is_disjoint(&self.now.here)).map(|(&m, _)| m).collect();
        while !stays.is_empty() {
            stays = self.pw.group_of(&stays, false).unwrap().0;
            // The hand stays with its player.
            if !self.pw.has_body(CARRY) || stays.contains(&CARRY) == stays.contains(&LEGGED) {
                break;
            }
            stays.extend([CARRY, LEGGED].into_iter().filter(|m| !stays.contains(m)).collect::<Vec<_>>());
        }
        let gone: Vec<ObjectId> = boxes.keys().copied().filter(|m| !stays.contains(m)).collect();
        self.counts.drops += gone.len();
        self.pw.take_out(&gone).unwrap();
        self.now.open.retain(|m| !gone.contains(m));
        if self.how == How::DroppedFromStates {
            for s in self.kept.values_mut() {
                let g = grouped(&s.key);
                let rest: Vec<ObjectId> = g.objects().filter(|m| !gone.contains(m)).collect();
                s.key = Keyframe::Grouped(g.only(&rest).unwrap().0);
            }
        }
    }

    /// What is held and not open is the whole world's, bit for bit, and nothing in my places is missing.
    fn compare(&mut self, whole: &Whole) {
        for m in self.pw.objects().filter(|&m| moves(m)) {
            if self.now.open.contains(&m) {
                self.counts.open += 1;
                continue;
            }
            let mine = bits(&self.pw, m);
            self.counts.compared += 1;
            self.counts.wrong += usize::from(mine != bits(&whole.pw, m));
            let add = |h: u64, &x: &u64| (h.rotate_left(5) ^ x).wrapping_mul(0x517c_c1b7_2722_0a95);
            self.counts.bits = mine.iter().fold(self.counts.bits, add);
        }
        let absent =
            |(m, b): &(&ObjectId, &Bounds)| !self.pw.has_body(**m) && !places(b, 0.0).is_disjoint(&self.now.here);
        self.counts.absent += whole.pw.body_boxes().iter().filter(absent).count();
    }
}

/// A body's state, bit for bit, whether it is awake, and how long it has rested.
fn bits(pw: &PhysicsWorld, m: ObjectId) -> Vec<u64> {
    let (p, (v, w)) = (pw.pose(m).unwrap(), pw.velocity(m).unwrap());
    let rested = pw.raw().bodies[(pw.body_id(m).unwrap().index1 - 1) as usize].sleep_time;
    let small = p.rotation.into_iter().chain(v).chain(w).chain([rested]).map(|x| u64::from(x.to_bits()));
    p.position.into_iter().map(f64::to_bits).chain(small).chain([u64::from(pw.is_awake(m).unwrap())]).collect()
}

/// One random world: whether things are fast, whether there is a hand that carries, and what this machine is wrong about.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Case {
    seed: u64,
    fast: bool,
    carries: bool,
    astray: Astray,
}

const fn case(seed: u64, fast: bool, carries: bool, astray: Astray) -> Case {
    Case { seed, fast, carries, astray }
}

fn run(case: Case, how: How, frames: usize) -> Counts {
    let Case { seed, fast, carries, astray } = case;
    let mut r = Random(seed);
    let (made_of, joints) = field(&mut r, fast);
    let late = pushes(&mut r, &made_of, frames, fast);
    let mut pw = PhysicsWorld::new(PhysicsConfig::engine()).unwrap();
    pw.set_looking(true);
    let nothing = save(&mut pw, None);
    let mut mine = world_of(grouped(&nothing), &pw);
    mine.set_looking(true);
    let empty = save(&mut mine, None);
    build(&mut pw, &made_of, &joints);
    if carries {
        add_hand(&mut pw);
    }
    let first = save(&mut pw, None);
    let mut whole =
        Whole { pw, made_of, states: Vec::new(), boxes: Vec::new(), looked: Vec::new(), chosen: Vec::new() };
    let mut part = Part {
        how,
        astray,
        late: &late,
        pw: mine,
        now: State { key: empty.clone(), open: BTreeSet::new(), here: BTreeSet::new() },
        empty,
        kept: BTreeMap::new(),
        came: near(0, RANGE).into_iter().map(|c| (0, c)).collect(),
        counts: Counts::default(),
    };
    for f in 0..frames {
        // Pushes heard now go back to the earliest of their frames.
        if let Some(g) = late.iter().filter(|p| p.heard == f && p.at < f).map(|p| p.at).min() {
            part.counts.rollbacks += 1;
            part.back_to(&whole, g, f);
        }
        if f > 0 {
            for c in near(f, RANGE) {
                if !part.now.here.contains(&c) {
                    part.arrive(&whole, c, f - (1 + r.below(LATE) as usize).min(f), f);
                }
            }
            part.drop_far(f);
        }
        if late.iter().all(|p| p.at >= f || p.heard <= f) {
            part.compare(&whole);
        }
        whole.step(&late, &first);
        part.frame(&whole, f, f);
        let both = [&whole.pw, &part.pw].map(field::held);
        part.counts.held += usize::from(both[0].is_some());
        part.counts.carried += usize::from(both[0].is_some() && both[0] == both[1]);
        if f >= KEPT {
            part.kept.remove(&(f - KEPT));
            part.came.retain(|(t, _)| *t > f - KEPT);
        }
    }
    part.counts
}

const WORLDS: [Case; 7] = [
    case(0, false, false, Astray::Nothing),
    case(1, false, false, Astray::Nothing),
    case(2, true, false, Astray::Nothing),
    case(3, true, false, Astray::Nothing),
    case(4, false, false, Astray::Lift),
    case(5, false, true, Astray::Nothing),
    case(6, false, true, Astray::Player),
];

#[test]
fn what_is_held_and_not_open_is_the_whole_world_s() {
    // A debug build checks every step and saved state itself, and takes a minute for each world.
    let short = cfg!(debug_assertions);
    let mut all = Counts::default();
    for case in WORLDS.into_iter().filter(|c| !short || [3, 4, 6].contains(&c.seed)) {
        let c = run(case, How::Right, if short { 70 } else { 240 });
        println!("{case:?}: {c:?}");
        assert_eq!((c.wrong, c.absent), (0, 0), "{case:?}: {c:?}");
        assert!(!case.carries || c.carried > if short { 5 } else { 30 }, "it held little: {c:?}");
        all.compared += c.compared;
        all.rollbacks += c.rollbacks;
        all.beside += c.beside;
        all.together += c.together;
        all.told += c.told;
        all.drops += c.drops;
    }
    // The test did what it says.
    let enough = all.compared > 8_000 && all.rollbacks > 300 && all.told > 1_000 && all.drops > 1_000;
    assert!(short || (enough && all.beside > 3 && all.together > 50), "{all:?}");
}

/// Each way to break the rules is found.
#[test]
#[cfg_attr(debug_assertions, ignore = "half an hour in a debug build")]
fn every_broken_rule_is_found() {
    let broken = [
        How::LooksUnasked,
        How::OpenUntold,
        How::MeetingUntold,
        How::Unspread,
        How::LiftPassesNothing,
        How::Untold,
        How::MetUnseen,
        How::DroppedFromStates,
    ];
    for how in broken {
        // World after world until one shows it.
        let lift = how == How::LiftPassesNothing;
        let more = (7..47).map(|n| case(n, !lift, false, if lift { Astray::Lift } else { Astray::Nothing }));
        // A rare one: a long search came upon a world that shows it.
        let known = (how == How::MeetingUntold).then_some(case(100, false, false, Astray::Lift));
        let found = known.into_iter().chain(WORLDS).chain(more).find(|&case| {
            // Broken, it may also come to where a call refuses.
            let frames = if Some(case) == known { 900 } else { 240 };
            let c = std::panic::catch_unwind(|| run(case, how, frames)).ok();
            println!("{how:?}, {case:?}: {c:?}");
            let wrong = c.map_or(usize::MAX, |c| c.wrong + c.absent);
            // Wrong by more than it is with the other rule broken alone.
            let alone = match how {
                How::Unspread | How::LiftPassesNothing => run(case, How::OpenUntold, 240),
                How::DroppedFromStates => run(case, How::Untold, 240),
                _ => Counts::default(),
            };
            wrong > alone.wrong + alone.absent
        });
        assert!(found.is_some(), "{how:?} went unnoticed");
    }
}

#[test]
#[ignore = "a longer search, release only"]
fn a_long_search_through_the_calls() {
    let mut bad = Vec::new();
    for seed in 100..160 {
        let (fast, carries) = (seed % 2 == 1, seed % 4 >= 2);
        let astray = match seed % 5 {
            0 => Astray::Lift,
            1 if carries => Astray::Player,
            _ => Astray::Nothing,
        };
        let c = run(case(seed, fast, carries, astray), How::Right, 900);
        println!("seed {seed}: {c:?}");
        if c.wrong + c.absent > 0 {
            bad.push(seed);
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}

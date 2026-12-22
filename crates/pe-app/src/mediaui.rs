//! The files in the world under a player's hands (@ticket:primordial-engine/in-world-file-sharing-with-files-shown-as-
//! icons-i): the buttons on a sound's card, and taking a copy of a file you hold.
//!
//! - **A player's buttons are on it, for everyone:** aim a hand or the mouse at them and press. Each press is an ordinary
//!   edit of the object's `Playback` (world-model.md 3.2), so all hear the same, and whoever may edit it may press.
//! - **To take a copy, pick the file up:** while a local hand holds it, a panel beside that hand offers to save it on
//!   this PC: the holding hand's trigger, or R in the window, as the Index's page turn. Only this player sees that.
//! - **The game never opens a file it saved.** A program's name is said to be one, and takes a second press. On Windows
//!   a copy carries the mark of a file from the internet, so Windows warns too before it runs.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use pe_render::desktop_hand::Target;
use pe_render::faces::{CardButton, faces_of};
use pe_render::menu::{
    MenuPanel, PanelSpec, RayHit, Ui, UiInput, UiOutput, UiRay, cursor_overlay, hit_quad, ray_overlay,
};
use pe_render::near::Near;
use pe_render::pose::WorldPose;
use pe_seams::view::{FrameView, SoundGenerator, ViewFlags, ViewObject};
use pe_seams::world_api::Transaction;
use pe_seams::{BlobRef, HostTime, ObjectId, Shows, ViewHas};
use serde_json::json;

use crate::hidden::Hidden;
use crate::look::MeshStore;
use crate::media;

/// How far a pointer presses a player's buttons from, m at a rig scale of 1.
pub const REACH: f64 = 5.0;
/// How near a solid may be before a button and still not hide it: the card's own surface, m.
const BEHIND: f64 = 0.01;
/// The hold panel's place and size: the Index's.
const PANEL_SCALE: f64 = 0.5;
const ABOVE_HAND: f64 = 0.08;
const ASIDE: f64 = 0.17;
/// How long a program's second press may take, and how long a result is shown, seconds.
const SURE_FOR: f64 = 6.0;

/// Queues an edit, named for the status line.
pub type Act = Box<dyn Fn(String, Transaction) + Send>;
/// Makes a new file of this name where copies go, has it filled, and says where it is. An unfinished one is removed.
pub type Save =
    Arc<dyn Fn(&str, &mut dyn FnMut(&mut std::fs::File) -> io::Result<()>) -> Result<PathBuf, String> + Send + Sync>;
/// The newest save: its object, and what came of it once it has.
type Saved = Arc<Mutex<Option<(ObjectId, Option<String>)>>>;

/// `inner` with the files' buttons and the hold panel.
pub struct MediaUi {
    inner: Option<Box<dyn Ui>>,
    act: Act,
    /// Whose cards are blank, so have no buttons.
    hidden: Hidden,
    /// The pointers whose press began on a button: theirs until it is let go, wherever they go.
    pressing: [bool; 3],
    /// How copies are saved, and from which store; `None` where there is nowhere to save them.
    take: Option<(MeshStore, Save)>,
    panel: Option<MenuPanel>,
    /// The program a first press was on, and when.
    asked: Option<(ObjectId, HostTime)>,
    saved: Saved,
    near: Near,
}

impl MediaUi {
    /// Over the current session's edits ([`crate::spawn`]).
    pub fn new(inner: Option<Box<dyn Ui>>, hidden: Hidden, take: Option<(MeshStore, Save)>) -> MediaUi {
        let act = |what, tx| {
            if let Some(s) = crate::spawn::installed() {
                s.ask(crate::spawn::Job::Tx(what, tx));
            }
        };
        Self::over(inner, Box::new(act), hidden, take)
    }

    fn over(inner: Option<Box<dyn Ui>>, act: Act, hidden: Hidden, take: Option<(MeshStore, Save)>) -> MediaUi {
        MediaUi {
            inner,
            act,
            hidden,
            pressing: [false; 3],
            take,
            panel: None,
            asked: None,
            saved: Arc::default(),
            near: Near::default(),
        }
    }

    /// The buttons under each pointer the menus didn't take.
    fn buttons(&mut self, input: &UiInput, view: &FrameView, out: &mut UiOutput) {
        for ray in &input.rays {
            let p = ray.pointer;
            if !ray.pressed && ray.clicks == 0 {
                self.pressing[p] = false;
            }
            if out.took[p] {
                continue;
            }
            if let Some((o, name, button, hit)) = aimed(&mut self.near, view, &self.hidden, ray, REACH * input.scale) {
                if ray.clicks > 0 {
                    self.pressing[p] = true;
                    let (what, tx) = press(o, name, button);
                    (self.act)(what, tx);
                }
                let eye = input.head.pos;
                if input.draw_rays
                    && let Some(line) = ray_overlay(ray.origin, hit.point, eye, 0.002 * input.scale)
                {
                    out.overlays.push(line);
                }
                out.overlays.push(cursor_overlay(hit.point, eye, 0.012 * input.scale));
            }
            out.took[p] = self.pressing[p];
        }
    }

    /// The panel beside a hand that holds a file, and the save it offers.
    fn holding(&mut self, input: &UiInput, view: &FrameView, out: &mut UiOutput) {
        let Some((store, save)) = &self.take else { return };
        let files: HashSet<ObjectId> = (view.objects.having(ViewHas::flag(ViewFlags::HELD_LOCAL)).into_iter())
            .filter(|o| o.face.as_ref().is_some_and(|f| f.take.is_some()))
            .map(|o| o.id)
            .collect();
        let Some((id, hand)) = crate::artifact::held(view, &files) else {
            (self.panel, self.asked) = (None, None);
            return;
        };
        let face = view.object(id).and_then(|o| o.face.as_ref());
        let Some((name, file)) = face.and_then(|f| Some((f.take.clone()?, *f.shows.file()))) else { return };
        let Some(ray) = input.rays.iter().find(|r| r.pointer == hand).or(input.rays.iter().find(|r| r.pointer == 2))
        else {
            return;
        };
        let mut presses = input.turns;
        if input.draw_rays && ray.pointer == hand && !out.took[hand] {
            presses += ray.clicks;
            out.took[hand] |= ray.clicks > 0 || ray.pressed;
        }
        let program = media::can_run(&crate::files::safe_name(&name));
        let sure = self.asked.is_some_and(|(a, t)| a == id && input.now.secs_since(t) < SURE_FOR);
        if presses > 0 {
            if program && !sure {
                self.asked = Some((id, input.now));
            } else {
                self.asked = None;
                start_saving(&self.saved, id, &name, file, store, save);
            }
        }
        let asking = program && self.asked.is_some_and(|(a, t)| a == id && input.now.secs_since(t) < SURE_FOR);
        let result = self.saved.lock().unwrap_or_else(|e| e.into_inner()).clone().filter(|s| s.0 == id);
        let lines = match result {
            _ if asking => vec![
                "This is a program. Save it only if you trust who brought it.".into(),
                "Save it anyway: trigger, or R".into(),
            ],
            Some((_, None)) => vec!["Saving a copy...".into()],
            Some((_, Some(said))) => vec![said],
            None => vec!["Save a copy on your PC: trigger, or R".into()],
        };
        let spec = PanelSpec { left: true, title: Some(name.to_string()), buttons: Vec::new(), lines };
        let scale = PANEL_SCALE * input.scale;
        let aside = if hand == 0 { -ASIDE } else { ASIDE };
        let pose = crate::artifact::beside_hand(ray.origin, &input.head, ABOVE_HAND, aside, input.scale);
        let p = self.panel.get_or_insert_with(|| MenuPanel::new(spec.clone(), pose, scale));
        (p.spec, p.pose, p.scale) = (spec, pose, scale);
        out.overlays.push(p.overlay(None, None));
    }
}

impl Ui for MediaUi {
    fn frame(&mut self, input: &UiInput) -> UiOutput {
        let mut out = self.inner.as_mut().map(|u| u.frame(input)).unwrap_or_default();
        let Some(view) = &input.view else { return out };
        self.buttons(input, view, &mut out);
        self.holding(input, view, &mut out);
        out
    }
}

/// The button `ray` points at within `reach`, with nothing solid before it: its object and name, and where.
fn aimed<'a>(
    near: &mut Near,
    view: &'a FrameView,
    hidden: &Hidden,
    ray: &UiRay,
    reach: f64,
) -> Option<(&'a ViewObject, &'a str, CardButton, RayHit)> {
    let mut best: Option<(&ViewObject, &str, RayHit)> = None;
    let mut faces = Vec::new();
    near.follow(&view.objects);
    let ahead: Vec<&ViewObject> =
        near.along(ray.origin, ray.dir, reach).into_iter().filter_map(|id| view.object(id)).collect();
    for &o in &ahead {
        let Some(face) = o.face.as_ref().filter(|f| !hidden.hides(&f.by)) else { continue };
        let Shows::Card { name, playing: Some(_), .. } = &face.shows else { continue };
        faces.clear();
        faces_of(o, WorldPose::of(o), o.scale, false, &mut faces);
        for f in &faces {
            let hit = hit_quad(&f.pose, f.size.map(f64::from), ray.origin, ray.dir);
            if let Some(h) = hit.filter(|h| h.distance <= reach && best.is_none_or(|b| h.distance < b.2.distance)) {
                best = Some((o, name, h));
            }
        }
    }
    let (o, name, hit) = best?;
    let button = CardButton::at(hit.uv)?;
    let hidden = ahead.iter().any(|s| {
        s.id != o.id
            && s.appearance.is_some()
            && s.hand_of.is_none()
            && Target::of_object(s, WorldPose::of(s))
                .and_then(|t| t.entry(ray.origin, ray.dir))
                .is_some_and(|d| d < hit.distance - BEHIND)
    });
    (!hidden).then_some((o, name, button, hit))
}

/// The edit a press of `button` on `o`, named `name`, makes.
fn press(o: &ViewObject, name: &str, button: CardButton) -> (String, Transaction) {
    let playing = matches!(o.face.as_ref().map(|f| &f.shows), Some(Shows::Card { playing: Some(true), .. }));
    // At its end, play starts it again.
    let over = o.sound.as_ref().is_some_and(|s| match &s.generator {
        SoundGenerator::Clips(c) => !c.repeats && c.at_us >= c.lengths_us[0],
        SoundGenerator::DawnV8 { .. } => false,
    });
    let (what, fields) = match button {
        CardButton::Play if playing => ("Pause", json!({"Playback.playing": 0})),
        CardButton::Play if !over => ("Play", json!({"Playback.playing": 1})),
        CardButton::Play => ("Play", json!({"Playback.position": 0, "Playback.playing": 1})),
        CardButton::Restart => ("Restart", json!({"Playback.position": 0, "Playback.playing": 1})),
    };
    let what = format!("{what} {}", media::cut(name, media::MAX_NAME));
    let id = pe_seams::world_api::ObjectId::from(o.id).to_string();
    let ops = json!([{"op": "set", "id": id, "if_version": "any", "fields": fields}]);
    let tx = serde_json::from_value(json!({"label": what, "ops": ops})).expect("a press is a transaction");
    (what, tx)
}

/// Saves `file` as `name` on a thread of its own, one at a time, leaving what came of it in `saved`.
fn start_saving(saved: &Saved, id: ObjectId, name: &str, file: BlobRef, store: &MeshStore, save: &Save) {
    let mut now = saved.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(*now, Some((_, None))) {
        return;
    }
    *now = Some((id, None));
    drop(now);
    let (done, name, store, save) = (saved.clone(), name.to_string(), store.store(), save.clone());
    let run = move || {
        let r = store
            .ok_or_else(|| "no world is open".to_string())
            .and_then(|s| media::copy_out(&file.0.0, &name, &s, |n, fill| save(n, fill)));
        let said = match r {
            Ok(at) => format!("Saved: {}", place(&at)),
            Err(e) => format!("Not saved: {e}"),
        };
        *done.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, Some(said)));
    };
    if let Err(e) = std::thread::Builder::new().name("pe-copy-out".into()).spawn(run) {
        *saved.lock().unwrap_or_else(|e| e.into_inner()) = Some((id, Some(format!("Not saved: {e}"))));
    }
}

/// A saved copy's name and the folder it is in, without the rest of the path: the panel may be on a stream.
fn place(at: &Path) -> String {
    let part = |p: Option<&std::ffi::OsStr>| p.map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    format!("{} in {}", part(at.file_name()), part(at.parent().and_then(Path::file_name)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::DVec3;
    use pe_seams::view::{Appearance, Hand, Holder, ObjectClass, Shape, Sound, SoundClips};
    use pe_seams::{Face, FileKind, Hash, MemberKey, Offset, Pos};
    use pe_world::BlobStore;
    use pe_world::file::take_in;

    fn at(d: [f64; 3]) -> Pos {
        Pos::ORIGIN.checked_add(Offset(d)).unwrap()
    }

    fn obj(n: u128, d: [f64; 3], half: [f32; 3]) -> ViewObject {
        ViewObject {
            id: ObjectId::from_u128(n),
            class: ObjectClass::World,
            pos: at(d),
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
            shape: Some(Shape::Box { half_extents: half }),
            appearance: Some(Appearance {
                base_color: [0.5, 0.5, 0.5, 1.0],
                emissive: [0.0; 3],
                roughness: 0.5,
                metalness: 0.0,
                material: None,
            }),
            light: None,
            sound: None,
            face: None,
            radius: 0.2,
            hand_of: None,
            body_of: None,
            held_by: None,
            grip: None,
            fingers: None,
            flags: ViewFlags::default(),
            version: None,
        }
    }

    const BY: MemberKey = MemberKey([8; 32]);

    /// A song's card 2 m ahead, its front toward the player, at `at_us` of its 60 s.
    fn song(playing: bool, at_us: u64) -> ViewObject {
        let file = BlobRef(Hash([7; 32]));
        let name: Arc<str> = "song.ogg".into();
        let shows = Shows::Card { file, kind: FileKind::Sound, len: 9, name: name.clone(), playing: Some(playing) };
        let half = media::CARD_HALF;
        let clips = SoundClips {
            files: [file; SoundClips::MAX],
            lengths_us: [60_000_000; SoundClips::MAX],
            count: 1,
            gap_us: 0,
            repeats: false,
            playing,
            at_us,
            by: BY,
        };
        let sound =
            Sound { generator: SoundGenerator::Clips(Arc::new(clips)), spatial: true, seed: 0, gain: 1.0, radius: 2.0 };
        let face = Face { shows, size: [2.0 * half[0], 2.0 * half[1]], lift: half[2], take: Some(name), by: BY };
        ViewObject { face: Some(Arc::new(face)), sound: Some(sound), ..obj(1, [0.0, 0.0, -2.0], half) }
    }

    fn input(objects: Vec<ViewObject>, rays: Vec<UiRay>) -> UiInput {
        let clock = crate::clock::LocalClock::new(HostTime(0), pe_seams::SimRate::DEFAULT);
        let mut v = Arc::unwrap_or_clone(crate::standin::view_at(&clock, pe_seams::Frame(1)));
        v.objects = objects.into();
        UiInput {
            camera_parent: false,
            parent: WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY },
            now: HostTime(0),
            head: WorldPose { pos: Pos::ORIGIN, rot: glam::DQuat::IDENTITY },
            scale: 1.0,
            rays,
            toggled: false,
            wrist: None,
            draw_rays: false,
            view: Some(Arc::new(v)),
            turns: 0,
            typed: Vec::new(),
            keyboard: true,
        }
    }

    /// The mouse at `uv` of the song's card.
    fn mouse(uv: [f64; 2], clicks: u32) -> UiRay {
        let half = media::CARD_HALF.map(f64::from);
        let to = DVec3::new((uv[0] - 0.5) * 2.0 * half[0], (0.5 - uv[1]) * 2.0 * half[1], -2.0 + half[2]);
        UiRay { pointer: 2, origin: Pos::ORIGIN, dir: to.normalize(), pressed: clicks > 0, clicks }
    }

    const PLAY: [f64; 2] = [256.0 / 384.0, 126.0 / 512.0];
    const RESTART: [f64; 2] = [102.0 / 384.0, 126.0 / 512.0];
    const NAME: [f64; 2] = [0.5, 0.7];

    type Did = Arc<Mutex<Vec<(String, serde_json::Value)>>>;

    fn ui(take: Option<(MeshStore, Save)>) -> (MediaUi, Did) {
        let did = Did::default();
        let d = did.clone();
        let act = move |what: String, tx: Transaction| {
            let tx = serde_json::to_value(tx).unwrap();
            d.lock().unwrap().push((what, tx["ops"][0]["fields"].clone()));
        };
        (MediaUi::over(None, Box::new(act), Hidden::new(crate::settings::Settings::in_memory()), take), did)
    }

    #[test]
    fn a_press_on_the_card_plays_pauses_and_restarts() {
        for (song, uv, what, fields) in [
            (song(true, 5), PLAY, "Pause song.ogg", json!({"Playback.playing": 0})),
            (song(false, 5), PLAY, "Play song.ogg", json!({"Playback.playing": 1})),
            (song(false, 60_000_000), PLAY, "Play song.ogg", json!({"Playback.position": 0, "Playback.playing": 1})),
            (song(true, 5), RESTART, "Restart song.ogg", json!({"Playback.position": 0, "Playback.playing": 1})),
        ] {
            let (mut u, did) = ui(None);
            let out = u.frame(&input(vec![song], vec![mouse(uv, 1)]));
            assert!(out.took[2], "the press isn't also a grab");
            assert_eq!(*did.lock().unwrap(), [(what.to_string(), fields)]);
        }
    }

    /// Beside its buttons a card is an ordinary thing to grab, and a grab already held presses nothing.
    #[test]
    fn a_press_elsewhere_is_a_grab() {
        let (mut u, did) = ui(None);
        assert!(!u.frame(&input(vec![song(true, 5)], vec![mouse(NAME, 1)])).took[2]);
        let dragged = UiRay { clicks: 0, ..mouse(PLAY, 1) };
        assert!(!u.frame(&input(vec![song(true, 5)], vec![dragged])).took[2]);
        assert!(did.lock().unwrap().is_empty());
        // A press that began on a button stays the button's while it is held.
        assert!(u.frame(&input(vec![song(true, 5)], vec![mouse(PLAY, 1)])).took[2]);
        let slid = UiRay { clicks: 0, ..mouse(NAME, 1) };
        assert!(u.frame(&input(vec![song(true, 5)], vec![slid])).took[2]);
        assert!(!u.frame(&input(vec![song(true, 5)], vec![mouse(NAME, 0)])).took[2]);
        assert_eq!(did.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_button_behind_something_or_too_far_isn_t_pressed() {
        let (mut u, did) = ui(None);
        let wall = obj(2, [0.0, 0.0, -1.0], [1.0, 1.0, 0.05]);
        u.frame(&input(vec![song(true, 5), wall], vec![mouse(PLAY, 1)]));
        let mut far = song(true, 5);
        far.pos = at([0.0, 0.0, -REACH - 1.0]);
        let ahead = UiRay { dir: DVec3::new(0.025, 0.0508, -REACH - 1.0).normalize(), ..mouse(PLAY, 1) };
        u.frame(&input(vec![far], vec![ahead]));
        u.hidden.set(&BY, true).unwrap();
        u.frame(&input(vec![song(true, 5)], vec![mouse(PLAY, 1)]));
        assert!(did.lock().unwrap().is_empty(), "and none on a hidden person's blank card");
    }

    /// A press on an object with the longest name there is still makes a change pe-api takes.
    #[test]
    fn a_press_s_label_is_never_too_long() {
        let name = "é".repeat(127);
        for button in [CardButton::Play, CardButton::Restart] {
            let (what, _) = press(&song(true, 5), &name, button);
            assert!(what.len() <= pe_api::resolve::LABEL_MAX && what.ends_with('é'), "{} bytes", what.len());
        }
    }

    /// Holds `o` in the window's hand.
    fn held(o: ViewObject) -> Vec<ViewObject> {
        let me = MemberKey([3; 32]);
        let mut hand = obj(9, [0.2, -0.2, -0.5], [0.05; 3]);
        hand.hand_of = Some((me, Hand::Right));
        let held_by = Some(Holder { member: me, hand: hand.id });
        vec![hand, ViewObject { held_by, flags: ViewFlags::HELD_LOCAL, ..o }]
    }

    fn named(name: &str, file: BlobRef) -> ViewObject {
        let name: Arc<str> = name.into();
        let shows = Shows::Card { file, kind: FileKind::Other, len: 5, name: name.clone(), playing: None };
        let face = Face { shows, size: [0.15, 0.2], lift: 0.006, take: Some(name), by: BY };
        ViewObject { face: Some(Arc::new(face)), ..obj(1, [0.0, 0.0, -2.0], media::CARD_HALF) }
    }

    /// R while a file is held saves it as it is; a program is saved at the second press only.
    #[test]
    fn a_held_file_is_saved_and_a_program_asks_first() {
        let store = BlobStore::default();
        let (r, _) = take_in(&mut &b"hello"[..], &store).unwrap();
        let file = BlobRef(Hash(r.hash));
        let follow = MeshStore::default();
        follow.follow(&store);
        let dir = std::env::temp_dir().join(format!("pe-app-mediaui-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.clone();
        let save: Save = Arc::new(move |name, fill| {
            let p = d.join(name);
            fill(&mut std::fs::File::create(&p).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
            Ok(p)
        });
        let (mut u, _) = ui(Some((follow, save)));
        let mut frame = |o: &ViewObject, turns| {
            let i = UiInput { turns, ..input(held(o.clone()), vec![mouse(NAME, 0)]) };
            u.frame(&i);
            u.panel.as_ref().map(|p| p.spec.lines.join(" ")).unwrap_or_default()
        };
        let until = |frame: &mut dyn FnMut(&ViewObject, u32) -> String, o: &ViewObject, word: &str| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let said = frame(o, 0);
                if said.contains(word) {
                    return said;
                }
                assert!(std::time::Instant::now() < end, "{said}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let notes = named("notes.txt", file);
        assert!(frame(&notes, 0).contains("Save a copy"));
        frame(&notes, 1);
        assert!(until(&mut frame, &notes, "Saved").contains("notes.txt"));
        assert_eq!(std::fs::read(dir.join("notes.txt")).unwrap(), b"hello");

        let program = ViewObject { id: ObjectId::from_u128(4), ..named("setup.exe", file) };
        assert!(frame(&program, 1).contains("This is a program"));
        assert!(!dir.join("setup.exe").exists());
        frame(&program, 1);
        until(&mut frame, &program, "Saved");
        assert_eq!(std::fs::read(dir.join("setup.exe")).unwrap(), b"hello");
        // One whose copy's name, once cut, ends as a program's does.
        let cut = ViewObject {
            id: ObjectId::from_u128(6),
            ..named(&format!("{}.exe{}", "a".repeat(196), "x".repeat(14)), file)
        };
        assert!(frame(&cut, 1).contains("This is a program"));
        // One whose bytes aren't all here says so.
        let coming = ViewObject { id: ObjectId::from_u128(5), ..named("film.mkv", BlobRef(Hash([1; 32]))) };
        frame(&coming, 1);
        assert!(until(&mut frame, &coming, "Not saved").contains("hasn't arrived"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

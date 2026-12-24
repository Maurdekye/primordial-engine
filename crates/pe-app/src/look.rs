//! How the world looks on this machine (render.md 6): the home's misty white sky and fog, the white-void entry, and
//! the mesh blobs the renderer draws from. All of it is display only: nothing here is simulated, agreed or sent.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock, mpsc};

use pe_render::mesh::MeshSource;
use pe_render::present::WorldLook;
use pe_render::scene::Environment;

/// How long the white void takes to lift when a world is entered, in seconds of this machine's display time [I, to
/// judge in VR].
pub const REVEAL_SECS: f64 = 4.0;

/// The misty white, linear RGB: the sky, and the fog's colour (render.md 6) [I, tuned on captures].
pub const MIST: [f32; 3] = [0.80, 0.83, 0.86];

/// The fog's density per metre: half a surface's colour is left at about 60 m, none past about 150 m, so the home's
/// 1 km platform ends in mist, well inside the VR far plane [I, tuned on captures].
pub const FOG_DENSITY: f32 = 0.0139;

/// The home's sky, light and fog.
pub fn home_environment() -> Environment {
    Environment {
        sky: MIST,
        fog_density: FOG_DENSITY,
        // The mist scatters light into the shade: a brighter, cooler ambient than the dark default sky's.
        ambient: [0.34, 0.36, 0.40],
        ..Environment::default()
    }
}

/// The own look of a world on `preset`, or `None` for the home's, which every other world has. A function of the genesis
/// record's preset, so every member sees the same one, and nothing about it is agreed or sent.
pub fn of(preset: pe_world::preset::Preset) -> Option<WorldLook> {
    matches!(preset, pe_world::preset::Preset::Mercaz).then(mercaz)
}

/// The Mercaz at twilight, after its VRChat version: a dusky violet haze that hides the ends of the city from about
/// 300 m, a moon low in the north, and little light but the lamps'.
fn mercaz() -> WorldLook {
    WorldLook {
        environment: Environment {
            sky: [0.088, 0.068, 0.106],
            fog_density: 0.0045,
            // Warm, as the lamps' light is that the walls throw back: fitted to the VRChat version's shade, as the moon's is.
            ambient: [0.155, 0.138, 0.128],
            // The way the moon's light travels, and its colour.
            key_dir: [0.339, -0.4287, 0.8375],
            key_color: [0.34, 0.31, 0.43],
            shadow_extent: 40.0,
            ..Environment::default()
        },
        // White for 1.5 s, as the user set the VRChat version's.
        reveal_secs: 6.0,
    }
}

/// The blobs of the world being drawn, for the renderer's meshes: the simulation thread points it at each world's blob
/// store as it publishes ([`crate::sim::Sim::with_mesh_store`]), and the render thread reads a mesh's bytes from it the
/// first time it draws that mesh.
///
/// A hull is given as the surface of the hull the physics builds from it (`pe_physics::hull_blob_as_mesh_blob`), so an
/// imported object draws as what collides. Building one takes about 0.3 ms and an import can have 16, so a worker
/// builds them: until a hull is ready it is `None`, and the renderer draws its stand-in and asks again the next frame.
#[derive(Clone, Default)]
pub struct MeshStore(Arc<RwLock<Option<pe_world::BlobStore>>>, Arc<Mutex<Hulls>>);

/// A hull for the worker: its blob's hash and bytes.
type Hull = ([u8; 32], Arc<[u8]>);

/// The hull surfaces built so far, by blob hash; `None` while the worker has it.
type Built = HashMap<[u8; 32], Option<Arc<[u8]>>>;

#[derive(Default)]
struct Hulls {
    built: Arc<Mutex<Built>>,
    /// To the worker, started by the first hull; it ends when the store is dropped.
    work: Option<mpsc::Sender<Hull>>,
}

/// The most surfaces kept. The renderer has its own copy of what it draws, so past this they are all let go and built
/// again if asked for.
const MAX_HULLS: usize = 4096;

/// A hull's surface, or the blob itself when the hull can't be built: the renderer refuses it and draws the stand-in.
fn surface(hull: Arc<[u8]>) -> Arc<[u8]> {
    pe_physics::hull_blob_as_mesh_blob(&hull).map_or(hull, Into::into)
}

impl Hulls {
    fn surface(&mut self, hash: [u8; 32], hull: Arc<[u8]>) -> Option<Arc<[u8]>> {
        let mut built = self.built.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(b) = built.get(&hash) {
            return b.clone();
        }
        if built.len() >= MAX_HULLS {
            built.clear();
        }
        built.insert(hash, None);
        drop(built);
        let work = self.work.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel::<Hull>();
            let built = self.built.clone();
            let run = move || {
                for (hash, hull) in rx {
                    let made = surface(hull);
                    built.lock().unwrap_or_else(|e| e.into_inner()).insert(hash, Some(made));
                }
            };
            if let Err(e) = std::thread::Builder::new().name("pe-app hulls".into()).spawn(run) {
                crate::err!("pe-app: no thread to build hulls for drawing ({e}): they are built as they are drawn");
            }
            tx
        });
        // Without a worker the receiver is gone, and the hull comes back to be built here.
        let Err(mpsc::SendError((_, hull))) = work.send((hash, hull)) else { return None };
        let made = surface(hull);
        self.built.lock().unwrap_or_else(|e| e.into_inner()).insert(hash, Some(made.clone()));
        Some(made)
    }
}

impl MeshStore {
    /// Draw from `store` from now on.
    pub fn follow(&self, store: &pe_world::BlobStore) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Some(store.clone());
    }

    /// The store followed now, if one is.
    pub fn store(&self) -> Option<pe_world::BlobStore> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl MeshSource for MeshStore {
    fn mesh(&self, blob: &pe_seams::BlobRef) -> Option<Arc<[u8]>> {
        let g = self.0.read().unwrap_or_else(|e| e.into_inner());
        let bytes = g.as_ref()?.get_by_hash(&blob.0.0)?;
        drop(g);
        if !bytes.starts_with(&pe_physics::HULL_MAGIC) {
            return Some(bytes);
        }
        self.1.lock().unwrap_or_else(|e| e.into_inner()).surface(blob.0.0, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only The Mercaz has a look of its own: the home and the other worlds stay in the home's mist.
    #[test]
    fn only_the_mercaz_has_its_own_look() {
        use pe_world::preset::Preset;
        for p in [Preset::Home, Preset::Plane, Preset::Tower, Preset::Gym, Preset::BallPit { balls: 1 }] {
            assert_eq!(of(p), None, "{p:?}");
        }
        let l = of(Preset::Mercaz).expect("a look");
        assert!(l.environment.sky.iter().zip(MIST).all(|(own, mist)| *own < mist / 4.0), "dusk");
    }

    #[test]
    fn the_mesh_store_reads_the_followed_worlds_blobs() {
        let m = MeshStore::default();
        let store = pe_world::BlobStore::default();
        let r = store.put(b"PEM1 and the rest");
        let seam = pe_seams::BlobRef(pe_seams::Hash(r.hash));
        assert_eq!(m.mesh(&seam), None, "no world followed yet");
        m.follow(&store);
        assert_eq!(m.mesh(&seam).as_deref(), Some(&b"PEM1 and the rest"[..]));
        m.follow(&pe_world::BlobStore::default());
        assert_eq!(m.mesh(&seam), None, "a new world's store doesn't hold the old one's blobs");
    }

    /// A hull blob reaches the renderer as triangles it can read; before, it drew as the bounding stand-in.
    #[test]
    fn a_hull_blob_is_given_as_a_mesh() {
        let m = MeshStore::default();
        let store = pe_world::BlobStore::default();
        m.follow(&store);
        let mut hull = b"PEH1\x04\0\0\0".to_vec();
        for c in [[0.0f32; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].iter().flatten() {
            hull.extend_from_slice(&c.to_le_bytes());
        }
        let r = store.put(&hull);
        // Built off the render thread: not at the first ask, then there.
        let ready = |hash| {
            let blob = pe_seams::BlobRef(pe_seams::Hash(hash));
            assert_eq!(m.mesh(&blob), None, "the render thread doesn't wait for it");
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                if let Some(b) = m.mesh(&blob) {
                    return b;
                }
                assert!(std::time::Instant::now() < until, "never built");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        let bytes = ready(r.hash);
        let drawn = pe_render::mesh::read_mesh(&bytes).expect("a mesh the renderer reads");
        assert_eq!(drawn.positions.len(), 4 * 3, "a tetrahedron");
        // Outward: each face's normal points away from the middle.
        for (p, n) in drawn.positions.iter().zip(&drawn.normals) {
            let out: f32 = (0..3).map(|a| (p[a] - 0.25) * n[a]).sum();
            assert!(out > 0.0, "{p:?} {n:?}");
        }
        let bad = store.put(b"PEH1 broken");
        assert_eq!(ready(bad.hash)[..], b"PEH1 broken"[..], "the renderer refuses it");
    }

    /// A session's simulation points the mesh store at its world's blobs at its first publication, so a blob the
    /// world holds is the renderer's to draw.
    #[test]
    fn a_session_follows_its_worlds_blobs_from_the_first_view() {
        use pe_render::present::FrameSlot;
        use pe_seams::{Frame, FrameClock, HostTime, SimRate};

        let rate = SimRate::DEFAULT;
        let clock: Arc<dyn FrameClock> = Arc::new(crate::clock::LocalClock::new(HostTime(0), rate));
        let runner = Box::new(
            pe_replica::logic::LogicRunner::new(pe_logic::Settings::default(), pe_logic::run::RunSettings::default())
                .expect("a runner"),
        );
        let replica =
            crate::world::open_ball_pit(7, crate::world::DEV_MEMBER, rate, clock.clone(), runner).expect("the pit");
        let store = crate::api::snapshot_of(&*replica).expect("a pe-world replica").blob_store().clone();
        let r = store.put(b"PEM1 for the renderer");
        let seam = pe_seams::BlobRef(pe_seams::Hash(r.hash));
        let meshes = MeshStore::default();
        let mut sim = crate::sim::Sim::new(
            Box::new(crate::standin::SoloAgreement::new(pe_seams::LineId::origin())),
            replica,
            clock.clone(),
            Arc::new(FrameSlot::new()),
            crate::sim::Budget::new(rate),
        )
        .with_mesh_store(meshes.clone());
        assert_eq!(meshes.mesh(&seam), None, "nothing published yet");
        for f in 1..=3 {
            sim.tick(clock.host_time_of(Frame(f))).expect("ticked");
        }
        assert_eq!(meshes.mesh(&seam).as_deref(), Some(&b"PEM1 for the renderer"[..]));
    }
}

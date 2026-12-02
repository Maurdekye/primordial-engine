//! How the world looks on this machine (render.md 6): the home's misty white sky and fog, the white-void entry, and
//! the mesh blobs the renderer draws from. All of it is display only: nothing here is simulated, agreed or sent.

use std::sync::{Arc, RwLock};

use pe_render::mesh::MeshSource;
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

/// The blobs of the world being drawn, for the renderer's meshes: the simulation thread points it at each world's
/// blob store as it publishes ([`crate::sim::Sim::with_mesh_store`]), and the render thread reads a mesh's bytes from
/// it the first time it draws that mesh.
#[derive(Clone, Default)]
pub struct MeshStore(Arc<RwLock<Option<pe_world::BlobStore>>>);

impl MeshStore {
    /// Draw from `store` from now on.
    pub fn follow(&self, store: &pe_world::BlobStore) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Some(store.clone());
    }
}

impl MeshSource for MeshStore {
    fn mesh(&self, blob: &pe_seams::BlobRef) -> Option<Arc<[u8]>> {
        let g = self.0.read().unwrap_or_else(|e| e.into_inner());
        g.as_ref()?.get_by_hash(&blob.0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

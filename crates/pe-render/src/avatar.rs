//! The player avatar's asset (render.md 8.5): the fox, as scripts/avatar_pea.py converts it from the default avatar's
//! GLB (@fox-astra's Fox 02, its palettes as material variants) into one PEA1 blob (data/avatar/fox.pea, compiled
//! in). One skinned mesh, one skeleton (pe-anim), and a material per slot per palette; a slot is the faces of one of
//! the GLB's primitives (fur, mantle, eyes...).
//!
//! Display only: nothing here changes what the simulation computes.

use pe_anim::{Clip, Event, Interp, Keys, Mat4, Skeleton, Track, Transform};
use std::sync::OnceLock;

/// The fox, as converted (scripts/avatar_pea.py).
pub const FOX_PEA: &[u8] = include_bytes!("../data/avatar/fox.pea");

/// One skinned vertex: position and normal in the bind pose, four joints and their weights, and its slot.
#[derive(Clone, Copy, Debug, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct SkinVertex {
    pub pos: [f32; 3],
    pub normal: [f32; 3],
    pub joints: [u8; 4],
    pub weights: [f32; 4],
    /// The slot, then three zero bytes.
    pub slot: [u8; 4],
}

/// A parsed avatar.
#[derive(Clone, Debug)]
pub struct AvatarAsset {
    pub skeleton: Skeleton,
    pub vertices: Vec<SkinVertex>,
    pub indices: Vec<u16>,
    /// Each slot's name: its material ("Mantle").
    pub slots: Vec<String>,
    /// Each palette's name and its material per slot.
    pub palettes: Vec<(String, Vec<SlotMaterial>)>,
    /// The clips (@world-fable's: idle, walk, jump_start, jump_air, jump_land, run), each with whether it loops.
    pub clips: Vec<(Clip, bool)>,
}

/// One slot's material in one palette (glTF's metallic-roughness factors; the fox has no textures).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotMaterial {
    /// Base colour, linear RGBA.
    pub base: [f32; 4],
    /// Emitted light, linear RGB (the eyes).
    pub emissive: [f32; 3],
    pub roughness: f32,
    pub metalness: f32,
}

/// Footfall events in a clip (scripts/avatar_pea.py, from the clip's contacts).
pub const LEFT_DOWN: u32 = 1;
pub const LEFT_UP: u32 = 2;
pub const RIGHT_DOWN: u32 = 3;
pub const RIGHT_UP: u32 = 4;

/// Why a PEA1 blob was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AvatarError {
    /// Not a PEA1 blob of version 3.
    Header,
    /// The blob ends early or has bytes left over.
    Length,
    /// A name is not UTF-8.
    Name,
    /// The skeleton is malformed (pe-anim's check).
    Skeleton(pe_anim::SkeletonError),
    /// A vertex names a joint or a slot that doesn't exist, or a weight or position is not finite.
    Vertex(usize),
    /// An index past the vertices, or a count not a multiple of three.
    Index,
    /// A clip is malformed: an unknown channel or interpolation, or pe-anim's check refused it.
    Clip(String),
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], AvatarError> {
        if self.0.len() < n {
            return Err(AvatarError::Length);
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8, AvatarError> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, AvatarError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<usize, AvatarError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()) as usize)
    }
    fn f32s<const N: usize>(&mut self) -> Result<[f32; N], AvatarError> {
        let b = self.take(4 * N)?;
        Ok(std::array::from_fn(|i| f32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap())))
    }
    fn name(&mut self) -> Result<String, AvatarError> {
        let n = self.u8()? as usize;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| AvatarError::Name)
    }
}

impl AvatarAsset {
    /// Parse a PEA1 blob (the format is scripts/avatar_pea.py's docstring).
    pub fn parse(bytes: &[u8]) -> Result<AvatarAsset, AvatarError> {
        let mut r = Reader(bytes);
        if r.take(4)? != b"PEA1" || r.u32()? != 3 {
            return Err(AvatarError::Header);
        }
        let joints = r.u32()?;
        let (mut names, mut parents, mut rest, mut inverse_bind) = (vec![], vec![], vec![], vec![]);
        for _ in 0..joints {
            parents.push(r.u16()?);
            names.push(r.name()?);
            let (t, q, s) = (r.f32s::<3>()?, r.f32s::<4>()?, r.f32s::<3>()?);
            rest.push(Transform { t, r: q, s });
            let m = r.f32s::<16>()?;
            let ib: Mat4 = std::array::from_fn(|c| std::array::from_fn(|row| m[4 * c + row]));
            inverse_bind.push(ib);
        }
        let skeleton = Skeleton::new(names, parents, rest, inverse_bind).map_err(AvatarError::Skeleton)?;
        let nv = r.u32()?;
        let vbytes = r.take(nv * std::mem::size_of::<SkinVertex>())?;
        let vertices: Vec<SkinVertex> = bytemuck::pod_collect_to_vec(vbytes);
        let ni = r.u32()?;
        let indices: Vec<u16> = bytemuck::pod_collect_to_vec(r.take(2 * ni)?);
        let nslots = r.u32()?;
        let slots = (0..nslots).map(|_| r.name()).collect::<Result<Vec<_>, _>>()?;
        let np = r.u32()?;
        let mut palettes = Vec::with_capacity(np);
        for _ in 0..np {
            let name = r.name()?;
            let mut materials = Vec::with_capacity(nslots);
            for _ in 0..nslots {
                let (base, emissive, [roughness, metalness]) = (r.f32s::<4>()?, r.f32s::<3>()?, r.f32s::<2>()?);
                materials.push(SlotMaterial { base, emissive, roughness, metalness });
            }
            palettes.push((name, materials));
        }
        let nclips = r.u32()?;
        let mut clips = Vec::with_capacity(nclips);
        for _ in 0..nclips {
            let name = r.name()?;
            let duration = r.f32s::<1>()?[0];
            let looping = r.u8()? != 0;
            let mut tracks: Vec<Track> = Vec::new();
            for _ in 0..r.u32()? {
                let joint = r.u16()?;
                let (channel, interp) = (r.u8()?, r.u8()?);
                let n = r.u32()?;
                let interp = match interp {
                    0 => Interp::Step,
                    1 => Interp::Linear,
                    _ => return Err(AvatarError::Clip(name)),
                };
                let times = (0..n).map(|_| r.f32s::<1>().map(|t| t[0])).collect::<Result<Vec<_>, _>>()?;
                // One track per joint: the channels of a joint gather into it.
                let at = match tracks.iter().position(|t| t.joint == joint) {
                    Some(i) => i,
                    None => {
                        tracks.push(Track { joint, translation: None, rotation: None, scale: None });
                        tracks.len() - 1
                    }
                };
                let t = &mut tracks[at];
                match channel {
                    0 => {
                        t.translation = Some(Keys {
                            times,
                            values: (0..n).map(|_| r.f32s::<3>()).collect::<Result<_, _>>()?,
                            interp,
                        })
                    }
                    1 => {
                        t.rotation = Some(Keys {
                            times,
                            values: (0..n).map(|_| r.f32s::<4>()).collect::<Result<_, _>>()?,
                            interp,
                        })
                    }
                    2 => {
                        t.scale = Some(Keys {
                            times,
                            values: (0..n).map(|_| r.f32s::<3>()).collect::<Result<_, _>>()?,
                            interp,
                        })
                    }
                    _ => return Err(AvatarError::Clip(name)),
                }
            }
            let mut events = Vec::new();
            for _ in 0..r.u32()? {
                let time = r.f32s::<1>()?[0];
                events.push(Event::new(time, r.u32()? as u32));
            }
            events.sort_by(|a, b| a.time().total_cmp(&b.time()).then(a.id.cmp(&b.id)));
            let clip = Clip { name: name.clone(), duration, tracks, events };
            clip.validate(joints).map_err(|_| AvatarError::Clip(name))?;
            clips.push((clip, looping));
        }
        if !r.0.is_empty() {
            return Err(AvatarError::Length);
        }
        for (i, v) in vertices.iter().enumerate() {
            let ok = v.joints.iter().all(|&j| (j as usize) < joints)
                && (v.slot[0] as usize) < nslots
                && v.pos.iter().chain(&v.normal).chain(&v.weights).all(|x| x.is_finite());
            if !ok {
                return Err(AvatarError::Vertex(i));
            }
        }
        if ni % 3 != 0 || indices.iter().any(|&i| i as usize >= nv) {
            return Err(AvatarError::Index);
        }
        Ok(AvatarAsset { skeleton, vertices, indices, slots, palettes, clips })
    }

    /// The clip named `name`, and whether it loops.
    pub fn clip(&self, name: &str) -> Option<&(Clip, bool)> {
        self.clips.iter().find(|(c, _)| c.name == name)
    }

    /// The fox, parsed once.
    pub fn fox() -> &'static AvatarAsset {
        static FOX: OnceLock<AvatarAsset> = OnceLock::new();
        FOX.get_or_init(|| AvatarAsset::parse(FOX_PEA).expect("the compiled-in fox parses (a test checks it)"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fox_parses_with_its_counts_and_its_rest_pose_skins_to_the_identity() {
        let fox = AvatarAsset::parse(FOX_PEA).unwrap();
        assert_eq!(fox.skeleton.len(), 68);
        assert_eq!(fox.indices.len(), 3 * 6034);
        let palettes: Vec<_> = fox.palettes.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(palettes, ["lapis", "chalk", "ember", "cypress", "lagoon", "amethyst", "sunstone"]);
        assert_eq!(fox.slots, ["Fur", "Mantle", "Lining", "Fold", "Hollow", "Ink", "Pad", "Ivory", "Clasp", "Eye"]);
        // Only the eyes emit, in every palette; the clasp is metal (Fox 02's notes).
        let (eye, clasp) = (9, 8);
        for (name, m) in &fox.palettes {
            for (k, s) in m.iter().enumerate() {
                assert_eq!(s.emissive != [0.0; 3], k == eye, "{name} slot {k}: {s:?}");
            }
            assert!(m[clasp].metalness > 0.0, "{name}: {:?}", m[clasp]);
        }
        assert!(fox.skeleton.find("hips").is_some() && fox.skeleton.find("head").is_some());
        // At rest, each joint's model transform undoes its inverse bind: the skin matrices are the identity, so the
        // skeleton's rest transforms and the inverse binds came through the conversion consistently.
        let mut model = Vec::new();
        fox.skeleton.model(&fox.skeleton.rest_pose(), &mut model);
        let mut skin = Vec::new();
        fox.skeleton.skin(&model, &mut skin);
        let worst = skin
            .iter()
            .flat_map(|m| (0..4).flat_map(move |c| (0..4).map(move |r| (m[c][r] - f32::from(c == r)).abs())))
            .fold(0.0f32, f32::max);
        assert!(worst < 1e-4, "rest skin off the identity by {worst}");
        // Its height: the ear tips at about 1.81 m (the avatar's notes).
        let top = fox.vertices.iter().map(|v| v.pos[1]).fold(f32::MIN, f32::max);
        assert!((1.75..1.87).contains(&top), "top {top}");
        // The clips, as authored for Fox 02 (the blob is converted from its animated GLB).
        let names: Vec<_> = fox.clips.iter().map(|(c, l)| (c.name.as_str(), c.duration, *l)).collect();
        assert_eq!(
            names,
            [
                ("idle", 4.0, true),
                ("walk", 1.0, true),
                ("jump_start", 0.2, false),
                ("jump_air", 1.0, true),
                ("jump_land", 0.4, false),
                ("run", 0.6, true),
            ]
            .map(|(n, d, l)| (n, d as f32, l))
        );
        let walk = &fox.clip("walk").unwrap().0;
        assert_eq!(walk.tracks.len(), 35, "hips translation + rotation share a track: 35 joints");
        assert_eq!(walk.events.iter().map(|e| e.id).collect::<Vec<_>>(), [LEFT_DOWN, RIGHT_UP, RIGHT_DOWN, LEFT_UP]);
        // Weights sum to one.
        assert!(fox.vertices.iter().all(|v| (v.weights.iter().sum::<f32>() - 1.0).abs() < 1e-3));
    }

    #[test]
    fn a_truncated_or_altered_blob_is_refused() {
        assert_eq!(AvatarAsset::parse(&FOX_PEA[..FOX_PEA.len() - 1]).unwrap_err(), AvatarError::Length);
        assert_eq!(AvatarAsset::parse(b"PEA2").unwrap_err(), AvatarError::Header);
        assert_eq!(AvatarAsset::parse(b"PEA1").unwrap_err(), AvatarError::Length);
        assert_eq!(AvatarAsset::parse(&[b'P', b'E', b'A', b'1', 1, 0, 0, 0]).unwrap_err(), AvatarError::Header);
        let mut b = FOX_PEA.to_vec();
        b.push(0);
        assert_eq!(AvatarAsset::parse(&b).unwrap_err(), AvatarError::Length);
    }
}

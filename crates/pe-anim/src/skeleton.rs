//! A skeleton: joints in parent-before-child order, each with its rest local transform and its inverse bind matrix
//! (column-major, as glTF stores it). A pose is one local transform per joint ([`Pose`]).

use crate::math::{Mat4, Transform, mat4_mul};

/// No parent: a root joint.
pub const NO_PARENT: u16 = u16::MAX;

/// A skeleton. Built only through [`Skeleton::new`], which checks the order and the lengths.
#[derive(Clone, Debug, PartialEq)]
pub struct Skeleton {
    names: Vec<String>,
    parents: Vec<u16>,
    rest: Vec<Transform>,
    inverse_bind: Vec<Mat4>,
}

/// Why a skeleton was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkeletonError {
    /// The joint lists differ in length, or there are more than `u16::MAX - 1` joints.
    Lengths,
    /// Joint `0` names a parent that is not before it.
    Order(usize),
    /// Two joints share a name.
    DuplicateName(String),
}

impl Skeleton {
    pub fn new(
        names: Vec<String>,
        parents: Vec<u16>,
        rest: Vec<Transform>,
        inverse_bind: Vec<Mat4>,
    ) -> Result<Skeleton, SkeletonError> {
        let n = names.len();
        if parents.len() != n || rest.len() != n || inverse_bind.len() != n || n >= NO_PARENT as usize {
            return Err(SkeletonError::Lengths);
        }
        for (i, &p) in parents.iter().enumerate() {
            if p != NO_PARENT && p as usize >= i {
                return Err(SkeletonError::Order(i));
            }
        }
        let mut sorted: Vec<&String> = names.iter().collect();
        sorted.sort();
        if let Some(w) = sorted.windows(2).find(|w| w[0] == w[1]) {
            return Err(SkeletonError::DuplicateName(w[0].clone()));
        }
        Ok(Skeleton { names, parents, rest, inverse_bind })
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
    pub fn names(&self) -> &[String] {
        &self.names
    }
    /// Joint `i`'s parent, `None` for a root.
    pub fn parent(&self, i: usize) -> Option<usize> {
        let p = self.parents[i];
        (p != NO_PARENT).then_some(p as usize)
    }
    pub fn rest(&self) -> &[Transform] {
        &self.rest
    }
    pub fn inverse_bind(&self) -> &[Mat4] {
        &self.inverse_bind
    }
    /// The joint named `name`.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n == name)
    }

    /// The rest pose.
    pub fn rest_pose(&self) -> Pose {
        Pose(self.rest.clone())
    }

    /// Each joint's model-space transform (relative to the skeleton's root space) for a local pose.
    pub fn model(&self, pose: &Pose, out: &mut Vec<Transform>) {
        out.clear();
        for (i, local) in pose.0.iter().enumerate() {
            let m = match self.parent(i) {
                Some(p) => out[p].mul(local),
                None => *local,
            };
            out.push(m);
        }
    }

    /// The skinning matrices: model × inverse bind, per joint.
    pub fn skin(&self, model: &[Transform], out: &mut Vec<Mat4>) {
        out.clear();
        out.extend(model.iter().zip(&self.inverse_bind).map(|(m, ib)| mat4_mul(&m.to_mat4(), ib)));
    }
}

/// One local transform per joint of a skeleton.
#[derive(Clone, Debug, PartialEq)]
pub struct Pose(pub Vec<Transform>);

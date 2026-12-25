//! What a link field takes (world-model.md 3.6a), as the author's machine says and checks it: the forms its value has,
//! for refusals and for `schema`, and whether a file is of the kind the field names. No other machine checks it again,
//! since some don't have the bytes yet when the edit applies.

use pe_mesh::Kind;
use pe_sim::{FieldDesc, LinkType};
use pe_world::BlobRef;
use pe_world::components::{BuiltinMesh, file_kind};

/// The built-in meshes by the name the API gives them.
const BUILTIN: [(&str, BuiltinMesh); 4] = [
    ("box", BuiltinMesh::Box),
    ("sphere", BuiltinMesh::Sphere),
    ("capsule", BuiltinMesh::Capsule),
    ("flat", BuiltinMesh::Flat),
];

pub(crate) fn builtin(name: &str) -> Option<BuiltinMesh> {
    BUILTIN.iter().find(|b| b.0 == name).map(|b| b.1)
}

/// The name of the built-in mesh `r` names, if it names one.
pub(crate) fn builtin_name(r: &BlobRef) -> Option<&'static str> {
    let m = BuiltinMesh::named(r)?;
    BUILTIN.iter().find(|b| b.1 == m).map(|b| b.0)
}

/// How the value of a link to an object is given, and which component the object needs, if the field says.
pub(crate) fn object_forms(f: &FieldDesc) -> String {
    let with = f.link.map_or_else(String::new, |t| format!(" with a {}", t.name()));
    format!("the id (o:...) of an object{with}, the $name of one this change makes, or null")
}

/// How the value of a link to a file or a mesh is given: what it takes, if the field says, and the forms.
pub(crate) fn blob_forms(f: &FieldDesc) -> String {
    let takes = f.link.map_or_else(String::new, |t| format!("a {}: ", t.name()));
    let builtin = match f.link {
        Some(LinkType::Mesh) => "\"box\", \"sphere\", \"capsule\", \"flat\", ",
        _ => "",
    };
    format!(
        "{takes}{builtin}{{\"bytes\": base64}}, {{\"hash\": hex, \"len\": n}} for a blob this machine holds, or null"
    )
}

/// Why a file or mesh that starts with `head` (its first 12 bytes at least, if it has them) isn't what a link of type
/// `t` takes; `None` if it is.
pub(crate) fn wrong_kind(t: LinkType, head: &[u8]) -> Option<String> {
    let (mesh, file) = (Kind::of(head), pe_world::file::kind_of(head));
    let fits = match t {
        LinkType::Mesh => mesh.is_some(),
        LinkType::CollisionMesh => matches!(mesh, Some(Kind::Collision | Kind::Hull)),
        LinkType::Texture2D => file == file_kind::PICTURE,
        LinkType::Sound => file == file_kind::SOUND,
        // Not files' types: such a field is an `ObjectRef`, or a hash.
        LinkType::File | LinkType::Material | LinkType::Shader => true,
    };
    let is = match (mesh, file) {
        (Some(Kind::Display), _) => "a mesh that is only drawn",
        (Some(Kind::Collision), _) => "a collision mesh",
        (Some(Kind::Hull), _) => "a hull",
        (None, file_kind::PICTURE) => "a picture",
        (None, file_kind::SOUND) => "a sound",
        (None, file_kind::VIDEO) => "a video",
        _ => "not a mesh, picture, sound or video this build knows",
    };
    (!fits).then(|| format!("takes a {}, and this is {is}", t.name()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_takes_only_its_own_kind_of_file() {
        use LinkType::{CollisionMesh, File, Mesh, Sound, Texture2D};
        let png: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\0";
        let flac: &[u8] = b"fLaC\0\0\0\0\0\0\0\0";
        let film: &[u8] = b"\x1a\x45\xdf\xa3\0\0\0\0\0\0\0\0";
        for (head, takes) in [
            (&pe_mesh::DISPLAY_MAGIC[..], &[Mesh, File][..]),
            (&pe_mesh::COLLISION_MAGIC, &[Mesh, CollisionMesh, File]),
            (&pe_mesh::HULL_MAGIC, &[Mesh, CollisionMesh, File]),
            (png, &[Texture2D, File]),
            (flac, &[Sound, File]),
            (film, &[File]),
            (b"", &[File]),
        ] {
            for t in [Mesh, CollisionMesh, Texture2D, Sound, File] {
                assert_eq!(wrong_kind(t, head).is_none(), takes.contains(&t), "{t:?} {head:?}");
            }
        }
        assert_eq!(wrong_kind(Texture2D, flac).as_deref(), Some("takes a Texture2D, and this is a sound"));
        for (name, m) in BUILTIN {
            assert_eq!((builtin(name), builtin_name(&m.blob())), (Some(m), Some(name)));
        }
        assert_eq!(builtin_name(&BlobRef::of(png)), None);
    }
}

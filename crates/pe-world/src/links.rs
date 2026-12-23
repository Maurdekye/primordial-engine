//! Links between objects (world-model.md 3.2): the `ObjectRef` fields of a component's row. One that names an object that
//! is gone counts as empty, and works again if the object comes back.
//!
//! A row's bytes can't say "the object this change makes", so an edit sets such a link with its own operation
//! ([`crate::edit::Op::SetLink`]). A copy points its links at the copy's own objects: every path that copies objects goes
//! through [`relink`].

use pe_core::ObjectId;
use pe_sim::{ComponentDesc, FieldKind, LinkType};

/// The bytes of one link.
pub(crate) const LINK: usize = 16;

/// Where each link sits in a row of `desc`, in the row's order, and what it takes.
fn places(desc: &ComponentDesc) -> impl Iterator<Item = (std::ops::Range<usize>, Option<LinkType>)> + '_ {
    desc.fields().iter().filter(|f| f.kind == FieldKind::ObjectRef).flat_map(|f| {
        (0..f.count as usize).map(move |k| {
            let at = f.offset as usize + k * LINK;
            (at..at + LINK, f.link)
        })
    })
}

/// The objects a row of `desc` links to, empty links left out.
pub fn links<'a>(desc: &'a ComponentDesc, row: &'a [u8]) -> impl Iterator<Item = ObjectId> + 'a {
    typed(desc, row).map(|l| l.0)
}

/// [`links`], each with what its field takes.
pub(crate) fn typed<'a>(
    desc: &'a ComponentDesc,
    row: &'a [u8],
) -> impl Iterator<Item = (ObjectId, Option<LinkType>)> + 'a {
    places(desc)
        .filter_map(|(at, t)| Some((bytemuck::try_pod_read_unaligned::<ObjectId>(row.get(at)?).ok()?.some()?, t)))
}

/// Points each link of a row of `desc` at `to` of what it names; an empty one stays empty.
pub fn relink(desc: &ComponentDesc, row: &mut [u8], to: impl Fn(ObjectId) -> ObjectId) {
    for (at, _) in places(desc) {
        let Some(b) = row.get_mut(at) else { continue };
        if let Some(id) = bytemuck::try_pod_read_unaligned::<ObjectId>(b).ok().and_then(ObjectId::some) {
            b.copy_from_slice(bytemuck::bytes_of(&to(id)));
        }
    }
}

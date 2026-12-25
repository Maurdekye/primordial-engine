//! How deep a text is nested. Both naga and the drivers' compilers go down it by calling themselves, so there is a limit.
//! None of this does.

use naga::{Arena, Block, Expression, Function, Handle, ImageQuery, SampleLevel, Span, Statement, TypeInner};

type Kids = Vec<Handle<Expression>>;

/// What an expression is made of, or `None` for one that a material's shader can't use.
pub(crate) fn kids(e: &Expression) -> Option<Kids> {
    let all = |some: &[Option<Handle<Expression>>]| some.iter().flatten().copied().collect::<Kids>();
    Some(match e {
        Expression::Literal(_)
        | Expression::Constant(_)
        | Expression::ZeroValue(_)
        | Expression::FunctionArgument(_)
        | Expression::GlobalVariable(_)
        | Expression::LocalVariable(_)
        | Expression::CallResult(_) => Kids::new(),
        Expression::Compose { components, .. } => components.clone(),
        Expression::Access { base, index } => vec![*base, *index],
        Expression::AccessIndex { base, .. } => vec![*base],
        Expression::Splat { value, .. } => vec![*value],
        Expression::Swizzle { vector, .. } => vec![*vector],
        Expression::Load { pointer } => vec![*pointer],
        Expression::ImageSample { image, sampler, coordinate, array_index, offset, level, depth_ref, .. } => {
            let (a, b) = match *level {
                SampleLevel::Auto | SampleLevel::Zero => (None, None),
                SampleLevel::Exact(a) | SampleLevel::Bias(a) => (Some(a), None),
                SampleLevel::Gradient { x, y } => (Some(x), Some(y)),
            };
            all(&[Some(*image), Some(*sampler), Some(*coordinate), *array_index, *offset, *depth_ref, a, b])
        }
        Expression::ImageLoad { image, coordinate, array_index, sample, level } => {
            all(&[Some(*image), Some(*coordinate), *array_index, *sample, *level])
        }
        Expression::ImageQuery { image, query } => match query {
            ImageQuery::Size { level } => all(&[Some(*image), *level]),
            _ => vec![*image],
        },
        Expression::Unary { expr, .. } | Expression::Derivative { expr, .. } | Expression::As { expr, .. } => {
            vec![*expr]
        }
        Expression::Binary { left, right, .. } => vec![*left, *right],
        Expression::Select { condition, accept, reject } => vec![*condition, *accept, *reject],
        Expression::Relational { argument, .. } => vec![*argument],
        Expression::Math { arg, arg1, arg2, arg3, .. } => all(&[Some(*arg), *arg1, *arg2, *arg3]),
        // Buffers without an end, atomics, rays, and what compares pixels of other groups.
        _ => return None,
    })
}

/// The first expression that is more than `most` deep. `named`: those with a name of their own, which are written out by
/// themselves, so depth starts again from them.
fn too_deep(all: &Arena<Expression>, named: impl Fn(Handle<Expression>) -> bool, most: u32) -> Option<Span> {
    // A part always comes before what it is a part of.
    let mut depth: Vec<u32> = Vec::with_capacity(all.len());
    for (h, e) in all.iter() {
        let d = kids(e).unwrap_or_default().iter().map(|k| depth[k.index()]).max().unwrap_or(0) + 1;
        if d > most {
            return Some(all.get_span(h));
        }
        depth.push(if named(h) { 0 } else { d });
    }
    None
}

/// How many expressions naga makes when it copies each of these, by its index: the parts, and each thing that holds some.
pub(crate) fn weights(all: &Arena<Expression>) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::with_capacity(all.len());
    for (_, e) in all.iter() {
        out.push(kids(e).unwrap_or_default().iter().map(|k| out[k.index()]).fold(1, u32::saturating_add));
    }
    out
}

/// The first type that is more than `most` deep: arrays and structs within each other.
fn type_too_deep(m: &naga::Module, most: u32) -> Option<Span> {
    let mut depth: Vec<u32> = Vec::with_capacity(m.types.len());
    for (h, t) in m.types.iter() {
        // A type only names those before it.
        let within = match &t.inner {
            TypeInner::Array { base, .. } | TypeInner::Pointer { base, .. } => depth[base.index()],
            TypeInner::Struct { members, .. } => members.iter().map(|m| depth[m.ty.index()]).max().unwrap_or(0),
            _ => 0,
        };
        if within >= most {
            return Some(m.types.get_span(h));
        }
        depth.push(within + 1);
    }
    None
}

/// Where the module is nested more than `most` deep, if it is anywhere.
pub(crate) fn deepest(m: &naga::Module, most: u32) -> Option<Span> {
    let in_function = |f: &Function| {
        too_deep(&f.expressions, |h| f.named_expressions.contains_key(&h), most)
            .or_else(|| block_too_deep(&f.body, most))
    };
    let outside = type_too_deep(m, most).or_else(|| too_deep(&m.global_expressions, |_| false, most));
    outside.or_else(|| m.functions.iter().find_map(|(_, f)| in_function(f)))
}

fn block_too_deep(b: &Block, most: u32) -> Option<Span> {
    let mut open = vec![(b, 1)];
    while let Some((b, d)) = open.pop() {
        for (s, span) in b.span_iter() {
            let within: Vec<&Block> = match s {
                Statement::Block(b) => vec![b],
                Statement::If { accept, reject, .. } => vec![accept, reject],
                Statement::Switch { cases, .. } => cases.iter().map(|c| &c.body).collect(),
                Statement::Loop { body, continuing, .. } => vec![body, continuing],
                _ => continue,
            };
            if d >= most {
                return Some(*span);
            }
            open.extend(within.into_iter().map(|b| (b, d + 1)));
        }
    }
    None
}

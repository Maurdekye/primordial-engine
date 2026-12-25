//! What an author's text costs, and the budget that ends its loops.
//!
//! - **A price** stands for the time a graphics card takes, roughly: 1 for adding two numbers or vectors, and 1 for every
//!   four numbers that are copied, so that a large array costs what it is. An image read has the price of one that no
//!   cache holds, since an author can make every one like that.
//! - **Text without a loop** has a known price, and [`crate::MOST_ONCE`] is the most it may have.
//! - **A loop** pays for each turn before it takes it, out of what the whole pixel has left (`pe_left` in the helpers). When
//!   that is used up, every loop ends at its next turn, and the rest of the text runs through once. Nothing returns early:
//!   a card works out pixels in groups of four, and what compares neighbours (a plain image read, a derivative) needs all
//!   four to be at the same place.

use std::collections::BTreeSet;

use naga::{
    BinaryOperator, Block, Expression, Function, GlobalVariable, Handle, Literal, MathFunction, SampleLevel, Span,
    Statement,
};

use crate::depth::kids;

/// What reading an image once costs [I, to be measured]: a pixel has some 300 reads.
const IMAGE_READ: u32 = 300;
/// How many reads one with given gradients may be: as many as the samplers take along a surface seen from the side.
const ALONG: u32 = 8;
/// What dividing whole numbers costs, for each: a card has no instruction for it and works it out bit by bit.
const WHOLE_DIVISION: u32 = 30;

/// What is known of each expression of a function, by its index, and what the function takes to be called: filling its own
/// variables.
pub(crate) struct Sizes {
    /// How many numbers it has.
    pub numbers: Vec<u32>,
    /// Whether they are whole numbers.
    pub whole: Vec<bool>,
    pub own: u32,
}

impl Sizes {
    /// What copying a value costs.
    fn copied(&self, e: Handle<Expression>) -> u32 {
        self.numbers[e.index()].div_ceil(4).max(1)
    }
}

fn of_expression(h: Handle<Expression>, f: &Function, sizes: &Sizes) -> u32 {
    match &f.expressions[h] {
        Expression::Literal(_)
        | Expression::Constant(_)
        | Expression::ZeroValue(_)
        | Expression::FunctionArgument(_)
        | Expression::GlobalVariable(_)
        | Expression::LocalVariable(_)
        | Expression::CallResult(_) => 0,
        // A plain read can be as many too, but not in a loop.
        Expression::ImageSample { level: SampleLevel::Gradient { .. }, .. } => IMAGE_READ * ALONG,
        Expression::ImageSample { .. } | Expression::ImageLoad { .. } => IMAGE_READ,
        Expression::Binary { op: BinaryOperator::Divide | BinaryOperator::Modulo, .. } if sizes.whole[h.index()] => {
            sizes.numbers[h.index()].saturating_mul(WHOLE_DIVISION)
        }
        Expression::Binary { op: BinaryOperator::Divide | BinaryOperator::Modulo, .. } => 4,
        // Of two matrices, each column with each.
        Expression::Binary { op: BinaryOperator::Multiply, left, right } => {
            sizes.copied(*left).saturating_mul(sizes.copied(*right)).saturating_mul(2)
        }
        Expression::Math { fun, .. } => match fun {
            MathFunction::Inverse | MathFunction::Determinant => 40,
            MathFunction::Pow | MathFunction::Sinh | MathFunction::Cosh | MathFunction::Tanh | MathFunction::Tan => 12,
            MathFunction::Asinh | MathFunction::Acosh | MathFunction::Atanh | MathFunction::Refract => 12,
            MathFunction::Sin
            | MathFunction::Cos
            | MathFunction::Asin
            | MathFunction::Acos
            | MathFunction::Atan
            | MathFunction::Atan2
            | MathFunction::Exp
            | MathFunction::Exp2
            | MathFunction::Log
            | MathFunction::Log2
            | MathFunction::Normalize
            | MathFunction::Length
            | MathFunction::Distance
            | MathFunction::Sqrt
            | MathFunction::InverseSqrt
            | MathFunction::Outer
            | MathFunction::Transpose
            | MathFunction::SmoothStep => 6,
            _ => 2,
        },
        // Out of a value and not a variable: a card has to put all of it somewhere first. A pointer is one number.
        Expression::Access { base, .. } => sizes.copied(*base),
        _ => sizes.copied(h),
    }
}

/// Puts the budget into every loop of `f`, and returns the price of running `f` through once, each loop taking one turn.
/// `functions`: the prices of those before it, which are all it can call.
pub(crate) fn charge(f: &mut Function, left: Handle<GlobalVariable>, functions: &[u32], sizes: &Sizes) -> u32 {
    let mut body = std::mem::take(&mut f.body);
    let price = of_block(&mut body, f, &Prices { left, functions, sizes });
    f.body = body;
    price.saturating_add(sizes.own)
}

struct Prices<'a> {
    left: Handle<GlobalVariable>,
    functions: &'a [u32],
    sizes: &'a Sizes,
}

fn of_block(b: &mut Block, f: &mut Function, p: &Prices<'_>) -> u32 {
    let mut price = 0u32;
    for s in b.iter_mut() {
        price = price.saturating_add(match s {
            Statement::Emit(range) => range.clone().map(|e| of_expression(e, f, p.sizes)).fold(0, u32::saturating_add),
            Statement::Block(b) => of_block(b, f, p),
            // Both: a card often takes both sides, when neighbours differ.
            Statement::If { accept, reject, .. } => {
                of_block(accept, f, p).saturating_add(of_block(reject, f, p)).saturating_add(1)
            }
            Statement::Switch { cases, .. } => {
                cases.iter_mut().fold(1, |sum, c| of_block(&mut c.body, f, p).saturating_add(sum))
            }
            Statement::Loop { body, continuing, .. } => {
                let turn = of_block(body, f, p).saturating_add(of_block(continuing, f, p));
                let turn = turn.saturating_add(4);
                let mut paying = pay(f, p.left, turn);
                paying.append(body);
                *body = paying;
                turn
            }
            Statement::Call { function, arguments, .. } => {
                let given = arguments.iter().map(|a| p.sizes.copied(*a)).fold(2, u32::saturating_add);
                p.functions[function.index()].saturating_add(given)
            }
            Statement::Store { value, .. } | Statement::Return { value: Some(value) } => p.sizes.copied(*value),
            _ => 1,
        });
    }
    price
}

/// `if pe_left < price { break; } pe_left -= price;`
fn pay(f: &mut Function, left: Handle<GlobalVariable>, price: u32) -> Block {
    let mut add = |e| f.expressions.append(e, Span::UNDEFINED);
    // These two are there without being emitted.
    let pointer = add(Expression::GlobalVariable(left));
    let price = add(Expression::Literal(Literal::U32(price)));
    let has = add(Expression::Load { pointer });
    let less = add(Expression::Binary { op: BinaryOperator::Less, left: has, right: price });
    let rest = add(Expression::Binary { op: BinaryOperator::Subtract, left: has, right: price });
    let stop = Block::from_vec(vec![Statement::Break]);
    Block::from_vec(vec![
        Statement::Emit(naga::Range::new_from_bounds(has, less)),
        Statement::If { condition: less, accept: stop, reject: Block::new() },
        Statement::Emit(naga::Range::new_from_bounds(rest, rest)),
        Statement::Store { pointer, value: rest },
    ])
}

/// How many bytes of values `f` keeps at once at most, besides its variables. `bytes`: the size of each expression's value,
/// by its index. What isn't used later isn't kept, and what is known beforehand isn't either, unless a part is taken out of
/// it that isn't: then it lies in memory like a variable.
pub(crate) fn kept(f: &Function, mut bytes: Vec<u32>) -> u32 {
    let mut known: Vec<bool> = Vec::with_capacity(f.expressions.len());
    let mut tables = BTreeSet::new();
    for (_, e) in f.expressions.iter() {
        // A part always comes before what it is a part of.
        known.push(match e {
            Expression::Literal(_) | Expression::Constant(_) | Expression::ZeroValue(_) => true,
            Expression::Compose { .. } | Expression::Splat { .. } => {
                kids(e).unwrap_or_default().iter().all(|k| known[k.index()])
            }
            _ => false,
        });
        if let Expression::Access { base, .. } = e
            && known[base.index()]
        {
            tables.insert(base.index());
        }
    }
    let tables = tables.into_iter().map(|t| bytes[t]).fold(0, u32::saturating_add);
    known.iter().zip(&mut bytes).filter(|(known, _)| **known).for_each(|(_, n)| *n = 0);
    let mut uses = Uses { f, last: (0..bytes.len()).collect(), used: Vec::new(), now: 0 };
    uses.block(&f.body);
    // Expressions are in the order of the text, so an index is as good as a time.
    let mut gone = vec![0u64; bytes.len() + 1];
    let (mut held, mut most) = (0u64, 0u64);
    for (h, n) in bytes.iter().enumerate() {
        held += u64::from(*n);
        gone[uses.last[h]] += u64::from(*n);
        most = most.max(held);
        held -= gone[h];
    }
    tables.saturating_add(u32::try_from(most).unwrap_or(u32::MAX))
}

/// When each value of a function is used last.
struct Uses<'a> {
    f: &'a Function,
    last: Vec<usize>,
    /// Every value used so far, one after the other.
    used: Vec<usize>,
    now: usize,
}

impl Uses<'_> {
    fn of(&mut self, e: Handle<Expression>) {
        self.last[e.index()] = self.last[e.index()].max(self.now);
        self.used.push(e.index());
    }

    fn block(&mut self, b: &Block) {
        for s in b {
            match s {
                Statement::Emit(range) => {
                    for e in range.clone() {
                        self.now = self.now.max(e.index());
                        kids(&self.f.expressions[e]).unwrap_or_default().into_iter().for_each(|k| self.of(k));
                    }
                }
                Statement::Block(b) => self.block(b),
                Statement::If { condition, accept, reject } => {
                    self.of(*condition);
                    self.block(accept);
                    self.block(reject);
                }
                Statement::Switch { selector, cases } => {
                    self.of(*selector);
                    cases.iter().for_each(|c| self.block(&c.body));
                }
                Statement::Loop { body, continuing, break_if } => {
                    let (from, first) = (self.now, self.used.len());
                    self.block(body);
                    self.block(continuing);
                    break_if.iter().for_each(|e| self.of(*e));
                    // What is from before the loop is needed again in its next turn.
                    for k in first..self.used.len() {
                        let e = self.used[k];
                        if e <= from {
                            self.last[e] = self.now;
                        }
                    }
                }
                Statement::Call { arguments, result, .. } => {
                    self.now = result.map_or(self.now, |r| self.now.max(r.index()));
                    arguments.iter().for_each(|a| self.of(*a));
                }
                Statement::Store { pointer, value } => {
                    self.of(*pointer);
                    self.of(*value);
                }
                Statement::Return { value: Some(value) } => self.of(*value),
                _ => {}
            }
        }
    }
}

/// Whether an expression compares a pixel with its neighbours, which only works where all of them come by.
fn of_neighbours(e: &Expression) -> bool {
    match e {
        Expression::Derivative { .. } => true,
        Expression::ImageSample { level, gather, .. } => {
            gather.is_none() && matches!(level, SampleLevel::Auto | SampleLevel::Bias(_))
        }
        _ => false,
    }
}

/// Where such a thing stands in `f`, and where one stands in a loop. `functions`: whether those before it have one.
pub(crate) fn neighbours(f: &Function, functions: &[Option<Span>]) -> (Option<Span>, Option<Span>) {
    let (mut any, mut looped) = (None, None);
    let mut open: Vec<(&Block, bool)> = vec![(&f.body, false)];
    while let Some((b, in_loop)) = open.pop() {
        for (s, span) in b.span_iter() {
            let found = match s {
                Statement::Emit(range) => {
                    range.clone().find(|e| of_neighbours(&f.expressions[*e])).map(|e| f.expressions.get_span(e))
                }
                Statement::Call { function, .. } => functions[function.index()].map(|_| *span),
                _ => None,
            };
            any = any.or(found);
            looped = looped.or(found.filter(|_| in_loop));
            match s {
                Statement::Block(b) => open.push((b, in_loop)),
                Statement::If { accept, reject, .. } => open.extend([(accept, in_loop), (reject, in_loop)]),
                Statement::Switch { cases, .. } => open.extend(cases.iter().map(|c| (&c.body, in_loop))),
                Statement::Loop { body, continuing, .. } => open.extend([(body, true), (continuing, true)]),
                _ => {}
            }
        }
    }
    (any, looped)
}

/// Whether every expression and statement of `f` is of a kind a shader may use; if not, where and why.
pub(crate) fn unusable(f: &Function) -> Option<(Span, &'static str)> {
    let odd = f.expressions.iter().find(|(_, e)| kids(e).is_none());
    if let Some((h, _)) = odd {
        return Some((f.expressions.get_span(h), "a material's shader can't do this"));
    }
    let mut open = vec![&f.body];
    while let Some(b) = open.pop() {
        for (s, span) in b.span_iter() {
            match s {
                Statement::Block(b) => open.push(b),
                Statement::If { accept, reject, .. } => open.extend([accept, reject]),
                Statement::Switch { cases, .. } => open.extend(cases.iter().map(|c| &c.body)),
                Statement::Loop { body, continuing, .. } => open.extend([body, continuing]),
                Statement::Emit(_)
                | Statement::Break
                | Statement::Continue
                | Statement::Return { .. }
                | Statement::Store { .. }
                | Statement::Call { .. } => {}
                Statement::Kill => return Some((*span, "`discard` can't be used: give the surface an alpha of 0")),
                _ => return Some((*span, "a material's shader can't do this")),
            }
        }
    }
    None
}

/// The functions `f` calls.
pub(crate) fn called(f: &Function) -> Vec<Handle<Function>> {
    let (mut out, mut open) = (Vec::new(), vec![&f.body]);
    while let Some(b) = open.pop() {
        for s in b {
            match s {
                Statement::Call { function, .. } => out.push(*function),
                Statement::Block(b) => open.push(b),
                Statement::If { accept, reject, .. } => open.extend([accept, reject]),
                Statement::Switch { cases, .. } => open.extend(cases.iter().map(|c| &c.body)),
                Statement::Loop { body, continuing, .. } => open.extend([body, continuing]),
                _ => {}
            }
        }
    }
    out
}

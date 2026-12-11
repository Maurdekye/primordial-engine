//! The planted defects of the mutation tests (docs/spec/agreement.md 6), named as the model's controls. The names
//! always exist; a node can be given one only with the `mutants` feature, and none is ever in production state: without
//! the feature no field holds one, and every check is the constant `false`. (M2 F6: the vote's defects went with it.)

/// A planted defect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mutation {
    /// Hold entries without checking their author's signature.
    NoSignatureCheck,
    /// No per-author rate budget.
    RateLimitRemoved,
    /// Accept an entry's stamp however far beyond this member's present.
    HorizonRuleOff,
    /// (Stamp-ahead item) Park an entry stamped past this member's reach beside its chain instead of linking it.
    StampAheadOutOfChain,
}

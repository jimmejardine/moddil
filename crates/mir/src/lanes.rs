//! What each operation of `Simd` does to its lanes (`simd.*`): one table, which every runner
//! reads, so a lane traps where its scalar would and a reduction combines its lanes in one order
//! wherever it runs.

use crate::BinOp;
use moddil_num::MathFn;

use crate::intrinsic::SimdOp;

/// What a pair of lanes becomes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LanePair {
    /// The operator's result, an integer's checked as the scalar operator is: an overflow and a
    /// division by zero trap.
    Checked(BinOp),
    /// The operator's result, an integer's wrapped to its width.
    Wrapping(BinOp),
    /// The smaller: a float's by its `min`.
    Min,
    /// The larger: a float's by its `max`.
    Max,
}

/// What an operation does to its lanes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lanewise {
    /// Each lane of the first `Simd` with the second's, a `Simd`.
    Pairs(LanePair),
    /// Each lane negated, a `Simd`: an integer's checked.
    Negates,
    /// This float function of each lane, a `Simd`. Of an integer's, `abs` is checked, and the
    /// others give the lane as it is.
    Each(MathFn),
    /// Each lane of the first `Simd` compared with the second's, a `Mask`.
    Compares(BinOp),
    /// All the lanes combined to one, in [`tree`]'s order.
    Reduces(LanePair),
    /// None of these: it makes, moves or chooses whole lanes, or is a `Mask`'s.
    Moves,
}

impl SimdOp {
    /// What the operation does to its lanes.
    pub fn lanewise(self) -> Lanewise {
        use LanePair::{Checked, Max, Min, Wrapping};
        use Lanewise::{Compares, Each, Moves, Negates, Pairs, Reduces};
        match self {
            SimdOp::Add => Pairs(Checked(BinOp::Add)),
            SimdOp::Sub => Pairs(Checked(BinOp::Sub)),
            SimdOp::Mul => Pairs(Checked(BinOp::Mul)),
            SimdOp::Div => Pairs(Checked(BinOp::Div)),
            SimdOp::Rem => Pairs(Checked(BinOp::Rem)),
            SimdOp::WrappingAdd => Pairs(Wrapping(BinOp::Add)),
            SimdOp::WrappingSub => Pairs(Wrapping(BinOp::Sub)),
            SimdOp::WrappingMul => Pairs(Wrapping(BinOp::Mul)),
            SimdOp::Min => Pairs(Min),
            SimdOp::Max => Pairs(Max),
            SimdOp::Neg => Negates,
            SimdOp::Abs => Each(MathFn::Abs),
            SimdOp::Sqrt => Each(MathFn::Sqrt),
            SimdOp::Floor => Each(MathFn::Floor),
            SimdOp::Ceil => Each(MathFn::Ceil),
            SimdOp::Trunc => Each(MathFn::Trunc),
            SimdOp::Eq => Compares(BinOp::Eq),
            SimdOp::Ne => Compares(BinOp::Ne),
            SimdOp::Lt => Compares(BinOp::Lt),
            SimdOp::Le => Compares(BinOp::Le),
            SimdOp::Gt => Compares(BinOp::Gt),
            SimdOp::Ge => Compares(BinOp::Ge),
            SimdOp::Sum => Reduces(Checked(BinOp::Add)),
            SimdOp::Product => Reduces(Checked(BinOp::Mul)),
            SimdOp::MinLane => Reduces(Min),
            SimdOp::MaxLane => Reduces(Max),
            SimdOp::AndLanes => Reduces(Wrapping(BinOp::BitAnd)),
            SimdOp::OrLanes => Reduces(Wrapping(BinOp::BitOr)),
            SimdOp::XorLanes => Reduces(Wrapping(BinOp::BitXor)),
            SimdOp::Splat
            | SimdOp::FromSlice
            | SimdOp::WriteTo
            | SimdOp::Reverse
            | SimdOp::RotateLeft
            | SimdOp::RotateRight
            | SimdOp::Interleave
            | SimdOp::Deinterleave
            | SimdOp::Blend
            | SimdOp::MaskSplat
            | SimdOp::MaskNot
            | SimdOp::MaskAnd
            | SimdOp::MaskOr
            | SimdOp::MaskAny
            | SimdOp::MaskAll
            | SimdOp::MaskCount => Moves,
        }
    }
}

/// `lanes` combined in the fixed tree order (`simd.reduce.1`): the first half's with the second
/// half's, lane by lane, an odd lane out carried to the end, until one is left. `None` of none.
///
/// # Errors
///
/// What `combine` fails with.
pub fn tree<V: Clone, E>(
    mut lanes: Vec<V>,
    mut combine: impl FnMut(V, V) -> Result<V, E>,
) -> Result<Option<V>, E> {
    while lanes.len() > 1 {
        let half = lanes.len() / 2;
        let odd = (lanes.len() % 2 == 1).then(|| lanes[lanes.len() - 1].clone());
        let mut next = Vec::with_capacity(half + 1);
        for i in 0..half {
            next.push(combine(lanes[i].clone(), lanes[i + half].clone())?);
        }
        next.extend(odd);
        lanes = next;
    }
    Ok(lanes.pop())
}

#[cfg(test)]
mod tests {
    use super::tree;

    /// The order a reduction combines its lanes in (`simd.reduce.1`).
    #[test]
    fn a_tree_pairs_the_halves() {
        let of = |n: usize| {
            let lanes = (0..n).map(|i| i.to_string()).collect();
            tree(lanes, |x: String, y| Ok::<_, ()>(format!("({x}{y})"))).unwrap()
        };
        assert_eq!(of(0), None);
        assert_eq!(of(1).unwrap(), "0");
        assert_eq!(of(4).unwrap(), "((02)(13))");
        assert_eq!(of(5).unwrap(), "(((02)(13))4)");
    }
}

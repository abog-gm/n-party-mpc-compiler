use crate::fixed::FixedConfig;
use crate::{Element, PrimeField};

/// Public party slots are one-based and match Shamir evaluation points.
pub type PartyId = usize;
pub type Wire = usize;

#[derive(Debug, Clone, Copy)]
pub struct Input {
    pub wire: Wire,
    pub owner: PartyId,
}

#[derive(Debug, Clone, Copy)]
pub struct Reveal {
    pub wire: Wire,
    pub recipient: PartyId,
}

#[derive(Debug, Clone, Copy)]
pub enum Gate {
    Constant {
        out: Wire,
        value: Element,
    },
    Add {
        out: Wire,
        left: Wire,
        right: Wire,
    },
    Sub {
        out: Wire,
        left: Wire,
        right: Wire,
    },
    BooleanCombine {
        out: Wire,
        left: Wire,
        right: Wire,
        product: Wire,
        exclusive: bool,
    },
    Scale {
        out: Wire,
        input: Wire,
        scalar: Element,
    },
}

#[derive(Debug, Clone)]
pub enum Step {
    Local(Gate),
    /// Each entry is (output, left, right). Gates in one batch are independent.
    Multiply(Vec<(Wire, Wire, Wire)>),
    ScaleDown(Vec<ScaleDown>),
}

#[derive(Debug, Clone, Copy)]
pub struct ScaleDown {
    pub out: Wire,
    pub input: Wire,
    pub fixed: FixedConfig,
    pub raw_min: i64,
    pub raw_max: i64,
}

impl ScaleDown {
    /// Largest legal quotient k for a positive mask r = k*S + rho.
    /// Reserve half the centered positive range for the mask itself.
    pub fn mask_max_k(self, field: PrimeField) -> Result<u64, &'static str> {
        let limit = (field.modulus() / 2) as i64;
        let scale = self
            .fixed
            .scale()
            .map_err(|_| "invalid scale-down precision")? as i64;
        if self.raw_min > self.raw_max || self.raw_min < -limit || self.raw_max > limit {
            return Err("raw fixed-point product can wrap in the selected field");
        }
        let max_mask = (limit / 2).min(limit - self.raw_max);
        let max_k = (max_mask - (scale - 1)).div_euclid(scale);
        if max_k < 2 {
            return Err("masked opening has too little room in the selected field");
        }
        Ok(max_k as u64)
    }
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub inputs: Vec<Input>,
    pub steps: Vec<Step>,
    pub reveals: Vec<Reveal>,
}

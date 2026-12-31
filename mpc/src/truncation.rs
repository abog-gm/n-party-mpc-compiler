use circuit::{Element, ScaleDown};
use rand_core::RngCore;

use crate::shamir::sample_below;
use crate::{MpcError, Shamir};

pub(crate) struct MaskShare {
    pub r: Element,
    pub k: Element,
}

/// The trusted in-process preprocessing provider from the prototype design.
pub(crate) fn preprocess(
    sharing: &Shamir,
    gate: ScaleDown,
    rng: &mut impl RngCore,
) -> Result<Vec<MaskShare>, MpcError> {
    let field = sharing.field();
    let scale = gate
        .fixed
        .scale()
        .map_err(|_| MpcError::InvalidScaleDown("invalid precision"))?;
    let max_k = gate.mask_max_k(field).map_err(MpcError::InvalidScaleDown)?;
    let k = 1 + sample_below(max_k, rng)?;
    let rho = sample_below(scale, rng)?;
    let r = field.element(k * scale + rho);
    let r_shares = sharing.share_with_rng(r, rng)?;
    let k_shares = sharing.share_with_rng(field.element(k), rng)?;
    Ok(r_shares
        .into_iter()
        .zip(k_shares)
        .map(|(r, k)| MaskShare { r, k })
        .collect())
}

pub(crate) fn finish(opened: Element, k: Element, scale: i64) -> Result<Element, MpcError> {
    let public_quotient = opened.decode_signed().div_euclid(scale);
    let q = opened.field().encode_signed(public_quotient)?;
    Ok(q.checked_sub(k)?)
}

#[cfg(test)]
mod tests {
    use circuit::PrimeField;

    use super::*;

    #[test]
    fn signed_scale_down_matches_pdf_formula_for_all_residues() {
        let field = PrimeField::new(65_537).unwrap();
        let scale = 16;
        for raw in -64..=64 {
            for rho in 0..scale {
                for k in [1, 13, 512] {
                    let m = field.encode_signed(raw + k * scale + rho).unwrap();
                    let result = finish(m, field.encode_signed(k).unwrap(), scale).unwrap();
                    assert_eq!(result.decode_signed(), (raw + rho).div_euclid(scale));
                }
            }
        }
    }
}

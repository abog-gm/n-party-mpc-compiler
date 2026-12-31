use circuit::Element;
use rand_core::RngCore;

use crate::shamir::{interpolation_weights, sample};
use crate::{Shamir, SharingError};

/// The three shares held by one party for one multiplication slot.
pub(crate) struct TripleShare {
    pub a: Element,
    pub b: Element,
    pub c: Element,
}

pub(crate) fn triple(
    sharing: &Shamir,
    weights: &[Element],
    rng: &mut impl RngCore,
) -> Result<Vec<TripleShare>, SharingError> {
    let a = distributed_random(sharing, rng)?;
    let b = distributed_random(sharing, rng)?;
    let mut c = vec![sharing.field().zero(); sharing.points().len()];
    for ((a_i, b_i), weight) in a.iter().zip(&b).zip(weights) {
        // The specification weights each degree-2t evaluation before resharing.
        let weighted_product = a_i.checked_mul(*b_i)?.checked_mul(*weight)?;
        for (recipient, contribution) in c
            .iter_mut()
            .zip(sharing.share_with_rng(weighted_product, rng)?)
        {
            *recipient = recipient.checked_add(contribution)?;
        }
    }
    Ok(a.into_iter()
        .zip(b)
        .zip(c)
        .map(|((a, b), c)| TripleShare { a, b, c })
        .collect())
}

pub(crate) fn degree_reduction_weights(sharing: &Shamir) -> Result<Vec<Element>, SharingError> {
    interpolation_weights(sharing.points(), sharing.field().zero())
}

fn distributed_random(
    sharing: &Shamir,
    rng: &mut impl RngCore,
) -> Result<Vec<Element>, SharingError> {
    let mut received_sums = vec![sharing.field().zero(); sharing.points().len()];
    for _sender in sharing.points() {
        let secret = sample(sharing.field(), rng)?;
        for (recipient, contribution) in received_sums
            .iter_mut()
            .zip(sharing.share_with_rng(secret, rng)?)
        {
            *recipient = recipient.checked_add(contribution)?;
        }
    }
    Ok(received_sums)
}

#[cfg(test)]
mod tests {
    use circuit::PrimeField;
    use rand_chacha::ChaCha8Rng;
    use rand_core::SeedableRng;

    use super::*;

    #[test]
    fn distributed_triples_match_at_multiple_thresholds() {
        let field = PrimeField::new(65_537).unwrap();
        let mut rng = ChaCha8Rng::from_seed([18; 32]);
        for (n, t) in [(3, 1), (5, 2), (7, 3), (11, 5)] {
            let shamir = Shamir::new(field, n, t).unwrap();
            let weights = degree_reduction_weights(&shamir).unwrap();
            for _ in 0..12 {
                let shares = triple(&shamir, &weights, &mut rng).unwrap();
                let open = |extract: fn(&TripleShare) -> Element| {
                    let values = shamir
                        .points()
                        .iter()
                        .copied()
                        .zip(shares.iter().map(extract))
                        .collect::<Vec<_>>();
                    shamir.reconstruct(&values).unwrap()
                };
                assert_eq!(
                    open(|s| s.a).checked_mul(open(|s| s.b)).unwrap(),
                    open(|s| s.c)
                );
            }
        }
    }
}

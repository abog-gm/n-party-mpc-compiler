use std::collections::BTreeSet;

use circuit::{Element, FieldError, PrimeField};
use rand_core::{OsRng, RngCore};
use thiserror::Error;

/// Sharing configuration with public evaluation points 1 through party_count.
#[derive(Debug, Clone)]
pub struct Shamir {
    field: PrimeField,
    threshold: usize,
    points: Vec<Element>,
}

#[derive(Debug, Error)]
pub enum SharingError {
    #[error(transparent)]
    Field(#[from] FieldError),
    #[error("a sharing needs 1 <= threshold < party_count < modulus")]
    InvalidConfiguration,
    #[error("a share uses an evaluation point outside this committee")]
    UnknownPoint,
    #[error("a share or point is from a different field")]
    WrongField,
    #[error("duplicate share evaluation point {0}")]
    DuplicatePoint(u64),
    #[error("need {needed} shares, received {actual}")]
    TooFewShares { needed: usize, actual: usize },
    #[error("the extra share at point {0} does not match the reconstructed polynomial")]
    InconsistentShare(u64),
    #[error("could not sample OS randomness: {0}")]
    Randomness(rand_core::Error),
}

impl Shamir {
    pub fn new(
        field: PrimeField,
        party_count: usize,
        threshold: usize,
    ) -> Result<Self, SharingError> {
        if threshold == 0
            || threshold >= party_count
            || party_count as u128 >= field.modulus() as u128
        {
            return Err(SharingError::InvalidConfiguration);
        }
        let points = (1..=party_count).map(|i| field.element(i as u64)).collect();
        Ok(Self {
            field,
            threshold,
            points,
        })
    }

    pub const fn field(&self) -> PrimeField {
        self.field
    }

    pub const fn threshold(&self) -> usize {
        self.threshold
    }

    pub fn points(&self) -> &[Element] {
        &self.points
    }

    /// Return shares in committee order. The constant is the private input.
    pub fn share(&self, secret: Element) -> Result<Vec<Element>, SharingError> {
        self.share_with_rng(secret, &mut OsRng)
    }

    pub(crate) fn share_with_rng(
        &self,
        secret: Element,
        rng: &mut impl RngCore,
    ) -> Result<Vec<Element>, SharingError> {
        self.check_field(secret)?;
        let mut coefficients = Vec::with_capacity(self.threshold + 1);
        coefficients.push(secret);
        for _ in 0..self.threshold {
            coefficients.push(sample(self.field, rng)?);
        }
        self.evaluate(&coefficients)
    }

    fn evaluate(&self, coefficients: &[Element]) -> Result<Vec<Element>, SharingError> {
        self.points
            .iter()
            .map(|&point| {
                coefficients
                    .iter()
                    .rev()
                    .try_fold(self.field.zero(), |value, &coefficient| {
                        Ok(value.checked_mul(point)?.checked_add(coefficient)?)
                    })
            })
            .collect()
    }

    /// Recover the constant term. Extra shares, when supplied, must agree with
    /// the polynomial through the first threshold + 1 points.
    pub fn reconstruct(&self, shares: &[(Element, Element)]) -> Result<Element, SharingError> {
        let needed = self.threshold + 1;
        if shares.len() < needed {
            return Err(SharingError::TooFewShares {
                needed,
                actual: shares.len(),
            });
        }
        let mut seen = BTreeSet::new();
        for &(point, value) in shares {
            self.check_field(point)?;
            self.check_field(value)?;
            if point.residue() == 0 || point.residue() as u128 > self.points.len() as u128 {
                return Err(SharingError::UnknownPoint);
            }
            if !seen.insert(point.residue()) {
                return Err(SharingError::DuplicatePoint(point.residue()));
            }
        }

        let (basis, extras) = shares.split_at(needed);
        let points: Vec<_> = basis.iter().map(|&(point, _)| point).collect();
        for &(point, value) in extras {
            let weights = interpolation_weights(&points, point)?;
            if weighted_values(basis, &weights, self.field)? != value {
                return Err(SharingError::InconsistentShare(point.residue()));
            }
        }
        let weights = interpolation_weights(&points, self.field.zero())?;
        weighted_values(basis, &weights, self.field)
    }

    fn check_field(&self, element: Element) -> Result<(), SharingError> {
        if self.field != element.field() {
            return Err(SharingError::WrongField);
        }
        Ok(())
    }
}

fn weighted_values(
    shares: &[(Element, Element)],
    weights: &[Element],
    field: PrimeField,
) -> Result<Element, SharingError> {
    shares
        .iter()
        .zip(weights)
        .try_fold(field.zero(), |sum, ((_, value), weight)| {
            Ok(sum.checked_add(value.checked_mul(*weight)?)?)
        })
}

pub(crate) fn interpolation_weights(
    points: &[Element],
    target: Element,
) -> Result<Vec<Element>, SharingError> {
    let field = target.field();
    let mut weights = Vec::with_capacity(points.len());
    for (index, &point) in points.iter().enumerate() {
        let mut numerator = field.one();
        let mut denominator = field.one();
        for (other_index, &other) in points.iter().enumerate() {
            if index != other_index {
                numerator = numerator.checked_mul(target.checked_sub(other)?)?;
                denominator = denominator.checked_mul(point.checked_sub(other)?)?;
            }
        }
        weights.push(numerator.checked_mul(denominator.inverse()?)?);
    }
    Ok(weights)
}

pub(crate) fn sample(field: PrimeField, rng: &mut impl RngCore) -> Result<Element, SharingError> {
    Ok(field.element(sample_below(field.modulus(), rng)?))
}

pub(crate) fn sample_below(modulus: u64, rng: &mut impl RngCore) -> Result<u64, SharingError> {
    // Reject the initial incomplete residue cycle to avoid modulo bias.
    let cutoff = modulus.wrapping_neg() % modulus;
    loop {
        let mut bytes = [0; 8];
        rng.try_fill_bytes(&mut bytes)
            .map_err(SharingError::Randomness)?;
        let candidate = u64::from_le_bytes(bytes);
        if candidate >= cutoff {
            return Ok(candidate % modulus);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seven_party_reference_polynomial_and_every_four_share_subset() {
        let field = PrimeField::new(97).unwrap();
        let shamir = Shamir::new(field, 7, 3).unwrap();
        let coefficients = [3, 93, 24, 72].map(|value| field.element(value));
        let values = shamir.evaluate(&coefficients).unwrap();
        assert_eq!(
            values.iter().map(|x| x.residue()).collect::<Vec<_>>(),
            [95, 85, 17, 32, 77, 2, 45]
        );

        let shares: Vec<_> = shamir.points().iter().copied().zip(values).collect();
        let mut checked = 0;
        for a in 0..7 {
            for b in (a + 1)..7 {
                for c in (b + 1)..7 {
                    for d in (c + 1)..7 {
                        let subset = [shares[a], shares[b], shares[c], shares[d]];
                        assert_eq!(shamir.reconstruct(&subset).unwrap(), field.element(3));
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 35);
        assert_eq!(shamir.reconstruct(&shares).unwrap(), field.element(3));
    }

    #[test]
    fn malformed_sharings_are_rejected() {
        let field = PrimeField::new(97).unwrap();
        let shamir = Shamir::new(field, 3, 1).unwrap();
        let secret = field.element(12);
        let a = field.one();
        assert!(matches!(
            shamir.reconstruct(&[(a, secret)]),
            Err(SharingError::TooFewShares {
                needed: 2,
                actual: 1
            })
        ));
        assert!(matches!(
            shamir.reconstruct(&[(a, secret), (a, secret)]),
            Err(SharingError::DuplicatePoint(1))
        ));
        for point in [field.zero(), field.element(4)] {
            assert!(matches!(
                shamir.reconstruct(&[(a, secret), (point, secret)]),
                Err(SharingError::UnknownPoint)
            ));
        }
        assert!(matches!(
            shamir.reconstruct(&[
                (a, secret),
                (field.element(2), PrimeField::new(257).unwrap().one())
            ]),
            Err(SharingError::WrongField)
        ));
        assert!(matches!(
            shamir.reconstruct(&[
                (a, secret),
                (field.element(2), secret),
                (field.element(3), a)
            ]),
            Err(SharingError::InconsistentShare(3))
        ));
        for (n, t) in [(0, 0), (3, 0), (3, 3), (97, 1)] {
            assert!(matches!(
                Shamir::new(field, n, t),
                Err(SharingError::InvalidConfiguration)
            ));
        }
    }
}

use thiserror::Error;

/// The approved field moduli for the initial implementation.
const SUPPORTED_PRIMES: [u64; 4] = [97, 257, 65_537, (1 << 61) - 1];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrimeField {
    modulus: u64,
}

/// A canonical residue tagged with its field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Element {
    value: u64,
    field: PrimeField,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum FieldError {
    #[error("unsupported prime modulus {0}")]
    UnsupportedModulus(u64),
    #[error("cannot combine elements from fields of order {left} and {right}")]
    MixedFields { left: u64, right: u64 },
    #[error("zero has no multiplicative inverse")]
    InverseOfZero,
    #[error("{value} is outside the centered integer range for modulus {modulus}")]
    SignedOutOfRange { value: i64, modulus: u64 },
}

impl PrimeField {
    pub fn new(modulus: u64) -> Result<Self, FieldError> {
        if !SUPPORTED_PRIMES.contains(&modulus) {
            return Err(FieldError::UnsupportedModulus(modulus));
        }
        Ok(Self { modulus })
    }

    pub const fn modulus(self) -> u64 {
        self.modulus
    }

    /// Embed a nonnegative integer modulo p.
    pub fn element(self, value: u64) -> Element {
        Element {
            value: value % self.modulus,
            field: self,
        }
    }

    /// Embed a signed integer only if centered decoding recovers the same integer.
    pub fn encode_signed(self, value: i64) -> Result<Element, FieldError> {
        let limit = (self.modulus / 2) as i64;
        if !(-limit..=limit).contains(&value) {
            return Err(FieldError::SignedOutOfRange {
                value,
                modulus: self.modulus,
            });
        }
        Ok(self.element(value.rem_euclid(self.modulus as i64) as u64))
    }

    pub const fn zero(self) -> Element {
        Element {
            value: 0,
            field: self,
        }
    }

    pub const fn one(self) -> Element {
        Element {
            value: 1,
            field: self,
        }
    }
}

impl Element {
    pub const fn residue(self) -> u64 {
        self.value
    }

    pub const fn field(self) -> PrimeField {
        self.field
    }

    pub fn decode_signed(self) -> i64 {
        let modulus = self.field.modulus;
        if self.value > modulus / 2 {
            self.value as i64 - modulus as i64
        } else {
            self.value as i64
        }
    }

    pub fn checked_add(self, rhs: Self) -> Result<Self, FieldError> {
        self.require_same_field(rhs)?;
        Ok(self.field.element(self.value + rhs.value))
    }

    pub fn checked_sub(self, rhs: Self) -> Result<Self, FieldError> {
        self.checked_add(rhs.negate())
    }

    pub fn negate(self) -> Self {
        self.field.element(self.field.modulus - self.value)
    }

    pub fn checked_mul(self, rhs: Self) -> Result<Self, FieldError> {
        self.require_same_field(rhs)?;
        Ok(Self {
            value: mul_mod(self.value, rhs.value, self.field.modulus),
            field: self.field,
        })
    }

    pub fn inverse(self) -> Result<Self, FieldError> {
        if self.value == 0 {
            return Err(FieldError::InverseOfZero);
        }
        let modulus = self.field.modulus;
        let mut exponent = modulus - 2;
        let mut power = self.value;
        let mut result = 1;
        while exponent != 0 {
            if exponent & 1 == 1 {
                result = mul_mod(result, power, modulus);
            }
            power = mul_mod(power, power, modulus);
            exponent >>= 1;
        }
        Ok(self.field.element(result))
    }

    fn require_same_field(self, rhs: Self) -> Result<(), FieldError> {
        if self.field != rhs.field {
            return Err(FieldError::MixedFields {
                left: self.field.modulus,
                right: rhs.field.modulus,
            });
        }
        Ok(())
    }
}

fn mul_mod(left: u64, right: u64, modulus: u64) -> u64 {
    ((u128::from(left) * u128::from(right)) % u128::from(modulus)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_nonzero_toy_elements_have_inverses() {
        let field = PrimeField::new(97).unwrap();
        for value in 1..field.modulus() {
            let element = field.element(value);
            assert_eq!(
                element.checked_mul(element.inverse().unwrap()).unwrap(),
                field.one()
            );
        }
        assert_eq!(field.zero().inverse(), Err(FieldError::InverseOfZero));
    }

    #[test]
    fn large_products_are_reduced_without_machine_overflow() {
        let field = PrimeField::new((1 << 61) - 1).unwrap();
        let minus_one = field.element(field.modulus() - 1);
        assert_eq!(minus_one.checked_mul(minus_one).unwrap(), field.one());
        assert_eq!(minus_one.checked_add(field.one()).unwrap(), field.zero());
        assert_eq!(field.zero().checked_sub(field.one()).unwrap(), minus_one);
    }

    #[test]
    fn centered_encoding_checks_both_endpoints() {
        let field = PrimeField::new(65_537).unwrap();
        for value in [-32_768, -300, -1, 0, 1, 300, 32_768] {
            assert_eq!(field.encode_signed(value).unwrap().decode_signed(), value);
        }
        for value in [-32_769, 32_769, i64::MIN, i64::MAX] {
            assert!(matches!(
                field.encode_signed(value),
                Err(FieldError::SignedOutOfRange { .. })
            ));
        }
    }

    #[test]
    fn invalid_moduli_and_mixed_fields_are_rejected() {
        assert_eq!(PrimeField::new(99), Err(FieldError::UnsupportedModulus(99)));
        let a = PrimeField::new(97).unwrap().one();
        let b = PrimeField::new(257).unwrap().one();
        for result in [a.checked_add(b), a.checked_sub(b), a.checked_mul(b)] {
            assert_eq!(
                result,
                Err(FieldError::MixedFields {
                    left: 97,
                    right: 257
                })
            );
        }
    }
}

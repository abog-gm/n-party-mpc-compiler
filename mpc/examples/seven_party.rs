use std::collections::BTreeMap;
use std::error::Error;

use circuit::{Gate, Input, Plan, PrimeField, Reveal, Step};
use mpc::run;

fn main() -> Result<(), Box<dyn Error>> {
    let field = PrimeField::new(65_537)?;
    let plan = Plan {
        inputs: (0..7)
            .map(|wire| Input {
                wire,
                owner: wire + 1,
            })
            .collect(),
        steps: vec![
            Step::Multiply(vec![(7, 0, 1), (8, 2, 3)]),
            Step::Local(Gate::Add {
                out: 9,
                left: 7,
                right: 8,
            }),
            Step::Local(Gate::Add {
                out: 10,
                left: 4,
                right: 5,
            }),
            Step::Multiply(vec![(11, 9, 10)]),
            Step::Local(Gate::Add {
                out: 12,
                left: 11,
                right: 6,
            }),
        ],
        reveals: vec![Reveal {
            wire: 12,
            recipient: 7,
        }],
    };
    let mut values = BTreeMap::new();
    for (wire, number) in [3, 4, 2, 5, 2, 1, 7].into_iter().enumerate() {
        values.insert(
            wire + 1,
            BTreeMap::from([(wire, field.encode_signed(number)?)]),
        );
    }
    let result = run(field, 7, 3, &plan, &values)?;
    let y = result.outputs[&7][&12].decode_signed();
    println!("Parties: 7 | threshold: 3 | prime: {}", field.modulus());
    println!(
        "Generated {} triples | {} online batches | {} masked values opened",
        result.stats.triples, result.stats.multiplication_batches, result.stats.opened_masks,
    );
    println!("Authorized reveal to p7: y = {y}");
    Ok(())
}

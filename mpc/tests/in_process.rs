use std::collections::BTreeMap;

use circuit::{Element, Gate, Input, PartyId, Plan, PrimeField, Reveal, Step, Wire};
use mpc::{run, MpcError, RunStats};

type Inputs = BTreeMap<PartyId, BTreeMap<Wire, Element>>;

fn seven_party_plan() -> Plan {
    Plan {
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
    }
}

fn owned(field: PrimeField, values: &[(PartyId, Wire, i64)]) -> Inputs {
    let mut result = Inputs::new();
    for &(owner, wire, value) in values {
        result
            .entry(owner)
            .or_default()
            .insert(wire, field.encode_signed(value).unwrap());
    }
    result
}

#[test]
fn seven_party_workload_reveals_73_only_to_p7_in_two_batches() {
    let plan = seven_party_plan();
    for prime in [97, 65_537] {
        let field = PrimeField::new(prime).unwrap();
        let values = [3, 4, 2, 5, 2, 1, 7]
            .into_iter()
            .enumerate()
            .map(|(wire, value)| (wire + 1, wire, value))
            .collect::<Vec<_>>();
        let run = run(field, 7, 3, &plan, &owned(field, &values)).unwrap();
        assert_eq!(
            run.outputs,
            BTreeMap::from([(7, BTreeMap::from([(12, field.element(73))]))])
        );
        assert_eq!(
            run.stats,
            RunStats {
                triples: 3,
                multiplication_batches: 2,
                opened_masks: 6,
                ..RunStats::default()
            }
        );
        if prime == 65_537 {
            assert_eq!(run.outputs[&7][&12].decode_signed(), 73);
        }
    }
}

#[test]
fn signed_multiply_subtract_and_public_scale_on_three_parties() {
    let field = PrimeField::new(65_537).unwrap();
    let plan = Plan {
        inputs: vec![
            Input { wire: 0, owner: 1 },
            Input { wire: 1, owner: 1 },
            Input { wire: 2, owner: 3 },
        ],
        steps: vec![
            Step::Multiply(vec![(3, 0, 1)]),
            Step::Local(Gate::Sub {
                out: 4,
                left: 3,
                right: 2,
            }),
            Step::Local(Gate::Scale {
                out: 5,
                input: 4,
                scalar: field.element(2),
            }),
        ],
        reveals: vec![Reveal {
            wire: 5,
            recipient: 2,
        }],
    };
    let values = owned(field, &[(1, 0, -4), (1, 1, 5), (3, 2, 7)]);
    let run = run(field, 3, 1, &plan, &values).unwrap();
    assert_eq!(run.outputs[&2][&5].decode_signed(), 2 * ((-4) * 5 - 7));
    assert_eq!(run.outputs.len(), 1);
    assert_eq!(run.stats.triples, 1);
}

#[test]
fn wide_dot_product_on_eleven_parties_uses_one_batch() {
    let field = PrimeField::new((1 << 61) - 1).unwrap();
    let a = [1, -2, 3, -4, 5];
    let b = [-2, 3, 2, -1, 7];
    let values: Vec<_> = a
        .into_iter()
        .chain(b)
        .enumerate()
        .map(|(wire, value)| (wire + 1, wire, value))
        .collect();
    let mut steps = vec![Step::Multiply((0..5).map(|i| (10 + i, i, i + 5)).collect())];
    let mut sum = 10;
    for i in 1..5 {
        let next = 14 + i;
        steps.push(Step::Local(Gate::Add {
            out: next,
            left: sum,
            right: 10 + i,
        }));
        sum = next;
    }
    let plan = Plan {
        inputs: values
            .iter()
            .map(|&(owner, wire, _)| Input { wire, owner })
            .collect(),
        steps,
        reveals: vec![Reveal {
            wire: sum,
            recipient: 11,
        }],
    };
    let result = run(field, 11, 5, &plan, &owned(field, &values)).unwrap();
    assert_eq!(
        result.outputs[&11][&sum].decode_signed(),
        a.into_iter().zip(b).map(|(x, y)| x * y).sum()
    );
    assert_eq!(result.outputs.len(), 1);
    assert_eq!(
        result.stats,
        RunStats {
            triples: 5,
            multiplication_batches: 1,
            opened_masks: 10,
            ..RunStats::default()
        }
    );
}

#[test]
fn dependent_multiplications_match_plaintext_on_five_parties() {
    let field = PrimeField::new(257).unwrap();
    let plan = Plan {
        inputs: (0..4)
            .map(|wire| Input {
                wire,
                owner: wire + 1,
            })
            .collect(),
        steps: vec![
            Step::Multiply(vec![(4, 0, 1)]),
            Step::Multiply(vec![(5, 4, 2)]),
            Step::Multiply(vec![(6, 5, 3)]),
        ],
        reveals: vec![Reveal {
            wire: 6,
            recipient: 5,
        }],
    };
    for x in -3..=3 {
        let result = run(
            field,
            5,
            2,
            &plan,
            &owned(field, &[(1, 0, x), (2, 1, 2), (3, 2, -3), (4, 3, 4)]),
        )
        .unwrap();
        assert_eq!(result.outputs[&5][&6].decode_signed(), -24 * x);
        assert_eq!(
            result.stats,
            RunStats {
                triples: 3,
                multiplication_batches: 3,
                opened_masks: 6,
                ..RunStats::default()
            }
        );
    }
}

#[test]
fn linear_only_plan_uses_no_preprocessing_and_routes_each_output() {
    let field = PrimeField::new(97).unwrap();
    let plan = Plan {
        inputs: vec![Input { wire: 0, owner: 1 }, Input { wire: 1, owner: 2 }],
        steps: vec![Step::Local(Gate::Add {
            out: 2,
            left: 0,
            right: 1,
        })],
        reveals: vec![
            Reveal {
                wire: 2,
                recipient: 3,
            },
            Reveal {
                wire: 1,
                recipient: 2,
            },
        ],
    };
    let result = run(field, 3, 1, &plan, &owned(field, &[(1, 0, 10), (2, 1, 7)])).unwrap();
    assert_eq!(result.stats, RunStats::default());
    assert_eq!(
        result.outputs,
        BTreeMap::from([
            (2, BTreeMap::from([(1, field.element(7))])),
            (3, BTreeMap::from([(2, field.element(17))])),
        ])
    );
}

#[test]
fn invalid_committee_batches_and_input_ownership_fail_validation() {
    let field = PrimeField::new(97).unwrap();
    let mut plan = Plan {
        inputs: vec![Input { wire: 0, owner: 1 }, Input { wire: 1, owner: 2 }],
        steps: vec![Step::Multiply(vec![(2, 0, 1), (3, 2, 0)])],
        reveals: vec![Reveal {
            wire: 3,
            recipient: 3,
        }],
    };
    let mut values = owned(field, &[(1, 0, 1), (2, 1, 2)]);
    assert!(matches!(
        run(field, 3, 2, &plan, &values),
        Err(MpcError::RequiresHonestMajority)
    ));
    assert!(matches!(
        run(field, 3, 1, &plan, &values),
        Err(MpcError::MissingWire(2))
    ));

    plan.steps = vec![Step::Multiply(vec![(3, 0, 1)])];
    values.entry(2).or_default().insert(0, field.element(1));
    assert!(matches!(
        run(field, 3, 1, &plan, &values),
        Err(MpcError::UnexpectedInput { owner: 2, wire: 0 })
    ));
    values.get_mut(&2).unwrap().remove(&0);
    plan.reveals[0].recipient = 4;
    assert!(matches!(
        run(field, 3, 1, &plan, &values),
        Err(MpcError::UnknownParty(4))
    ));
}

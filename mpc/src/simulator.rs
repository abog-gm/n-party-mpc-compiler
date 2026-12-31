use std::collections::{BTreeMap, BTreeSet, VecDeque};

use circuit::{Element, FieldError, Gate, PartyId, Plan, PrimeField, ScaleDown, Step, Wire};
use rand_core::{OsRng, RngCore};
use thiserror::Error;

use crate::preprocess::{degree_reduction_weights, triple, TripleShare};
use crate::truncation::{self, MaskShare};
use crate::{Shamir, SharingError};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunStats {
    pub triples: usize,
    pub multiplication_batches: usize,
    pub opened_masks: usize,
    pub scale_down_batches: usize,
    pub truncation_masks: usize,
}

#[derive(Debug)]
pub struct Run {
    pub outputs: BTreeMap<PartyId, BTreeMap<Wire, Element>>,
    pub stats: RunStats,
}

#[derive(Debug, Error)]
pub enum MpcError {
    #[error(transparent)]
    Field(#[from] FieldError),
    #[error(transparent)]
    Sharing(#[from] SharingError),
    #[error("Beaver preprocessing requires n >= 2t + 1")]
    RequiresHonestMajority,
    #[error("party {0} is outside the committee")]
    UnknownParty(PartyId),
    #[error("wire {0} is defined more than once")]
    DuplicateWire(Wire),
    #[error("wire {0} is unavailable at this step")]
    MissingWire(Wire),
    #[error("no input was provided for wire {0}")]
    MissingInput(Wire),
    #[error("party {owner} does not own input wire {wire}")]
    UnexpectedInput { owner: PartyId, wire: Wire },
    #[error("input or scalar is in a different field from the plan")]
    WrongField,
    #[error("multiplication batches must contain at least one gate")]
    EmptyBatch,
    #[error("scale-down batches must contain at least one gate")]
    EmptyScaleDown,
    #[error("invalid scale-down: {0}")]
    InvalidScaleDown(&'static str),
    #[error("a plan needs at least one reveal")]
    NoReveals,
    #[error("wire {wire} is revealed to party {recipient} more than once")]
    DuplicateReveal { wire: Wire, recipient: PartyId },
}

#[derive(Default)]
struct Party {
    wires: BTreeMap<Wire, Element>,
    triples: VecDeque<TripleShare>,
    truncations: VecDeque<MaskShare>,
}

struct MaskedGate {
    wire: Wire,
    triple: TripleShare,
    d: Element,
    e: Element,
}

pub fn run(
    field: PrimeField,
    party_count: usize,
    threshold: usize,
    plan: &Plan,
    inputs: &BTreeMap<PartyId, BTreeMap<Wire, Element>>,
) -> Result<Run, MpcError> {
    run_with_rng(field, party_count, threshold, plan, inputs, &mut OsRng)
}

fn run_with_rng(
    field: PrimeField,
    party_count: usize,
    threshold: usize,
    plan: &Plan,
    inputs: &BTreeMap<PartyId, BTreeMap<Wire, Element>>,
    rng: &mut impl RngCore,
) -> Result<Run, MpcError> {
    let sharing = Shamir::new(field, party_count, threshold)?;
    if threshold > (party_count - 1) / 2 {
        return Err(MpcError::RequiresHonestMajority);
    }
    let num_triples = validate(field, party_count, plan, inputs)?;
    let mut parties: Vec<_> = (0..party_count).map(|_| Party::default()).collect();
    if num_triples > 0 {
        let weights = degree_reduction_weights(&sharing)?;
        for _ in 0..num_triples {
            let shares = triple(&sharing, &weights, rng)?;
            for (party, share) in parties.iter_mut().zip(shares) {
                party.triples.push_back(share);
            }
        }
    }

    let mut truncation_masks = 0;
    for step in &plan.steps {
        if let Step::ScaleDown(batch) = step {
            for &gate in batch {
                let masks = truncation::preprocess(&sharing, gate, rng)?;
                for (party, mask) in parties.iter_mut().zip(masks) {
                    party.truncations.push_back(mask);
                }
                truncation_masks += 1;
            }
        }
    }

    // The owner creates the sharing. Each party stores only its addressed share.
    for input in &plan.inputs {
        let shares = sharing.share_with_rng(inputs[&input.owner][&input.wire], rng)?;
        for (party, share) in parties.iter_mut().zip(shares) {
            party.wires.insert(input.wire, share);
        }
    }

    let mut stats = RunStats {
        triples: num_triples,
        truncation_masks,
        ..RunStats::default()
    };
    for step in &plan.steps {
        match step {
            Step::Local(gate) => {
                for party in &mut parties {
                    let (wire, share) = match *gate {
                        Gate::Constant { out, value } => (out, value),
                        Gate::Add { out, left, right } => {
                            (out, party.wires[&left].checked_add(party.wires[&right])?)
                        }
                        Gate::Sub { out, left, right } => {
                            (out, party.wires[&left].checked_sub(party.wires[&right])?)
                        }
                        Gate::BooleanCombine {
                            out,
                            left,
                            right,
                            product,
                            exclusive,
                        } => {
                            let product = party.wires[&product];
                            let sum = party.wires[&left].checked_add(party.wires[&right])?;
                            let union = sum.checked_sub(product)?;
                            (
                                out,
                                if exclusive {
                                    union.checked_sub(product)?
                                } else {
                                    union
                                },
                            )
                        }
                        Gate::Scale { out, input, scalar } => {
                            (out, party.wires[&input].checked_mul(scalar)?)
                        }
                    };
                    party.wires.insert(wire, share);
                }
            }
            Step::Multiply(batch) => {
                multiply_batch(&sharing, &mut parties, batch)?;
                stats.multiplication_batches += 1;
                stats.opened_masks += 2 * batch.len();
            }
            Step::ScaleDown(batch) => {
                truncate_batch(&sharing, &mut parties, batch)?;
                stats.scale_down_batches += 1;
                stats.opened_masks += batch.len();
            }
        }
    }

    let mut outputs = BTreeMap::<PartyId, BTreeMap<Wire, Element>>::new();
    for reveal in &plan.reveals {
        // This inbox is routed to a single recipient. No other party receives it.
        let inbox: Vec<_> = sharing
            .points()
            .iter()
            .copied()
            .zip(parties.iter().map(|party| party.wires[&reveal.wire]))
            .collect();
        let result = sharing.reconstruct(&inbox)?;
        outputs
            .entry(reveal.recipient)
            .or_default()
            .insert(reveal.wire, result);
    }
    Ok(Run { outputs, stats })
}

fn multiply_batch(
    sharing: &Shamir,
    parties: &mut [Party],
    batch: &[(Wire, Wire, Wire)],
) -> Result<(), MpcError> {
    let mut pending = Vec::with_capacity(parties.len());
    for party in parties.iter_mut() {
        let mut row = Vec::with_capacity(batch.len());
        for &(wire, left, right) in batch {
            // Validation sets the exact inventory, and every slot is popped once.
            let triple = party
                .triples
                .pop_front()
                .expect("validated triple inventory");
            row.push(MaskedGate {
                wire,
                d: party.wires[&left].checked_sub(triple.a)?,
                e: party.wires[&right].checked_sub(triple.b)?,
                triple,
            });
        }
        pending.push(row);
    }

    // Broadcast only masked shares. Every simulated recipient reads this
    // immutable broadcast inbox. The private triple shares stay in pending.
    let broadcast: Vec<_> = (0..batch.len())
        .map(|gate| {
            let points = sharing.points().iter().copied();
            let d = points
                .clone()
                .zip(pending.iter().map(|row| row[gate].d))
                .collect::<Vec<_>>();
            let e = points
                .zip(pending.iter().map(|row| row[gate].e))
                .collect::<Vec<_>>();
            (d, e)
        })
        .collect();
    for (party, row) in parties.iter_mut().zip(pending) {
        for (gate, (d_shares, e_shares)) in row.into_iter().zip(&broadcast) {
            let d = sharing.reconstruct(d_shares)?;
            let e = sharing.reconstruct(e_shares)?;
            let product = gate
                .triple
                .c
                .checked_add(d.checked_mul(gate.triple.b)?)?
                .checked_add(e.checked_mul(gate.triple.a)?)?
                .checked_add(d.checked_mul(e)?)?;
            party.wires.insert(gate.wire, product);
        }
    }
    Ok(())
}

fn truncate_batch(
    sharing: &Shamir,
    parties: &mut [Party],
    batch: &[ScaleDown],
) -> Result<(), MpcError> {
    let mut pending = Vec::with_capacity(parties.len());
    for party in parties.iter_mut() {
        let mut row = Vec::with_capacity(batch.len());
        for gate in batch {
            let mask = party
                .truncations
                .pop_front()
                .expect("validated truncation inventory");
            let masked_share = party.wires[&gate.input].checked_add(mask.r)?;
            row.push((masked_share, mask.k));
        }
        pending.push(row);
    }
    let broadcast: Vec<_> = (0..batch.len())
        .map(|gate| {
            sharing
                .points()
                .iter()
                .copied()
                .zip(pending.iter().map(|row| row[gate].0))
                .collect::<Vec<_>>()
        })
        .collect();
    for (party, row) in parties.iter_mut().zip(pending) {
        for ((gate, (_, k)), shares) in batch.iter().zip(row).zip(&broadcast) {
            let opened = sharing.reconstruct(shares)?;
            let scale = gate
                .fixed
                .scale()
                .map_err(|_| MpcError::InvalidScaleDown("invalid precision"))?;
            party
                .wires
                .insert(gate.out, truncation::finish(opened, k, scale as i64)?);
        }
    }
    Ok(())
}

fn validate(
    field: PrimeField,
    party_count: usize,
    plan: &Plan,
    values: &BTreeMap<PartyId, BTreeMap<Wire, Element>>,
) -> Result<usize, MpcError> {
    fn check_party(party_count: usize, party: PartyId) -> Result<(), MpcError> {
        if !(1..=party_count).contains(&party) {
            return Err(MpcError::UnknownParty(party));
        }
        Ok(())
    }

    fn check_wire(wires: &BTreeSet<Wire>, wire: Wire) -> Result<(), MpcError> {
        if !wires.contains(&wire) {
            return Err(MpcError::MissingWire(wire));
        }
        Ok(())
    }

    fn allocate(wires: &mut BTreeSet<Wire>, wire: Wire) -> Result<(), MpcError> {
        if !wires.insert(wire) {
            return Err(MpcError::DuplicateWire(wire));
        }
        Ok(())
    }

    let mut wires = BTreeSet::new();
    let mut ownership = BTreeSet::new();
    for input in &plan.inputs {
        check_party(party_count, input.owner)?;
        allocate(&mut wires, input.wire)?;
        ownership.insert((input.owner, input.wire));
        let value = values
            .get(&input.owner)
            .and_then(|map| map.get(&input.wire))
            .ok_or(MpcError::MissingInput(input.wire))?;
        if value.field() != field {
            return Err(MpcError::WrongField);
        }
    }
    for (&owner, map) in values {
        check_party(party_count, owner)?;
        for &wire in map.keys() {
            if !ownership.contains(&(owner, wire)) {
                return Err(MpcError::UnexpectedInput { owner, wire });
            }
        }
    }

    let mut num_triples = 0;
    for step in &plan.steps {
        match step {
            Step::Local(Gate::Constant { out, value }) => {
                if value.field() != field {
                    return Err(MpcError::WrongField);
                }
                allocate(&mut wires, *out)?;
            }
            Step::Local(Gate::Add { out, left, right } | Gate::Sub { out, left, right }) => {
                check_wire(&wires, *left)?;
                check_wire(&wires, *right)?;
                allocate(&mut wires, *out)?;
            }
            Step::Local(Gate::BooleanCombine {
                out,
                left,
                right,
                product,
                ..
            }) => {
                for wire in [left, right, product] {
                    check_wire(&wires, *wire)?;
                }
                allocate(&mut wires, *out)?;
            }
            Step::Local(Gate::Scale { out, input, scalar }) => {
                if scalar.field() != field {
                    return Err(MpcError::WrongField);
                }
                check_wire(&wires, *input)?;
                allocate(&mut wires, *out)?;
            }
            Step::Multiply(batch) => {
                if batch.is_empty() {
                    return Err(MpcError::EmptyBatch);
                }
                // Whole batch dependency validation uses only earlier wires.
                for &(_, left, right) in batch {
                    check_wire(&wires, left)?;
                    check_wire(&wires, right)?;
                }
                for &(out, _, _) in batch {
                    allocate(&mut wires, out)?;
                }
                num_triples += batch.len();
            }
            Step::ScaleDown(batch) => {
                if batch.is_empty() {
                    return Err(MpcError::EmptyScaleDown);
                }
                for gate in batch {
                    check_wire(&wires, gate.input)?;
                    gate.mask_max_k(field).map_err(MpcError::InvalidScaleDown)?;
                }
                for gate in batch {
                    allocate(&mut wires, gate.out)?;
                }
            }
        }
    }

    if plan.reveals.is_empty() {
        return Err(MpcError::NoReveals);
    }
    let mut reveals = BTreeSet::new();
    for reveal in &plan.reveals {
        check_wire(&wires, reveal.wire)?;
        check_party(party_count, reveal.recipient)?;
        if !reveals.insert((reveal.recipient, reveal.wire)) {
            return Err(MpcError::DuplicateReveal {
                wire: reveal.wire,
                recipient: reveal.recipient,
            });
        }
    }
    Ok(num_triples)
}

//! Typed bytecode and checked scheduling for .npc artifacts.
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::fixed::{Decimal, FixedConfig};
use crate::{Gate, Input, PartyId, Plan, PrimeField, Reveal, ScaleDown, Step, Wire};

const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueType {
    Int,
    Fixed,
    Bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum InputType {
    Int { min: i64, max: i64 },
    Fixed { min: String, max: String },
    Bool,
}

impl InputType {
    pub const fn value_type(&self) -> ValueType {
        match self {
            Self::Int { .. } => ValueType::Int,
            Self::Fixed { .. } => ValueType::Fixed,
            Self::Bool => ValueType::Bool,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputSpec {
    pub name: String,
    pub owner: PartyId,
    pub kind: InputType,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Literal {
    Int(i64),
    Fixed(String),
    Bool(bool),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Constant { value: Literal },
    Add { left: Wire, right: Wire },
    Sub { left: Wire, right: Wire },
    Mul { left: Wire, right: Wire },
    MulConst { input: Wire, scalar: Wire },
    Neg { input: Wire },
    BoolToInt { input: Wire },
    IntToFixed { input: Wire },
    And { left: Wire, right: Wire },
    Or { left: Wire, right: Wire },
    Xor { left: Wire, right: Wire },
    Not { input: Wire },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instruction {
    pub result_type: ValueType,
    pub operation: Operation,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputSpec {
    pub name: String,
    pub wire: Wire,
    pub recipient: PartyId,
}

/// Input wires are numbered in declaration order. Each instruction appends one wire.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bytecode {
    pub name: String,
    pub field_prime: u64,
    pub threshold: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed: Option<FixedConfig>,
    pub parties: Vec<String>,
    pub inputs: Vec<InputSpec>,
    pub instructions: Vec<Instruction>,
    pub outputs: Vec<OutputSpec>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    /// Secret multiplications opening together, before this layer's local gates.
    pub multiply: Vec<Wire>,
    pub local: Vec<Wire>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scale_down: Vec<Wire>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub format_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub bytecode: Bytecode,
    pub layers: Vec<Layer>,
    pub beaver_triples: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub truncation_masks: usize,
}

#[derive(Debug)]
pub struct Prepared {
    pub field: PrimeField,
    pub plan: Plan,
    pub output_types: Vec<ValueType>,
}

#[derive(Debug, Clone, Copy)]
pub enum Site {
    Settings,
    Input(usize),
    Instruction(usize),
    Output(usize),
}

#[derive(Debug, Error)]
#[error("{message}")]
pub struct ValidationError {
    pub site: Site,
    message: String,
}

impl ValidationError {
    fn at(site: Site) -> impl Fn(String) -> Self {
        move |message| Self { site, message }
    }
}

impl Artifact {
    pub fn build(bytecode: Bytecode) -> Result<Self, ValidationError> {
        let checked = check(&bytecode)?;
        Ok(Self {
            format_version: FORMAT_VERSION,
            source: None,
            bytecode,
            layers: checked.layers,
            beaver_triples: checked.triples,
            truncation_masks: checked.masks,
        })
    }

    /// Validate typed instructions, dependencies, and resource counts at the file boundary.
    pub fn prepare(&self) -> Result<Prepared, ValidationError> {
        let error = ValidationError::at(Site::Settings);
        if self.format_version != FORMAT_VERSION {
            return Err(error(format!(
                "unsupported artifact version {}",
                self.format_version
            )));
        }
        let checked = check(&self.bytecode)?;
        if self.layers != checked.layers
            || self.beaver_triples != checked.triples
            || self.truncation_masks != checked.masks
        {
            return Err(error(
                "artifact schedule or triple count / truncation inventory does not match its instructions".into(),
            ));
        }
        Ok(checked.prepared)
    }
}

struct Checked {
    prepared: Prepared,
    layers: Vec<Layer>,
    triples: usize,
    masks: usize,
}

#[derive(Clone, Copy)]
struct WireInfo {
    kind: ValueType,
    min: i128,
    max: i128,
    public: bool,
    depth: usize,
}

impl WireInfo {
    fn new(kind: ValueType, min: i128, max: i128, public: bool, depth: usize) -> Self {
        Self {
            kind,
            min,
            max,
            public,
            depth,
        }
    }

    fn validate_range(self, field: PrimeField) -> Result<(), String> {
        let limit = i128::from(field.modulus() / 2);
        if self.min > self.max {
            return Err(format!("reversed range {}..{}", self.min, self.max));
        }
        if self.min < -limit || self.max > limit {
            return Err(format!(
                "range {}..{} exceeds the centered range -{limit}..{limit} of field {}",
                self.min,
                self.max,
                field.modulus(),
            ));
        }
        Ok(())
    }
}

#[derive(Default)]
struct PendingLayer {
    declared: Layer,
    locals: Vec<Gate>,
    products: Vec<(Wire, Wire, Wire)>,
    truncations: Vec<ScaleDown>,
}

struct Schedule {
    layers: Vec<PendingLayer>,
    next_wire: Wire,
}

impl Schedule {
    fn temporary(&mut self) -> Wire {
        let wire = self.next_wire;
        self.next_wire += 1;
        wire
    }

    fn layer(&mut self, depth: usize) -> &mut PendingLayer {
        self.layers
            .resize_with(self.layers.len().max(depth + 1), PendingLayer::default);
        &mut self.layers[depth]
    }

    fn local(&mut self, depth: usize, wire: Wire, gate: Gate) {
        let layer = self.layer(depth);
        layer.declared.local.push(wire);
        layer.locals.push(gate);
    }

    fn product(&mut self, depth: usize, out: Wire, left: Wire, right: Wire) {
        let layer = self.layer(depth);
        layer.declared.multiply.push(out);
        layer.products.push((out, left, right));
    }

    fn truncate(&mut self, depth: usize, gate: ScaleDown) {
        let layer = self.layer(depth);
        layer.declared.scale_down.push(gate.out);
        layer.truncations.push(gate);
    }
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn fixed_setting(config: Option<FixedConfig>) -> Result<FixedConfig, String> {
    config.ok_or_else(|| "fixed values require binary fixed-point settings".into())
}

pub fn fixed_bounds(min: &str, max: &str) -> Result<(Decimal, Decimal), String> {
    let min = min.parse::<Decimal>().map_err(|e| e.to_string())?;
    let max = max.parse::<Decimal>().map_err(|e| e.to_string())?;
    if min > max {
        return Err("reversed fixed-point input range".into());
    }
    Ok((min, max))
}

fn check(code: &Bytecode) -> Result<Checked, ValidationError> {
    let settings = ValidationError::at(Site::Settings);
    let field = PrimeField::new(code.field_prime).map_err(|e| settings(e.to_string()))?;
    if let Some(config) = code.fixed {
        config.scale().map_err(|e| settings(e.to_string()))?;
    }
    let count = code.parties.len();
    if code.threshold == 0
        || code.threshold > count.saturating_sub(1) / 2
        || count as u128 >= u128::from(code.field_prime)
    {
        return Err(settings(
            "require 1 <= threshold, 2t < number of parties, and party count < field prime".into(),
        ));
    }
    let parties: BTreeSet<_> = code.parties.iter().collect();
    if !identifier(&code.name)
        || parties.len() != count
        || !parties.iter().all(|name| identifier(name))
    {
        return Err(settings(
            "circuit and party identifiers must be valid, with unique party names".into(),
        ));
    }

    let mut infos = Vec::new();
    let mut input_names = BTreeSet::new();
    let mut inputs = Vec::new();
    for (wire, input) in code.inputs.iter().enumerate() {
        let error = ValidationError::at(Site::Input(wire));
        if !identifier(&input.name) || !input_names.insert(&input.name) {
            return Err(error(format!(
                "invalid or duplicate input name {}",
                input.name
            )));
        }
        if !(1..=count).contains(&input.owner) {
            return Err(error(format!("unknown input owner {}", input.owner)));
        }
        let (min, max) = match &input.kind {
            InputType::Int { min, max } => (*min, *max),
            InputType::Bool => (0, 1),
            InputType::Fixed { min, max } => {
                let config = fixed_setting(code.fixed).map_err(&error)?;
                let (min, max) = fixed_bounds(min, max).map_err(&error)?;
                (
                    config.encode(min).map_err(|e| error(e.to_string()))?,
                    config.encode(max).map_err(|e| error(e.to_string()))?,
                )
            }
        };
        let (min, max) = (i128::from(min), i128::from(max));
        let info = WireInfo::new(input.kind.value_type(), min, max, false, 0);
        info.validate_range(field).map_err(error)?;
        infos.push(info);
        inputs.push(Input {
            wire,
            owner: input.owner,
        });
    }

    let mut schedule = Schedule {
        layers: vec![PendingLayer::default()],
        next_wire: code.inputs.len() + code.instructions.len(),
    };
    for (index, instruction) in code.instructions.iter().enumerate() {
        let error = ValidationError::at(Site::Instruction(index));
        let wire = infos.len();
        let info =
            lower(field, code.fixed, wire, instruction, &infos, &mut schedule).map_err(error)?;
        infos.push(info);
    }

    let mut reveals = Vec::new();
    let mut output_types = Vec::new();
    let mut output_names = BTreeSet::new();
    let mut output_wires = BTreeSet::new();
    for (index, output) in code.outputs.iter().enumerate() {
        let error = ValidationError::at(Site::Output(index));
        let info = infos
            .get(output.wire)
            .ok_or_else(|| error(format!("undefined output wire {}", output.wire)))?;
        if !identifier(&output.name)
            || !(1..=count).contains(&output.recipient)
            || !output_names.insert((output.recipient, &output.name))
            || !output_wires.insert((output.recipient, output.wire))
        {
            return Err(error(
                "invalid or duplicate output for this recipient".into(),
            ));
        }
        reveals.push(Reveal {
            wire: output.wire,
            recipient: output.recipient,
        });
        output_types.push(info.kind);
    }
    if reveals.is_empty() {
        return Err(settings(
            "at least one output declaration is required".into(),
        ));
    }
    let mut steps = Vec::new();
    let mut layers = Vec::new();
    let mut triples = 0;
    let mut masks = 0;
    for layer in schedule.layers {
        if !layer.products.is_empty() {
            triples += layer.products.len();
            steps.push(Step::Multiply(layer.products));
        }
        if !layer.truncations.is_empty() {
            masks += layer.truncations.len();
            steps.push(Step::ScaleDown(layer.truncations));
        }
        steps.extend(layer.locals.into_iter().map(Step::Local));
        layers.push(layer.declared);
    }
    Ok(Checked {
        prepared: Prepared {
            field,
            plan: Plan {
                inputs,
                steps,
                reveals,
            },
            output_types,
        },
        layers,
        triples,
        masks,
    })
}

fn lower(
    field: PrimeField,
    fixed: Option<FixedConfig>,
    out: Wire,
    instruction: &Instruction,
    infos: &[WireInfo],
    schedule: &mut Schedule,
) -> Result<WireInfo, String> {
    let operand = |wire: Wire| {
        infos
            .get(wire)
            .copied()
            .ok_or_else(|| format!("wire {wire} is unavailable"))
    };
    let typed = |wire, kind| {
        let info = operand(wire)?;
        if info.kind != kind {
            return Err(format!(
                "wire {wire} has type {:?}, expected {kind:?}",
                info.kind
            ));
        }
        Ok(info)
    };
    let numeric = |wire| {
        let info = operand(wire)?;
        if info.kind == ValueType::Bool {
            return Err(format!("wire {wire} is Boolean; expected int or fixed"));
        }
        Ok(info)
    };
    let scalar = |value: i64| field.encode_signed(value).map_err(|e| e.to_string());

    let info = match &instruction.operation {
        Operation::Constant { value } => {
            let (number, kind) = match value {
                Literal::Int(number) => (*number, ValueType::Int),
                Literal::Bool(boolean) => (i64::from(*boolean), ValueType::Bool),
                Literal::Fixed(decimal) => {
                    let decimal = decimal
                        .parse()
                        .map_err(|e: crate::fixed::FixedError| e.to_string())?;
                    (
                        fixed_setting(fixed)?
                            .encode(decimal)
                            .map_err(|e| e.to_string())?,
                        ValueType::Fixed,
                    )
                }
            };
            schedule.local(
                0,
                out,
                Gate::Constant {
                    out,
                    value: scalar(number)?,
                },
            );
            WireInfo::new(kind, i128::from(number), i128::from(number), true, 0)
        }
        Operation::Add { left, right } | Operation::Sub { left, right } => {
            let (left, right) = (*left, *right);
            let a = numeric(left)?;
            let b = typed(right, a.kind)?;
            let (min, max, gate) = if matches!(instruction.operation, Operation::Add { .. }) {
                (a.min + b.min, a.max + b.max, Gate::Add { out, left, right })
            } else {
                (a.min - b.max, a.max - b.min, Gate::Sub { out, left, right })
            };
            let depth = a.depth.max(b.depth);
            schedule.local(depth, out, gate);
            WireInfo::new(a.kind, min, max, a.public && b.public, depth)
        }
        Operation::Mul { left, right }
        | Operation::MulConst {
            input: left,
            scalar: right,
        } => {
            let (left, right) = (*left, *right);
            let a = numeric(left)?;
            let b = typed(right, a.kind)?;
            if matches!(instruction.operation, Operation::MulConst { .. }) && !b.public {
                return Err("mul_const requires a public scalar as its second operand".into());
            }
            let candidates = [a.min * b.min, a.min * b.max, a.max * b.min, a.max * b.max];
            let min = *candidates.iter().min().unwrap();
            let max = *candidates.iter().max().unwrap();
            let info = WireInfo::new(a.kind, min, max, a.public && b.public, a.depth.max(b.depth));
            info.validate_range(field)?;
            if a.kind == ValueType::Fixed {
                let config = fixed_setting(fixed)?;
                let scale = i128::from(config.scale().map_err(|e| e.to_string())?);
                // An exactly divisible public product can remain a public constant.
                if info.public && min % scale == 0 {
                    let scaled = min / scale;
                    schedule.local(
                        0,
                        out,
                        Gate::Constant {
                            out,
                            value: scalar(scaled as i64)?,
                        },
                    );
                    WireInfo::new(a.kind, scaled, scaled, true, 0)
                } else {
                    let input = schedule.temporary();
                    let raw_depth = product(field, schedule, input, (left, a), (right, b))?;
                    let gate = ScaleDown {
                        out,
                        input,
                        fixed: config,
                        raw_min: min as i64,
                        raw_max: max as i64,
                    };
                    gate.mask_max_k(field)?;
                    let depth = raw_depth + 1;
                    schedule.truncate(depth, gate);
                    WireInfo::new(
                        a.kind,
                        min.div_euclid(scale),
                        (max + scale - 1).div_euclid(scale),
                        false,
                        depth,
                    )
                }
            } else {
                let depth = product(field, schedule, out, (left, a), (right, b))?;
                WireInfo { depth, ..info }
            }
        }
        Operation::Neg { input } => {
            let input = *input;
            let arg = numeric(input)?;
            schedule.local(
                arg.depth,
                out,
                Gate::Scale {
                    out,
                    input,
                    scalar: field.one().negate(),
                },
            );
            WireInfo::new(arg.kind, -arg.max, -arg.min, arg.public, arg.depth)
        }
        Operation::BoolToInt { input } | Operation::IntToFixed { input } => {
            let input = *input;
            let (source, target, multiplier) = match instruction.operation {
                Operation::BoolToInt { .. } => (ValueType::Bool, ValueType::Int, 1),
                _ => (
                    ValueType::Int,
                    ValueType::Fixed,
                    fixed_setting(fixed)?.scale().map_err(|e| e.to_string())? as i64,
                ),
            };
            let arg = typed(input, source)?;
            schedule.local(
                arg.depth,
                out,
                Gate::Scale {
                    out,
                    input,
                    scalar: scalar(multiplier)?,
                },
            );
            let multiplier = i128::from(multiplier);
            WireInfo::new(
                target,
                arg.min * multiplier,
                arg.max * multiplier,
                arg.public,
                arg.depth,
            )
        }
        Operation::And { left, right }
        | Operation::Or { left, right }
        | Operation::Xor { left, right } => {
            let (left, right) = (*left, *right);
            let a = typed(left, ValueType::Bool)?;
            let b = typed(right, ValueType::Bool)?;
            let is_and = matches!(instruction.operation, Operation::And { .. });
            let exclusive = matches!(instruction.operation, Operation::Xor { .. });
            if a.public && b.public {
                let (a, b) = (a.min != 0, b.min != 0);
                let result = if is_and {
                    a && b
                } else if exclusive {
                    a ^ b
                } else {
                    a || b
                };
                let value = i64::from(result);
                schedule.local(
                    0,
                    out,
                    Gate::Constant {
                        out,
                        value: scalar(value)?,
                    },
                );
                WireInfo::new(
                    ValueType::Bool,
                    i128::from(value),
                    i128::from(value),
                    true,
                    0,
                )
            } else {
                let destination = if is_and { out } else { schedule.temporary() };
                let depth = product(field, schedule, destination, (left, a), (right, b))?;
                if !is_and {
                    schedule.local(
                        depth,
                        out,
                        Gate::BooleanCombine {
                            out,
                            left,
                            right,
                            product: destination,
                            exclusive,
                        },
                    );
                }
                WireInfo::new(ValueType::Bool, 0, 1, false, depth)
            }
        }
        Operation::Not { input } => {
            let input = *input;
            let arg = typed(input, ValueType::Bool)?;
            let one = schedule.temporary();
            schedule.local(
                0,
                one,
                Gate::Constant {
                    out: one,
                    value: field.one(),
                },
            );
            schedule.local(
                arg.depth,
                out,
                Gate::Sub {
                    out,
                    left: one,
                    right: input,
                },
            );
            WireInfo::new(
                ValueType::Bool,
                1 - arg.max,
                1 - arg.min,
                arg.public,
                arg.depth,
            )
        }
    };
    if info.kind != instruction.result_type {
        return Err(format!(
            "gate produces {:?}, declared result is {:?}",
            info.kind, instruction.result_type
        ));
    }
    info.validate_range(field)?;
    Ok(info)
}

fn product(
    field: PrimeField,
    schedule: &mut Schedule,
    out: Wire,
    left: (Wire, WireInfo),
    right: (Wire, WireInfo),
) -> Result<usize, String> {
    let ((left, a), (right, b)) = (left, right);
    let depth = a.depth.max(b.depth);
    if a.public || b.public {
        let (input, scalar) = if b.public {
            (left, b.min)
        } else {
            (right, a.min)
        };
        let scalar = field
            .encode_signed(scalar as i64)
            .map_err(|e| e.to_string())?;
        schedule.local(depth, out, Gate::Scale { out, input, scalar });
        Ok(depth)
    } else {
        schedule.product(depth + 1, out, left, right);
        Ok(depth + 1)
    }
}

/// Names can also safely be used as the basename of a per-party JSON file.
pub fn identifier(name: &str) -> bool {
    let mut chars = name.bytes();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

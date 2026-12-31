//! Compiler for the sectioned, typed .npc source language.
use std::collections::{BTreeMap, BTreeSet};

use circuit::artifact::{
    identifier, Artifact, Bytecode, InputSpec, InputType, Instruction, Literal, Operation,
    OutputSpec, Site, ValueType,
};
use circuit::fixed::FixedConfig;
use circuit::{PartyId, Wire};
use thiserror::Error;

#[derive(Debug, Error)]
#[error("line {line}: {message}")]
pub struct CompileError {
    pub line: usize,
    message: String,
}

type Result<T> = std::result::Result<T, CompileError>;

#[derive(Clone, Copy)]
struct Line<'a> {
    number: usize,
    text: &'a str,
}

impl Line<'_> {
    fn error(self, message: impl Into<String>) -> CompileError {
        CompileError {
            line: self.number,
            message: message.into(),
        }
    }

    fn require_name(self, name: &str) -> Result<()> {
        if !identifier(name) || matches!(name, "true" | "false") {
            return Err(self.error(format!("invalid identifier {name:?}")));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Section {
    Settings,
    Parties,
    Inputs,
    Constants,
    Body,
    Outputs,
}

impl Section {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "settings" => Self::Settings,
            "parties" => Self::Parties,
            "inputs" => Self::Inputs,
            "constants" => Self::Constants,
            "body" => Self::Body,
            "outputs" => Self::Outputs,
            _ => return None,
        })
    }
}

pub fn compile(source: &str) -> Result<Artifact> {
    let mut lines = source.lines().enumerate().filter_map(|(index, text)| {
        let text = text.split_once('#').map_or(text, |(start, _)| start);
        let text = text
            .split_once("//")
            .map_or(text, |(start, _)| start)
            .trim();
        (!text.is_empty()).then_some(Line {
            number: index + 1,
            text,
        })
    });

    let first = Line {
        number: 1,
        text: "",
    };
    let header = lines
        .next()
        .ok_or_else(|| first.error("expected 'circuit <name>'"))?;
    let header_parts: Vec<_> = header.text.split_whitespace().collect();
    let ["circuit", name] = header_parts.as_slice() else {
        return Err(header.error("expected 'circuit <name>'"));
    };
    header.require_name(name)?;
    let version = lines
        .next()
        .ok_or_else(|| header.error("expected 'version 1'"))?;
    if !version.text.split_whitespace().eq(["version", "1"]) {
        return Err(version.error("expected source version 1"));
    }

    let mut sections = BTreeMap::<Section, (Line, Vec<Line>)>::new();
    let mut active = None;
    for line in lines {
        if let Some(title) = line.text.strip_suffix(':') {
            let section = Section::parse(title.trim())
                .ok_or_else(|| line.error(format!("unknown section {title:?}")))?;
            if active.is_some_and(|previous| previous >= section) {
                return Err(line.error("sections must be unique and in declaration order"));
            }
            sections.insert(section, (line, Vec::new()));
            active = Some(section);
        } else {
            let section = active.ok_or_else(|| line.error("expected 'settings:'"))?;
            sections.get_mut(&section).unwrap().1.push(line);
        }
    }

    let required = |section| {
        sections
            .get(&section)
            .ok_or_else(|| header.error(format!("missing {section:?} section")))
    };
    let (settings, settings_lines) = required(Section::Settings)?;
    let (_, parties_lines) = required(Section::Parties)?;
    let (_, input_lines) = required(Section::Inputs)?;
    let (_, body_lines) = required(Section::Body)?;
    let (output_header, output_lines) = required(Section::Outputs)?;
    if output_lines.is_empty() {
        return Err(output_header.error("at least one output declaration is required"));
    }

    let (field_prime, threshold, fixed) = parse_settings(*settings, settings_lines)?;
    let (parties, slots) = parse_parties(parties_lines)?;
    let mut builder = Builder {
        code: Bytecode {
            name: (*name).to_owned(),
            field_prime,
            threshold,
            fixed,
            parties,
            inputs: Vec::new(),
            instructions: Vec::new(),
            outputs: Vec::new(),
        },
        names: BTreeMap::new(),
        instruction_lines: Vec::new(),
    };
    for &line in input_lines {
        builder.input(line, &slots)?;
    }
    if let Some((_, constants)) = sections.get(&Section::Constants) {
        for &line in constants {
            builder.constant(line)?;
        }
    }
    for &line in body_lines {
        builder.binding(line)?;
    }
    for &line in output_lines {
        builder.output(line, &slots)?;
    }

    let mut artifact = Artifact::build(builder.code).map_err(|e| {
        let line = match e.site {
            Site::Settings => *settings,
            Site::Input(index) => input_lines[index],
            Site::Instruction(index) => builder.instruction_lines[index],
            Site::Output(index) => output_lines[index],
        };
        line.error(e.to_string())
    })?;
    artifact.source = Some(source.to_owned());
    Ok(artifact)
}

fn parse_settings(header: Line, lines: &[Line]) -> Result<(u64, usize, Option<FixedConfig>)> {
    let mut prime = None;
    let mut threshold = None;
    let mut fractional_bits = None;
    let mut keys = BTreeSet::new();
    for &line in lines {
        let (key, value) = assignment(line)?;
        if !keys.insert(key) {
            return Err(line.error(format!("duplicate setting {key}")));
        }
        match key {
            "field_prime" => {
                prime = Some(
                    value
                        .parse()
                        .map_err(|_| line.error("field_prime must be an unsigned integer"))?,
                )
            }
            "threshold" => {
                threshold = Some(
                    value
                        .parse()
                        .map_err(|_| line.error("threshold must be an unsigned integer"))?,
                )
            }
            "fixed_scale_mode" if value == "binary" => {}
            "fixed_scale_mode" => return Err(line.error("fixed_scale_mode must be binary")),
            "fixed_rounding" if value == "round_to_nearest" => {}
            "fixed_rounding" => return Err(line.error("fixed_rounding must be round_to_nearest")),
            "fixed_fractional_bits" => {
                fractional_bits = Some(value.parse().map_err(|_| {
                    line.error("fixed_fractional_bits must be an integer from 1 to 30")
                })?);
            }
            _ => return Err(line.error(format!("unknown setting {key}"))),
        }
    }
    let fixed = if keys.iter().any(|key| key.starts_with("fixed_")) {
        let fixed = FixedConfig {
            fractional_bits: fractional_bits
                .ok_or_else(|| header.error("missing fixed_fractional_bits setting"))?,
        };
        fixed.scale().map_err(|e| header.error(e.to_string()))?;
        Some(fixed)
    } else {
        None
    };
    Ok((
        prime.ok_or_else(|| header.error("missing field_prime setting"))?,
        threshold.ok_or_else(|| header.error("missing threshold setting"))?,
        fixed,
    ))
}

fn parse_parties<'a>(lines: &[Line<'a>]) -> Result<(Vec<String>, BTreeMap<&'a str, PartyId>)> {
    let mut parties = Vec::new();
    let mut slots = BTreeMap::new();
    for &line in lines {
        let names = line.text.strip_suffix(',').unwrap_or(line.text);
        for name in names.split(',').map(str::trim) {
            line.require_name(name)?;
            parties.push(name.to_owned());
            if slots.insert(name, parties.len()).is_some() {
                return Err(line.error(format!("duplicate party {name}")));
            }
        }
    }
    Ok((parties, slots))
}

struct Builder<'a> {
    code: Bytecode,
    names: BTreeMap<&'a str, Wire>,
    instruction_lines: Vec<Line<'a>>,
}

impl<'a> Builder<'a> {
    fn input(&mut self, line: Line<'a>, slots: &BTreeMap<&str, PartyId>) -> Result<()> {
        let tokens: Vec<_> = line.text.split_whitespace().collect();
        let [kind, name, "from", owner, rest @ ..] = tokens.as_slice() else {
            return Err(line.error("expected '<type> <name> from <party>'"));
        };
        let kind = value_type(line, kind)?;
        let kind = if kind == ValueType::Bool {
            if !rest.is_empty() {
                return Err(line.error("bool inputs take no range clause"));
            }
            InputType::Bool
        } else {
            let ["in", range @ ..] = rest else {
                return Err(
                    line.error("numeric inputs require an inclusive range, for example 'in -7..7'")
                );
            };
            let range = range.join(" ");
            let (min, max) = range
                .split_once("..")
                .ok_or_else(|| line.error("expected an inclusive numeric range min..max"))?;
            let (min, max) = (min.trim(), max.trim());
            if kind == ValueType::Int {
                InputType::Int {
                    min: integer(line, min)?,
                    max: integer(line, max)?,
                }
            } else {
                InputType::Fixed {
                    min: min.into(),
                    max: max.into(),
                }
            }
        };
        let owner = *slots
            .get(owner)
            .ok_or_else(|| line.error(format!("unknown input owner {owner}")))?;
        self.bind(line, name, self.code.inputs.len())?;
        self.code.inputs.push(InputSpec {
            name: (*name).into(),
            owner,
            kind,
        });
        Ok(())
    }

    fn constant(&mut self, line: Line<'a>) -> Result<()> {
        let (declaration, text) = assignment(line)?;
        let tokens: Vec<_> = declaration.split_whitespace().collect();
        let [kind, name] = tokens.as_slice() else {
            return Err(line.error("expected '<type> <name> = <literal>'"));
        };
        let result_type = value_type(line, kind)?;
        let operation = Operation::Constant {
            value: if result_type == ValueType::Fixed {
                Literal::Fixed(text.into())
            } else {
                literal(line, text)?
            },
        };
        let out = self.instruction(line, result_type, operation);
        self.bind(line, name, out)
    }

    fn binding(&mut self, line: Line<'a>) -> Result<()> {
        let (declaration, expression) = assignment(line)?;
        let tokens: Vec<_> = declaration.split_whitespace().collect();
        let ["let", kind, name] = tokens.as_slice() else {
            return Err(line.error("expected 'let <type> <name> = <gate>(...)'"));
        };
        let result_type = value_type(line, kind)?;
        let (gate, args) = expression
            .split_once('(')
            .and_then(|(name, args)| Some((name.trim(), args.strip_suffix(')')?)))
            .ok_or_else(|| line.error("expected a gate call such as mul(a, b)"))?;
        let args: Vec<_> = args.split(',').map(str::trim).collect();
        let operation = match (gate, args.as_slice()) {
            ("add" | "sub" | "mul" | "mul_const" | "and" | "or" | "xor", [left, right]) => {
                let left = self.operand(line, left)?;
                let right = self.operand(line, right)?;
                match gate {
                    "add" => Operation::Add { left, right },
                    "sub" => Operation::Sub { left, right },
                    "mul" => Operation::Mul { left, right },
                    "and" => Operation::And { left, right },
                    "or" => Operation::Or { left, right },
                    "xor" => Operation::Xor { left, right },
                    _ => Operation::MulConst {
                        input: left,
                        scalar: right,
                    },
                }
            }
            ("neg" | "not" | "bool_to_int" | "int_to_fixed", [input]) => {
                let input = self.operand(line, input)?;
                match gate {
                    "neg" => Operation::Neg { input },
                    "not" => Operation::Not { input },
                    "bool_to_int" => Operation::BoolToInt { input },
                    _ => Operation::IntToFixed { input },
                }
            }
            ("add" | "sub" | "mul" | "mul_const" | "and" | "or" | "xor", _) => {
                return Err(line.error(format!("{gate} expects two operands")));
            }
            ("neg" | "not" | "bool_to_int" | "int_to_fixed", _) => {
                return Err(line.error(format!("{gate} expects one operand")));
            }
            _ => return Err(line.error(format!("unknown gate {gate:?}"))),
        };
        let out = self.instruction(line, result_type, operation);
        self.bind(line, name, out)
    }

    fn output(&mut self, line: Line<'a>, slots: &BTreeMap<&str, PartyId>) -> Result<()> {
        let tokens: Vec<_> = line.text.split_whitespace().collect();
        let [name, "to", recipient] = tokens.as_slice() else {
            return Err(line.error("expected '<name> to <party>'"));
        };
        let wire = self.lookup(line, name)?;
        let recipient = *slots
            .get(recipient)
            .ok_or_else(|| line.error(format!("unknown output recipient {recipient}")))?;
        self.code.outputs.push(OutputSpec {
            name: (*name).into(),
            wire,
            recipient,
        });
        Ok(())
    }

    fn lookup(&self, line: Line, name: &str) -> Result<Wire> {
        self.names
            .get(name)
            .copied()
            .ok_or_else(|| line.error(format!("undefined wire {name:?}")))
    }

    fn operand(&mut self, line: Line<'a>, value: &'a str) -> Result<Wire> {
        if identifier(value) && !matches!(value, "true" | "false") {
            return self.lookup(line, value);
        }
        let value = literal(line, value)?;
        let result_type = match value {
            Literal::Int(_) => ValueType::Int,
            Literal::Fixed(_) => ValueType::Fixed,
            Literal::Bool(_) => ValueType::Bool,
        };
        Ok(self.instruction(line, result_type, Operation::Constant { value }))
    }

    fn instruction(
        &mut self,
        line: Line<'a>,
        result_type: ValueType,
        operation: Operation,
    ) -> Wire {
        let wire = self.code.inputs.len() + self.code.instructions.len();
        self.code.instructions.push(Instruction {
            result_type,
            operation,
        });
        self.instruction_lines.push(line);
        wire
    }

    fn bind(&mut self, line: Line, name: &'a str, wire: Wire) -> Result<()> {
        line.require_name(name)?;
        if self.names.insert(name, wire).is_some() {
            return Err(line.error(format!("duplicate wire {name}")));
        }
        Ok(())
    }
}

fn assignment(line: Line<'_>) -> Result<(&str, &str)> {
    line.text
        .split_once('=')
        .map(|(key, value)| (key.trim(), value.trim()))
        .ok_or_else(|| line.error("expected '='"))
}

fn value_type(line: Line, name: &str) -> Result<ValueType> {
    match name {
        "int" => Ok(ValueType::Int),
        "bool" => Ok(ValueType::Bool),
        "fixed" => Ok(ValueType::Fixed),
        _ => Err(line.error(format!(
            "unknown type {name:?}; expected int, fixed, or bool"
        ))),
    }
}

fn literal(line: Line, text: &str) -> Result<Literal> {
    match text {
        "true" => Ok(Literal::Bool(true)),
        "false" => Ok(Literal::Bool(false)),
        _ if text.contains('.') => Ok(Literal::Fixed(text.into())),
        _ => integer(line, text).map(Literal::Int),
    }
}

fn integer(line: Line, text: &str) -> Result<i64> {
    text.parse()
        .map_err(|_| line.error(format!("expected an integer, found {text:?}")))
}

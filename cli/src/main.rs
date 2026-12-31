use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use circuit::artifact::{fixed_bounds, Artifact, InputType, ValueType};
use circuit::fixed::Decimal;
use circuit::{Element, PartyId, PrimeField, Wire};
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

const USAGE: &str = "Usage:
  npc compile <source.npc> -o <plan.json>
  npc run <plan.json> --inputs-dir <directory> --outputs-dir <directory>";

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type PartyInputs = BTreeMap<PartyId, BTreeMap<Wire, Element>>;

fn main() -> ExitCode {
    match command(std::env::args_os().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("npc: {error}");
            ExitCode::FAILURE
        }
    }
}

fn command(args: Vec<OsString>) -> Result<()> {
    match args.as_slice() {
        [] => println!("{USAGE}"),
        [help] if help == "--help" || help == "-h" => println!("{USAGE}"),
        [cmd, source, flag, output] if cmd == "compile" && flag == "-o" => {
            compile_file(Path::new(source), Path::new(output))?;
        }
        [cmd, plan, flag1, path1, flag2, path2] if cmd == "run" => {
            let (inputs, outputs) = if flag1 == "--inputs-dir" && flag2 == "--outputs-dir" {
                (path1, path2)
            } else if flag1 == "--outputs-dir" && flag2 == "--inputs-dir" {
                (path2, path1)
            } else {
                return Err(USAGE.into());
            };
            run_file(Path::new(plan), Path::new(inputs), Path::new(outputs))?;
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn compile_file(source: &Path, output: &Path) -> Result<()> {
    let text = read_file(source)?;
    let artifact = compiler::compile(&text).map_err(|e| format!("{}:{e}", source.display()))?;
    let json = format!("{}\n", serde_json::to_string_pretty(&artifact)?);
    write_new(output, json.as_bytes())?;
    println!(
        "Compiled {} | {} parties | {} triples | {} online batches",
        artifact.bytecode.name,
        artifact.bytecode.parties.len(),
        artifact.beaver_triples,
        artifact
            .layers
            .iter()
            .filter(|layer| !layer.multiply.is_empty())
            .count(),
    );
    if artifact.truncation_masks != 0 {
        println!("Prepared {} scale-down masks", artifact.truncation_masks);
    }
    Ok(())
}

fn run_file(plan: &Path, inputs_dir: &Path, outputs_dir: &Path) -> Result<()> {
    let artifact: Artifact = serde_json::from_str(&read_file(plan)?)
        .map_err(|e| format!("{}: invalid plan JSON: {e}", plan.display()))?;
    let prepared = artifact
        .prepare()
        .map_err(|e| format!("{}: invalid plan: {e}", plan.display()))?;
    let values = read_inputs(&artifact, prepared.field, inputs_dir)?;
    let code = &artifact.bytecode;
    let run = mpc::run(
        prepared.field,
        code.parties.len(),
        code.threshold,
        &prepared.plan,
        &values,
    )?;
    let mut outputs = BTreeMap::<&str, BTreeMap<&str, Value>>::new();
    for (spec, kind) in code.outputs.iter().zip(prepared.output_types) {
        let element = run
            .outputs
            .get(&spec.recipient)
            .and_then(|received| received.get(&spec.wire))
            .ok_or("the runtime omitted a declared reveal")?;
        let value = match kind {
            ValueType::Int => Value::from(element.decode_signed()),
            ValueType::Fixed => {
                let config = code
                    .fixed
                    .ok_or("validated plan omitted fixed-point settings")?;
                Value::String(config.decode(element.decode_signed())?)
            }
            ValueType::Bool => match element.residue() {
                0 => Value::Bool(false),
                1 => Value::Bool(true),
                _ => return Err("the runtime returned an invalid Boolean output".into()),
            },
        };
        outputs
            .entry(&code.parties[spec.recipient - 1])
            .or_default()
            .insert(&spec.name, value);
    }
    write_outputs(outputs_dir, outputs)?;
    println!(
        "Ran {} | {} triples | {} online batches | {} masked values opened",
        code.name, run.stats.triples, run.stats.multiplication_batches, run.stats.opened_masks,
    );
    if run.stats.truncation_masks != 0 {
        println!(
            "Scale-down: {} masks | {} batches",
            run.stats.truncation_masks, run.stats.scale_down_batches
        );
    }
    Ok(())
}

fn read_inputs(artifact: &Artifact, field: PrimeField, directory: &Path) -> Result<PartyInputs> {
    let code = &artifact.bytecode;
    let mut owners = BTreeMap::<PartyId, Vec<(Wire, _)>>::new();
    for (wire, input) in code.inputs.iter().enumerate() {
        owners.entry(input.owner).or_default().push((wire, input));
    }

    let mut inputs = PartyInputs::new();
    for entry in fs::read_dir(directory).map_err(|e| format!("{}: {e}", directory.display()))? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let owner = code
            .parties
            .iter()
            .position(|name| path.file_stem().and_then(|s| s.to_str()) == Some(name))
            .map(|index| index + 1)
            .ok_or_else(|| format!("{}: no such party in this circuit", path.display()))?;
        let definitions = owners.get(&owner).map_or(&[][..], Vec::as_slice);
        let InputObject(mut supplied) = serde_json::from_str(&read_file(&path)?)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let mut party_values = BTreeMap::new();
        for &(wire, spec) in definitions {
            let value = supplied
                .remove(&spec.name)
                .ok_or_else(|| format!("{}: missing input {}", path.display(), spec.name))?;
            let input_error =
                |message: &str| format!("{}: input {} {message}", path.display(), spec.name);
            let element = match &spec.kind {
                InputType::Int { min, max } => {
                    let value = value
                        .as_i64()
                        .ok_or_else(|| input_error("must be a JSON integer"))?;
                    if !(*min..=*max).contains(&value) {
                        return Err(input_error(&format!(
                            "is outside declared range {min}..{max}"
                        ))
                        .into());
                    }
                    field.encode_signed(value)?
                }
                InputType::Fixed { min, max } => {
                    let text = value
                        .as_str()
                        .ok_or_else(|| input_error("must be a decimal string"))?;
                    let number = text
                        .parse::<Decimal>()
                        .map_err(|e| input_error(&e.to_string()))?;
                    let (lower, upper) = fixed_bounds(min, max)?;
                    if !(lower..=upper).contains(&number) {
                        return Err(input_error(&format!(
                            "is outside declared range {min}..{max}"
                        ))
                        .into());
                    }
                    let config = code
                        .fixed
                        .ok_or("validated plan omitted fixed-point settings")?;
                    field.encode_signed(config.encode(number)?)?
                }
                InputType::Bool => {
                    let value = value
                        .as_bool()
                        .ok_or_else(|| input_error("must be true or false"))?;
                    field.element(u64::from(value))
                }
            };
            party_values.insert(wire, element);
        }
        if let Some(name) = supplied.keys().next() {
            return Err(format!(
                "{}: input {name} is not owned by this party",
                path.display()
            )
            .into());
        }
        inputs.insert(owner, party_values);
    }

    for &owner in owners.keys() {
        if !inputs.contains_key(&owner) {
            let path = directory.join(format!("{}.json", code.parties[owner - 1]));
            return Err(format!("{}: missing input file", path.display()).into());
        }
    }
    Ok(inputs)
}

fn read_file(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()).into())
}

fn write_new(path: &Path, content: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
    if let Err(error) = file.write_all(content) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(io::Error::new(
            error.kind(),
            format!("{}: {error}", path.display()),
        ));
    }
    Ok(())
}

fn write_outputs(directory: &Path, outputs: BTreeMap<&str, BTreeMap<&str, Value>>) -> Result<()> {
    fs::create_dir_all(directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    if fs::read_dir(directory)?.next().transpose()?.is_some() {
        return Err(format!("{}: output directory must be empty", directory.display()).into());
    }
    let files: Vec<_> = outputs
        .into_iter()
        .map(|(party, outputs)| {
            let path = directory.join(format!("{party}.json"));
            Ok::<_, serde_json::Error>((
                path,
                format!("{}\n", serde_json::to_string_pretty(&outputs)?),
            ))
        })
        .collect::<std::result::Result<_, _>>()?;
    let mut written: Vec<PathBuf> = Vec::new();
    for (path, json) in files {
        if let Err(error) = write_new(&path, json.as_bytes()) {
            for path in written {
                let _ = fs::remove_file(path);
            }
            return Err(error.into());
        }
        written.push(path);
    }
    Ok(())
}

// The standard JSON map decoder overwrites a repeated key. Reject ambiguous inputs.
struct InputObject(BTreeMap<String, Value>);

impl<'de> Deserialize<'de> for InputObject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct InputVisitor;
        impl<'de> Visitor<'de> for InputVisitor {
            type Value = InputObject;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an object mapping input names to values")
            }

            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> std::result::Result<Self::Value, M::Error> {
                let mut inputs = BTreeMap::new();
                while let Some((key, value)) = map.next_entry::<String, Value>()? {
                    if inputs.insert(key.clone(), value).is_some() {
                        return Err(de::Error::custom(format!("duplicate input {key}")));
                    }
                }
                Ok(InputObject(inputs))
            }
        }
        deserializer.deserialize_map(InputVisitor)
    }
}

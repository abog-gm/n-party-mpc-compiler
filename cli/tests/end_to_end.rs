use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static SEQUENCE: AtomicUsize = AtomicUsize::new(0);
        loop {
            let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("npc-test-{}-{seq}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn compiler(source: &Path, plan: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_npc"))
        .arg("compile")
        .arg(source)
        .arg("-o")
        .arg(plan)
        .output()
        .unwrap()
}

fn runner(plan: &Path, inputs: &Path, outputs: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_npc"))
        .arg("run")
        .arg(plan)
        .arg("--inputs-dir")
        .arg(inputs)
        .arg("--outputs-dir")
        .arg(outputs)
        .output()
        .unwrap()
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn fails(output: Output, expected: &str) {
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains(expected), "{stderr}");
}

fn seven_party_inputs() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fixtures/seven_party")
}

fn seven_party_plan(scratch: &Scratch) -> PathBuf {
    let plan = scratch.path("plan.json");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/seven_party.npc");
    let status = success(compiler(&source, &plan));
    assert!(status.contains("7 parties | 3 triples | 2 online batches"));
    plan
}

#[test]
fn seven_party_source_compiles_and_runs_with_only_p7_output() {
    let scratch = Scratch::new();
    let plan = seven_party_plan(&scratch);
    let outputs = scratch.path("outputs");
    let status = success(runner(&plan, &seven_party_inputs(), &outputs));
    assert!(status.contains("3 triples | 2 online batches | 6 masked values opened"));
    assert!(!status.contains("73"));
    let files: Vec<_> = fs::read_dir(&outputs)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files, ["p7.json"]);
    let result: Value =
        serde_json::from_str(&fs::read_to_string(outputs.join("p7.json")).unwrap()).unwrap();
    assert_eq!(result, json!({"y": 73}));
}

#[test]
fn signed_inputs_boolean_conversion_and_public_constants_preserve_types() {
    let scratch = Scratch::new();
    let source = scratch.path("mixed.npc");
    fs::write(
        &source,
        r#"
circuit mixed
version 1
settings:
    field_prime = 257
    threshold = 1
parties:
    buyer, supplier, auditor
inputs:
    int x from buyer in -5..5
    bool enabled from supplier
constants:
    int rate = 7
body:
    let int bit = bool_to_int(enabled)
    let int bonus = mul_const(bit, rate)
    let int result = add(x, bonus)
outputs:
    result to auditor
    enabled to buyer
"#,
    )
    .unwrap();
    let inputs = scratch.path("inputs");
    fs::create_dir(&inputs).unwrap();
    fs::write(inputs.join("buyer.json"), r#"{"x":-4}"#).unwrap();
    fs::write(inputs.join("supplier.json"), r#"{"enabled":true}"#).unwrap();
    let plan = scratch.path("plan.json");
    let outputs = scratch.path("out");
    let status = success(compiler(&source, &plan));
    assert!(status.contains("0 triples | 0 online batches"));
    success(runner(&plan, &inputs, &outputs));
    let buyer: Value =
        serde_json::from_str(&fs::read_to_string(outputs.join("buyer.json")).unwrap()).unwrap();
    let auditor: Value =
        serde_json::from_str(&fs::read_to_string(outputs.join("auditor.json")).unwrap()).unwrap();
    assert_eq!(buyer, json!({"enabled":true}));
    assert_eq!(auditor, json!({"result":3}));
    assert!(!outputs.join("supplier.json").exists());

    fs::write(inputs.join("supplier.json"), r#"{"enabled":1}"#).unwrap();
    fails(
        runner(&plan, &inputs, &scratch.path("bad")),
        "must be true or false",
    );
}

#[test]
fn rejects_invalid_types_bounds_and_owners_before_compiling() {
    let scratch = Scratch::new();
    let source = scratch.path("bad.npc");
    let plan = scratch.path("plan.json");
    let seven = include_str!("../../examples/seven_party.npc");
    for (text, error) in [
        (seven.replace("int a", "element a"), "unknown type"),
        (
            seven.replace("int ab", "bool ab"),
            "declared result is Bool",
        ),
        (seven.replace("65537", "97"), "exceeds the centered range"),
        (seven.replace("0..7", "7..0"), "reversed range"),
        (
            seven.replace("from p1", "from missing"),
            "unknown input owner",
        ),
        (
            seven.replace("mul(a, b)", "mul_const(a, b)"),
            "requires a public scalar",
        ),
        (
            seven.replace("mul(a, b)", "mul(a, later)"),
            "undefined wire",
        ),
        (
            seven.replace("y to p7", "y to unknown"),
            "unknown output recipient",
        ),
    ] {
        fs::write(&source, text).unwrap();
        fails(compiler(&source, &plan), error);
        assert!(!plan.exists());
    }
}

#[test]
fn rejects_malformed_runtime_inputs_without_writing_output() {
    let scratch = Scratch::new();
    let inputs = scratch.path("inputs");
    let out = scratch.path("out");
    fs::create_dir(&inputs).unwrap();
    for entry in fs::read_dir(seven_party_inputs()).unwrap() {
        let entry = entry.unwrap();
        fs::copy(entry.path(), inputs.join(entry.file_name())).unwrap();
    }
    let plan = seven_party_plan(&scratch);
    for (contents, diagnostic) in [
        (r#"{"a":8}"#, "outside declared range"),
        (r#"{"a":3.5}"#, "must be a JSON integer"),
        (r#"{"a":3,"a":4}"#, "duplicate input a"),
        (r#"{"a":3,"b":4}"#, "not owned by this party"),
        (r#"{}"#, "missing input a"),
    ] {
        fs::write(inputs.join("p1.json"), contents).unwrap();
        fails(runner(&plan, &inputs, &out), diagnostic);
        assert!(!out.exists());
    }
}

#[test]
fn rejects_tampered_artifacts_before_running() {
    let scratch = Scratch::new();
    let plan = seven_party_plan(&scratch);
    let canonical: Value = serde_json::from_str(&fs::read_to_string(&plan).unwrap()).unwrap();
    assert_eq!(
        canonical["source"],
        include_str!("../../examples/seven_party.npc")
    );
    let mut legacy = canonical.clone();
    legacy.as_object_mut().unwrap().remove("source");
    fs::write(&plan, legacy.to_string()).unwrap();
    success(runner(
        &plan,
        &seven_party_inputs(),
        &scratch.path("legacy"),
    ));
    let out = scratch.path("out");
    let mut artifact = canonical.clone();
    artifact["layers"][1]["multiply"] = json!([]);
    fs::write(&plan, artifact.to_string()).unwrap();
    fails(
        runner(&plan, &seven_party_inputs(), &out),
        "schedule or triple count",
    );
    assert!(!out.exists());

    let mut artifact = canonical.clone();
    artifact["bytecode"]["parties"][6] = json!("../escaped");
    fs::write(&plan, artifact.to_string()).unwrap();
    fails(
        runner(&plan, &seven_party_inputs(), &out),
        "identifiers must be valid",
    );
    assert!(!out.exists());

    let mut artifact = canonical;
    artifact["bytecode"]["instructions"][0]["operation"]["left"] = json!(9000);
    fs::write(&plan, artifact.to_string()).unwrap();
    fails(
        runner(&plan, &seven_party_inputs(), &out),
        "wire 9000 is unavailable",
    );
    assert!(!out.exists());
}

#[test]
fn pdf_fixed_point_pipeline_handles_signed_products_and_recipient_types() {
    let scratch = Scratch::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let plan = scratch.path("fixed.plan.json");
    let out = scratch.path("out");
    let status = success(compiler(&root.join("examples/fixed_point.npc"), &plan));
    assert!(status.contains("1 triples | 1 online batches"));
    assert!(status.contains("2 scale-down masks"));
    let status = success(runner(&plan, &root.join("fixtures/fixed_point"), &out));
    assert!(status.contains("Scale-down: 2 masks | 2 batches"));
    assert_eq!(
        serde_json::from_str::<Value>(&fs::read_to_string(out.join("auditor.json")).unwrap())
            .unwrap(),
        json!({"product":"-3.375","result":"-0.6875"})
    );
    assert_eq!(
        serde_json::from_str::<Value>(&fs::read_to_string(out.join("buyer.json")).unwrap())
            .unwrap(),
        json!({"rejected":false})
    );
    assert_eq!(fs::read_dir(&out).unwrap().count(), 2);

    let mut artifact: Value = serde_json::from_str(&fs::read_to_string(&plan).unwrap()).unwrap();
    artifact["truncation_masks"] = json!(0);
    fs::write(&plan, artifact.to_string()).unwrap();
    fails(
        runner(
            &plan,
            &root.join("fixtures/fixed_point"),
            &scratch.path("tampered"),
        ),
        "truncation inventory",
    );
    assert!(!scratch.path("tampered").exists());
}

const NON_EXACT: &str = "
circuit non_exact
version 1
settings:
    field_prime = 65537
    threshold = 1
    fixed_scale_mode = binary
    fixed_fractional_bits = 3
    fixed_rounding = round_to_nearest
parties:
    p1, p2, p3
inputs:
    fixed a from p1 in -0.375..0.375
    fixed b from p2 in 0.375..0.375
constants:
    fixed fee = 0.125
body:
    let fixed result = mul(a, b)
    let fixed plus_fee = add(result, fee)
    let fixed negated = neg(result)
    let fixed difference = sub(plus_fee, fee)
outputs:
    result to p3
    negated to p3
    difference to p3
";

#[test]
fn non_exact_fixed_products_round_to_adjacent_values_and_reject_invalid_inputs() {
    let scratch = Scratch::new();
    let source = scratch.path("input.npc");
    let plan = scratch.path("plan.json");
    let inputs = scratch.path("inputs");
    fs::create_dir(&inputs).unwrap();
    fs::write(&source, NON_EXACT).unwrap();
    success(compiler(&source, &plan));
    fs::write(inputs.join("p2.json"), r#"{"b":"0.375"}"#).unwrap();
    for (index, number, candidates) in [
        (0, "0.375", ["0.125", "0.25"]),
        (1, "-0.375", ["-0.25", "-0.125"]),
    ] {
        fs::write(inputs.join("p1.json"), json!({"a":number}).to_string()).unwrap();
        for iteration in 0..12 {
            let out = scratch.path(&format!("out-{index}-{iteration}"));
            success(runner(&plan, &inputs, &out));
            let values: Value =
                serde_json::from_str(&fs::read_to_string(out.join("p3.json")).unwrap()).unwrap();
            let result = values["result"].as_str().unwrap();
            assert!(candidates.contains(&result), "{values}");
            assert_eq!(values["result"], values["difference"]);
            let expected_inverse = if let Some(positive) = result.strip_prefix('-') {
                positive.to_owned()
            } else {
                format!("-{result}")
            };
            assert_eq!(values["negated"], expected_inverse);
        }
    }
    for (input, error) in [
        (r#"{"a":"0.37501"}"#, "outside declared range"),
        (r#"{"a":0.375}"#, "must be a decimal string"),
        (r#"{"a":"1e-2"}"#, "expected a decimal"),
    ] {
        fs::write(inputs.join("p1.json"), input).unwrap();
        fails(runner(&plan, &inputs, &scratch.path("bad")), error);
        assert!(!scratch.path("bad").exists());
    }
}

#[test]
fn compiler_rejects_unsafe_fixed_products_masks_and_type_mismatches() {
    let scratch = Scratch::new();
    let source = scratch.path("input.npc");
    let plan = scratch.path("plan.json");
    for (text, diagnostic) in [
        (
            NON_EXACT.replace("0.375..0.375", "0.375..1000.375"),
            "exceeds the centered range",
        ),
        (
            NON_EXACT
                .replace("65537", "257")
                .replace("bits = 3", "bits = 5")
                .replace("0.375", "0.125"),
            "masked opening has too little room",
        ),
        (
            NON_EXACT.replace("bits = 3", "bits = 31"),
            "between 1 and 30",
        ),
        (
            NON_EXACT.replace(
                "fixed_rounding = round_to_nearest",
                "fixed_rounding = floor",
            ),
            "must be round_to_nearest",
        ),
        (
            NON_EXACT.replace("mul(a, b)", "mul(a, 2)"),
            "expected Fixed",
        ),
        (
            NON_EXACT
                .replace("fixed a", "int a")
                .replace("-0.375..0.375", "-1..1"),
            "expected Int",
        ),
    ] {
        fs::write(&source, text).unwrap();
        fails(compiler(&source, &plan), diagnostic);
        assert!(!plan.exists());
    }
}

#[test]
fn typed_boolean_gates_match_all_truth_tables() {
    let scratch = Scratch::new();
    let source = scratch.path("booleans.npc");
    fs::write(
        &source,
        "
circuit booleans
version 1
settings:
    field_prime = 97
    threshold = 1
parties:
    p1, p2, p3
inputs:
    bool a from p1
    bool b from p2
body:
    let bool both = and(a, b)
    let bool either = or(a, b)
    let bool exactly_one = xor(a, b)
    let bool not_a = not(a)
    let bool nested = or(both, not_a)
    let bool public_and = and(a, true)
    let int count = bool_to_int(exactly_one)
outputs:
    both to p3
    either to p3
    exactly_one to p3
    not_a to p3
    nested to p3
    public_and to p3
    count to p3
",
    )
    .unwrap();
    let plan = scratch.path("plan.json");
    let inputs = scratch.path("inputs");
    fs::create_dir(&inputs).unwrap();
    success(compiler(&source, &plan));
    for a in [false, true] {
        for b in [false, true] {
            fs::write(inputs.join("p1.json"), json!({"a":a}).to_string()).unwrap();
            fs::write(inputs.join("p2.json"), json!({"b":b}).to_string()).unwrap();
            let out = scratch.path(&format!("{a}-{b}"));
            success(runner(&plan, &inputs, &out));
            let result: Value =
                serde_json::from_str(&fs::read_to_string(out.join("p3.json")).unwrap()).unwrap();
            assert_eq!(
                result,
                json!({
                    "both": a && b, "either": a || b, "exactly_one": a ^ b, "not_a": !a,
                    "nested": (a && b) || !a, "public_and": a, "count": i64::from(a ^ b)
                })
            );
        }
    }
}

#[test]
fn four_historical_ckt_workloads_match_plaintext_over_48_runs() {
    let scratch = Scratch::new();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/historical");
    let inputs = scratch.path("inputs");
    fs::create_dir(&inputs).unwrap();
    for scenario in [
        "bonus_flag",
        "dual_guard_score",
        "max_min_selector",
        "escalation_penalty",
    ] {
        let artifact = scratch.path(&format!("{scenario}.json"));
        success(compiler(&root.join(format!("{scenario}.npc")), &artifact));
        for (index, (x, y)) in [(-4i64, 6i64), (3, 3), (11, -5)].into_iter().enumerate() {
            let (ge, eq) = (i64::from(x >= y), i64::from(x == y));
            for a in 0..=1 {
                for b in 0..=1 {
                    let (control, expected) = match scenario {
                        "bonus_flag" => {
                            let flag = (ge & a) | eq;
                            (
                                json!({"guard_bit_int":a}),
                                json!({"bonus_flag_int":flag,"result":x+y+7*flag}),
                            )
                        }
                        "dual_guard_score" => {
                            let flag = (ge & a) | (eq & b);
                            let override_flag = flag | b;
                            (
                                json!({"vip_bit_int":a,"manual_review_bit_int":b}),
                                json!({"bonus_flag_int":flag,"override_flag_int":override_flag,
                                    "result":3*x+2*y+17*flag+5*override_flag}),
                            )
                        }
                        "max_min_selector" => {
                            let spread = eq | a;
                            (
                                json!({"freeze_bit_int":a}),
                                json!({"max_xy":x.max(y),"min_xy":x.min(y),
                              "spread_flag_int":spread,"result":x.max(y)+2*x.min(y)+13*spread}),
                            )
                        }
                        _ => {
                            let (neq, gt, lt) = (1 - eq, i64::from(x > y), i64::from(x < y));
                            let decision = (gt & a) | (lt & b);
                            let penalty = neq & b;
                            (
                                json!({"one_const":1,"policy_a_bit_int":a,"policy_b_bit_int":b}),
                                json!({"neq_int":neq,"gt_int":gt,"lt_int":lt,"decision_int":decision,
                                    "penalty_int":penalty,"result":4*x+y+19*decision-3*penalty+2*eq}),
                            )
                        }
                    };
                    for (party, values) in [
                        ("p1", json!({"x":x})),
                        ("p2", json!({"y":y})),
                        ("p3", control),
                        ("p4", json!({"ge_xy_int":ge,"eq_xy_int":eq})),
                    ] {
                        fs::write(inputs.join(format!("{party}.json")), values.to_string())
                            .unwrap();
                    }
                    let out = scratch.path(&format!("{scenario}-{index}-{a}-{b}"));
                    success(runner(&artifact, &inputs, &out));
                    assert_eq!(fs::read_dir(&out).unwrap().count(), 1);
                    let result: Value =
                        serde_json::from_str(&fs::read_to_string(out.join("p5.json")).unwrap())
                            .unwrap();
                    assert_eq!(result, expected, "{scenario}: x={x}, y={y}, a={a}, b={b}");
                }
            }
        }
    }
}

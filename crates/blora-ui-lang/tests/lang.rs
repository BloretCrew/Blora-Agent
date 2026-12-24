use blora_ui_lang::ast::Expr;
use blora_ui_lang::value::{ActionStep, Value};
use blora_ui_lang::{
    FENCE_LANG, State, StreamCompiler, compile_and_render, evaluate, evaluate_with_state,
    fallback_text, find_fences, parse, validate,
};

const CALC: &str = r#"
$monthly = 500
$years = 10
$rate = 5
rows = @Each(@Range(1, $years + 1), "y", {year: y, balance: @Round($monthly * 12 * y * @Pow(1 + $rate / 100, y))})
slider = Slider($monthly, 0, 2000, 100, "每月储蓄", "$")
years = Slider($years, 1, 30, 1, "年数")
rate = Slider($rate, 0, 12, 1, "年收益率", "%")
chart = Chart("area", rows, "year", ["balance"])
total = Title(@Format($monthly * 12 * $years, "currency"), "2xl")
root = Col([Title("储蓄增长计算器", "lg"), total, Caption("按当前参数累计的本金"), slider, years, rate, chart, Button("请帮我调整方案", @ToAssistant("帮我调整储蓄计划"))], 3)
"#;

#[test]
fn parses_validates_and_evaluates_calculator() {
    let program = parse(CALC).expect("parse");
    validate(CALC, &program).expect("validate");
    let output = evaluate(&program, &State::new(), 1).expect("eval");
    assert_eq!(output.state.get("monthly"), Some(&Value::Num(500.0)));
    let root = output.root.expect("root");
    let Value::Node(node) = root else {
        panic!("root is not a node")
    };
    assert_eq!(node.name, "Col");
    let text = fallback_text(&program).expect("fallback");
    assert!(text.contains("储蓄增长计算器"), "{text}");
    assert!(text.contains("$60,000"), "{text}");
    assert!(!text.contains("$60,000.00"), "{text}");
    assert!(!text.contains("chart"));
    assert!(text.contains("year"), "{text}");
}

#[test]
fn state_overlay_changes_computed_values() {
    let mut state = State::new();
    state.insert("monthly".to_owned(), Value::Num(1000.0));
    let (output, fallback) = compile_and_render(CALC, &state).expect("render");
    assert_eq!(output.state.get("monthly"), Some(&Value::Num(1000.0)));
    assert!(fallback.contains("$120,000"), "{fallback}");
}

#[test]
fn actions_and_lists_work() {
    let source = r#"
$items = ["a", "b"]
picked = @Includes($items, "a")
add = Button("add", @Set($items, @Append($items, "c")))
root = Col([Text(picked), add])
"#;
    let program = parse(source).expect("parse");
    validate(source, &program).expect("validate");
    let output = evaluate(&program, &State::new(), 1).expect("eval");
    assert_eq!(output.values.get("picked"), Some(&Value::Bool(true)));
    let root = output.root.expect("root");
    let Value::Node(col) = root else { panic!() };
    let Value::List(children) = &col.args[0] else {
        panic!()
    };
    let Value::Node(button) = &children[1] else {
        panic!()
    };
    let Value::Action(steps) = &button.args[1] else {
        panic!()
    };
    match &steps[0] {
        ActionStep::Set { var, value } => {
            assert_eq!(var, "items");
            assert_eq!(
                value,
                &Value::List(vec![
                    Value::Str("a".into()),
                    Value::Str("b".into()),
                    Value::Str("c".into()),
                ])
            );
        }
        other => panic!("unexpected step {other:?}"),
    }
}

#[test]
fn expression_operators_parse_with_precedence() {
    let program =
        parse("root = Text(1 + 2 * 3, (1 + 2) * 3, 10 % 3, !false, true ? \"a\" : \"b\")\n")
            .expect("parse");
    let root = &program.root().expect("root").expr;
    let Expr::Call(_, args) = root else { panic!() };
    assert_eq!(args.len(), 5);
    let output = evaluate(&program, &State::new(), 1).expect("eval");
    let Value::Node(node) = output.root.expect("root") else {
        panic!()
    };
    assert_eq!(node.args[0], Value::Num(7.0));
    assert_eq!(node.args[1], Value::Num(9.0));
    assert_eq!(node.args[2], Value::Num(1.0));
    assert_eq!(node.args[3], Value::Bool(true));
    assert_eq!(node.args[4], Value::Str("a".into()));
}

#[test]
fn validation_rejects_bad_programs() {
    let cases = [
        ("root = Missing(\"x\")\n", "not a component"),
        ("x = Text(\"a\")\n", "must define"),
        ("unused = Text(\"a\")\nroot = Text(\"b\")\n", "never used"),
        ("$n = 1\nroot = Text(\"b\")\n", "never read"),
        ("root = Text($nope)\n", "before it is declared"),
        (
            "$n = 1\nroot = Button(\"x\", @Reset($m))\n",
            "undeclared variable",
        ),
        ("$n = @Count([1])\nroot = Text($n)\n", "must be literals"),
        ("root = Slider(5, 0, 10)\n", "must be a $variable"),
        (
            "root = Row([Text(\"a\")], 2, \"center\", \"sideways\")\n",
            "must be one of",
        ),
        (
            "root = Svg([Text(\"x\")], \"0 0 10 10\")\n",
            "may only contain drawing shapes",
        ),
        ("root = Text(@Nope(1))\n", "not a built-in function"),
        ("x = Text(\"a\")\nroot = Text(y)\n", "not defined"),
    ];
    for (source, needle) in cases {
        let parsed = parse(source);
        let result = match parsed {
            Ok(program) => validate(source, &program).map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        let error = result.expect_err(source);
        assert!(error.contains(needle), "source {source:?} gave {error:?}");
    }
}

#[test]
fn svg_drawing_validates_inside_svg() {
    let source = r#"
$angle = 30
arm = Line(120, 120, 120 + 60 * @Cos($angle), 120 - 60 * @Sin($angle))
root = Svg([Circle(120, 120, 80, null, "info"), arm, SvgText("A", 120, 20, 12, "muted", "middle")], "0 0 240 240", "clock")
"#;
    let program = parse(source).expect("parse");
    validate(source, &program).expect("valid svg program");
    let output = evaluate(&program, &State::new(), 1).expect("eval");
    let Value::Node(svg) = output.root.expect("root") else {
        panic!()
    };
    assert_eq!(svg.name, "Svg");
}

#[test]
fn stream_compiler_survives_every_cut() {
    for chunk_size in [1usize, 2, 3, 7, 16, 64] {
        let mut compiler = StreamCompiler::new();
        let mut count = 0;
        let chars: Vec<char> = CALC.chars().collect();
        let mut index = 0;
        while index < chars.len() {
            let end = (index + chunk_size).min(chars.len());
            let text: String = chars[index..end].iter().collect();
            let update = compiler.push(&text);
            assert!(update.error.is_none(), "{:?}", update.error);
            count += update.statements.len();
            index = end;
        }
        let finished = compiler.finish();
        assert!(finished.is_ok(), "{finished:?}");
        assert_eq!(count, 10, "chunk size {chunk_size}");
    }
}

#[test]
fn fence_finder_in_prose() {
    let message = format!("结论如下。\n\n```{FENCE_LANG}\nroot = Divider()\n```\n\n后续说明。");
    let blocks = find_fences(&message);
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0].closed);
    assert_eq!(
        blora_ui_lang::fence_body(&message, &blocks[0]),
        "root = Divider()"
    );
}

#[test]
fn tables_render_ascii() {
    let source = r#"
rows = [{name: "PostgreSQL", deploy: "独立服务"}, {name: "SQLite", deploy: "单文件"}]
table = Table(["方案", "部署"], @Each(rows, "r", [r.name, r.deploy]))
root = Col([Title("数据库取舍"), table])
"#;
    let program = parse(source).expect("parse");
    validate(source, &program).expect("validate");
    let text = fallback_text(&program).expect("fallback");
    assert!(text.contains("PostgreSQL"), "{text}");
    assert!(text.contains("┌"), "{text}");
    assert!(text.contains("方案"), "{text}");
}

#[test]
fn debug_open_fence_in_sniffer_sequence() {
    let text = "前言\n```blora-ui\n$n = 1\n";
    let blocks = find_fences(text);
    assert_eq!(blocks.len(), 1, "fences");
    let body = blora_ui_lang::fence_body(text, &blocks[0]);
    assert_eq!(body, "$n = 1\n");
    let mut compiler = StreamCompiler::new();
    let update = compiler.push(body);
    assert_eq!(update.statements.len(), 1);
    assert!(update.error.is_none());
}

#[test]
fn shared_semantic_vectors_match_the_rust_evaluator() {
    let raw = include_str!("vectors/semantics.json");
    let doc: serde_json::Value = serde_json::from_str(raw).expect("vectors json");
    let cases = doc["cases"].as_array().expect("cases");
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let source = case["program"].as_str().unwrap();
        let program = parse(source).unwrap_or_else(|error| panic!("{name}: parse {error}"));
        validate(source, &program).unwrap_or_else(|error| panic!("{name}: validate {error}"));
        let mut state = State::new();
        if let Some(map) = case["state"].as_object() {
            for (key, value) in map {
                let converted = match value {
                    serde_json::Value::Number(number) => Value::Num(number.as_f64().unwrap()),
                    serde_json::Value::String(text) => Value::Str(text.clone()),
                    serde_json::Value::Bool(flag) => Value::Bool(*flag),
                    other => panic!("{name}: unsupported state value {other:?}"),
                };
                state.insert(key.clone(), converted);
            }
        }
        let output = evaluate_with_state(&program, &state, 1)
            .unwrap_or_else(|error| panic!("{name}: eval {error}"));
        let root = output.root.expect("root");
        let fixture = case["expect_root"].as_str().unwrap_or("");
        let actual = format_value_for_vector(&root);
        assert_eq!(actual, fixture, "{name}: root mismatch");
    }
    let invalid = doc["invalid"].as_array().expect("invalid");
    for case in invalid {
        let name = case["name"].as_str().unwrap();
        let source = case["program"].as_str().unwrap();
        let result = match parse(source) {
            Ok(program) => validate(source, &program).map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        assert!(result.is_err(), "{name}: expected validation failure");
    }
}

/// Canonical text for a vector's root value: nodes, lists, objects, strings
/// and actions rendered recursively with one shared grammar so the JS runtime
/// can produce the identical string.
fn format_value_for_vector(value: &Value) -> String {
    match value {
        Value::Node(node) => {
            let args = node
                .args
                .iter()
                .map(format_value_for_vector)
                .collect::<Vec<_>>()
                .join(",");
            format!("{}({args})", node.name)
        }
        Value::Action(steps) => steps
            .iter()
            .map(|step| match step {
                ActionStep::Set { var, value } => {
                    format!("Set({var}={})", format_value_for_vector(value))
                }
                ActionStep::Reset { var } => format!("Reset({})", var.clone().unwrap_or_default()),
                ActionStep::ToAssistant { message } => format!("ToAssistant({message})"),
                ActionStep::OpenUrl { url } => format!("OpenUrl({url})"),
                ActionStep::CopyToClipboard { text } => format!("CopyToClipboard({text})"),
            })
            .collect::<Vec<_>>()
            .join(";"),
        Value::List(items) => format!(
            "[{}]",
            items
                .iter()
                .map(format_value_for_vector)
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Obj(fields) => format!(
            "{{{}}}",
            fields
                .iter()
                .map(|(key, value)| format!("{key}:{}", format_value_for_vector(value)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Str(text) => serde_json::to_string(text).unwrap_or_default(),
        Value::Num(number) => blora_ui_lang::eval::format_number(*number),
        Value::Bool(flag) => flag.to_string(),
        Value::Null => "null".to_owned(),
    }
}

#[test]
fn shared_registry_matches_the_rust_tables() {
    let raw = include_str!("vectors/registry.json");
    let doc: serde_json::Value = serde_json::from_str(raw).expect("registry json");
    let components = doc["components"].as_array().expect("components");
    assert_eq!(components.len(), blora_ui_lang::registry::COMPONENTS.len());
    for spec in blora_ui_lang::registry::COMPONENTS {
        let entry = components
            .iter()
            .find(|entry| entry["name"].as_str() == Some(spec.name))
            .unwrap_or_else(|| panic!("{} missing from registry.json", spec.name));
        let params = entry["params"].as_array().expect("params");
        assert_eq!(params.len(), spec.params.len(), "{} param count", spec.name);
        for (param, expected) in spec.params.iter().zip(params) {
            assert_eq!(expected["name"].as_str(), Some(param.name), "{}", spec.name);
            assert_eq!(
                expected["required"].as_bool().unwrap(),
                !param.optional,
                "{} {} required",
                spec.name,
                param.name
            );
            let choices: Vec<&str> = expected["choices"]
                .as_array()
                .map(|values| values.iter().filter_map(|v| v.as_str()).collect())
                .unwrap_or_default();
            assert_eq!(
                choices, param.choices,
                "{} {} choices",
                spec.name, param.name
            );
        }
        let is_input = blora_ui_lang::registry::COMPONENTS
            .iter()
            .find(|s| s.name == spec.name)
            .unwrap()
            .is_input;
        assert_eq!(is_input, spec.is_input);
    }
    let functions = doc["functions"].as_array().expect("functions");
    assert_eq!(functions.len(), blora_ui_lang::registry::FUNCTIONS.len());
    for spec in blora_ui_lang::registry::FUNCTIONS {
        let entry = functions
            .iter()
            .find(|entry| entry["name"].as_str() == Some(spec.name))
            .unwrap_or_else(|| panic!("@{} missing from registry.json", spec.name));
        assert_eq!(entry["min_args"].as_u64().unwrap() as usize, spec.min_args);
        assert_eq!(entry["max_args"].as_u64().unwrap() as usize, spec.max_args);
    }
}

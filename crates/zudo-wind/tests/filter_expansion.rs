mod common;
use zudo_wind::{compile, explain, ExplanationOutcome, WindConfig};

fn css(names: &[&str]) -> String {
    let mut input = common::input(names);
    input
        .config
        .tokens
        .blurs
        .insert("soft".into(), "4px".into());
    input
        .config
        .tokens
        .drop_shadows
        .insert("soft".into(), "0 1px 2px black".into());
    let result = compile(&input);
    assert!(
        result.diagnostics.is_empty(),
        "{names:?}: {:?}",
        result.diagnostics
    );
    result.stylesheet
}

#[test]
fn independent_stacks_are_ordered_non_inheriting_and_deduplicated() {
    let mut names = [
        "blur-soft",
        "brightness-110",
        "contrast-125",
        "contrast-125",
        "drop-shadow-soft",
        "backdrop-blur-soft",
        "backdrop-contrast-50",
        "backdrop-opacity-12.5",
    ];
    let output = css(&names);
    names.reverse();
    assert_eq!(css(&names), output);
    for expected in [
        "--zw-filter-blur: blur(var(--zw-blur-soft));",
        "--zw-filter-brightness: brightness(110%);",
        "--zw-filter-contrast: contrast(125%);",
        "--zw-filter-drop-shadow: drop-shadow(var(--zw-drop-shadow-soft));",
        "--zw-backdrop-blur: blur(var(--zw-blur-soft));",
        "--zw-backdrop-contrast: contrast(50%);",
        "--zw-backdrop-opacity: opacity(12.5%);",
    ] {
        assert_eq!(output.matches(expected).count(), 1, "{expected}: {output}");
    }
    for (prefix, effects, props) in [
        (
            "filter",
            "blur brightness contrast grayscale hue-rotate invert saturate sepia drop-shadow",
            &["filter"][..],
        ),
        (
            "backdrop",
            "blur brightness contrast grayscale hue-rotate invert opacity saturate sepia",
            &["-webkit-backdrop-filter", "backdrop-filter"][..],
        ),
    ] {
        let mut stack = vec![];
        for effect in effects.split(' ') {
            let name = format!("--zw-{prefix}-{effect}");
            let start = format!("@property {name} {{");
            assert_eq!(output.matches(&start).count(), 1, "{name}: {output}");
            let body = output
                .split_once(&start)
                .unwrap()
                .1
                .split_once('}')
                .unwrap()
                .0;
            assert!(
                body.contains("inherits: false") && !body.contains("initial-value"),
                "{body}"
            );
            stack.push(format!("var({name}, )"));
        }
        for prop in props {
            let declaration = format!(" {prop}: {};", stack.join(" "));
            assert!(output.contains(&declaration), "{declaration}: {output}");
        }
    }
}

#[test]
fn numeric_arbitrary_and_bare_functions_use_the_correct_units() {
    for prefix in ["", "backdrop-"] {
        for (candidate, expected) in [
            ("brightness-0", "brightness(0%)"),
            ("contrast-125", "contrast(125%)"),
            ("grayscale", "grayscale(100%)"),
            ("grayscale-0", "grayscale(0%)"),
            ("invert", "invert(100%)"),
            ("invert-50", "invert(50%)"),
            ("sepia", "sepia(100%)"),
            ("sepia-25", "sepia(25%)"),
            ("hue-rotate-90", "hue-rotate(90deg)"),
            ("saturate-150", "saturate(150%)"),
            ("blur-[4px]", "blur(4px)"),
            ("brightness-[1.25]", "brightness(1.25)"),
            ("contrast-[120%]", "contrast(120%)"),
            ("grayscale-[0.7]", "grayscale(0.7)"),
            ("hue-rotate-[0.5turn]", "hue-rotate(0.5turn)"),
            ("invert-[50%]", "invert(50%)"),
            ("saturate-[2]", "saturate(2)"),
            ("sepia-[0.5]", "sepia(0.5)"),
            ("filter-[blur(1px)_invert(20%)]", "blur(1px) invert(20%)"),
        ] {
            let name = format!("{prefix}{candidate}");
            let result = explain(&name, &WindConfig::default());
            assert_eq!(
                result.outcome,
                ExplanationOutcome::ResolvedUtility,
                "{name}: {:?}",
                result.diagnostics
            );
            assert_eq!(result.declarations[0].value, expected, "{name}");
        }
        for (suffix, expected) in [
            ("90", "hue-rotate(-90deg)"),
            ("[10deg]", "hue-rotate(calc(10deg * -1))"),
        ] {
            let name = format!("-{prefix}hue-rotate-{suffix}");
            assert!(css(&[&name]).contains(expected), "{name}");
        }
    }
    for (name, expected) in [
        (
            "drop-shadow-[-1px_2px_3px_red]",
            "drop-shadow(-1px 2px 3px red)",
        ),
        ("backdrop-opacity-[0.3]", "opacity(0.3)"),
        ("backdrop-opacity-50", "opacity(50%)"),
        ("sm:hover:blur-[var(--soft)]", "blur(var(--soft))"),
    ] {
        assert!(css(&[name]).contains(expected), "{name}");
    }
}

#[test]
fn slot_resets_preserve_other_effects_and_whole_property_resets_win() {
    let output = css(&[
        "filter-none",
        "filter",
        "blur-none",
        "contrast-75",
        "drop-shadow-none",
        "backdrop-filter-none",
        "backdrop-filter",
        "backdrop-blur-none",
        "sm:hover:brightness-125",
    ]);
    for slot in [
        "--zw-filter-blur",
        "--zw-filter-drop-shadow",
        "--zw-backdrop-blur",
    ] {
        assert!(output.contains(&format!("{slot}: initial;")));
    }
    for prefix in ["", "backdrop-"] {
        let start = output.find(&format!(".{prefix}filter {{")).unwrap();
        let reset = output.find(&format!(".{prefix}filter-none {{")).unwrap();
        assert!(start < reset);
        assert!(output[reset..]
            .split_once('}')
            .unwrap()
            .0
            .contains(&format!(" {prefix}filter: none;")));
    }
    assert!(output.contains("--zw-filter-contrast: contrast(75%);"));
    assert!(output.find("brightness(125%)").unwrap() > output.find(".filter-none {").unwrap());
}

#[test]
fn invalid_or_unconfigured_effects_never_produce_a_rule() {
    for name in [
        "blur-soft",
        "backdrop-blur-soft",
        "drop-shadow-soft",
        "blur",
        "backdrop-blur",
        "drop-shadow",
        "blur-[-1px]",
        "blur-[2]",
        "backdrop-filter-[blur(2)]",
        "drop-shadow-[1_2_red]",
        "filter-[drop-shadow(0_1_black)]",
        "blur-[1%]",
        "filter-[blur(-1px)]",
        "filter-[url(#svg)]",
        "backdrop-filter-[url(#svg)]",
        "filter-[invalid]",
        "filter-stack-[blur(1px)]",
        "drop-shadow-[inset_0_0_red]",
        "drop-shadow-[1px_2px_-4px]",
        "drop-shadow-[0_1px_2px_3px]",
        "brightness-1.5",
        "contrast-01",
        "brightness-[-10%]",
        "invert-[2px]",
        "hue-rotate-[2px]",
        "hue-rotate-90/50",
        "-saturate-50",
        "-backdrop-opacity-50",
        "backdrop-opacity-1.2",
        "backdrop-drop-shadow-[0_0_red]",
        "backdrop-contrast-[1;display:block]",
        "backdrop-filter-none/50",
    ] {
        let result = compile(&common::input(&[name]));
        assert!(!result.diagnostics.is_empty(), "{name}");
        assert!(result.rules.is_empty(), "{name}: {}", result.stylesheet);
    }
}

#[test]
fn numeric_order_and_reset_precedence_do_not_depend_on_source_order() {
    let mut names = [
        "brightness-100",
        "brightness-50",
        "backdrop-opacity-10",
        "backdrop-opacity-9.25",
        "blur-[8px]",
        "blur-none",
        "filter-none",
        "filter-[contrast(2)]",
        "filter",
    ];
    let output = css(&names);
    names.reverse();
    assert_eq!(output, css(&names));
    for (first, last) in [
        ("brightness(50%)", "brightness(100%)"),
        ("opacity(9.25%)", "opacity(10%)"),
        ("blur(8px)", "--zw-filter-blur: initial"),
        (".filter {", "filter: contrast(2)"),
        ("filter: contrast(2)", "filter: none"),
    ] {
        assert!(
            output.find(first).unwrap() < output.find(last).unwrap(),
            "{first} should precede {last}"
        );
    }
}

// 4.3.5 orders equal-size blur declarations by class name. Drop shadow
// utilities have more declarations than their reset, which sorts last.
#[test]
fn same_variant_blur_and_drop_shadow_follow_reference_order() {
    let output = css(&[
        "blur-soft",
        "blur-none",
        "backdrop-blur-soft",
        "backdrop-blur-none",
        "drop-shadow-soft",
        "drop-shadow-none",
    ]);
    for (first, last) in [
        (".blur-none {", ".blur-soft {"),
        (".backdrop-blur-none {", ".backdrop-blur-soft {"),
        (".drop-shadow-soft {", ".drop-shadow-none {"),
    ] {
        assert!(
            output.find(first).unwrap() < output.find(last).unwrap(),
            "{first} should precede {last}"
        );
    }
}

#[test]
fn audit_accepts_composed_functions_but_identifies_competing_writes() {
    use zudo_wind::{audit, extract_candidates, AuditInput, SourceKind};
    let conflicts = |classes: &str| {
        let html = format!(r#"<div class="{classes}"></div>"#);
        let input = AuditInput::single(
            "filters.html",
            extract_candidates(html.as_bytes(), SourceKind::Html),
        );
        let report = audit(&input, &WindConfig::default());
        assert!(report.unrecognized_classes.is_empty());
        report.conflicts
    };
    assert!(conflicts("filter blur-[4px] brightness-110 contrast-125 backdrop-filter backdrop-blur-[1px] backdrop-opacity-50").is_empty());
    for pair in [
        "brightness-50 brightness-100",
        "blur-none blur-[4px]",
        "contrast-125 filter-none",
        "backdrop-filter-[blur(3px)] backdrop-opacity-50",
    ] {
        assert_eq!(conflicts(pair).len(), 1, "{pair}");
    }
}

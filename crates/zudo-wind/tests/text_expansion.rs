mod common;

use zudo_wind::{compile, explain, ExplanationOutcome, WindConfig};

fn declarations(candidate: &str) -> Vec<(String, String)> {
    let output = explain(candidate, &WindConfig::default());
    assert_eq!(
        output.outcome,
        ExplanationOutcome::ResolvedUtility,
        "{candidate}: {:?}",
        output.diagnostics
    );
    assert!(output.diagnostics.is_empty(), "{candidate}");
    output
        .declarations
        .into_iter()
        .map(|d| (d.property, d.value))
        .collect()
}

#[test]
fn empty_theme_text_and_alignment_utilities() {
    for (candidate, property, value) in [
        ("text-wrap", "text-wrap", "wrap"),
        ("text-nowrap", "text-wrap", "nowrap"),
        ("text-balance", "text-wrap", "balance"),
        ("text-pretty", "text-wrap", "pretty"),
        ("text-ellipsis", "text-overflow", "ellipsis"),
        ("text-clip", "text-overflow", "clip"),
        ("break-keep", "word-break", "keep-all"),
        ("wrap-normal", "overflow-wrap", "normal"),
        ("wrap-break-word", "overflow-wrap", "break-word"),
        ("wrap-anywhere", "overflow-wrap", "anywhere"),
        ("align-sub", "vertical-align", "sub"),
        ("align-super", "vertical-align", "super"),
        ("align-text-top", "vertical-align", "text-top"),
        ("align-text-bottom", "vertical-align", "text-bottom"),
        ("break-words", "overflow-wrap", "break-word"),
        ("whitespace-nowrap", "white-space", "nowrap"),
    ] {
        assert_eq!(
            declarations(candidate),
            [(property.to_owned(), value.to_owned())],
            "{candidate}"
        );
    }
    assert_eq!(declarations("truncate").len(), 3);
    assert_eq!(declarations("break-normal").len(), 2);
}

#[test]
fn line_counts_and_reset_write_all_four_properties() {
    for (suffix, lines) in [
        ("0", "0"),
        ("1", "1"),
        ("2", "2"),
        ("3", "3"),
        ("4", "4"),
        ("5", "5"),
        ("6", "6"),
        ("12", "12"),
        ("[3]", "3"),
        ("[var(--lines)]", "var(--lines)"),
        ("[calc(3_+_1)]", "calc(3 + 1)"),
        ("[calc(var(--lines)_+_1)]", "calc(var(--lines) + 1)"),
    ] {
        assert_eq!(
            declarations(&format!("line-clamp-{suffix}")),
            [
                ("overflow".into(), "hidden".into()),
                ("display".into(), "-webkit-box".into()),
                ("-webkit-box-orient".into(), "vertical".into()),
                ("-webkit-line-clamp".into(), lines.into()),
            ]
        );
    }
    assert_eq!(
        declarations("line-clamp-none"),
        [
            ("overflow".into(), "visible".into()),
            ("display".into(), "block".into()),
            ("-webkit-box-orient".into(), "horizontal".into()),
            ("-webkit-line-clamp".into(), "unset".into()),
        ]
    );
}

#[test]
fn invalid_counts_and_modifiers_never_emit() {
    for name in [
        "line-clamp",
        "line-clamp--1",
        "line-clamp-01",
        "line-clamp-2/3",
        "-line-clamp-2",
        "line-clamp-[2.5]",
        "line-clamp-1.5",
        "line-clamp-[-2]",
        "line-clamp-[1px]",
        "line-clamp-[calc(2_-_4)]",
        "line-clamp-[calc(3px_+_1px)]",
        "line-clamp-[auto]",
        "line-clamp-[var(x)]",
        "line-clamp-[var(--lines);color:red]",
        "line-clamp-2147483648",
        "line-clamp-x-[3]",
        "line-clamp-none/50",
        "-line-clamp-none",
        "text-balance/50",
        "align-sub/10",
        "-wrap-normal",
    ] {
        let result = explain(name, &WindConfig::default());
        assert!(
            result.declarations.is_empty(),
            "{name}: {:?}",
            result.declarations
        );
    }
}

#[test]
fn clamp_precedes_display_and_overflow_and_resets_at_breakpoint() {
    let mut input = common::input(&[
        "hidden",
        "line-clamp-2",
        "overflow-auto",
        "sm:line-clamp-none",
        "truncate",
        "text-clip",
    ]);
    let result = compile(&input);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let position = |name: &str| {
        result
            .rules
            .iter()
            .position(|r| r.candidate == name)
            .unwrap()
    };
    assert!(position("line-clamp-2") < position("hidden"));
    assert!(position("line-clamp-2") < position("overflow-auto"));
    assert!(position("truncate") < position("text-clip"));
    assert_eq!(result.rules.last().unwrap().candidate, "sm:line-clamp-none");
    assert!(!result.rules.last().unwrap().conditions.is_empty());
    input.candidates.reverse();
    assert_eq!(compile(&input), result);
}

#[test]
fn static_text_and_token_color_compose_only_when_both_match() {
    let mut config = WindConfig::default();
    config.tokens.colors.insert("balance".into(), "blue".into());
    let result = explain("hover:text-balance", &config);
    assert_eq!(result.diagnostics[0].code, "ZW017");
    assert_eq!(
        result
            .declarations
            .iter()
            .map(|d| (d.property.as_str(), d.value.as_str()))
            .collect::<Vec<_>>(),
        [
            ("text-wrap", "balance"),
            ("color", "var(--zw-color-balance)")
        ]
    );
    let opacity = explain("text-balance/50", &config);
    assert!(opacity.diagnostics.is_empty());
    assert_eq!(opacity.declarations.len(), 1);
    assert_eq!(opacity.declarations[0].property, "color");
}

#[test]
fn compound_and_shorthand_utilities_leave_the_expected_cascade_winners() {
    let input = common::input(&[
        "line-clamp-12",
        "line-clamp-2",
        "line-clamp-none",
        "line-clamp-[3]",
        "text-balance",
        "whitespace-nowrap",
        "content-center",
        "place-content-start",
    ]);
    let result = zudo_wind::compile(&input);
    let pos = |name: &str| {
        result
            .rules
            .iter()
            .position(|rule| rule.candidate == name)
            .unwrap()
    };
    for (early, late) in [
        ("line-clamp-2", "line-clamp-12"),
        ("line-clamp-12", "line-clamp-[3]"),
        ("line-clamp-[3]", "line-clamp-none"),
        ("text-balance", "whitespace-nowrap"),
        ("place-content-start", "content-center"),
    ] {
        assert!(pos(early) < pos(late), "{early} must precede {late}");
    }
}

mod common;
use zudo_wind::compile;

#[test]
fn named_matches_have_independent_cascade_keys_and_shared_origins() {
    let mut input = common::input(&[
        "text-center",
        "text-center",
        "hover:decoration-wavy",
        "decoration-wavy/50",
        "text-left",
        "font-brand",
        "sm:text-center",
        "text-panel",
    ]);
    let tokens = &mut input.config.tokens;
    tokens.colors.insert("center".into(), "green".into());
    tokens.colors.insert("wavy".into(), "orange".into());
    tokens.font_families.insert("brand".into(), "Arial".into());
    tokens.font_weights.insert("brand".into(), "600".into());
    let result = compile(&input);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    let properties = |candidate: &str| {
        result
            .rules
            .iter()
            .filter(|r| r.candidate == candidate)
            .map(|r| {
                r.resolved.as_ref().unwrap().declarations[0]
                    .property
                    .as_str()
            })
            .collect::<Vec<_>>()
    };
    for name in ["text-center", "sm:text-center"] {
        assert_eq!(properties(name), ["text-align", "color"]);
    }
    assert!(result
        .rules
        .iter()
        .filter(|r| r.candidate == "text-center")
        .all(|r| r.origins.len() == 2));
    assert_eq!(properties("font-brand"), ["font-family"]);
    assert_eq!(properties("decoration-wavy/50"), ["text-decoration-color"]);
    let mut pair = properties("hover:decoration-wavy");
    pair.sort();
    assert_eq!(pair, ["text-decoration-color", "text-decoration-style"]);
    let order = result
        .rules
        .iter()
        .filter(|r| r.candidate.starts_with("text-"))
        .map(|r| r.candidate.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        ["text-center", "text-left", "text-center", "text-panel"]
    );
    input.config.tokens.colors.remove("center");
    assert_eq!(
        compile(&input)
            .rules
            .iter()
            .filter(|r| r.candidate == "text-center")
            .count(),
        1
    );
    input
        .config
        .tokens
        .colors
        .insert("center".into(), "green".into());
    input.candidates.reverse();
    assert_eq!(compile(&input), result);
    input
        .config
        .authored_classes
        .insert("text-center".into(), true);
    assert!(!compile(&input)
        .rules
        .iter()
        .any(|r| r.candidate == "text-center"));
}

#[test]
fn trailing_dash_is_not_an_exact_match() {
    assert!(compile(&common::input(&["block-", "decoration-wavy-"]))
        .rules
        .is_empty());
}

#[test]
fn shorter_token_root_coexists_with_numeric_side_width() {
    let mut input = common::input(&["border-t-2"]);
    input
        .config
        .tokens
        .colors
        .insert("t-2".into(), "red".into());
    let result = compile(&input);
    assert_eq!(result.rules.len(), 2);
    assert!(result.stylesheet.contains("border-top-width: 2px;"));
    assert!(result.stylesheet.contains("var(--zw-color-t-2)"));
}

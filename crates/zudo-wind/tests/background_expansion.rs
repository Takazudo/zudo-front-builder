mod common;

use zudo_wind::{compile, DiagnosticCode, WindConfig};

#[test]
fn background_keywords_work_without_a_theme() {
    for (property, suffixes) in [
        ("background-size", "auto contain cover"),
        (
            "background-position",
            "top bottom left right center top-left top-right bottom-left bottom-right",
        ),
        (
            "background-repeat",
            "repeat no-repeat repeat-x repeat-y repeat-round repeat-space",
        ),
        ("background-attachment", "fixed local scroll"),
        (
            "background-clip",
            "clip-border clip-content clip-padding clip-text",
        ),
        (
            "background-origin",
            "origin-border origin-content origin-padding",
        ),
        ("background-image", "none"),
    ] {
        for suffix in suffixes.split_whitespace() {
            let candidate = format!("bg-{suffix}");
            let mut input = common::input(&[&candidate]);
            input.config = WindConfig::default();
            let result = compile(&input);
            assert!(
                result.diagnostics.is_empty(),
                "{candidate}: {:?}",
                result.diagnostics
            );
            assert_eq!(result.rules.len(), 1, "{candidate}");
            let expected = match suffix {
                "top-left" => "left top",
                "top-right" => "right top",
                "bottom-left" => "left bottom",
                "bottom-right" => "right bottom",
                "repeat-round" => "round",
                "repeat-space" => "space",
                "clip-text" => "text",
                "clip-border" | "origin-border" => "border-box",
                "clip-padding" | "origin-padding" => "padding-box",
                "clip-content" | "origin-content" => "content-box",
                other => other,
            };
            assert!(
                result
                    .stylesheet
                    .contains(&format!("{property}: {expected};")),
                "{candidate}: {}",
                result.stylesheet
            );
        }
    }
}

#[test]
fn explicit_values_validate_their_entire_property() {
    for (candidate, expected) in [
        ("bg-[color:red]", "background-color: red;"),
        (
            "bg-[color:var(--color-cover)]",
            "background-color: var(--color-cover);",
        ),
        ("bg-size-[50%_auto]", "background-size: 50% auto;"),
        (
            "bg-position-[right_1rem_top_25%]",
            "background-position: right 1rem top 25%;",
        ),
        ("bg-position-[-5px_10%]", "background-position: -5px 10%;"),
        ("sm:hover:bg-clip-text", "background-clip: text;"),
    ] {
        let result = compile(&common::input(&[candidate]));
        assert!(
            result.stylesheet.contains(expected),
            "{candidate}: {:?} {}",
            result.diagnostics,
            result.stylesheet
        );
    }
    for candidate in [
        "bg-size-[red]",
        "bg-size-[10px_-5px]",
        "bg-size-[-4rem]",
        "bg-position-[cover]",
        "bg-position-[top_bottom]",
        "bg-position-[url(x)]",
        "bg-[color:4px]",
        "bg-cover/50",
        "-bg-contain",
        "bg-repeat-x/50",
    ] {
        let result = compile(&common::input(&[candidate]));
        assert!(
            result.rules.is_empty(),
            "{candidate}: {}",
            result.stylesheet
        );
        assert!(!result.diagnostics.is_empty(), "{candidate}");
    }
}

#[test]
fn size_and_color_are_independent_and_rebuild_after_token_removal() {
    let mut input = common::input(&[
        "bg-cover",
        "bg-cover",
        "hover:bg-cover",
        "bg-cover/50",
        "text-cover",
        "bg-size-[6rem]",
        "bg-top",
        "bg-position-[10%_20%]",
        "bg-center",
    ]);
    input.config.strict = true;
    input
        .config
        .tokens
        .colors
        .insert("cover".into(), "red".into());
    let result = compile(&input);
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    assert_eq!(
        result
            .diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::Zw017)
            .count(),
        2
    );
    let pairs = |candidate: &str| {
        result
            .rules
            .iter()
            .filter(|r| r.candidate == candidate)
            .flat_map(|r| &r.resolved.as_ref().unwrap().declarations)
            .map(|d| (d.property.as_str(), d.value.as_str()))
            .collect::<Vec<_>>()
    };
    for name in ["bg-cover", "hover:bg-cover"] {
        assert_eq!(
            pairs(name),
            [
                ("background-color", "var(--zw-color-cover)"),
                ("background-size", "cover")
            ]
        );
    }
    assert_eq!(
        pairs("bg-cover/50"),
        [(
            "background-color",
            "color-mix(in oklab, var(--zw-color-cover) 50%, transparent)"
        )]
    );
    assert_eq!(pairs("text-cover"), [("color", "var(--zw-color-cover)")]);
    let css = &result.stylesheet;
    let at = |declaration: &str| css.find(declaration).unwrap();
    assert!(at("background-size: cover;") < at("background-size: 6rem;"));
    assert!(at("background-position: center;") < at("background-position: 10% 20%;"));
    assert!(at("background-position: 10% 20%;") < at("background-position: top;"));
    input.candidates.reverse();
    assert_eq!(compile(&input), result);
    input.config.tokens.colors.remove("cover");
    let without = compile(&input);
    assert!(!without.stylesheet.contains("--zw-color-cover"));
    assert!(without.stylesheet.contains("background-size: cover;"));
    assert!(without
        .diagnostics
        .iter()
        .all(|d| d.code != DiagnosticCode::Zw017));
}

mod common;

use zudo_wind::{audit, compile, extract_candidates, AuditInput, SourceKind, WindConfig};

#[test]
fn widths_and_colors_resolve_independently() {
    for (name, expected) in [
        ("ring", "--zw-ring-width: 1px;"),
        ("ring-0", "--zw-ring-width: 0px;"),
        ("ring-1", "--zw-ring-width: 1px;"),
        ("ring-2", "--zw-ring-width: 2px;"),
        ("ring-4", "--zw-ring-width: 4px;"),
        ("ring-8", "--zw-ring-width: 8px;"),
        ("ring-13", "--zw-ring-width: 13px;"),
        ("ring-inset", "--zw-ring-inset: inset;"),
        ("ring-[.25rem]", "--zw-ring-width: .25rem;"),
        (
            "ring-[calc(2px_+_1rem)]",
            "--zw-ring-width: calc(2px + 1rem);",
        ),
        ("ring-[var(--tone)]", "--zw-ring-color: var(--tone);"),
        ("ring-[length:var(--line)]", "--zw-ring-width: var(--line);"),
        ("ring-current", "--zw-ring-color: currentColor;"),
        ("ring-transparent", "--zw-ring-color: transparent;"),
        (
            "ring-[red]/40",
            "--zw-ring-color: color-mix(in oklab, red 40%, transparent);",
        ),
        ("ring-offset-3", "--zw-ring-offset-width: 3px;"),
        ("ring-offset-[2em]", "--zw-ring-offset-width: 2em;"),
        ("ring-offset-[#fff]", "--zw-ring-offset-color: #fff;"),
        ("inset-ring", "--zw-inset-ring-width: 1px;"),
        ("inset-ring-2", "--zw-inset-ring-width: 2px;"),
        ("inset-ring-[1rem]", "--zw-inset-ring-width: 1rem;"),
        (
            "inset-ring-[color:var(--tone)]",
            "--zw-inset-ring-color: var(--tone);",
        ),
    ] {
        let mut input = common::input(&[name]);
        input.config = WindConfig::default();
        let result = compile(&input);
        assert!(
            result.diagnostics.is_empty(),
            "{name}: {:?}",
            result.diagnostics
        );
        assert!(
            result.parts.utilities.contains(expected),
            "{name}: {}",
            result.stylesheet
        );
    }
}

#[test]
fn ring_layers_are_isolated_and_keep_project_shadows() {
    let mut input = common::input(&[
        "shadow-card",
        "focus:ring-2",
        "ring-panel/50",
        "ring-offset-2",
        "ring-offset-panel",
        "inset-ring-4",
        "inset-ring-panel/40",
        "ring-inset",
        "sm:shadow-none",
        "sm:ring-0",
    ]);
    input
        .config
        .tokens
        .shadows
        .insert("card".into(), "0 1px 4px #123".into());
    let result = compile(&input);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    input.candidates.reverse();
    assert_eq!(result, compile(&input));
    let css = &result.parts.utilities;
    for expected in [
        r".focus\:ring-2:focus",
        "--zw-elevation: var(--zw-shadow-card);",
        "--zw-elevation: 0 0 #0000;",
        "--zw-ring-offset-color: var(--zw-color-panel);",
        "--zw-ring-color: color-mix(in oklab, var(--zw-color-panel) 50%, transparent);",
        "--zw-inset-ring-color: color-mix(in oklab, var(--zw-color-panel) 40%, transparent);",
        "calc(var(--zw-ring-width) + var(--zw-ring-offset-width, 0px))",
        "var(--zw-ring-offset-color, #fff)",
        "--zw-inset-ring-layer: inset 0 0 0",
        "--zw-ring-width: 0px;",
    ] {
        assert!(css.contains(expected), "{expected} in {css}");
    }
    assert_eq!(css.matches("box-shadow: var(--zw-inset-ring-layer, 0 0 #0000), var(--zw-ring-offset-layer, 0 0 #0000), var(--zw-ring-layer, 0 0 #0000), var(--zw-elevation, 0 0 #0000);").count(),5);
    for slot in [
        "elevation",
        "ring-layer",
        "inset-ring-layer",
        "ring-offset-layer",
        "ring-color",
        "ring-width",
        "inset-ring-color",
        "inset-ring-width",
        "ring-offset-color",
        "ring-offset-width",
        "ring-inset",
    ] {
        assert_eq!(
            result
                .parts
                .registrations
                .matches(&format!("@property --zw-{slot} "))
                .count(),
            1,
            "{slot}"
        );
    }
    assert_eq!(
        result
            .parts
            .registrations
            .matches("inherits: false;")
            .count(),
        11
    );
}

#[test]
fn reject_invalid_values_and_modifiers_without_emitting_slots() {
    for name in [
        "ring-bogus",
        "ring-offset",
        "ring-01",
        "ring-1.5",
        "-ring-4",
        "ring-4/25",
        "ring-offset-2/10",
        "inset-ring-[3px]/50",
        "ring-panel/101",
        "ring-inherit/50",
        "ring-[normal]",
        "ring-[20%]",
        "ring-[thin]",
        "ring-[red;display:block]",
        "ring-[url(x)]",
        "ring-[length:red]",
        "ring-[color:2px]",
        "ring-[-2px]",
        "ring-[calc(1px]",
        "ring-inset/50",
    ] {
        let result = compile(&common::input(&[name]));
        assert!(result.rules.is_empty(), "{name}: {}", result.stylesheet);
        assert!(result.parts.registrations.is_empty(), "{name}");
        assert!(!result.diagnostics.is_empty(), "{name}");
    }
}

#[test]
fn audit_distinguishes_composition_from_overrides() {
    let check = |classes: &str| {
        let source = format!(r#"<div class="{classes}"></div>"#);
        audit(
            &AuditInput::single(
                "index.html",
                extract_candidates(source.as_bytes(), SourceKind::Html),
            ),
            &common::config(),
        )
        .conflicts
    };
    assert!(check("ring-2 inset-ring-1 shadow-none ring-panel ring-offset-2").is_empty());
    assert!(!check("ring-2 ring-4").is_empty());
}

#[test]
fn none_shadows_are_valid_layers_alongside_a_ring() {
    for shadow in ["shadow-flat", "shadow", "shadow-[none]", "shadow-none"] {
        let mut input = common::input(&["ring-2", shadow]);
        for key in ["flat", "default"] {
            input
                .config
                .tokens
                .shadows
                .insert(key.into(), "none".into());
        }
        let result = compile(&input);
        assert!(
            result.diagnostics.is_empty(),
            "{shadow}: {:?}",
            result.diagnostics
        );
        assert!(
            result
                .parts
                .utilities
                .contains("--zw-elevation: 0 0 #0000;"),
            "{}",
            result.stylesheet
        );
        assert!(result.parts.utilities.contains("--zw-ring-width: 2px;"));
    }
}

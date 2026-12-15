mod common;

use zudo_wind::{compile, DiagnosticCode, WindConfig};

#[test]
fn viewport_keywords_cover_all_axes_without_tokens() {
    for (root, property) in [
        ("w", "width"),
        ("min-w", "min-width"),
        ("max-w", "max-width"),
        ("h", "height"),
        ("min-h", "min-height"),
        ("max-h", "max-height"),
        ("size", "width"),
    ] {
        for unit in ["svw", "svh", "lvw", "lvh", "dvw", "dvh"] {
            let name = format!("{root}-{unit}");
            let mut input = common::input(&[&name]);
            input.config = WindConfig::default();
            let result = compile(&input);
            assert!(
                result.diagnostics.is_empty(),
                "{name}: {:?}",
                result.diagnostics
            );
            let css = &result.parts.utilities;
            assert!(
                css.contains(&format!("{property}: 100{unit};")),
                "{name}: {css}"
            );
            if root == "size" {
                assert!(css.contains(&format!("height: 100{unit};")), "{css}");
            }
        }
    }
}

#[test]
fn matching_viewport_tokens_keep_their_cascade_position() {
    let mut input = common::input(&["size-lvh", "h-svw", "size-lvh"]);
    input
        .config
        .tokens
        .sizes
        .insert("lvh".into(), "20rem".into());
    input
        .config
        .tokens
        .spacing
        .insert("svw".into(), "1rem".into());
    let result = compile(&input);
    assert_eq!(result.rules.len(), 4, "{:?}", result.diagnostics);
    assert_eq!(
        result
            .diagnostics
            .iter()
            .filter(|d| d.code == DiagnosticCode::Zw017)
            .count(),
        2
    );
    let css = &result.parts.utilities;
    assert!(css.find("width: 100lvh;").unwrap() < css.find("width: var(--zw-size-lvh);").unwrap());
    assert!(
        css.find("height: 100svw;").unwrap() < css.find("height: var(--zw-spacing-svw);").unwrap()
    );
    input.candidates.reverse();
    assert_eq!(compile(&input), result);
}

#[test]
fn logical_sides_use_explicit_scales_tokens_and_native_properties() {
    for (suffix, side) in [
        ("s", "inline-start"),
        ("e", "inline-end"),
        ("bs", "block-start"),
        ("be", "block-end"),
    ] {
        for (class, property, value) in [
            ("m@-auto", "margin-@", "auto"),
            ("-m@-4", "margin-@", "-1rem"),
            ("m@-0", "margin-@", "0"),
            ("p@-px", "padding-@", "1px"),
            ("p@-card", "padding-@", "var(--zw-spacing-card)"),
            ("p@-[2rem]", "padding-@", "2rem"),
            ("inset-@-1/2", "inset-@", "calc(100% * 1 / 2)"),
            ("-inset-@-full", "inset-@", "-100%"),
            ("inset-@-auto", "inset-@", "auto"),
            ("inset-@-[3em]", "inset-@", "3em"),
            ("scroll-p@-[1rem]", "scroll-padding-@", "1rem"),
            ("scroll-p@-4", "scroll-padding-@", "1rem"),
            ("border-@", "border-@-width", "1px"),
            ("border-@-2", "border-@-style", "solid"),
            ("border-@-2", "border-@-width", "2px"),
            ("border-@-[3px]", "border-@-width", "3px"),
            ("border-@-brand", "border-@-color", "var(--zw-color-brand)"),
            (
                "border-@-brand/50",
                "border-@-color",
                "color-mix(in oklab, var(--zw-color-brand) 50%, transparent)",
            ),
            ("border-@-[red]", "border-@-color", "red"),
        ] {
            let name = class.replace('@', suffix);
            let mut input = common::input(&[&name]);
            input
                .config
                .tokens
                .spacing
                .insert("card".into(), "1.25rem".into());
            input
                .config
                .tokens
                .colors
                .insert("brand".into(), "#2563eb".into());
            let result = compile(&input);
            assert!(
                result.diagnostics.is_empty(),
                "{name}: {:?}",
                result.diagnostics
            );
            assert!(
                result
                    .parts
                    .utilities
                    .contains(&format!("{}: {value};", property.replace('@', side))),
                "{name}: {}",
                result.parts.utilities
            );
        }
    }
}

#[test]
fn aliases_scroll_padding_and_physical_shorthands_retain_their_axes() {
    let mut input = common::input(&[
        "mx-auto",
        "py-4",
        "start-1/2",
        "-end-4",
        "scroll-p-px",
        "scroll-px-card",
        "scroll-py-0",
        "scroll-pt-4",
        "scroll-pr-px",
        "scroll-pb-0",
        "scroll-pl-[1rem]",
    ]);
    input
        .config
        .tokens
        .spacing
        .insert("card".into(), "1.25rem".into());
    let result = compile(&input);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    for decl in [
        "margin-left: auto;",
        "margin-right: auto;",
        "padding-top: 1rem;",
        "padding-bottom: 1rem;",
        "inset-inline-start: calc(100% * 1 / 2);",
        "inset-inline-end: -1rem;",
        "scroll-padding: 1px;",
        "scroll-padding-inline: var(--zw-spacing-card);",
        "scroll-padding-block: 0;",
        "scroll-padding-top: 1rem;",
        "scroll-padding-right: 1px;",
        "scroll-padding-bottom: 0;",
        "scroll-padding-left: 1rem;",
    ] {
        assert!(
            result.parts.utilities.contains(decl),
            "{decl}: {}",
            result.parts.utilities
        );
    }
}

#[test]
fn physical_sides_follow_logical_sides_and_shorthands() {
    for names in [
        ["mx-4", "ms-2", "ml-0"],
        ["py-4", "pbe-2", "pb-0"],
        ["inset-x-4", "start-2", "left-0"],
        ["border-x-4", "border-s-2", "border-l-0"],
        ["scroll-px-4", "scroll-ps-2", "scroll-pl-0"],
    ] {
        let mut input = common::input(&names);
        let result = compile(&input);
        assert_eq!(
            result
                .rules
                .iter()
                .map(|r| r.candidate.as_str())
                .collect::<Vec<_>>(),
            names
        );
        input.candidates.reverse();
        assert_eq!(compile(&input), result);
    }
}

#[test]
fn unsupported_modifiers_and_types_do_not_emit() {
    for name in [
        "-ps-4",
        "-scroll-pt-4",
        "-border-s-2",
        "-inset-bs-auto",
        "ps-[auto]",
        "pe-[red]",
        "scroll-pbs-[red]",
        "start-1/0",
        "mbs-1/2",
        "w-svh/50",
        "border-e-2/50",
    ] {
        let result = compile(&common::input(&[name]));
        assert!(result.rules.is_empty(), "{name}: {}", result.stylesheet);
    }
}

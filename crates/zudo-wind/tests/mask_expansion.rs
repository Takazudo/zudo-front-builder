mod common;
use zudo_wind::{compile, WindConfig};

#[test]
fn all_pinned_mask_statics_work_with_empty_tokens() {
    let names="mask-add mask-alpha mask-auto mask-bottom mask-bottom-left mask-bottom-right mask-center mask-circle mask-clip-border mask-clip-content mask-clip-fill mask-clip-padding mask-clip-stroke mask-clip-view mask-contain mask-cover mask-ellipse mask-exclude mask-intersect mask-left mask-luminance mask-match mask-no-clip mask-no-repeat mask-none mask-origin-border mask-origin-content mask-origin-fill mask-origin-padding mask-origin-stroke mask-origin-view mask-radial-at-bottom mask-radial-at-bottom-left mask-radial-at-bottom-right mask-radial-at-center mask-radial-at-left mask-radial-at-right mask-radial-at-top mask-radial-at-top-left mask-radial-at-top-right mask-radial-closest-corner mask-radial-closest-side mask-radial-farthest-corner mask-radial-farthest-side mask-repeat mask-repeat-round mask-repeat-space mask-repeat-x mask-repeat-y mask-right mask-subtract mask-top mask-top-left mask-top-right mask-type-alpha mask-type-luminance".split_whitespace().collect::<Vec<_>>();
    let mut input = common::input(&names);
    input.config = WindConfig::default();
    let result = compile(&input);
    assert_eq!(result.rules.len(), names.len(), "{:?}", result.diagnostics);
    for css in [
        "mask-clip: view-box;",
        "mask-clip: no-clip;",
        "mask-position: left top;",
        "mask-mode: match-source;",
        "mask-repeat: round;",
        "mask-type: alpha;",
        "--zw-mask-radial-position: top left;",
        "mask-image: none;",
        "mask-origin: padding-box;",
    ] {
        assert!(result.parts.utilities.contains(css), "{css}");
    }
}

#[test]
fn axis_stops_share_side_slots_and_allow_independent_position_and_color() {
    for (axis, layers) in [
        ("x", &["left", "right"][..]),
        ("y", &["top", "bottom"][..]),
        ("t", &["top"][..]),
        ("r", &["right"][..]),
        ("l", &["left"][..]),
        ("b", &["bottom"][..]),
        ("linear", &["linear"][..]),
        ("radial", &["radial"][..]),
        ("conic", &["conic"][..]),
    ] {
        let mut input = common::input(&[
            &format!("mask-{axis}-from-20%"),
            &format!("mask-{axis}-from-brand/50"),
            &format!("mask-{axis}-to-[transparent]"),
            &format!("mask-{axis}-to-[80%]"),
            "mask-add",
            "sm:mask-none",
        ]);
        input
            .config
            .tokens
            .colors
            .insert("brand".into(), "#2563eb".into());
        let result = compile(&input);
        assert!(
            result.diagnostics.is_empty(),
            "{axis}: {:?}",
            result.diagnostics
        );
        input.candidates.reverse();
        assert_eq!(compile(&input), result);
        let css = &result.parts.utilities;
        for layer in layers {
            for decl in [
                "from-position: 20%;",
                "from-color: color-mix(in oklab, var(--zw-color-brand) 50%, transparent);",
                "to-position: 80%;",
                "to-color: transparent;",
            ] {
                assert!(
                    css.contains(&format!("--zw-mask-{layer}-{decl}")),
                    "{axis} {decl}: {css}"
                );
            }
        }
        assert!(
            css.find("mask-composite: intersect;").unwrap()
                < css.find("mask-composite: add;").unwrap()
        );
        assert!(css.find("mask-image: var(").unwrap() < css.find("mask-image: none;").unwrap());
        for default in [
            "initial-value: linear-gradient(#fff, #fff);",
            "initial-value: black;",
            "initial-value: transparent;",
            "initial-value: 0%;",
            "initial-value: 100%;",
            "inherits: false;",
        ] {
            assert!(result.parts.registrations.contains(default), "{default}");
        }
    }
}

#[test]
fn angles_lists_and_arbitrary_mask_properties_are_typed() {
    for (name, expected) in [
        (
            "mask-[linear-gradient(red,blue)]",
            "mask-image: linear-gradient(red,blue);",
        ),
        ("mask-size-[50%_auto]", "mask-size: 50% auto;"),
        ("mask-position-[right_20%]", "mask-position: right 20%;"),
        (
            "mask-radial-at-[25%_50%]",
            "--zw-mask-radial-position: 25% 50%;",
        ),
        ("mask-linear-30", "--zw-mask-angle: 30deg;"),
        ("-mask-linear-30", "--zw-mask-angle: -30deg;"),
        ("mask-linear-[to_right]", "--zw-mask-angle: to right;"),
        (
            "mask-linear-[red,blue]",
            "--zw-mask-linear: linear-gradient(red,blue);",
        ),
        ("-mask-conic-90", "--zw-mask-conic-angle: -90deg;"),
        ("mask-conic-[45deg]", "--zw-mask-conic-angle: 45deg;"),
        (
            "mask-conic-[from_45deg,red,blue]",
            "--zw-mask-conic: conic-gradient(from 45deg,red,blue);",
        ),
        (
            "mask-radial-[circle,red,blue]",
            "--zw-mask-radial: radial-gradient(circle,red,blue);",
        ),
        (
            "mask-conic-to-[30deg]",
            "--zw-mask-conic-to-position: 30deg;",
        ),
        (
            "mask-linear-from-[2rem]",
            "--zw-mask-linear-from-position: 2rem;",
        ),
        ("mask-l-to-[red]", "--zw-mask-left-to-color: red;"),
    ] {
        let result = compile(&common::input(&[name]));
        assert!(
            result.parts.utilities.contains(expected),
            "{name}: {:?} {}",
            result.diagnostics,
            result.parts.utilities
        );
    }
}

#[test]
fn invalid_masks_emit_no_rules() {
    for name in [
        "mask-linear",
        "mask-linear-from-inherit/50",
        "mask-radial",
        "mask-conic",
        "mask-radial-20",
        "mask-linear-2.5",
        "mask-linear-[bad]",
        "mask-radial-[blah]",
        "mask-conic-[10px]",
        "mask-[red]",
        "mask-[url(unsafe)]",
        "mask-size-[-2px]",
        "mask-position-[red]",
        "mask-radial-at-[red]",
        "mask-radial-at-[10%,20%]",
        "mask-b-from-[auto]",
        "mask-y-from-20%/40",
        "mask-conic-to-[2px]",
        "mask-t-from-bogus",
        "mask-clip-padding/50",
        "-mask-t-from-20%",
        "-mask-radial-[circle]",
        "mask-x-from-[red;display:none]",
    ] {
        let result = compile(&common::input(&[name]));
        assert!(
            result.rules.is_empty(),
            "{name}: {}",
            result.parts.utilities
        );
    }
}
#[test]
fn unrelated_authored_names_stay_ordinary_in_strict_mode() {
    use zudo_wind::{Origin, SourcePositionKind};
    for name in ["mask-wrapper", "mask-none-wrapper"] {
        let mut input = common::input(&[name]);
        input.config.strict = true;
        input.candidates[0].origin = Origin::Source {
            source_id: "card.tsx".into(),
            byte_offset: 0,
            byte_length: name.len(),
            line: 1,
            byte_column: 1,
            literal_byte_offset: 0,
            literal_byte_length: name.len(),
            position_kind: SourcePositionKind::Class,
        };
        let result = compile(&input);
        assert_eq!(result.ordinary_classes, input.candidates, "{name}");
        assert!(
            result.diagnostics.is_empty(),
            "{name}: {:?}",
            result.diagnostics
        );
    }
}

#[test]
fn preludes_stay_separate_from_stops_and_opaque_fallbacks() {
    let result = compile(&common::input(&[
        "mask-radial-[at_25%_25%]",
        "mask-radial-to-90%",
        "mask-linear-45",
        "mask-conic-45",
        "sm:mask-linear-90",
    ]));
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let css = &result.parts.utilities;
    for decl in [
        "--zw-mask-radial-prelude: at 25% 25%;",
        "radial-gradient(var(--zw-mask-radial-prelude, var(--zw-mask-radial-shape)",
        "--zw-mask-linear: var(--zw-mask-linear-active, linear-gradient(#fff, #fff));",
        "--zw-mask-conic: var(--zw-mask-conic-active, linear-gradient(#fff, #fff));",
    ] {
        assert!(css.contains(decl), "{decl}: {css}");
    }
}

// #5138: an `angle:` hint names the composable prelude angle, never a complete gradient list.
#[test]
fn angle_hinted_mask_variables_set_the_prelude_angle() {
    for (name, expected, absent) in [
        (
            "mask-linear-[angle:var(--a)]",
            "--zw-mask-angle: var(--a);",
            "linear-gradient(var(--a))",
        ),
        (
            "-mask-linear-[angle:var(--a)]",
            "--zw-mask-angle: calc(var(--a) * -1);",
            "linear-gradient(var(--a))",
        ),
        (
            "mask-conic-[angle:var(--a)]",
            "--zw-mask-conic-angle: var(--a);",
            "conic-gradient(var(--a))",
        ),
    ] {
        let result = compile(&common::input(&[name]));
        let css = &result.parts.utilities;
        assert!(
            css.contains(expected),
            "{name}: {:?} {css}",
            result.diagnostics
        );
        assert!(!css.contains(absent), "{name}: {css}");
    }
    let unhinted = compile(&common::input(&["mask-linear-[var(--stops)]"]));
    assert!(
        unhinted
            .parts
            .utilities
            .contains("--zw-mask-linear: linear-gradient(var(--stops));"),
        "{}",
        unhinted.parts.utilities
    );
    for name in ["mask-radial-[angle:var(--a)]", "mask-linear-[angle:red]"] {
        let result = compile(&common::input(&[name]));
        assert!(
            result.rules.is_empty(),
            "{name}: {}",
            result.parts.utilities
        );
    }
}

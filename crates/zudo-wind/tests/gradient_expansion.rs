mod common;
use zudo_wind::{compile, WindConfig};

#[test]
fn directions_angles_and_interpolation_match_the_pinned_reference() {
    for (direction, css) in [
        ("t", "top"),
        ("tr", "top right"),
        ("r", "right"),
        ("br", "bottom right"),
        ("b", "bottom"),
        ("bl", "bottom left"),
        ("l", "left"),
        ("tl", "top left"),
    ] {
        let mut input = common::input(&[&format!("bg-linear-to-{direction}")]);
        input.config = WindConfig::default();
        let result = compile(&input);
        assert!(
            result.parts.utilities.contains(&format!(
                "linear-gradient(to {css} in oklab, var(--zw-gradient-stops))"
            )),
            "{:?}",
            result.diagnostics
        );
    }
    for (name, prelude) in [
        ("bg-linear-40/lab", "linear-gradient(40deg in lab"),
        (
            "bg-linear-40/srgb-linear",
            "linear-gradient(40deg in srgb-linear",
        ),
        ("bg-linear-45/oklch", "linear-gradient(45deg in oklch"),
        ("-bg-linear-45", "linear-gradient(-45deg in oklab"),
        ("bg-linear-to-r/srgb", "linear-gradient(to right in srgb"),
        ("bg-radial/oklab", "radial-gradient(in oklab"),
        ("bg-conic", "conic-gradient(in oklab"),
        ("bg-conic-90", "conic-gradient(from 90deg in oklab"),
        (
            "-bg-conic-30/longer",
            "conic-gradient(from -30deg in oklch longer hue",
        ),
        (
            "bg-linear-[25deg,red,blue]",
            "linear-gradient(25deg,red,blue var(--zw-gradient-append, ))",
        ),
        (
            "bg-linear-[45deg]",
            "linear-gradient(45deg, var(--zw-gradient-stops))",
        ),
        ("-bg-linear-[0.5turn]", "linear-gradient(calc(0.5turn * -1)"),
        (
            "bg-radial-[at_30%_30%]",
            "radial-gradient(at 30% 30%, var(--zw-gradient-stops))",
        ),
        (
            "bg-radial-[circle_at_center,red,blue]",
            "radial-gradient(circle at center,red,blue var(--zw-gradient-append, ))",
        ),
        (
            "bg-conic-[from_90deg_at_center]",
            "conic-gradient(from 90deg at center, var(--zw-gradient-stops))",
        ),
        (
            "bg-conic-[red,blue]",
            "conic-gradient(red,blue var(--zw-gradient-append, ))",
        ),
    ] {
        let result = compile(&common::input(&[name]));
        assert!(
            result.parts.utilities.contains(prelude),
            "{name}: {} {:?}",
            result.stylesheet,
            result.diagnostics
        );
    }
}

#[test]
fn independent_color_and_position_slots_compose_and_reset() {
    let mut input = common::input(&[
        "bg-linear-to-br",
        "from-brand/50",
        "via-accent",
        "to-transparent",
        "from-10%",
        "via-50%",
        "to-90%",
        "sm:via-none",
        "hover:bg-none",
        "via-accent",
    ]);
    input
        .config
        .tokens
        .colors
        .insert("brand".into(), "#2563eb".into());
    input
        .config
        .tokens
        .colors
        .insert("accent".into(), "#db2777".into());
    let result = compile(&input);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    input.candidates.reverse();
    assert_eq!(compile(&input), result);
    let css = &result.parts.utilities;
    for expected in [
        "--zw-gradient-from: color-mix(in oklab, var(--zw-color-brand) 50%, transparent);",
        "--zw-gradient-via: var(--zw-color-accent);",
        "--zw-gradient-to: transparent;",
        "--zw-gradient-from-position: 10%;",
        "--zw-gradient-via-position: 50%;",
        "--zw-gradient-to-position: 90%;",
        "--zw-gradient-middle: var(--zw-gradient-via) var(--zw-gradient-via-position),;",
        "--zw-gradient-middle: initial;",
        "--zw-gradient-append: , var(--zw-gradient-stops);",
        "background-image: none;",
    ] {
        assert!(css.contains(expected), "{expected}: {css}");
    }
    assert_eq!(
        result
            .parts
            .registrations
            .matches("inherits: false;")
            .count(),
        9
    );
    assert_eq!(
        result
            .parts
            .registrations
            .matches("initial-value: transparent;")
            .count(),
        3
    );
    assert!(
        css.find("--zw-gradient-middle: initial;").unwrap()
            > css.find("--zw-gradient-middle: var(").unwrap()
    );
    let reset = compile(&common::input(&["bg-none", "bg-linear-45"]));
    assert!(
        reset.stylesheet.find("background-image: none;").unwrap()
            > reset.stylesheet.find("linear-gradient(").unwrap()
    );
}

#[test]
fn arbitrary_gradients_distinguish_colors_from_stop_positions() {
    for (name, decl) in [
        ("from-current", "--zw-gradient-from: currentColor;"),
        (
            "via-[red]/25",
            "--zw-gradient-via: color-mix(in oklab, red 25%, transparent);",
        ),
        ("to-[20px]", "--zw-gradient-to-position: 20px;"),
        ("from-[var(--color)]", "--zw-gradient-from: var(--color);"),
        ("via-[50%]", "--zw-gradient-via-position: 50%;"),
        (
            "to-[percentage:var(--pos)]",
            "--zw-gradient-to-position: var(--pos);",
        ),
        ("to-[color:var(--ink)]", "--zw-gradient-to: var(--ink);"),
    ] {
        let result = compile(&common::input(&[name]));
        assert!(
            result.parts.utilities.contains(decl),
            "{name}: {} {:?}",
            result.stylesheet,
            result.diagnostics
        );
    }
}

#[test]
fn invalid_gradients_emit_nothing() {
    for name in [
        "bg-linear",
        "bg-linear-to-foo",
        "-bg-linear-to-t",
        "bg-linear-1.5",
        "bg-radial-5",
        "bg-linear-to-r/invalid",
        "bg-linear-[25deg]/oklab",
        "bg-radial-[garbage]",
        "bg-linear-[red]",
        "bg-linear-[url(bad)]",
        "bg-linear-[red,blue;display:none]",
        "bg-conic-[20px]",
        "from-10%/50",
        "from-25.1%",
        "via-[auto]",
        "via-[10px]/25",
        "to-[10deg]",
        "from-current/101",
        "via-none/50",
        "-to-transparent",
        "from-missing",
    ] {
        let result = compile(&common::input(&[name]));
        assert!(result.rules.is_empty(), "{name}: {}", result.stylesheet);
    }
}

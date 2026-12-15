mod common;

use zudo_wind::{compile, explain, ExplanationOutcome, WindConfig};

const XY: &str = "var(--zw-scale-x) var(--zw-scale-y)";
const XYZ: &str = "var(--zw-scale-x) var(--zw-scale-y) var(--zw-scale-z)";

fn property(candidate: &str, name: &str) -> String {
    let result = explain(candidate, &WindConfig::default());
    assert_eq!(
        result.outcome,
        ExplanationOutcome::ResolvedUtility,
        "{candidate}: {:?}",
        result.diagnostics
    );
    assert!(result.diagnostics.is_empty(), "{candidate}");
    result
        .declarations
        .into_iter()
        .find(|d| d.property == name)
        .unwrap_or_else(|| panic!("{candidate} missing {name}"))
        .value
}

#[test]
fn percentages_write_axes_and_typed_arbitrary_values_keep_units() {
    for n in [0, 50, 95, 100, 105, 110, 125, 150] {
        let base = format!("scale-{n}");
        assert_eq!(property(&base, "scale"), XY);
        for axis in ["x", "y", "z"] {
            let name = format!("--zw-scale-{axis}");
            assert_eq!(property(&base, &name), format!("{n}%"));
            let candidate = format!("scale-{axis}-{n}");
            assert_eq!(property(&candidate, &name), format!("{n}%"));
            assert_eq!(
                property(&candidate, "scale"),
                if axis == "z" { XYZ } else { XY }
            );
        }
    }
    for (candidate, prop, value) in [
        ("scale-[1.15]", "scale", "1.15"),
        ("scale-[1.25_0.5]", "scale", "1.25 0.5"),
        ("scale-[1_2_3]", "scale", "1 2 3"),
        ("scale-[125%]", "scale", "125%"),
        ("scale-x-[80%]", "--zw-scale-x", "80%"),
        ("scale-y-[1.2]", "--zw-scale-y", "1.2"),
        ("scale-z-[var(--depth)]", "--zw-scale-z", "var(--depth)"),
        ("-scale-95", "--zw-scale-x", "-95%"),
        ("-scale-x-100", "--zw-scale-x", "-100%"),
        ("scale-x-[-1]", "--zw-scale-x", "-1"),
        ("scale-3d", "scale", XYZ),
        ("scale-none", "scale", "none"),
    ] {
        assert_eq!(property(candidate, prop), value, "{candidate}");
    }
}

#[test]
fn scales_compose_independently_of_translate_rotate_and_source_order() {
    let mut input = common::input(&[
        "scale-3d",
        "scale-z-150",
        "scale-y-105",
        "scale-x-50",
        "scale-95",
        "translate-x-px",
        "rotate-45",
        "hover:scale-105",
        "sm:scale-none",
        "scale-y-105",
    ]);
    let result = compile(&input);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let order = result
        .rules
        .iter()
        .filter(|r| r.candidate.contains("scale"))
        .map(|r| r.candidate.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        [
            "scale-95",
            "scale-x-50",
            "scale-y-105",
            "scale-z-150",
            "scale-3d",
            "hover:scale-105",
            "sm:scale-none"
        ]
    );
    assert!(result.stylesheet.contains("rotate: 45deg;"));
    assert!(result
        .stylesheet
        .contains("translate: var(--zw-translate-x) var(--zw-translate-y);"));
    assert!(result.stylesheet.contains(":hover"));
    for axis in ["x", "y", "z"] {
        let key = format!("@property --zw-scale-{axis}");
        assert_eq!(result.parts.registrations.matches(&key).count(), 1);
        let registration = result
            .parts
            .registrations
            .split_once(&key)
            .unwrap()
            .1
            .split_once('}')
            .unwrap()
            .0;
        assert!(registration.contains("inherits: false;"));
        assert!(registration.contains("initial-value: 1;"));
    }
    input.candidates.reverse();
    assert_eq!(compile(&input), result);
}

#[test]
fn origins_and_delay_follow_reference_values() {
    for (suffix, value) in [
        ("left", "0"),
        ("right", "100%"),
        ("top", "top"),
        ("bottom", "bottom"),
        ("center", "center"),
        ("top-left", "0 0"),
        ("top-right", "100% 0"),
        ("bottom-left", "0 100%"),
        ("bottom-right", "100% 100%"),
        ("[25%_40%]", "25% 40%"),
    ] {
        assert_eq!(
            property(&format!("origin-{suffix}"), "transform-origin"),
            value
        );
    }
    for (suffix, value) in [
        ("0", "0ms"),
        ("75", "75ms"),
        ("150", "150ms"),
        ("[.5s]", ".5s"),
        ("[20ms]", "20ms"),
        ("[-2s]", "-2s"),
        ("[var(--time)]", "var(--time)"),
    ] {
        assert_eq!(
            property(&format!("delay-{suffix}"), "transition-delay"),
            value
        );
    }
    let output = compile(&common::input(&[
        "transition-transform",
        "delay-150",
        "duration-200",
        "ease-[linear]",
    ]));
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    for expected in [
        "transition-property: transform,translate,rotate,scale;",
        "transition-delay: 150ms;",
        "transition-duration: 200ms;",
        "transition-timing-function: linear;",
    ] {
        assert!(output.stylesheet.contains(expected), "{expected}");
    }
}

#[test]
fn rejected_delay_scale_and_origin_cases() {
    for candidate in [
        "-delay-75",
        "delay-1.5",
        "delay-00",
        "delay-[3]",
        "delay-[2px]",
        "delay-[1s;overflow:hidden]",
        "delay-20/50",
        "scale",
        "scale-1.5",
        "scale-01",
        "scale-1/2",
        "scale-50%",
        "scale-[2px]",
        "scale-x-[1_2]",
        "-scale-[1_2]",
        "scale-y-[none]",
        "scale-z-[var(x)]",
        "-scale-none",
        "-scale-3d",
        "scale-none/50",
        "scale-3d/50",
        "origin-[red]",
        "-origin-top",
        "origin-top/10",
    ] {
        let result = explain(candidate, &WindConfig::default());
        assert!(
            result.declarations.is_empty(),
            "{candidate} {:?}",
            result.declarations
        );
    }
}

#[test]
fn numeric_and_viewport_order() {
    assert_eq!(property("origin-[-5%_20%]", "transform-origin"), "-5% 20%");
    for (a, b) in [
        ("scale-95", "scale-105"),
        ("delay-75", "delay-150"),
        ("w-full", "w-svh"),
    ] {
        let css = compile(&common::input(&[b, a])).stylesheet;
        assert!(css.find(a).unwrap() < css.find(b).unwrap(), "{css}");
    }
}

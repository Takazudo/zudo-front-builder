mod common;

use zudo_wind::{compile, WindConfig};

#[test]
fn native_layout_and_interaction_need_no_tokens() {
    for (name, expected) in [
        ("grid-flow-row", "grid-auto-flow: row;"),
        ("grid-flow-col-dense", "grid-auto-flow: column dense;"),
        ("auto-cols-fr", "grid-auto-columns: minmax(0, 1fr);"),
        ("auto-rows-min", "grid-auto-rows: min-content;"),
        (
            "auto-rows-[minmax(2rem,_1fr)]",
            "grid-auto-rows: minmax(2rem, 1fr);",
        ),
        ("auto-cols-[15ch_1fr]", "grid-auto-columns: 15ch 1fr;"),
        ("content-end-safe", "align-content: safe flex-end;"),
        ("content-between", "align-content: space-between;"),
        ("self-auto", "align-self: auto;"),
        ("self-baseline-last", "align-self: last baseline;"),
        ("self-end-safe", "align-self: safe flex-end;"),
        ("place-items-end-safe", "place-items: safe end;"),
        ("place-content-baseline", "place-content: baseline;"),
        ("place-self-auto", "place-self: auto;"),
        ("isolate", "isolation: isolate;"),
        ("isolation-auto", "isolation: auto;"),
        ("table-auto", "table-layout: auto;"),
        ("table-fixed", "table-layout: fixed;"),
        ("border-collapse", "border-collapse: collapse;"),
        ("border-separate", "border-collapse: separate;"),
        ("caption-bottom", "caption-side: bottom;"),
        ("scroll-auto", "scroll-behavior: auto;"),
        ("scroll-smooth", "scroll-behavior: smooth;"),
        ("will-change-scroll", "will-change: scroll-position;"),
        (
            "will-change-[opacity,_transform]",
            "will-change: opacity, transform;",
        ),
        (
            "will-change-[var(--features)]",
            "will-change: var(--features);",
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
            result.parts.utilities
        );
    }
}

#[test]
fn invalid_tracks_and_feature_lists_are_rejected() {
    for name in [
        "auto-cols-[red]",
        "auto-rows-[repeat(3,_1fr)]",
        "auto-rows-[minmax(1fr,_1fr)]",
        "will-change-[20px]",
        "will-change-[auto,opacity]",
        "will-change-[opacity,,transform]",
        "will-change-[opacity_transform]",
        "will-change-[will-change]",
        "will-change-[inherit]",
        "will-change-[opacity;display:none]",
        "touch-pan-x/50",
        "-content-between",
    ] {
        let result = compile(&common::input(&[name]));
        assert!(result.rules.is_empty(), "{name}: {}", result.stylesheet);
        assert!(!result.diagnostics.is_empty(), "{name}");
    }
}

#[test]
fn touch_slots_are_non_inheriting_and_responsive_resets_win() {
    let mut input = common::input(&[
        "touch-pan-x",
        "touch-pinch-zoom",
        "touch-pan-up",
        "sm:touch-none",
        "touch-pan-x",
    ]);
    let result = compile(&input);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    input.candidates.reverse();
    assert_eq!(compile(&input), result);
    for (slot, value) in [
        ("pan-x", "pan-x"),
        ("pan-y", "pan-up"),
        ("pinch-zoom", "pinch-zoom"),
    ] {
        assert_eq!(
            result
                .parts
                .registrations
                .matches(&format!("@property --zw-{slot} "))
                .count(),
            1
        );
        assert!(result
            .parts
            .utilities
            .contains(&format!("--zw-{slot}: {value};")));
    }
    assert_eq!(
        result
            .parts
            .registrations
            .matches("inherits: false;")
            .count(),
        3
    );
    let css = &result.parts.utilities;
    let composed = "touch-action: var(--zw-pan-x, ) var(--zw-pan-y, ) var(--zw-pinch-zoom, );";
    assert_eq!(css.matches(composed).count(), 3);
    assert!(css.rfind(composed).unwrap() < css.find("touch-action: none;").unwrap());
}

#[test]
fn touch_resets_follow_composed_values_in_the_same_scope() {
    for reset in ["auto", "none", "manipulation"] {
        let result = compile(&common::input(&[
            &format!("touch-{reset}"),
            "touch-pan-y",
            "touch-pinch-zoom",
        ]));
        let css = &result.parts.utilities;
        assert!(
            css.rfind("touch-action: var(").unwrap()
                < css.find(&format!("touch-action: {reset};")).unwrap()
        );
        assert!(!result.parts.registrations.contains("initial-value:"));
    }
}

#[test]
fn unrelated_authored_names_stay_ordinary_in_strict_mode() {
    use zudo_wind::{Origin, SourcePositionKind};
    for name in [
        "table-wrapper",
        "isolate-card",
        "table-fixed-header",
        "content-center-panel",
        "touch-pan-left-foo",
        "wrap-normal-block",
        "caption-top-right",
        "scroll-smooth-link",
        "isolate_card",
        "content-area",
        "content-centering",
        "contents-list",
    ] {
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
fn reject_negative_sizes_at_each_track_and_layer_boundary() {
    for name in [
        "auto-rows-[1fr_-4px]",
        "auto-cols-[minmax(-1px,_1fr)]",
        "bg-size-[100%,-5px]",
        "bg-size-[auto,-5%]",
    ] {
        let result = compile(&common::input(&[name]));
        assert!(result.rules.is_empty() && result.has_errors(), "{name}");
    }
}

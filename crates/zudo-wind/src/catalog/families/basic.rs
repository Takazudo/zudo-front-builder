use super::*;
use lightningcss::{traits::Parse, values::ident::CustomIdent};

// Lightning CSS treats will-change as an unknown property. Validate the
// comma-separated <animateable-feature> list before accepting its token stream.
pub(crate) fn valid_will_change(value: &str) -> bool {
    let value = value.trim();
    if value.eq_ignore_ascii_case("auto") {
        return true;
    }
    value.split(',').all(|part| {
        let part = part.trim();
        if let Some(variable) = part.strip_prefix("var(").and_then(|s| s.strip_suffix(')')) {
            return variable.starts_with("--") && CustomIdent::parse_string(variable).is_ok();
        }
        CustomIdent::parse_string(part).is_ok_and(|feature| {
            !matches!(
                feature.0.to_ascii_lowercase().as_str(),
                "auto" | "will-change" | "none" | "all"
            )
        })
    })
}

pub(super) fn add(entries: &mut Vec<CatalogEntry>) {
    entries.push(entry(
        "grid-flow",
        "grid",
        6,
        0,
        &["grid-auto-flow"],
        &[ValueKind::Keyword],
        &[
            ("row", "row"),
            ("col", "column"),
            ("dense", "dense"),
            ("row-dense", "row dense"),
            ("col-dense", "column dense"),
        ],
        &[],
        None,
        false,
        false,
        OWN,
        Some("col-dense"),
        "column dense",
    ));
    for (root, property) in [
        ("auto-cols", "grid-auto-columns"),
        ("auto-rows", "grid-auto-rows"),
    ] {
        entries.push(entry(
            root,
            "grid",
            6,
            0,
            &[property],
            &[ValueKind::Keyword, ValueKind::Arbitrary],
            &[
                ("auto", "auto"),
                ("min", "min-content"),
                ("max", "max-content"),
                ("fr", "minmax(0, 1fr)"),
            ],
            &[],
            Some(property),
            false,
            false,
            OWN,
            Some("fr"),
            "minmax(0, 1fr)",
        ));
    }
    for (root, property, value) in [
        ("isolate", "isolation", "isolate"),
        ("isolation-auto", "isolation", "auto"),
        ("table-auto", "table-layout", "auto"),
        ("table-fixed", "table-layout", "fixed"),
        ("border-separate", "border-collapse", "separate"),
        ("caption-top", "caption-side", "top"),
        ("caption-bottom", "caption-side", "bottom"),
    ] {
        entries.push(entry(
            root,
            "layout",
            49,
            0,
            &[property],
            STATIC,
            &[],
            &[],
            None,
            false,
            false,
            OWN,
            None,
            value,
        ));
    }
    entries.push(entry(
        "will-change",
        "interaction",
        40,
        0,
        &["will-change"],
        &[ValueKind::Keyword, ValueKind::Arbitrary],
        &[
            ("auto", "auto"),
            ("scroll", "scroll-position"),
            ("contents", "contents"),
            ("transform", "transform"),
        ],
        &[],
        Some("will-change"),
        false,
        false,
        OWN,
        Some("scroll"),
        "scroll-position",
    ));
    for (root, property, value) in [
        ("scroll-auto", "scroll-behavior", "auto"),
        ("scroll-smooth", "scroll-behavior", "smooth"),
        ("touch-auto", "touch-action", "auto"),
        ("touch-manipulation", "touch-action", "manipulation"),
        ("touch-none", "touch-action", "none"),
    ] {
        entries.push(entry(
            root,
            "interaction",
            40,
            4,
            &[property],
            STATIC,
            &[],
            &[],
            None,
            false,
            false,
            OWN,
            None,
            value,
        ));
    }
    touch_axes(entries);
}

fn touch_axes(entries: &mut Vec<CatalogEntry>) {
    const X: &str = "--zw-pan-x";
    const Y: &str = "--zw-pan-y";
    const PINCH: &str = "--zw-pinch-zoom";
    const TOUCH: &str = "var(--zw-pan-x, ) var(--zw-pan-y, ) var(--zw-pinch-zoom, )";
    for (root, axis, value) in [
        ("touch-pan-left", X, "pan-left"),
        ("touch-pan-right", X, "pan-right"),
        ("touch-pan-x", X, "pan-x"),
        ("touch-pan-up", Y, "pan-up"),
        ("touch-pan-down", Y, "pan-down"),
        ("touch-pan-y", Y, "pan-y"),
        ("touch-pinch-zoom", PINCH, "pinch-zoom"),
    ] {
        let mut item = entry(
            root,
            "interaction",
            40,
            if axis == X {
                1
            } else if axis == Y {
                2
            } else {
                3
            },
            &[axis],
            STATIC,
            &[],
            &[],
            None,
            false,
            false,
            OWN,
            None,
            value,
        );
        set_templates(
            &mut item,
            &[resolved(axis), fixed("touch-action", TOUCH)],
            &[(axis, value), ("touch-action", TOUCH)],
        );
        item.registrations = [X, Y, PINCH]
            .map(|name| Registration {
                name,
                syntax: "*",
                inherits: false,
                initial_value: "",
            })
            .to_vec();
        entries.push(item);
    }
}

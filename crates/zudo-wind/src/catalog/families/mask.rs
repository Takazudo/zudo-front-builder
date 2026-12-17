use super::*;
use crate::{catalog::arbitrary, Candidate, ValidatedTokens, ValueStatus};
use lightningcss::{
    traits::Parse,
    values::{angle::Angle, gradient::Gradient},
};

const STACK: &str = "var(--zw-mask-linear), var(--zw-mask-radial), var(--zw-mask-conic)";
const EDGES: &str =
    "var(--zw-mask-left), var(--zw-mask-right), var(--zw-mask-bottom), var(--zw-mask-top)";
const OPAQUE: &str = "linear-gradient(#fff, #fff)";
const SHAPE: &str = "--zw-mask-radial-shape";
const SIZE: &str = "--zw-mask-radial-size";
const CENTER: &str = "--zw-mask-radial-position";

struct Layer {
    image: &'static str,
    active: &'static str,
    gradient: &'static str,
    input: &'static str,
    base: &'static str,
    colors: [&'static str; 2],
    positions: [&'static str; 2],
}

// Catalog templates have static lifetimes. Form each layer's related names
// together so both sides of a two-axis shorthand reference the same slots
// as the individual side utilities.
macro_rules! layer {
    ($name:literal, $function:literal, $prefix:literal, $input:literal, $base:literal) => {
        Layer {
            image: concat!("--zw-mask-", $name),
            active: concat!("--zw-mask-", $name, "-active"),
            gradient: concat!(
                $function,
                "-gradient(",
                $prefix,
                ", var(--zw-mask-",
                $name,
                "-from-color) var(--zw-mask-",
                $name,
                "-from-position), var(--zw-mask-",
                $name,
                "-to-color) var(--zw-mask-",
                $name,
                "-to-position))"
            ),
            input: $input,
            base: $base,
            colors: [
                concat!("--zw-mask-", $name, "-from-color"),
                concat!("--zw-mask-", $name, "-to-color"),
            ],
            positions: [
                concat!("--zw-mask-", $name, "-from-position"),
                concat!("--zw-mask-", $name, "-to-position"),
            ],
        }
    };
}
const LEFT: Layer = layer!("left", "linear", "to left", "", "");
const RIGHT: Layer = layer!("right", "linear", "to right", "", "");
const TOP: Layer = layer!("top", "linear", "to top", "", "");
const BOTTOM: Layer = layer!("bottom", "linear", "to bottom", "", "");
const LINEAR: Layer = layer!(
    "linear",
    "linear",
    "var(--zw-mask-angle)",
    "--zw-mask-angle",
    "var(--zw-mask-linear-active, linear-gradient(#fff, #fff))"
);
const RADIAL:Layer=layer!("radial","radial","var(--zw-mask-radial-prelude, var(--zw-mask-radial-shape) var(--zw-mask-radial-size) at var(--zw-mask-radial-position))","--zw-mask-radial-prelude","var(--zw-mask-radial-active, linear-gradient(#fff, #fff))");
const CONIC: Layer = layer!(
    "conic",
    "conic",
    "from var(--zw-mask-conic-angle)",
    "--zw-mask-conic-angle",
    "var(--zw-mask-conic-active, linear-gradient(#fff, #fff))"
);

fn composition(
    item: &mut CatalogEntry,
    layers: &[&Layer],
    templates: &[DeclarationTemplate],
    example: &str,
) {
    let mut all = vec![
        fixed("mask-image", STACK),
        fixed("mask-composite", "intersect"),
    ];
    item.registrations = slots(&[LINEAR.image, RADIAL.image, CONIC.image], "*", OPAQUE);
    if layers[0].input.is_empty() {
        all.push(fixed(LINEAR.image, EDGES));
        item.registrations.extend(slots(
            &[LEFT.image, RIGHT.image, BOTTOM.image, TOP.image],
            "*",
            OPAQUE,
        ));
    }
    for layer in layers {
        if !layer.input.is_empty() {
            item.registrations.extend(slots(&[layer.active], "*", ""));
        }
        if layer.input == RADIAL.input {
            item.registrations.extend(slots(&[layer.input], "*", ""));
            for (name, value) in [
                (SHAPE, "ellipse"),
                (SIZE, "farthest-corner"),
                (CENTER, "center"),
            ] {
                item.registrations.extend(slots(&[name], "*", value));
            }
        } else if !layer.input.is_empty() {
            item.registrations
                .extend(slots(&[layer.input], "*", "0deg"));
        }
        for index in 0..2 {
            item.registrations.extend(slots(
                &[layer.colors[index]],
                "*",
                ["black", "transparent"][index],
            ));
            item.registrations
                .extend(slots(&[layer.positions[index]], "*", ["0%", "100%"][index]));
        }
    }
    all.extend_from_slice(templates);
    let expected: Vec<_> = all
        .iter()
        .map(|t| {
            (
                t.property,
                match t.value {
                    EmissionValue::Fixed(s) => s,
                    _ => example,
                },
            )
        })
        .collect();
    set_templates(item, &all, &expected);
    item.default_overrides.push(DefaultOverride {
        property: "mask-composite",
        overriding_entry_id: "v1.mask-composite",
    });
}

pub(super) fn add(entries: &mut Vec<CatalogEntry>) {
    use ValueKind::*;
    for (rank, axis, layers) in [
        (0, "y", &[&TOP, &BOTTOM][..]),
        (1, "x", &[&RIGHT, &LEFT][..]),
        (2, "t", &[&TOP][..]),
        (3, "r", &[&RIGHT][..]),
        (4, "b", &[&BOTTOM][..]),
        (5, "l", &[&LEFT][..]),
        (7, "linear", &[&LINEAR][..]),
        (9, "radial", &[&RADIAL][..]),
        (11, "conic", &[&CONIC][..]),
    ] {
        let layer = layers[0];
        if !layer.input.is_empty() {
            let signed = axis != "radial";
            let (suffix, example) = if signed {
                ("45", "45deg")
            } else {
                ("[at_center]", "at center")
            };
            let mut item = entry(
                &format!("mask-{axis}"),
                "mask",
                59,
                rank - 1,
                &[layer.input],
                if signed {
                    &[Integer, Arbitrary]
                } else {
                    &[Arbitrary]
                },
                &[],
                &[],
                Some("background-image"),
                false,
                signed,
                OWN,
                Some(suffix),
                example,
            );
            composition(
                &mut item,
                layers,
                &[fixed(layer.image, layer.base), resolved(layer.input)],
                example,
            );
            entries.push(item);
            // A complete stop list is already an image. Never feed it to the
            // angle or radial prelude property consumed by composable stops.
            let image = format!("{axis}-gradient(red,blue)");
            let root = format!("mask-{axis}");
            let mut complete = entry(
                &root,
                "mask",
                59,
                rank - 1,
                &[layer.image],
                &[Arbitrary],
                &[],
                &[],
                Some("mask-image"),
                false,
                false,
                OWN,
                Some("[red,blue]"),
                &image,
            );
            set_id(&mut complete, &format!("v1.{root}.list"));
            composition(&mut complete, layers, &[resolved(layer.image)], &image);
            entries.push(complete);
        }
        for (i, side) in ["from", "to"].iter().enumerate() {
            let root = format!("mask-{axis}-{side}");
            for color in [true, false] {
                let mut item = if color {
                    entry(
                        &root,
                        "mask",
                        59,
                        rank,
                        &[layer.colors[i]],
                        &[Keyword, Token, Arbitrary],
                        &[
                            ("current", "currentColor"),
                            ("transparent", "transparent"),
                            ("inherit", "inherit"),
                        ],
                        &[TokenCategory::Color],
                        Some("color"),
                        false,
                        false,
                        OWN,
                        Some("current"),
                        "currentColor",
                    )
                } else {
                    let mut position = entry(
                        &root,
                        "mask",
                        59,
                        rank,
                        &[layer.positions[i]],
                        &[Integer, Arbitrary],
                        &[],
                        &[],
                        Some("padding-top"),
                        false,
                        false,
                        OWN,
                        Some("20%"),
                        "20%",
                    );
                    set_id(&mut position, &format!("v1.{root}.position"));
                    position
                };
                let mut templates = Vec::new();
                for l in layers {
                    if l.input.is_empty() {
                        templates.push(fixed(l.image, l.gradient));
                    } else {
                        templates.push(fixed(l.active, l.gradient));
                        templates.push(fixed(l.image, l.base));
                    }
                    templates.push(resolved(if color { l.colors[i] } else { l.positions[i] }));
                }
                composition(
                    &mut item,
                    layers,
                    &templates,
                    if color { "currentColor" } else { "20%" },
                );
                entries.push(item);
            }
        }
    }
    for (rank, root, property, check, example, expected) in [
        (
            12,
            "mask",
            "mask-image",
            "background-image",
            "[linear-gradient(red,blue)]",
            "linear-gradient(red,blue)",
        ),
        (
            16,
            "mask-radial-at",
            CENTER,
            "background-position",
            "[30%_50%]",
            "30% 50%",
        ),
        (
            21,
            "mask-size",
            "mask-size",
            "background-size",
            "[2rem_3rem]",
            "2rem 3rem",
        ),
        (
            24,
            "mask-position",
            "mask-position",
            "background-position",
            "[30%_40%]",
            "30% 40%",
        ),
    ] {
        entries.push(entry(
            root,
            "mask",
            59,
            rank,
            &[property],
            &[Arbitrary],
            &[],
            &[],
            Some(check),
            false,
            false,
            OWN,
            Some(example),
            expected,
        ));
    }
    let mut add_static = |rank, name: &str, property: &'static str, value: &str| {
        let root = format!("mask-{name}");
        let mut item = entry(
            &root,
            "mask",
            59,
            rank,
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
        );
        if property == "mask-composite" {
            set_id(&mut item, &format!("v1.mask-composite.{name}"));
        }
        entries.push(item);
    };
    add_static(13, "none", "mask-image", "none");
    for shape in ["circle", "ellipse"] {
        add_static(14, shape, SHAPE, shape);
    }
    for size in [
        "closest-side",
        "closest-corner",
        "farthest-side",
        "farthest-corner",
    ] {
        add_static(15, &format!("radial-{size}"), SIZE, size);
    }
    for (key, position) in [
        ("bottom", "bottom"),
        ("bottom-left", "left bottom"),
        ("bottom-right", "right bottom"),
        ("center", "center"),
        ("left", "left"),
        ("right", "right"),
        ("top", "top"),
        ("top-left", "left top"),
        ("top-right", "right top"),
    ] {
        add_static(
            17,
            &format!("radial-at-{key}"),
            CENTER,
            &key.replace('-', " "),
        );
        add_static(
            if key < "position" { 23 } else { 25 },
            key,
            "mask-position",
            position,
        );
    }
    for mode in ["add", "subtract", "intersect", "exclude"] {
        add_static(18, mode, "mask-composite", mode);
    }
    for mode in ["alpha", "luminance"] {
        add_static(19, mode, "mask-mode", mode);
        add_static(19, &format!("type-{mode}"), "mask-type", mode);
    }
    add_static(19, "match", "mask-mode", "match-source");
    for size in ["auto", "contain", "cover"] {
        add_static(20, size, "mask-size", size);
    }
    for area in ["border", "padding", "content", "fill", "stroke", "view"] {
        for (kind, p) in [("clip", "mask-clip"), ("origin", "mask-origin")] {
            add_static(22, &format!("{kind}-{area}"), p, &format!("{area}-box"));
        }
    }
    add_static(22, "no-clip", "mask-clip", "no-clip");
    for repeat in [
        "repeat",
        "no-repeat",
        "repeat-x",
        "repeat-y",
        "repeat-round",
        "repeat-space",
    ] {
        add_static(
            26,
            repeat,
            "mask-repeat",
            match repeat {
                "repeat-round" => "round",
                "repeat-space" => "space",
                other => other,
            },
        );
    }
}

type ResultValue = Result<(String, ValueStatus), String>;

fn gradient_input(root: &str, raw: &str, negative: bool, list: bool) -> ResultValue {
    let kind = root.trim_start_matches("mask-");
    let hinted = raw.starts_with("angle:");
    let raw = raw.strip_prefix("angle:").unwrap_or(raw);
    if hinted && (list || kind == "radial") {
        return Err("an `angle:` hint sets the linear or conic prelude angle".into());
    }
    if !list && kind != "radial" && (hinted || Angle::parse_string(raw).is_ok()) {
        let (angle, status) = arbitrary::validate("rotate", raw)?;
        return Ok((
            if negative {
                format!("calc({angle} * -1)")
            } else {
                angle
            },
            status,
        ));
    }
    if negative {
        return Err("expected an angle".into());
    }
    if list && raw.starts_with("var(") {
        return arbitrary::validate("background-image", &format!("{kind}-gradient({raw})"));
    }
    // Validate the whole prelude using two synthetic stops. An extra
    // authored stop would increase the count and cannot be a prelude.
    let tail = if list { "" } else { ",red,blue" };
    let (image, status) =
        arbitrary::validate("background-image", &format!("{kind}-gradient({raw}{tail})"))?;
    let count = match Gradient::parse_string(&image) {
        Ok(Gradient::Linear(g)) => g.items.len(),
        Ok(Gradient::Radial(g)) => g.items.len(),
        Ok(Gradient::Conic(g)) => g.items.len(),
        _ => return Err("invalid mask gradient".into()),
    };
    if list && count >= 2 {
        return Ok((image, status));
    }
    if !list && count == 2 && kind != "conic" {
        let value = image
            .split_once('(')
            .and_then(|(_, v)| v.strip_suffix(')'))
            .and_then(|v| v.strip_suffix(tail))
            .ok_or("invalid mask gradient prelude")?;
        return Ok((value.into(), status));
    }
    Err("expected a mask gradient list or prelude".into())
}

pub(crate) fn value(
    entry: &CatalogEntry,
    suffix: &str,
    candidate: &Candidate,
    tokens: &ValidatedTokens,
) -> ResultValue {
    let raw = suffix.strip_prefix('[').and_then(|s| s.strip_suffix(']'));
    let negative = candidate.utility.negative;
    let modifier = candidate.utility.slash_modifier.as_ref();
    if entry.root.ends_with("-from") || entry.root.ends_with("-to") {
        if entry.id.ends_with(".position") && entry.root.starts_with("mask-conic-") {
            if let Some(raw) = raw {
                let hinted = raw.starts_with("angle:") || raw.starts_with("percentage:");
                let raw = raw
                    .strip_prefix("angle:")
                    .or_else(|| raw.strip_prefix("percentage:"))
                    .unwrap_or(raw);
                if modifier.is_some()
                    || !(raw.ends_with('%')
                        || Angle::parse_string(raw).is_ok()
                        || raw.starts_with("var(") && hinted)
                {
                    return Err("expected a conic angle or percentage".into());
                }
                return arbitrary::validate(
                    if raw.ends_with('%') {
                        "padding-top"
                    } else {
                        "rotate"
                    },
                    raw,
                );
            }
        }
        if suffix == "inherit" && modifier.is_some() {
            return Err("inherit cannot be mixed with opacity".into());
        }
        return gradient::value(entry, suffix, candidate, tokens);
    }
    if modifier.is_some() {
        return Err("unexpected mask modifier".into());
    }
    if let Some(fixed) = &entry.fixed_value {
        if suffix.is_empty() {
            return Ok((fixed.clone(), ValueStatus::Verified));
        }
        return Err("expected an exact mask class".into());
    }
    if matches!(
        entry.root.as_str(),
        "mask-linear" | "mask-radial" | "mask-conic"
    ) {
        if let Some(raw) = raw {
            return gradient_input(&entry.root, raw, negative, entry.id.ends_with(".list"));
        }
        if entry.root != "mask-radial"
            && suffix.parse::<u32>().is_ok_and(|n| n.to_string() == suffix)
        {
            let sign = if negative { "-" } else { "" };
            return Ok((format!("{sign}{suffix}deg"), ValueStatus::Verified));
        }
        return Err("expected an integer mask angle or bracket value".into());
    }
    let property = entry
        .grammar
        .arbitrary_property
        .ok_or("missing mask type")?;
    let (value, status) = arbitrary::validate(property, raw.ok_or("expected bracket value")?)?;
    if entry.root == "mask-radial-at" && value.contains(',') && !value.starts_with("var(") {
        return Err("expected a single radial center".into());
    }
    Ok((value, status))
}

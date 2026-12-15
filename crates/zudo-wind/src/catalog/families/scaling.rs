use super::*;
use crate::ValueStatus;

const AXES: [&str; 3] = ["--zw-scale-x", "--zw-scale-y", "--zw-scale-z"];
const XY: &str = "var(--zw-scale-x) var(--zw-scale-y)";
const XYZ: &str = "var(--zw-scale-x) var(--zw-scale-y) var(--zw-scale-z)";

fn register_axes(entry: &mut CatalogEntry) {
    entry.registrations = AXES
        .map(|name| Registration {
            name,
            syntax: "<number> | <percentage>",
            inherits: false,
            initial_value: "1",
        })
        .to_vec();
}

pub(super) fn add(entries: &mut Vec<CatalogEntry>) {
    let mut uniform = entry(
        "scale",
        "scale",
        50,
        0,
        &AXES,
        &[ValueKind::Integer],
        &[],
        &[],
        None,
        false,
        true,
        OWN,
        Some("105"),
        "105%",
    );
    set_templates(
        &mut uniform,
        &[
            resolved(AXES[0]),
            resolved(AXES[1]),
            resolved(AXES[2]),
            fixed("scale", XY),
        ],
        &[
            (AXES[0], "105%"),
            (AXES[1], "105%"),
            (AXES[2], "105%"),
            ("scale", XY),
        ],
    );
    register_axes(&mut uniform);
    entries.push(uniform);
    for (root, axis, scale) in [
        ("scale-x", AXES[0], XY),
        ("scale-y", AXES[1], XY),
        ("scale-z", AXES[2], XYZ),
    ] {
        let mut entry = entry(
            root,
            "scale",
            50,
            1,
            &[axis],
            &[ValueKind::Integer, ValueKind::Arbitrary],
            &[],
            &[],
            Some("scale"),
            false,
            true,
            OWN,
            Some("95"),
            "95%",
        );
        set_templates(
            &mut entry,
            &[resolved(axis), fixed("scale", scale)],
            &[(axis, "95%"), ("scale", scale)],
        );
        register_axes(&mut entry);
        entries.push(entry);
    }
    let mut three = entry(
        "scale-3d",
        "scale",
        50,
        2,
        &["scale"],
        STATIC,
        &[],
        &[],
        None,
        false,
        false,
        OWN,
        None,
        XYZ,
    );
    register_axes(&mut three);
    entries.push(three);

    // A bracketed scale is a complete individual transform. It wins over
    // the named axis utilities without mutating their variables.
    let mut arbitrary = entry(
        "scale",
        "scale",
        50,
        3,
        &["scale"],
        &[ValueKind::Arbitrary],
        &[],
        &[],
        Some("scale"),
        false,
        true,
        OWN,
        Some("[1.25_0.5]"),
        "1.25 0.5",
    );
    set_id(&mut arbitrary, "v1.scale.arbitrary");
    entries.push(arbitrary);
    entries.push(entry(
        "scale-none",
        "scale",
        50,
        4,
        &["scale"],
        STATIC,
        &[],
        &[],
        None,
        false,
        false,
        OWN,
        None,
        "none",
    ));
}

pub(crate) fn value(
    entry: &CatalogEntry,
    suffix: &str,
    negative: bool,
) -> Result<(String, ValueStatus), String> {
    let delay = entry.root == "delay";
    let expected = || {
        format!(
            "{} requires an unsigned integer or a bracketed CSS value",
            entry.root
        )
    };
    if let Some(value) = suffix.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if !entry.grammar.accepted_kinds.contains(&ValueKind::Arbitrary) {
            return Err(expected());
        }
        let property = if delay { "transition-delay" } else { "scale" };
        // A negative literal delay is valid CSS, but -delay-N is not a utility.
        let signed = value
            .strip_prefix('-')
            .filter(|v| v.starts_with(|c: char| c.is_ascii_digit() || c == '.'));
        if let Some(positive) = signed {
            if negative {
                return Err(expected());
            }
            let (decoded, status) = super::super::arbitrary::validate(property, positive)?;
            let signed = format!("-{decoded}");
            crate::value_check::property_value_status(
                property,
                &signed,
                status == ValueStatus::CategoryUnverified,
            )?;
            if !delay && entry.root != "scale" {
                crate::value_check::property_value_status(
                    "opacity",
                    &signed,
                    status == ValueStatus::CategoryUnverified,
                )?;
            }
            return Ok((signed, status));
        }
        let (decoded, status) = super::super::arbitrary::validate(property, value)?;
        if !delay && (entry.root != "scale" || negative) {
            // Opacity shares the single <number> | <percentage> grammar.
            // In particular, do not feed a whole tuple to a single axis.
            crate::value_check::property_value_status(
                "opacity",
                &decoded,
                status == ValueStatus::CategoryUnverified,
            )
            .map_err(|_| "an axis or negated scale requires one number or percentage".to_owned())?;
        }
        return Ok((decoded, status));
    }
    let n = suffix.parse::<u32>().map_err(|_| expected())?;
    if !entry.grammar.accepted_kinds.contains(&ValueKind::Integer) || suffix != n.to_string() {
        return Err(expected());
    }
    Ok((
        if delay {
            format!("{n}ms")
        } else {
            format!("{n}%")
        },
        ValueStatus::Verified,
    ))
}

use super::*;
use crate::{Candidate, ValidatedTokens, ValueStatus};

const STACK: &str = "var(--zw-inset-ring-layer, 0 0 #0000), var(--zw-ring-offset-layer, 0 0 #0000), var(--zw-ring-layer, 0 0 #0000), var(--zw-elevation, 0 0 #0000)";
const OUTER: &str = "var(--zw-ring-inset, ) 0 0 0 calc(var(--zw-ring-width) + var(--zw-ring-offset-width, 0px)) var(--zw-ring-color, currentColor)";
const OFFSET: &str =
    "var(--zw-ring-inset, ) 0 0 0 var(--zw-ring-offset-width) var(--zw-ring-offset-color, #fff)";
const INNER: &str =
    "inset 0 0 0 var(--zw-inset-ring-width) var(--zw-inset-ring-color, currentColor)";

fn stack_slots() -> Vec<Registration> {
    slots(
        &[
            "--zw-inset-ring-layer",
            "--zw-ring-offset-layer",
            "--zw-ring-layer",
            "--zw-elevation",
        ],
        "*",
        "",
    )
}

pub(super) fn register_shadow(shadow: &mut CatalogEntry) {
    shadow.registrations = stack_slots();
    set_templates(
        shadow,
        &[
            resolved("box-shadow"),
            resolved("--zw-elevation"),
            fixed("box-shadow", STACK),
        ],
        &[
            ("box-shadow", "none"),
            ("--zw-elevation", "0 0 #0000"),
            ("box-shadow", STACK),
        ],
    );
}

// 'none' is a complete box-shadow value but cannot appear in a shadow list.
pub(crate) fn compose_shadow(
    declarations: &mut [Declaration],
    tokens: &ValidatedTokens,
    suffix: &str,
) {
    let key = if suffix.is_empty() { "default" } else { suffix };
    if declarations[0].value.trim().eq_ignore_ascii_case("none")
        || tokens
            .config
            .shadows
            .get(key)
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("none"))
    {
        declarations[1].value = "0 0 #0000".into();
    }
}

pub(super) fn add(entries: &mut Vec<CatalogEntry>) {
    for (root, width, layer, paint, color) in [
        (
            "ring",
            "--zw-ring-width",
            "--zw-ring-layer",
            OUTER,
            "--zw-ring-color",
        ),
        (
            "inset-ring",
            "--zw-inset-ring-width",
            "--zw-inset-ring-layer",
            INNER,
            "--zw-inset-ring-color",
        ),
        (
            "ring-offset",
            "--zw-ring-offset-width",
            "--zw-ring-offset-layer",
            OFFSET,
            "--zw-ring-offset-color",
        ),
    ] {
        let offset = root == "ring-offset";
        let mut kinds = vec![ValueKind::Integer, ValueKind::Arbitrary];
        if !offset {
            kinds.insert(0, ValueKind::Exact);
        }
        let mut size = entry(
            root,
            "ring",
            54,
            0,
            &[width],
            &kinds,
            &[],
            &[],
            Some("letter-spacing"),
            false,
            false,
            OWN,
            offset.then_some("1"),
            "1px",
        );
        set_id(&mut size, &format!("v1.{root}.width"));
        let mut templates = vec![resolved(width), fixed(layer, paint)];
        let mut example = vec![(width, "1px"), (layer, paint)];
        if !offset {
            templates.push(fixed("box-shadow", STACK));
            example.push(("box-shadow", STACK));
        }
        set_templates(&mut size, &templates, &example);
        size.registrations = stack_slots();
        size.registrations.extend(slots(&[width, color], "*", ""));
        if root != "inset-ring" {
            size.registrations
                .extend(slots(&["--zw-ring-inset"], "*", ""));
        }
        if root == "ring" {
            size.registrations
                .extend(slots(&["--zw-ring-offset-width"], "*", ""));
        }
        entries.push(size);

        let mut tint = entry(
            root,
            "ring",
            54,
            1,
            &[color],
            &[ValueKind::Keyword, ValueKind::Token, ValueKind::Arbitrary],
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
        );
        set_id(&mut tint, &format!("v1.{root}.color"));
        tint.registrations = slots(&[color], "*", "");
        entries.push(tint);
    }
    let mut inset = entry(
        "ring-inset",
        "ring",
        54,
        2,
        &["--zw-ring-inset"],
        STATIC,
        &[],
        &[],
        None,
        false,
        false,
        OWN,
        None,
        "inset",
    );
    inset.registrations = slots(&["--zw-ring-inset"], "*", "");
    entries.push(inset);
}

pub(crate) fn value(
    entry: &CatalogEntry,
    suffix: &str,
    candidate: &Candidate,
    tokens: &ValidatedTokens,
) -> Result<(String, ValueStatus), String> {
    let color = entry.grammar.allows_color_opacity;
    let offset = entry.root == "ring-offset";
    let err = || {
        format!(
            "{} expects an unsigned pixel count, a CSS length or a configured color",
            entry.root
        )
    };
    if candidate.utility.slash_modifier.is_some() {
        return Err(err());
    }
    if let Some(fixed) = &entry.fixed_value {
        if suffix.is_empty() {
            return Ok((fixed.clone(), ValueStatus::Verified));
        }
        if entry.root == "ring-inset" {
            return Err(err());
        }
    }
    if let Some(raw) = suffix.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if color {
            return super::super::arbitrary::validate(
                "color",
                raw.strip_prefix("color:").unwrap_or(raw),
            );
        }
        // Unhinted variables are colors. Letter spacing accepts a single
        // length, including math functions, plus the inapplicable "normal".
        if raw.starts_with("var(") {
            return Err(err());
        }
        let (length, status) = super::super::arbitrary::validate(
            "letter-spacing",
            raw.strip_prefix("length:").unwrap_or(raw),
        )?;
        if length.trim().eq_ignore_ascii_case("normal") {
            return Err(err());
        }
        return Ok((length, status));
    }
    let pixels = suffix
        .parse::<u32>()
        .ok()
        .filter(|n| n.to_string() == suffix);
    if color {
        if offset && pixels.is_some() {
            return Err(err());
        }
        if let Some((_, v)) = entry.grammar.keywords.iter().find(|(k, _)| *k == suffix) {
            return Ok((v.to_string(), ValueStatus::Verified));
        }
        if tokens.contains(TokenCategory::Color, suffix) {
            let status = tokens
                .value_statuses
                .get(&format!("tokens.colors.{suffix}"))
                .copied()
                .unwrap_or(ValueStatus::Verified);
            return Ok((format!("var(--zw-color-{suffix})"), status));
        }
    } else if let Some(px) = pixels {
        if offset || !tokens.contains(TokenCategory::Color, suffix) {
            return Ok((format!("{px}px"), ValueStatus::Verified));
        }
    }
    Err(err())
}

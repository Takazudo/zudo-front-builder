use super::*;
use crate::{catalog::arbitrary, Candidate, ValidatedTokens, ValueStatus};
use lightningcss::{
    traits::Parse,
    values::{angle::Angle, gradient::Gradient},
};

const DIRECTIONS: &[(&str, &str)] = &[
    ("to-t", "to top"),
    ("to-tr", "to top right"),
    ("to-r", "to right"),
    ("to-br", "to bottom right"),
    ("to-b", "to bottom"),
    ("to-bl", "to bottom left"),
    ("to-l", "to left"),
    ("to-tl", "to top left"),
];
const STOPS: &str = "--zw-gradient-stops";
const APPEND: &str = "--zw-gradient-append";
const MIDDLE: &str = "--zw-gradient-middle";
const MIDDLE_VALUE: &str = "var(--zw-gradient-via) var(--zw-gradient-via-position),";
const STOP_VALUE:&str="var(--zw-gradient-from) var(--zw-gradient-from-position), var(--zw-gradient-middle, ) var(--zw-gradient-to) var(--zw-gradient-to-position)";

fn registrations() -> Vec<Registration> {
    let mut r = slots(&[STOPS, APPEND, MIDDLE], "*", "");
    r.extend(slots(
        &[
            "--zw-gradient-from",
            "--zw-gradient-via",
            "--zw-gradient-to",
        ],
        "<color>",
        "transparent",
    ));
    for (name, initial) in [
        ("--zw-gradient-from-position", "0%"),
        ("--zw-gradient-via-position", "50%"),
        ("--zw-gradient-to-position", "100%"),
    ] {
        r.extend(slots(&[name], "<length-percentage>", initial));
    }
    r
}

pub(super) fn add(entries: &mut Vec<CatalogEntry>) {
    use ValueKind::*;
    for (rank, root, kinds, example, output) in [
        (
            0,
            "bg-linear",
            vec![Keyword, Integer, Arbitrary],
            Some("to-r"),
            "linear-gradient(to right in oklab, var(--zw-gradient-stops))",
        ),
        (
            1,
            "bg-conic",
            vec![Exact, Integer, Arbitrary],
            None,
            "conic-gradient(in oklab, var(--zw-gradient-stops))",
        ),
        (
            2,
            "bg-radial",
            vec![Exact, Arbitrary],
            None,
            "radial-gradient(in oklab, var(--zw-gradient-stops))",
        ),
    ] {
        let mut image = entry(
            root,
            "gradient",
            56,
            rank,
            &["background-image"],
            &kinds,
            if root == "bg-linear" { DIRECTIONS } else { &[] },
            &[],
            Some("background-image"),
            false,
            root != "bg-radial",
            OWN,
            example,
            output,
        );
        image.registrations = registrations();
        entries.push(image);
    }
    let mut reset = entry(
        "via-none",
        "gradient",
        56,
        3,
        &[MIDDLE],
        STATIC,
        &[],
        &[],
        None,
        false,
        false,
        OWN,
        None,
        "initial",
    );
    reset.registrations = registrations();
    entries.push(reset);
    for (root, slot, position, percent) in [
        (
            "from",
            "--zw-gradient-from",
            "--zw-gradient-from-position",
            "10%",
        ),
        (
            "via",
            "--zw-gradient-via",
            "--zw-gradient-via-position",
            "50%",
        ),
        ("to", "--zw-gradient-to", "--zw-gradient-to-position", "90%"),
    ] {
        let mut color = entry(
            root,
            "gradient",
            56,
            4,
            &[slot],
            &[Keyword, Token, Arbitrary],
            &[("current", "currentColor"), ("transparent", "transparent")],
            &[TokenCategory::Color],
            Some("color"),
            false,
            false,
            OWN,
            Some("current"),
            "currentColor",
        );
        let mut templates = vec![resolved(slot)];
        let mut expected = vec![(slot, "currentColor")];
        if root == "via" {
            templates.push(fixed(MIDDLE, MIDDLE_VALUE));
            expected.push((MIDDLE, MIDDLE_VALUE));
        }
        templates.push(fixed(STOPS, STOP_VALUE));
        expected.push((STOPS, STOP_VALUE));
        templates.push(fixed(APPEND, ", var(--zw-gradient-stops)"));
        expected.push((APPEND, ", var(--zw-gradient-stops)"));
        set_templates(&mut color, &templates, &expected);
        color.registrations = registrations();
        entries.push(color);
        let mut offset = entry(
            root,
            "gradient",
            56,
            5,
            &[position],
            &[Integer, Arbitrary],
            &[],
            &[],
            Some("padding-top"),
            false,
            false,
            OWN,
            Some(percent),
            percent,
        );
        set_id(&mut offset, &format!("v1.{root}.position"));
        offset.registrations = registrations();
        entries.push(offset);
    }
}

type ResultValue = Result<(String, ValueStatus), String>;

fn integer(value: &str) -> bool {
    value.parse::<u32>().is_ok_and(|n| n.to_string() == value)
}

fn arbitrary_image(kind: &str, raw: &str, negative: bool) -> ResultValue {
    let raw = raw.strip_prefix("angle:").unwrap_or(raw);
    // Parse one whole image, and separately try a prelude followed by synthetic
    // stops. Only the prelude form needs project stops to complete the image.
    let function = format!("{kind}-gradient");
    if negative {
        if kind != "linear" || Angle::parse_string(raw).is_err() {
            return Err("only linear angles may be negated".into());
        }
        let (angle, status) = arbitrary::validate("rotate", raw)?;
        return Ok((
            format!("linear-gradient(calc({angle} * -1), var({STOPS}))"),
            status,
        ));
    }
    if let Ok((image, status)) =
        arbitrary::validate("background-image", &format!("{function}({raw})"))
    {
        if Gradient::parse_string(&image).is_ok_and(|gradient| match gradient {
            Gradient::Linear(g) => g.items.len() >= 2,
            Gradient::Radial(g) => g.items.len() >= 2,
            Gradient::Conic(g) => g.items.len() >= 2,
            _ => false,
        }) || status == ValueStatus::CategoryUnverified && raw.starts_with("var(")
        {
            // Complete lists work independently. With authored stops the list
            // is the prefix of a longer gradient, including a separating comma.
            let prefix = image.strip_suffix(')').ok_or("invalid gradient list")?;
            return Ok((format!("{prefix} var({APPEND}, ))"), status));
        }
    }
    let (probe, status) =
        arbitrary::validate("background-image", &format!("{function}({raw},red,blue)"))?;
    let prefix = probe
        .strip_suffix(",red,blue)")
        .ok_or("invalid gradient prelude")?;
    let is_prelude = Gradient::parse_string(&probe).is_ok_and(|gradient| match gradient {
        Gradient::Linear(g) => g.items.len() == 2,
        Gradient::Radial(g) => g.items.len() == 2,
        Gradient::Conic(g) => g.items.len() == 2,
        _ => false,
    });
    if !is_prelude {
        return Err("invalid gradient prelude or color list".into());
    }
    Ok((format!("{prefix}, var({STOPS}))"), status))
}

fn image(
    entry: &CatalogEntry,
    suffix: &str,
    raw: Option<&str>,
    modifier: Option<&str>,
    negative: bool,
) -> ResultValue {
    let kind = entry.root.trim_start_matches("bg-");
    if let Some(raw) = raw {
        if modifier.is_some() {
            return Err("arbitrary gradients do not accept interpolation modifiers".into());
        }
        return arbitrary_image(kind, raw, negative);
    }
    let interpolation = match modifier.unwrap_or("oklab") {
        method @ ("oklab" | "oklch" | "srgb" | "srgb-linear" | "lab" | "lch" | "hsl" | "hwb"
        | "xyz" | "xyz-d50" | "xyz-d65" | "display-p3" | "a98-rgb" | "prophoto-rgb"
        | "rec2020") => format!("in {method}"),
        hue @ ("longer" | "shorter" | "increasing" | "decreasing") => format!("in oklch {hue} hue"),
        _ => return Err("unsupported gradient interpolation method".into()),
    };
    let prelude = if kind != "linear" && suffix.is_empty() && !negative {
        String::new()
    } else if kind != "radial" && integer(suffix) {
        let from = if kind == "conic" { "from " } else { "" };
        let sign = if negative { "-" } else { "" };
        format!("{from}{sign}{suffix}deg ")
    } else if kind == "linear" && !negative {
        let (_, direction) = DIRECTIONS
            .iter()
            .find(|(key, _)| *key == suffix)
            .ok_or("expected a direction or an integer angle")?;
        format!("{direction} ")
    } else {
        return Err("invalid gradient angle or direction".into());
    };
    Ok((
        format!("{kind}-gradient({prelude}{interpolation}, var({STOPS}))"),
        ValueStatus::Verified,
    ))
}

pub(crate) fn value(
    entry: &CatalogEntry,
    suffix: &str,
    candidate: &Candidate,
    tokens: &ValidatedTokens,
) -> ResultValue {
    let modifier = candidate.utility.slash_modifier.as_deref();
    let raw = suffix.strip_prefix('[').and_then(|s| s.strip_suffix(']'));
    if entry.root.starts_with("bg-") {
        return image(entry, suffix, raw, modifier, candidate.utility.negative);
    }
    if entry.root == "via-none" {
        if !suffix.is_empty() || modifier.is_some() {
            return Err("via-none requires an exact match".into());
        }
        return Ok(("initial".into(), ValueStatus::Verified));
    }
    if entry.id.ends_with(".position") {
        if modifier.is_some() {
            return Err("gradient positions have no opacity".into());
        }
        if let Some(raw) = raw {
            if raw.starts_with("var(") {
                return Err("use length: or percentage: for a variable stop position".into());
            }
            let raw = raw
                .strip_prefix("length:")
                .or_else(|| raw.strip_prefix("percentage:"))
                .unwrap_or(raw);
            let (position, status) = arbitrary::validate("padding-top", raw)?;
            if position.eq_ignore_ascii_case("auto") {
                return Err("expected a stop length or percentage".into());
            }
            return Ok((position, status));
        }
        if suffix.strip_suffix('%').is_some_and(integer) {
            return Ok((suffix.into(), ValueStatus::Verified));
        }
        return Err("expected a gradient percentage or bracketed length".into());
    }
    let (mut color, status) = if let Some(raw) = raw {
        arbitrary::validate("color", raw.strip_prefix("color:").unwrap_or(raw))?
    } else if let Some((_, keyword)) = entry.grammar.keywords.iter().find(|(k, _)| *k == suffix) {
        ((*keyword).to_owned(), ValueStatus::Verified)
    } else if tokens.contains(TokenCategory::Color, suffix) {
        let status = tokens
            .value_statuses
            .get(&format!("tokens.colors.{suffix}"))
            .copied()
            .unwrap_or(ValueStatus::Verified);
        (format!("var(--zw-color-{suffix})"), status)
    } else {
        return Err("expected a configured gradient color or stop position".into());
    };
    if let Some(alpha) = modifier {
        if !integer(alpha) || alpha.parse::<u32>().unwrap_or(u32::MAX) > 100 {
            return Err("expected opacity from 0 to 100".into());
        }
        color = format!("color-mix(in oklab, {color} {alpha}%, transparent)");
    }
    Ok((color, status))
}

//! Filter functions occupy independent, non-inheriting slots. Every component
//! reinstalls its stack, so a variant can re-enable it after filter-none.
use super::*;
use crate::{Candidate, ValidatedTokens, ValueStatus};
use lightningcss::{
    properties::effects::{Filter, FilterList},
    traits::Parse,
    values::length::Length,
};

macro_rules! stack {
    ($first:literal, $($name:literal),+) => {
        (&[$first,$($name),+], concat!("var(", $first, ", )", $(" var(", $name, ", )",)+))
    };
}
type Stack = (&'static [&'static str], &'static str);
const FILTER: Stack = stack!(
    "--zw-filter-blur",
    "--zw-filter-brightness",
    "--zw-filter-contrast",
    "--zw-filter-grayscale",
    "--zw-filter-hue-rotate",
    "--zw-filter-invert",
    "--zw-filter-saturate",
    "--zw-filter-sepia",
    "--zw-filter-drop-shadow"
);
const BACKDROP: Stack = stack!(
    "--zw-backdrop-blur",
    "--zw-backdrop-brightness",
    "--zw-backdrop-contrast",
    "--zw-backdrop-grayscale",
    "--zw-backdrop-hue-rotate",
    "--zw-backdrop-invert",
    "--zw-backdrop-opacity",
    "--zw-backdrop-saturate",
    "--zw-backdrop-sepia"
);

pub(super) fn add(entries: &mut Vec<CatalogEntry>) {
    for (property, (names, list)) in [("filter", FILTER), ("backdrop-filter", BACKDROP)] {
        let backdrop = property == "backdrop-filter";
        for (rank, &slot) in names.iter().enumerate() {
            let root = slot
                .trim_start_matches("--zw-")
                .trim_start_matches("filter-");
            let function = root.trim_start_matches("backdrop-");
            let mut kinds = vec![ValueKind::Arbitrary];
            let mut keywords = vec![];
            let mut categories = vec![];
            let (suffix, value) = match function {
                "blur" | "drop-shadow" => {
                    kinds.extend([ValueKind::Keyword, ValueKind::Token]);
                    // Universal @property syntax has no initial value. The
                    // initial keyword selects the empty var() fallback.
                    keywords.push(("none", "initial"));
                    if function == "blur" {
                        categories.push(TokenCategory::Blur);
                        ("[4px]", "blur(4px)".to_owned())
                    } else {
                        categories.push(TokenCategory::DropShadow);
                        (
                            "[0_1px_2px_black]",
                            "drop-shadow(0 1px 2px black)".to_owned(),
                        )
                    }
                }
                _ => {
                    kinds.push(ValueKind::Integer);
                    match function {
                        "grayscale" => keywords.push(("", "grayscale(100%)")),
                        "invert" => keywords.push(("", "invert(100%)")),
                        "sepia" => keywords.push(("", "sepia(100%)")),
                        _ => {}
                    }
                    if !keywords.is_empty() {
                        kinds.push(ValueKind::Keyword);
                    }
                    if function == "hue-rotate" {
                        ("90", "hue-rotate(90deg)".to_owned())
                    } else {
                        ("75", format!("{function}(75%)"))
                    }
                }
            };
            let mut item = entry(
                root,
                "filter",
                57,
                rank as u16,
                &[slot],
                &kinds,
                &keywords,
                &categories,
                Some(property),
                false,
                function == "hue-rotate",
                OWN,
                Some(suffix),
                &value,
            );
            let mut templates = vec![resolved(slot)];
            let mut example = vec![(slot, value.as_str())];
            if backdrop {
                templates.push(fixed("-webkit-backdrop-filter", list));
                example.push(("-webkit-backdrop-filter", list));
            }
            templates.push(fixed(property, list));
            example.push((property, list));
            set_templates(&mut item, &templates, &example);
            item.registrations = slots(names, "*", "");
            entries.push(item);
        }
        let properties: &[&'static str] = if backdrop {
            &["-webkit-backdrop-filter", "backdrop-filter"]
        } else {
            &["filter"]
        };
        let mut direct = entry(
            property,
            "filter",
            57,
            10,
            properties,
            &[ValueKind::Keyword, ValueKind::Arbitrary],
            &[("", list), ("none", "none")],
            &[],
            Some(property),
            false,
            false,
            OWN,
            None,
            list,
        );
        direct.registrations = slots(names, "*", "");
        entries.push(direct);
    }
}

// Keep authored neighbors such as brightness-panel outside the numeric grammar.
pub(crate) fn matches(
    entry: &CatalogEntry,
    suffix: &str,
    candidate: &Candidate,
    tokens: &ValidatedTokens,
) -> bool {
    candidate.utility.arbitrary_value.is_some()
        || entry.grammar.keywords.iter().any(|(key, _)| *key == suffix)
        || entry
            .grammar
            .token_categories
            .iter()
            .any(|category| tokens.contains(*category, suffix))
        || (entry.grammar.accepted_kinds.contains(&ValueKind::Integer)
            && suffix.starts_with(|c: char| c.is_ascii_digit()))
}

fn nonnegative(length: &Length) -> bool {
    !matches!(length, Length::Value(n) if n.to_unit_value().0 < 0.0)
}

// Lightning CSS accepts negative literals for range-restricted arguments.
// Reject those separately, while allowing signed offsets and rotation.
pub(crate) fn valid_ranges(value: &str) -> bool {
    match FilterList::parse_string(value) {
        Ok(FilterList::None) => true,
        Ok(FilterList::Filters(filters)) => filters.iter().all(|f| match f {
            Filter::Blur(length) => nonnegative(length),
            Filter::DropShadow(shadow) => nonnegative(&shadow.blur),
            Filter::HueRotate(_) => true,
            Filter::Url(_) => false,
            Filter::Brightness(n)
            | Filter::Contrast(n)
            | Filter::Grayscale(n)
            | Filter::Invert(n)
            | Filter::Opacity(n)
            | Filter::Saturate(n)
            | Filter::Sepia(n) => {
                let amount: f32 = n.into();
                amount.is_finite() && amount >= 0.0
            }
        }),
        Err(_) => false,
    }
}

pub(crate) fn value(
    entry: &CatalogEntry,
    suffix: &str,
    candidate: &Candidate,
    tokens: &ValidatedTokens,
) -> Result<(String, ValueStatus), String> {
    let function = entry.root.strip_prefix("backdrop-").unwrap_or(&entry.root);
    let invalid = || format!("invalid {} value or missing project token", entry.root);
    if let Some((_, value)) = entry
        .grammar
        .keywords
        .iter()
        .find(|(key, _)| *key == suffix)
    {
        return Ok(((*value).into(), ValueStatus::Verified));
    }
    if let Some(raw) = &candidate.utility.arbitrary_value {
        if suffix != format!("[{raw}]")
            || raw.trim_matches('_').is_empty()
            || raw.contains('\\') && raw.replace("\\_", "").contains('\\')
        {
            return Err(invalid());
        }
        let wrapped = if function == "filter" {
            raw.clone()
        } else if candidate.utility.negative {
            format!("hue-rotate(calc({raw}_*_-1))")
        } else {
            format!("{function}({raw})")
        };
        let (css, status) = super::super::arbitrary::validate("filter", &wrapped)?;
        if !crate::value_check::valid_filter_lengths(&css)
            || (status == ValueStatus::Verified && !valid_ranges(&css))
        {
            return Err(invalid());
        }
        return Ok((css, status));
    }
    if let Some(&category) = entry.grammar.token_categories.first() {
        if !tokens.contains(category, suffix) {
            return Err(invalid());
        }
        let status = tokens
            .value_statuses
            .get(&format!("tokens.{}.{suffix}", category.config_name()))
            .copied()
            .unwrap_or(ValueStatus::Verified);
        return Ok((
            format!(
                "{function}(var(--zw-{}-{suffix}))",
                category.variable_prefix()
            ),
            status,
        ));
    }
    let (whole, fraction) = suffix.split_once('.').unwrap_or((suffix, ""));
    if !entry.grammar.accepted_kinds.contains(&ValueKind::Integer)
        || !whole.parse::<u32>().is_ok_and(|n| n.to_string() == whole)
        || (suffix.contains('.')
            && (function != "opacity" || !matches!(fraction, "25" | "5" | "75")))
    {
        return Err(invalid());
    }
    let argument = if function == "hue-rotate" {
        if candidate.utility.negative {
            format!("-{suffix}deg")
        } else {
            format!("{suffix}deg")
        }
    } else {
        format!("{suffix}%")
    };
    Ok((format!("{function}({argument})"), ValueStatus::Verified))
}

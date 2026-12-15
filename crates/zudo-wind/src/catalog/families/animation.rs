use super::*;
use crate::{Candidate, ValidatedTokens, ValueStatus};

pub(super) fn add(entries: &mut Vec<CatalogEntry>) {
    entries.push(entry(
        "animate-none",
        "animation",
        55,
        1,
        &["animation"],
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
    entries.push(entry(
        "animate",
        "animation",
        55,
        0,
        &["animation"],
        &[ValueKind::Token, ValueKind::Arbitrary],
        &[],
        &[TokenCategory::Animation],
        Some("animation"),
        false,
        false,
        OWN,
        Some("[wiggle_1s_linear]"),
        "wiggle 1s linear",
    ));
}

pub(crate) fn value(
    entry: &CatalogEntry,
    suffix: &str,
    candidate: &Candidate,
    tokens: &ValidatedTokens,
) -> Result<(String, ValueStatus), String> {
    if entry.root == "animate-none" && suffix.is_empty() {
        return Ok(("none".to_owned(), ValueStatus::Verified));
    }
    if let Some(input) = &candidate.utility.arbitrary_value {
        if suffix != format!("[{input}]") {
            return Err("animation must immediately follow animate-".to_owned());
        }
        let (value, _) = super::super::arbitrary::validate("animation", input)?;
        let status = crate::value_check::validate_value(
            crate::value_check::ValueCategory::Animation,
            &value,
        )?;
        return Ok((value, status));
    }
    let status = tokens
        .value_statuses
        .get(&format!("tokens.animations.{suffix}"))
        .ok_or_else(|| {
            format!("define wind.tokens.animations.{suffix} before using animate-{suffix}")
        })?;
    Ok((format!("var(--zw-animation-{suffix})"), *status))
}

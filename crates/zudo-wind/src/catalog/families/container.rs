use super::*;
use crate::{layers, Candidate, RuleMetadata, ValidatedTokens, ValidatedWindConfig, ValueStatus};
use lightningcss::{traits::Parse, values::ident::CustomIdent};

pub(super) fn add(entries: &mut Vec<CatalogEntry>) {
    entries.push(entry(
        "container",
        "container",
        58,
        0,
        &["width"],
        STATIC,
        &[],
        &[],
        None,
        false,
        false,
        OWN,
        None,
        "100%",
    ));
    let mut containment = entry(
        "@container",
        "containment",
        58,
        1,
        &["container-type"],
        &[ValueKind::Exact, ValueKind::Keyword],
        &[("normal", "normal"), ("size", "size")],
        &[],
        None,
        false,
        false,
        OWN,
        None,
        "inline-size",
    );
    set_id(&mut containment, "v1.containment");
    containment.examples.push(Example {
        candidate: "@container/card".to_owned(),
        declarations: vec![
            Declaration {
                property: "container-type".to_owned(),
                value: "inline-size".to_owned(),
            },
            Declaration {
                property: "container-name".to_owned(),
                value: "card".to_owned(),
            },
        ],
    });
    entries.push(containment);
}

pub(crate) fn value(
    entry: &CatalogEntry,
    suffix: &str,
    candidate: &Candidate,
    _tokens: &ValidatedTokens,
) -> Result<(String, ValueStatus), String> {
    if let Some(name) = candidate.utility.slash_modifier.as_deref() {
        // The modifier is interpolated into a declaration, not just a selector.
        // Accept a single literal ident, excluding container query operators.
        if entry.root != "@container" || !valid_name(name) {
            return Err("expected one CSS container name after /".to_owned());
        }
    }
    let value = if suffix.is_empty() {
        entry.fixed_value.as_deref()
    } else {
        entry
            .grammar
            .keywords
            .iter()
            .find(|(key, _)| *key == suffix)
            .map(|(_, value)| *value)
    };
    value
        .map(|v| (v.to_owned(), ValueStatus::Verified))
        .ok_or_else(|| {
            "expected container, @container, @container-normal or @container-size".to_owned()
        })
}

fn valid_name(name: &str) -> bool {
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_') || !c.is_ascii())
        && !matches!(name.to_ascii_lowercase().as_str(), "and" | "or" | "not")
        && CustomIdent::parse_string(name).is_ok()
}

pub(crate) fn append_name(
    entry: &CatalogEntry,
    candidate: &Candidate,
    declarations: &mut Vec<Declaration>,
) {
    if entry.root == "@container" {
        if let Some(name) = &candidate.utility.slash_modifier {
            declarations.push(Declaration {
                property: "container-name".to_owned(),
                value: name.clone(),
            });
        }
    }
}

// Emit at this rule's cascade position, inside the same outer variant conditions.
pub(crate) fn append_widths(
    block: &mut String,
    metadata: &RuleMetadata,
    config: &ValidatedWindConfig,
) {
    let selector = metadata
        .selector
        .as_deref()
        .expect("resolved container selector");
    for breakpoint in config.breakpoints.ranked() {
        let px = breakpoint.min_width_px;
        let width = layers::wrap(selector, &format!("max-width: {px}px;"));
        block.push_str(&layers::wrap(
            &format!("@media (min-width: {px}px)"),
            &width,
        ));
    }
}

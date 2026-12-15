use crate::{Candidate, Catalog, ResolvedRule, ValidatedWindConfig, VariantKind};

/// The ten ascending fields fixed by spec 1, revision 7. String comparison is
/// UTF-8 byte order. Scope and catalog order never override CSS specificity.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct SortKey {
    pub responsive_rank: usize,
    pub dark_rank: u8,
    pub pointer_rank: u8,
    pub relation_rank: u8,
    pub state_rank: u8,
    pub pseudo_rank: u8,
    pub conflict_group_rank: u16,
    pub scope_rank: u16,
    pub catalog_rank: usize,
    pub raw_candidate: String,
}

pub(crate) fn state_rank(state: &str) -> u8 {
    match state {
        "first" => 1,
        "last" => 2,
        "open" => 3,
        "focus-within" => 4,
        "hover" => 5,
        "focus" => 6,
        "focus-visible" => 7,
        "active" => 8,
        "disabled" => 9,
        "checked" => 10,
        _ => unreachable!("validated state"),
    }
}

pub(crate) fn sort_key(
    candidate: &Candidate,
    rule: &ResolvedRule,
    config: &ValidatedWindConfig,
    catalog: &Catalog,
) -> SortKey {
    let scope_rank = match rule.conflict_group {
        // Canonical decimal spellings sort numerically by length then bytes.
        "line-clamp" => match candidate.utility.named.strip_prefix("line-clamp-") {
            Some("none") => 12,
            Some(count) if count.starts_with('[') => 11,
            Some(count) => count.len() as u16,
            None => 0,
        },
        "containment" => u16::from(candidate.utility.slash_modifier.is_none()),
        "background"
            if rule
                .declarations
                .iter()
                .any(|d| d.property == "background-image" && d.value == "none") =>
        {
            u16::MAX
        }
        "filter" if matches!(rule.root.as_str(), "blur" | "backdrop-blur") => {
            rule.order_rank * 96 + 16
        }
        "scale" | "transition-delay" | "filter" | "ring" => {
            let axis = match rule.root.as_str() {
                "scale-y" => 1,
                "scale-z" => 2,
                _ => 0,
            };
            let suffix = candidate
                .utility
                .named
                .strip_prefix(&rule.root)
                .unwrap_or("")
                .trim_start_matches('-');
            let digits = if suffix == "none" {
                15
            } else if suffix.starts_with('[') {
                14
            } else {
                suffix.split('.').next().unwrap_or(suffix).len().min(13) as u16
            };
            rule.order_rank * 96
                + axis * 32
                + if candidate.utility.negative { 0 } else { 16 }
                + digits
        }
        "inset" | "sizing" | "padding" | "margin" | "gap" | "overflow" | "border-width"
        | "border-color" | "radius" | "scroll-margin" | "scroll-padding" => rule.order_rank,
        _ => 0,
    };
    // The catalog orders subentries by their listed rank, then root bytes.
    // Use its dense within-group position so the tuple has exactly ten fields.
    let primary = rule
        .entry_id
        .strip_prefix("v1.dimension.viewport.")
        .map(|root| format!("v1.{root}"))
        .or_else(|| (rule.root == "animate-none").then(|| "v1.animate".to_owned()));
    let catalog_rank = catalog
        .entries()
        .iter()
        .filter(|entry| entry.conflict_group_rank == rule.conflict_group_rank)
        .position(|entry| entry.id == primary.as_ref().unwrap_or(&rule.entry_id).as_str())
        .expect("resolved catalog entry");
    let mut key = SortKey {
        responsive_rank: 0,
        dark_rank: 0,
        pointer_rank: 0,
        relation_rank: 0,
        state_rank: 0,
        pseudo_rank: 0,
        // Explicit widths override the responsive container defaults. Gradient
        // images share background scope so bg-none resets them at equal specificity.
        conflict_group_rank: match rule.conflict_group {
            "container" => 7,
            "gradient" => 23,
            _ => rule.conflict_group_rank,
        },
        scope_rank,
        catalog_rank,
        raw_candidate: candidate.raw.clone(),
    };
    for variant in &candidate.variants.0 {
        match &variant.kind {
            VariantKind::Breakpoint { name, max } => {
                let breakpoint = config
                    .breakpoints
                    .ranked()
                    .iter()
                    .find(|entry| &entry.name == name)
                    .expect("configured breakpoint");
                key.responsive_rank = 2 * breakpoint.rank + if *max { 2 } else { 1 };
            }
            VariantKind::Dark => key.dark_rank = 1,
            VariantKind::Pointer { fine } => key.pointer_rank = if *fine { 2 } else { 1 },
            VariantKind::Relation { peer, state } => {
                key.relation_rank = state_rank(state) + if *peer { 10 } else { 0 }
            }
            VariantKind::State(state) => key.state_rank = state_rank(state),
            VariantKind::PseudoElement(pseudo) => {
                key.pseudo_rank = match pseudo.as_str() {
                    "before" => 1,
                    "after" => 2,
                    "marker" => 3,
                    "placeholder" => 4,
                    "backdrop" => 5,
                    "selection" => 6,
                    _ => unreachable!("validated pseudo-element"),
                }
            }
        }
    }
    key
}

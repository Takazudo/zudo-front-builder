//! A single account of each collision, shared by compile, explain and audit.
use serde::Serialize;

use crate::{
    explain::variable_references, Candidate, DeclarationView, Diagnostic, DiagnosticCode, Origin,
    OriginView, ResolvedRule, Severity, TokenCategory,
};

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Interpretation {
    pub entry_identifier: String,
    pub token: Option<String>,
    pub declarations: Vec<DeclarationView>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Collision {
    pub applied: Vec<Interpretation>,
    pub ignored: Vec<Interpretation>,
    pub rename: String,
    pub potential: bool,
    /// Present only in an audit, whose source plan defines the usage count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage_count: Option<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<OriginView>,
}

impl Interpretation {
    fn new(candidate: &Candidate, rule: &ResolvedRule) -> Self {
        let token = candidate
            .utility
            .named
            .strip_prefix(&rule.root)
            .and_then(|suffix| suffix.strip_prefix('-'))
            .and_then(|name| {
                rule.declarations
                    .iter()
                    .flat_map(|d| variable_references(&d.value))
                    .find_map(|variable| {
                        TokenCategory::ALL
                            .into_iter()
                            .find(|category| {
                                variable == format!("--zw-{}-{name}", category.variable_prefix())
                            })
                            .map(|category| format!("{}.{name}", category.config_name()))
                    })
            });
        Self {
            entry_identifier: rule.entry_id.clone(),
            token,
            declarations: rule
                .declarations
                .iter()
                .map(DeclarationView::from)
                .collect(),
        }
    }

    fn describe(&self) -> String {
        let declarations = self
            .declarations
            .iter()
            .map(|d| format!("{}: {}", d.property, d.value))
            .collect::<Vec<_>>()
            .join(", ");
        match &self.token {
            Some(token) => format!("{token} -> {declarations}"),
            None => declarations,
        }
    }
}

pub(crate) fn warnings(
    candidate: &Candidate,
    origin: &Origin,
    applied: &[ResolvedRule],
    ignored: &[ResolvedRule],
) -> Vec<Diagnostic> {
    if applied.len() < 2 && ignored.is_empty() {
        return Vec::new();
    }
    let applied = applied
        .iter()
        .map(|rule| Interpretation::new(candidate, rule))
        .collect::<Vec<_>>();
    let ignored = ignored
        .iter()
        .map(|rule| Interpretation::new(candidate, rule))
        .collect::<Vec<_>>();
    let mut diagnostics = Vec::new();
    for (code, reason, relevant) in [
        (
            DiagnosticCode::Zw017,
            "multiple interpretations emitted",
            applied.len() > 1,
        ),
        (
            DiagnosticCode::Zw018,
            "family precedence",
            !ignored.is_empty(),
        ),
    ] {
        if !relevant {
            continue;
        }
        let mut message = format!("Ambiguous utility {:?} ({reason}).", candidate.raw);
        for entry in &applied {
            message.push_str(&format!(" Applied {}.", entry.describe()));
        }
        for entry in &ignored {
            message.push_str(&format!(" Ignored {}.", entry.describe()));
        }
        let rename = match ignored
            .iter()
            .chain(&applied)
            .find_map(|entry| entry.token.as_ref())
        {
            Some(path) => format!("Consider renaming {path} to {path}-custom."),
            None => format!(
                "Reserve {:?} in wind.authoredClasses and rename your class.",
                candidate.raw
            ),
        };
        message.push(' ');
        message.push_str(&rename);
        diagnostics.push(Diagnostic {
            severity: Severity::Warning,
            code,
            candidate: Some(candidate.raw.clone()),
            origin: Some(Box::new(origin.clone())),
            message,
            suggested_spelling: None,
            rejection_id: None,
            collision: Some(Box::new(Collision {
                applied: applied.clone(),
                ignored: ignored.clone(),
                rename,
                potential: false,
                usage_count: None,
                locations: Vec::new(),
            })),
        });
    }
    diagnostics
}

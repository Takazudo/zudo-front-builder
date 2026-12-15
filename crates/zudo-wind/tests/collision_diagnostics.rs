mod common;

use zudo_wind::{
    audit, compile, explain, extract_candidates, render_audit_grouped, render_explanation,
    AuditInput, CompileInput, DiagnosticCode, FontSizeToken, Origin, OriginCandidate, Severity,
    SourceKind, WindConfig,
};

fn config() -> WindConfig {
    let mut config = common::config();
    config.strict = true;
    config.tokens.colors.insert("center".into(), "green".into());
    config.tokens.colors.insert("body".into(), "purple".into());
    config.tokens.font_sizes.insert(
        "body".into(),
        FontSizeToken {
            size: "1rem".into(),
            line_height: None,
        },
    );
    config
        .tokens
        .font_families
        .insert("brand".into(), "Arial".into());
    config
        .tokens
        .font_weights
        .insert("brand".into(), "600".into());
    config
}

#[test]
fn strict_compiles_once_per_used_collision_and_rechecks_each_generation() {
    let mut input = common::input(&[
        "text-center",
        "text-center",
        "text-center/50",
        "font-brand",
        "bg-body",
    ]);
    input.config = config();
    let result = compile(&input);
    assert_eq!(result.diagnostics.len(), 2, "{:?}", result.diagnostics);
    assert!(result
        .diagnostics
        .iter()
        .all(|d| d.severity == Severity::Warning));
    assert_eq!(result.diagnostics[0].code, DiagnosticCode::Zw017);
    assert_eq!(result.diagnostics[1].code, DiagnosticCode::Zw018);
    assert!(result.diagnostics[0]
        .message
        .contains("colors.center-custom"));
    assert!(result.diagnostics[1]
        .message
        .contains("Ignored fontWeights.brand -> font-weight"));
    assert!(result.stylesheet.contains("var(--zw-font-family-brand)"));
    assert!(!result.stylesheet.contains("var(--zw-font-weight-brand)"));
    input.candidates.reverse();
    assert_eq!(compile(&input), result);
    input.config.tokens.colors.remove("center");
    input.candidates.retain(|c| c.text != "text-center/50");
    input.config.tokens.font_weights.clear();
    assert!(compile(&input).diagnostics.is_empty());
    input.candidates.clear();
    input.config = config();
    assert!(compile(&input).diagnostics.is_empty());
}

#[test]
fn explain_reports_all_applied_entries_and_ignored_tokens() {
    let mut config = config();
    config
        .safelist
        .insert("a".into(), vec!["text-center".into(), "font-brand".into()]);
    let center = explain("text-center", &config);
    assert_eq!(center.declarations.len(), 2);
    assert_eq!(center.token_resolutions[0].category, "colors");
    assert_eq!(center.diagnostics.len(), 1);
    assert_eq!(
        center.diagnostics[0]
            .collision
            .as_ref()
            .unwrap()
            .applied
            .len(),
        2
    );
    assert!(render_explanation(&center).contains("multiple interpretations emitted"));
    let body = explain("text-body", &config);
    assert_eq!(body.declarations.len(), 1);
    assert_eq!(body.declarations[0].property, "color");
    let json = serde_json::to_value(&body).unwrap();
    let detail = &json["diagnostics"][0]["collision"];
    assert_eq!(detail["ignored"][0]["token"], "fontSizes.body");
    assert_eq!(detail["applied"][0]["token"], "colors.body");
    assert!(render_explanation(&body).contains("family precedence"));
    for name in [
        "fill-center",
        "text-center/50",
        "text-body/50",
        "text-panel",
    ] {
        assert!(explain(name, &config).diagnostics.is_empty(), "{name}");
    }
}

#[test]
fn audit_distinguishes_configuration_from_used_variants_without_counting_extra_rules() {
    let mut config = config();
    config.safelist.insert(
        "a".into(),
        vec!["font-brand".into(), "hover:text-center".into()],
    );
    for kind in [SourceKind::Tsx, SourceKind::Jsx, SourceKind::Html] {
        let source = b"\n<div class=\"hover:text-center hover:text-center text-body/50\" />";
        let report = audit(
            &AuditInput::single("src/card", extract_candidates(source, kind)),
            &config,
        );
        let row = |name: &str| {
            report
                .diagnostics
                .iter()
                .find(|d| d.candidate.as_deref() == Some(name))
                .unwrap()
        };
        assert_eq!(
            report
                .diagnostics
                .iter()
                .filter(|d| d.collision.is_some())
                .count(),
            4,
            "{:?}",
            report.diagnostics
        );
        assert!(row("bg-center").collision.as_ref().unwrap().potential);
        let center = row("hover:text-center");
        assert_eq!(center.origin.as_ref().unwrap().line, Some(2));
        let detail = center.collision.as_ref().unwrap();
        assert_eq!(detail.usage_count, Some(3));
        assert!(!detail.potential);
        assert_eq!(detail.locations.len(), 3);
        assert_eq!(row("font-brand").origin.as_ref().unwrap().kind, "safelist");
        let body = row("text-body");
        assert_eq!(body.origin.as_ref().unwrap().kind, "config");
        assert_eq!(body.collision.as_ref().unwrap().usage_count, Some(0));
        assert!(body.collision.as_ref().unwrap().potential);
        assert!(render_audit_grouped(&report).contains("hover:text-center [ZW017 warning] x3"));
    }
    config.authored_classes.insert("text-body".into(), true);
    assert!(!audit(&AuditInput::default(), &config)
        .diagnostics
        .iter()
        .any(|d| d.candidate.as_deref() == Some("text-body")));
}

#[test]
fn generated_origins_are_preserved_when_no_source_is_available() {
    for origin in [
        Origin::Manifest {
            producer: "library".into(),
            path: "classes.json".into(),
            index: 4,
        },
        Origin::RoleClass {
            role_key: "code".into(),
        },
    ] {
        let result = compile(&CompileInput {
            config: config(),
            candidates: vec![OriginCandidate {
                text: "text-center".into(),
                origin: origin.clone(),
            }],
        });
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].origin.as_deref(), Some(&origin));
    }
}

#[test]
fn potential_collision_with_a_longer_numeric_root() {
    let mut config = WindConfig::default();
    config.tokens.colors.insert("t-2".into(), "red".into());
    let report = audit(&AuditInput::default(), &config);
    let row = report
        .diagnostics
        .iter()
        .find(|row| row.candidate.as_deref() == Some("border-t-2"))
        .unwrap();
    assert_eq!(row.code, "ZW017");
    let collision = row.collision.as_ref().unwrap();
    assert!(collision.potential);
    assert_eq!(collision.applied.len(), 2);
}

//! #3523: underscore authored identifiers and the migration vocabulary across
//! every origin, asserting both emitted CSS and diagnostic severity.

use std::collections::BTreeMap;

use zudo_wind::catalog::migration::MIGRATION_VOCABULARY_VERSION;
use zudo_wind::{
    compile, explain, CompileInput, CompileResult, DiagnosticCode, ExplanationOutcome, Origin,
    OriginCandidate, Severity, SourcePositionKind, WindConfig,
};

fn config() -> WindConfig {
    let mut config = WindConfig::default();
    config.tokens.spacing_unit = Some("0.25rem".to_owned());
    config.tokens.colors = BTreeMap::from([
        ("ink".to_owned(), "#111".to_owned()),
        ("zd-black".to_owned(), "#000".to_owned()),
        ("zd-white".to_owned(), "#fff".to_owned()),
    ]);
    config
}

fn source(kind: SourcePositionKind) -> Origin {
    Origin::Source {
        source_id: "card.tsx".to_owned(),
        byte_offset: 10,
        byte_length: 4,
        line: 1,
        byte_column: 11,
        literal_byte_offset: 0,
        literal_byte_length: 40,
        position_kind: kind,
    }
}

fn manifest() -> Origin {
    Origin::Manifest {
        producer: "widgets".to_owned(),
        path: "wind.json".to_owned(),
        index: 0,
    }
}

fn compile_at(text: &str, origin: Origin, config: WindConfig) -> CompileResult {
    compile(&CompileInput {
        candidates: vec![
            OriginCandidate {
                text: text.to_owned(),
                origin,
            },
            OriginCandidate {
                text: "p-2".to_owned(),
                origin: source(SourcePositionKind::Class),
            },
        ],
        config,
    })
}

fn safelisted(text: &str, config: WindConfig) -> CompileResult {
    let mut config = config;
    config
        .safelist
        .insert("app".to_owned(), vec![text.to_owned(), "p-2".to_owned()]);
    compile(&CompileInput {
        candidates: Vec::new(),
        config,
    })
}

/// (code, severity) for the candidate under test; the `p-2` peer must always
/// still generate, so a stronger diagnostic never alters ordinary output.
fn outcome(result: &CompileResult, text: &str) -> Option<(DiagnosticCode, Severity)> {
    assert!(
        result
            .stylesheet
            .contains("padding: calc(var(--zw-spacing-unit) * 2)")
            || result.stylesheet.contains(".p-2"),
        "p-2 must still be emitted beside {text}: {}",
        result.stylesheet
    );
    assert!(
        !result
            .rules
            .iter()
            .any(|rule| rule.candidate == text && rule.resolved.is_some()),
        "{text} must never generate CSS"
    );
    let found: Vec<_> = result
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.candidate.as_deref() == Some(text))
        .map(|diagnostic| (diagnostic.code, diagnostic.severity))
        .collect();
    assert!(found.len() <= 1, "{text}: {found:?}");
    found.first().copied()
}

fn is_ordinary(result: &CompileResult, text: &str) -> bool {
    result
        .ordinary_classes
        .iter()
        .any(|ordinary| ordinary.text == text)
}

#[test]
fn bem_and_snake_case_names_are_ordinary_at_every_source_position() {
    for text in [
        "card__title",
        "card_title",
        "block__el--mod",
        "grid__cell",
        "flex__item--wide",
        "tokenpanel-color-picker__convert",
        "hover:card__title",
    ] {
        for kind in [SourcePositionKind::Class, SourcePositionKind::Literal] {
            let result = compile_at(text, source(kind), config());
            assert_eq!(outcome(&result, text), None, "{text} {kind:?}");
            assert!(is_ordinary(&result, text), "{text} {kind:?}");
        }
        let explanation = explain(text, &config());
        assert_eq!(explanation.outcome, ExplanationOutcome::Ordinary, "{text}");
    }
}

#[test]
fn underscore_after_a_utility_root_stays_a_syntax_error() {
    for text in ["p_thing", "p_4", "grid_cell", "text-link_x", "ring_x"] {
        let class = compile_at(text, source(SourcePositionKind::Class), config());
        assert_eq!(
            outcome(&class, text),
            Some((DiagnosticCode::Zw001, Severity::Error)),
            "{text}"
        );
        let message = &class
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.candidate.as_deref() == Some(text))
            .unwrap()
            .message;
        assert!(message.contains("wind.authoredClasses"), "{message}");
        let literal = compile_at(text, source(SourcePositionKind::Literal), config());
        assert_eq!(
            outcome(&literal, text),
            Some((DiagnosticCode::Zw001, Severity::AuditInfo)),
            "{text}"
        );
    }
}

#[test]
fn explicit_origins_still_fail_for_unknown_and_underscore_names() {
    for (text, code) in [
        ("card__title", DiagnosticCode::Zw008),
        ("p_thing", DiagnosticCode::Zw001),
    ] {
        let manifest = compile_at(text, manifest(), config());
        assert_eq!(outcome(&manifest, text), Some((code, Severity::Error)));
        let safelist = safelisted(text, config());
        assert_eq!(outcome(&safelist, text), Some((code, Severity::Error)));
    }
}

#[test]
fn broken_brackets_and_recognized_roots_keep_their_shipped_diagnostics() {
    let broken = compile_at("p-[", source(SourcePositionKind::Class), config());
    assert!(matches!(
        outcome(&broken, "p-["),
        Some((DiagnosticCode::Zw001, Severity::Error))
    ));
    // #3389/#3460: a recognized root stays strict at a class position.
    let link = compile_at("text-link", source(SourcePositionKind::Class), config());
    assert_eq!(
        outcome(&link, "text-link"),
        Some((DiagnosticCode::Zw006, Severity::Error))
    );
    let message = &link.diagnostics[0].message;
    assert!(message.contains("wind.authoredClasses: { \"text-link\": true }"));
}

#[test]
fn exact_authored_suppression_wins_before_parsing() {
    for text in [
        "p_thing",
        "card__x-[1px]",
        "line-clamp-2",
        "text-link",
        "bg-linear-to-r",
        "from-zd-black/70",
        "from-[60%]",
        "-from-zd-black",
        "p-[",
    ] {
        let mut config = config();
        config.authored_classes.insert(text.to_owned(), true);
        for origin in [
            source(SourcePositionKind::Class),
            source(SourcePositionKind::Literal),
            manifest(),
        ] {
            let result = compile_at(text, origin, config.clone());
            assert_eq!(outcome(&result, text), None, "{text}");
            assert!(result
                .authored_classes
                .iter()
                .any(|authored| authored.text == text));
        }
        assert_eq!(
            explain(text, &config).outcome,
            ExplanationOutcome::Ordinary,
            "{text}"
        );
    }
}

const FOREIGN: &[&str] = &[
    "bg-gradient-to-b",
    "bg-gradient-to-l",
    "float-left",
    "order-[2]",
    "fill-[red]",
    "stroke-2",
    "backdrop-blur",
    "clear-start",
    "break-before-page",
    "basis-[20px]",
    "stroke-[2px]",
    "backdrop-blur-sm",
    "break-after-avoid",
    "content-[\"\"]",
    "before:content-none",
    "break-inside-avoid",
    "clear-both",
    "text-shadow-md",
];

#[test]
fn foreign_names_warn_by_default_and_error_under_strict_at_class_positions() {
    let mut strict = config();
    strict.strict = true;
    for text in FOREIGN {
        let default = compile_at(text, source(SourcePositionKind::Class), config());
        assert_eq!(
            outcome(&default, text),
            Some((DiagnosticCode::Zw014, Severity::Warning)),
            "{text}"
        );
        assert!(!default.has_errors(), "{text}");
        let message = &default.diagnostics[0].message;
        assert!(
            message.contains(&format!(
                "unsupported foreign utility (migration vocabulary v{MIGRATION_VOCABULARY_VERSION})"
            )) && message.contains("no CSS is generated")
                && message.contains("wind.authoredClasses"),
            "{message}"
        );
        assert!(!is_ordinary(&default, text), "{text}");

        let strict_class = compile_at(text, source(SourcePositionKind::Class), strict.clone());
        assert_eq!(
            outcome(&strict_class, text),
            Some((DiagnosticCode::Zw014, Severity::Error)),
            "{text}"
        );

        let explanation = explain(text, &config());
        assert_eq!(
            explanation.outcome,
            ExplanationOutcome::ForeignUtility,
            "{text}"
        );
    }
}

#[test]
fn align_content_emits_exact_properties_but_pseudo_content_still_has_migration_guidance() {
    for (text, value) in [
        ("content-normal", "normal"),
        ("content-center", "center"),
        ("content-start", "flex-start"),
        ("content-end", "flex-end"),
        ("content-center-safe", "safe center"),
        ("content-end-safe", "safe flex-end"),
        ("content-between", "space-between"),
        ("content-around", "space-around"),
        ("content-evenly", "space-evenly"),
        ("content-baseline", "baseline"),
        ("content-stretch", "stretch"),
        ("hover:content-center", "center"),
    ] {
        let result = compile_at(text, source(SourcePositionKind::Class), config());
        assert!(result.diagnostics.is_empty(), "{text}");
        assert_eq!(result.rules.len(), 2);
        let rule = result
            .rules
            .iter()
            .find(|rule| rule.candidate == text)
            .unwrap();
        assert_eq!(rule.origins, [source(SourcePositionKind::Class)]);
        assert!(result.rules.iter().any(|rule| rule.candidate == "p-2"));
        let explanation = explain(text, &config());
        assert_eq!(
            explanation.outcome,
            ExplanationOutcome::ResolvedUtility,
            "{text}"
        );
        assert!(explanation.entry_identifier.is_some());
        assert_eq!(explanation.declarations.len(), 1);
        assert_eq!(explanation.declarations[0].property, "align-content");
        assert_eq!(explanation.declarations[0].value, value);
    }

    for text in ["content-none", "before:content-[\"\"]"] {
        let explanation = explain(text, &config());
        assert_eq!(
            explanation.outcome,
            ExplanationOutcome::ForeignUtility,
            "{text}"
        );
        let message = &explanation.diagnostics[0].message;
        assert!(
            message.contains("content declaration on a ::before or ::after rule"),
            "{message}"
        );
        assert!(!message.contains("align-content"), "{message}");
    }
}

#[test]
fn content_migration_preserves_origin_strictness_and_authored_reservations() {
    let mut strict = config();
    strict.strict = true;
    for text in [
        "content-center",
        "hover:content-center",
        "content-center-safe",
    ] {
        for result in [
            compile_at(text, source(SourcePositionKind::Class), strict.clone()),
            compile_at(text, source(SourcePositionKind::Literal), strict.clone()),
            compile_at(text, manifest(), config()),
            safelisted(text, config()),
        ] {
            assert!(result.diagnostics.is_empty(), "{text}");
            assert!(
                result.rules.iter().any(|rule| rule.candidate == text),
                "{text}"
            );
        }
    }
    for text in [
        "content-none",
        "hover:content-none",
        "before:content-[init]",
    ] {
        let class = compile_at(text, source(SourcePositionKind::Class), config());
        assert_eq!(
            outcome(&class, text),
            Some((DiagnosticCode::Zw014, Severity::Warning))
        );
        assert_eq!(
            class.diagnostics[0].origin.as_deref(),
            Some(&source(SourcePositionKind::Class))
        );
        assert_eq!(
            outcome(
                &compile_at(text, source(SourcePositionKind::Class), strict.clone()),
                text
            ),
            Some((DiagnosticCode::Zw014, Severity::Error)),
            "{text}"
        );
        assert_eq!(
            outcome(
                &compile_at(text, source(SourcePositionKind::Literal), strict.clone()),
                text
            ),
            Some((DiagnosticCode::Zw014, Severity::AuditInfo)),
            "{text}"
        );
        assert_eq!(
            outcome(&compile_at(text, manifest(), config()), text),
            Some((DiagnosticCode::Zw014, Severity::Error)),
            "{text}"
        );
        assert_eq!(
            outcome(&safelisted(text, config()), text),
            Some((DiagnosticCode::Zw014, Severity::Error)),
            "{text}"
        );
    }
    for text in [
        "content-center",
        "hover:content-center",
        "content-center-safe",
        "content-none",
        "hover:content-none",
        "before:content-[init]",
    ] {
        let mut reserved = strict.clone();
        reserved.authored_classes.insert(text.to_owned(), true);
        let result = compile_at(text, source(SourcePositionKind::Class), reserved.clone());
        assert_eq!(outcome(&result, text), None, "{text}");
        assert_eq!(
            outcome(&compile_at(text, manifest(), reserved.clone()), text),
            None,
            "{text}"
        );
        assert_eq!(
            explain(text, &reserved).outcome,
            ExplanationOutcome::Ordinary,
            "{text}"
        );
    }

    for text in ["content-area", "contents-list", "content-centering"] {
        let result = compile_at(text, source(SourcePositionKind::Class), strict.clone());
        assert_eq!(outcome(&result, text), None, "{text}");
        assert!(is_ordinary(&result, text), "{text}");
    }
    for (text, property) in [
        ("items-center", "align-items"),
        ("justify-center", "justify-content"),
        ("place-content-center", "place-content"),
    ] {
        let explanation = explain(text, &config());
        assert_eq!(
            explanation.outcome,
            ExplanationOutcome::ResolvedUtility,
            "{text}"
        );
        assert_eq!(explanation.declarations[0].property, property, "{text}");
    }
}

#[test]
fn extra_arbitrary_suffix_never_emits_shorter_root_css() {
    for text in [
        "border-zzz-[3px]",
        "ml-zzz-[3px]",
        "p-s-[3px]",
        "text-zzz-[red]",
        "bg-foo-[red]",
    ] {
        let result = compile_at(text, source(SourcePositionKind::Class), config());
        assert_eq!(
            outcome(&result, text),
            Some((DiagnosticCode::Zw005, Severity::Error)),
            "{text}"
        );
        let explanation = explain(text, &config());
        assert_eq!(explanation.outcome, ExplanationOutcome::Invalid, "{text}");
        assert!(explanation.declarations.is_empty(), "{text}");
        assert!(explanation.entry_identifier.is_none(), "{text}");
    }

    for text in [
        "border-[3px]",
        "ml-[3px]",
        "p-[3px]",
        "text-[red]",
        "bg-[red]",
    ] {
        assert_eq!(
            explain(text, &config()).outcome,
            ExplanationOutcome::ResolvedUtility,
            "{text}"
        );
    }
}

#[test]
fn logical_names_and_transform_origins_emit_native_css_with_provenance() {
    let mut cfg = config();
    cfg.tokens.spacing.insert("hsp-md".into(), "1rem".into());
    cfg.tokens.spacing.insert("hsp-xl".into(), "2rem".into());
    cfg.tokens.colors.insert("accent".into(), "#f00".into());
    for (text, property) in [
        ("ms-auto", "margin-inline-start"),
        ("-me-hsp-md", "margin-inline-end"),
        ("ms-[3px]", "margin-inline-start"),
        ("pe-hsp-xl", "padding-inline-end"),
        ("ps-[3px]", "padding-inline-start"),
        ("start-0", "inset-inline-start"),
        ("end-[3px]", "inset-inline-end"),
        ("border-s", "border-inline-start-width"),
        ("border-e", "border-inline-end-width"),
        ("border-s-2", "border-inline-start-width"),
        ("border-e-accent", "border-inline-end-color"),
        ("border-s-[3px]", "border-inline-start-width"),
        ("border-e-[red]", "border-inline-end-color"),
        ("origin-left", "transform-origin"),
        ("origin-[25%_75%]", "transform-origin"),
    ] {
        for strict in [false, true] {
            cfg.strict = strict;
            for origin in [
                source(SourcePositionKind::Class),
                manifest(),
                source(SourcePositionKind::Literal),
            ] {
                let result = compile_at(text, origin.clone(), cfg.clone());
                assert!(
                    result.diagnostics.is_empty(),
                    "{text}: {:?}",
                    result.diagnostics
                );
                assert!(
                    result.rules.iter().any(|rule| rule.candidate == text
                        && rule.resolved.is_some()
                        && rule.origins.as_slice() == std::slice::from_ref(&origin)),
                    "{text}"
                );
                assert!(
                    result.stylesheet.contains(property),
                    "{text}: {}",
                    result.stylesheet
                );
                assert!(result.rules.iter().any(|rule| rule.candidate == "p-2"));
            }
            let json = serde_json::to_value(explain(text, &cfg)).unwrap();
            assert_eq!(json["outcome"], "resolved_utility", "{text}");
            assert!(
                json["declarations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|decl| decl["property"] == property),
                "{text}: {json}"
            );
        }
    }
}

#[test]
fn retained_foreign_names_report_zw014_with_origin_and_json_diagnostics() {
    let mut strict = config();
    strict.strict = true;
    for text in [
        "float-start",
        "float-end",
        "clear-left",
        "clear-right",
        "break-before-page",
        "break-after-avoid",
        "break-inside-avoid",
        "stroke-2",
        "stroke-[red]",
        "fill-[red]",
        "basis-[3px]",
        "order-[2]",
        "content-none",
    ] {
        let default = compile_at(text, source(SourcePositionKind::Class), config());
        assert_eq!(
            outcome(&default, text),
            Some((DiagnosticCode::Zw014, Severity::Warning)),
            "{text}"
        );
        let strict_result = compile_at(text, source(SourcePositionKind::Class), strict.clone());
        assert_eq!(
            outcome(&strict_result, text),
            Some((DiagnosticCode::Zw014, Severity::Error)),
            "{text}"
        );
        assert_eq!(
            outcome(&compile_at(text, manifest(), config()), text),
            Some((DiagnosticCode::Zw014, Severity::Error)),
            "{text}"
        );
        assert_eq!(
            outcome(
                &compile_at(text, source(SourcePositionKind::Literal), strict.clone()),
                text
            ),
            Some((DiagnosticCode::Zw014, Severity::AuditInfo)),
            "{text}"
        );

        let explanation = explain(text, &config());
        assert_eq!(
            explanation.outcome,
            ExplanationOutcome::ForeignUtility,
            "{text}"
        );
        assert!(explanation.declarations.is_empty(), "{text}");
        let json = serde_json::to_value(&explanation).unwrap();
        assert_eq!(json["outcome"], "foreign_utility", "{text}");
        assert_eq!(json["diagnostics"][0]["code"], "ZW014", "{text}");
        assert_eq!(json["diagnostics"][0]["candidate"], text, "{text}");
    }
}

#[test]
fn configured_tokens_and_authored_classes_keep_their_existing_meaning() {
    let mut config = config();
    config
        .tokens
        .colors
        .insert("s-accent".to_owned(), "#f00".to_owned());
    let token = explain("border-s-accent", &config);
    assert_eq!(token.outcome, ExplanationOutcome::ResolvedUtility);
    assert_eq!(token.entry_identifier.as_deref(), Some("v1.border.color"));

    config
        .authored_classes
        .insert("border-s-[3px]".to_owned(), true);
    config.authored_classes.insert("ms-card".to_owned(), true);
    for text in ["border-s-[3px]", "ms-card"] {
        assert_eq!(
            outcome(
                &compile_at(text, source(SourcePositionKind::Class), config.clone()),
                text
            ),
            None,
            "{text}"
        );
        assert_eq!(
            explain(text, &config).outcome,
            ExplanationOutcome::Ordinary,
            "{text}"
        );
    }
}

#[test]
fn low_confidence_literals_never_become_strict() {
    let mut strict = config();
    strict.strict = true;
    for text in FOREIGN {
        for config in [config(), strict.clone()] {
            let literal = compile_at(text, source(SourcePositionKind::Literal), config);
            assert_eq!(
                outcome(&literal, text),
                Some((DiagnosticCode::Zw014, Severity::AuditInfo)),
                "{text}"
            );
            assert!(!literal.has_errors());
        }
    }
}

#[test]
fn foreign_names_fail_from_manifests_and_safelists_regardless_of_strict() {
    for &text in FOREIGN {
        let manifest = compile_at(text, manifest(), config());
        assert_eq!(
            outcome(&manifest, text),
            Some((DiagnosticCode::Zw014, Severity::Error))
        );
        let safelist = safelisted(text, config());
        assert_eq!(
            outcome(&safelist, text),
            Some((DiagnosticCode::Zw014, Severity::Error))
        );
    }
}

#[test]
fn plausible_authored_names_near_foreign_roots_stay_ordinary_under_strict() {
    let mut strict = config();
    strict.strict = true;
    for text in [
        "table-wrapper",
        "order-summary",
        "content-area",
        "container-inner",
    ] {
        let result = compile_at(text, source(SourcePositionKind::Class), strict.clone());
        assert_eq!(outcome(&result, text), None, "{text}");
        assert!(is_ordinary(&result, text), "{text}");
    }
}

#[test]
fn bounded_release_families_report_zw014_at_source_and_json_positions() {
    let mut strict = config();
    strict.strict = true;
    for text in [
        "bg-gradient-to-b",
        "float-left",
        "clear-start",
        "float-right",
        "clear-both",
        "break-inside-avoid",
        "break-before-page",
        "break-after-avoid",
        "break-inside-avoid-column",
        "float-end",
        "blur-sm",
        "drop-shadow",
        "backdrop-blur-sm",
        "text-shadow-none",
        "text-shadow-md",
    ] {
        assert_eq!(
            outcome(
                &compile_at(text, source(SourcePositionKind::Class), config()),
                text
            ),
            Some((DiagnosticCode::Zw014, Severity::Warning)),
            "{text}"
        );
        assert_eq!(
            outcome(
                &compile_at(text, source(SourcePositionKind::Class), strict.clone()),
                text
            ),
            Some((DiagnosticCode::Zw014, Severity::Error)),
            "{text}"
        );
        let explanation = explain(text, &config());
        assert_eq!(
            explanation.outcome,
            ExplanationOutcome::ForeignUtility,
            "{text}"
        );
        let json = serde_json::to_value(&explanation).unwrap();
        assert_eq!(json["diagnostics"][0]["code"], "ZW014", "{text}");
        assert_eq!(json["diagnostics"][0]["candidate"], text, "{text}");
        if text.starts_with("bg-gradient") {
            let alternative = "background-image: linear-gradient(...) declaration";
            assert!(
                explanation.diagnostics[0].message.contains(alternative),
                "{}",
                explanation.diagnostics[0].message
            );
        }
    }
    assert_eq!(
        outcome(
            &compile_at("clear-start", manifest(), config()),
            "clear-start"
        ),
        Some((DiagnosticCode::Zw014, Severity::Error))
    );
    assert_eq!(
        outcome(
            &compile_at(
                "text-shadow-none",
                source(SourcePositionKind::Literal),
                strict
            ),
            "text-shadow-none"
        ),
        Some((DiagnosticCode::Zw014, Severity::AuditInfo))
    );
}

#[test]
fn adopted_effects_and_containers_resolve_across_origins() {
    for text in [
        "bg-linear-to-r",
        "bg-linear-to-br",
        "bg-linear-45",
        "-bg-linear-45",
        "bg-linear-[135deg]",
        "bg-radial",
        "bg-radial-[at_25%_25%]",
        "bg-conic",
        "bg-conic-45",
        "-bg-conic-45",
        "bg-conic-[from_90deg]",
        "from-zd-white",
        "via-zd-black",
        "to-zd-black",
        "to-transparent",
        "from-zd-black/70",
        "from-[#8B1E1E]",
        "to-[#3A0000]",
        "from-[60%]",
        "from-[15%]",
        "brightness-0",
        "contrast-125",
        "saturate-150",
        "-hue-rotate-90",
        "grayscale",
        "invert-0",
        "sepia",
        "filter-none",
        "filter-[blur(2px)]",
        "backdrop-filter-none",
        "backdrop-filter-[blur(2px)]",
        "backdrop-brightness-50",
        "backdrop-opacity-70",
        "container",
        "@container",
        "ring-2",
        "animate-none",
        "blur-none",
        "drop-shadow-none",
        "backdrop-blur-none",
    ] {
        for strict in [false, true] {
            let mut cfg = config();
            cfg.strict = strict;
            let explanation = explain(text, &cfg);
            assert_eq!(
                explanation.outcome,
                ExplanationOutcome::ResolvedUtility,
                "{text}: {:?}",
                explanation.diagnostics
            );
            assert!(!explanation.declarations.is_empty(), "{text}");
            let json = serde_json::to_value(&explanation).unwrap();
            assert_eq!(json["outcome"], "resolved_utility", "{text}");
            for result in [
                compile_at(text, source(SourcePositionKind::Class), cfg.clone()),
                compile_at(text, source(SourcePositionKind::Literal), cfg.clone()),
                compile_at(text, manifest(), cfg.clone()),
                safelisted(text, cfg.clone()),
            ] {
                assert!(
                    result.diagnostics.is_empty(),
                    "{text}: {:?}",
                    result.diagnostics
                );
                assert!(result.rules.iter().any(|r| r.candidate == "p-2"));
                let rule = result.rules.iter().find(|r| r.candidate == text).unwrap();
                assert_eq!(rule.origins.len(), 1);
                assert!(rule.resolved.is_some());
                assert!(!is_ordinary(&result, text));
            }
        }
    }
}

#[test]
fn filter_values_preserve_url_rejection() {
    for text in ["filter-[url(#fx)]", "backdrop-filter-[url(#fx)]"] {
        let result = compile_at(text, source(SourcePositionKind::Class), config());
        assert_eq!(
            outcome(&result, text),
            Some((DiagnosticCode::Zw005, Severity::Error))
        );
        assert_eq!(
            result
                .rules
                .iter()
                .map(|rule| rule.candidate.as_str())
                .collect::<Vec<_>>(),
            ["p-2"],
            "only the valid peer may emit CSS beside {text}"
        );
        let explanation = explain(text, &config());
        assert_eq!(explanation.outcome, ExplanationOutcome::Invalid, "{text}");
        assert!(explanation.declarations.is_empty(), "{text}");
        assert_eq!(
            explanation.diagnostics[0].rejection_id.as_deref(),
            Some("R16"),
            "{text}"
        );
    }
}

#[test]
fn authored_neighbors_and_successful_utilities_keep_their_meaning() {
    let mut strict = config();
    strict.strict = true;
    for text in [
        "origin-story",
        "float-label",
        "clear-fix",
        "to-do",
        "from-top",
        "via-route",
    ] {
        let result = compile_at(text, source(SourcePositionKind::Class), strict.clone());
        assert_eq!(outcome(&result, text), None, "{text}");
        assert!(is_ordinary(&result, text), "{text}");
    }
    for text in ["break-all", "break-words", "break-normal", "text-center"] {
        assert_eq!(
            explain(text, &config()).outcome,
            ExplanationOutcome::ResolvedUtility,
            "{text}"
        );
    }
    strict.authored_classes.insert("float-right".into(), true);
    let authored = compile_at("float-right", source(SourcePositionKind::Class), strict);
    assert_eq!(outcome(&authored, "float-right"), None);
    assert_eq!(
        authored
            .authored_classes
            .iter()
            .map(|candidate| candidate.text.as_str())
            .collect::<Vec<_>>(),
        ["float-right"]
    );
    assert!(!is_ordinary(&authored, "float-right"));

    let malformed_gradient_alias = compile_at(
        "bg-gradient-45",
        source(SourcePositionKind::Class),
        config(),
    );
    assert_eq!(
        outcome(&malformed_gradient_alias, "bg-gradient-45"),
        Some((DiagnosticCode::Zw006, Severity::Error))
    );
    assert_eq!(
        explain("bg-gradient-45", &config()).outcome,
        ExplanationOutcome::Invalid
    );

    let mut configured = config();
    configured.tokens.font_sizes.insert(
        "shadow-md".into(),
        zudo_wind::FontSizeToken {
            size: "1rem".into(),
            line_height: None,
        },
    );
    let resolved = explain("text-shadow-md", &configured);
    assert_eq!(resolved.outcome, ExplanationOutcome::ResolvedUtility);
    assert_eq!(resolved.entry_identifier.as_deref(), Some("v1.text.size"));
}

#[test]
fn gradient_and_named_color_are_both_emitted() {
    let mut configured = config();
    configured
        .tokens
        .colors
        .insert("linear-to-r".into(), "#f00".into());
    let resolved = explain("bg-linear-to-r", &configured);
    assert_eq!(resolved.outcome, ExplanationOutcome::ResolvedUtility);
    assert!(resolved
        .declarations
        .iter()
        .any(|d| d.property == "background-color" && d.value == "var(--zw-color-linear-to-r)"));
    assert!(resolved
        .declarations
        .iter()
        .any(|d| d.property == "background-image" && d.value.contains("linear-gradient(")));
    assert_eq!(resolved.diagnostics.len(), 1);
    assert_eq!(resolved.diagnostics[0].code, "ZW017");

    configured
        .tokens
        .shadows
        .insert("shadow-only".into(), "0 1px 2px #000".into());
    assert_eq!(
        explain("from-shadow-only", &configured).outcome,
        ExplanationOutcome::Ordinary
    );
}

#[test]
fn configured_filter_names_take_precedence_over_missing_preset_warnings() {
    let mut strict = config();
    strict.strict = true;
    strict.tokens.blurs.insert("sm".into(), "4px".into());
    strict
        .tokens
        .drop_shadows
        .insert("sm".into(), "0 1px 2px black".into());
    for text in ["blur-sm", "backdrop-blur-sm", "drop-shadow-sm"] {
        let result = compile_at(text, source(SourcePositionKind::Class), strict.clone());
        assert!(
            result.diagnostics.is_empty(),
            "{text}: {:?}",
            result.diagnostics
        );
        assert!(
            result
                .rules
                .iter()
                .any(|rule| rule.candidate == text && rule.resolved.is_some()),
            "{text}"
        );
    }
}

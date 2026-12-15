mod common;

use std::collections::BTreeMap;
use zudo_wind::{compile, explain, ExplanationOutcome, TokenConfig, WindConfig};

fn frames() -> BTreeMap<String, BTreeMap<String, String>> {
    BTreeMap::from([
        (
            "0%, 100%".into(),
            BTreeMap::from([("transform".into(), "rotate(-3deg)".into())]),
        ),
        (
            "50%".into(),
            BTreeMap::from([("transform".into(), "rotate(3deg)".into())]),
        ),
    ])
}

#[test]
fn configured_arbitrary_and_external_names_share_only_used_frames() {
    let mut input = common::input(&[
        "animate-wiggle",
        "hover:animate-wiggle",
        "animate-[pulse_2s_linear]",
        "sm:animate-none",
        "animate-wiggle",
    ]);
    let tokens = &mut input.config.tokens;
    tokens.animations.insert(
        "wiggle".into(),
        "wiggle 1s infinite, pulse 2s, external 1s linear".into(),
    );
    for name in ["wiggle", "pulse", "unused"] {
        tokens.keyframes.insert(name.into(), frames());
    }
    let result = compile(&input);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    let css = &result.stylesheet;
    assert!(
        css.contains("animation: var(--zw-animation-wiggle);"),
        "{css}"
    );
    assert!(css.contains("animation: pulse 2s linear;"));
    assert!(css.contains("animation: none;"));
    for name in ["wiggle", "pulse"] {
        assert_eq!(
            css.matches(&format!("@keyframes {name} ")).count(),
            1,
            "{css}"
        );
    }
    assert!(!css.contains("@keyframes unused"));
    assert!(!css.contains("@keyframes external"));
    assert!(css.contains("transform: rotate(3deg);"));
    input.candidates.reverse();
    assert_eq!(css, &compile(&input).stylesheet);
    input
        .config
        .tokens
        .animations
        .insert("wiggle".into(), "external 1s".into());
    let next = compile(&input).stylesheet;
    assert!(!next.contains("@keyframes wiggle"));
    assert!(next.contains("@keyframes pulse"));
}

#[test]
fn dynamic_animation_preserves_configured_definitions() {
    let mut input = common::input(&["animate-[var(--project-motion)]"]);
    input
        .config
        .tokens
        .keyframes
        .insert("spin".into(), frames());
    let result = compile(&input);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert!(result.stylesheet.contains("@keyframes spin"));
}

#[test]
fn no_implicit_defaults_or_malformed_shorthands() {
    for name in [
        "animate-spin",
        "animate-pulse",
        "animate-bounce",
        "animate-ping",
        "animate-wiggle",
        "animate-[wiggle_-1s]",
        "animate-[wiggle_1s_-3]",
        "animate-[wiggle_1px]",
        "animate-[a_1s]/50",
        "-animate-none",
        "animate-fake-[1s]",
    ] {
        assert_ne!(
            explain(name, &WindConfig::default()).outcome,
            ExplanationOutcome::ResolvedUtility,
            "{name}"
        );
    }
    let css = compile(&common::input(&["animate-none"])).stylesheet;
    assert!(css.contains("animation: none;"));
    assert!(!css.contains("@keyframes"));
}

#[test]
fn animation_reset_does_not_consume_a_token_or_bracket_suffix() {
    let mut input = common::input(&["animate-none-spin", "animate-none-[spin_1s]"]);
    input
        .config
        .tokens
        .animations
        .insert("spin".into(), "spin 1s".into());
    let rejected = compile(&input);
    assert!(rejected.rules.is_empty(), "{}", rejected.stylesheet);
    for name in ["animate-none-spin", "animate-none-[spin_1s]"] {
        assert!(rejected
            .diagnostics
            .iter()
            .any(|d| d.candidate.as_deref() == Some(name)));
    }

    // The full suffix can still name a project animation.
    input.candidates.truncate(1);
    let tokens = &mut input.config.tokens;
    tokens
        .animations
        .insert("none-spin".into(), "spin 2s".into());
    tokens.keyframes.insert("spin".into(), frames());
    let result = compile(&input);
    assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
    assert!(result
        .stylesheet
        .contains("animation: var(--zw-animation-none-spin);"));
    assert!(result.stylesheet.contains("@keyframes spin"));
}

#[test]
fn invalid_keyframes_are_configuration_errors_even_if_unused() {
    for (name, offset, prop, value) in [
        ("1abc", "to", "opacity", "1"),
        ("none", "to", "opacity", "1"),
        ("wiggle", "101%", "opacity", "1"),
        ("wiggle", "0%,", "opacity", "1"),
        ("wiggle", "to{}", "opacity", "1"),
        ("wiggle", "to", "transform;", "none"),
        ("wiggle", "to", "unknown", "anything"),
        ("wiggle", "to", "opacity", "1; color: red"),
        ("wiggle", "to", "opacity", "1px"),
        ("wiggle", "to", "transform", "var(--zw-rotate)"),
        ("wiggle", "to", "background", "url(https://example.org)"),
    ] {
        let mut tokens = TokenConfig::default();
        tokens.keyframes.insert(
            name.into(),
            BTreeMap::from([(offset.into(), BTreeMap::from([(prop.into(), value.into())]))]),
        );
        assert!(tokens.validate().is_err(), "{name} {offset} {prop} {value}");
    }
}

#[test]
fn filters_accept_only_typed_project_values() {
    let mut tokens = TokenConfig::default();
    tokens.blurs.insert("soft".into(), "4px".into());
    tokens
        .drop_shadows
        .insert("soft".into(), "-1px 1px 2px black".into());
    tokens.validate().unwrap();
    for value in [
        "1px 2px 3px 4px",
        "inset 0 0 red",
        "2 4 black",
        "0 0 -1px",
        "red",
        "0 0); color: red;",
    ] {
        let mut invalid = tokens.clone();
        invalid.drop_shadows.insert("soft".into(), value.into());
        assert!(invalid.validate().is_err(), "{value}");
    }
    for value in ["-1px", "10%", "2", "4px 5px"] {
        let mut invalid = tokens.clone();
        invalid.blurs.insert("soft".into(), value.into());
        assert!(invalid.validate().is_err(), "{value}");
    }
}

#[test]
fn explain_and_audit_follow_effective_tokens() {
    use zudo_wind::{audit, AuditInput, AuditOutcome};
    let mut config = WindConfig::default();
    config
        .tokens
        .animations
        .insert("wiggle".into(), "wiggle 1s infinite".into());
    config.tokens.keyframes.insert("wiggle".into(), frames());
    let answer = explain("hover:animate-wiggle", &config);
    assert_eq!(answer.outcome, ExplanationOutcome::ResolvedUtility);
    let token = &answer.token_resolutions[0];
    assert_eq!(token.category, "animations");
    assert_eq!(
        token.configured_value.as_deref(),
        Some("wiggle 1s infinite")
    );
    assert_eq!(token.variable, "--zw-animation-wiggle");
    assert_eq!(
        audit(&AuditInput::default(), &config).outcome,
        AuditOutcome::Complete
    );
    for invalid in [
        "wiggle -1s",
        "wiggle -2",
        "wiggle 0; color:red",
        "var(--zw-animation-test)",
        "wiggle 4px",
    ] {
        config
            .tokens
            .animations
            .insert("wiggle".into(), invalid.into());
        assert_eq!(
            audit(&AuditInput::default(), &config).outcome,
            AuditOutcome::InvalidConfiguration,
            "{invalid}"
        );
    }
}

#[test]
fn same_scope_animation_reset_sorts_by_name() {
    let mut input = common::input(&["animate-wiggle", "animate-none", "animate-bounce"]);
    for name in ["wiggle", "bounce"] {
        input
            .config
            .tokens
            .animations
            .insert(name.into(), format!("{name} 1s"));
    }
    let css = compile(&input).parts.utilities;
    assert!(css.find(".animate-bounce").unwrap() < css.find(".animate-none").unwrap());
    assert!(css.find(".animate-none").unwrap() < css.find(".animate-wiggle").unwrap());
    input.candidates.reverse();
    assert_eq!(css, compile(&input).parts.utilities);
}

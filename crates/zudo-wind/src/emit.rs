use std::collections::BTreeMap;

use lightningcss::{
    properties::{Property, PropertyId},
    stylesheet::{ParserOptions, PrinterOptions},
};

use crate::{
    emit_token_variables, layers, reset_css, RuleMetadata, StylesheetParts, ValidatedWindConfig,
    LAYER_ORDER,
};

pub(crate) fn stylesheet(config: &ValidatedWindConfig, rules: &[RuleMetadata]) -> StylesheetParts {
    let mut parts = StylesheetParts::default();
    let reset = reset_css(config.reset);
    if !reset.is_empty() {
        parts.reset = layers::wrap("@layer zw-reset", reset);
    }
    let variables = emit_token_variables(&config.tokens);
    if !variables.is_empty() {
        let declarations: String = variables
            .iter()
            .map(|variable| {
                format!(
                    "{}: {};\n",
                    variable.name,
                    serialize_token_value(&variable.name, &variable.value)
                )
            })
            .collect();
        parts.tokens = layers::wrap("@layer zw-tokens", &layers::wrap(":root", &declarations));
    }
    append_keyframes(&mut parts.registrations, config, rules);
    let mut registrations = BTreeMap::new();
    for metadata in rules {
        let Some(rule) = &metadata.resolved else {
            continue;
        };
        for registration in &rule.registrations {
            registrations.insert(registration.name, registration);
        }
        // The resolver expands ordered declaration_templates. Preserve all
        // companion/default declarations, including repeated property writes.
        let declarations: String = rule
            .declarations
            .iter()
            .map(|declaration| format!("{}: {};\n", declaration.property, declaration.value))
            .collect();
        let mut block = layers::wrap(
            metadata.selector.as_deref().expect("resolved selector"),
            &declarations,
        );
        if rule.root == "container" {
            crate::catalog::append_widths(&mut block, metadata, config);
        }
        if metadata.conditions.is_empty() {
            parts.utilities.push_str(&block);
        } else {
            parts.utilities.push_str(&layers::wrap(
                &format!("@media {}", metadata.conditions.join(" and ")),
                &block,
            ));
        }
    }
    for registration in registrations.into_values() {
        let mut contents = format!(
            "syntax: \"{}\";\ninherits: {};\n",
            registration.syntax, registration.inherits
        );
        if registration.syntax != "*" || !registration.initial_value.is_empty() {
            contents.push_str(&format!("initial-value: {};\n", registration.initial_value));
        }
        parts.registrations.push_str(&layers::wrap(
            &format!("@property {}", registration.name),
            &contents,
        ));
    }
    if !parts.reset.is_empty() || !parts.tokens.is_empty() || !parts.utilities.is_empty() {
        parts.prelude = LAYER_ORDER.to_owned();
    }
    parts
}

// Serialize the validated custom-property token stream so configuration values
// containing comments or CRLF whitespace still obey the fixed LF printer.
fn serialize_token_value(name: &str, value: &str) -> String {
    Property::parse_string(PropertyId::from(name), value, ParserOptions::default())
        .expect("validated token value")
        .value_to_css_string(PrinterOptions::default())
        .expect("custom property value serialization")
        // Serialized strings escape line breaks; any remaining ones are
        // comment whitespace and can safely occupy the same output line.
        .replace(['\r', '\n', '\u{c}'], " ")
}

/// An unconfigured name refers to an externally authored animation. A dynamic
/// shorthand may reference any project keyframe at runtime, so retain them all.
fn append_keyframes(css: &mut String, config: &ValidatedWindConfig, rules: &[RuleMetadata]) {
    use lightningcss::properties::animation::AnimationName;
    let tokens = &config.tokens.config;
    if tokens.keyframes.is_empty() {
        return;
    }
    let mut referenced = std::collections::BTreeSet::new();
    let mut dynamic = false;
    for metadata in rules {
        let Some(rule) = metadata
            .resolved
            .as_ref()
            .filter(|rule| rule.root == "animate")
        else {
            continue;
        };
        let shorthand = metadata
            .parsed
            .utility
            .named
            .strip_prefix("animate-")
            .and_then(|name| tokens.animations.get(name))
            .unwrap_or(&rule.declarations[0].value);
        let Ok(Property::Animation(items, _)) = Property::parse_string(
            PropertyId::from("animation"),
            shorthand,
            ParserOptions::default(),
        ) else {
            dynamic = true;
            break;
        };
        for item in items {
            referenced.insert(match item.name {
                AnimationName::None => continue,
                AnimationName::Ident(name) => name.0.to_string(),
                AnimationName::String(name) => name.0.to_string(),
            });
        }
    }
    for (name, steps) in &tokens.keyframes {
        if !dynamic && !referenced.contains(name) {
            continue;
        }
        let mut body = String::new();
        for (step, props) in steps {
            let declarations: String = props
                .iter()
                .map(|(property, value)| format!("{property}: {value};\n"))
                .collect();
            body.push_str(&layers::wrap(step, &declarations));
        }
        css.push_str(&layers::wrap(&format!("@keyframes {name}"), &body));
    }
}

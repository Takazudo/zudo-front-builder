//! Bounded migration vocabulary: Tailwind v4 utility names that zudo-wind v1
//! deliberately does not implement. A match is reported, never generated, so
//! a migrating project learns which classes silently lost their CSS.

use crate::{Candidate, TokenCategory, ValidatedTokens};

/// Bump when an entry is added or removed; diagnostics name the version so a
/// report stays interpretable after the vocabulary changes.
pub const MIGRATION_VOCABULARY_VERSION: u32 = 10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ForeignValue {
    /// The root alone, such as `blur`.
    Bare,
    Keyword(&'static str),
    Integer,
    /// A bracketed value, such as `content-[""]`.
    Arbitrary,
    /// A configured token in the named category, e.g. a project shadow in text-shadow.
    Token(TokenCategory),
    /// Any nonempty suffix; only for roots no authored class plausibly shares.
    Any,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ForeignFamily {
    pub root: &'static str,
    values: &'static [ForeignValue],
    /// The authored-CSS replacement the warning recommends.
    pub alternative: &'static str,
}

use ForeignValue::{Any, Arbitrary, Bare, Integer, Keyword, Token};

const LINEAR_GRADIENT: &str = "a background-image: linear-gradient(...) declaration";

const LEGACY_GRADIENT_DIRECTIONS: &[ForeignValue] = &[
    Keyword("to-t"),
    Keyword("to-tr"),
    Keyword("to-r"),
    Keyword("to-br"),
    Keyword("to-b"),
    Keyword("to-bl"),
    Keyword("to-l"),
    Keyword("to-tl"),
    Arbitrary,
];

const FAMILIES: &[ForeignFamily] = &[
    ForeignFamily {
        root: "bg-gradient",
        values: LEGACY_GRADIENT_DIRECTIONS,
        alternative: LINEAR_GRADIENT,
    },
    ForeignFamily {
        root: "float",
        values: &[
            Keyword("left"),
            Keyword("right"),
            Keyword("none"),
            Keyword("start"),
            Keyword("end"),
        ],
        alternative: "a float declaration",
    },
    ForeignFamily {
        root: "clear",
        values: &[
            Keyword("left"),
            Keyword("right"),
            Keyword("both"),
            Keyword("none"),
            Keyword("start"),
            Keyword("end"),
        ],
        alternative: "a clear declaration",
    },
    ForeignFamily {
        root: "break-before",
        values: &[
            Keyword("auto"),
            Keyword("avoid"),
            Keyword("all"),
            Keyword("avoid-page"),
            Keyword("page"),
            Keyword("left"),
            Keyword("right"),
            Keyword("column"),
        ],
        alternative: "a break-before declaration",
    },
    ForeignFamily {
        root: "break-after",
        values: &[
            Keyword("auto"),
            Keyword("avoid"),
            Keyword("all"),
            Keyword("avoid-page"),
            Keyword("page"),
            Keyword("left"),
            Keyword("right"),
            Keyword("column"),
        ],
        alternative: "a break-after declaration",
    },
    ForeignFamily {
        root: "break-inside",
        values: &[
            Keyword("auto"),
            Keyword("avoid"),
            Keyword("avoid-page"),
            Keyword("avoid-column"),
        ],
        alternative: "a break-inside declaration",
    },
    ForeignFamily {
        root: "blur",
        values: &[
            Bare,
            Keyword("xs"),
            Keyword("sm"),
            Keyword("md"),
            Keyword("lg"),
            Keyword("xl"),
            Keyword("2xl"),
            Keyword("3xl"),
        ],
        alternative: "a filter declaration",
    },
    ForeignFamily {
        root: "drop-shadow",
        values: &[
            Bare,
            Keyword("xs"),
            Keyword("sm"),
            Keyword("md"),
            Keyword("lg"),
            Keyword("xl"),
            Keyword("2xl"),
        ],
        alternative: "a filter declaration",
    },
    ForeignFamily {
        root: "text-shadow",
        values: &[
            Bare,
            Keyword("none"),
            Keyword("2xs"),
            Keyword("xs"),
            Keyword("sm"),
            Keyword("md"),
            Keyword("lg"),
            Arbitrary,
            Token(TokenCategory::Shadow),
        ],
        alternative: "a text-shadow declaration",
    },
    ForeignFamily {
        root: "order",
        values: &[Arbitrary],
        alternative: "an order declaration",
    },
    ForeignFamily {
        root: "basis",
        values: &[Any],
        alternative: "a flex-basis declaration",
    },
    ForeignFamily {
        root: "fill",
        values: &[Arbitrary],
        alternative: "a fill declaration",
    },
    ForeignFamily {
        root: "stroke",
        values: &[Integer, Arbitrary],
        alternative: "a stroke or stroke-width declaration",
    },
    ForeignFamily {
        root: "backdrop-blur",
        values: &[
            Bare,
            Keyword("xs"),
            Keyword("sm"),
            Keyword("md"),
            Keyword("lg"),
            Keyword("xl"),
            Keyword("2xl"),
            Keyword("3xl"),
        ],
        alternative: "a backdrop-filter declaration",
    },
    ForeignFamily {
        root: "content",
        values: &[Keyword("none"), Arbitrary],
        alternative: "a content declaration on a ::before or ::after rule",
    },
];

/// The foreign family a parsed candidate's utility names, if any. Variants
/// and slash modifiers do not affect membership (`before:content-none`,
/// `basis-1/2`).
pub fn foreign_family(
    candidate: &Candidate,
    tokens: &ValidatedTokens,
) -> Option<&'static ForeignFamily> {
    let name = candidate.utility.named.as_str();
    FAMILIES.iter().find(|family| {
        if name == family.root {
            return family.values.contains(&Bare);
        }
        let Some(suffix) = name
            .strip_prefix(family.root)
            .and_then(|rest| rest.strip_prefix('-'))
        else {
            return false;
        };
        !suffix.is_empty()
            && family
                .values
                .iter()
                .any(|value| matches_value(*value, suffix, tokens))
    })
}

fn matches_value(value: ForeignValue, suffix: &str, tokens: &ValidatedTokens) -> bool {
    match value {
        Bare => false,
        Keyword(keyword) => suffix == keyword,
        Integer => suffix.bytes().all(|byte| byte.is_ascii_digit()),
        Arbitrary => suffix.starts_with('[') && suffix.ends_with(']') && suffix.len() > 2,
        Token(category) => tokens.contains(category, suffix),
        Any => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_candidate, VariantVocabulary};

    fn family(text: &str) -> Option<&'static str> {
        let vocabulary = VariantVocabulary::new(vec!["lg".to_owned()], false);
        foreign_family(
            &parse_candidate(text, &vocabulary).unwrap(),
            &crate::TokenConfig::default().validate().unwrap(),
        )
        .map(|family| family.root)
    }

    #[test]
    fn listed_migration_names_match_their_family() {
        for (text, root) in [
            ("bg-gradient-to-b", "bg-gradient"),
            ("order-[2]", "order"),
            ("basis-[20px]", "basis"),
            ("fill-[red]", "fill"),
            ("stroke-2", "stroke"),
            ("content-[\"\"]", "content"),
            ("before:content-none", "content"),
            ("float-right", "float"),
            ("lg:float-start", "float"),
            ("clear-both", "clear"),
            ("break-before-page", "break-before"),
            ("break-after-avoid", "break-after"),
            ("break-inside-avoid-column", "break-inside"),
            ("blur-sm", "blur"),
            ("drop-shadow", "drop-shadow"),
            ("backdrop-blur-sm", "backdrop-blur"),
            ("text-shadow-none", "text-shadow"),
            ("text-shadow-md", "text-shadow"),
        ] {
            assert_eq!(family(text), Some(root), "{text}");
        }
    }

    #[test]
    fn adopted_native_names_are_outside_the_migration_vocabulary() {
        for text in [
            "bg-linear-to-r",
            "bg-linear-45",
            "-bg-linear-45",
            "bg-linear-[135deg]",
            "bg-radial",
            "bg-radial-[at_25%_25%]",
            "bg-conic",
            "bg-conic-45",
            "-bg-conic-45",
            "bg-conic-[from_90deg]",
            "container",
            "brightness-0",
            "contrast-125",
            "saturate-150",
            "-hue-rotate-90",
            "hue-rotate-[30deg]",
            "grayscale",
            "invert-0",
            "sepia",
            "filter-none",
            "filter-[blur(2px)]",
            "backdrop-filter-none",
            "backdrop-filter-[blur(2px)]",
            "backdrop-brightness-50",
            "backdrop-grayscale",
            "backdrop-opacity-70",
            "from-zd-black",
            "via-zd-black",
            "to-zd-black",
            "from-zd-black/70",
            "to-transparent",
            "via-current",
            "from-[#8B1E1E]",
            "to-[60%]",
            "blur-none",
            "blur-[2px]",
            "drop-shadow-none",
            "drop-shadow-[0_1px_2px_black]",
            "backdrop-blur-[4px]",
            "backdrop-blur-none",
            "ring-2",
            "animate-none",
            "@container",
            "ms-auto",
            "-me-[3px]",
            "ps-hsp-md",
            "pe-[3px]",
            "start-0",
            "end-[3px]",
            "border-s",
            "border-s-2",
            "border-s-[3px]",
            "border-e-accent",
            "border-e-[red]",
            "origin-left",
            "origin-[25%_75%]",
            "table-auto",
            "table-fixed",
            "line-clamp-2",
            "will-change-transform",
            "content-normal",
            "content-center",
            "content-start",
            "content-end",
            "content-center-safe",
            "content-end-safe",
            "content-between",
            "content-around",
            "content-evenly",
            "content-baseline",
            "content-stretch",
            "isolate",
            "isolation-auto",
            "break-keep",
        ] {
            assert_eq!(family(text), None, "{text}");
        }
    }

    #[test]
    fn plausible_authored_names_stay_outside_the_vocabulary() {
        for text in [
            "table-wrapper",
            "order-summary",
            "content-area",
            "content-centering",
            "content-centerish",
            "container-inner",
            "fill-panel",
            "appearance-card",
            "contents-list",
            "ms",
            "me",
            "ps",
            "pe",
            "start",
            "end",
            "border-started",
            "origin-story",
            "float-label",
            "clear-fix",
            "to-do",
            "from-top",
            "brightness-panel",
            "hue-rotate-wheel",
            "backdrop-card",
            "text-shadow-title",
        ] {
            assert_eq!(family(text), None, "{text}");
        }
    }

    #[test]
    fn token_values_are_exact_and_category_scoped() {
        let mut config = crate::TokenConfig::default();
        config.colors.insert("zd-black".into(), "#000".into());
        config
            .shadows
            .insert("editorial".into(), "0 1px 2px #000".into());
        let tokens = config.validate().unwrap();
        let vocabulary = VariantVocabulary::new(Vec::<String>::new(), false);
        let parsed = parse_candidate("text-shadow-editorial", &vocabulary).unwrap();
        assert_eq!(
            foreign_family(&parsed, &tokens).map(|family| family.root),
            Some("text-shadow")
        );
        let parsed = parse_candidate("text-shadow-zd-black", &vocabulary).unwrap();
        assert!(foreign_family(&parsed, &tokens).is_none());
        assert!(matches_value(
            Token(TokenCategory::Color),
            "zd-black",
            &tokens
        ));
        assert!(!matches_value(
            Token(TokenCategory::Color),
            "black",
            &tokens
        ));
    }

    #[test]
    fn gradient_stops_are_never_migration_warnings() {
        let mut config = crate::TokenConfig::default();
        config.colors.insert("zd-black".into(), "#000".into());
        config
            .shadows
            .insert("shadow-only".into(), "0 1px 2px #000".into());
        let tokens = config.validate().unwrap();
        let vocabulary = VariantVocabulary::default();

        for text in [
            "from-zd-black",
            "via-zd-black/70",
            "to-zd-black",
            "from-missing-color",
            "from-shadow-only",
            "bg-gradient-45",
            "to-do",
            "from-top",
            "via-route",
        ] {
            let candidate = parse_candidate(text, &vocabulary).unwrap();
            assert_eq!(foreign_family(&candidate, &tokens), None, "{text}");
        }
    }
}

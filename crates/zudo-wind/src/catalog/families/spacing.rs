use super::*;

pub(super) fn add(entries: &mut Vec<CatalogEntry>) {
    for (group, group_rank, prefix, negative) in
        [("padding", 9, "p", false), ("margin", 10, "m", true)]
    {
        for (suffix, properties, rank) in [
            ("", vec!["top", "right", "bottom", "left"], 0),
            ("x", vec!["left", "right"], 1),
            ("y", vec!["top", "bottom"], 1),
            ("s", vec!["inline-start"], 2),
            ("e", vec!["inline-end"], 2),
            ("bs", vec!["block-start"], 2),
            ("be", vec!["block-end"], 2),
            ("t", vec!["top"], 2),
            ("r", vec!["right"], 2),
            ("b", vec!["bottom"], 2),
            ("l", vec!["left"], 2),
        ] {
            let root = format!("{prefix}{suffix}");
            let properties: Vec<&'static str> = properties
                .into_iter()
                .map(|side| match (prefix, side) {
                    ("p", "top") => "padding-top",
                    ("p", "right") => "padding-right",
                    ("p", "bottom") => "padding-bottom",
                    ("p", "left") => "padding-left",
                    ("m", "top") => "margin-top",
                    ("m", "right") => "margin-right",
                    ("m", "bottom") => "margin-bottom",
                    ("m", "left") => "margin-left",
                    ("p", "inline-start") => "padding-inline-start",
                    ("p", "inline-end") => "padding-inline-end",
                    ("p", "block-start") => "padding-block-start",
                    ("p", "block-end") => "padding-block-end",
                    ("m", "inline-start") => "margin-inline-start",
                    ("m", "inline-end") => "margin-inline-end",
                    ("m", "block-start") => "margin-block-start",
                    ("m", "block-end") => "margin-block-end",
                    _ => unreachable!("spacing sides are listed above"),
                })
                .collect();
            let mut keywords = vec![("0", "0"), ("px", "1px")];
            if negative {
                keywords.push(("auto", "auto"));
            }
            entries.push(entry(
                &root,
                group,
                group_rank,
                rank,
                &properties,
                SPACING,
                &keywords,
                &[TokenCategory::Spacing],
                Some(properties[0]),
                false,
                negative,
                OWN,
                Some("0"),
                "0",
            ));
        }
    }
    // The new scroll axes are logical, unlike Wind's established mx/my and px/py.
    for (root, property, rank) in [
        ("scroll-p", "scroll-padding", 0),
        ("scroll-px", "scroll-padding-inline", 1),
        ("scroll-py", "scroll-padding-block", 1),
        ("scroll-ps", "scroll-padding-inline-start", 2),
        ("scroll-pe", "scroll-padding-inline-end", 2),
        ("scroll-pbs", "scroll-padding-block-start", 2),
        ("scroll-pbe", "scroll-padding-block-end", 2),
        ("scroll-pt", "scroll-padding-top", 2),
        ("scroll-pr", "scroll-padding-right", 2),
        ("scroll-pb", "scroll-padding-bottom", 2),
        ("scroll-pl", "scroll-padding-left", 2),
    ] {
        entries.push(entry(
            root,
            "scroll-padding",
            53,
            rank,
            &[property],
            SPACING,
            &[("0", "0"), ("px", "1px")],
            &[TokenCategory::Spacing],
            Some(property),
            false,
            false,
            OWN,
            Some("px"),
            "1px",
        ));
    }
    for (root, property) in [("space-x", "margin-left"), ("space-y", "margin-top")] {
        entries.push(entry(
            root,
            "child-space",
            12,
            0,
            &[property],
            SPACING,
            &[("0", "0"), ("px", "1px")],
            &[TokenCategory::Spacing],
            Some(property),
            false,
            true,
            CHILD,
            Some("0"),
            "0",
        ));
    }
}

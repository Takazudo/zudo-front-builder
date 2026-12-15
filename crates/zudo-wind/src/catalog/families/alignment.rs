use super::*;

pub(super) fn add(entries: &mut Vec<CatalogEntry>) {
    for (root, property) in [
        ("items", "align-items"),
        ("self", "align-self"),
        ("justify", "justify-content"),
        ("place-items", "place-items"),
        ("justify-items", "justify-items"),
        ("justify-self", "justify-self"),
        ("place-content", "place-content"),
        ("place-self", "place-self"),
    ] {
        let mut keywords = match root {
            // Keep the original alignment utility spellings and outputs stable.
            "items" | "self" => vec![
                ("start", "flex-start"),
                ("end", "flex-end"),
                ("center", "center"),
                ("baseline", "baseline"),
                ("stretch", "stretch"),
            ],
            "justify" => vec![
                ("start", "flex-start"),
                ("end", "flex-end"),
                ("center", "center"),
                ("between", "space-between"),
                ("around", "space-around"),
                ("evenly", "space-evenly"),
            ],
            "place-items" => vec![
                ("start", "start"),
                ("end", "end"),
                ("center", "center"),
                ("stretch", "stretch"),
            ],
            "justify-items" | "justify-self" | "place-self" => vec![
                ("start", "start"),
                ("end", "end"),
                ("center", "center"),
                ("stretch", "stretch"),
                ("baseline", "baseline"),
            ],
            "place-content" => vec![
                ("start", "start"),
                ("end", "end"),
                ("center", "center"),
                ("stretch", "stretch"),
                ("between", "space-between"),
                ("around", "space-around"),
                ("evenly", "space-evenly"),
            ],
            _ => unreachable!("alignment roots are listed explicitly above"),
        };

        match root {
            "self" => keywords.extend([
                ("auto", "auto"),
                ("baseline-last", "last baseline"),
                ("center-safe", "safe center"),
                ("end-safe", "safe flex-end"),
            ]),
            "place-self" => keywords.push(("auto", "auto")),
            "place-items" | "place-content" => keywords.extend([
                ("baseline", "baseline"),
                ("center-safe", "safe center"),
                ("end-safe", "safe end"),
            ]),
            _ => {}
        }
        entries.push(entry(
            root,
            "alignment",
            7,
            u16::from(!root.starts_with("place-")),
            &[property],
            &[ValueKind::Keyword],
            &keywords,
            &[],
            None,
            false,
            false,
            OWN,
            Some("center"),
            "center",
        ));
    }

    // Exact roots leave authored names such as content-area unclaimed.
    for (root, value) in [
        ("content-normal", "normal"),
        ("content-start", "flex-start"),
        ("content-end", "flex-end"),
        ("content-center", "center"),
        ("content-between", "space-between"),
        ("content-around", "space-around"),
        ("content-evenly", "space-evenly"),
        ("content-stretch", "stretch"),
        ("content-baseline", "baseline"),
        ("content-center-safe", "safe center"),
        ("content-end-safe", "safe flex-end"),
    ] {
        entries.push(entry(
            root,
            "alignment",
            7,
            1,
            &["align-content"],
            STATIC,
            &[],
            &[],
            None,
            false,
            false,
            OWN,
            None,
            value,
        ));
    }
}

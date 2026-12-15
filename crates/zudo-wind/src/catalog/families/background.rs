use super::*;

pub(super) fn add(entries: &mut Vec<CatalogEntry>) {
    type Keywords = &'static [(&'static str, &'static str)];
    let groups: &[(u16, &str, Keywords)] = &[
        (1, "background-image", &[("none", "none")]),
        (
            2,
            "background-size",
            &[("auto", "auto"), ("contain", "contain"), ("cover", "cover")],
        ),
        (
            4,
            "background-attachment",
            &[("fixed", "fixed"), ("local", "local"), ("scroll", "scroll")],
        ),
        (
            5,
            "background-clip",
            &[
                ("clip-border", "border-box"),
                ("clip-content", "content-box"),
                ("clip-padding", "padding-box"),
                ("clip-text", "text"),
            ],
        ),
        (
            6,
            "background-position",
            &[
                ("bottom", "bottom"),
                ("bottom-left", "left bottom"),
                ("bottom-right", "right bottom"),
                ("center", "center"),
                ("left", "left"),
            ],
        ),
        // Tailwind sorts bg-position-[…] between bg-left and bg-right.
        (
            8,
            "background-position",
            &[
                ("right", "right"),
                ("top", "top"),
                ("top-left", "left top"),
                ("top-right", "right top"),
            ],
        ),
        (
            9,
            "background-repeat",
            &[
                ("no-repeat", "no-repeat"),
                ("repeat", "repeat"),
                ("repeat-round", "round"),
                ("repeat-space", "space"),
                ("repeat-x", "repeat-x"),
                ("repeat-y", "repeat-y"),
            ],
        ),
        (
            10,
            "background-origin",
            &[
                ("origin-border", "border-box"),
                ("origin-content", "content-box"),
                ("origin-padding", "padding-box"),
            ],
        ),
    ];
    for &(rank, property, keywords) in groups {
        let mut group = entry(
            "bg",
            "background",
            23,
            rank,
            &[property],
            &[ValueKind::Keyword],
            keywords,
            &[],
            None,
            false,
            false,
            OWN,
            Some(keywords[0].0),
            keywords[0].1,
        );
        if rank == 8 {
            set_id(&mut group, "v1.background-position.after-arbitrary");
        } else {
            set_id(&mut group, &format!("v1.{property}"));
        }
        entries.push(group);
    }

    for (root, property, rank, example, value) in [
        ("bg-size", "background-size", 3, "[50%_auto]", "50% auto"),
        (
            "bg-position",
            "background-position",
            7,
            "[right_1rem_top_25%]",
            "right 1rem top 25%",
        ),
    ] {
        entries.push(entry(
            root,
            "background",
            23,
            rank,
            &[property],
            &[ValueKind::Arbitrary],
            &[],
            &[],
            Some(property),
            false,
            false,
            OWN,
            Some(example),
            value,
        ));
    }
}

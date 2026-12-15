mod common;
use zudo_wind::compile;
#[test]
fn shared_effects_register_only_used_stacks_once() {
    let mut classes = [
        "scale-x-95",
        "scale-z-125",
        "touch-pan-x",
        "touch-pinch-zoom",
        "hover:scale-none",
        "translate-x-px",
    ];
    let result = compile(&common::input(&classes));
    assert!(result.diagnostics.is_empty());
    let css = result.stylesheet;
    for name in [
        "scale-x",
        "scale-y",
        "scale-z",
        "pan-x",
        "pan-y",
        "pinch-zoom",
        "translate-x",
        "translate-y",
    ] {
        assert!(css.contains(&format!("@property --zw-{name} ")), "{css}");
    }
    assert!(css.contains("--zw-scale-z: 125%;"));
    assert!(css.contains(r"hover\:scale-none:hover"));
    let single = compile(&common::input(&["touch-pan-x"])).stylesheet;
    assert_eq!(single.matches("@property ").count(), 3);
    assert!(!single.contains("--zw-scale"));
    classes.reverse();
    assert_eq!(css, compile(&common::input(&classes)).stylesheet);
    assert_eq!(css.matches("@property ").count(), 8, "{css}");
    assert_eq!(css.matches("inherits: false").count(), 8);
    assert_eq!(css.matches("initial-value:").count(), 5);
    let reset = compile(&common::input(&["touch-none", "scale-none"])).stylesheet;
    assert!(reset.contains("touch-action: none;"));
    assert!(reset.contains("scale: none;"));
    assert!(!reset.contains("@property"));
}

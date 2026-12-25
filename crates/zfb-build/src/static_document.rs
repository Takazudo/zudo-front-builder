//! Static representation of compiled Markdown/MDX documents (#4901).
//!
//! A compiled content module (`zfb_content::mdx_to_jsx_module` output) is
//! normally bundled and executed to render. Most documents are pure data,
//! though: a fixed component map, required PascalCase components, and a JSX
//! tree of literal tags, literal attributes and text. For those, this module
//! derives an equivalent serialized element tree that
//! `@takazudo/zfb/content`'s `renderStaticDocument` renders with the same
//! component precedence as the module's `_createMdxContent`.
//!
//! Eligibility is decided from the emitter's post-transform output by parsing
//! it, never from the Markdown source: anything outside the canonical shape
//! (user imports/ESM, non-literal exports, expressions, spreads, non-literal
//! attribute values, unknown statements) returns `None` and the document stays
//! executable.
//!
//! JSON shape (see `StaticNode` in `packages/zfb/src/content-view.ts`): a node
//! is a string or `[kind, name, props|null, ...children]`, where kind
//! 0 = fragment, 1 = `_components.<tag>`, 2 = required component, 3 = literal
//! intrinsic tag.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::{Map, Number, Value};
use swc_core::common::sync::Lrc;
use swc_core::common::{FileName, SourceMap};
use swc_core::ecma::ast::{
    Decl, EsVersion, Expr, ExprOrSpread, JSXAttrName, JSXAttrOrSpread, JSXAttrValue, JSXElement,
    JSXElementChild, JSXElementName, JSXExpr, JSXFragment, JSXObject, Lit, MemberProp, Module,
    ModuleDecl, ModuleItem, ObjectPatProp, Pat, Prop, PropName, PropOrSpread, Stmt, UnaryOp,
    VarDeclKind,
};
use swc_core::ecma::parser::{lexer::Lexer, Parser, StringInput, Syntax, TsSyntax};

/// The JSX runtime module the emitter imports `Fragment` from.
const JSX_RUNTIME: &str = "@takazudo/zfb/zudo-react/jsx-runtime";

/// A static document plus the headings its module exported.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StaticPrepared {
    /// `{ tags, components, root }`.
    pub document: StaticDocument,
    /// The module's `headings` export (`[]` when absent).
    pub headings: Value,
}

/// The serialized tree and the component-map inputs.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StaticDocument {
    /// Tags seeded into the component map (`tag: "tag"`).
    pub tags: Vec<String>,
    /// Required PascalCase components, in declaration order.
    pub components: Vec<String>,
    /// Children of the root fragment.
    pub root: Vec<Value>,
}

/// Derive the static representation of a compiled content module, or `None`
/// when the module needs executable preparation.
#[must_use]
pub fn static_document_from_module(source: &str) -> Option<StaticPrepared> {
    let cm: Lrc<SourceMap> = Default::default();
    let fm = cm.new_source_file(FileName::Anon.into(), source.to_string());
    let lexer = Lexer::new(
        Syntax::Typescript(TsSyntax {
            tsx: true,
            ..Default::default()
        }),
        EsVersion::Es2022,
        StringInput::from(&*fm),
        None,
    );
    let mut parser = Parser::new_from(lexer);
    let module = parser.parse_module().ok()?;
    if !parser.take_errors().is_empty() {
        return None;
    }
    static_document_from_parsed(&module)
}

/// [`static_document_from_module`] for a module already parsed without
/// errors under the same syntax (TSX, ES2022).
#[must_use]
pub fn static_document_from_parsed(module: &Module) -> Option<StaticPrepared> {
    let mut headings = Value::Array(Vec::new());
    let mut body: Option<StaticDocument> = None;
    let mut saw_default = false;
    for item in &module.body {
        match item {
            ModuleItem::ModuleDecl(ModuleDecl::Import(import)) => {
                // Only `import { Fragment as _Fragment } from "<runtime>"`.
                if import.src.value.to_string_lossy() != JSX_RUNTIME
                    || import.type_only
                    || import.specifiers.len() != 1
                {
                    return None;
                }
                let ok = matches!(
                    &import.specifiers[0],
                    swc_core::ecma::ast::ImportSpecifier::Named(named)
                        if named.local.sym == *"_Fragment"
                            && named.imported.as_ref().is_some_and(|i| *i.atom() == *"Fragment")
                );
                if !ok {
                    return None;
                }
            }
            ModuleItem::ModuleDecl(ModuleDecl::ExportDecl(export)) => {
                // `export const <name> = <JSON literal>;` only. `headings` is
                // captured; any other literal export is unobservable through
                // the content API and is ignored.
                let Decl::Var(var) = &export.decl else {
                    return None;
                };
                if var.kind != VarDeclKind::Const {
                    return None;
                }
                for decl in &var.decls {
                    let Pat::Ident(name) = &decl.name else {
                        return None;
                    };
                    let value = literal_json(decl.init.as_deref()?)?;
                    if name.id.sym == *"headings" {
                        headings = value;
                    }
                }
            }
            ModuleItem::ModuleDecl(ModuleDecl::ExportDefaultDecl(default)) => {
                if saw_default || !is_canonical_default(default) {
                    return None;
                }
                saw_default = true;
            }
            ModuleItem::Stmt(Stmt::Decl(Decl::Fn(func))) => {
                if func.ident.sym != *"_createMdxContent" || body.is_some() {
                    return None;
                }
                body = Some(create_mdx_content(func)?);
            }
            _ => return None,
        }
    }
    if !saw_default {
        return None;
    }
    Some(StaticPrepared {
        document: body?,
        headings,
    })
}

/// `export default function MDXContent(props = {}) { return _createMdxContent(props); }`
fn is_canonical_default(default: &swc_core::ecma::ast::ExportDefaultDecl) -> bool {
    let swc_core::ecma::ast::DefaultDecl::Fn(f) = &default.decl else {
        return false;
    };
    let func = &f.function;
    if func.is_async || func.is_generator || func.params.len() != 1 {
        return false;
    }
    let Some(body) = &func.body else {
        return false;
    };
    let [Stmt::Return(ret)] = body.stmts.as_slice() else {
        return false;
    };
    let Some(Expr::Call(call)) = ret.arg.as_deref() else {
        return false;
    };
    let callee_ok = call
        .callee
        .as_expr()
        .and_then(|e| e.as_ident())
        .is_some_and(|i| i.sym == *"_createMdxContent");
    callee_ok && call.args.len() == 1 && call.args[0].spread.is_none()
}

/// Walk `_createMdxContent`'s body: the component map, required components,
/// and the returned fragment.
fn create_mdx_content(func: &swc_core::ecma::ast::FnDecl) -> Option<StaticDocument> {
    let function = &func.function;
    if function.is_async || function.is_generator || function.params.len() != 1 {
        return None;
    }
    // Parameter: `{components = {}} = {}`.
    let param_ok = match &function.params[0].pat {
        Pat::Assign(assign) => match &*assign.left {
            Pat::Object(obj) => {
                obj.props.len() == 1
                    && matches!(&obj.props[0], ObjectPatProp::Assign(a) if a.key.sym == *"components")
            }
            _ => false,
        },
        _ => false,
    };
    if !param_ok {
        return None;
    }
    let stmts = &function.body.as_ref()?.stmts;
    let mut tags: Option<Vec<String>> = None;
    let mut components: Vec<String> = Vec::new();
    let mut root: Option<Vec<Value>> = None;
    let mut i = 0;
    while i < stmts.len() {
        match &stmts[i] {
            Stmt::Decl(Decl::Var(var))
                if var.kind == VarDeclKind::Const && var.decls.len() == 1 =>
            {
                let decl = &var.decls[0];
                let Pat::Ident(name) = &decl.name else {
                    return None;
                };
                let init = decl.init.as_deref()?;
                if name.id.sym == *"_components" {
                    if tags.is_some() {
                        return None;
                    }
                    tags = Some(component_map_tags(init)?);
                } else {
                    // `const X = _components.X ?? components.X;` followed by
                    // `if (!X) throw new Error(...)`.
                    let component = name.id.sym.to_string();
                    if !is_required_component_lookup(init, &component) {
                        return None;
                    }
                    let Some(Stmt::If(guard)) = stmts.get(i + 1) else {
                        return None;
                    };
                    let negates = matches!(
                        &*guard.test,
                        Expr::Unary(u) if u.op == UnaryOp::Bang
                            && u.arg.as_ident().is_some_and(|id| id.sym.as_str() == component)
                    );
                    if !negates || guard.alt.is_some() || !matches!(&*guard.cons, Stmt::Throw(_)) {
                        return None;
                    }
                    components.push(component);
                    i += 1;
                }
            }
            Stmt::Return(ret) => {
                if root.is_some() {
                    return None;
                }
                let mut expr = ret.arg.as_deref()?;
                while let Expr::Paren(p) = expr {
                    expr = &p.expr;
                }
                let ctx = Ctx {
                    tags: tags.as_deref().unwrap_or(&[]),
                    components: &components,
                };
                let children = match expr {
                    Expr::JSXElement(el) if element_kind(&el.opening.name, &ctx)?.0 == 0 => {
                        if !el.opening.attrs.is_empty() {
                            return None;
                        }
                        convert_children(&el.children, &ctx)?
                    }
                    Expr::JSXFragment(frag) => convert_children(&frag.children, &ctx)?,
                    _ => return None,
                };
                root = Some(children);
            }
            _ => return None,
        }
        i += 1;
    }
    Some(StaticDocument {
        tags: tags?,
        components,
        root: root?,
    })
}

/// `{ a: "a", ..., ...components }` → the seeded tag names.
fn component_map_tags(init: &Expr) -> Option<Vec<String>> {
    let Expr::Object(obj) = init else {
        return None;
    };
    let mut tags = Vec::new();
    let mut spread_seen = false;
    for prop in &obj.props {
        match prop {
            PropOrSpread::Spread(spread) => {
                if spread_seen
                    || !spread
                        .expr
                        .as_ident()
                        .is_some_and(|i| i.sym == *"components")
                {
                    return None;
                }
                spread_seen = true;
            }
            PropOrSpread::Prop(p) => {
                if spread_seen {
                    return None;
                }
                let Prop::KeyValue(kv) = &**p else {
                    return None;
                };
                let key = match &kv.key {
                    PropName::Ident(i) => i.sym.to_string(),
                    PropName::Str(s) => s.value.to_string_lossy().into_owned(),
                    _ => return None,
                };
                let Expr::Lit(Lit::Str(value)) = &*kv.value else {
                    return None;
                };
                if value.value.to_string_lossy() != key {
                    return None;
                }
                tags.push(key);
            }
        }
    }
    spread_seen.then_some(tags)
}

/// `_components.X ?? components.X`
fn is_required_component_lookup(init: &Expr, name: &str) -> bool {
    let Expr::Bin(bin) = init else {
        return false;
    };
    if bin.op != swc_core::ecma::ast::BinaryOp::NullishCoalescing {
        return false;
    }
    member_of(&bin.left, "_components", name) && member_of(&bin.right, "components", name)
}

fn member_of(expr: &Expr, object: &str, prop: &str) -> bool {
    let Expr::Member(m) = expr else {
        return false;
    };
    m.obj.as_ident().is_some_and(|i| i.sym.as_str() == object)
        && matches!(&m.prop, MemberProp::Ident(p) if p.sym.as_str() == prop)
}

struct Ctx<'a> {
    tags: &'a [String],
    components: &'a [String],
}

/// `(kind, name)` for an element name, or `None` when not static.
fn element_kind(name: &JSXElementName, ctx: &Ctx<'_>) -> Option<(u8, String)> {
    match name {
        JSXElementName::Ident(ident) => {
            let n = ident.sym.as_str();
            if n == "_Fragment" {
                Some((0, String::new()))
            } else if ctx.components.iter().any(|c| c == n) {
                Some((2, n.to_string()))
            } else if n.starts_with(|c: char| c.is_ascii_lowercase()) {
                Some((3, n.to_string()))
            } else {
                None
            }
        }
        JSXElementName::JSXMemberExpr(m) => match &m.obj {
            JSXObject::Ident(obj) if obj.sym == *"_components" => {
                let tag = m.prop.sym.to_string();
                ctx.tags.contains(&tag).then_some((1, tag))
            }
            _ => None,
        },
        JSXElementName::JSXNamespacedName(_) => None,
    }
}

fn convert_element(el: &JSXElement, ctx: &Ctx<'_>) -> Option<Value> {
    let (kind, name) = element_kind(&el.opening.name, ctx)?;
    let mut props = Map::new();
    for attr in &el.opening.attrs {
        let JSXAttrOrSpread::JSXAttr(attr) = attr else {
            return None;
        };
        let JSXAttrName::Ident(key) = &attr.name else {
            return None;
        };
        let value = match &attr.value {
            None => Value::Bool(true),
            Some(JSXAttrValue::Str(s)) => {
                // JSX attribute strings decode HTML entities; keep the
                // executable path for any that need it.
                let raw = s.raw.as_ref()?;
                if raw.contains('&') {
                    return None;
                }
                Value::String(s.value.as_str()?.to_string())
            }
            Some(JSXAttrValue::JSXExprContainer(c)) => match &c.expr {
                JSXExpr::Expr(e) => literal_json(e)?,
                JSXExpr::JSXEmptyExpr(_) => return None,
            },
            _ => return None,
        };
        if props.insert(key.sym.to_string(), value).is_some() {
            return None;
        }
    }
    let mut node = vec![
        Value::Number(kind.into()),
        Value::String(name),
        if props.is_empty() {
            Value::Null
        } else {
            Value::Object(props)
        },
    ];
    node.extend(convert_children(&el.children, ctx)?);
    Some(Value::Array(node))
}

fn convert_fragment(frag: &JSXFragment, ctx: &Ctx<'_>) -> Option<Value> {
    let mut node = vec![
        Value::Number(0.into()),
        Value::String(String::new()),
        Value::Null,
    ];
    node.extend(convert_children(&frag.children, ctx)?);
    Some(Value::Array(node))
}

fn convert_children(children: &[JSXElementChild], ctx: &Ctx<'_>) -> Option<Vec<Value>> {
    let mut out = Vec::new();
    for child in children {
        match child {
            JSXElementChild::JSXText(text) => {
                if text.raw.contains('&') {
                    return None;
                }
                if let Some(cleaned) = clean_jsx_text(&text.value) {
                    out.push(Value::String(cleaned));
                }
            }
            JSXElementChild::JSXExprContainer(c) => match &c.expr {
                JSXExpr::JSXEmptyExpr(_) => {}
                JSXExpr::Expr(e) => match &**e {
                    Expr::Lit(Lit::Str(s)) => {
                        out.push(Value::String(s.value.as_str()?.to_string()))
                    }
                    _ => return None,
                },
            },
            JSXElementChild::JSXElement(el) => out.push(convert_element(el, ctx)?),
            JSXElementChild::JSXFragment(frag) => out.push(convert_fragment(frag, ctx)?),
            JSXElementChild::JSXSpreadChild(_) => return None,
        }
    }
    Some(out)
}

/// The JSX text-child whitespace rule (Babel `cleanJSXElementLiteralChild`):
/// lines are trimmed at their inner edges, whitespace-only lines dropped, and
/// the rest joined by single spaces.
fn clean_jsx_text(value: &str) -> Option<String> {
    let lines: Vec<&str> = value
        .split(['\n'])
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let last_non_empty = lines
        .iter()
        .rposition(|l| l.chars().any(|c| c != ' ' && c != '\t'));
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate() {
        let is_first = i == 0;
        let is_last = i == lines.len() - 1;
        let mut trimmed: &str = line;
        if !is_first {
            trimmed = trimmed.trim_start_matches([' ', '\t']);
        }
        if !is_last {
            trimmed = trimmed.trim_end_matches([' ', '\t']);
        }
        if trimmed.is_empty() {
            continue;
        }
        out.push_str(trimmed);
        if Some(i) != last_non_empty {
            out.push(' ');
        }
    }
    (!out.is_empty()).then_some(out)
}

/// A JSON value for a pure literal expression (strings, finite numbers,
/// booleans, null, arrays and plain objects of those).
fn literal_json(expr: &Expr) -> Option<Value> {
    match expr {
        Expr::Paren(p) => literal_json(&p.expr),
        Expr::Lit(Lit::Str(s)) => Some(Value::String(s.value.as_str()?.to_string())),
        Expr::Lit(Lit::Bool(b)) => Some(Value::Bool(b.value)),
        Expr::Lit(Lit::Null(_)) => Some(Value::Null),
        Expr::Lit(Lit::Num(n)) => json_number(n.value),
        Expr::Unary(u) if u.op == UnaryOp::Minus => match &*u.arg {
            Expr::Lit(Lit::Num(n)) => json_number(-n.value),
            _ => None,
        },
        Expr::Tpl(t) if t.exprs.is_empty() && t.quasis.len() == 1 => t.quasis[0]
            .cooked
            .as_ref()
            .and_then(|c| c.as_str())
            .map(|s| Value::String(s.to_string())),
        Expr::Array(arr) => arr
            .elems
            .iter()
            .map(|e| match e {
                Some(ExprOrSpread { spread: None, expr }) => literal_json(expr),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
        Expr::Object(obj) => {
            let mut map = Map::new();
            for prop in &obj.props {
                let PropOrSpread::Prop(p) = prop else {
                    return None;
                };
                let Prop::KeyValue(kv) = &**p else {
                    return None;
                };
                let key = match &kv.key {
                    PropName::Ident(i) => i.sym.to_string(),
                    PropName::Str(s) => s.value.as_str()?.to_string(),
                    _ => return None,
                };
                if key == "__proto__" {
                    return None;
                }
                map.insert(key, literal_json(&kv.value)?);
            }
            Some(Value::Object(map))
        }
        _ => None,
    }
}

fn json_number(v: f64) -> Option<Value> {
    if v.fract() == 0.0 && v.abs() < 9_007_199_254_740_992.0 {
        #[allow(clippy::cast_possible_truncation)]
        return Some(Value::Number(Number::from(v as i64)));
    }
    Number::from_f64(v).map(Value::Number)
}

/// Every tag name `document` references, for diagnostics and tests.
#[must_use]
pub fn referenced_names(document: &StaticDocument) -> BTreeSet<String> {
    fn walk(v: &Value, out: &mut BTreeSet<String>) {
        if let Value::Array(items) = v {
            if let Some(Value::String(name)) = items.get(1) {
                if !name.is_empty() {
                    out.insert(name.clone());
                }
            }
            for child in items.iter().skip(3) {
                walk(child, out);
            }
        }
    }
    let mut out = BTreeSet::new();
    for node in &document.root {
        walk(node, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emit(src: &str) -> String {
        zfb_content::mdx_to_jsx_module(src, zfb_content::MdxJsxOptions::default()).unwrap()
    }

    #[test]
    fn plain_markdown_is_static() {
        let module = emit("# Hello *world*\n\nSome `code` and a [link](/a \"t\").\n");
        let prepared = static_document_from_module(&module).expect("static");
        assert!(prepared.document.components.is_empty());
        assert_eq!(
            prepared.document.root[0],
            serde_json::json!([1, "h1", null, "Hello ", [1, "em", null, "world"]])
        );
        assert_eq!(
            prepared.document.root[1],
            serde_json::json!([
                1, "p", null, "Some ", [1, "code", null, "code"], " and a ",
                [1, "a", {"href": "/a", "title": "t"}, "link"], "."
            ])
        );
        assert_eq!(prepared.headings[0]["slug"], "hello-world");
    }

    #[test]
    fn literal_components_are_static_and_required() {
        let module = emit("<Note title=\"x\" level={2}>inside **bold**</Note>\n");
        let prepared = static_document_from_module(&module).expect("static");
        assert_eq!(prepared.document.components, vec!["Note".to_string()]);
        let names = referenced_names(&prepared.document);
        assert!(names.contains("Note"));
    }

    #[test]
    fn expressions_are_executable() {
        assert!(static_document_from_module(&emit("Value: {1 + 1}\n")).is_none());
        assert!(static_document_from_module(&emit("<Note title={`a${b}`}>x</Note>\n")).is_none());
        assert!(static_document_from_module(&emit("<Note {...props}>x</Note>\n")).is_none());
    }

    #[test]
    fn foreign_module_items_are_executable() {
        let module = emit("hello\n");
        let with_import = format!("import X from \"./x.js\";\n{module}");
        assert!(static_document_from_module(&with_import).is_none());
        let with_code = format!("{module}\nglobalThis.side = 1;\n");
        assert!(static_document_from_module(&with_code).is_none());
        let with_fn_export = format!("{module}\nexport const toc = make();\n");
        assert!(static_document_from_module(&with_fn_export).is_none());
        let with_literal_export = format!("{module}\nexport const toc = [{{ \"a\": 1 }}];\n");
        assert!(static_document_from_module(&with_literal_export).is_some());
    }

    #[test]
    fn jsx_text_cleaning_matches_babel() {
        assert_eq!(clean_jsx_text("\n      "), None);
        assert_eq!(clean_jsx_text("  a  "), Some("  a  ".to_string()));
        assert_eq!(clean_jsx_text("a\n   b\n"), Some("a b".to_string()));
        assert_eq!(clean_jsx_text("\n  a\n  b  \n"), Some("a b".to_string()));
    }

    #[test]
    fn html_entities_force_executable() {
        let module = emit("hello\n").replace("{\"hello\"}", "a &amp; b");
        assert!(static_document_from_module(&module).is_none());
    }
}

#[cfg(test)]
mod parity_golden {
    //! Golden corpus for the static/executable parity check (#4901).
    //!
    //! Each case in `tests/fixtures/static-parity/cases.mdx.txt` is compiled
    //! with the default pipeline; its executable module (with a JSX pragma)
    //! and its static JSON are committed under
    //! `packages/zfb/src/__tests__/fixtures/static-parity/`. The vitest
    //! `static-parity.test.ts` renders both through zudo-react and requires
    //! identical HTML. `UPDATE_GOLDEN=1` rewrites the committed files.
    use super::*;
    use std::path::PathBuf;

    const PRAGMA: &str = "/** @jsxImportSource @takazudo/zfb/zudo-react */\n// @ts-nocheck\n// Generated by zfb-build static_document parity_golden. Do not edit.\n";

    fn cases() -> Vec<(String, String)> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/static-parity/cases.mdx.txt");
        let text = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        let mut out = Vec::new();
        for chunk in text.split("=== ").filter(|c| !c.trim().is_empty()) {
            let (name, body) = chunk.split_once('\n').unwrap();
            out.push((name.trim().to_string(), body.to_string()));
        }
        out
    }

    #[test]
    fn parity_corpus_matches_committed_golden() {
        let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../packages/zfb/src/__tests__/fixtures/static-parity");
        let update = std::env::var_os("UPDATE_GOLDEN").is_some();
        if update {
            std::fs::create_dir_all(&out_dir).unwrap();
        }
        for (name, src) in cases() {
            let mut pipeline = zfb_content::Pipeline::with_defaults();
            let module = zfb_content::mdx_to_jsx_module_with_pipeline(
                &src,
                zfb_content::MdxJsxOptions::default(),
                &mut pipeline,
            )
            .unwrap();
            let prepared = static_document_from_module(&module)
                .unwrap_or_else(|| panic!("case {name} must be statically eligible:\n{module}"));
            let module_text = format!("{PRAGMA}{module}");
            let json = serde_json::to_string_pretty(&prepared).unwrap() + "\n";
            let module_path = out_dir.join(format!("{name}.module.tsx"));
            let json_path = out_dir.join(format!("{name}.static.json"));
            if update {
                std::fs::write(&module_path, &module_text).unwrap();
                std::fs::write(&json_path, &json).unwrap();
                continue;
            }
            assert_eq!(
                std::fs::read_to_string(&module_path)
                    .unwrap_or_default()
                    .replace("\r\n", "\n"),
                module_text,
                "{name}: module golden drifted (UPDATE_GOLDEN=1 to refresh)"
            );
            assert_eq!(
                std::fs::read_to_string(&json_path)
                    .unwrap_or_default()
                    .replace("\r\n", "\n"),
                json,
                "{name}: static golden drifted (UPDATE_GOLDEN=1 to refresh)"
            );
        }
    }
}

//! Tell MDX `import`/`export` statements from prose without a JavaScript
//! parser, for [`crate::Pipeline::run`] in MDX mode (#5353). The HTML path
//! carries no compiler, so it judges the first words of a block: a real
//! statement continues with the syntax that `import`/`export` takes, while a
//! sentence such as `export your data as CSV.` continues with a plain word.
//! The compile path checks the whole block with SWC instead
//! (`mdx_esm_check`); the two agree on ordinary documents.

use markdown::mdast::Node;
use markdown::MdxSignal;

/// Whether `value`, a top-level block that starts with `import` or `export`,
/// begins like a module statement.
pub(crate) fn looks_like_statement(value: &str) -> bool {
    let value = value.trim_start();
    if let Some(rest) = after_keyword(value, "import") {
        return import_shape(rest);
    }
    if let Some(rest) = after_keyword(value, "export") {
        return export_shape(rest);
    }
    false
}

/// The `mdx_esm_parse` hook for a document whose body is `input`. A statement
/// whose brackets are still open asks markdown-rs for more lines only when
/// they close later in `input`, so a blank line inside `export const meta = {`
/// … `}` keeps it one block, while a statement that never closes ends at the
/// first blank line instead of taking the rest of the document.
pub(crate) fn hook(value: &str, input: &str) -> MdxSignal {
    if looks_like_statement(value) && depth(value) > 0 && closes_later(value, input) {
        return MdxSignal::Eof(
            "Unexpected end of file in a statement".to_string(),
            Box::new("zfb".to_string()),
            Box::new("mdx-esm".to_string()),
        );
    }
    MdxSignal::Ok
}

/// Byte offsets of the top-level `MdxjsEsm` blocks that are printed as text:
/// prose, and statements whose brackets never close. The HTML path has no
/// compile step to report a wrong guess, so when in doubt it prints.
pub(crate) fn prose_blocks(root: &Node) -> Vec<usize> {
    root.children()
        .into_iter()
        .flatten()
        .filter_map(|child| match child {
            Node::MdxjsEsm(esm) if !looks_like_statement(&esm.value) || depth(&esm.value) != 0 => {
                esm.position.as_ref().map(|p| p.start.offset)
            }
            _ => None,
        })
        .collect()
}

// Whether the text after `value`'s first occurrence in `input` brings the
// bracket depth of `value` back to zero.
fn closes_later(value: &str, input: &str) -> bool {
    let Some(start) = input.find(value) else {
        return false;
    };
    let end = start + value.len();
    if input.len() <= end {
        return false;
    }
    let mut scan = Scanner::default();
    scan.feed(value);
    scan.feed_until_closed(&input[end..])
}

/// Upper-case the first letter of each block at `offsets` so markdown-rs
/// reads it as text. The byte length does not change, so every position in
/// the new parse still points into the original source.
pub(crate) fn hide_keywords(input: &str, offsets: &[usize]) -> String {
    let mut bytes = input.as_bytes().to_vec();
    for &offset in offsets {
        if let Some(byte) = bytes.get_mut(offset) {
            byte.make_ascii_uppercase();
        }
    }
    String::from_utf8(bytes).expect("only an ASCII letter changed")
}

/// Undo [`hide_keywords`] in the text nodes that start at `offsets`.
pub(crate) fn restore_keywords(node: &mut Node, offsets: &[usize]) {
    if let Node::Text(text) = node {
        let starts_at_offset = text
            .position
            .as_ref()
            .is_some_and(|p| offsets.contains(&p.start.offset));
        if starts_at_offset {
            if let Some(first) = text.value.get_mut(..1) {
                first.make_ascii_lowercase();
            }
        }
    }
    if let Some(children) = node.children_mut() {
        for child in children {
            restore_keywords(child, offsets);
        }
    }
}

fn after_keyword<'a>(value: &'a str, keyword: &str) -> Option<&'a str> {
    let rest = value.strip_prefix(keyword)?;
    match rest.chars().next() {
        Some(c) if c.is_whitespace() || matches!(c, '{' | '*' | '"' | '\'') => {
            Some(rest.trim_start())
        }
        _ => None,
    }
}

/// Split off a leading identifier.
fn identifier(value: &str) -> Option<(&str, &str)> {
    let end = value
        .char_indices()
        .find(|&(_, c)| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .map_or(value.len(), |(i, _)| i);
    let first = value.chars().next()?;
    if end == 0 || first.is_ascii_digit() {
        return None;
    }
    Some((&value[..end], value[end..].trim_start()))
}

fn starts_with_any(value: &str, prefixes: &[char]) -> bool {
    value.chars().next().is_some_and(|c| prefixes.contains(&c))
}

fn followed_by_word(value: &str, word: &str) -> bool {
    identifier(value).is_some_and(|(name, _)| name == word)
}

// `import x from "m"`, `import x, { y } from "m"`, `import x, * as ns from "m"`,
// `import { y } from "m"`, `import * as ns from "m"`, `import "m"`,
// `import type { T } from "m"`.
fn import_shape(rest: &str) -> bool {
    if starts_with_any(rest, &['{', '*', '"', '\'']) {
        return true;
    }
    let Some((name, after)) = identifier(rest) else {
        return false;
    };
    if name == "type" && (starts_with_any(after, &['{', '*']) || import_shape_default(after)) {
        return true;
    }
    import_shape_default(rest)
}

fn import_shape_default(rest: &str) -> bool {
    let Some((_, after)) = identifier(rest) else {
        return false;
    };
    if let Some(list) = after.strip_prefix(',') {
        return starts_with_any(list.trim_start(), &['{', '*']);
    }
    match identifier(after) {
        Some(("from", source)) => starts_with_any(source, &['"', '\'']),
        _ => false,
    }
}

// Words after `export default` that make it an expression or declaration
// rather than a sentence such as `export default values to a CSV file.`
const DEFAULT_KEYWORDS: &[&str] = &[
    "function",
    "class",
    "async",
    "new",
    "await",
    "typeof",
    "void",
    "null",
    "true",
    "false",
    "this",
    "abstract",
    "interface",
];

// `export const|let|var <binding> = …`, `export function <name>(`,
// `export async function`, `export class <Name> {`, `export default …`,
// `export { … }`, `export * …`, and the TypeScript declarations
// `type <Name> =`, `interface <Name> {`, `enum <Name> {`, `declare …`.
fn export_shape(rest: &str) -> bool {
    if starts_with_any(rest, &['{', '*']) {
        return true;
    }
    let Some((keyword, after)) = identifier(rest) else {
        return false;
    };
    match keyword {
        "default" => default_shape(after),
        "const" | "let" | "var" => binding_shape(keyword, after),
        "function" => function_shape(after),
        "async" => {
            identifier(after).is_some_and(|(word, next)| word == "function" && function_shape(next))
        }
        "class" => identifier(after).is_some_and(|(_, next)| {
            starts_with_any(next, &['{', '<'])
                || followed_by_word(next, "extends")
                || followed_by_word(next, "implements")
        }),
        "type" => identifier(after).is_some_and(|(_, next)| starts_with_any(next, &['=', '<'])),
        "interface" => identifier(after).is_some_and(|(_, next)| {
            starts_with_any(next, &['{', '<']) || followed_by_word(next, "extends")
        }),
        "enum" => identifier(after).is_some_and(|(_, next)| next.starts_with('{')),
        "declare" | "abstract" => export_shape(after),
        _ => false,
    }
}

// Anything that does not continue as `<word> <word>`, unless the first word is
// a keyword that takes an operand.
fn default_shape(after: &str) -> bool {
    match identifier(after) {
        Some((word, next)) => DEFAULT_KEYWORDS.contains(&word) || identifier(next).is_none(),
        None => !after.is_empty(),
    }
}

fn binding_shape(keyword: &str, after: &str) -> bool {
    if starts_with_any(after, &['{', '[']) {
        return true;
    }
    let Some((_, next)) = identifier(after) else {
        return false;
    };
    let declared_only =
        keyword != "const" && (next.is_empty() || starts_with_any(next, &[';', ',']));
    starts_with_any(next, &['=', ':']) || declared_only
}

fn function_shape(after: &str) -> bool {
    let after = after.strip_prefix('*').map_or(after, str::trim_start);
    identifier(after).is_some_and(|(_, next)| starts_with_any(next, &['(', '<']))
}

/// The bracket depth at the end of `value`: `(`, `[` and `{` outside strings,
/// template literals, regular expressions and comments.
fn depth(value: &str) -> i64 {
    let mut scan = Scanner::default();
    scan.feed(value);
    scan.depth
}

// A small lexer state that survives across chunks of text. A `'` right after a
// letter or digit is an apostrophe in JSX text (`<p>it's</p>`), not a string.
#[derive(Default)]
struct Scanner {
    depth: i64,
    // The last significant character, to tell a regular expression from a
    // division and an apostrophe from a string. `<` is left out of the regex
    // starters because `</p>` closes JSX.
    last: char,
}

impl Scanner {
    fn feed(&mut self, text: &str) {
        let _ = self.run(text, false);
    }

    fn feed_until_closed(&mut self, text: &str) -> bool {
        self.run(text, true)
    }

    fn run(&mut self, text: &str, stop_at_zero: bool) -> bool {
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '(' | '[' | '{' => self.depth += 1,
                ')' | ']' | '}' => {
                    self.depth -= 1;
                    if stop_at_zero && self.depth <= 0 {
                        return true;
                    }
                }
                '\'' if self.last.is_alphanumeric() => {}
                '"' | '\'' | '`' => {
                    while let Some(inner) = chars.next() {
                        if inner == '\\' {
                            chars.next();
                        } else if inner == c || (inner == '\n' && c != '`') {
                            break;
                        }
                    }
                }
                '/' if chars.peek() == Some(&'/') => {
                    for inner in chars.by_ref() {
                        if inner == '\n' {
                            break;
                        }
                    }
                }
                '/' if chars.peek() == Some(&'*') => {
                    chars.next();
                    let mut prev = '\0';
                    for inner in chars.by_ref() {
                        if prev == '*' && inner == '/' {
                            break;
                        }
                        prev = inner;
                    }
                }
                '/' if self.last == '\0' || "=(,:[!&|?{};+-*%~^".contains(self.last) => {
                    let mut class = false;
                    while let Some(inner) = chars.next() {
                        match inner {
                            '\\' => {
                                chars.next();
                            }
                            '[' => class = true,
                            ']' => class = false,
                            '/' if !class => break,
                            '\n' => break,
                            _ => {}
                        }
                    }
                    self.last = 'r';
                    continue;
                }
                _ => {}
            }
            if !c.is_whitespace() {
                self.last = c;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_look_like_statements() {
        for value in [
            "import { Foo } from \"pkg\"",
            "import Foo from './foo.tsx'\nimport type { Bar } from 'bar'",
            "import Foo, { Bar } from \"pkg\"",
            "import * as ns from \"pkg\"",
            "import \"./side-effect.css\"",
            "import type Foo from \"pkg\"",
            "export const meta = { title: \"x\" }",
            "export const Box = () => <div className=\"b\">hi</div>",
            "export let count = 1;",
            "export const { a, b } = obj",
            "export default function Layout({ children }) {\n  return <main>{children}</main>\n}",
            "export default { title: 'x' }",
            "export { a as b } from \"./a\"",
            "export * from \"./all\"",
            "export function helper() {}",
            "export async function load() {}",
            "export class Widget {}",
            "export type Props = { a: string }",
            "export interface Props { a: string }",
            "export enum Mode { A, B }",
            "export declare const x: number",
            "export default MyComponent;",
            "export default async function load() {}",
            "export default new Map()",
            "import Foo, * as ns from \"pkg\"",
            "export let count;",
            "export var a, b;",
            "export const x: number = 1",
            "export function* gen() {}",
            "export class Widget extends Base {}",
        ] {
            assert!(looks_like_statement(value), "{value}");
        }
    }

    #[test]
    fn prose_does_not() {
        for value in [
            "export your data as CSV and send it.",
            "export your data as CSV and send it.\n- item one\n- item two",
            "import duties are paid at the border.",
            "export NODE_ENV=production",
            "import 文は使いません。",
            "export type information to a file.",
            "export interface definitions first.",
            "export async jobs run later.",
            "export enum values as strings.",
            "export default values to a CSV file.",
            "import apples, oranges and pears.",
            "export const values to JSON.",
            "export let it be.",
            "export function calls are logged.",
            "export class names as strings.",
            "export async functions run later.",
            "important: read this",
            "exporter settings",
        ] {
            assert!(!looks_like_statement(value), "{value}");
        }
    }

    #[test]
    fn an_open_statement_asks_for_more_lines_only_when_it_closes_later() {
        let closed = "export const meta = {\n  a: 1,\n\n  b: 2,\n}\n\n# Hi\n";
        assert!(matches!(
            hook("export const meta = {\n  a: 1,", closed),
            MdxSignal::Eof(..)
        ));
        let never = "export const x = {\n\n# Hi\n\nMore text.\n";
        assert!(matches!(hook("export const x = {", never), MdxSignal::Ok));
    }

    #[test]
    fn open_brackets_ignore_strings_and_comments() {
        assert!(depth("export const meta = {") > 0);
        assert!(depth("export const a = [\n  1,") > 0);
        assert_eq!(depth("export const a = { b: '{' }"), 0);
        assert_eq!(depth("export const a = \"(\" // {"), 0);
        assert_eq!(depth("export const a = `${x}` /* { */"), 0);
        assert_eq!(depth("export const meta = { title: \"x\" }"), 0);
        assert_eq!(depth("export const A = () => { return <p>it's</p> }"), 0);
        assert_eq!(depth("export const re = /[(]/"), 0);
        assert_eq!(depth("export const half = (a / 2) / (b / 2)"), 0);
    }
}

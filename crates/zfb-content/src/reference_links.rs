//! Expand document-scoped CommonMark references into their inline equivalents
//! before link/image visitors, heading collection, and HTML or JSX emission.

use std::collections::HashMap;

use markdown::mdast::{Image, Link, Node};

type Definitions = HashMap<String, (String, Option<String>)>;

pub(crate) fn resolve(root: &mut Node) {
    let mut definitions = Definitions::new();
    collect(root, &mut definitions);
    if !definitions.is_empty() {
        expand(root, &definitions);
    }
}

fn collect(node: &Node, definitions: &mut Definitions) {
    if let Node::Definition(def) = node {
        // markdown-rs supplies normalized identifiers. CommonMark gives
        // precedence to the first definition, even for forward references.
        definitions
            .entry(def.identifier.clone())
            .or_insert_with(|| (def.url.clone(), def.title.clone()));
    }
    if let Some(children) = node.children() {
        for child in children {
            collect(child, definitions);
        }
    }
}

fn expand(node: &mut Node, definitions: &Definitions) {
    match node {
        Node::LinkReference(reference) => {
            if let Some((url, title)) = definitions.get(&reference.identifier) {
                *node = Node::Link(Link {
                    children: std::mem::take(&mut reference.children),
                    position: reference.position.take(),
                    url: url.clone(),
                    title: title.clone(),
                });
            }
        }
        Node::ImageReference(reference) => {
            if let Some((url, title)) = definitions.get(&reference.identifier) {
                *node = Node::Image(Image {
                    alt: std::mem::take(&mut reference.alt),
                    position: reference.position.take(),
                    url: url.clone(),
                    title: title.clone(),
                });
            }
        }
        _ => {}
    }
    if let Some(children) = node.children_mut() {
        for child in children {
            expand(child, definitions);
        }
    }
}

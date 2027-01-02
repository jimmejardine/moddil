//! The lossless syntax tree.
//!
//! **Green** nodes are immutable and position-free: a kind, a text length and children, shared
//! through `Arc`, with identical tokens interned. **Red** nodes (`SyntaxNode`, `SyntaxToken`) are
//! cursors over a green tree that know their parent and their offset in the text. The text of the
//! root is exactly the source text.
//!
//! Green trees are compared by what they hold: two that hold the same are equal. Red nodes are
//! compared by where they are: two are equal when they are the same node of the same tree, and
//! nodes of two trees differ whatever they hold.

use moddil_cast::Fit;
use std::collections::HashMap;
use std::fmt;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::sync::Arc;

use crate::{SyntaxKind, TextRange};

/// An immutable node: its kind, its children and its text length.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct GreenNode {
    kind: SyntaxKind,
    text_len: u32,
    children: Arc<[GreenChild]>,
}

/// A child of a green node, and where its text starts in the node's.
#[derive(Clone, PartialEq, Eq, Hash)]
struct GreenChild {
    offset: u32,
    element: GreenElement,
}

/// An immutable token: its kind and its text.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct GreenToken(Arc<GreenTokenData>);

#[derive(PartialEq, Eq, Hash)]
struct GreenTokenData {
    kind: SyntaxKind,
    text: Box<str>,
}

/// A green node or token.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum GreenElement {
    /// A node.
    Node(GreenNode),
    /// A token.
    Token(GreenToken),
}

impl GreenNode {
    /// A node of `children`.
    pub(crate) fn new(
        kind: SyntaxKind,
        children: impl IntoIterator<Item = GreenElement>,
    ) -> GreenNode {
        let mut text_len = 0;
        let children = children
            .into_iter()
            .map(|element| {
                let offset = text_len;
                text_len += element.text_len();
                GreenChild { offset, element }
            })
            .collect();
        GreenNode {
            kind,
            text_len,
            children,
        }
    }

    /// The node's kind.
    pub fn kind(&self) -> SyntaxKind {
        self.kind
    }

    /// The length of the node's text in bytes.
    pub fn text_len(&self) -> u32 {
        self.text_len
    }

    /// The node's children, tokens included.
    pub fn children(&self) -> impl ExactSizeIterator<Item = &GreenElement> {
        self.children.iter().map(|c| &c.element)
    }

    /// Whether this is the very node `other` is, not only one equal to it.
    fn is(&self, other: &GreenNode) -> bool {
        Arc::ptr_eq(&self.children, &other.children)
    }

    /// A node of this one's kind with this one's children, then `next`'s: the tree of this
    /// one's text followed by `next`'s.
    pub(crate) fn followed_by(&self, next: &GreenNode) -> GreenNode {
        GreenNode {
            kind: self.kind,
            text_len: self.text_len + next.text_len,
            children: self
                .children
                .iter()
                .cloned()
                .chain(next.children.iter().map(|c| GreenChild {
                    offset: self.text_len + c.offset,
                    element: c.element.clone(),
                }))
                .collect(),
        }
    }
}

impl GreenToken {
    /// A token of `text`.
    pub(crate) fn new(kind: SyntaxKind, text: &str) -> GreenToken {
        let text = text.into();
        GreenToken(Arc::new(GreenTokenData { kind, text }))
    }

    /// The token's kind.
    pub fn kind(&self) -> SyntaxKind {
        self.0.kind
    }

    /// The token's text.
    pub fn text(&self) -> &str {
        &self.0.text
    }
}

impl GreenElement {
    fn text_len(&self) -> u32 {
        match self {
            GreenElement::Node(n) => n.text_len(),
            GreenElement::Token(t) => t.text().len().fit::<u32>(),
        }
    }
}

/// Builds a green tree bottom-up: `start_node`, `token`, `finish_node`.
#[derive(Default)]
pub struct GreenBuilder {
    /// The open nodes, outermost first: each one's kind and where its children start in
    /// `children`.
    open: Vec<(SyntaxKind, usize)>,
    /// The children so far of the open nodes, each node's after those of the node around it;
    /// then, once it is finished, the root.
    children: Vec<GreenElement>,
    /// The tokens made, by kind (a kind's number is its index) and text: equal tokens are one.
    tokens: Vec<HashMap<Box<str>, GreenToken, BuildHasherDefault<TextHasher>>>,
}

/// The hash of a token's text (FNV-1a): most are a few bytes, and each token of a file is
/// looked up once.
struct TextHasher(u64);

impl Default for TextHasher {
    fn default() -> TextHasher {
        TextHasher(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for TextHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

impl GreenBuilder {
    /// Opens a node; the tokens and nodes until the matching `finish_node` are its children.
    pub fn start_node(&mut self, kind: SyntaxKind) {
        self.open.push((kind, self.children.len()));
    }

    /// Adds a token to the open node.
    pub fn token(&mut self, kind: SyntaxKind, text: &str) {
        assert!(!self.open.is_empty(), "a token must be inside a node");
        let k = usize::from(kind.0);
        if self.tokens.len() <= k {
            self.tokens.resize_with(k + 1, HashMap::default);
        }
        let of_kind = &mut self.tokens[k];
        let token = match of_kind.get(text) {
            Some(token) => token.clone(),
            None => {
                let token = GreenToken::new(kind, text);
                of_kind.insert(text.into(), token.clone());
                token
            }
        };
        self.children.push(GreenElement::Token(token));
    }

    /// Closes the open node.
    pub fn finish_node(&mut self) {
        let (kind, first) = self.open.pop().expect("an open node");
        let node = GreenNode::new(kind, self.children.drain(first..));
        self.children.push(GreenElement::Node(node));
    }

    /// The finished tree: exactly one node must have been built at the top level.
    pub fn finish(mut self) -> GreenNode {
        assert!(
            self.open.is_empty(),
            "unbalanced start_node and finish_node"
        );
        assert_eq!(self.children.len(), 1, "one root node");
        match self.children.pop() {
            Some(GreenElement::Node(n)) => n,
            _ => unreachable!("the root is a node"),
        }
    }
}

/// A node in a syntax tree, with its position and parent.
#[derive(Clone)]
pub struct SyntaxNode(Arc<NodeData>);

struct NodeData {
    green: GreenNode,
    parent: Option<SyntaxNode>,
    place: Place,
}

/// A token in a syntax tree, with its position and parent.
#[derive(Clone)]
pub struct SyntaxToken {
    green: GreenToken,
    parent: SyntaxNode,
    place: Place,
}

/// Where a node or token is: which of its parent's children, and where its text starts in the
/// source.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Place {
    index: u32,
    offset: u32,
}

impl Place {
    const ROOT: Place = Place {
        index: 0,
        offset: 0,
    };
}

/// The same node of the same tree: the same child of the same parent, up to roots that are one
/// green tree.
impl PartialEq for SyntaxNode {
    fn eq(&self, other: &SyntaxNode) -> bool {
        if Arc::ptr_eq(&self.0, &other.0) {
            return true;
        }
        self.0.place == other.0.place
            && match (&self.0.parent, &other.0.parent) {
                (Some(a), Some(b)) => a == b,
                (None, None) => self.0.green.is(&other.0.green),
                _ => false,
            }
    }
}

impl Eq for SyntaxNode {}

impl Hash for SyntaxNode {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.place.hash(state);
    }
}

/// The same token of the same tree.
impl PartialEq for SyntaxToken {
    fn eq(&self, other: &SyntaxToken) -> bool {
        self.place == other.place && self.parent == other.parent
    }
}

impl Eq for SyntaxToken {}

impl Hash for SyntaxToken {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.place.hash(state);
    }
}

/// A node or a token.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SyntaxElement {
    /// A node.
    Node(SyntaxNode),
    /// A token.
    Token(SyntaxToken),
}

impl SyntaxNode {
    /// The root of the tree `green`.
    pub fn new_root(green: GreenNode) -> SyntaxNode {
        SyntaxNode(Arc::new(NodeData {
            green,
            parent: None,
            place: Place::ROOT,
        }))
    }

    /// The node's kind.
    pub fn kind(&self) -> SyntaxKind {
        self.0.green.kind()
    }

    /// The green node underneath.
    pub fn green(&self) -> &GreenNode {
        &self.0.green
    }

    /// Where the node's text is in the source.
    pub fn text_range(&self) -> TextRange {
        let start = self.0.place.offset;
        TextRange::new(start, start + self.0.green.text_len())
    }

    /// The node's text, trivia included.
    pub fn text(&self) -> String {
        let mut s = String::with_capacity(self.0.green.text_len() as usize);
        fn walk(n: &GreenNode, s: &mut String) {
            for c in n.children() {
                match c {
                    GreenElement::Node(n) => walk(n, s),
                    GreenElement::Token(t) => s.push_str(t.text()),
                }
            }
        }
        walk(&self.0.green, &mut s);
        s
    }

    /// The parent node.
    pub fn parent(&self) -> Option<SyntaxNode> {
        self.0.parent.clone()
    }

    /// The node and its ancestors, innermost first.
    pub fn ancestors(&self) -> impl Iterator<Item = SyntaxNode> + use<> {
        std::iter::successors(Some(self.clone()), SyntaxNode::parent)
    }

    /// The place of this node's child `index`, the green child `child`.
    fn place_of(&self, index: usize, child: &GreenChild) -> Place {
        Place {
            index: index.fit::<u32>(),
            offset: self.0.place.offset + child.offset,
        }
    }

    /// The green children with the place of each.
    fn green_children(&self) -> impl Iterator<Item = (Place, &GreenElement)> + '_ {
        let children = self.0.green.children.iter().enumerate();
        children.map(|(i, c)| (self.place_of(i, c), &c.element))
    }

    /// The child node `green` at `place`.
    fn child_node(&self, green: &GreenNode, place: Place) -> SyntaxNode {
        SyntaxNode(Arc::new(NodeData {
            green: green.clone(),
            parent: Some(self.clone()),
            place,
        }))
    }

    /// The child token `green` at `place`.
    fn child_token(&self, green: &GreenToken, place: Place) -> SyntaxToken {
        SyntaxToken {
            green: green.clone(),
            parent: self.clone(),
            place,
        }
    }

    /// Children, tokens included, in order.
    pub fn children_with_tokens(&self) -> impl Iterator<Item = SyntaxElement> + '_ {
        self.green_children().map(|(at, c)| match c {
            GreenElement::Node(n) => SyntaxElement::Node(self.child_node(n, at)),
            GreenElement::Token(t) => SyntaxElement::Token(self.child_token(t, at)),
        })
    }

    /// Child nodes, in order.
    pub fn children(&self) -> impl Iterator<Item = SyntaxNode> + '_ {
        self.children_of(|_| true)
    }

    /// The child nodes whose kind is one `wanted` says, in order. Only those are made nodes.
    pub fn children_of<'a>(
        &'a self,
        wanted: impl Fn(SyntaxKind) -> bool + 'a,
    ) -> impl Iterator<Item = SyntaxNode> + 'a {
        self.green_children().filter_map(move |(at, c)| match c {
            GreenElement::Node(n) if wanted(n.kind()) => Some(self.child_node(n, at)),
            _ => None,
        })
    }

    /// Child tokens, in order, trivia included.
    pub fn child_tokens(&self) -> impl Iterator<Item = SyntaxToken> + '_ {
        self.green_children().filter_map(|(at, c)| match c {
            GreenElement::Token(t) => Some(self.child_token(t, at)),
            GreenElement::Node(_) => None,
        })
    }

    /// The first child node whose text holds all of `range`, if one does. It is found by
    /// halving the children, and only it is made a node, so it costs little even among
    /// thousands.
    pub fn child_covering(&self, range: TextRange) -> Option<SyntaxNode> {
        let green = &self.0.green;
        let end = range.end.checked_sub(self.0.place.offset)?;
        if end > green.text_len {
            return None;
        }
        // A child ends where the next starts, so the ends are in order: the children before
        // the first that ends at or after the range's end cannot hold it, and neither can
        // those that start after its start.
        let after_first = green.children.get(1..).unwrap_or_default();
        let first = after_first.partition_point(|next| next.offset < end);
        green.children[first..]
            .iter()
            .enumerate()
            .map(|(k, c)| (self.place_of(first + k, c), &c.element))
            .take_while(|(place, _)| place.offset <= range.start)
            .find_map(|(place, c)| match c {
                GreenElement::Node(n) => Some(self.child_node(n, place)),
                GreenElement::Token(_) => None,
            })
    }

    /// The node and every node inside it, in preorder.
    pub fn descendants(&self) -> Vec<SyntaxNode> {
        self.descendants_of(|_| true)
    }

    /// The nodes whose kind is one `wanted` says, among the node and every node inside it, in
    /// preorder. Only those and the nodes around them are made nodes, so looking for a few in
    /// a large tree costs little more than reading its kinds.
    pub fn descendants_of(&self, wanted: impl Fn(SyntaxKind) -> bool) -> Vec<SyntaxNode> {
        /// A node on the way down to the one being visited.
        struct Open<'a> {
            green: &'a GreenNode,
            place: Place,
            /// Its next child to visit.
            next: usize,
            /// The node, once one inside it (or it) was wanted.
            node: Option<SyntaxNode>,
        }
        let mut out = Vec::new();
        if wanted(self.kind()) {
            out.push(self.clone());
        }
        let mut path = vec![Open {
            green: &self.0.green,
            place: self.0.place,
            next: 0,
            node: Some(self.clone()),
        }];
        while let Some(open) = path.last_mut() {
            let Some(child) = open.green.children.get(open.next) else {
                path.pop();
                continue;
            };
            let place = Place {
                index: open.next.fit::<u32>(),
                offset: open.place.offset + child.offset,
            };
            open.next += 1;
            let GreenElement::Node(green) = &child.element else {
                continue;
            };
            path.push(Open {
                green,
                place,
                next: 0,
                node: None,
            });
            if wanted(green.kind()) {
                // The nodes from the innermost one made already down to this one.
                let made = path
                    .iter()
                    .rposition(|o| o.node.is_some())
                    .expect("the first is the node itself");
                for i in made + 1..path.len() {
                    let (around, inside) = path.split_at_mut(i);
                    let parent = around[i - 1]
                        .node
                        .as_ref()
                        .expect("made before its children");
                    inside[0].node = Some(parent.child_node(inside[0].green, inside[0].place));
                }
                out.extend(path.last().and_then(|o| o.node.clone()));
            }
        }
        out
    }

    /// Every token inside the node, in order, trivia included.
    pub fn tokens(&self) -> Vec<SyntaxToken> {
        let mut out = Vec::new();
        fn walk(n: &SyntaxNode, out: &mut Vec<SyntaxToken>) {
            for c in n.children_with_tokens() {
                match c {
                    SyntaxElement::Node(n) => walk(&n, out),
                    SyntaxElement::Token(t) => out.push(t),
                }
            }
        }
        walk(self, &mut out);
        out
    }

    /// The first child node of `kind`.
    pub fn child(&self, kind: SyntaxKind) -> Option<SyntaxNode> {
        self.children_of(move |k| k == kind).next()
    }

    /// The first child token of `kind`.
    pub fn token(&self, kind: SyntaxKind) -> Option<SyntaxToken> {
        self.green_children().find_map(|(at, c)| match c {
            GreenElement::Token(t) if t.kind() == kind => Some(self.child_token(t, at)),
            _ => None,
        })
    }
}

impl SyntaxToken {
    /// The green token underneath.
    pub(crate) fn green(&self) -> &GreenToken {
        &self.green
    }

    /// The token's kind.
    pub fn kind(&self) -> SyntaxKind {
        self.green.kind()
    }

    /// The token's text.
    pub fn text(&self) -> &str {
        self.green.text()
    }

    /// Where the token is in the source.
    pub fn text_range(&self) -> TextRange {
        let start = self.place.offset;
        TextRange::new(start, start + self.green.text().len().fit::<u32>())
    }

    /// The node containing the token.
    pub fn parent(&self) -> SyntaxNode {
        self.parent.clone()
    }
}

impl SyntaxElement {
    /// The element's kind.
    pub fn kind(&self) -> SyntaxKind {
        match self {
            SyntaxElement::Node(n) => n.kind(),
            SyntaxElement::Token(t) => t.kind(),
        }
    }
}

impl fmt::Display for SyntaxNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text())
    }
}

/// The tree, one element per line: `FN_ITEM 0..12`, tokens with their text.
impl fmt::Debug for SyntaxNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn walk(n: &SyntaxNode, depth: usize, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            writeln!(
                f,
                "{:indent$}{:?} {:?}",
                "",
                n.kind(),
                n.text_range(),
                indent = depth * 2
            )?;
            for c in n.children_with_tokens() {
                match c {
                    SyntaxElement::Node(n) => walk(&n, depth + 1, f)?,
                    SyntaxElement::Token(t) => {
                        writeln!(f, "{:indent$}{t:?}", "", indent = depth * 2 + 2)?;
                    }
                }
            }
            Ok(())
        }
        walk(self, 0, f)
    }
}

impl fmt::Debug for SyntaxToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} {:?} {:?}",
            self.kind(),
            self.text_range(),
            self.text()
        )
    }
}

#[cfg(test)]
mod tests {
    use moddil_cast::Fit;

    use crate::SyntaxKind as K;

    #[test]
    fn descendants_are_in_preorder() {
        let root =
            crate::parse("fn f(a: int) -> int { g(a, 1) + 2 }\nstruct S { x: int }\n").syntax();
        let nodes = root.descendants();
        // Each node comes before the nodes inside it, and siblings in the order of the text:
        // the order a recursive walk gives.
        fn walk(n: &super::SyntaxNode, out: &mut Vec<(K, crate::TextRange)>) {
            out.push((n.kind(), n.text_range()));
            for c in n.children() {
                walk(&c, out);
            }
        }
        let mut expected = Vec::new();
        walk(&root, &mut expected);
        let found: Vec<_> = nodes.iter().map(|n| (n.kind(), n.text_range())).collect();
        assert_eq!(found, expected);
        assert_eq!(found[0].0, K::SOURCE_FILE);
        assert_eq!(found[1].0, K::FN_ITEM);
        assert_eq!(found.last().map(|(k, _)| *k), Some(K::PATH_SEGMENT));
    }

    #[test]
    fn the_child_covering_a_range_is_the_first_that_holds_it() {
        let text = "fn f(a: int) -> int { g(a, 1) + 2 }\n\nstruct S { x: int }\nfn g() {}\n";
        let root = crate::parse(text).syntax();
        let len = text.len().fit::<u32>();
        for node in root.descendants() {
            for start in 0..=len {
                for end in start..=len + 1 {
                    let range = crate::TextRange::new(start, end);
                    let first = node.children().find(|c| {
                        let held = c.text_range();
                        held.start <= start && end <= held.end
                    });
                    assert_eq!(node.child_covering(range), first, "{range:?} in {node:?}");
                }
            }
        }
    }

    #[test]
    fn a_node_is_equal_to_itself_however_it_is_reached() {
        let parse = crate::parse("fn f(a: int) -> int { g(a, 1) + 2 }\nstruct S { x: int }\n");
        let (root, again) = (parse.syntax(), parse.clone().syntax());
        let hash = |n: &super::SyntaxNode| {
            use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
            BuildHasherDefault::<DefaultHasher>::default().hash_one(n)
        };
        let (nodes, same) = (root.descendants(), again.descendants());
        for (i, a) in nodes.iter().enumerate() {
            for (j, b) in same.iter().enumerate() {
                assert_eq!(a == b, i == j, "{a:?}{b:?}");
            }
            assert_eq!(hash(a), hash(&same[i]));
            let up = a.children().next().and_then(|c| c.parent());
            assert!(up.is_none_or(|p| p == *a));
        }
        let (tokens, same) = (root.tokens(), again.tokens());
        for (i, a) in tokens.iter().enumerate() {
            for (j, b) in same.iter().enumerate() {
                assert_eq!(a == b, i == j, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn the_nodes_of_two_parses_differ() {
        let text = "fn f() {}\nfn g() {}\n";
        let (one, other) = (crate::parse(text), crate::parse(text));
        assert!(one == other);
        for (a, b) in one
            .syntax()
            .descendants()
            .iter()
            .zip(&other.syntax().descendants())
        {
            assert!(a != b, "{a:?}");
        }
        // The first's items are the joined tree's too, each a node of the tree it is reached in.
        let joined = one.followed_by(&other);
        let first = one.syntax().children().next().expect("an item");
        let in_joined = joined.syntax().children().next().expect("an item");
        assert_eq!(first.text_range(), in_joined.text_range());
        assert!(first != in_joined);
        let items: Vec<_> = joined.syntax().children().map(|n| n.text_range()).collect();
        let at = |start, end| crate::TextRange::new(start, end);
        assert_eq!(items, [at(0, 9), at(10, 19), at(20, 29), at(30, 39)]);
    }

    #[test]
    fn descendants_of_some_kinds_are_those_of_all() {
        let root = crate::parse(
            "fn f(a: int) -> int { g(a, [1, h(2)]) + 2 }\nstruct S { x: Vec<int> }\nfn g() {}\n",
        )
        .syntax();
        for wanted in [
            &[K::SOURCE_FILE][..],
            &[K::PATH_SEGMENT],
            &[K::CALL_EXPR, K::ARG],
            &[K::FN_ITEM, K::PATH, K::LITERAL],
            &[K::TEST_ITEM],
        ] {
            let all: Vec<_> = root
                .descendants()
                .into_iter()
                .filter(|n| wanted.contains(&n.kind()))
                .collect();
            let found = root.descendants_of(|k| wanted.contains(&k));
            assert_eq!(found, all, "{wanted:?}");
            for (f, a) in found.iter().zip(&all) {
                let ranges = |n: &super::SyntaxNode| -> Vec<_> {
                    n.ancestors().map(|a| (a.kind(), a.text_range())).collect()
                };
                assert_eq!(ranges(f), ranges(a));
            }
        }
        let inner = root.descendants_of(|k| k == K::BLOCK).remove(0);
        let calls = inner.descendants_of(|k| k == K::CALL_EXPR);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].to_string(), "h(2)");
    }
}

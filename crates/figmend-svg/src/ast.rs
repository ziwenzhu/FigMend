use std::collections::HashSet;
use std::fmt;
use std::io::Cursor;
use std::str::FromStr;

use quick_xml::Writer;
use quick_xml::events::{BytesEnd, BytesStart, BytesText, Event};
use roxmltree::{Document, Node, NodeType, ParsingOptions};
use serde::{Deserialize, Serialize};
use svgtypes::ViewBox;

use crate::error::{Result, SvgError};
use crate::style::{extract_referenced_ids, length_to_px};

pub const SVG_NS: &str = "http://www.w3.org/2000/svg";
pub const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
pub const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// Parsed SVG `viewBox` rectangle in user units.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct ViewBoxRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl ViewBoxRect {
    /// Area in user-space square units.
    pub fn area(self) -> f64 {
        (self.width.max(0.0)) * (self.height.max(0.0))
    }

    /// Returns `true` if `(rx, ry, rw, rh)` covers at least `min_coverage` (e.g. `0.98`)
    /// of this `ViewBoxRect`.
    pub fn is_covered_by(self, rx: f64, ry: f64, rw: f64, rh: f64, min_coverage: f64) -> bool {
        let vb_area = self.area();
        if vb_area <= 1e-9 || rw <= 0.0 || rh <= 0.0 {
            return false;
        }
        let ix0 = self.x.max(rx);
        let iy0 = self.y.max(ry);
        let ix1 = (self.x + self.width).min(rx + rw);
        let iy1 = (self.y + self.height).min(ry + rh);
        let iw = (ix1 - ix0).max(0.0);
        let ih = (iy1 - iy0).max(0.0);
        (iw * ih) / vb_area >= min_coverage
    }
}

/// An XML attribute on an [`SvgElement`], preserving order and exact name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvgAttr {
    pub name: String,
    pub value: String,
}

/// A mutable, owned SVG/XML element node that preserves live `<text>` and `<tspan>` elements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SvgElement {
    /// Qualified tag name (e.g. `"svg"`, `"g"`, `"text"`, `"tspan"`, `"path"`, `"sodipodi:namedview"`).
    pub tag: String,
    /// Optional XML namespace URI from the source document.
    pub namespace: Option<String>,
    /// Ordered attributes on this element.
    pub attrs: Vec<SvgAttr>,
    /// Child nodes in document order.
    pub children: Vec<SvgNode>,
}

/// A node inside [`SvgDocument`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SvgNode {
    Element(SvgElement),
    Text(String),
    Comment(String),
}

/// Mutable owned representation of an SVG document.
///
/// Unlike `usvg::Tree`, this AST preserves live `<text>`, `<tspan>`, `<g>`, `<defs>`,
/// primitive shapes, and custom attributes for lossless Illustrator / VectorCraft import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SvgDocument {
    pub root: SvgElement,
    pub top_comments: Vec<String>,
    pub processing_instructions_count: usize,
    pub has_doctype: bool,
}

impl SvgElement {
    /// Creates a new empty `SvgElement` in the SVG namespace.
    pub fn new(tag: impl Into<String>) -> Self {
        Self {
            tag: tag.into(),
            namespace: Some(SVG_NS.to_string()),
            attrs: Vec::new(),
            children: Vec::new(),
        }
    }

    /// Returns the namespace prefix before `:`, if present.
    pub fn prefix(&self) -> Option<&str> {
        self.tag.split_once(':').map(|(p, _)| p)
    }

    /// Returns the local tag name after `:`, or the whole tag name.
    pub fn local_name(&self) -> &str {
        self.tag
            .split_once(':')
            .map_or(self.tag.as_str(), |(_, l)| l)
    }

    /// Returns `true` if this element is in the SVG (or default) namespace with `local_name == expected`.
    pub fn is_svg_tag(&self, expected: &str) -> bool {
        let in_svg_ns = match self.namespace.as_deref() {
            None | Some(SVG_NS) => self.prefix().is_none(),
            Some(_) => false,
        };
        in_svg_ns && self.tag == expected
    }

    /// Returns `true` if this element belongs to a foreign non-SVG XML namespace
    /// (such as Inkscape, Sodipodi, RDF, Dublin Core, Sketch, or Illustrator metadata).
    pub fn is_foreign_namespace(&self) -> bool {
        match self.namespace.as_deref() {
            None | Some(SVG_NS) => self.prefix().is_some(),
            Some(_) => true,
        }
    }

    /// Gets the value of attribute `name`, if present.
    pub fn get_attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|a| a.name == name)
            .map(|a| a.value.as_str())
    }

    /// Gets `href` or `xlink:href`, whichever is present.
    pub fn get_href(&self) -> Option<&str> {
        self.get_attr("href")
            .or_else(|| self.get_attr("xlink:href"))
    }

    /// Returns `true` if attribute `name` exists.
    pub fn has_attr(&self, name: &str) -> bool {
        self.attrs.iter().any(|a| a.name == name)
    }

    /// Inserts or updates attribute `name` in place.
    pub fn set_attr(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        let value = value.into();
        if let Some(existing) = self.attrs.iter_mut().find(|a| a.name == name) {
            existing.value = value;
        } else {
            self.attrs.push(SvgAttr { name, value });
        }
    }

    /// Removes attribute `name` and returns its old value if found.
    pub fn remove_attr(&mut self, name: &str) -> Option<String> {
        let pos = self.attrs.iter().position(|a| a.name == name)?;
        Some(self.attrs.remove(pos).value)
    }

    /// Concatenates all descendant text content inside this element.
    pub fn text_content(&self) -> String {
        let mut buf = String::new();
        self.collect_text(&mut buf);
        buf
    }

    fn collect_text(&self, buf: &mut String) {
        for child in &self.children {
            match child {
                SvgNode::Text(t) => buf.push_str(t),
                SvgNode::Element(el) => el.collect_text(buf),
                SvgNode::Comment(_) => {}
            }
        }
    }

    /// Counts all AST nodes (`Element`, `Text`, `Comment`) rooted at this element.
    pub fn node_count(&self) -> usize {
        1 + self
            .children
            .iter()
            .map(|c| match c {
                SvgNode::Element(el) => el.node_count(),
                SvgNode::Text(_) | SvgNode::Comment(_) => 1,
            })
            .sum::<usize>()
    }

    /// Counts all `Element` nodes rooted at this element.
    pub fn element_count(&self) -> usize {
        1 + self
            .children
            .iter()
            .map(|c| match c {
                SvgNode::Element(el) => el.element_count(),
                SvgNode::Text(_) | SvgNode::Comment(_) => 0,
            })
            .sum::<usize>()
    }

    /// Counts live `<text>` elements rooted at this element.
    pub fn live_text_count(&self) -> usize {
        let here = usize::from(self.is_svg_tag("text"));
        here + self
            .children
            .iter()
            .map(|c| match c {
                SvgNode::Element(el) => el.live_text_count(),
                _ => 0,
            })
            .sum::<usize>()
    }

    /// Counts `<tspan>` elements rooted at this element.
    pub fn tspan_count(&self) -> usize {
        let here = usize::from(self.is_svg_tag("tspan"));
        here + self
            .children
            .iter()
            .map(|c| match c {
                SvgNode::Element(el) => el.tspan_count(),
                _ => 0,
            })
            .sum::<usize>()
    }

    /// Counts `<path>` elements rooted at this element.
    pub fn path_count(&self) -> usize {
        let here = usize::from(self.is_svg_tag("path"));
        here + self
            .children
            .iter()
            .map(|c| match c {
                SvgNode::Element(el) => el.path_count(),
                _ => 0,
            })
            .sum::<usize>()
    }

    /// Returns `true` if any attribute on this element or its descendants uses `xlink:*`.
    pub fn uses_xlink_prefix(&self) -> bool {
        if self.attrs.iter().any(|a| a.name.starts_with("xlink:")) {
            return true;
        }
        self.children.iter().any(|c| match c {
            SvgNode::Element(el) => el.uses_xlink_prefix(),
            _ => false,
        })
    }
}

impl SvgDocument {
    /// Parses an SVG string into a mutable `SvgDocument` while keeping `<text>` and `<tspan>` live.
    pub fn parse(svg_data: &str) -> Result<Self> {
        let has_doctype = svg_data.contains("<!DOCTYPE") || svg_data.contains("<!doctype");
        // The XML parser itself recurses per element, so nesting is bounded on the raw text
        // before it runs; the tree walk further down is a second line of defence.
        let raw_depth = max_tag_nesting(svg_data);
        if raw_depth > MAX_SVG_ELEMENT_DEPTH {
            return Err(SvgError::TooDeep {
                depth: raw_depth,
                limit: MAX_SVG_ELEMENT_DEPTH,
            });
        }
        let doc = Document::parse_with_options(
            svg_data,
            ParsingOptions {
                allow_dtd: true,
                ..Default::default()
            },
        )?;

        let root_node = doc.root_element();
        if root_node.tag_name().name() != "svg" {
            return Err(SvgError::MissingRootSvg);
        }

        let mut top_comments = Vec::new();
        let mut pi_count = 0usize;
        for node in doc.root().children() {
            match node.node_type() {
                NodeType::Comment => {
                    if let Some(c) = node.text() {
                        top_comments.push(c.to_string());
                    }
                }
                NodeType::PI => {
                    pi_count += 1;
                }
                _ => {}
            }
        }
        for node in root_node.descendants() {
            if node.node_type() == NodeType::PI {
                pi_count += 1;
            }
        }

        // Every later pass recurses over the tree, so depth is bounded here, once, with an
        // explicit stack (a deeply nested file would otherwise overflow the thread stack and
        // take the whole MCP server down with it).
        let mut deepest = 0usize;
        let mut stack = vec![(root_node, 1usize)];
        while let Some((node, depth)) = stack.pop() {
            deepest = deepest.max(depth);
            if deepest > MAX_SVG_ELEMENT_DEPTH {
                return Err(SvgError::TooDeep {
                    depth: deepest,
                    limit: MAX_SVG_ELEMENT_DEPTH,
                });
            }
            stack.extend(
                node.children()
                    .filter(Node::is_element)
                    .map(|child| (child, depth + 1)),
            );
        }

        let root = parse_element(root_node, false);
        Ok(Self {
            root,
            top_comments,
            processing_instructions_count: pi_count,
            has_doctype,
        })
    }

    /// Total AST node count (elements, text nodes, comments, and processing instructions).
    pub fn node_count(&self) -> usize {
        self.root.node_count()
            + self.top_comments.len()
            + self.processing_instructions_count
            + usize::from(self.has_doctype)
    }

    /// Total element count in the SVG tree.
    pub fn element_count(&self) -> usize {
        self.root.element_count()
    }

    /// Number of live `<text>` elements in the SVG tree.
    pub fn live_text_count(&self) -> usize {
        self.root.live_text_count()
    }

    /// Number of `<tspan>` elements in the SVG tree.
    pub fn tspan_count(&self) -> usize {
        self.root.tspan_count()
    }

    /// Number of `<path>` elements in the SVG tree.
    pub fn path_count(&self) -> usize {
        self.root.path_count()
    }

    /// Resolves the root `viewBox` or falls back to `(0, 0, width, height)` in CSS px.
    pub fn resolve_viewbox(&self) -> Option<ViewBoxRect> {
        if let Some(vb_raw) = self.root.get_attr("viewBox")
            && let Ok(vb) = ViewBox::from_str(vb_raw)
        {
            return Some(ViewBoxRect {
                x: vb.x,
                y: vb.y,
                width: vb.w,
                height: vb.h,
            });
        }
        let w = self
            .root
            .get_attr("width")
            .and_then(|s| length_to_px(s, None))?;
        let h = self
            .root
            .get_attr("height")
            .and_then(|s| length_to_px(s, None))?;
        if w > 0.0 && h > 0.0 {
            Some(ViewBoxRect {
                x: 0.0,
                y: 0.0,
                width: w,
                height: h,
            })
        } else {
            None
        }
    }

    /// Collects all element IDs referenced anywhere in the document via `url(#id)` or `href="#id"`
    /// (outside of an element's own `id` attribute).
    pub fn collect_referenced_ids(&self) -> HashSet<String> {
        let mut refs = HashSet::new();
        collect_refs_recursive(&self.root, &mut refs);
        refs
    }

    /// Serializes the SVG AST to clean, formatted UTF-8 XML while keeping `<text>`/`<tspan>`
    /// whitespace strictly intact (never injecting indentation inside text elements).
    pub fn to_xml_string(&self) -> Result<String> {
        let mut writer = Writer::new(Cursor::new(Vec::with_capacity(2048)));

        for comment in &self.top_comments {
            writer.write_event(Event::Comment(BytesText::new(comment)))?;
            writer.get_mut().get_mut().push(b'\n');
        }

        let mut root_clone_needed = false;
        let has_xmlns = self.root.has_attr("xmlns");
        let needs_xlink = self.root.uses_xlink_prefix() && !self.root.has_attr("xmlns:xlink");
        if !has_xmlns || needs_xlink {
            root_clone_needed = true;
        }

        if root_clone_needed {
            let mut patched = self.root.clone();
            if !has_xmlns {
                patched.attrs.insert(
                    0,
                    SvgAttr {
                        name: "xmlns".to_string(),
                        value: SVG_NS.to_string(),
                    },
                );
            }
            if needs_xlink {
                let insert_idx = usize::from(patched.has_attr("xmlns"));
                patched.attrs.insert(
                    insert_idx,
                    SvgAttr {
                        name: "xmlns:xlink".to_string(),
                        value: XLINK_NS.to_string(),
                    },
                );
            }
            write_element(&mut writer, &patched, 0, false)?;
        } else {
            write_element(&mut writer, &self.root, 0, false)?;
        }

        let bytes = writer.into_inner().into_inner();
        Ok(String::from_utf8(bytes)?)
    }
}

impl fmt::Display for SvgDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.to_xml_string() {
            Ok(s) => f.write_str(&s),
            Err(_) => Err(fmt::Error),
        }
    }
}

fn collect_refs_recursive(el: &SvgElement, refs: &mut HashSet<String>) {
    for attr in &el.attrs {
        if attr.name == "id" {
            continue;
        }
        extract_referenced_ids(&attr.value, refs);
    }
    if el.is_svg_tag("style") {
        let css = el.text_content();
        extract_referenced_ids(&css, refs);
    }
    for child in &el.children {
        if let SvgNode::Element(child_el) = child {
            collect_refs_recursive(child_el, refs);
        }
    }
}

fn is_whitespace_sensitive_tag(local_name: &str) -> bool {
    matches!(
        local_name,
        "text" | "tspan" | "textPath" | "tref" | "style" | "title" | "desc"
    )
}

/// Deepest open-tag nesting in raw XML text, found with a flat scan (no recursion, no
/// allocation). Comments, CDATA, processing instructions and declarations are skipped, and
/// quoted attribute values may contain `>`. It only has to be right for well-formed input:
/// anything else is rejected by the real parser afterwards.
fn max_tag_nesting(xml: &str) -> usize {
    let bytes = xml.as_bytes();
    let (mut i, mut depth, mut deepest) = (0usize, 0usize, 0usize);
    let skip_past = |from: usize, end: &[u8]| -> usize {
        bytes[from..]
            .windows(end.len())
            .position(|w| w == end)
            .map_or(bytes.len(), |p| from + p + end.len())
    };
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &bytes[i..];
        if rest.starts_with(b"<!--") {
            i = skip_past(i + 4, b"-->");
        } else if rest.starts_with(b"<![CDATA[") {
            i = skip_past(i + 9, b"]]>");
        } else if rest.starts_with(b"<?") {
            i = skip_past(i + 2, b"?>");
        } else if rest.starts_with(b"<!") {
            // DOCTYPE and friends; an internal subset is closed by `]>`.
            let has_subset = rest.iter().take_while(|&&b| b != b'>').any(|&b| b == b'[');
            i = if has_subset {
                skip_past(i + 2, b"]>")
            } else {
                skip_past(i + 2, b">")
            };
        } else if rest.starts_with(b"</") {
            depth = depth.saturating_sub(1);
            i = skip_past(i + 2, b">");
        } else {
            // Start tag: find its `>` outside quotes.
            let mut j = i + 1;
            let mut quote: Option<u8> = None;
            while j < bytes.len() {
                match (quote, bytes[j]) {
                    (Some(q), b) if b == q => quote = None,
                    (None, b'"' | b'\'') => quote = Some(bytes[j]),
                    (None, b'>') => break,
                    _ => {}
                }
                j += 1;
            }
            let self_closing = j > i && j < bytes.len() && bytes[j - 1] == b'/';
            if !self_closing {
                depth += 1;
                deepest = deepest.max(depth);
            }
            i = j + 1;
        }
    }
    deepest
}

/// Deepest element nesting accepted by [`SvgDocument::parse`]. Real figures stay far below it.
pub const MAX_SVG_ELEMENT_DEPTH: usize = 256;

fn parse_element(node: Node<'_, '_>, in_text_context: bool) -> SvgElement {
    let ns_uri = node.tag_name().namespace();
    let local = node.tag_name().name();
    let tag = match ns_uri {
        None | Some(SVG_NS) => local.to_string(),
        Some(uri) => {
            if let Some(prefix) = node.lookup_prefix(uri).filter(|p| !p.is_empty()) {
                format!("{prefix}:{local}")
            } else {
                local.to_string()
            }
        }
    };

    let mut attrs = Vec::new();

    // Preserve namespace declarations declared directly on the root `<svg>` (or newly introduced).
    if node.parent_element().is_none() {
        for ns in node.namespaces() {
            match ns.name() {
                None => {
                    attrs.push(SvgAttr {
                        name: "xmlns".to_string(),
                        value: ns.uri().to_string(),
                    });
                }
                Some("xml") => {}
                Some(prefix) => {
                    attrs.push(SvgAttr {
                        name: format!("xmlns:{prefix}"),
                        value: ns.uri().to_string(),
                    });
                }
            }
        }
    }

    for attr in node.attributes() {
        let qname = match attr.namespace() {
            None => attr.name().to_string(),
            Some(XML_NS) => format!("xml:{}", attr.name()),
            Some(XLINK_NS) => format!("xlink:{}", attr.name()),
            Some(uri) => {
                if let Some(prefix) = node.lookup_prefix(uri).filter(|p| !p.is_empty()) {
                    format!("{prefix}:{}", attr.name())
                } else {
                    attr.name().to_string()
                }
            }
        };
        attrs.push(SvgAttr {
            name: qname,
            value: attr.value().to_string(),
        });
    }

    let preserve_ws = in_text_context
        || is_whitespace_sensitive_tag(local)
        || attrs
            .iter()
            .any(|a| a.name == "xml:space" && a.value == "preserve");

    let mut children = Vec::new();
    for child in node.children() {
        match child.node_type() {
            NodeType::Element => {
                children.push(SvgNode::Element(parse_element(child, preserve_ws)));
            }
            NodeType::Text => {
                if let Some(t) = child.text() {
                    if preserve_ws {
                        if !t.is_empty() {
                            children.push(SvgNode::Text(t.to_string()));
                        }
                    } else if !t.trim().is_empty() {
                        children.push(SvgNode::Text(t.to_string()));
                    }
                }
            }
            NodeType::Comment => {
                if let Some(c) = child.text() {
                    children.push(SvgNode::Comment(c.to_string()));
                }
            }
            NodeType::Root | NodeType::PI => {}
        }
    }

    SvgElement {
        tag,
        namespace: ns_uri.map(str::to_string),
        attrs,
        children,
    }
}

fn write_indent(writer: &mut Writer<Cursor<Vec<u8>>>, depth: usize) {
    let buf = writer.get_mut().get_mut();
    for _ in 0..depth {
        buf.extend_from_slice(b"  ");
    }
}

fn write_element(
    writer: &mut Writer<Cursor<Vec<u8>>>,
    el: &SvgElement,
    depth: usize,
    inline_mode: bool,
) -> Result<()> {
    if !inline_mode && depth > 0 {
        writer.get_mut().get_mut().push(b'\n');
        write_indent(writer, depth);
    }

    let mut start = BytesStart::new(el.tag.as_str());
    for attr in &el.attrs {
        start.push_attribute((attr.name.as_str(), attr.value.as_str()));
    }

    if el.children.is_empty() {
        writer.write_event(Event::Empty(start))?;
        return Ok(());
    }

    writer.write_event(Event::Start(start))?;

    let child_inline = inline_mode
        || is_whitespace_sensitive_tag(el.local_name())
        || el.children.iter().any(|c| matches!(c, SvgNode::Text(_)))
        || el.get_attr("xml:space").is_some_and(|v| v == "preserve");

    for child in &el.children {
        match child {
            SvgNode::Element(child_el) => {
                write_element(writer, child_el, depth + 1, child_inline)?;
            }
            SvgNode::Text(t) => {
                writer.write_event(Event::Text(BytesText::new(t)))?;
            }
            SvgNode::Comment(c) => {
                if !child_inline {
                    writer.get_mut().get_mut().push(b'\n');
                    write_indent(writer, depth + 1);
                }
                writer.write_event(Event::Comment(BytesText::new(c)))?;
            }
        }
    }

    if !child_inline {
        writer.get_mut().get_mut().push(b'\n');
        write_indent(writer, depth);
    }
    writer.write_event(Event::End(BytesEnd::new(el.tag.as_str())))?;
    Ok(())
}

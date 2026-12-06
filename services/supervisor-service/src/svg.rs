//! Uploaded SVG logos are re-serialized through an element and attribute
//! allowlist: no scripts, event handlers, foreign content, DTDs/entities or
//! references outside the document.
use crate::Error;
use http::StatusCode;
use xmlparser::{ElementEnd, Token, Tokenizer};

const ELEMENTS: &[&str] = &[
    "svg",
    "g",
    "defs",
    "symbol",
    "use",
    "title",
    "desc",
    "path",
    "rect",
    "circle",
    "ellipse",
    "line",
    "polyline",
    "polygon",
    "text",
    "tspan",
    "textPath",
    "linearGradient",
    "radialGradient",
    "stop",
    "clipPath",
    "mask",
    "pattern",
    "marker",
    "filter",
    "feGaussianBlur",
    "feOffset",
    "feBlend",
    "feFlood",
    "feComposite",
    "feMerge",
    "feMergeNode",
    "feColorMatrix",
];
const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";

fn invalid(detail: &str) -> Error {
    Error::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_argument", detail)
}

pub fn sanitize(input: &str) -> Result<String, Error> {
    let mut out = String::with_capacity(input.len());
    // (qualified name, kept) for every open element.
    let mut stack: Vec<(String, bool)> = Vec::new();
    let mut root_seen = false;
    let mut pending: Option<bool> = None;
    for token in Tokenizer::from(input) {
        let token = token.map_err(|_| invalid("Logo is not well-formed SVG"))?;
        match token {
            Token::DtdStart { .. } | Token::EmptyDtd { .. } | Token::EntityDeclaration { .. } => {
                return Err(invalid("SVG logos must not contain a DTD or entities"));
            }
            Token::Declaration { .. }
            | Token::ProcessingInstruction { .. }
            | Token::Comment { .. }
            | Token::DtdEnd { .. }
            | Token::Cdata { .. } => {}
            Token::ElementStart { prefix, local, .. } => {
                let parent_kept = stack.last().is_none_or(|(_, kept)| *kept);
                if stack.is_empty() {
                    if root_seen || !prefix.as_str().is_empty() || local.as_str() != "svg" {
                        return Err(invalid("The document root must be a single <svg> element"));
                    }
                    root_seen = true;
                }
                let kept =
                    parent_kept && prefix.as_str().is_empty() && ELEMENTS.contains(&local.as_str());
                if kept {
                    out.push('<');
                    out.push_str(local.as_str());
                    if stack.is_empty() {
                        out.push_str(" xmlns=\"");
                        out.push_str(SVG_NS);
                        out.push_str("\" xmlns:xlink=\"");
                        out.push_str(XLINK_NS);
                        out.push('"');
                    }
                }
                stack.push((local.as_str().to_owned(), kept));
                pending = Some(kept);
            }
            Token::Attribute {
                prefix,
                local,
                value,
                ..
            } => {
                if pending != Some(true) {
                    continue;
                }
                let decoded = decode(value.as_str())?;
                if let Some(name) = attribute(prefix.as_str(), local.as_str(), &decoded) {
                    out.push(' ');
                    out.push_str(&name);
                    out.push_str("=\"");
                    escape(&decoded, &mut out);
                    out.push('"');
                }
            }
            Token::ElementEnd { end, .. } => match end {
                ElementEnd::Open => {
                    if pending.take() == Some(true) {
                        out.push('>');
                    }
                }
                ElementEnd::Empty => {
                    pending = None;
                    if let Some((_, true)) = stack.pop() {
                        out.push_str("/>");
                    }
                }
                ElementEnd::Close(_, local) => {
                    let (name, kept) = stack
                        .pop()
                        .ok_or_else(|| invalid("Logo is not well-formed SVG"))?;
                    if name != local.as_str() {
                        return Err(invalid("Logo is not well-formed SVG"));
                    }
                    if kept {
                        out.push_str("</");
                        out.push_str(&name);
                        out.push('>');
                    }
                }
            },
            Token::Text { text } => {
                if stack.last().is_some_and(|(_, kept)| *kept) {
                    escape(&decode(text.as_str())?, &mut out);
                } else if stack.is_empty() && !text.as_str().trim().is_empty() {
                    return Err(invalid("Text outside the <svg> element"));
                }
            }
        }
    }
    if !root_seen || !stack.is_empty() {
        return Err(invalid("Logo is not a complete SVG document"));
    }
    Ok(out)
}

/// Returns the attribute name to emit, or `None` to drop it.
fn attribute(prefix: &str, local: &str, value: &str) -> Option<String> {
    let lower = local.to_ascii_lowercase();
    if lower.starts_with("on") || prefix == "xmlns" || (prefix.is_empty() && local == "xmlns") {
        return None;
    }
    let compact: String = value
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    if compact.contains("javascript:")
        || compact.contains("data:")
        || compact.contains("@import")
        || compact.contains("expression(")
    {
        return None;
    }
    // Every url(...) must be a same-document fragment.
    if compact
        .split("url(")
        .skip(1)
        .any(|rest| !rest.trim_start_matches(['"', '\'']).starts_with('#'))
    {
        return None;
    }
    match (prefix, local) {
        ("" | "xlink", "href") => compact.starts_with('#').then(|| {
            if prefix.is_empty() {
                "href".to_owned()
            } else {
                "xlink:href".to_owned()
            }
        }),
        ("xml", "space" | "lang") => Some(format!("xml:{local}")),
        ("", _)
            if local
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b)) =>
        {
            Some(local.to_owned())
        }
        _ => None,
    }
}

fn decode(raw: &str) -> Result<String, Error> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        let end = tail
            .find(';')
            .ok_or_else(|| invalid("Unterminated character reference"))?;
        let entity = &tail[..end];
        let decoded = match entity {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "quot" => '"',
            "apos" => '\'',
            _ => {
                let code = if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).ok()
                } else {
                    entity.strip_prefix('#').and_then(|d| d.parse().ok())
                };
                code.and_then(char::from_u32)
                    .ok_or_else(|| invalid("Unknown entity reference"))?
            }
        };
        out.push(decoded);
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn escape(value: &str, out: &mut String) {
    for c in value.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() && !matches!(c, '\n' | '\t' | '\r') => {}
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize;

    #[test]
    fn keeps_shapes_and_drops_active_content() -> Result<(), crate::Error> {
        let input = r##"<?xml version="1.0"?><!-- c --><svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 10 10" onload="alert(1)">
<script>alert(1)</script><style>@import url(https://x)</style>
<defs><linearGradient id="g"><stop offset="0" stop-color="#fff"/></linearGradient></defs>
<rect width="10" height="10" fill="url(#g)" style="fill:url(https://evil/x)"/>
<a href="https://evil"><circle r="1"/></a><foreignObject><div>x</div></foreignObject>
<use xlink:href="#g"/><use href="https://evil/s.svg#a"/><image href="data:image/png;base64,AA"/>
<text x="1">A &amp; B &#106;</text><path d="M0 0" fill="&#106;avascript:alert(1)"/></svg>"##;
        let out = sanitize(input)?;
        for forbidden in [
            "script",
            "onload",
            "style",
            "https://",
            "foreignObject",
            "<a",
            "<image",
            "javascript",
            "<div",
        ] {
            assert!(!out.contains(forbidden), "{forbidden} in {out}");
        }
        assert!(out.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(out.contains("fill=\"url(#g)\""));
        assert!(out.contains("<use xlink:href=\"#g\"/>"));
        assert!(out.contains("A &amp; B j</text>"));
        assert!(out.ends_with("</svg>"));
        Ok(())
    }

    #[test]
    fn rejects_dtds_entities_and_non_svg_roots() {
        for bad in [
            r#"<!DOCTYPE svg [<!ENTITY x "y">]><svg>&x;</svg>"#,
            "<html><svg/></html>",
            "<svg><g></svg>",
            "<svg/><svg/>",
            "<svg>&unknown;</svg>",
            "not xml",
        ] {
            assert!(sanitize(bad).is_err(), "{bad}");
        }
    }
}

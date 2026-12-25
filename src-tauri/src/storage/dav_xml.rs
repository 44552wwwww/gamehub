//! 专用于 WebDAV `multistatus` 的最小 XML 解析器。
//!
//! 不新增 XML 依赖，也不接受 DTD/外部实体。它只构建有小上限的元素树，忽略
//! 属性与命名空间 URI、按 local name 识别 DAV 属性；任何结构错误都映射为
//! 不可重试的 `INVALID_DAV_RESPONSE`。

use crate::storage::error::{StorageError, StorageResult};

pub(crate) const MAX_DAV_XML_BYTES: usize = 8 * 1024 * 1024;
const MAX_DAV_DEPTH: usize = 64;
const MAX_DAV_NODES: usize = 200_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DavResource {
    pub href: String,
    pub collection: bool,
    pub length: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// None 表示至少有一个成功属性响应；Some(code) 表示该资源在 multistatus
    /// 中被明确标为失败（例如 404）。
    pub status: Option<u16>,
}

fn invalid_response() -> StorageError {
    StorageError::non_retryable(
        "INVALID_DAV_RESPONSE",
        "网盘返回的 WebDAV multistatus XML 无法解析",
    )
}

#[derive(Debug)]
struct Node {
    name: String,
    text: String,
    children: Vec<Node>,
}

fn local_name(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn parse_status_code(value: &str) -> Option<u16> {
    let mut parts = value.split_whitespace();
    let version = parts.next()?;
    if !version.starts_with("HTTP/") {
        return None;
    }
    let code = parts.next()?.parse::<u16>().ok()?;
    if (100..=599).contains(&code) {
        Some(code)
    } else {
        None
    }
}

fn decode_entities(text: &str) -> StorageResult<String> {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(ampersand) = rest.find('&') {
        output.push_str(&rest[..ampersand]);
        let after = &rest[ampersand + 1..];
        let semicolon = after.find(';').ok_or_else(invalid_response)?;
        if semicolon == 0 || semicolon > 32 {
            return Err(invalid_response());
        }
        let entity = &after[..semicolon];
        let decoded = match entity {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                let value =
                    u32::from_str_radix(&entity[2..], 16).map_err(|_| invalid_response())?;
                char::from_u32(value).ok_or_else(invalid_response)?
            }
            _ if entity.starts_with('#') => {
                let value = entity[1..].parse::<u32>().map_err(|_| invalid_response())?;
                char::from_u32(value).ok_or_else(invalid_response)?
            }
            _ => return Err(invalid_response()),
        };
        if decoded == '\0' {
            return Err(invalid_response());
        }
        output.push(decoded);
        rest = &after[semicolon + 1..];
    }
    output.push_str(rest);
    Ok(output)
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|character| {
            !character.is_control()
                && !character.is_whitespace()
                && !matches!(character, '<' | '>' | '/' | '&' | '=' | '"' | '\'')
        })
        && !local_name(name).is_empty()
}

fn find_tag_end(input: &str, from: usize) -> StorageResult<usize> {
    let bytes = input.as_bytes();
    let mut quote: Option<u8> = None;
    let mut index = from;
    while index < bytes.len() {
        let byte = bytes[index];
        if let Some(active) = quote {
            if byte == active {
                quote = None;
            }
        } else {
            match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'>' => return Ok(index),
                b'<' => return Err(invalid_response()),
                _ => {}
            }
        }
        index += 1;
    }
    Err(invalid_response())
}

fn attach(node: Node, stack: &mut [Node], roots: &mut Vec<Node>) {
    match stack.last_mut() {
        Some(parent) => parent.children.push(node),
        None => roots.push(node),
    }
}

fn parse_xml_nodes(input: &str) -> StorageResult<Vec<Node>> {
    if input.len() > MAX_DAV_XML_BYTES {
        return Err(StorageError::non_retryable(
            "DAV_RESPONSE_TOO_LARGE",
            "网盘返回的 WebDAV 属性响应超过大小上限",
        ));
    }
    let bytes = input.as_bytes();
    let mut roots = Vec::new();
    let mut stack: Vec<Node> = Vec::new();
    let mut node_count = 0usize;
    let mut pos = 0usize;

    while pos < bytes.len() {
        if bytes[pos] != b'<' {
            let end = input[pos..]
                .find('<')
                .map(|offset| pos + offset)
                .unwrap_or(input.len());
            let decoded = decode_entities(&input[pos..end])?;
            if let Some(current) = stack.last_mut() {
                current.text.push_str(&decoded);
            } else if !decoded.trim().is_empty() {
                return Err(invalid_response());
            }
            pos = end;
        } else if input[pos..].starts_with("<!--") {
            let end = input[pos + 4..]
                .find("-->")
                .map(|offset| pos + 4 + offset)
                .ok_or_else(invalid_response)?;
            pos = end + 3;
        } else if input[pos..].starts_with("<![CDATA[") {
            let end = input[pos + 9..]
                .find("]]>")
                .map(|offset| pos + 9 + offset)
                .ok_or_else(invalid_response)?;
            let text = &input[pos + 9..end];
            if let Some(current) = stack.last_mut() {
                current.text.push_str(text);
            } else if !text.trim().is_empty() {
                return Err(invalid_response());
            }
            pos = end + 3;
        } else if input[pos..].starts_with("<?") {
            let end = input[pos + 2..]
                .find("?>")
                .map(|offset| pos + 2 + offset)
                .ok_or_else(invalid_response)?;
            pos = end + 2;
        } else if input[pos..].starts_with("<!") {
            // 明确拒绝 DOCTYPE / 实体声明，杜绝 XML 实体把响应体放大。
            return Err(invalid_response());
        } else if input[pos..].starts_with("</") {
            let end = input[pos + 2..]
                .find('>')
                .map(|offset| pos + 2 + offset)
                .ok_or_else(invalid_response)?;
            let name = input[pos + 2..end].trim();
            let node = stack.pop().ok_or_else(invalid_response)?;
            if local_name(&node.name) != local_name(name) {
                return Err(invalid_response());
            }
            attach(node, &mut stack, &mut roots);
            pos = end + 1;
        } else {
            let tag_end = find_tag_end(input, pos + 1)?;
            let mut inner = &input[pos + 1..tag_end];
            let self_closing = inner.trim_end().ends_with('/');
            if self_closing {
                inner = inner.trim_end();
                inner = &inner[..inner.len() - 1];
            }
            let name_end = inner
                .find(|character: char| character.is_ascii_whitespace())
                .unwrap_or(inner.len());
            let name = &inner[..name_end];
            if !valid_name(name) {
                return Err(invalid_response());
            }
            node_count += 1;
            if node_count > MAX_DAV_NODES {
                return Err(invalid_response());
            }
            let node = Node {
                name: name.to_owned(),
                text: String::new(),
                children: Vec::new(),
            };
            if self_closing {
                attach(node, &mut stack, &mut roots);
            } else {
                if stack.len() >= MAX_DAV_DEPTH {
                    return Err(invalid_response());
                }
                stack.push(node);
            }
            pos = tag_end + 1;
        }
    }

    if !stack.is_empty() || roots.is_empty() {
        return Err(invalid_response());
    }
    Ok(roots)
}

fn direct_child<'a>(node: &'a Node, name: &str) -> Option<&'a Node> {
    node.children
        .iter()
        .find(|child| local_name(&child.name) == name)
}

fn apply_prop(prop: &Node, resource: &mut DavResource) -> StorageResult<()> {
    for child in &prop.children {
        match local_name(&child.name) {
            "resourcetype" => {
                if child
                    .children
                    .iter()
                    .any(|nested| local_name(&nested.name) == "collection")
                {
                    resource.collection = true;
                }
            }
            "getcontentlength" => {
                let value = child.text.trim();
                if !value.is_empty() {
                    resource.length = Some(value.parse::<u64>().map_err(|_| invalid_response())?);
                }
            }
            "getetag" => {
                let value = child.text.trim();
                if !value.is_empty() {
                    resource.etag = Some(value.to_owned());
                }
            }
            "getlastmodified" => {
                let value = child.text.trim();
                if !value.is_empty() {
                    resource.last_modified = Some(value.to_owned());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_response(node: &Node) -> StorageResult<DavResource> {
    let href = direct_child(node, "href").ok_or_else(invalid_response)?;
    let href = href.text.trim().to_owned();
    if href.is_empty() {
        return Err(invalid_response());
    }

    let mut resource = DavResource {
        href,
        ..DavResource::default()
    };

    let overall_status = match direct_child(node, "status") {
        Some(status) => Some(parse_status_code(&status.text).ok_or_else(invalid_response)?),
        None => None,
    };
    if let Some(status) = overall_status {
        if !(200..=299).contains(&status) {
            resource.status = Some(status);
            return Ok(resource);
        }
    }

    let mut saw_successful_propstat = false;
    let mut last_failure_status = None;
    for child in &node.children {
        if local_name(&child.name) != "propstat" {
            continue;
        }
        let status = match direct_child(child, "status") {
            Some(value) => parse_status_code(&value.text).ok_or_else(invalid_response)?,
            None => 200,
        };
        if (200..=299).contains(&status) {
            saw_successful_propstat = true;
            if let Some(prop) = direct_child(child, "prop") {
                apply_prop(prop, &mut resource)?;
            }
        } else {
            last_failure_status = Some(status);
        }
    }

    if !saw_successful_propstat {
        if let Some(status) = overall_status
            .filter(|status| !(200..=299).contains(status))
            .or(last_failure_status)
        {
            resource.status = Some(status);
        }
    }
    Ok(resource)
}

pub(crate) fn parse_multistatus(xml: &str) -> StorageResult<Vec<DavResource>> {
    let roots = parse_xml_nodes(xml)?;
    let root = roots
        .iter()
        .find(|node| local_name(&node.name) == "multistatus")
        .ok_or_else(invalid_response)?;
    let mut resources = Vec::new();
    for child in &root.children {
        if local_name(&child.name) == "response" {
            resources.push(parse_response(child)?);
        }
    }
    Ok(resources)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/GameHubTests/dir/</D:href>
    <D:propstat>
      <D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
  <D:response>
    <D:href>/GameHubTests/dir/a%20b.txt</D:href>
    <D:propstat>
      <D:prop>
        <D:resourcetype/>
        <D:getcontentlength>12</D:getcontentlength>
        <D:getetag>&quot;tag-&amp;-1&quot;</D:getetag>
        <D:getlastmodified>Wed, 21 Oct 2015 07:28:00 GMT</D:getlastmodified>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#;

    #[test]
    fn parses_namespaced_multistatus_properties_and_entities() {
        let resources = parse_multistatus(SAMPLE).unwrap();
        assert_eq!(resources.len(), 2);
        assert_eq!(resources[0].href, "/GameHubTests/dir/");
        assert!(resources[0].collection);
        assert_eq!(resources[0].length, None);
        assert_eq!(resources[1].href, "/GameHubTests/dir/a%20b.txt");
        assert!(!resources[1].collection);
        assert_eq!(resources[1].length, Some(12));
        assert_eq!(resources[1].etag.as_deref(), Some("\"tag-&-1\""));
        assert_eq!(
            resources[1].last_modified.as_deref(),
            Some("Wed, 21 Oct 2015 07:28:00 GMT")
        );
        assert_eq!(resources[1].status, None);
    }

    #[test]
    fn propstat_failure_status_is_preserved_for_missing_entries() {
        let xml = r#"<multistatus xmlns="DAV:"><response><href>/x</href>
          <propstat><prop><resourcetype/></prop><status>HTTP/1.1 404 Not Found</status></propstat>
        </response></multistatus>"#;
        let resources = parse_multistatus(xml).unwrap();
        assert_eq!(resources.len(), 1);
        assert_eq!(resources[0].status, Some(404));
    }

    #[test]
    fn rejects_doctype_and_malformed_xml() {
        let doctype = "<!DOCTYPE x [<!ENTITY a \"b\">]><multistatus/>";
        assert_eq!(
            parse_multistatus(doctype).unwrap_err().code(),
            "INVALID_DAV_RESPONSE"
        );
        assert_eq!(
            parse_multistatus("<multistatus><response></multistatus>")
                .unwrap_err()
                .code(),
            "INVALID_DAV_RESPONSE"
        );
        assert_eq!(
            parse_multistatus("<not-multistatus/>").unwrap_err().code(),
            "INVALID_DAV_RESPONSE"
        );
    }

    #[test]
    fn accepts_comments_cdata_single_quotes_and_numeric_entities() {
        let xml = r#"<?xml version='1.0'?><!-- c -->
        <multistatus xmlns='DAV:'><response><href><![CDATA[/a]]>&#47;b</href>
          <propstat><prop><resourcetype/><getcontentlength>7</getcontentlength></prop>
            <status>HTTP/1.1 200 OK</status></propstat>
        </response></multistatus>"#;
        let resources = parse_multistatus(xml).unwrap();
        assert_eq!(resources[0].href, "/a/b");
        assert_eq!(resources[0].length, Some(7));
    }
}

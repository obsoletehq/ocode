//! Turns a `tools/call` result into bounded text.

use serde_json::Value;

use crate::McpCallResult;

/// Cuts `text` to at most `limit` bytes on a character boundary.
pub(crate) fn cap(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    format!("{}…", &text[..floor(text, limit)])
}

fn floor(text: &str, mut index: usize) -> usize {
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Keeps the head and the tail of a long text.
fn bound(text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    let head = floor(&text, limit / 2);
    let mut tail = text.len() - limit / 2;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}\n[{} bytes omitted]\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}

/// Decoded size of base64 data.
fn decoded_len(data: &str) -> usize {
    data.trim_end_matches('=').len() * 3 / 4
}

fn mime(value: &Value) -> String {
    cap(value["mimeType"].as_str().unwrap_or("unknown type"), 100)
}

fn block(block: &Value) -> String {
    let data_len = || decoded_len(block["data"].as_str().unwrap_or_default());
    match block["type"].as_str() {
        Some("text") => block["text"].as_str().unwrap_or_default().to_string(),
        Some(kind @ ("image" | "audio")) => {
            format!("[{kind}: {}, {} bytes]", mime(block), data_len())
        }
        Some("resource_link") => format!(
            "[resource link: {} ({}{})]",
            cap(block["uri"].as_str().unwrap_or_default(), 500),
            mime(block),
            block["size"]
                .as_u64()
                .map(|size| format!(", {size} bytes"))
                .unwrap_or_default(),
        ),
        Some("resource") => {
            let resource = &block["resource"];
            let size = resource["text"].as_str().map_or_else(
                || decoded_len(resource["blob"].as_str().unwrap_or_default()),
                str::len,
            );
            format!(
                "[resource: {} ({}, {size} bytes)]",
                cap(resource["uri"].as_str().unwrap_or_default(), 500),
                mime(resource),
            )
        }
        other => format!(
            "[unsupported content: {}]",
            cap(other.unwrap_or("unknown"), 50)
        ),
    }
}

pub(crate) fn render(result: &Value, limit: usize) -> McpCallResult {
    let blocks = result["content"].as_array().map_or(&[][..], Vec::as_slice);
    let has_text = blocks.iter().any(|block| block["type"] == "text");
    let mut parts: Vec<String> = blocks.iter().map(block).collect();
    if !has_text && let Some(structured) = result.get("structuredContent") {
        parts.push(structured.to_string());
    }
    McpCallResult {
        content: bound(parts.join("\n"), limit),
        is_error: result["isError"].as_bool().unwrap_or(false),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn joins_text_and_describes_binary_content() {
        let result = render(
            &json!({"content": [
                {"type": "text", "text": "one"},
                {"type": "image", "mimeType": "image/png", "data": "AAAAAAA="},
                {"type": "audio", "mimeType": "audio/wav", "data": "AAAA"},
                {"type": "resource", "resource": {"uri": "file:///a", "mimeType": "text/plain", "text": "hello"}},
                {"type": "resource_link", "uri": "file:///b", "size": 9},
                {"type": "text", "text": "two"},
            ], "structuredContent": {"ignored": true}}),
            1000,
        );
        assert_eq!(
            result.content,
            "one\n[image: image/png, 5 bytes]\n[audio: audio/wav, 3 bytes]\n\
             [resource: file:///a (text/plain, 5 bytes)]\n\
             [resource link: file:///b (unknown type, 9 bytes)]\ntwo"
        );
        assert!(!result.is_error);
    }

    #[test]
    fn structured_content_is_used_without_text() {
        let result = render(
            &json!({"content": [], "structuredContent": {"a": 1}, "isError": true}),
            1000,
        );
        assert_eq!(result.content, r#"{"a":1}"#);
        assert!(result.is_error);
    }

    #[test]
    fn long_output_keeps_head_and_tail() {
        let text = format!("start{}end", "é".repeat(5000));
        let result = render(&json!({"content": [{"type": "text", "text": text}]}), 101);
        assert!(result.content.starts_with("start"), "{}", result.content);
        assert!(result.content.ends_with("end"));
        assert!(result.content.contains("bytes omitted"));
        assert!(result.content.len() < 150);
    }
}

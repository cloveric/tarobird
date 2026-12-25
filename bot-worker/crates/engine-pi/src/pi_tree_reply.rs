//! The reply to `get_tree`.
//!
//! Pi nests every entry inside its parent (`{ entry, children, label }`), so a
//! session without branches is one chain as deep as it is long. JavaScript
//! reads that without trouble; here a value of such depth cannot be read,
//! copied or dropped safely. The nodes are therefore kept in one list, in the
//! order of the text: a node, then everything below it, child by child. Each
//! has the index of its parent under `parent`; `children` is gone.
use tb_js::json::{ValueExt, parse};
use tb_js::{Value, json};

/// The key of the list inside the reply's data; `leafId` stays beside it.
pub const PI_TREE_NODES: &str = "nodes";

/// The nested reply of an ordinary session in the flat form.
pub(crate) fn flat_tree(mut data: Value) -> Value {
    if data.prop(PI_TREE_NODES).is_some() {
        return data;
    }
    let Some(Value::Array(roots)) = data.as_object_mut().and_then(|data| data.shift_remove("tree")) else { return data };
    let mut nodes: Vec<Value> = Vec::new();
    let mut open: Vec<(Value, Option<usize>)> = roots.into_iter().rev().map(|root| (root, None)).collect();
    while let Some((mut node, parent)) = open.pop() {
        let children = node.as_object_mut().and_then(|node| node.shift_remove("children"));
        let index = nodes.len();
        if let Some(Value::Array(children)) = children {
            open.extend(children.into_iter().rev().map(|child| (child, Some(index))));
        }
        nodes.push(with_parent(node, parent));
    }
    data[PI_TREE_NODES] = Value::Array(nodes);
    data
}

fn with_parent(mut node: Value, parent: Option<usize>) -> Value {
    if !node.is_object() {
        node = json!({});
    }
    node["parent"] = parent.map_or(Value::Null, Value::from);
    node
}

enum Open {
    /// An object; `node` is its index when it is a node of the tree.
    Object { node: Option<usize> },
    /// An array; `nodes` tells that it lists nodes, and below which one.
    Array { nodes: Option<Option<usize>> },
}

struct Part {
    parent: Option<usize>,
    /// The text of the node without what is inside its `children`.
    text: String,
    /// Where the part of the text begins that was not copied yet.
    from: usize,
}

/// Reads a `get_tree` reply that is nested too deeply for the JSON reader,
/// without recursion. `None` when the text is anything else.
pub(crate) fn parse_deep_tree_reply(line: &str) -> Option<Value> {
    // `parts[0]` is the reply itself, the others are the nodes.
    let mut parts = vec![Part { parent: None, text: String::new(), from: 0 }];
    let mut open: Vec<Open> = Vec::new();
    let mut key: Option<&str> = None;
    // The names that lead to the tree: `data`, then `tree`.
    let mut in_data = false;
    let (bytes, mut index) = (line.as_bytes(), 0);
    let mut expects_key = false;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                let start = index;
                index += 1;
                while *bytes.get(index)? != b'"' {
                    index += if bytes[index] == b'\\' { 2 } else { 1 };
                }
                if expects_key {
                    key = Some(line.get(start + 1..index)?);
                    expects_key = false;
                }
            }
            b'{' => {
                let node = match open.last() {
                    Some(Open::Array { nodes: Some(parent) }) => {
                        parts.push(Part { parent: *parent, text: String::new(), from: index });
                        Some(parts.len() - 1)
                    }
                    _ => None,
                };
                if open.len() == 1 && key == Some("data") {
                    in_data = true;
                }
                open.push(Open::Object { node });
                expects_key = true;
            }
            b'[' => {
                let list = match open.last() {
                    Some(Open::Object { node: Some(node) }) if key == Some("children") => Some(*node),
                    Some(Open::Object { node: None }) if open.len() == 2 && in_data && key == Some("tree") => Some(0),
                    _ => None,
                };
                if let Some(owner) = list {
                    let part = parts.get_mut(owner)?;
                    part.text.push_str(line.get(part.from..index)?);
                    part.text.push_str("[]");
                }
                open.push(Open::Array { nodes: list.map(|owner| (owner > 0).then_some(owner)) });
                expects_key = false;
            }
            b'}' => {
                let Some(Open::Object { node }) = open.pop() else { return None };
                if let Some(node) = node {
                    let part = parts.get_mut(node)?;
                    part.text.push_str(line.get(part.from..=index)?);
                }
                if open.len() == 1 {
                    in_data = false;
                }
                expects_key = false;
            }
            b']' => {
                let Some(Open::Array { nodes }) = open.pop() else { return None };
                if let Some(owner) = nodes {
                    parts.get_mut(owner.unwrap_or(0))?.from = index + 1;
                }
                expects_key = false;
            }
            b',' => expects_key = matches!(open.last(), Some(Open::Object { .. })),
            _ => {}
        }
        index += 1;
    }
    if !open.is_empty() || parts.len() == 1 {
        return None;
    }
    let mut parts = parts.into_iter();
    let mut reply = parts.next()?;
    reply.text.push_str(line.get(reply.from..)?);
    let mut reply = parse(&reply.text).ok()?;
    if reply.str_prop("command") != Some("get_tree") {
        return None;
    }
    let nodes: Option<Vec<Value>> = parts
        .map(|part| {
            let mut node = parse(&part.text).ok()?;
            node.as_object_mut()?.shift_remove("children");
            // The reply is not a node, so the first node has the index 0.
            Some(with_parent(node, part.parent.map(|parent| parent - 1)))
        })
        .collect();
    let data = reply.get_mut("data")?;
    data.as_object_mut()?.shift_remove("tree");
    data[PI_TREE_NODES] = Value::Array(nodes?);
    Some(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pi_rpc_protocol::{PiFrame, parse_pi_frame};

    fn reply(tree: &str) -> String {
        format!(r#"{{"id":"tb-1","type":"response","command":"get_tree","success":true,"data":{{"tree":{tree},"leafId":"x"}}}}"#)
    }

    #[test]
    fn both_readers_agree() {
        let tree = r#"[{"entry":{"id":"a","text":"\"children\":[{ \\"},"children":[{"entry":{"id":"b","children":[1]},"children":[],"label":"L"},{"entry":{"id":"c","tree":[{}]},"children":[{"entry":{"id":"d"},"children":[]}]}]},{"entry":{"id":"e"},"children":[]}]"#;
        let text = reply(tree);
        let deep = parse_deep_tree_reply(&text).unwrap();
        let mut flat = parse(&text).unwrap();
        flat["data"] = flat_tree(flat["data"].take());
        assert_eq!(deep, flat);
        let nodes = deep["data"]["nodes"].as_array().unwrap();
        let seen: Vec<_> = nodes.iter().map(|node| (node["entry"]["id"].as_str().unwrap(), node["parent"].as_u64())).collect();
        assert_eq!(seen, [("a", None), ("b", Some(0)), ("c", Some(0)), ("d", Some(2)), ("e", None)]);
    }

    #[test]
    fn reads_a_chain_of_any_depth_and_refuses_damaged_text() {
        let count = 50_000;
        let mut tree = "[".to_owned();
        for index in 0..count {
            tree.push_str(&format!(r#"{{"entry":{{"id":"e{index}"}},"children":["#));
        }
        tree.push_str(&"]}".repeat(count));
        tree.push(']');
        let text = reply(&tree);
        let PiFrame::Response(frame) = parse_pi_frame(&text) else { panic!("not a reply") };
        let nodes = frame.data["nodes"].as_array().unwrap();
        assert_eq!((nodes.len(), &nodes[count - 1]["parent"], &frame.data["leafId"]), (count, &json!(count - 2), &json!("x")));
        for damaged in
            [&text[..text.len() - 1], &text.replacen("]}]}", "]}]", 1), &text.replacen(r#""e7""#, "e7", 1), &text.replacen("get_tree", "get_state", 1)]
        {
            assert_eq!(parse_pi_frame(damaged), PiFrame::Invalid("json"));
        }
    }
}

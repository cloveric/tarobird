//! `src/client-protocol/forwarding.ts`
use tb_js::Value;
use tb_js::json::ValueExt;

/// Every attachment a message refers to, in order of appearance.
pub fn message_attachment_ids(blocks: &[Value]) -> Vec<String> {
    fn add(ids: &mut Vec<String>, value: &Value) {
        if let Some(id) = value.str_prop("attachmentId")
            && !ids.iter().any(|known| known == id)
        {
            ids.push(id.to_owned());
        }
    }
    fn walk(ids: &mut Vec<String>, elements: Option<&Vec<Value>>) {
        for element in elements.into_iter().flatten() {
            if element.str_prop("attachmentId") != Some("") {
                add(ids, element);
            }
            walk(ids, element.arr_prop("children"));
        }
    }
    let mut ids = Vec::new();
    for block in blocks {
        add(&mut ids, block);
        if block.str_prop("type") == Some("card") {
            walk(&mut ids, block.arr_prop("elements"));
        }
    }
    ids
}

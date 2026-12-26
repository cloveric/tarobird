//! Text of a PDF in the form the original reader gives it: the lines of each
//! page and a marker with the page number after it.
use std::collections::HashSet;
use std::fmt::Write;
use std::io::Read;

use pdf_extract::{Dictionary, Document, LoadOptions, Object, ObjectId, PlainTextOutput, Stream, content::Content, dictionary, output_doc_page};
use tb_js::string::{head16, len16, trim};

use crate::service_lifecycle_log::contain_panic;

/// Nesting a document may use. The library follows references by recursion,
/// and running out of stack would end the whole process.
const MAX_NESTING: usize = 100;
/// Reserved, not used, unless a document nests deeply.
const STACK_BYTES: usize = 64 * 1024 * 1024;

// A preview needs very little text. Bound the source, decoded buffers and the
// work of replaying shared streams independently, even for an empty result.
const MAX_SOURCE: usize = 32 * 1024 * 1024;
const MAX_EXPANDED: usize = 32 * 1024 * 1024;
const MAX_STREAM: usize = 8 * 1024 * 1024;
const MAX_VISITS: usize = 16_384;
const MAX_PAGES: usize = 4096;
const MAX_OUTPUT: usize = 256 * 1024;

fn bounded(reader: impl Read, limit: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= limit).then_some(bytes)
}

/// Decode once. Never pass an unchecked filter to the text library, which
/// otherwise reinflates a stream on every reference, without a size limit.
fn unpack(stream: &mut Stream, remaining: &mut usize) -> Option<()> {
    if stream.dict.get(b"Subtype").and_then(Object::as_name).is_ok_and(|kind| kind == b"Image") {
        stream.set_plain_content(Vec::new());
        return Some(());
    }
    let mut bytes = std::mem::take(&mut stream.content);
    let filters = stream.filters().unwrap_or_default();
    if filters.is_empty() {
        if bytes.len() > MAX_STREAM {
            return None;
        }
        *remaining = remaining.checked_sub(bytes.len())?;
    }
    // A predictor transforms the inflated bytes again. Do not feed such
    // bytes to the text parser as ordinary PDF operators.
    if stream.dict.get(b"DecodeParms").and_then(Object::as_dict).and_then(|p| p.get(b"Predictor")).and_then(Object::as_i64).is_ok_and(|n| n > 1) {
        return None;
    }
    for filter in filters {
        let limit = MAX_STREAM.min(*remaining);
        bytes = match filter {
            b"FlateDecode" => bounded(flate2::read::ZlibDecoder::new(bytes.as_slice()), limit)?,
            // ASCII85's longest expansion is four zero bytes per 'z'.
            b"ASCII85Decode" if bytes.len() <= limit / 4 => Stream::new(dictionary! { "Filter" => "ASCII85Decode" }, bytes).decompressed_content().ok()?,
            _ => return None,
        };
        *remaining = remaining.checked_sub(bytes.len())?;
    }
    stream.set_plain_content(bytes);
    Some(())
}

// lopdf unpacks object streams during loading. Its filter is a function
// pointer and runs synchronously on the private thread for this document.
thread_local!(static OBJECT_BUDGET: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) });

fn load_object(id: ObjectId, object: &mut Object) -> Option<(ObjectId, Object)> {
    if let Object::Stream(stream) = object
        && stream.dict.has_type(b"ObjStm")
    {
        let mut remaining = OBJECT_BUDGET.take()?;
        unpack(stream, &mut remaining)?;
        OBJECT_BUDGET.set(Some(remaining));
    }
    Some((id, object.clone()))
}

struct Work {
    bytes: usize,
    visits: usize,
    active: HashSet<ObjectId>,
    endless: HashSet<ObjectId>,
}

impl Work {
    fn charge(&mut self, bytes: usize) -> Option<()> {
        self.visits = self.visits.checked_sub(1)?;
        self.bytes = self.bytes.checked_sub(bytes)?;
        Some(())
    }

    /// Follow actual Do operators, including repeated draws with the same
    /// name. Counting distinct resources misses exponential reuse of a form.
    fn draws(&mut self, doc: &Document, content: &[u8], resources: &Dictionary) -> Option<()> {
        if !content.windows(2).any(|pair| pair == b"Do") {
            return Some(());
        }
        let Ok(objects) = resources.get_deref(b"XObject", doc).and_then(Object::as_dict) else { return Some(()) };
        for op in Content::decode(content).ok()?.operations {
            if op.operator != "Do" {
                continue;
            }
            let name = op.operands.first()?.as_name().ok()?;
            let (id, object) = doc.dereference(objects.get(name).ok()?).ok()?;
            let id = id?;
            let form = object.as_stream().ok()?;
            self.charge(form.content.len())?;
            if self.endless.contains(&id) {
                continue;
            }
            if self.active.len() >= MAX_NESTING || !self.active.insert(id) {
                self.endless.insert(id);
                continue;
            }
            let nested = form.dict.get_deref(b"Resources", doc).and_then(Object::as_dict).unwrap_or(resources);
            self.draws(doc, &form.content, nested)?;
            self.active.remove(&id);
        }
        Some(())
    }

    fn page(&mut self, doc: &mut Document, page: ObjectId) -> Option<()> {
        let parent = |id: &ObjectId| doc.get_dictionary(*id).and_then(|node| node.get(b"Parent")).and_then(Object::as_reference).ok();
        let mut lineage = std::iter::successors(Some(page), parent).take(MAX_NESTING + 1).collect::<Vec<_>>();
        if lineage.len() > MAX_NESTING {
            doc.get_dictionary_mut(page).ok()?.remove(b"Parent");
            lineage.truncate(1);
        }
        // Check lengths before lopdf concatenates the page's content array.
        let mut page_bytes = MAX_STREAM;
        for id in doc.get_page_contents(page) {
            let stream = doc.get_object(id).and_then(Object::as_stream).ok()?;
            let bytes = stream.content.len() + 1;
            page_bytes = page_bytes.checked_sub(bytes)?;
            self.charge(bytes)?;
        }
        let resources = lineage.into_iter().find_map(|id| doc.get_dictionary(id).ok()?.get_deref(b"Resources", doc).ok()?.as_dict().ok());
        if let Some(resources) = resources {
            self.draws(doc, &doc.get_page_content(page).ok()?, resources)?;
        }
        for id in self.endless.drain() {
            doc.get_object_mut(id).and_then(Object::as_stream_mut).ok()?.set_plain_content(Vec::new());
        }
        Some(())
    }
}

/// Stop the text writer even when one page would exceed the entire preview.
struct PageText {
    text: String,
    remaining: usize,
}

impl Write for PageText {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        if s.len() > self.remaining {
            self.remaining = 0;
            return Err(std::fmt::Error);
        }
        self.remaining -= s.len();
        self.text.push_str(s);
        Ok(())
    }
}

impl pdf_extract::ConvertToFmt for &mut PageText {
    type Writer = Self;
    fn convert(self) -> Self {
        self
    }
}

fn read(path: &str, limit: usize) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file() || info.len() > MAX_SOURCE as u64 {
        return None;
    }
    let bytes = bounded(file, MAX_SOURCE)?;
    OBJECT_BUDGET.set(Some(MAX_EXPANDED));
    let mut doc = Document::load_mem_with_options(&bytes, LoadOptions::with_filter(load_object)).ok()?;
    drop(bytes);
    let mut remaining = OBJECT_BUDGET.take()?;
    if doc.is_encrypted() {
        doc.decrypt("").ok()?;
    }
    for object in doc.objects.values_mut() {
        let Object::Stream(stream) = object else { continue };
        if stream.dict.has_type(b"ObjStm") || stream.dict.has_type(b"XRef") {
            // The loader has consumed these. Never interpret them as page text.
            stream.set_plain_content(Vec::new());
        } else {
            unpack(stream, &mut remaining)?;
        }
    }
    let pages: Vec<_> = doc.page_iter().take(MAX_PAGES + 1).collect();
    if pages.len() > MAX_PAGES {
        return None;
    }
    let tree = doc.catalog().ok()?.get(b"Pages").ok()?.as_reference().ok()?;
    let mut work = Work { bytes: MAX_EXPANDED, visits: MAX_VISITS, active: HashSet::new(), endless: HashSet::new() };
    let (mut text, mut readable) = (String::new(), false);
    let (mut output, mut units) = (MAX_OUTPUT, 0usize);
    for (index, &id) in pages.iter().enumerate() {
        work.page(&mut doc, id)?;
        // output_doc_page enumerates the entire tree on each call. Expose
        // just this page in memory, keeping its original inheritance chain.
        doc.get_dictionary_mut(tree).ok()?.set("Kids", vec![Object::Reference(id)]);
        let mut page = PageText { text: String::new(), remaining: output };
        let finished = contain_panic(|| output_doc_page(&doc, &mut PlainTextOutput::new(&mut page), 1).is_ok());
        output = page.remaining;
        readable |= finished == Some(true) || !trim(&page.text).is_empty();
        let lines: Vec<&str> = page.text.lines().map(str::trim_end).filter(|line| !line.is_empty()).collect();
        let start = text.len();
        let _ = write!(text, "{}\n\n-- {} of {} --\n\n", lines.join("\n"), index + 1, pages.len());
        let added = &text[start..];
        units += len16(if start == 0 { tb_js::string::trim_start(added) } else { added });
        // The last two newlines drop out of the final trimmed text.
        if output == 0 || units.saturating_sub(2) >= limit {
            break;
        }
    }
    let text = trim(&text);
    (readable && !text.is_empty()).then(|| head16(text, limit).to_owned())
}

/// The first `limit` UTF-16 units of the text, `None` for a file that cannot
/// be read.
pub async fn extract_pdf_text(path: &str, limit: usize) -> Option<String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let path = path.to_owned();
    std::thread::Builder::new()
        .name("pdf-text".into())
        .stack_size(STACK_BYTES)
        .spawn(move || {
            let _ = sender.send(contain_panic(|| read(&path, limit)).flatten());
        })
        .ok()?;
    receiver.await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Temp, local, temp};

    struct Pdf {
        doc: Document,
        tree: ObjectId,
        font: ObjectId,
        pages: Vec<Object>,
    }

    impl Pdf {
        fn new() -> Self {
            let mut doc = Document::with_version("1.5");
            let tree = doc.new_object_id();
            let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" });
            Self { doc, tree, font, pages: Vec::new() }
        }
        fn resources(&self, objects: Dictionary) -> Dictionary {
            dictionary! { "Font" => dictionary! { "F1" => self.font }, "XObject" => objects }
        }
        fn page(&mut self, content: &str, objects: Dictionary) {
            let content = self.doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
            let resources = self.resources(objects);
            let page = self.doc.add_object(dictionary! { "Type" => "Page", "Parent" => self.tree, "Contents" => content, "Resources" => resources, "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()] });
            self.pages.push(page.into());
        }
        fn save(mut self, root: &Temp) -> String {
            let count = self.pages.len() as i64;
            self.doc.objects.insert(self.tree, dictionary! { "Type" => "Pages", "Kids" => self.pages, "Count" => count }.into());
            let catalog = self.doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => self.tree });
            self.doc.trailer.set("Root", catalog);
            let path = root.join("a.pdf");
            self.doc.save(&path).unwrap();
            path
        }
    }

    fn line(y: i32, text: &str) -> String {
        format!("BT /F1 12 Tf 72 {y} Td ({text}) Tj ET\n")
    }

    #[test]
    fn caps_reads_and_total_decoded_stream_bytes() {
        assert_eq!(bounded(&b"abc"[..], 3).unwrap(), b"abc");
        assert!(bounded(&b"abcd"[..], 3).is_none());
        let root = temp("pdf-size");
        let path = root.join("large.pdf");
        std::fs::File::create(&path).unwrap().set_len(MAX_SOURCE as u64 + 1).unwrap();
        local(async { assert_eq!(extract_pdf_text(&path, 100).await, None) });

        let mut budget = 127;
        for expected in [Some(()), None] {
            let mut stream = Stream::new(dictionary! {}, vec![b' '; 64]);
            stream.compress().unwrap();
            assert!(stream.filters().is_ok());
            assert_eq!(unpack(&mut stream, &mut budget), expected);
        }
    }

    #[test]
    fn repeated_page_contents_and_draws_have_a_shared_budget() {
        let root = temp("pdf-work");
        let mut pdf = Pdf::new();
        let leaf = pdf.doc.add_object(Stream::new(dictionary! { "Subtype" => "Form" }, b"q Q".to_vec()));
        let form = pdf.doc.add_object(Stream::new(
            dictionary! { "Subtype" => "Form", "Resources" => pdf.resources(dictionary! { "Leaf" => leaf }) },
            "/Leaf Do\n".repeat(128).into_bytes(),
        ));
        pdf.page(&"/Branch Do\n".repeat(128), dictionary! { "Branch" => form });
        let path = pdf.save(&root);
        local(async { assert_eq!(extract_pdf_text(&path, 100).await, None) });

        let mut pdf = Pdf::new();
        pdf.page("q Q", dictionary! {});
        let page = pdf.pages[0].as_reference().unwrap();
        let content = pdf.doc.get_page_contents(page)[0];
        pdf.doc.get_dictionary_mut(page).unwrap().set("Contents", vec![Object::Reference(content); MAX_VISITS + 1]);
        let path = pdf.save(&root);
        local(async { assert_eq!(extract_pdf_text(&path, 100).await, None) });
    }

    #[test]
    fn compressed_pages_preserve_their_text_and_shared_forms() {
        let root = temp("pdf-compressed");
        let mut pdf = Pdf::new();
        let form = pdf.doc.add_object(Stream::new(dictionary! { "Subtype" => "Form" }, line(400, "Shared").into_bytes()));
        for i in 1..=3 {
            let content = "% padding for compression\n".repeat(16) + &line(700, &format!("Page {i}")) + "/Text Do\n";
            pdf.page(&content, dictionary! { "Text" => form });
        }
        pdf.doc.compress();
        let path = pdf.save(&root);
        local(async {
            let text = extract_pdf_text(&path, 12_000).await.unwrap();
            for i in 1..=3 {
                assert!(text.contains(&format!("Page {i}\nShared\n\n-- {i} of 3 --")), "{text}");
            }
        });
    }

    #[test]
    fn modern_object_streams_are_read_in_the_attachment_workflow() {
        use crate::file_workflow::{AttachmentKind, AttachmentWorkflowInput, DownloadedAttachment, FileWorkflowResult, prepare_attachment_workflow};

        let root = temp("pdf-objects");
        let mut pdf = Pdf::new();
        pdf.page(&line(700, "Modern text"), dictionary! {});
        let path = pdf.save(&root);
        let mut doc = Document::load(&path).unwrap();
        let mut modern = Vec::new();
        doc.save_modern(&mut modern).unwrap();
        assert!(modern.windows(6).any(|part| part == b"ObjStm"));
        std::fs::write(&path, modern).unwrap();
        local(async {
            let files = [DownloadedAttachment { kind: AttachmentKind::Document, local_path: path }];
            let input = AttachmentWorkflowInput {
                state_dir: root.path(),
                uploads_dir: Some(&root.join("uploads")),
                chat_id: 101,
                user_id: 202,
                text: "Read",
                downloaded_attachments: &files,
            };
            let Some(FileWorkflowResult::Direct { text, .. }) = prepare_attachment_workflow(input).await.unwrap() else { panic!() };
            assert!(text.ends_with("Modern text\n\n-- 1 of 1 --"));
        });
    }

    #[test]
    fn numbers_the_pages_and_joins_their_lines() {
        let root = temp("pdf");
        let mut pdf = Pdf::new();
        pdf.page(&(line(700, "First line") + &line(600, "Second line")), dictionary! {});
        pdf.page("", dictionary! {});
        pdf.page(&line(700, "Third page"), dictionary! {});
        let path = pdf.save(&root);
        local(async {
            let text = extract_pdf_text(&path, 12_000).await.unwrap();
            assert_eq!(text, "First line\nSecond line\n\n-- 1 of 3 --\n\n\n\n-- 2 of 3 --\n\nThird page\n\n-- 3 of 3 --");
            assert_eq!(extract_pdf_text(&path, 10).await.unwrap(), "First line");
        });
    }

    #[test]
    fn images_and_endless_forms_do_not_disturb_the_text() {
        let root = temp("pdf-forms");
        let mut pdf = Pdf::new();
        let image = pdf.doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => 1, "Height" => 1 },
            vec![0xff, b'(', 0x00, b'<', b'<'],
        ));
        let form = |content: &str| Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Form" }, content.as_bytes().to_vec());
        let mut looping = form(&(line(500, "inside") + "/Me Do\n"));
        let me = pdf.doc.new_object_id();
        looping.dict.set("Resources", pdf.resources(dictionary! { "Me" => me }));
        pdf.doc.objects.insert(me, looping.into());
        let mut good = form(&line(400, "good form"));
        good.dict.set("Resources", pdf.resources(dictionary! {}));
        let good = pdf.doc.add_object(good);
        let inherits = pdf.doc.add_object(form("/In Do\n"));
        let content = line(700, "before") + "/Im Do /Me Do /In Do /Ok Do\n" + &line(300, "after");
        pdf.page(&content, dictionary! { "Im" => image, "Me" => me, "In" => inherits, "Ok" => good });
        let path = pdf.save(&root);
        local(async {
            assert_eq!(extract_pdf_text(&path, 12_000).await.unwrap(), "before\ngood form\nafter\n\n-- 1 of 1 --");
        });
    }

    #[test]
    fn inherited_forms_keep_text_that_contains_do() {
        let root = temp("pdf-inherited-form");
        let mut pdf = Pdf::new();
        let content = line(500, "Documents Do Matter");
        let form = pdf.doc.add_object(Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Form" }, content.into_bytes()));
        pdf.page("/Text Do\n", dictionary! { "Text" => form });
        let path = pdf.save(&root);
        local(async {
            assert_eq!(extract_pdf_text(&path, 12_000).await.unwrap(), "Documents Do Matter\n\n-- 1 of 1 --");
        });
    }

    #[test]
    fn a_circular_page_tree_ends() {
        let root = temp("pdf-tree");
        let mut pdf = Pdf::new();
        pdf.page(&line(700, "text"), dictionary! {});
        let tree = pdf.tree;
        let path = {
            let mut pdf = pdf;
            let page = pdf.pages[0].as_reference().unwrap();
            pdf.doc.get_object_mut(page).unwrap().as_dict_mut().unwrap().remove(b"MediaBox");
            let path = pdf.save(&root);
            let mut doc = Document::load(&path).unwrap();
            doc.get_object_mut(tree).unwrap().as_dict_mut().unwrap().set("Parent", tree);
            doc.save(&path).unwrap();
            path
        };
        local(async {
            assert_eq!(extract_pdf_text(&path, 12_000).await, None);
        });
    }

    #[test]
    fn damaged_files_have_no_text() {
        let root = temp("pdf-damaged");
        let path = root.join("a.pdf");
        local(async {
            assert_eq!(extract_pdf_text(&path, 10).await, None);
            for bytes in ["%PDF-1.7 fixture", "", "not a pdf"] {
                std::fs::write(&path, bytes).unwrap();
                assert_eq!(extract_pdf_text(&path, 10).await, None);
            }
        });
    }
}

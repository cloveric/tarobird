//! Text of a PDF in the form the original reader gives it: the lines of each
//! page and a marker with the page number after it.
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use pdf_extract::{Document, Object, ObjectId, PlainTextOutput, content::Content, output_doc_page};
use tb_js::string::{head16, len16, trim};

use crate::service_lifecycle_log::contain_panic;

/// Nesting a document may use. The library follows references by recursion,
/// and running out of stack would end the whole process.
const MAX_NESTING: usize = 100;
/// Reserved, not used, unless a document nests deeply.
const STACK_BYTES: usize = 64 * 1024 * 1024;

fn is_form(object: &Object) -> bool {
    object.as_stream().is_ok_and(|stream| stream.dict.get(b"Subtype").and_then(Object::as_name).is_ok_and(|kind| kind == b"Form"))
}

/// The forms a form draws. `None`: it uses the resources of whoever draws it.
fn drawn_forms(doc: &Document, id: ObjectId) -> Option<Vec<ObjectId>> {
    let stream = doc.get_object(id).and_then(Object::as_stream).ok()?;
    let resources = stream.dict.get_deref(b"Resources", doc).and_then(Object::as_dict).ok()?;
    let Ok(objects) = resources.get_deref(b"XObject", doc).and_then(Object::as_dict) else { return Some(Vec::new()) };
    Some(objects.iter().filter_map(|(_, target)| target.as_reference().ok()).filter(|target| doc.get_object(*target).is_ok_and(is_form)).collect())
}

struct Nesting<'a> {
    doc: &'a Document,
    /// `None` while a form is being visited.
    heights: HashMap<ObjectId, Option<usize>>,
    /// Forms that draw themselves or nest too deeply.
    endless: HashSet<ObjectId>,
}

impl Nesting<'_> {
    fn height(&mut self, id: ObjectId, depth: usize) -> usize {
        match self.heights.get(&id) {
            Some(Some(known)) => return *known,
            Some(None) => {
                self.endless.insert(id);
                return 0;
            }
            None => {}
        }
        self.heights.insert(id, None);
        let mut height = 0;
        if depth < MAX_NESTING {
            match drawn_forms(self.doc, id) {
                Some(drawn) => {
                    for child in drawn {
                        height = height.max(1 + self.height(child, depth + 1));
                    }
                }
                None => {
                    let content =
                        self.doc.get_object(id).and_then(Object::as_stream).map(|form| form.decompressed_content().unwrap_or_else(|_| form.content.clone()));
                    // An inherited resource dictionary can refer back to this form.
                    // Only a Do operator can draw another object. Text and comments
                    // may contain the same bytes. Keep the guard on decoding errors.
                    if let Ok(bytes) = content
                        && bytes.windows(2).any(|pair| pair == b"Do")
                        && Content::decode(&bytes).map_or(true, |ops| ops.operations.iter().any(|op| op.operator == "Do"))
                    {
                        self.endless.insert(id);
                    }
                }
            }
        }
        if depth >= MAX_NESTING || height > MAX_NESTING {
            self.endless.insert(id);
            height = 0;
        }
        self.heights.insert(id, Some(height));
        height
    }
}

/// Removes what the library would read as text by mistake or never finish.
fn prepare(doc: &mut Document) {
    let forms: Vec<ObjectId> = doc.objects.iter().filter(|(_, object)| is_form(object)).map(|(id, _)| *id).collect();
    let mut nesting = Nesting { doc, heights: HashMap::new(), endless: HashSet::new() };
    for form in forms {
        nesting.height(form, 0);
    }
    let endless = nesting.endless;
    let circular: Vec<ObjectId> = doc
        .get_pages()
        .into_values()
        .filter(|page| {
            let parent = |id: &ObjectId| doc.get_dictionary(*id).and_then(|node| node.get(b"Parent")).and_then(Object::as_reference).ok();
            std::iter::successors(Some(*page), parent).nth(MAX_NESTING).is_some()
        })
        .collect();
    for page in circular {
        if let Ok(page) = doc.get_object_mut(page).and_then(Object::as_dict_mut) {
            page.remove(b"Parent");
        }
    }
    for (id, object) in &mut doc.objects {
        let Ok(stream) = object.as_stream_mut() else { continue };
        if endless.contains(id) || stream.dict.get(b"Subtype").and_then(Object::as_name).is_ok_and(|kind| kind == b"Image") {
            stream.set_plain_content(Vec::new());
        }
    }
}

fn read(path: &str, limit: usize) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let mut doc = contain_panic(|| Document::load_mem(&bytes))?.ok()?;
    drop(bytes);
    if doc.is_encrypted() {
        contain_panic(|| doc.decrypt(""))?.ok()?;
    }
    contain_panic(|| prepare(&mut doc))?;
    let pages = contain_panic(|| doc.get_pages())?;
    let (mut text, mut readable) = (String::new(), false);
    for (index, number) in pages.keys().enumerate() {
        // A page that cannot be finished keeps what was read before.
        let mut page = String::new();
        let finished = contain_panic(|| output_doc_page(&doc, &mut PlainTextOutput::new(&mut page), *number).is_ok());
        readable |= finished == Some(true) || !trim(&page).is_empty();
        let lines: Vec<&str> = page.lines().map(str::trim_end).filter(|line| !line.is_empty()).collect();
        let _ = write!(text, "{}\n\n-- {} of {} --\n\n", lines.join("\n"), index + 1, pages.len());
        if len16(trim(&text)) >= limit {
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
            let _ = sender.send(read(&path, limit));
        })
        .ok()?;
    receiver.await.ok().flatten()
}

#[cfg(test)]
mod tests {
    use pdf_extract::{Dictionary, Stream, dictionary};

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

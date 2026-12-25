//! `pi-turn-mapper.test.ts`: the prompt with its attachments, and very long
//! sessions.
use tb_engine_pi::pi_turn_mapper::{PI_INLINE_IMAGE_TOTAL_BYTES, PiPromptParts, PiSkippedImage, PiSkippedImageReason, build_pi_prompt};
use tb_js::{Value, json};

use crate::common::*;

/// Signature and IHDR chunk, which Pi requires before it calls a file a PNG.
fn png(size: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89".to_vec();
    assert_eq!(bytes.len(), 33);
    bytes.resize(size, 0);
    bytes
}

/// A 2x2 24-bit BMP with a 40-byte BITMAPINFOHEADER.
fn bmp() -> Vec<u8> {
    let mut file = b"BM".to_vec();
    for field in [70u32, 0, 54, 40, 2, 2, 1 | 24 << 16, 0, 16] {
        file.extend(field.to_le_bytes());
    }
    file.resize(70, 0);
    file
}

struct Files(TempDir);

impl Files {
    fn new() -> Self {
        Self(TempDir::new("pi-prompt"))
    }

    fn add(&self, name: &str, bytes: impl AsRef<[u8]>) -> String {
        std::fs::write(self.0.path(name), bytes).unwrap();
        self.0.path(name)
    }
}

async fn build(text: &str, files: &[&String], vision: bool, total: Option<u64>) -> PiPromptParts {
    let files: Vec<String> = files.iter().map(|file| file.to_string()).collect();
    let parts = build_pi_prompt(text, &files, vision, total).await;
    // Every attachment is named by path, whatever became of its pixels.
    let named: Vec<_> = std::iter::once(text.to_owned()).chain(files.iter().map(|file| format!("Attachment: {file}"))).collect();
    assert_eq!(parts.message, named.join("\n"));
    parts
}

fn pixels(bytes: &[u8], mime: &str) -> Value {
    json!({ "type": "image", "data": tb_js::hash::base64(bytes), "mimeType": mime })
}

/// Bytes of each image sent.
fn sizes(parts: &PiPromptParts) -> Vec<usize> {
    parts
        .images
        .iter()
        .map(|image| image["data"].as_str().unwrap())
        .map(|data| data.len() / 4 * 3 - data.bytes().filter(|byte| *byte == b'=').count())
        .collect()
}

fn skipped(file: &str, reason: PiSkippedImageReason) -> PiSkippedImage {
    PiSkippedImage { file: file.into(), reason }
}

#[test]
fn sends_images_as_pixels_to_a_vision_model_judged_by_content_not_name() {
    run(async {
        let none = build("hello\nworld", &[], true, None).await;
        assert_eq!(none, PiPromptParts { message: "hello\nworld".into(), images: vec![], skipped_images: vec![] });
        let f = Files::new();
        let jpeg = [&[0xff, 0xd8, 0xff, 0xe0][..], &[0; 32]].concat();
        let (image, photo, notes) = (f.add("shot.png", png(70)), f.add("photo.jpg", &jpeg), f.add("notes.txt", "just text"));
        let (disguised, fake) = (f.add("report.txt", png(70)), f.add("fake.png", "not really a png"));
        let (scan, not_bmp) = (f.add("scan.bmp", bmp()), f.add("bmw.txt", "BMW service notes, not a bitmap at all"));
        let parts = build("look", &[&image, &notes, &photo, &disguised, &fake, &scan, &not_bmp], true, None).await;
        assert_eq!(parts.images, [pixels(&png(70), "image/png"), pixels(&jpeg, "image/jpeg"), pixels(&png(70), "image/png"), pixels(&bmp(), "image/bmp")]);
        assert!(parts.skipped_images.is_empty());

        // Pi would drop them silently for a text-only model.
        let withheld = build("look", &[&image, &notes], false, None).await;
        assert!(withheld.images.is_empty());
        assert_eq!(withheld.skipped_images, [skipped(&image, PiSkippedImageReason::ModelHasNoVision)]);
    });
}

#[test]
fn sends_large_and_many_images_within_the_line_budget_and_names_the_rest_by_path() {
    run(async {
        let f = Files::new();
        let big = f.add("big.png", png(33 + 5 * 1024 * 1024));
        assert_eq!(sizes(&build("big", &[&big], true, None).await), [33 + 5 * 1024 * 1024]);
        let many: Vec<String> = (0..20).map(|index| f.add(&format!("i{index}.png"), png(70))).collect();
        assert_eq!(sizes(&build("many", &many.iter().collect::<Vec<_>>(), true, None).await).len(), 20);

        let [a, b, c, d, e] = [("a", 400), ("b", 600), ("c", 100), ("d", 1001), ("e", 1000)].map(|(name, size)| f.add(&format!("{name}.png"), png(size)));
        use PiSkippedImageReason::{OverTotal, TooLarge};
        // a + b fill the budget exactly; c no longer fits; d alone is over it; e would fit an empty message.
        let parts = build("x", &[&a, &b, &c, &d, &e], true, Some(1000)).await;
        assert_eq!(sizes(&parts), [400, 600]);
        assert_eq!(parts.skipped_images, [skipped(&c, OverTotal), skipped(&d, TooLarge), skipped(&e, OverTotal)]);
        let later = build("x", &[&d, &c, &e], true, Some(1000)).await;
        assert_eq!(sizes(&later), [100]);
        assert_eq!(later.skipped_images, [skipped(&d, TooLarge), skipped(&e, OverTotal)]);
        assert_eq!(PI_INLINE_IMAGE_TOTAL_BYTES, 64 * 1024 * 1024);
    });
}

#[test]
fn still_names_a_path_it_cannot_open_without_failing_the_turn() {
    run(async {
        let f = Files::new();
        let (missing, folder) = (f.0.path("gone.png"), f.0.dir("folder"));
        let parts = build("x", &[&missing, &folder], true, None).await;
        assert!(parts.images.is_empty() && parts.skipped_images.is_empty());
    });
}

/// A session without branches is one chain, so its tree is as deep as the session is long.
#[test]
fn reads_the_tree_of_a_session_of_100_000_entries() {
    run(async {
        const LENGTH: usize = 100_000;
        let script = script().on_command(|command, pi| {
            if command["type"] != "get_tree" {
                return false;
            }
            let mut text = format!(r#"{{"id":{},"type":"response","command":"get_tree","success":true,"data":{{"tree":["#, command["id"]);
            for index in 1..=LENGTH {
                let (role, content) = if index == LENGTH { ("user", "deep") } else { ("assistant", "") };
                let parent = if index == 1 { "null".to_owned() } else { format!("\"n{}\"", index - 1) };
                text.push_str(&format!(
                    r#"{{"entry":{{"type":"message","id":"n{index}","parentId":{parent},"timestamp":"2026-01-01T00:00:00.000Z","message":{{"role":"{role}","content":"{content}"}}}},"children":["#
                ));
            }
            text.push_str(&"]}".repeat(LENGTH));
            text.push_str(&format!("],\"leafId\":\"n{LENGTH}\"}}}}\n"));
            pi.send_raw(&text);
            true
        });
        let r = Setup { bridge: false, ..Setup::pi(script) }.rig().await;
        let id = r.session().await;
        r.say(&id, "hi").await;
        let tree = r.native().get_tree(&id).await.unwrap();
        assert_eq!(tree.nodes.len(), LENGTH);
        assert_eq!(r.native().get_live_session(&id).map(|live| live.is_current()), Some(true));
    });
}

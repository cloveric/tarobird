use super::*;
use crate::testing::{Temp, list, local, temp};

struct Setup {
    root: Temp,
    state: String,
    uploads: String,
}

impl Setup {
    fn new(name: &str) -> Self {
        let root = temp(name);
        let (state, uploads) = (root.join("state"), root.join("uploads"));
        Self { root, state, uploads }
    }
    fn file(&self, name: &str, content: &[u8]) -> DownloadedAttachment {
        let local_path = self.root.join(name);
        std::fs::write(&local_path, content).unwrap();
        DownloadedAttachment { kind: AttachmentKind::Document, local_path }
    }
    async fn send(&self, text: &str, files: &[DownloadedAttachment]) -> Res<Option<FileWorkflowResult>> {
        let input = AttachmentWorkflowInput {
            state_dir: &self.state,
            uploads_dir: Some(&self.uploads),
            chat_id: 101,
            user_id: 202,
            text,
            downloaded_attachments: files,
        };
        prepare_attachment_workflow(input).await
    }
    async fn say(&self, text: &str, locale: Option<&str>, reply_message_id: Option<i64>) -> Option<FileWorkflowResult> {
        prepare_archive_continue_workflow(ArchiveContinueInput { state_dir: &self.state, chat_id: 101, text, locale, reply_message_id }).await.unwrap()
    }
    fn store(&self) -> FileWorkflowStore {
        FileWorkflowStore::new(&self.state)
    }
}

/// Stored entries only.
fn zip(files: &[(&str, &str)]) -> Vec<u8> {
    let (mut data, mut directory) = (Vec::new(), Vec::new());
    for (name, content) in files {
        let mut crc = flate2::Crc::new();
        crc.update(content.as_bytes());
        let sizes = |out: &mut Vec<u8>| {
            out.extend(crc.sum().to_le_bytes());
            out.extend((content.len() as u32).to_le_bytes());
            out.extend((content.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend([0, 0]);
        };
        directory.extend([0x50, 0x4b, 1, 2, 20, 3, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        sizes(&mut directory);
        directory.extend([0; 10]);
        directory.extend((data.len() as u32).to_le_bytes());
        directory.extend(name.bytes());
        data.extend([0x50, 0x4b, 3, 4, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        sizes(&mut data);
        data.extend(name.bytes().chain(content.bytes()));
    }
    let start = data.len() as u32;
    data.extend(&directory);
    data.extend([0x50, 0x4b, 5, 6, 0, 0, 0, 0]);
    data.extend((files.len() as u16).to_le_bytes().repeat(2));
    data.extend((directory.len() as u32).to_le_bytes());
    data.extend(start.to_le_bytes());
    data.extend([0, 0]);
    data
}

#[test]
fn documents_and_images_become_one_prompt() {
    local(async {
        let setup = Setup::new("workflow-direct");
        assert_eq!(setup.send("x", &[]).await.unwrap(), None);
        let long = "字".repeat(12_001);
        let mut photo = setup.file("photo.bin", b"p");
        photo.kind = AttachmentKind::Photo;
        let files = [setup.file("notes.MD", long.as_bytes()), setup.file("b.PNG", b"p"), setup.file("data.xls", b"p"), setup.file("inner.zip", b"p"), photo];
        let Some(FileWorkflowResult::Direct { text, files: staged, workflow_record_id, failure_hint: None, suppress_reply_context: false }) =
            setup.send("  Look at this ", &files).await.unwrap()
        else {
            panic!()
        };
        let input = path::join(&[&setup.uploads, &workflow_record_id, "input"]);
        let expected = format!(
            "Look at this\n\n[Document Extract]\nFile: notes.MD\nPath: {input}/notes.MD\n{}\n\n[Document Extract]\nFile: data.xls\nPath: {input}/data.xls\n[Unsupported document preview for data.xls]\n\n[Image Uploads]\n- {input}/b.PNG\n- {input}/photo.bin\nAnalyze these uploaded images directly if your engine supports local image inspection.",
            "字".repeat(12_000)
        );
        assert_eq!(text, if cfg!(windows) { expected.replace(&format!("{input}/"), &format!("{input}\\")) } else { expected });
        assert_eq!(staged.len(), 5);
        assert_eq!(std::fs::read(&staged[1]).unwrap(), b"p");
        let record = setup.store().find(&workflow_record_id).await.unwrap().unwrap();
        assert_eq!((record.kind, record.status, record.summary), (FileWorkflowKind::Document, FileWorkflowStatus::Processing, text));
        let Some(FileWorkflowResult::Direct { text, .. }) = setup.send(" ", &files[1..2]).await.unwrap() else { panic!() };
        assert!(text.starts_with("Please analyze the uploaded files.\n\n[Image Uploads]"));
    });
}

#[test]
fn the_default_folder_is_inside_the_workspace() {
    local(async {
        let setup = Setup::new("workflow-default");
        let files = [setup.file("a.txt", b"text")];
        let input = AttachmentWorkflowInput { state_dir: &setup.state, uploads_dir: None, chat_id: 1, user_id: 2, text: "", downloaded_attachments: &files };
        let Some(FileWorkflowResult::Direct { files, .. }) = prepare_attachment_workflow(input).await.unwrap() else { panic!() };
        assert!(files[0].starts_with(&path::join(&[&setup.state, "workspace", ".telegram-files"])));
    });
}

#[test]
fn a_pdf_that_cannot_be_read_keeps_the_attachment() {
    local(async {
        let setup = Setup::new("workflow-pdf");
        let files = [setup.file("document.pdf", b"%PDF-1.7 fixture")];
        let Some(FileWorkflowResult::Direct { text, files, .. }) = setup.send("Read this document", &files).await.unwrap() else { panic!() };
        assert!(text.ends_with("[PDF text extraction unavailable for this file]"));
        assert_eq!(files.len(), 1);
    });
}

#[test]
fn an_archive_waits_for_continue() {
    local(async {
        let setup = Setup::new("workflow-archive");
        let entries = [("目录/甲.docx", "1"), ("目录/乙.docx", "2"), ("package.json", "{}"), ("目录/README.md", "r"), ("LICENSE", "l")];
        let files = [setup.file("documents.zip", &zip(&entries))];
        let Some(FileWorkflowResult::Reply { text, status, workflow_record_id: Some(id), archive: Some(archive) }) =
            setup.send("Review the documents", &files).await.unwrap()
        else {
            panic!()
        };
        assert_eq!(status, FileWorkflowReplyStatus::AwaitingContinue);
        assert_eq!(
            text,
            format!(
                "Archive summary: documents.zip\nFiles: 5\nKey files: package.json, README.md\nTop extensions: .docx (2), [no extension] (1), .json (1), .md (1)\n\nTree:\nLICENSE\npackage.json\n目录/\n  README.md\n  乙.docx\n  甲.docx\n\n{ARCHIVE_CONTINUE_HINT}"
            )
        );
        assert_eq!((archive.file_count, archive.top_extensions[0].clone(), archive.tree_lines.len()), (5, (".docx".to_owned(), 2), 6));
        let extracted = path::join(&[&setup.uploads, &id, "extracted"]);
        assert_eq!(std::fs::read_to_string(path::join(&[&extracted, "目录/甲.docx"])).unwrap(), "1");

        assert_eq!(setup.say("请继续分析", None, None).await, None);
        let Some(FileWorkflowResult::Direct { text: prompt, files, workflow_record_id, failure_hint, suppress_reply_context }) =
            setup.say(&format!("/continue --upload {id} only the first file"), Some("zh"), Some(5)).await
        else {
            panic!()
        };
        assert_eq!(prompt, format!("only the first file\n\n[Archive Analysis Context]\nExtracted files live under: {extracted}\n\n{text}"));
        assert_eq!((files.len(), workflow_record_id, failure_hint, suppress_reply_context), (0, id.clone(), Some(TARGETED_ARCHIVE_RETRY_HINT), true));

        // Nothing waits any more: only explicit requests are answered.
        assert_eq!(setup.say("继续分析", None, None).await, None);
        let refused = |text: &str| Some(FileWorkflowResult::reply(FileWorkflowReplyStatus::Rejected, text));
        assert_eq!(setup.say("/continue", None, None).await, refused("There is no archive waiting for continued analysis in this chat."));
        assert_eq!(
            setup.say("/continue --upload", Some("zh"), None).await,
            refused("继续分析命令格式不正确。请使用 /continue、点击“继续分析”，或回复压缩包摘要并输入“继续分析”。")
        );
        let targeted = format!("/continue --upload {id}");
        assert_eq!(setup.say(&targeted, None, None).await, refused("That archive is already being processed in this chat."));
        assert_eq!(setup.say("继续", Some("ja"), Some(77)).await, refused("このアーカイブは現在のチャットで解析再開待ちではなくなりました。"));
        setup.store().update(&id, |record| record.status = FileWorkflowStatus::Completed).await.unwrap();
        assert_eq!(
            setup.say(&targeted, None, None).await,
            Some(FileWorkflowResult::reply(FileWorkflowReplyStatus::Completed, "That archive has already completed continued analysis in this chat."))
        );
        setup
            .store()
            .update(&id, |record| {
                record.status = FileWorkflowStatus::AwaitingContinue;
                record.summary_message_id = Some(77);
            })
            .await
            .unwrap();
        let Some(FileWorkflowResult::Direct { text, failure_hint: None, suppress_reply_context: false, .. }) = setup.say("继续分析", None, None).await
        else {
            panic!()
        };
        assert!(text.starts_with("Continue analyzing the uploaded archive.\n\n["));
    });
}

#[test]
fn a_refused_archive_is_recorded_and_its_files_removed() {
    local(async {
        let setup = Setup::new("workflow-refused");
        let error = setup.send("x", &[setup.file("documents.zip", &zip(&[("a.txt", "1"), ("../escape.txt", "2")]))]).await.unwrap_err();
        assert!(error.is("FileWorkflowPreparationError"));
        assert_eq!(error.message(), "Archive extraction failed: path");
        assert_eq!(error.cause().and_then(JsError::code), Some("path"));
        let id = error.get_str("workflowRecordId").unwrap();
        let record = setup.store().find(&id).await.unwrap().unwrap();
        assert_eq!(
            (record.status, record.summary.as_str()),
            (FileWorkflowStatus::Failed, "Archive summary failed: documents.zip\nFailure: Archive extraction failed: path")
        );
        assert_eq!(list(&path::join(&[&setup.uploads, &id])), ["input"]);
    });
}

#[test]
fn a_fourth_active_task_is_refused_without_leaving_files() {
    local(async {
        let setup = Setup::new("workflow-capacity");
        let (text, archive) = (setup.file("a.txt", b"1"), setup.file("a.zip", &zip(&[("a.txt", "1")])));
        for _ in 0..3 {
            assert!(matches!(setup.send("x", std::slice::from_ref(&text)).await.unwrap(), Some(FileWorkflowResult::Direct { .. })));
        }
        for file in [text, archive] {
            assert_eq!(setup.send("x", &[file]).await.unwrap(), Some(FileWorkflowResult::reply(FileWorkflowReplyStatus::Rejected, TOO_MANY)));
        }
        assert_eq!(list(&setup.uploads).len(), 3);
    });
}

#[test]
fn long_trees_and_summaries_are_cut() {
    local(async {
        let setup = Setup::new("workflow-long");
        let names: Vec<String> = (0..60).map(|index| format!("folder/file-{index:02}.txt")).collect();
        let entries: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "x")).collect();
        let Some(FileWorkflowResult::Reply { archive: Some(archive), .. }) = setup.send("x", &[setup.file("a.zip", &zip(&entries))]).await.unwrap() else {
            panic!()
        };
        assert_eq!((archive.file_count, archive.tree_lines.len(), archive.tree_lines[39].as_str()), (60, 40, "  file-38.txt"));
    });
    assert_eq!(bound_archive_summary("short", 5), "short");
    let bounded = bound_archive_summary(&"字 ".repeat(4000), MAX_ARCHIVE_SUMMARY_DELIVERY_CHARS);
    assert!(len16(&bounded) <= MAX_ARCHIVE_SUMMARY_DELIVERY_CHARS);
    assert!(bounded.ends_with(&format!("字\n\n[Archive summary truncated for delivery.]\n{ARCHIVE_CONTINUE_HINT}")));
    assert_eq!(bound_archive_summary(&"x".repeat(50), 20), slice16(ARCHIVE_CONTINUE_HINT, -20, None));
}

#[test]
fn recognises_continue_commands() {
    let read = |text: &str| {
        parse_continue_command(text).map(|command| (command.extra_instructions, command.target_upload_id, command.malformed_target, command.is_slash_command))
    };
    let plain = |extra: &str| Some((extra.to_owned(), None, false, false));
    let slash = |extra: &str, target: Option<&str>, malformed| Some((extra.to_owned(), target.map(str::to_owned), malformed, true));
    assert_eq!(read(" 继续分析：只看表格 "), plain("只看表格"));
    assert_eq!(read("继续"), plain(""));
    assert_eq!(read("继续吧"), None);
    assert_eq!(read("继续\n下一行"), plain("下一行"));
    assert_eq!(read("/Continue@bot  more"), slash("more", None, false));
    assert_eq!(read("/continue --UPLOAD id-1  look"), slash("look", Some("id-1"), false));
    assert_eq!(read("/continue --upload"), slash("", None, true));
    assert_eq!(read("/continue --uploads x"), slash("--uploads x", None, false));
    assert_eq!(read("/continued"), None);
    assert_eq!(read("/continue a\nb"), None);
}

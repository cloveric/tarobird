//! `src/core/background-task-notice.ts`
use tb_engine_api::{Locale, Origin, TaskNotification};
use tb_js::string::{join_present, trim};
use tb_locale::host_t;

pub fn background_task_body(event: &TaskNotification, locale: Locale) -> String {
    let note = event.note.as_deref().and_then(|note| {
        Some(host_t!(
            locale,
            match note {
                "artifact_delivery_unconfirmed" => "结果已生成，但附件或后续内容未确认送达。",
                "review_timeout" => "引擎没有在限定时间内完成对这个后台结果的复核。",
                "review_failed" => "引擎复核这个后台结果时失败了。",
                "review_interrupted" => "引擎对这个后台结果的复核被中断了。",
                _ => return None,
            }
        ))
    });
    // The task's name, when the engine gave one, says which task this is about.
    // A note already says why there is nothing more, so it stands in for the
    // general line.
    let summary = trim(event.summary.as_deref().unwrap_or("")).to_owned();
    let parts = match event.reason.as_deref() {
        Some("no_result") => [summary, note.unwrap_or_else(|| host_t!(locale, "引擎没有提供更多结果。"))],
        Some("engine_exit") => [summary, host_t!(locale, "引擎进程已退出，未收到此任务的完成结果。")],
        _ => [event.text.clone(), note.unwrap_or_default()],
    };
    join_present(&parts, "\n\n")
}

/// A recovered task may be delivered through the new turn's callback. That
/// callback is not evidence that the new prompt started the old task.
pub fn background_task_reply_to(event: &TaskNotification, reply_to: Option<&str>) -> Option<String> {
    reply_to.filter(|_| event.origin != Some(Origin::Unattributed)).map(str::to_owned)
}

pub fn background_task_context(origin: Option<Origin>, locale: Locale) -> Option<String> {
    Some(match origin? {
        Origin::Unattributed => host_t!(locale, "后台任务结果 · 暂时无法确认关联的原请求。这是独立通知，不是当前提问的回答。"),
        Origin::Bound => host_t!(locale, "后台任务结果 · 这是关联请求的后续通知。"),
    })
}

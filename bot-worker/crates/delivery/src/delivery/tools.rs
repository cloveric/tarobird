//! `executeCoreToolTag`: one tool call written into an answer.
use std::collections::HashSet;

use tb_cards::tools::CoreToolContext;
use tb_cards::tools::cron_add_tool::execute_cron_add_tool;
use tb_cards::tools::tool_executor::execute_core_tool;
use tb_core_api::{Card, SendInput};
use tb_js::json::{ValueExt, stringify};
use tb_js::string::trim;
use tb_js::{Res, Value, bail};
use tb_locale::host_t;
use tb_media::delivery_preflight::{
    CoreSendArtifact, CoreSendPathKind, CoreSendToolName, InvalidSendTool, normalize_core_send_tool, resolve_reply_artifact_path,
};
use tb_media::message_normalizer::stable_core_numeric_id;

use super::cards::{ChoiceBinding, build_core_tool_card, normalize_core_choice_payload, render_core_tool_card_fallback};
use super::files::claim_core_artifact_path;
use super::images::ImageArtifact;
use super::questions::{TrackedChoiceCard, UserInputRequest, deliver_core_user_input_request, send_tracked_core_choice_card};
use super::{CronMutations, Delivery, chat_type};
use crate::card_delivery::{CardWithFallback, send_core_card_with_fallback};

/// `false`: the tool refused or failed and the user was told.
pub(super) async fn execute_core_tool_tag(delivery: &Delivery<'_>, name: &str, payload: &Value, claimed: &mut HashSet<String>) -> Res<bool> {
    let (input, locale) = (delivery.input, delivery.locale);
    let mutates_cron = matches!(name, "cron.add" | "cron.remove" | "cron.toggle" | "cron.run");
    if mutates_cron && input.cron_mutations != CronMutations::Allowed {
        let text = if input.cron_mutations == CronMutations::Discussion {
            "群讨论发言不能创建、删除、启停或运行定时任务；本次请求已忽略。"
        } else {
            "定时任务执行期间不能创建、删除、启停或运行其他定时任务；本次请求已忽略。"
        };
        delivery.notice(host_t!(locale, text)).await?;
        // This is an enforced policy, not a failure of the parent scheduled run.
        // Returning false would increment its failure counter and disable it after
        // three otherwise-successful runs.
        return Ok(true);
    }
    if name.starts_with("cron.") {
        let context = tool_context(delivery);
        let result = if name == "cron.add" { execute_cron_add_tool(payload, &context).await } else { execute_core_tool(name, payload, &context).await };
        delivery.markdown(&result.message).await?;
        return Ok(result.ok);
    }
    if let Some(tool) = CoreSendToolName::from_name(name) {
        return send_artifacts(delivery, tool, payload, claimed).await;
    }
    let fields = Some(payload).filter(|payload| payload.is_object());
    let binding = ChoiceBinding {
        conversation_key: input.conversation_key.as_deref().filter(|key| !key.is_empty()),
        chat_type: chat_type(input.group),
        reply_in_thread: input.reply_in_thread,
    };
    match name {
        "send.widget" => delivery.send(SendInput::Widget(payload.clone())).await?,
        "lark.post" | "send.post" => {
            let post = fields.map(|fields| fields.prop("post").filter(|post| !post.is_null()).unwrap_or(fields));
            let Some(post) = post.filter(|post| post.is_object()) else { bail!("{name} requires an object payload") };
            delivery.send(SendInput::Post(post.clone())).await?;
        }
        "lark.choice" | "send.choice" | "lark.plan" | "plan.choice" => {
            let choice = normalize_core_choice_payload(fields, locale)?;
            let card = build_core_tool_card(Some(&choice), &binding, locale)?;
            send_choice(delivery, card, &render_core_tool_card_fallback(Some(&choice), locale), false).await?;
        }
        "request_user_input" | "lark.request_user_input" | "request_user_input_async" | "lark.request_user_input_async" => {
            deliver_core_user_input_request(UserInputRequest {
                request_id: None,
                session_id: None,
                abort_signal: None,
                is_current_turn: None,
                channel: input.channel.clone(),
                runtime: input.runtime.clone(),
                chat_id: input.chat_id.clone(),
                tool_input: payload.clone(),
                answer_active_turn: None,
                conversation_key: input.conversation_key.clone(),
                group: input.group,
                reply_to: input.reply_to.clone(),
                reply_in_thread: input.reply_in_thread,
                locale,
            })
            .await?;
        }
        "lark.card" | "send.card" => {
            let card = build_core_tool_card(fields, &binding, locale)?;
            let fallback = render_core_tool_card_fallback(fields, locale);
            if stringify(&card).contains(r#""cctb_lark":"choice""#) {
                send_choice(delivery, card, &fallback, true).await?;
            } else {
                send_core_card_with_fallback(CardWithFallback {
                    channel: &input.channel,
                    chat_id: &input.chat_id,
                    card: Card::from(card),
                    fallback_text: &fallback,
                    options: delivery.options.clone(),
                    locale,
                })
                .await?;
            }
        }
        "lark.doc.create" | "lark.doc" => {
            if fields.and_then(|fields| fields.str_prop("content")).is_none_or(|content| trim(content).is_empty()) {
                bail!("lark.doc.create requires payload.content");
            }
            // `runtime.createDocument` of the App, which has no documents.
            bail!("gateway_native_operation_required");
        }
        _ => {
            delivery.notice(host_t!(locale, "错误：不支持的工具 {0}。", name)).await?;
            return Ok(false);
        }
    }
    Ok(true)
}

async fn send_choice(delivery: &Delivery<'_>, card: Value, fallback_text: &str, preserve_body: bool) -> Res {
    let input = delivery.input;
    send_tracked_core_choice_card(TrackedChoiceCard {
        channel: &input.channel,
        runtime: &input.runtime,
        chat_id: &input.chat_id,
        card,
        fallback_text,
        options: delivery.options.clone(),
        locale: delivery.locale,
        preserve_body,
        answer_active_turn: None,
    })
    .await
}

fn tool_context(delivery: &Delivery<'_>) -> CoreToolContext {
    let input = delivery.input;
    let key = input.conversation_key.as_deref();
    let chat = || stable_core_numeric_id(&key.map_or_else(|| format!("lark:{}", input.chat_id), str::to_owned));
    CoreToolContext {
        scheduler: input.runtime.scheduler(),
        state_dir: input.state_dir.clone(),
        chat_id: input.bridge_chat_id.unwrap_or_else(chat),
        user_id: input.bridge_user_id.unwrap_or_else(|| stable_core_numeric_id(&format!("user:{}", key.unwrap_or(&input.chat_id)))),
        chat_type: Some(chat_type(input.group).unwrap_or("private").to_owned()),
        message_thread_id: None,
        conversation_key: input.conversation_key.clone(),
        lark_chat_id: Some(input.chat_id.clone()),
        lark_thread_id: input.lark_thread_id.clone(),
        lark_message_id: delivery.message_id().map(str::to_owned),
        locale: delivery.locale,
        instance_name: Some(input.instance_name.clone().unwrap_or_else(|| "lark".to_owned())),
        update_id: None,
    }
}

async fn send_artifacts(delivery: &Delivery<'_>, tool: CoreSendToolName, payload: &Value, claimed: &mut HashSet<String>) -> Res<bool> {
    let locale = delivery.locale;
    let request = match normalize_core_send_tool(tool, payload) {
        Ok(request) => request,
        Err(invalid) => {
            let name = tool.as_str();
            let text = match invalid {
                InvalidSendTool::RequiresPath => host_t!(locale, "错误：工具参数无效：{0} 需要 payload.path。", name),
                InvalidSendTool::ImageEntries => host_t!(locale, "错误：工具参数无效：{0} images 必须是路径字符串或 {path, caption} 对象。", name),
                InvalidSendTool::FileEntries => host_t!(locale, "错误：工具参数无效：{0} files 必须是路径字符串或 {path, caption} 对象。", name),
                InvalidSendTool::StringArray(field) => host_t!(locale, "错误：工具参数无效：{0} {1} 必须是字符串数组。", name, field),
            };
            delivery.notice(text).await?;
            return Ok(false);
        }
    };
    let (had_artifacts, mut artifacts) = (!request.artifacts.is_empty(), Vec::new());
    for mut artifact in request.artifacts {
        artifact.path = resolve_reply_artifact_path(&artifact.path).await;
        if claim_core_artifact_path(claimed, &artifact.path).await {
            artifacts.push(artifact);
        }
    }
    if had_artifacts && artifacts.is_empty() {
        return Ok(true);
    }
    let mut ok = true;
    if tool == CoreSendToolName::Batch {
        let is_image = |artifact: &CoreSendArtifact| artifact.kind == CoreSendPathKind::Image;
        if artifacts.iter().filter(|artifact| is_image(artifact)).count() > 1 {
            let images: Vec<_> = artifacts.extract_if(.., |artifact| is_image(artifact)).map(ImageArtifact::from).collect();
            ok = delivery.send_images(&images).await?;
        }
    }
    for artifact in &artifacts {
        ok &= delivery.send_path(artifact).await?;
    }
    let message = trim(&request.message);
    if ok && !message.is_empty() {
        delivery.markdown(message).await?;
    }
    Ok(ok)
}

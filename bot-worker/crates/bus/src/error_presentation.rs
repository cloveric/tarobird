//! `src/bus/error-presentation.ts`
use tb_js::{JsError, re};
use tb_locale::{Locale, LocaleArg, host_t, normalize_locale};

use crate::bus_protocol::BUS_PROTOCOL_ERROR;

/// Durable logs keep the code and original diagnostic, apart from UI copy.
pub fn bus_failure_detail(error: &JsError) -> String {
    match error.code().filter(|_| error.is(BUS_PROTOCOL_ERROR)) {
        Some(code) => format!("[{code}] {}", error.message()),
        None => error.message().to_owned(),
    }
}

fn bus_failure_key(code: &str) -> Option<&'static str> {
    Some(match code {
        "agent_bus_interrupted" => "主机恢复后未能确认该环节的结果，未自动重发。请检查成员记录。",
        "agent_bus_stage_unfinished" => "协作已结束，此环节没有完成记录，未自动重发。",
        "agent_bus_not_executed" => "此环节未执行，未自动重发。",
        "timeout" => "成员未在设定时限内返回，已请求停止，未自动重发。请检查已有结果。",
        "cancelled" => "本次协作已停止，未自动重发。",
        "connection_lost" => "等待成员结果时连接中断，执行结果尚未确认，未自动重发。请先检查成员记录。",
        "response_too_large" => "成员返回的结果超过传输大小上限，未自动重发。请检查成员记录或减小交付内容。",
        "request_too_large" => "本环节任务、共同背景和上一步结果合计超过传递上限，本环节未发送。请缩短输入内容。",
        "invalid_response" => "成员返回的结果无法解析，执行结果尚未确认，未自动重发。请先检查成员记录。",
        "server_busy" => "成员当前繁忙，协作未完成。请查看已有记录，稍后再启动。",
        "instance_unavailable" => "成员服务未运行或无法连接，本次任务未发送给该成员。",
        _ => return None,
    })
}

/// Known transport failures only. Unknown engine errors retain their detail.
pub fn describe_bus_failure(error: &JsError, locale: impl LocaleArg + Copy) -> String {
    let detail = error.message();
    if normalize_locale(locale, Locale::En) == Locale::En {
        return detail.to_owned();
    }
    let code = if error.is(BUS_PROTOCOL_ERROR) {
        error.code().map(str::to_owned)
    } else if let Some(found) = re!(r"^\[([a-z_]+)\]").exec(detail) {
        Some(found.at(1).to_owned())
    } else {
        re!(r"^agent_bus_[a-z_]+$").test(detail).then(|| detail.to_owned())
    };
    code.as_deref().and_then(bus_failure_key).map_or_else(|| detail.to_owned(), |key| host_t(locale, key, &[]))
}

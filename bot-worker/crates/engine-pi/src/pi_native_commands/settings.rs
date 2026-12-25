//! /settings
use tb_js::Res;
use tb_js::string::is_space;

use super::select::{SingleAnswer, ask};
use super::{PiCommandChoice, PiCommandQuestion, Reply, Run};
use crate::pi_native_types::{PiNativeGlobalSetting, PiNativeState};

struct SettingRow {
    /// Name used in the text form.
    name: &'static str,
    label: &'static str,
    /// Current native value as text; `None` when Pi does not report it.
    current: Option<String>,
    values: [SettingValue; 2],
}

struct SettingValue {
    token: &'static str,
    label: &'static str,
    setting: PiNativeGlobalSetting,
}

impl SettingRow {
    fn value_label(&self, run: &Run) -> &'static str {
        self.values.iter().find(|value| Some(value.token) == self.current.as_deref()).map_or(run.t.value_unknown, |value| value.label)
    }
}

fn setting_rows(run: &Run, state: &PiNativeState) -> [SettingRow; 4] {
    let t = run.t;
    let mode = |setting: fn(String) -> PiNativeGlobalSetting| {
        [("one-at-a-time", t.value_one), ("all", t.value_all)].map(|(token, label)| SettingValue { token, label, setting: setting(token.to_owned()) })
    };
    let toggle = |setting: fn(bool) -> PiNativeGlobalSetting| {
        [("on", t.value_on), ("off", t.value_off)].map(|(token, label)| SettingValue { token, label, setting: setting(token == "on") })
    };
    let auto_compaction = if state.auto_compaction_enabled { "on" } else { "off" };
    [
        SettingRow {
            name: "steering",
            label: t.setting_steering,
            current: Some(state.steering_mode.clone()),
            values: mode(PiNativeGlobalSetting::SteeringMode),
        },
        SettingRow {
            name: "follow-up",
            label: t.setting_follow_up,
            current: Some(state.follow_up_mode.clone()),
            values: mode(PiNativeGlobalSetting::FollowUpMode),
        },
        SettingRow {
            name: "auto-compaction",
            label: t.setting_auto_compaction,
            current: Some(auto_compaction.to_owned()),
            values: toggle(PiNativeGlobalSetting::AutoCompaction),
        },
        // Pi's RPC state does not report whether auto-retry is on.
        SettingRow { name: "auto-retry", label: t.setting_auto_retry, current: None, values: toggle(PiNativeGlobalSetting::AutoRetry) },
    ]
}

pub(super) async fn settings_command(run: &Run, args: &str) -> Res<Reply> {
    let t = run.t;
    let state = run.call(run.controls().get_state(run.session_id())).await?;
    let rows = setting_rows(run, &state);
    let lower = args.to_lowercase();
    let mut words = lower.split(is_space).filter(|word| !word.is_empty());

    let (row, value);
    let mut confirmed = false;
    if let Some(name) = words.next() {
        let token = words.next();
        let named = rows.iter().find(|row| row.name == name);
        let Some(found) = named.and_then(|row| Some((row, row.values.iter().find(|value| Some(value.token) == token)?))) else {
            let forms: Vec<String> = rows.iter().map(|row| format!("{} {}|{}", row.name, row.values[0].token, row.values[1].token)).collect();
            return Ok(Reply::new((t.settings_unknown)(&forms.join(", "))));
        };
        (row, value) = found;
        confirmed = words.next() == Some("confirm");
        if !confirmed && run.context.ask.is_none() {
            return Ok(Reply::new((t.settings_needs_confirm)(row.label, value.label, &format!("/settings {} {} confirm", row.name, value.token))));
        }
    } else if run.context.ask.is_none() {
        let lines: Vec<String> = rows.iter().map(|row| (t.settings_line)(row.name, row.label, row.value_label(run))).collect();
        return Ok(Reply::new((t.settings_list)(&lines.join("\n"))));
    } else {
        let which = PiCommandQuestion {
            title: t.settings_title.to_owned(),
            message: Some(t.settings_message.to_owned()),
            options: rows.iter().map(|row| PiCommandChoice::new(row.label, row.name).described(Some(row.value_label(run).to_owned()))).collect(),
            ..PiCommandQuestion::default()
        };
        let SingleAnswer::Value(name) = ask(run, which).await? else { return Ok(Reply::new(t.cancelled)) };
        let Some(named) = rows.iter().find(|row| row.name == name) else { return Ok(Reply::new(t.invalid_choice)) };
        row = named;
        let option = |value: &SettingValue| {
            PiCommandChoice::new(value.label, value.token).described((Some(value.token) == row.current.as_deref()).then(|| t.current.to_owned()))
        };
        let next = PiCommandQuestion {
            title: (t.settings_value_title)(row.label),
            message: Some(t.settings_message.to_owned()),
            options: row.values.iter().map(option).collect(),
            ..PiCommandQuestion::default()
        };
        let SingleAnswer::Value(token) = ask(run, next).await? else { return Ok(Reply::new(t.cancelled)) };
        let Some(chosen) = row.values.iter().find(|value| value.token == token) else { return Ok(Reply::new(t.invalid_choice)) };
        value = chosen;
    }
    if !confirmed {
        // A global write is never applied on a selection alone.
        let question = PiCommandQuestion {
            title: t.settings_confirm_title.to_owned(),
            message: Some((t.settings_confirm_message)(row.label, value.label)),
            options: vec![PiCommandChoice::new(t.settings_confirm_yes, "yes"), PiCommandChoice::new(t.settings_confirm_no, "no")],
            ..PiCommandQuestion::default()
        };
        if !matches!(ask(run, question).await?, SingleAnswer::Value(value) if value == "yes") {
            return Ok(Reply::new(t.cancelled));
        }
    }
    run.call(run.controls().set_native_global_setting(run.session_id(), value.setting.clone())).await?;
    Ok(Reply::new((t.settings_done)(row.label, value.label)))
}

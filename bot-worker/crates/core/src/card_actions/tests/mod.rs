//! Tests of the card actions. `replay` compares them with the original; the
//! other files are its own tests and the races that need exact order.
mod races;
mod replay;
mod world;

#[test]
fn kimi_only_offers_text_for_paired_choices_and_keeps_it_separate_from_picks() {
    use super::handle_core_card_action;
    use tb_engine_api::{ApprovalDecision, Engine};
    use tb_js::{Value, json};
    use world::{World, local, quiet};

    local(async {
        let world = World::new();
        let input = json!({"questions": [
            {"question":"Color?", "options":["Red","Blue"], "otherField":"q0_other", "required":false},
            {"question":"Cities?", "options":["A, B","C"], "otherField":"q1_other", "multi_select":true, "required":false},
            {"question":"Proceed?", "options":["Yes","No"]}
        ]});
        let decision = world.ask(world.request(Engine::Kimi, "AskUserQuestion", input));
        quiet().await;
        let card = tb_js::json::parse(&world.calls.card("m1")).unwrap();
        let shown = &card["body"]["elements"][0]["tarocub_questions"]["questions"];
        assert_eq!(shown[0]["allowFreeText"], true);
        assert_eq!(shown[1]["allowFreeText"], true);
        assert_eq!(shown[2]["allowFreeText"], false);
        let mut tap = world.input("m1", Value::Null);
        tap.event.action = json!({
            "value": {"cctb_lark":"ask_user_question","action":"form_submit","requestId":world.pending()},
            "form_value": {"q0":"0", "q0_other":"Green", "q1":["0","1"], "q1_other":"D, E", "q2":"1", "q2_other":"ignored"}
        });
        assert!(handle_core_card_action(tap).await.unwrap());
        let ApprovalDecision::Allow { updated_input: Some(result), .. } = decision.await.unwrap() else { panic!("no answer") };
        assert_eq!(result["answers"], json!({"Color?":"Green", "Cities?":"A, B, C, D, E", "Proceed?":"No"}));
        assert!(result["selections"][2].get("text").is_none());
        assert_eq!(result["selections"][1], json!({"question":"Cities?", "options":[0,1], "text":"D, E"}));
    });
}

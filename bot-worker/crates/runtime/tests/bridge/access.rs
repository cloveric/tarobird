//! `tests/bridge.test.ts`: who may talk to the Bot.
use std::rc::Rc;

use tb_core_api::{AccessDecision, AccessInput, CoreBridge, TurnInput};
use tb_engine_api::Locale;
use tb_runtime::bridge::GroupMode;
use tb_runtime::{BridgeOptions, EngineBridge};
use tb_state::access_store::{AccessState, AccessStore};

use crate::support::*;

const DENIED: &str = "This chat is not authorized for this instance.";
const LOCKED: &str = "This instance is locked to another chat. Enable multi-chat before pairing or allowing a different chat.";

struct Fixture {
    access: Rc<Access>,
    sessions: Rc<ScriptedSessions>,
    adapter: Rc<Adapter>,
    bridge: EngineBridge,
}

fn fixture(access: Rc<Access>, groups: Option<&[i64]>) -> Fixture {
    let (sessions, adapter) = (ScriptedSessions::of(&unique("access")), Adapter::answering("done"));
    let allowed_chat_ids = groups.map(<[i64]>::to_vec);
    let options = BridgeOptions {
        load_group_mode: allowed_chat_ids
            .map(|chats| -> Rc<dyn Fn() -> Reply<GroupMode>> { Rc::new(move || ok(GroupMode { enabled: true, allowed_chat_ids: chats.clone() })) }),
        ..BridgeOptions::default()
    };
    Fixture { bridge: EngineBridge::new(access.clone(), sessions.clone(), adapter.clone(), options), access, sessions, adapter }
}

fn from(chat_id: i64, user_id: i64, chat_type: &str) -> TurnInput {
    TurnInput { chat_id, user_id, chat_type: chat_type.to_owned(), ..message("hello") }
}

impl Fixture {
    async fn said(&self, input: TurnInput) -> String {
        run(&self.bridge, input).await.unwrap().text
    }
    fn untouched(&self) {
        assert_eq!((self.sessions.create.count(), self.adapter.send.count()), (0, 0));
    }
}

#[test]
fn rejects_a_chat_that_is_not_on_the_allowlist() {
    local(async {
        let f = fixture(Access::new(allowlist(&[])), None);
        assert_eq!(run(&f.bridge, from(84, 42, "private")).await.unwrap_err().message(), DENIED);
        f.untouched();
    });
}

#[test]
fn denies_access_when_the_access_state_cannot_be_read() {
    local(async {
        let access = Access::new(allowlist(&[84]));
        access.load.always(|()| fail("access unavailable"));
        let f = fixture(access, None);
        assert_eq!(run(&f.bridge, from(84, 42, "private")).await.unwrap_err().message(), DENIED);
        let denied = f.bridge.check_user_authorization(AccessInput { chat_id: 84, user_id: 42, ..AccessInput::default() }).await.unwrap();
        assert_eq!(denied, AccessDecision::Deny { text: Some(DENIED.to_owned()), single_chat_locked: false });
        f.untouched();
    });
}

#[test]
fn an_unknown_private_chat_gets_a_pairing_code() {
    local(async {
        let f = fixture(Access::new(paired(&[])).code("ABC123"), None);
        assert_eq!(f.said(from(84, 42, "private")).await, "Pair this private chat with code ABC123");
        assert_eq!(f.access.codes.calls(), [(42, 84)]);
        f.untouched();
    });
}

#[test]
fn access_replies_follow_the_locale() {
    local(async {
        let f = fixture(Access::new(paired(&[])).code("ABC123"), None);
        let zh = |chat_type| TurnInput { locale: Some(Locale::Zh), ..from(84, 84, chat_type) };
        assert_eq!(f.said(zh("group")).await, "此聊天未被授权使用该实例。");
        assert_eq!(f.said(zh("private")).await, "使用配对码 ABC123 配对此私聊");
    });
}

#[test]
fn a_second_private_chat_is_locked_out_by_default() {
    local(async {
        let state = AccessState { allowlist: vec![84], ..paired(&[(42, 84)]) };
        let f = fixture(Access::new(state), None);
        assert_eq!(f.said(from(99, 99, "private")).await, LOCKED);
        let decision =
            f.bridge.check_access(AccessInput { chat_id: 99, user_id: 99, chat_type: "private".to_owned(), ..AccessInput::default() }).await.unwrap();
        assert_eq!(decision, AccessDecision::Reply { text: Some(LOCKED.to_owned()), single_chat_locked: true });
        assert_eq!(f.access.codes.count(), 0);
        f.untouched();
    });
}

#[test]
fn the_paired_user_may_use_another_private_conversation() {
    local(async {
        let state = AccessState { allowlist: vec![84], ..paired(&[(42, 84)]) };
        let f = fixture(Access::new(state), None);
        assert_eq!(f.said(from(99, 42, "private")).await, "done");
        assert_eq!((f.access.codes.count(), f.adapter.send.count()), (0, 1));
        assert_eq!(f.sessions.create.last().chat_id, 99);
    });
}

#[test]
fn a_code_nobody_used_does_not_lock_out_another_chat() {
    local(async {
        let state = AccessState { pending_pairs: vec![pending("ABC123", 42, 84)], ..paired(&[]) };
        let f = fixture(Access::new(state).code("XYZ789"), None);
        assert_eq!(f.said(from(99, 99, "private")).await, "Pair this private chat with code XYZ789");
        assert_eq!(f.access.codes.calls(), [(99, 99)]);
        f.untouched();
    });
}

#[test]
fn multi_chat_lets_a_second_private_chat_pair() {
    local(async {
        let state = AccessState { multi_chat: true, allowlist: vec![84], ..paired(&[(42, 84)]) };
        let f = fixture(Access::new(state).code("ABC123"), None);
        assert_eq!(f.said(from(99, 99, "private")).await, "Pair this private chat with code ABC123");
        // A pairing counts only for its own chat then.
        assert_eq!(f.said(from(99, 42, "private")).await, "Pair this private chat with code ABC123");
        assert_eq!(f.access.codes.count(), 2);
    });
}

#[test]
fn a_paired_chat_reaches_the_engine() {
    local(async {
        let f = fixture(Access::new(paired(&[(42, 84)])), None);
        assert_eq!(f.said(from(84, 42, "private")).await, "done");
        assert_eq!((f.access.codes.count(), f.adapter.send.count()), (0, 1));
    });
}

#[test]
fn a_revoked_chat_must_pair_again() {
    local(async {
        let root = temp("revoked");
        let store = Rc::new(AccessStore::new(&root.join("access.json")));
        let issued = store.issue_pairing_code(42, 84, 1_775_606_400_000).await.unwrap();
        store.redeem_pairing_code(&issued.code, 1_775_606_460_000).await.unwrap().unwrap();
        store.revoke_chat(84).await.unwrap();
        let (sessions, adapter) = (ScriptedSessions::of("unused"), Adapter::answering("done"));
        let bridge = EngineBridge::new(store, sessions.clone(), adapter.clone(), BridgeOptions::default());
        let text = run(&bridge, from(84, 42, "private")).await.unwrap().text;
        assert!(tb_js::re!("^Pair this private chat with code [A-Z2-9]{8}$").test(&text), "{text}");
        assert_eq!((sessions.create.count(), adapter.send.count()), (0, 0));
    });
}

#[test]
fn a_group_message_needs_an_allowed_group_and_an_authorized_user() {
    local(async {
        let f = fixture(Access::new(allowlist(&[42])), Some(&[-10084]));
        assert_eq!(f.said(from(-10084, 42, "supergroup")).await, "done");
        assert_eq!(f.said(from(-10084, 999, "supergroup")).await, DENIED);
        assert_eq!(f.said(from(-10099, 42, "supergroup")).await, DENIED);
        let f = fixture(Access::new(allowlist(&[84])), None);
        assert_eq!(f.said(from(-10084, 999, "group")).await, DENIED);
    });
}

#[test]
fn accepts_a_group_id_of_the_matching_conversation() {
    local(async {
        let f = fixture(Access::new(allowlist(&[42])), Some(&[777]));
        let input = |conversation: i64| AccessInput {
            chat_id: 84,
            conversation_chat_id: Some(conversation),
            user_id: 42,
            chat_type: "group".to_owned(),
            conversation_key: Some("lark:oc_group:omt_topic".to_owned()),
            ..AccessInput::default()
        };
        assert_eq!(f.bridge.check_access(input(777)).await.unwrap(), AccessDecision::Allow);
        assert_eq!(f.bridge.check_access(input(778)).await.unwrap(), AccessDecision::Reply { text: Some(DENIED.to_owned()), single_chat_locked: false });
    });
}

#[test]
fn an_authenticated_surface_skips_only_the_access_rules() {
    local(async {
        let f = fixture(Access::new(allowlist(&[])), None);
        let surface = f.bridge.create_authenticated_surface().unwrap();
        assert_eq!(surface.handle_authorized_message(from(84, 42, "private")).await.unwrap().response.text, "done");
        assert_eq!(surface.check_user_authorization(AccessInput::default()).await.unwrap(), AccessDecision::Allow);
        assert_eq!(f.access.load.count(), 0);
        assert!(run(&f.bridge, from(84, 42, "private")).await.is_err());
        // The Agent Bus has checked its own peers.
        assert_eq!(f.said(from(84, 42, "bus")).await, "done");
    });
}

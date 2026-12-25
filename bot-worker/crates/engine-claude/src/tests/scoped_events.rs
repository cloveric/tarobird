use std::cell::{Cell, RefCell};
use std::rc::Rc;

use tb_engine_api::{EngineStreamEvent, Origin, ScopedEvent, event_sink};
use tb_js::{Deferred, Promise, json};

use super::{run, settle};
use crate::scoped_events::*;

struct Fixture {
    events: Rc<RefCell<Vec<EngineStreamEvent>>>,
    owner: ClaudeScopeOwner,
    tracker: ClaudeScopedEvents,
}

fn fixture() -> Fixture {
    let events: Rc<RefCell<Vec<EngineStreamEvent>>> = Rc::default();
    let sink = events.clone();
    let owner =
        ClaudeScopeOwner { emit: event_sink(move |event| sink.borrow_mut().push(event)), turn_id: Some(1), origin: Origin::Bound, input_owner_key: None };
    Fixture { events, owner, tracker: ClaudeScopedEvents::new() }
}

impl Fixture {
    fn delegate(&self, id: &str) -> Option<ScopeRef> {
        self.tracker.register_delegate(id, "Agent", Some(&json!({})), &self.owner, None)
    }
    fn texts(&self) -> Vec<String> {
        let text = |event: &EngineStreamEvent| match event {
            EngineStreamEvent::Scoped(scoped) => match &scoped.event {
                ScopedEvent::Thinking(text) | ScopedEvent::AssistantText(text) => Some(text.text.clone()),
                _ => None,
            },
            _ => None,
        };
        self.events.borrow().iter().filter_map(text).collect()
    }
}

#[test]
fn deduplicates_frames_and_blocks_without_publishing_child_instructions() {
    run(async {
        let f = fixture();
        let child = f.delegate("agent").unwrap();
        f.tracker.accept(&child, &json!({ "type": "user", "message": { "content": [{ "type": "text", "text": "PRIVATE ASSIGNMENT" }] } }), None);
        f.tracker.accept(
            &child,
            &json!({ "type": "stream_event", "event": { "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "" } } }),
            None,
        );
        f.tracker.accept(&child, &json!({ "type": "stream_event", "event": { "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "Public\n" } } }), None);
        let frame = json!({ "type": "assistant", "uuid": "frame", "message": { "content": [{ "type": "thinking", "thinking": "Public\nthought" }] } });
        f.tracker.accept(&child, &frame, None);
        f.tracker.accept(&child, &frame, None);
        assert_eq!(f.texts(), ["Public", "\nthought"]);
        assert!(!format!("{:?}", f.events.borrow()).contains("PRIVATE ASSIGNMENT"));
        f.tracker.close().await.unwrap();
    });
}

#[test]
fn fails_closed_on_ambiguous_parents_and_keeps_nested_scopes_under_the_owner() {
    run(async {
        let f = fixture();
        let one = f.delegate("same").unwrap();
        let later = ClaudeScopeOwner { turn_id: Some(2), ..f.owner.clone() };
        f.tracker.register_delegate("same", "Agent", None, &later, None).unwrap();
        assert!(f.tracker.find_delegate("same").is_none());
        f.tracker.accept(
            &one,
            &json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "id": "nested", "name": "Agent", "input": {} }] } }),
            None,
        );
        let nested = f.tracker.find_delegate("nested").unwrap();
        assert_eq!(nested.scope.parent_id.as_ref(), Some(&one.scope.id));
        assert!(f.tracker.start_review(ClaudeScopeOwner { origin: Origin::Unattributed, ..f.owner.clone() }, Some("unknown"), None).is_none());
        f.tracker.close().await.unwrap();
        let count = f.events.borrow().len();
        f.tracker.accept(&nested, &json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "late" }] } }), None);
        assert_eq!(f.events.borrow().len(), count);
    });
}

#[test]
fn bounds_concurrent_scopes() {
    run(async {
        let f = fixture();
        for index in 0..128 {
            assert!(f.delegate(&index.to_string()).is_some());
        }
        assert!(f.delegate("overflow").is_none());
        f.tracker.close().await.unwrap();
        assert!(f.tracker.find_delegate("0").is_none());
    });
}

#[test]
fn keeps_a_detached_nested_agent_alive_on_its_own_root() {
    run(async {
        let f = fixture();
        let parent = f.delegate("parent").unwrap();
        let child = f.tracker.register_delegate("nested-detached", "Agent", Some(&json!({ "run_in_background": true })), &f.owner, Some(&parent)).unwrap();
        assert_eq!(child.scope.parent_id.as_ref(), Some(&parent.scope.id));
        f.tracker.finish(&parent, "done").await.unwrap();
        assert!(!child.closed());
        f.tracker.accept(&child, &json!({ "type": "assistant", "message": { "content": [{ "type": "text", "text": "late child progress" }] } }), None);
        let last = f.events.borrow().last().cloned();
        let Some(EngineStreamEvent::Scoped(scoped)) = last else { panic!("{last:?}") };
        assert!(scoped.detached && scoped.root_scope.is_none() && scoped.scope == child.scope);
        let later = ClaudeScopeOwner { turn_id: Some(2), ..f.owner.clone() };
        assert!(f.tracker.register_delegate("parent", "Agent", None, &later, None).is_none());
        f.tracker.close().await.unwrap();
        assert!(child.closed());
    });
}

#[test]
fn does_not_chain_completed_callbacks_behind_a_blocked_card_send() {
    run(async {
        let f = fixture();
        let first: Deferred<()> = Deferred::new();
        let (blocked, calls) = (first.promise(), Rc::new(Cell::new(0)));
        let seen = calls.clone();
        let owner = ClaudeScopeOwner {
            emit: Rc::new(move |_| {
                seen.set(seen.get() + 1);
                if seen.get() == 1 { blocked.clone() } else { Promise::resolved(()) }
            }),
            ..f.owner.clone()
        };
        let scope = f.tracker.register_delegate("slow", "Agent", None, &owner, None).unwrap();
        for _ in 0..500 {
            f.tracker.emit(&scope, ScopedEvent::Thinking(Default::default()));
        }
        settle().await;
        assert!(f.tracker.has_pending_deliveries());
        let closed = f.tracker.close();
        assert!(!closed.is_settled());
        first.resolve(());
        closed.await.unwrap();
        settle().await;
        assert!(!f.tracker.has_pending_deliveries());
        assert_eq!(calls.get(), 502);
    });
}

#[test]
fn releases_synchronous_nested_delegates_inside_a_long_review() {
    run(async {
        let f = fixture();
        let review = f.tracker.start_review(f.owner.clone(), Some("monitor"), None).unwrap();
        for index in 0..150 {
            let id = format!("sync-{index}");
            f.tracker.accept(
                &review,
                &json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "name": "Agent", "id": id, "input": {} }] } }),
                None,
            );
            let child = f.tracker.find_delegate(&id).unwrap();
            f.tracker.accept(
                &review,
                &json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": id, "content": "done" }] } }),
                None,
            );
            assert!(child.closed());
        }
        assert!(!review.closed());
        f.tracker.close().await.unwrap();
    });
}

#[test]
fn reconciles_streamed_blocks_by_index() {
    run(async {
        let f = fixture();
        let child = f.delegate("multiple").unwrap();
        let blocks = [("thinking", "First thought"), ("text", "First answer"), ("thinking", "Second thought"), ("text", "Second answer")];
        for (index, (kind, text)) in blocks.iter().enumerate() {
            f.tracker.accept(
                &child,
                &json!({ "type": "stream_event", "event": { "type": "content_block_start", "index": index, "content_block": { "type": kind } } }),
                None,
            );
            f.tracker.accept(&child, &json!({ "type": "stream_event", "event": { "type": "content_block_delta", "index": index, "delta": { "type": format!("{kind}_delta"), *kind: text } } }), None);
        }
        let content: Vec<_> = blocks.iter().map(|(kind, text)| json!({ "type": kind, *kind: text })).collect();
        f.tracker.accept(&child, &json!({ "type": "assistant", "message": { "content": content } }), None);
        assert_eq!(f.texts(), blocks.map(|(_, text)| text));
        f.tracker.close().await.unwrap();
    });
}

//! Which channel's rules apply.
//!
//! The original keeps the profile in an `AsyncLocalStorage` because one process
//! used to serve Feishu and the App side by side. This program serves only the
//! App: every turn, call from the Hub, scheduled run, engine callback and boot
//! recovery of `src/gateway` runs inside `withChannelProfile("gateway")`, so
//! the profile is a constant and no work can lose it.
use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;

use tb_js::AsyncLocal;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelProfile {
    /// Only names the folders of versions before the App.
    Feishu,
    Gateway,
}

pub const fn channel_profile() -> ChannelProfile {
    ChannelProfile::Gateway
}

/// Files that a final delivery has published as separate messages before its
/// run card finishes: their receipts belong to this delivery, never to the
/// whole conversation.
#[derive(Clone, Debug)]
pub struct FinalDelivery(Rc<Delivery>);

#[derive(Debug)]
struct Delivery {
    conversation_id: String,
    reply_to: String,
    files: RefCell<Vec<String>>,
}

impl FinalDelivery {
    pub fn new(conversation_id: impl Into<String>, reply_to: impl Into<String>) -> Self {
        Self(Rc::new(Delivery { conversation_id: conversation_id.into(), reply_to: reply_to.into(), files: RefCell::default() }))
    }

    /// Message ids recorded so far.
    pub fn files(&self) -> Vec<String> {
        self.0.files.borrow().clone()
    }
}

static DELIVERY: AsyncLocal<FinalDelivery> = AsyncLocal::new();

/// Runs `work`, and everything it starts, with this delivery.
pub async fn with_final_delivery<T>(scope: Option<FinalDelivery>, work: impl Future<Output = T>) -> T {
    match scope {
        Some(scope) => DELIVERY.scope(scope, work).await,
        None => work.await,
    }
}

pub fn record_final_artifact(id: &str, conversation_id: &str, reply_to: Option<&str>) {
    let Some(scope) = DELIVERY.get() else { return };
    if scope.0.conversation_id == conversation_id && Some(scope.0.reply_to.as_str()) == reply_to {
        scope.0.files.borrow_mut().push(id.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::local;

    #[test]
    fn files_belong_to_the_delivery_that_published_them() {
        local(async {
            let (one, two) = (FinalDelivery::new("chat", "m1"), FinalDelivery::new("chat", "m2"));
            record_final_artifact("nobody", "chat", Some("m1"));
            let work = |id: &'static str, reply: &'static str| async move {
                // Work that the delivery starts belongs to it as well.
                let child = tb_js::Promise::start(async move {
                    tb_js::time::sleep(1).await;
                    record_final_artifact(id, "chat", Some(reply));
                    record_final_artifact("other chat", "x", Some(reply));
                    record_final_artifact("no reply", "chat", None);
                    Ok(())
                });
                child.await.unwrap();
            };
            tokio::join!(
                with_final_delivery(Some(one.clone()), work("f1", "m1")),
                with_final_delivery(Some(two.clone()), work("f2", "m2")),
                with_final_delivery(None, work("f3", "m1"))
            );
            assert_eq!((one.files(), two.files()), (vec!["f1".to_owned()], vec!["f2".to_owned()]));
        });
    }
}

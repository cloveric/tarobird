//! `access.json`: who may talk to this Bot.
use serde::{Deserialize, Serialize};
use tb_js::promise::Chain;
use tb_js::{Map, Promise, Res, Value, bail, warn};

use crate::access_state_schema::access_state_schema;
use crate::file_mutex::{FileMutexOptions, with_file_mutex};
use crate::json_store::{JsonStore, validated};

const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const CODE_LENGTH: usize = 8;
const PAIRING_TTL_MS: i64 = 5 * 60 * 1000;
const LOCKED: &str = "instance is locked to another chat until multi-chat is enabled";
const INVALID: &str = "invalid access state";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessPolicy {
    #[default]
    Pairing,
    Allowlist,
}

impl AccessPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pairing => "pairing",
            Self::Allowlist => "allowlist",
        }
    }
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Pairing, Self::Allowlist].into_iter().find(|policy| policy.as_str() == name)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedUser {
    pub telegram_user_id: i64,
    pub telegram_chat_id: i64,
    pub paired_at: String,
    /// Keys another version may have added; kept on every write.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPair {
    pub code: String,
    pub telegram_user_id: i64,
    pub telegram_chat_id: i64,
    pub expires_at: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The default denies everyone: pairing policy and nobody paired.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<i64>,
    pub multi_chat: bool,
    pub policy: AccessPolicy,
    pub paired_users: Vec<PairedUser>,
    pub allowlist: Vec<i64>,
    pub pending_pairs: Vec<PendingPair>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccessStatus {
    pub multi_chat: bool,
    pub policy: AccessPolicy,
    pub paired_users: usize,
    pub allowlist: Vec<i64>,
    /// Codes that have not expired.
    pub pending_pairs: Vec<PendingPair>,
}

/// Allowed and paired chats, in that order.
fn authorized_chats(state: &AccessState) -> impl Iterator<Item = i64> + '_ {
    state.allowlist.iter().copied().chain(state.paired_users.iter().map(|entry| entry.telegram_chat_id))
}

pub fn find_conflicting_authorized_chat_id(state: &AccessState, chat_id: i64) -> Option<i64> {
    if state.multi_chat {
        return None;
    }
    authorized_chats(state).find(|authorized| *authorized != chat_id)
}

/// Pairing codes are only untrusted claims, not authorization. Multiple chats
/// may request codes; the first successfully redeemed code acquires the
/// single-chat lock. Otherwise any stranger could message a fresh bot first
/// and deny the operator access for the full pairing TTL.
pub fn find_conflicting_locked_chat_id(state: &AccessState, chat_id: i64) -> Option<i64> {
    find_conflicting_authorized_chat_id(state, chat_id)
}

/// Drops expired pending pairs; true when anything was removed.
fn prune_expired_pending_pairs(state: &mut AccessState, now_ms: i64) -> bool {
    let before = state.pending_pairs.len();
    // The schema admits only timestamps that parse.
    state.pending_pairs.retain(|pair| tb_js::time::parse(&pair.expires_at).is_none_or(|expires| expires > now_ms));
    state.pending_pairs.len() != before
}

fn count_authorized_chats(state: &AccessState) -> usize {
    authorized_chats(state).collect::<std::collections::HashSet<_>>().len()
}

/// `[...new Set([...allowlist, id])]`
fn allow(allowlist: &mut Vec<i64>, id: i64) {
    let mut seen = std::collections::HashSet::new();
    allowlist.push(id);
    allowlist.retain(|entry| seen.insert(*entry));
}

/// The alphabet has 32 letters, so the remainder of a random byte is uniform.
fn random_code_bytes() -> Vec<u8> {
    #[cfg(test)]
    if let Some(bytes) = tests::FIXED_CODES.with_borrow_mut(std::collections::VecDeque::pop_front) {
        return vec![bytes; CODE_LENGTH];
    }
    tb_js::hash::random_bytes(CODE_LENGTH)
}

fn generate_code() -> String {
    random_code_bytes().into_iter().map(|byte| char::from(CODE_ALPHABET[usize::from(byte) % CODE_ALPHABET.len()])).collect()
}

#[derive(Clone)]
pub struct AccessStore {
    store: JsonStore<AccessState>,
    pending_write: Chain,
}

impl AccessStore {
    pub fn new(file_path: &str) -> Self {
        Self { store: JsonStore::new(file_path, validated(access_state_schema, INVALID)), pending_write: Chain::new() }
    }

    pub async fn load(&self) -> Res<AccessState> {
        self.store.read(AccessState::default()).await
    }

    /// Load for a mutation. If access.json is genuinely CORRUPT (bad JSON or an
    /// invalid shape, not a transient I/O error), quarantine it and start from
    /// the safe default (deny everyone) so a single bad write can't permanently
    /// brick both access AND the admin commands needed to repair it. Transient
    /// errors return so the intact file is retried. The caller's own write
    /// persists the recovered state.
    async fn load_for_write(&self) -> Res<AccessState> {
        match self.load().await {
            Err(error) if error.is("SyntaxError") || error.message() == INVALID => {
                warn!("Corrupt {}; quarantining and resetting access to deny-all (re-pair to restore): {}", self.store.file_path(), error.message());
                self.store.quarantine_current_file("corrupt").await?;
                Ok(AccessState::default())
            }
            other => other,
        }
    }

    /// Loads the state, lets `change` edit it, and stores it unless `change`
    /// fails or answers false.
    fn update<T: Clone + 'static>(&self, change: impl FnOnce(&mut AccessState) -> Res<(bool, T)> + 'static) -> Promise<T> {
        let (store, path) = (self.clone(), self.store.file_path().to_owned());
        let task = move || async move {
            let mut state = store.load_for_write().await?;
            let (write, result) = change(&mut state)?;
            if write {
                store.store.write(&state).await?;
            }
            Ok(result)
        };
        self.pending_write.push(async move { with_file_mutex(&path, task, FileMutexOptions::default()).await })
    }

    /// Like `update`, after dropping codes that have expired by now.
    fn edit(&self, change: impl FnOnce(&mut AccessState) -> Res + 'static) -> Promise<()> {
        self.update(move |state| {
            prune_expired_pending_pairs(state, tb_js::time::now_ms());
            change(state).map(|()| (true, ()))
        })
    }

    pub fn set_policy(&self, policy: AccessPolicy) -> Promise<()> {
        self.edit(move |state| {
            state.policy = policy;
            Ok(())
        })
    }

    pub fn set_multi_chat(&self, enabled: bool) -> Promise<()> {
        self.edit(move |state| {
            if !enabled && count_authorized_chats(state) > 1 {
                bail!("cannot disable multi-chat while multiple chats are authorized");
            }
            state.multi_chat = enabled;
            Ok(())
        })
    }

    pub fn allow_chat(&self, chat_id: i64) -> Promise<()> {
        self.edit(move |state| {
            if find_conflicting_authorized_chat_id(state, chat_id).is_some() {
                bail!("{LOCKED}");
            }
            allow(&mut state.allowlist, chat_id);
            Ok(())
        })
    }

    pub fn revoke_chat(&self, chat_id: i64) -> Promise<()> {
        self.edit(move |state| {
            state.allowlist.retain(|entry| *entry != chat_id);
            state.paired_users.retain(|entry| entry.telegram_chat_id != chat_id);
            state.pending_pairs.retain(|entry| entry.telegram_chat_id != chat_id);
            Ok(())
        })
    }

    pub fn allow_user(&self, user_id: i64) -> Promise<()> {
        self.edit(move |state| {
            allow(&mut state.allowlist, user_id);
            Ok(())
        })
    }

    pub fn revoke_user(&self, user_id: i64) -> Promise<()> {
        self.edit(move |state| {
            state.allowlist.retain(|entry| *entry != user_id);
            state.paired_users.retain(|entry| entry.telegram_user_id != user_id);
            state.pending_pairs.retain(|entry| entry.telegram_user_id != user_id);
            Ok(())
        })
    }

    pub async fn get_status(&self) -> Res<AccessStatus> {
        let store = self.clone();
        let mut state = with_file_mutex(self.store.file_path(), move || async move { store.load_for_write().await }, FileMutexOptions::default()).await?;
        prune_expired_pending_pairs(&mut state, tb_js::time::now_ms());
        Ok(AccessStatus {
            multi_chat: state.multi_chat,
            policy: state.policy,
            paired_users: state.paired_users.len(),
            allowlist: state.allowlist,
            pending_pairs: state.pending_pairs.into_iter().map(|pair| PendingPair { extra: Map::new(), ..pair }).collect(),
        })
    }

    pub fn issue_pairing_code(&self, telegram_user_id: i64, telegram_chat_id: i64, now_ms: i64) -> Promise<PendingPair> {
        self.update(move |state| {
            prune_expired_pending_pairs(state, now_ms);
            if let Some(pair) = state.pending_pairs.iter().find(|pair| pair.telegram_user_id == telegram_user_id && pair.telegram_chat_id == telegram_chat_id) {
                return Ok((true, pair.clone()));
            }
            if find_conflicting_locked_chat_id(state, telegram_chat_id).is_some() {
                bail!("{LOCKED}");
            }
            state.pending_pairs.retain(|pair| pair.telegram_user_id != telegram_user_id);
            let mut code = generate_code();
            while state.pending_pairs.iter().any(|pair| pair.code == code) {
                code = generate_code();
            }
            let issued = PendingPair { code, telegram_user_id, telegram_chat_id, expires_at: tb_js::time::iso(now_ms + PAIRING_TTL_MS), extra: Map::new() };
            state.pending_pairs.push(issued.clone());
            Ok((true, issued))
        })
    }

    /// `None` for an unknown or expired code.
    pub fn redeem_pairing_code(&self, code: &str, now_ms: i64) -> Promise<Option<PairedUser>> {
        let code = code.to_owned();
        self.update(move |state| {
            let pruned = prune_expired_pending_pairs(state, now_ms);
            let Some(pair) = state.pending_pairs.iter().find(|pair| pair.code == code).cloned() else {
                // Persist the prune so an expired (or unknown) code's record doesn't linger.
                return Ok((pruned, None));
            };
            if find_conflicting_authorized_chat_id(state, pair.telegram_chat_id).is_some() {
                bail!("{LOCKED}");
            }
            state.pending_pairs.retain(|pair| pair.code != code);
            let paired = PairedUser {
                telegram_user_id: pair.telegram_user_id,
                telegram_chat_id: pair.telegram_chat_id,
                paired_at: tb_js::time::iso(now_ms),
                extra: Map::new(),
            };
            state.paired_users.retain(|user| (user.telegram_user_id, user.telegram_chat_id) != (paired.telegram_user_id, paired.telegram_chat_id));
            state.paired_users.push(paired.clone());
            allow(&mut state.allowlist, pair.telegram_chat_id);
            Ok((true, Some(paired)))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::Op;
    use crate::testing::{Gate, Temp, list, local, sleep, temp};
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use tb_js::json;

    thread_local!(pub static FIXED_CODES: RefCell<VecDeque<u8>> = RefCell::default());

    fn at(text: &str) -> i64 {
        tb_js::time::parse(text).unwrap()
    }
    fn store() -> (Temp, AccessStore) {
        let root = temp("access");
        let store = AccessStore::new(&root.join("access.json"));
        (root, store)
    }
    fn put(root: &Temp, value: Value) {
        std::fs::write(root.join("access.json"), value.to_string()).unwrap();
    }
    fn pair(code: &str, user: i64, chat: i64, expires: &str) -> Value {
        json!({ "code": code, "telegramUserId": user, "telegramChatId": chat, "expiresAt": expires })
    }

    #[test]
    fn updates_policy_allowlist_and_status() {
        local(async {
            let (root, store) = store();
            assert_eq!(store.load().await.unwrap(), AccessState::default());
            store.set_policy(AccessPolicy::Allowlist).await.unwrap();
            store.set_multi_chat(true).await.unwrap();
            for write in [store.allow_chat(123), store.allow_chat(456), store.allow_chat(123), store.revoke_chat(456)] {
                write.await.unwrap();
            }
            let status = store.get_status().await.unwrap();
            assert_eq!(
                status,
                AccessStatus { multi_chat: true, policy: AccessPolicy::Allowlist, paired_users: 0, allowlist: vec![123], pending_pairs: vec![] }
            );
            let text = std::fs::read_to_string(root.join("access.json")).unwrap();
            assert_eq!(
                text,
                "{\n  \"schemaVersion\": 2,\n  \"multiChat\": true,\n  \"policy\": \"allowlist\",\n  \"pairedUsers\": [],\n  \"allowlist\": [\n    123\n  ],\n  \"pendingPairs\": []\n}"
            );
            store.allow_user(9).await.unwrap();
            store.revoke_user(123).await.unwrap();
            assert_eq!(store.load().await.unwrap().allowlist, [9]);
        });
    }

    #[test]
    fn issues_reuses_redeems_revokes_and_expires_codes() {
        local(async {
            let (_root, store) = store();
            FIXED_CODES.with_borrow_mut(|codes| codes.extend([0, 1]));
            let first = store.issue_pairing_code(42, 84, at("2026-04-08T00:00:00Z")).await.unwrap();
            let second = store.issue_pairing_code(42, 84, at("2026-04-08T00:01:00Z")).await.unwrap();
            assert_eq!((first.code.as_str(), second.code.as_str(), first.expires_at.as_str()), ("AAAAAAAA", "AAAAAAAA", "2026-04-08T00:05:00.000Z"));
            assert_eq!(store.load().await.unwrap().pending_pairs, std::slice::from_ref(&first));
            assert_eq!(store.redeem_pairing_code("ZZZZZZ", at("2026-04-08T00:01:00Z")).await.unwrap(), None);
            store.revoke_chat(84).await.unwrap();
            assert_eq!(store.redeem_pairing_code(&first.code, at("2026-04-08T00:01:00Z")).await.unwrap(), None);
            // An expired code is removed when somebody tries it.
            let issued = store.issue_pairing_code(42, 84, at("2026-04-08T00:00:00Z")).await.unwrap();
            assert_eq!(store.redeem_pairing_code(&issued.code, at("2026-04-08T00:06:00Z")).await.unwrap(), None);
            assert!(store.load().await.unwrap().pending_pairs.is_empty());
            let issued = store.issue_pairing_code(42, 84, at("2026-04-08T00:00:00Z")).await.unwrap();
            assert_eq!(issued.code.len(), 8);
            let paired = store.redeem_pairing_code(&issued.code, at("2026-04-08T00:01:00Z")).await.unwrap().unwrap();
            assert_eq!((paired.telegram_user_id, paired.paired_at.as_str()), (42, "2026-04-08T00:01:00.000Z"));
            let state = store.load().await.unwrap();
            assert_eq!((state.paired_users.len(), state.allowlist), (1, vec![84]));
        });
    }

    #[test]
    fn avoids_a_code_that_is_already_pending() {
        local(async {
            let (_root, store) = store();
            FIXED_CODES.with_borrow_mut(|codes| codes.extend([0, 0, 1]));
            let now = at("2026-04-08T00:00:00Z");
            store.issue_pairing_code(1, 1, now).await.unwrap();
            assert_eq!(store.issue_pairing_code(2, 2, now).await.unwrap().code, "BBBBBBBB");
        });
    }

    #[test]
    fn serializes_mutations_and_keeps_one_chat_locked() {
        local(async {
            let (_root, store) = store();
            store.set_multi_chat(true).await.unwrap();
            for write in [store.allow_chat(101), store.allow_chat(202), store.allow_chat(303)] {
                write.await.unwrap();
            }
            assert_eq!(store.load().await.unwrap().allowlist, [101, 202, 303]);
            let error = store.set_multi_chat(false).await.unwrap_err();
            assert_eq!(error.message(), "cannot disable multi-chat while multiple chats are authorized");
        });
        local(async {
            let (_root, store) = store();
            store.allow_chat(111).await.unwrap();
            assert_eq!(store.allow_chat(222).await.unwrap_err().message(), LOCKED);
            assert_eq!(store.issue_pairing_code(1, 222, 0).await.unwrap_err().message(), LOCKED);
            let issued = store.issue_pairing_code(42, 111, at("2026-04-08T00:00:00Z")).await.unwrap();
            assert!(store.redeem_pairing_code(&issued.code, at("2026-04-08T00:01:00Z")).await.unwrap().is_some());
            store.set_multi_chat(true).await.unwrap();
            store.allow_chat(222).await.unwrap();
            assert_eq!(store.load().await.unwrap().allowlist, [111, 222]);
        });
    }

    #[test]
    fn only_the_first_redemption_acquires_the_single_chat_lock() {
        local(async {
            let (root, store) = store();
            put(
                &root,
                json!({ "policy": "pairing", "pairedUsers": [], "allowlist": [], "pendingPairs": [
                    pair("AAAAAA", 10, 111, "2026-04-08T00:05:00.000Z"), pair("BBBBBB", 20, 222, "2026-04-08T00:07:00.000Z"),
                ] }),
            );
            store.redeem_pairing_code("AAAAAA", at("2026-04-08T00:01:00Z")).await.unwrap().unwrap();
            assert_eq!(store.redeem_pairing_code("BBBBBB", at("2026-04-08T00:03:00Z")).await.unwrap_err().message(), LOCKED);
            let state = store.load().await.unwrap();
            assert_eq!(state.pending_pairs.iter().map(|pair| pair.code.as_str()).collect::<Vec<_>>(), ["BBBBBB"]);
            assert_eq!(state.paired_users[0].telegram_chat_id, 111);
        });
    }

    #[test]
    fn codes_are_no_lock_and_expired_ones_are_pruned() {
        local(async {
            let (root, store) = store();
            let mut state = AccessState::default();
            state.pending_pairs.push(serde_json::from_value(pair("AAAAAAAA", 10, 111, "2026-04-08T00:05:00.000Z")).unwrap());
            assert_eq!(find_conflicting_locked_chat_id(&state, 222), None);
            store.set_multi_chat(true).await.unwrap();
            store.allow_chat(111).await.unwrap();
            store.issue_pairing_code(20, 222, tb_js::time::now_ms()).await.unwrap();
            store.set_multi_chat(false).await.unwrap();
            put(
                &root,
                json!({ "multiChat": true, "policy": "pairing", "pairedUsers": [], "allowlist": [111], "pendingPairs": [pair("AAAAAAAA", 20, 222, "2020-01-01T00:00:00.000Z")] }),
            );
            store.set_multi_chat(false).await.unwrap();
            let state = store.load().await.unwrap();
            assert!(!state.multi_chat && state.pending_pairs.is_empty() && state.allowlist == [111]);
        });
    }

    #[test]
    fn keeps_unknown_fields_and_rejects_corrupt_state() {
        local(async {
            let (root, store) = store();
            let user = json!({ "telegramUserId": 42, "telegramChatId": 84, "pairedAt": "2026-04-08T00:00:00.000Z", "profile": "legacy" });
            let mut code = pair("AAAAAA", 42, 84, "2099-04-08T00:05:00.000Z");
            code["source"] = json!("legacy");
            put(&root, json!({ "futureFlag": true, "policy": "pairing", "pairedUsers": [user], "allowlist": [84], "pendingPairs": [code] }));
            store.set_policy(AccessPolicy::Pairing).await.unwrap();
            let stored = tb_js::json::parse(&std::fs::read_to_string(root.join("access.json")).unwrap()).unwrap();
            assert_eq!((&stored["futureFlag"], &stored["pairedUsers"][0], &stored["pendingPairs"][0]), (&json!(true), &user, &code));
            assert_eq!(stored["multiChat"], false);

            for (users, allowlist, pairs) in [
                (json!([{}]), json!([]), json!([])),
                (json!([{ "telegramUserId": 42, "telegramChatId": 84, "pairedAt": "not-a-timestamp" }]), json!([]), json!([])),
                (json!([]), json!([]), json!([pair("ABC123", 42, 84, "also-not-a-timestamp")])),
                (json!([]), json!([84.25]), json!([])),
            ] {
                put(&root, json!({ "policy": "pairing", "pairedUsers": users, "allowlist": allowlist, "pendingPairs": pairs }));
                assert_eq!(store.load().await.unwrap_err().message(), "invalid access state");
            }
            // The next mutation starts over from deny-all and keeps the damaged file.
            store.allow_chat(5).await.unwrap();
            let state = store.load().await.unwrap();
            assert_eq!((state.allowlist, state.paired_users.len()), (vec![5], 0));
            assert!(list(root.path()).iter().any(|name| name.starts_with("access.json.corrupt.")));
        });
    }

    #[test]
    fn a_valid_file_written_during_recovery_is_not_quarantined() {
        local(async {
            let (root, store) = store();
            std::fs::write(root.join("access.json"), "{broken").unwrap();
            let path = root.join("access.json");
            let gate = Gate::new(Op::Rename, move |from| from == path);
            let status = Promise::start({
                let store = store.clone();
                async move { store.get_status().await }
            });
            gate.reached().await;
            let allowed = store.allow_chat(123);
            sleep(50).await;
            gate.open();
            status.await.unwrap();
            allowed.await.unwrap();
            assert_eq!(store.load().await.unwrap().allowlist, [123]);
        });
    }

    #[test]
    fn hides_expired_codes_without_rewriting_the_file() {
        local(async {
            let (root, store) = store();
            let now = tb_js::time::now_ms();
            let iso = |ms| tb_js::time::iso(ms);
            put(
                &root,
                json!({ "multiChat": true, "policy": "pairing", "pairedUsers": [], "allowlist": [], "pendingPairs": [pair("ABCDEF", 1, 1, &iso(now - 1)), pair("GHJKLM", 2, 2, &iso(now + 300_000))] }),
            );
            let before = std::fs::read_to_string(root.join("access.json")).unwrap();
            let status = store.get_status().await.unwrap();
            assert_eq!(status.pending_pairs.iter().map(|pair| pair.code.as_str()).collect::<Vec<_>>(), ["GHJKLM"]);
            assert_eq!(std::fs::read_to_string(root.join("access.json")).unwrap(), before);
        });
    }
}

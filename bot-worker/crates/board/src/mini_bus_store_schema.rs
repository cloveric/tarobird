//! `src/state/mini-bus-store-schema.ts`
use serde::{Serialize, Serializer};
use tb_js::json::{Map, Value, safe_integer};
use tb_js::object_order::order_map;
use tb_js::{number, obj, z};

tb_js::schema! {
    pub fn mini_bus_peer_record_schema() = z::object([
        ("name", z::string().min(1)),
        ("chatId", z::number()),
        ("messageThreadId", z::number().optional()),
        ("conversationKey", z::string().min(1)),
        ("createdAt", z::string()),
        ("updatedAt", z::string()),
    ]).passthrough();

    pub fn mini_bus_group_record_schema() = z::object([
        ("peers", z::array(mini_bus_peer_record_schema()).optional()),
        ("parallel", z::array(z::string()).optional()),
        ("chain", z::array(z::string()).optional()),
        ("verifier", z::string().optional()),
        ("roles", z::record(z::string(), z::string()).optional()),
        ("crew", z::object([
            ("maxResearchQuestions", z::number().optional()),
            ("maxRevisionRounds", z::number().optional()),
        ]).passthrough().optional()),
    ]).passthrough();

    pub fn mini_bus_store_state_schema() = z::object([
        ("groups", z::record(z::string(), mini_bus_group_record_schema()).optional()),
    ]).passthrough();
}

/// A registered topic, with whatever other keys the file has for it.
#[derive(Clone, Debug, PartialEq)]
pub struct MiniBusPeerRecord(pub Map<String, Value>);

impl MiniBusPeerRecord {
    fn text(&self, key: &str) -> &str {
        self.0.get(key).and_then(Value::as_str).unwrap_or("")
    }
    pub fn name(&self) -> &str {
        self.text("name")
    }
    pub fn chat_id(&self) -> i64 {
        self.0.get("chatId").and_then(safe_integer).unwrap_or(0)
    }
    pub fn message_thread_id(&self) -> Option<i64> {
        self.0.get("messageThreadId").and_then(safe_integer)
    }
    pub fn conversation_key(&self) -> &str {
        self.text("conversationKey")
    }
    pub fn created_at(&self) -> &str {
        self.text("createdAt")
    }
    pub fn updated_at(&self) -> &str {
        self.text("updatedAt")
    }
}

/// Whole numbers, but as large as a hand-edited file says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MiniBusCrewOptions {
    pub max_research_questions: f64,
    pub max_revision_rounds: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MiniBusCrewRole {
    Researcher,
    Analyst,
    Writer,
    Reviewer,
}

impl MiniBusCrewRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Researcher => "researcher",
            Self::Analyst => "analyst",
            Self::Writer => "writer",
            Self::Reviewer => "reviewer",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MiniBusGroupRecord {
    pub peers: Vec<MiniBusPeerRecord>,
    pub parallel: Vec<String>,
    pub chain: Vec<String>,
    pub verifier: Option<String>,
    /// In the order the roles were given.
    pub roles: Vec<(MiniBusCrewRole, String)>,
    pub crew: MiniBusCrewOptions,
}

impl MiniBusGroupRecord {
    /// `group.roles[role]`
    pub fn role(&self, role: MiniBusCrewRole) -> Option<&str> {
        self.roles.iter().find(|(known, _)| *known == role).map(|(_, name)| name.as_str())
    }

    pub fn to_value(&self) -> Value {
        let roles: Map<String, Value> = self.roles.iter().map(|(role, name)| (role.as_str().to_owned(), name.as_str().into())).collect();
        obj! {
            "peers": self.peers.iter().map(|peer| Value::Object(peer.0.clone())).collect::<Vec<_>>(),
            "parallel": self.parallel,
            "chain": self.chain,
            "roles": roles,
            "crew": obj! {
                "maxResearchQuestions": number::to_value(self.crew.max_research_questions),
                "maxRevisionRounds": number::to_value(self.crew.max_revision_rounds),
            },
            "verifier" ?: self.verifier.as_deref(),
        }
    }
}

/// Groups by chat id, in the order of the file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MiniBusStoreState {
    pub groups: Vec<(String, MiniBusGroupRecord)>,
}

impl Serialize for MiniBusStoreState {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut groups: Map<String, Value> = self.groups.iter().map(|(chat_id, group)| (chat_id.clone(), group.to_value())).collect();
        // An object in JavaScript keeps ids without a sign first, by size.
        order_map(&mut groups);
        obj! { "groups": groups }.serialize(serializer)
    }
}

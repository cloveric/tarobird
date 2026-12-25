//! `src/client-protocol/group-recipients.ts`
use tb_js::{schema, z};

schema! {
    fn local_key() = z::string().regex(r"^local:[A-Za-z0-9_-]{1,128}$", "");
    pub fn remote_group_recipient_key_schema() = z::string().max(260).regex(r"^remote:[A-Za-z0-9_-]{1,128}:[A-Za-z0-9_-]{1,128}$", "");
    pub fn group_recipient_key_schema() = z::union([local_key(), remote_group_recipient_key_schema()]);
    pub fn group_recipient_keys_schema() = z::array(group_recipient_key_schema()).max(64);
}

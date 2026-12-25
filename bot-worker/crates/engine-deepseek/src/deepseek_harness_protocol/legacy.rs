//! The event streams of a harness without a launch token: one socket for
//! sessions, one for the host.
use tb_js::{Res, json};

use super::frames::server_request;
use super::{Client, Target};

impl Client {
    pub(super) fn legacy_opened(&self, id: u64, target: Target) {
        let Some(generation) = self.generation().filter(|generation| generation.id == id && !generation.connected.is_settled()) else { return };
        let mut open = generation.open.get();
        open[usize::from(target == Target::Host)] = true;
        generation.open.set(open);
        if open == [true, true] {
            self.ready(id);
        }
    }

    pub(super) fn legacy_frame(&self, id: u64, target: Target, raw: &str) -> Res {
        self.deliver(id, target, server_request(json::parse(raw)?)?);
        Ok(())
    }
}

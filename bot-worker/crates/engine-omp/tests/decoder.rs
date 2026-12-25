//! `tests/omp-rpc-decoder.test.ts`
mod common;

use common::*;
use std::rc::Rc;
use tb_engine_omp::omp_rpc_client::{OmpRpcClient, OmpRpcClientOptions};
use tb_engine_omp::omp_rpc_protocol::*;
use tb_js::{Promise, Value, json};

const MAX_FRAME_BYTES: usize = 128;

fn ready() -> Value {
    json!({ "type": "ready", "protocolVersion": 2, "maxFrameBytes": MAX_FRAME_BYTES })
}

/// A record of exactly the announced size plus `extra` bytes.
fn ordinary_frame(extra: usize) -> Vec<u8> {
    let frame = |text: String| encode_omp_record(&json!({ "type": "command_output", "text": text })).into_bytes();
    let empty = frame("汉".into()).len();
    frame(format!("汉{}", "x".repeat(MAX_FRAME_BYTES + extra - empty)))
}

fn parsed(line: &[u8]) -> Value {
    tb_js::json::parse(std::str::from_utf8(line).unwrap().trim()).unwrap()
}

#[test]
fn accepts_exact_cap_unicode_frames_including_multiple_records_in_a_read() {
    let mut decoder = OmpFrameDecoder::new();
    let wire = ordinary_frame(0);
    let cut = wire.windows(3).position(|part| part == "汉".as_bytes()).unwrap() + 1;
    assert_eq!(decoder.push(&[encode_omp_record(&ready()).as_bytes(), &wire[..cut]].concat()).unwrap(), [ready()]);
    assert_eq!(decoder.push(&[&wire[cut..], &wire].concat()).unwrap(), [parsed(&wire), parsed(&wire)]);
    assert!(decoder.end().unwrap().is_empty());
}

#[test]
fn applies_the_announced_byte_limit_when_ready_and_the_next_frame_share_a_read() {
    let mut decoder = OmpFrameDecoder::new();
    assert!(error(decoder.push(&[encode_omp_record(&ready()).as_bytes(), &ordinary_frame(1)].concat())).is(OMP_FRAME_ERROR));
}

#[test]
fn limits_the_pending_fragment_before_another_newline_arrives() {
    let mut decoder = OmpFrameDecoder::new();
    let mut wire = ordinary_frame(2);
    wire.pop();
    decoder.push(encode_omp_record(&ready()).as_bytes()).unwrap();
    assert!(decoder.push(&wire[..50]).unwrap().is_empty());
    assert!(error(decoder.push(&wire[50..])).is(OMP_FRAME_ERROR));
}

#[test]
fn still_flushes_a_complete_final_v1_record_without_a_newline() {
    let mut decoder = OmpFrameDecoder::new();
    decoder.push(encode_omp_record(&json!({ "type": "ready", "protocolVersion": 1 })).as_bytes()).unwrap();
    let frame = json!({ "type": "command_output", "text": "Finished" });
    assert!(decoder.push(encode_omp_record(&frame).trim_end().as_bytes()).unwrap().is_empty());
    assert_eq!(decoder.end().unwrap(), [frame]);
}

#[test]
fn reports_a_truncated_chunk_sequence_to_a_pending_command_on_natural_process_close() {
    run(async {
        let omp = FakeOmp::new(|_, _| {});
        let child = omp.child();
        let start = OmpRpcClient::start(OmpRpcClientOptions {
            launch: launch(),
            cwd: ".".into(),
            spawn_fn: Some(Rc::new(move |_, _, _| Ok(child.clone()))),
            kill_process_tree_fn: Some(Rc::new(|_| Promise::resolved(()))),
            ..Default::default()
        });
        omp.send(json!({ "type": "ready", "protocolVersion": 2 }));
        let client = start.await.unwrap();
        let pending = {
            let client = client.clone();
            Promise::start(async move { client.get_state(None).await })
        };
        let payload = encode_omp_record(&json!({ "type": "response", "command": "get_state", "id": "omp_1", "success": true, "data": {} }));
        let payload = payload.trim_end().as_bytes();
        omp.send(json!({ "type": "rpc_chunk", "chunkId": "state", "index": 0, "count": 2, "byteLength": payload.len(), "data": tb_js::hash::base64(&payload[..20]) }));
        omp.exit(0);
        assert!(error(pending.await).is(OMP_FRAME_ERROR));
        let exit = client.exited().await.unwrap();
        assert!(!exit.expected && exit.fatal_error.unwrap().is(OMP_FRAME_ERROR));
    });
}

use super::*;
use crate::configuration::{
    Action,
    keymap::{KeyBinding, KeymapApply},
};
use std::collections::VecDeque;

struct Script(VecDeque<(Vec<u8>, Vec<u8>)>);
#[async_trait::async_trait]
impl CommandTransport for Script {
    async fn query(&mut self, command: &[u8]) -> Result<Vec<u8>> {
        let (expected, response) = self.0.pop_front().expect("unexpected command");
        assert_eq!(command, expected);
        Ok(response)
    }
}

#[tokio::test]
async fn physical_hw2_capability_reply_enables_routes_but_generic_ack_does_not() {
    let nonce = 0x13572468u32;
    let request = frame(0x9e, &[1, 0, 0x68, 0x24, 0x57, 0x13]);
    for (reply, expected) in [
        (frame(0x9e, &[0, 1, 0, 0x68, 0x24, 0x57, 0x13, 3, 4]), true),
        (frame(0x9e, &[0]), false),
        (frame(0x9e, &[0, 1, 0, 0x68, 0x24, 0x57, 0x13, 2, 4]), false),
    ] {
        let mut io = Script(vec![(request.clone(), reply)].into());
        assert_eq!(supported(&mut io, nonce).await.unwrap(), expected);
        assert!(io.0.is_empty());
    }
    let mut io = Script(vec![(request, frame(0x9e, &[0, 1, 0, 0, 0, 0, 0, 3, 4]))].into());
    assert_eq!(
        supported(&mut io, nonce).await.unwrap_err().0,
        "DEVICE_INVALID_RESPONSE"
    );
}

fn f18(token: u32) -> Vec<Vec<u8>> {
    commands(2, &frame(0x73, &[0x73, 2, 0, 109]), token).unwrap()
}

fn receipts(requests: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let token = &requests[0][12..16];
    let crc = &requests[0][8..12];
    requests
        .iter()
        .map(|request| {
            let mut payload = vec![0, 1, request[4]];
            payload.extend_from_slice(token);
            match request[4] {
                0x20 => {
                    payload.extend_from_slice(token);
                    payload.extend_from_slice(&[0, 0]);
                }
                0x21 => {
                    payload.push(2);
                    let offset = u16::from_le_bytes(request[10..12].try_into().unwrap());
                    payload.extend_from_slice(&(offset + request[12] as u16).to_le_bytes());
                    payload.push(request[12]);
                }
                0x22 => {
                    payload.push(2);
                    payload.extend_from_slice(crc);
                }
                _ => unreachable!(),
            }
            frame(0x9e, &payload)
        })
        .collect()
}

#[test]
fn f18_uses_single_mode_crc_transaction_and_preserves_other_keys() {
    let frames = f18(0x13572468);
    assert_eq!(frames.len(), 5);
    assert_eq!(
        frames[0],
        frame(
            0x9e,
            &[
                1, 0x20, 2, 102, 0, 0xb1, 0x81, 0x8e, 0x09, 0x68, 0x24, 0x57, 0x13
            ]
        )
    );
    let route: Vec<_> = frames[1..4]
        .iter()
        .flat_map(|f| f[13..f.len() - 2].iter().copied())
        .collect();
    assert_eq!(route.len(), ROUTE_BYTES);
    assert_eq!(&route[..5], &[0, 3, 0x73, 1, 109]);
    assert!(route[5..].iter().all(|&b| b == 0));
    assert_eq!(
        frames[4],
        frame(0x9e, &[1, 0x22, 0x68, 0x24, 0x57, 0x13, 2])
    );

    let request = KeymapApply {
        operation_id: "k1".into(),
        device_id: "x1".into(),
        base_token: "base".into(),
        mode: 2,
        keys: vec![
            KeyBinding {
                index: 0,
                action: Action::Shortcut {
                    modifiers: vec![],
                    key_code: 109,
                },
            },
            KeyBinding {
                index: 1,
                action: Action::Shortcut {
                    modifiers: vec![],
                    key_code: 40,
                },
            },
        ],
    };
    let original = super::super::commands::transaction_plan(&request.into()).unwrap();
    let other_key = original.groups[1].commands.clone();
    let save = original.save.clone();
    let plan = route_plan(original).unwrap();
    assert!(plan.groups[0].commands.iter().all(|f| f[2] == 0x9e));
    assert_eq!(plan.groups[1].commands, other_key);
    assert_eq!(plan.save, save);
}

#[test]
fn typed_receipts_require_the_matching_token_progress_and_commit_crc() {
    let requests = f18(0xddccbbaa);
    let replies = receipts(&requests);
    let mut pending = None;
    for (request, reply) in requests.iter().zip(&replies) {
        confirm(request, reply, &mut pending).unwrap();
    }
    assert!(pending.is_none());
    for index in 0..requests.len() {
        for field in if index == 0 {
            vec![6, 10, 14]
        } else if index == 4 {
            vec![6, 10, 11]
        } else {
            vec![6, 10, 11, 13]
        } {
            let mut pending = None;
            for earlier in 0..index {
                confirm(&requests[earlier], &replies[earlier], &mut pending).unwrap();
            }
            let mut bad = replies[index].clone();
            bad[field] ^= 1;
            assert_eq!(
                confirm(&requests[index], &bad, &mut pending).unwrap_err().0,
                "DEVICE_INVALID_RESPONSE"
            );
        }
        let mut pending = None;
        assert_eq!(
            confirm(&requests[index], &frame(0x9e, &[0]), &mut pending)
                .unwrap_err()
                .0,
            "DEVICE_INVALID_RESPONSE"
        );
    }
}

#[tokio::test]
async fn receipts_reassemble_even_when_tokens_contain_frame_delimiters() {
    use btleplug::api::{ValueNotification, bleuuid::uuid_from_u16};
    use futures_util::{StreamExt, stream};
    for reply in receipts(&f18(0xddccbbaa)) {
        for size in [1, 20] {
            let notifications = reply
                .chunks(size)
                .map(|bytes| ValueNotification {
                    service_uuid: uuid_from_u16(0x7340),
                    uuid: uuid_from_u16(0x7344),
                    value: bytes.to_vec(),
                })
                .collect::<Vec<_>>();
            let mut input = super::super::notifications::Notifications::new(
                Box::pin(stream::iter(notifications).chain(stream::pending())),
                Box::pin(stream::pending()),
            );
            assert_eq!(input.response(0x9e).await.unwrap(), reply);
        }
    }
}

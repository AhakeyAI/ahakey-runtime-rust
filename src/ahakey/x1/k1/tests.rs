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
async fn routing_requires_typed_capability_and_mode_scoped_writes() {
    {
        let nonce = 0x13572468u32;
        let request = frame(0x9e, &[1, 0, 0x68, 0x24, 0x57, 0x13]);
        for (reply, expected) in [
            (frame(0x9e, &[0, 1, 0, 0x68, 0x24, 0x57, 0x13, 3, 4]), true),
            (frame(0x9e, &[0]), false),
            (frame(0x9e, &[1]), false),
            (frame(0x9e, &[1, 1, 0, 0x68, 0x24, 0x57, 0x13]), false),
            (frame(0x9e, &[0, 1, 0, 0x68, 0x24, 0x57, 0x13, 2, 4]), false),
            (frame(0x9e, &[0, 1, 0, 0x68, 0x24, 0x57, 0x13, 1, 4]), false),
            (frame(0x9e, &[0, 1, 0, 0x68, 0x24, 0x57, 0x13, 7, 4]), false),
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

    {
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
            voice: None,
            operation_id: "k1".into(),
            device_id: "x1".into(),
            base_token: "base".into(),
            mode: 2,
            keys: vec![
                KeyBinding {
                    description: None,
                    baseline: None,
                    index: 0,
                    action: Action::Shortcut {
                        modifiers: vec![],
                        key_code: 109,
                    },
                },
                KeyBinding {
                    description: None,
                    baseline: None,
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

    for index in [0, 1] {
        let request = KeymapApply {
            voice: None,
            operation_id: "probe-gate".into(),
            device_id: "x1-test".into(),
            base_token: "current".into(),
            mode: 0,
            keys: vec![KeyBinding {
                index,
                action: Action::Shortcut {
                    modifiers: vec![],
                    key_code: 109,
                },
                description: None,
                baseline: None,
            }],
        };
        let plan = || {
            super::super::commands::transaction_plan(&crate::operation::Mutation::Keymap(
                request.clone(),
            ))
            .unwrap()
        };
        if index == 0 {
            assert_eq!(
                connection_plan(plan(), None).err().unwrap().0,
                "CAPABILITY_UNVERIFIED"
            );
            assert_eq!(
                connection_plan(plan(), Some(true)).unwrap().groups[0].commands[0][2],
                0x9e
            );
        } else {
            assert!(connection_plan(plan(), None).is_ok());
        }
        assert_eq!(
            connection_plan(plan(), Some(false)).unwrap().groups[0].commands[0][2],
            0x73
        );
    }

    {
        use crate::operation::Mutation;
        let mut request = KeymapApply {
            voice: None,
            operation_id: "consumer".into(),
            device_id: "x1".into(),
            base_token: "base".into(),
            mode: 2,
            keys: vec![KeyBinding {
                index: 0,
                action: Action::Consumer { usage: 0xcf },
                description: Some("Dictation".into()),
                baseline: None,
            }],
        };
        request.validate().unwrap();
        assert!(super::super::commands::keymap_commands(&request).is_err());
        let plan = || {
            super::super::commands::transaction_plan(&Mutation::Keymap(request.clone())).unwrap()
        };
        assert_eq!(
            connection_plan(plan(), None).unwrap_err().0,
            "CAPABILITY_UNVERIFIED"
        );
        assert_eq!(
            connection_plan(plan(), Some(false)).unwrap_err().0,
            "UNSUPPORTED_CAPABILITY"
        );
        let confirmed = connection_plan(plan(), Some(true)).unwrap();
        let frames = &confirmed.groups[0].commands;
        assert!(frames.iter().all(|f| f[2] == 0x9e));
        let bytes = frames[1..4]
            .iter()
            .flat_map(|f| f[13..f.len() - 2].iter().copied())
            .collect::<Vec<_>>();
        assert_eq!(&bytes[..4], &[1, 2, 0xcf, 0]);
        assert!(bytes[4..].iter().all(|b| *b == 0));
        assert_eq!(frames[0][5], 2);
        assert_eq!(frames.last().unwrap()[9], 2);
        assert_eq!(
            confirmed.groups[1].commands,
            vec![frame(0x73, &[&[0x75, 2, 0][..], b"Dictation"].concat())]
        );
        let replies = receipts(frames);
        let mut pending = None;
        for (request, reply) in frames.iter().zip(replies) {
            confirm(request, &reply, &mut pending).unwrap();
        }
        request.keys[0].index = 1;
        assert!(request.validate().is_err());
        request.keys[0].index = 0;
        request.keys[0].action = Action::Consumer { usage: 0 };
        assert!(request.validate().is_err());
    }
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

#[tokio::test]
async fn receipt_framing_offset_and_transfer_correlation() {
    {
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

    {
        use btleplug::api::{ValueNotification, bleuuid::uuid_from_u16};
        use futures_util::{StreamExt, stream};
        let commands = f18(0xddccbbaa);
        for (command, reply) in commands.iter().zip(receipts(&commands)) {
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
                assert_eq!(input.response(command).await.unwrap(), reply);
            }
        }
    }

    {
        use btleplug::api::{ValueNotification, bleuuid::uuid_from_u16};
        use futures_util::{StreamExt, stream};
        let requests = f18(0x13572468);
        let replies = receipts(&requests);
        for (index, (request, expected)) in requests.iter().zip(&replies).enumerate() {
            let mut wrong_token = expected.clone();
            wrong_token[6] ^= 1;
            let mut wrong_selector = expected.clone();
            // Begin echoes the token again; chunks/commit echo the selected mode.
            wrong_selector[10] ^= 1;
            let mut wrong_progress = expected.clone();
            if index > 0 && index < requests.len() - 1 {
                wrong_progress[11] ^= 1;
            } else {
                wrong_progress[4] = 2;
            }
            let frames = [
                wrong_token,
                wrong_selector,
                wrong_progress,
                expected.clone(),
            ]
            .concat();
            let notifications = frames
                .chunks(1)
                .map(|value| ValueNotification {
                    service_uuid: uuid_from_u16(0x7340),
                    uuid: uuid_from_u16(0x7344),
                    value: value.to_vec(),
                })
                .collect::<Vec<_>>();
            let mut input = super::super::notifications::Notifications::new(
                Box::pin(stream::iter(notifications).chain(stream::pending())),
                Box::pin(stream::pending()),
            );
            assert_eq!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(100),
                    input.response(request)
                )
                .await
                .unwrap()
                .unwrap(),
                *expected
            );
        }
    }
}

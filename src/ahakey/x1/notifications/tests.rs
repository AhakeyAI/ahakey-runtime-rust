use super::*;
use crate::ahakey::x1::commands::frame;
use futures_util::stream;
use std::time::Duration;

const CATALOG: &[u8] = b"x1-c582-hw1-p1-1.0.0-r001";

fn session(frames: Vec<Vec<u8>>) -> Notifications {
    Notifications::new(
        Box::pin(
            stream::iter(frames.into_iter().map(|value| ValueNotification {
                service_uuid: uuid_from_u16(0x7340),
                uuid: uuid_from_u16(0x7344),
                value,
            }))
            .chain(stream::pending()),
        ),
        Box::pin(stream::pending()),
    )
}
fn status(mode: u8, brightness: u8) -> Vec<u8> {
    vec![
        0xaa, 0xbb, 0, 82, 0, 1, 4, mode, 0, 1, brightness, 0xcc, 0xdd,
    ]
}
fn mode(mode: u8, sequence: u8) -> Vec<u8> {
    vec![0xaa, 0xbb, 0x9b, 0, mode, 1, sequence, 0xcc, 0xdd]
}

#[tokio::test]
async fn fragmented_binary_replies_preserve_order_and_bound_partial_data() {
    {
        let catalog = frame(0x9f, &[&[0][..], CATALOG].concat());
        let mut binding = vec![0, 0, 0, 0x73, 49];
        binding.extend_from_slice(&[7; 49]);
        // First MTU-23 chunk ends in CC DD; the next starts in AA BB.
        binding[15..19].copy_from_slice(&[0xcc, 0xdd, 0xaa, 0xbb]);
        binding.extend_from_slice(&[4, 0xaa, 0xbb, 0xcc, 0xdd]);
        let key = frame(0x87, &binding);
        assert_eq!(key.len(), 64);
        let resource = frame(
            0x88,
            &[0, 3, 0, 1, 0, 0, 0x70, 0, 0, 0xaa, 0xbb, 0xcc, 0xdd],
        );
        let switch = frame(
            0x97,
            &[0, 0, 2, 0, 0, 3, 6, 0x73, 4, 0xaa, 0xbb, 0xcc, 0xdd],
        );
        for expected in [catalog, key, resource, switch] {
            for chunk in [1, 20, expected.len()] {
                let fragments = expected.chunks(chunk).map(<[u8]>::to_vec).collect();
                let actual = tokio::time::timeout(
                    Duration::from_millis(100),
                    session(fragments).response(&request_for(&expected)),
                )
                .await
                .expect("fragmented replies must complete without splitting binary payloads")
                .unwrap();
                assert_eq!(actual, expected, "chunk size {chunk}");
            }
        }
    }

    {
        let catalog = frame(0x9f, &[&[0][..], CATALOG].concat());
        let mut invalid = mode(2, 1);
        invalid[3] = 1;
        let mut unknown_lever = status(1, 61);
        unknown_lever[9] = 2;
        let mut automatic = status(1, 61);
        automatic[9] = 0;
        let frames = [
            status(0, 35),
            catalog.clone(),
            mode(4, 1),
            invalid,
            frame(0x85, &[0]),
            mode(3, 255),
            frame(0x85, &[0]),
            status(3, 61),
            mode(1, 0),
            unknown_lever,
            automatic,
        ]
        .concat();
        let mut input = session(frames.chunks(20).map(<[u8]>::to_vec).collect());
        input.response(&frame(0, &[])).await.unwrap();
        assert_eq!(input.next_state().await.unwrap().work_mode, 0);
        assert_eq!(input.response(&frame(0x9f, &[])).await.unwrap(), catalog);
        input.response(&frame(0x85, &[50])).await.unwrap();
        // Invalid notifications must not publish a state before the next valid mode.
        assert_eq!(input.next_state().await.unwrap().work_mode, 3);
        input.response(&frame(0x85, &[50])).await.unwrap();
        input.response(&frame(0, &[])).await.unwrap();
        let state = input.next_state().await.unwrap();
        assert_eq!((state.work_mode, state.brightness), (3, Some(61)));
        assert_eq!(input.next_state().await.unwrap().work_mode, 1);
        assert_eq!(input.next_state().await.unwrap().lever_position, None);
        assert_eq!(input.next_state().await.unwrap().lever_position, Some(0));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), input.next_state())
                .await
                .is_err()
        );
    }

    {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let (disconnect, mut losses) = tokio::sync::mpsc::unbounded_channel();
        let mut input = Notifications::new(
            Box::pin(stream::poll_fn(move |cx| receiver.poll_recv(cx))),
            Box::pin(stream::poll_fn(move |cx| losses.poll_recv(cx))),
        );
        let notify = |value: Vec<u8>| ValueNotification {
            service_uuid: uuid_from_u16(0x7340),
            uuid: uuid_from_u16(0x7344),
            value,
        };
        let catalog = frame(0x9f, &[&[0][..], CATALOG].concat());
        sender.send(notify(catalog[..20].to_vec())).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), input.next_state())
                .await
                .is_err()
        );
        let mut unrelated = notify(vec![0xcc, 0xdd]);
        unrelated.uuid = uuid_from_u16(0x7343);
        sender.send(unrelated.clone()).unwrap();
        unrelated.uuid = uuid_from_u16(0x7344);
        unrelated.service_uuid = uuid_from_u16(0x180f);
        sender.send(unrelated).unwrap();
        sender.send(notify(catalog[20..].to_vec())).unwrap();
        assert_eq!(
            tokio::time::timeout(
                Duration::from_millis(100),
                input.response(&frame(0x9f, &[]))
            )
            .await
            .unwrap()
            .unwrap(),
            catalog
        );
        // A partial frame must not prevent a disconnect from waking the consumer.
        sender.send(notify(vec![0xaa, 0xbb, 0x87, 0])).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), input.next_state())
                .await
                .is_err()
        );
        disconnect.send(()).unwrap();
        assert_eq!(
            input.response(&frame(0x87, &[0, 0])).await.unwrap_err().0,
            "DEVICE_DISCONNECTED"
        );
    }

    {
        let mut overlong = vec![0xaa, 0xbb, 0x9f, 0];
        overlong.resize(256, b'x');
        let mut input = session(overlong.chunks(20).map(<[u8]>::to_vec).collect());
        let error = tokio::time::timeout(
            Duration::from_millis(100),
            input.response(&frame(0x9f, &[])),
        )
        .await
        .expect("overlong replies must fail without waiting for the command timeout")
        .unwrap_err();
        assert_eq!(error.0, "DEVICE_INVALID_RESPONSE");
    }
}

#[tokio::test]
async fn response_routing_distinguishes_typed_status_and_error_correlations() {
    for code in [2, 3] {
        let error = frame(0x87, &[code]);
        assert_eq!(
            session(vec![error.clone()])
                .response(&frame(0x87, &[0, 0]))
                .await
                .unwrap(),
            error
        );
    }
    for code in [2, 3] {
        let expected = frame(0x87, &[0, 0, 0, 0, 0, 0]);
        let mut input = session(vec![frame(0x87, &[code, 0]), expected.clone()]);
        assert_eq!(
            input.response(&frame(0x87, &[0, 0])).await.unwrap(),
            expected
        );
    }
    for (opcode, payload) in [(0x87, vec![1]), (0x85, vec![3])] {
        assert_eq!(
            session(vec![frame(opcode, &payload)])
                .response(&frame(opcode, &[0, 0]))
                .await
                .unwrap_err()
                .0,
            "DEVICE_REJECTED"
        );
    }

    {
        let cases = [
            (
                frame(0x87, &[2, 1]),
                frame(0x87, &[0, 2, 0, 0, 0, 0]),
                frame(0x87, &[0, 2, 1, 0, 0, 0]),
            ),
            (
                frame(0x88, &[1, 2, 3]),
                frame(0x88, &[0, 1, 1, 3, 4]),
                frame(0x88, &[0, 1, 2, 3, 4]),
            ),
            (
                frame(0x88, &[2, 7]),
                frame(0x88, &[0, 2, 6, 0, 0]),
                frame(0x88, &[0, 2, 7, 0, 0]),
            ),
            (
                frame(0x88, &[0]),
                frame(0x88, &[0, 1, 0, 0, 4]),
                frame(0x88, &[0, 0, 50]),
            ),
        ];
        for (request, stale, expected) in cases {
            let mut input = session(vec![stale, status(2, 61), expected.clone()]);
            let actual = tokio::time::timeout(Duration::from_millis(100), input.response(&request))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                actual, expected,
                "a different selector must not complete this query"
            );
            assert_eq!(input.next_state().await.unwrap().brightness, Some(61));
        }
    }

    {
        let expected = frame(0x95, &[0, 30, 0]);
        let mut input = session(vec![frame(0x95, &[0]), expected.clone()]);
        assert_eq!(input.response(&frame(0x95, &[])).await.unwrap(), expected);
    }

    {
        let request = frame(0x9e, &[1, 0, 7, 0, 0, 0]);
        let expected = frame(0x9e, &[0, 1, 0, 7, 0, 0, 0, 3, 4]);
        for stale in [
            frame(0x9e, &[0, 1, 0, 6, 0, 0, 0, 3, 4]),
            frame(0x9e, &[1, 1, 0, 6, 0, 0, 0]),
        ] {
            let mut input = session(vec![stale, expected.clone()]);
            assert_eq!(input.response(&request).await.unwrap(), expected);
        }
    }

    {
        let request = frame(0x9e, &[1, 0, 1, 0, 0, 0]);
        let expected = frame(0x9e, &[0, 1, 0, 1, 0, 0, 0, 3, 4]);
        let stale_error = frame(0x9e, &[1, 1, 0, 0xaa, 0xbb, 0xcc, 0xdd]);
        let acr3 = frame(
            0x9e,
            &[
                0, 3, 0x40, 4, 0xaa, 0xbb, 0xcc, 0xdd, 0xaa, 0xbb, 0xcc, 0xdd,
            ],
        );
        let acr4 = frame(0x9e, &[1, 4, 0x40, 0, 0xbb, 0xcc, 0xdd]);
        let bytes = [stale_error, acr3, acr4, expected.clone()].concat();
        for chunk in [1, 20, bytes.len()] {
            let mut input = session(bytes.chunks(chunk).map(<[u8]>::to_vec).collect());
            let reply = tokio::time::timeout(Duration::from_millis(100), input.response(&request))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reply, expected);
        }
    }

    {
        let request = frame(0x9e, &[1, 0, 7, 0, 0, 0]);
        for expected in [frame(0x9e, &[1]), frame(0x9e, &[1, 1, 0, 7, 0, 0, 0])] {
            let (mut input, sender, _disconnect) = channel();
            assert_eq!(
                input
                    .exchange(&request, async {
                        sender.send(notify(expected.clone())).unwrap();
                        Ok(())
                    })
                    .await
                    .unwrap(),
                expected
            );
            let state = input
                .exchange(&frame(0, &[]), async {
                    sender.send(notify(status(1, 60))).unwrap();
                    Ok(())
                })
                .await
                .unwrap();
            assert_eq!(state, status(1, 60));
        }
    }

    {
        let mut expected = status(2, 70);
        expected[4..6].copy_from_slice(&[0xcc, 0xdd]);
        for chunk in [1, 20] {
            let mut input = session(expected.chunks(chunk).map(<[u8]>::to_vec).collect());
            assert_eq!(
                tokio::time::timeout(Duration::from_millis(100), input.response(&frame(0, &[])))
                    .await
                    .unwrap()
                    .unwrap(),
                expected
            );
        }
    }
}

fn request_for(reply: &[u8]) -> Vec<u8> {
    match reply[2] {
        0x87 => frame(0x87, &reply[4..6]),
        0x88 => frame(0x88, &reply[4..6]),
        opcode => frame(opcode, &[]),
    }
}

fn notify(value: Vec<u8>) -> ValueNotification {
    ValueNotification {
        service_uuid: uuid_from_u16(0x7340),
        uuid: uuid_from_u16(0x7344),
        value,
    }
}
fn channel() -> (
    Notifications,
    tokio::sync::mpsc::UnboundedSender<ValueNotification>,
    tokio::sync::mpsc::UnboundedSender<()>,
) {
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let (disconnect, mut losses) = tokio::sync::mpsc::unbounded_channel();
    let input = Notifications::new(
        Box::pin(stream::poll_fn(move |cx| receiver.poll_recv(cx))),
        Box::pin(stream::poll_fn(move |cx| losses.poll_recv(cx))),
    );
    (input, sender, disconnect)
}

#[tokio::test]
async fn exchange_disposes_of_stale_replies_on_cancel_and_disconnect() {
    {
        let (mut input, sender, _disconnect) = channel();
        let command = frame(0x85, &[50]);
        let ack = frame(0x85, &[0]);
        input
            .exchange(&command, async {
                sender
                    .send(notify([status(2, 50), ack.clone(), ack].concat()))
                    .unwrap();
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(input.next_state().await.unwrap().brightness, Some(50));
        let error = input
            .exchange(&command, async {
                sender.send(notify(frame(0x85, &[1]))).unwrap();
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(
            error.0, "DEVICE_REJECTED",
            "the duplicate old success must not acknowledge the rejected write"
        );
    }

    for cancel_during_write in [false, true] {
        let (mut input, sender, _disconnect) = channel();
        let calls = std::cell::Cell::new(0);
        let command = frame(0x85, &[50]);
        let cancelled = tokio::time::timeout(
            Duration::from_millis(20),
            input.exchange(&command, async {
                calls.set(calls.get() + 1);
                if cancel_during_write {
                    std::future::pending::<()>().await;
                }
                Ok(())
            }),
        )
        .await;
        assert!(cancelled.is_err());
        sender.send(notify(frame(0x85, &[0]))).unwrap();
        assert_eq!(
            input
                .exchange(&command, async {
                    calls.set(calls.get() + 1);
                    Ok(())
                })
                .await
                .unwrap_err()
                .0,
            "DEVICE_DISCONNECTED"
        );
        assert_eq!(
            calls.get(),
            1,
            "a cancelled connection must fail before a new GATT write"
        );
        assert_eq!(
            input.next_state().await.unwrap_err().0,
            "DEVICE_DISCONNECTED"
        );
        // A genuinely new stream/connection can send and receive normally.
        let (mut replacement, replacement_sender, _replacement_disconnect) = channel();
        assert_ne!(input.connection_id, replacement.connection_id);
        replacement
            .exchange(&command, async {
                replacement_sender.send(notify(frame(0x85, &[0]))).unwrap();
                Ok(())
            })
            .await
            .unwrap();
    }

    for read_state in [false, true] {
        let (mut input, sender, disconnect) = channel();
        sender
            .send(notify([status(0, 50), frame(0x85, &[0])].concat()))
            .unwrap();
        input.response(&frame(0, &[])).await.unwrap();
        disconnect.send(()).unwrap();
        let error = if read_state {
            input.next_state().await.unwrap_err()
        } else {
            input.response(&frame(0x85, &[50])).await.unwrap_err()
        };
        assert_eq!(error.0, "DEVICE_DISCONNECTED");
        assert!(input.state.is_none());
        assert_eq!(
            input.response(&frame(0x85, &[50])).await.unwrap_err().0,
            "DEVICE_DISCONNECTED"
        );
    }
}

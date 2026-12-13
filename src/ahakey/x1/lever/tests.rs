use super::*;
use crate::ahakey::lever::{AssignedAction, valid_action};
use std::collections::VecDeque;
struct Probe {
    replies: VecDeque<(Vec<u8>, Vec<u8>)>,
}
#[async_trait::async_trait]
impl CommandTransport for Probe {
    async fn query(&mut self, request: &[u8]) -> Result<Vec<u8>> {
        let (expected, reply) = self.replies.pop_front().expect("unexpected query");
        assert_eq!(request, expected);
        Ok(reply)
    }
}
fn state(position: u8) -> Vec<u8> {
    vec![0xaa, 0xbb, 0, 80, 50, 1, 0, 2, 6, position, 60, 0xcc, 0xdd]
}
#[tokio::test]
async fn native_binding_policy_uses_actions_not_physical_direction() {
    for position in [0, 1] {
        let mut io = Probe {
            replies: [
                (frame(0, &[]), state(position)),
                (
                    frame(0x9f, &[]),
                    frame(0x9f, b"\0x1-c582-hw2-p1-1.0.1-r001"),
                ),
                // Native WS2: upper is disabled, lower is automatic.
                (frame(0x97, &[]), frame(0x97, &[0, position, 2, 2, 0, 0, 0])),
                (frame(0, &[]), state(position)),
            ]
            .into(),
        };
        let (current, _, binding) = read(&mut io).await.unwrap();
        assert_eq!(
            binding.unwrap().assigned_action(current.lever_position),
            Some(if position == 0 {
                AssignedAction::Disabled
            } else {
                AssignedAction::Automatic
            })
        );
        assert!(io.replies.is_empty());
    }
}
#[tokio::test]
async fn moving_after_binding_read_revokes_the_observation() {
    let mut io = Probe {
        replies: [
            (frame(0, &[]), state(1)),
            (
                frame(0x9f, &[]),
                frame(0x9f, b"\0x1-c582-hw1-p1-1.0.1-r001"),
            ),
            (frame(0x97, &[]), frame(0x97, &[0, 1, 2, 0, 0, 0, 0])),
            (frame(0, &[]), state(0)),
        ]
        .into(),
    };
    let (current, _, bindings) = read(&mut io).await.unwrap();
    assert_eq!(
        bindings.unwrap().assigned_action(current.lever_position),
        None
    );
}
#[tokio::test]
async fn exact_legacy_ack_needs_independent_status_and_never_queries_ws2() {
    let mut io = Probe {
        replies: [
            (frame(0, &[]), state(0)),
            (frame(0x9f, &[]), frame(0x9f, &[0])),
            (frame(0, &[]), state(0)),
        ]
        .into(),
    };
    let (current, identity, bindings) = read(&mut io).await.unwrap();
    assert_eq!(identity.status, IdentityStatus::Legacy);
    assert_eq!(
        bindings.unwrap().assigned_action(current.lever_position),
        Some(AssignedAction::Automatic)
    );
    assert!(io.replies.is_empty());
}
#[test]
fn malformed_binding_reads_and_actions_never_grant_approval() {
    for payload in [
        vec![0],
        vec![0, 0, 2, 0, 0],
        vec![0, 0, 2, 0, 1, 4, 1, 0],
        vec![0, 0, 2, 4, 0, 1, 0],
        vec![0, 0, 2, 0, 0, 1, 0, 99],
    ] {
        assert!(decode(&frame(0x97, &payload)).is_err());
    }
    let unknown = decode(&frame(0x97, &[0, 255, 2, 0, 0, 1, 0])).unwrap();
    assert_eq!(unknown.assigned_action(None), None);
    for (bytes, expected) in [
        (vec![0x73, 2, 0xe0, 4], Some(AssignedAction::Shortcut)),
        (vec![0x74, 4, 1, 4, 2, 4], Some(AssignedAction::Macro)),
        (vec![0x74, 2, 1, 4], None), // stuck key
        (vec![0x73, 2, 4, 4], None), // duplicate key
        (vec![0x74, 2, 2, 4], None), // unmatched key-up
        (vec![0x73, 0], None),
    ] {
        let position = Position {
            bind_type: 3,
            action: bytes,
        };
        assert_eq!(position.assigned_action(), expected);
    }
    assert!(valid_action(&[0x74, 4, 1, 4, 4, 0]));
}

#[test]
fn native_two_position_write_vectors_and_shared_budget() {
    let p = |bind_type, action| Position { bind_type, action };
    assert_eq!(
        command(&[p(0, vec![]), p(1, vec![])]).unwrap(),
        vec![0xaa, 0xbb, 0x97, 1, 0, 0, 1, 0, 0xcc, 0xdd]
    );
    assert_eq!(
        command(&[p(3, vec![0x73, 2, 0xe0, 4]), p(2, vec![])]).unwrap(),
        vec![
            0xaa, 0xbb, 0x97, 1, 3, 4, 0x73, 2, 0xe0, 4, 2, 0, 0xcc, 0xdd
        ]
    );
    let mut macro_action = vec![0x74, 50];
    macro_action.extend([0; 50]);
    assert_eq!(
        command(&[p(3, macro_action.clone()), p(2, vec![])])
            .unwrap()
            .len(),
        62
    );
    assert!(command(&[p(3, macro_action), p(3, vec![0x73, 1, 4])]).is_err());
    assert!(command(&[p(3, vec![0x74, 2, 1, 4]), p(1, vec![])]).is_err());
}

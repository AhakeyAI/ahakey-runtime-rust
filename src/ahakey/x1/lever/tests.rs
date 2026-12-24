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
async fn lever_actions_require_valid_bindings_and_independent_status() {
    for (position, observed, upper, expected) in [
        (0, 0, 2, Some(AssignedAction::Disabled)),
        (1, 1, 2, Some(AssignedAction::Automatic)),
        (1, 0, 0, None), // A physical move invalidates the earlier binding.
    ] {
        let revision: &[u8] = if position == observed {
            b"\0x1-c582-hw2-p1-1.0.1-r001"
        } else {
            b"\0x1-c582-hw1-p1-1.0.1-r001"
        };
        let mut io = Probe {
            replies: [
                (frame(0, &[]), state(position)),
                (frame(0x9f, &[]), frame(0x9f, revision)),
                (
                    frame(0x97, &[]),
                    frame(0x97, &[0, position, 2, upper, 0, 0, 0]),
                ),
                (frame(0, &[]), state(observed)),
            ]
            .into(),
        };
        let (current, _, binding) = read(&mut io).await.unwrap();
        assert_eq!(
            binding.unwrap().assigned_action(current.lever_position),
            expected
        );
        assert!(io.replies.is_empty());
    }

    {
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

    {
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
}

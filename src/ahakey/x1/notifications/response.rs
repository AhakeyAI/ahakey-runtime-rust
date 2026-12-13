//! Request correlation, separate from decoding a field's value or proving support.
//! Based on native Studio e25e23f DeviceResponseMatcher and K1OutputRouteProtocol.
use crate::ahakey::x1::{commands::valid_frame, state::X1State};

pub(super) fn matches(request: &[u8], reply: &[u8]) -> bool {
    if !valid_frame(request) || !valid_frame(reply) || reply.len() < 6 || request[2] != reply[2] {
        return false;
    }
    let opcode = request[2];
    if opcode == 0 {
        return request.len() == 5
            && matches!(reply.len(), 12 | 13)
            && X1State::from_bytes(reply).is_some();
    }
    if opcode == 0x9e {
        return k1(request, reply);
    }
    // Legacy errors have no selector. They belong only to the sole outstanding
    // command on a synchronized connection, never to a later connection.
    if reply[3] != 0 {
        return reply.len() == 6;
    }
    match opcode {
        0x83 => request.len() == 6 && reply.len() >= 15 && reply[4] == request[3],
        0x87 => {
            if request.len() != 7 || request[3] >= 4 || request[4] >= 4 {
                return false;
            }
            // A legacy generic ACK ends an unsupported probe; the field decoder
            // must never treat it as a value or capability proof.
            if reply.len() == 6 {
                return true;
            }
            if !(11..=64).contains(&reply.len()) || reply[4..6] != request[3..5] {
                return false;
            }
            let description = 8 + reply[7] as usize;
            description < reply.len() - 2
                && description + 3 + reply[description] as usize == reply.len()
                && (reply[6] != 0 || reply[7] == 0)
        }
        0x88 => display(request, reply),
        0x95 => reply.len() == if request.len() == 5 { 8 } else { 6 },
        0x96 => {
            if request.len() == 5 {
                matches!(reply.len(), 6 | 7)
            } else {
                reply.len() == 6
            }
        }
        0x97 => {
            if request.len() != 5 {
                return reply.len() == 6;
            }
            if reply.len() < 12 || reply[5] != 2 {
                return false;
            }
            let mut end = 6;
            for _ in 0..2 {
                if end + 2 > reply.len() - 2 {
                    return false;
                }
                end += 2 + reply[end + 1] as usize;
            }
            end + 2 == reply.len()
        }
        0x9f => request.len() == 5,
        // All remaining commands currently sent by X1 are legacy writes.
        // Do not let a long read response count as a write acknowledgement.
        _ => reply.len() == 6,
    }
}

fn display(request: &[u8], reply: &[u8]) -> bool {
    if request.len() < 6 {
        return false;
    }
    let (request_len, reply_len, selector_len) = match request[3] {
        0 => (6, 8, 1),
        1 => (8, 10, 3),
        2 => (7, 10, 2),
        3 => (7, 18, 2),
        4 => (6, 12, 1),
        _ => return false,
    };
    request.len() == request_len
        && (reply.len() == 6
            || (reply.len() == reply_len
                && reply[4..4 + selector_len] == request[3..3 + selector_len]))
}

fn k1(request: &[u8], reply: &[u8]) -> bool {
    if request.len() < 11 || !matches!(request[3], 1 | 2) {
        return false;
    }
    let action = request[4];
    let valid_request = match (request[3], action) {
        (1, 0x00 | 0x30 | 0x31) => request.len() == 11,
        (1, 0x10) => {
            request.len() == 14
                && request[9] < 4
                && (1..=42).contains(&request[11])
                && request[10] as usize + request[11] as usize <= 102
        }
        (1, 0x20) => request.len() == 18,
        (1, 0x21) => {
            request.len() >= 16
                && (1..=47).contains(&request[12])
                && request.len() == 15 + request[12] as usize
        }
        (1, 0x22) => request.len() == 12,
        (2, 0x31) => request.len() == 15,
        _ => false,
    };
    if !valid_request {
        return false;
    }
    if reply.len() == 6 {
        return matches!(action, 0x00 | 0x30) && reply[3] <= 1;
    }
    let correlation = if action == 0x20 { 12 } else { 5 };
    if reply.len() < 12
        || reply[3] > 1
        || reply[4..6] != request[3..5]
        || reply[6..10] != request[correlation..correlation + 4]
    {
        return false;
    }
    if matches!(action, 0x30 | 0x31) {
        return reply.len() == 17;
    }
    if reply[3] == 1 {
        return reply.len() == 12;
    }
    match action {
        0x00 => reply.len() == 14,
        0x10 => reply.len() == 20 + request[11] as usize && reply[10..12] == request[9..11],
        0x20 => reply.len() == 18 && reply[10..14] == request[12..16],
        0x21 => {
            reply.len() == 16
                && reply[10] == request[9]
                && reply[13] == request[12]
                && u16::from_le_bytes([reply[11], reply[12]]) as u32
                    == u16::from_le_bytes([request[10], request[11]]) as u32 + request[12] as u32
        }
        0x22 => reply.len() == 17 && reply[10] == request[9],
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ahakey::x1::commands::frame;

    #[test]
    fn native_e25e23f_matcher_vectors() {
        // DeviceResponseMatcherTests.swift: picture selector, ordinary key,
        // standby read versus write ACK, and the legacy catalog probe.
        let cases = [
            (
                frame(0x83, &[2]),
                frame(0x83, &[0, 1, 0, 0, 0, 0, 0, 0, 0, 0]),
                false,
            ),
            (
                frame(0x83, &[2]),
                frame(0x83, &[0, 2, 0, 0, 0, 0, 0, 0, 0, 0]),
                true,
            ),
            (
                frame(0x87, &[2, 1]),
                frame(0x87, &[0, 2, 0, 0, 0, 0]),
                false,
            ),
            (frame(0x87, &[2, 1]), frame(0x87, &[0, 2, 1, 0, 0, 0]), true),
            (frame(0x95, &[]), frame(0x95, &[0]), false),
            (frame(0x95, &[]), frame(0x95, &[0, 30, 0]), true),
            (frame(0x9f, &[]), frame(0x9f, &[0]), true),
        ];
        for (request, reply, expected) in cases {
            assert_eq!(matches(&request, &reply), expected);
        }
    }
}

#[test]
fn legacy_voice_query_matches_typed_state_or_terminal_unsupported_ack() {
    use crate::ahakey::x1::commands::frame;
    assert!(matches(&frame(0x96, &[]), &frame(0x96, &[0, 2])));
    assert!(matches(&frame(0x96, &[]), &frame(0x96, &[0])));
    assert!(!matches(&frame(0x96, &[3]), &frame(0x96, &[0, 2])));
}

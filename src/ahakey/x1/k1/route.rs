//! Dedicated K1 facts. Consumer projection through 0x87 is empty, so its
//! actual usage must come from the CRC-checked 0x9E record.
use super::super::transport::CommandTransport;
use super::{ROUTE_BYTES, frame, invalid, nonce, valid_frame};
use crate::{
    configuration::{Action, ReadbackKey},
    error::{Error, Result},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ahakey::x1) struct Route {
    kind: u8,
    action: Vec<u8>,
}
impl Route {
    pub fn consumer(usage: u16) -> Result<Self> {
        if !(1..=0x3ff).contains(&usage) {
            return Err(Error("INVALID_PARAMS"));
        }
        Ok(Self {
            kind: 1,
            action: usage.to_le_bytes().to_vec(),
        })
    }
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != ROUTE_BYTES || bytes[0] > 1 || bytes[1] > 100 {
            return Err(invalid());
        }
        let end = 2 + bytes[1] as usize;
        if bytes[end..].iter().any(|b| *b != 0) {
            return Err(invalid());
        }
        let action = bytes[2..end].to_vec();
        match bytes[0] {
            0 if action.is_empty()
                || (action.len() >= 2
                    && matches!(action[0], 0x73 | 0x74)
                    && action[1] as usize + 2 == action.len()) =>
            {
                Ok(Self { kind: 0, action })
            }
            1 if action.len() == 2
                && (1..=0x3ff).contains(&u16::from_le_bytes([action[0], action[1]])) =>
            {
                Ok(Self { kind: 1, action })
            }
            _ => Err(invalid()),
        }
    }
    pub fn serialized(&self) -> [u8; ROUTE_BYTES] {
        let mut bytes = [0; ROUTE_BYTES];
        bytes[0] = self.kind;
        bytes[1] = self.action.len() as u8;
        bytes[2..2 + self.action.len()].copy_from_slice(&self.action);
        bytes
    }
    pub fn apply(&self, key: &mut ReadbackKey) -> Result<()> {
        let mut projection = vec![0; 100];
        if self.kind == 0 {
            projection[..self.action.len()].copy_from_slice(&self.action);
        }
        if key.read_status != Some(0) || key.raw_binding != projection {
            return Err(Error("CONFIGURATION_CHANGED"));
        }
        if self.kind == 1 {
            key.action = Some(Action::Consumer {
                usage: u16::from_le_bytes([self.action[0], self.action[1]]),
            });
        }
        Ok(())
    }
}
pub(in crate::ahakey::x1) async fn read_mode(
    io: &mut impl CommandTransport,
    mode: u8,
) -> Result<Route> {
    if mode >= 4 {
        return Err(Error("INVALID_PARAMS"));
    }
    let mut bytes = Vec::with_capacity(ROUTE_BYTES);
    let mut checksum = None;
    while bytes.len() < ROUTE_BYTES {
        // Native normal reads use 20-byte payloads: <= 40-byte replies at ATT MTU 23.
        let count = (ROUTE_BYTES - bytes.len()).min(20);
        let token = nonce();
        let mut payload = vec![1, 0x10];
        payload.extend(token.to_le_bytes());
        payload.extend([mode, bytes.len() as u8, count as u8]);
        let response = io.query(&frame(0x9e, &payload)).await?;
        if !valid_frame(&response)
            || response.len() < 12
            || response[2] != 0x9e
            || response[4..6] != [1, 0x10]
            || response[6..10] != token.to_le_bytes()
        {
            return Err(invalid());
        }
        if response[3] == 1 && response.len() == 12 {
            return Err(Error("DEVICE_REJECTED"));
        }
        if response[3] != 0
            || response.len() != 20 + count
            || response[10..14] != [mode, bytes.len() as u8, 102, 0]
        {
            return Err(invalid());
        }
        let crc = u32::from_le_bytes(response[14..18].try_into().unwrap());
        if checksum.is_some_and(|prior| prior != crc) {
            return Err(Error("CONFIGURATION_CHANGED"));
        }
        checksum = Some(crc);
        bytes.extend_from_slice(&response[18..18 + count]);
    }
    if Some(crate::oled::crc32(&bytes)) != checksum {
        return Err(invalid());
    }
    Route::parse(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Device {
        bytes: [u8; 102],
        queries: Vec<Vec<u8>>,
        damage: &'static str,
    }
    impl Device {
        fn consumer() -> Self {
            Self {
                bytes: Route::consumer(0xcf).unwrap().serialized(),
                queries: vec![],
                damage: "",
            }
        }
    }
    #[async_trait::async_trait]
    impl CommandTransport for Device {
        async fn query(&mut self, request: &[u8]) -> Result<Vec<u8>> {
            self.queries.push(request.to_vec());
            assert_eq!(&request[..5], &[0xaa, 0xbb, 0x9e, 1, 0x10]);
            let (mode, offset, count) = (request[9], request[10] as usize, request[11] as usize);
            assert!(count <= 20);
            let mut payload = vec![0, 1, 0x10];
            payload.extend(&request[5..9]);
            payload.extend([mode, offset as u8, 102, 0]);
            payload.extend(crate::oled::crc32(&self.bytes).to_le_bytes());
            payload.extend(&self.bytes[offset..offset + count]);
            match self.damage {
                "nonce" => payload[3] ^= 1,
                "mode" => payload[7] ^= 1,
                "offset" => payload[8] ^= 1,
                "length" => payload[9] = 101,
                "crc" => payload[11] ^= 1,
                "changed" if offset > 0 => payload[11] ^= 1,
                "payload" => payload[15] ^= 1,
                "ack" => return Ok(frame(0x9e, &[0])),
                "rejected" => {
                    payload.truncate(7);
                    payload[0] = 1;
                }
                _ => {}
            }
            Ok(frame(0x9e, &payload))
        }
    }
    fn projection() -> ReadbackKey {
        ReadbackKey {
            role: "voice".into(),
            action: Some(Action::Disabled {}),
            description: Some("Voice".into()),
            raw_binding: vec![0; 100],
            voice_route: None,
            legacy_voice_state: None,
            raw_description: Some(b"Voice".to_vec()),
            read_status: Some(0),
        }
    }
    #[test]
    fn native_route_records_validate_kind_length_padding_and_consumer_range() {
        for usage in [1, 0xcf, 0x3ff] {
            let route = Route::consumer(usage).unwrap();
            assert_eq!(Route::parse(&route.serialized()).unwrap(), route);
        }
        for usage in [0, 0x400, u16::MAX] {
            assert!(Route::consumer(usage).is_err());
        }
        let empty = [0; 102];
        assert!(Route::parse(&empty).is_ok());
        let mut ordinary = [0; 102];
        ordinary[..5].copy_from_slice(&[0, 3, 0x73, 1, 109]);
        assert!(Route::parse(&ordinary).is_ok());
        for (at, value) in [(0, 2), (1, 101), (2, 0x75), (3, 2), (101, 1)] {
            let mut bad = ordinary;
            bad[at] = value;
            assert!(Route::parse(&bad).is_err(), "field {at}");
        }
        assert!(Route::parse(&ordinary[..101]).is_err());
    }
    #[tokio::test]
    async fn each_mode_reads_six_crc_checked_twenty_byte_slices_and_reveals_consumer_projection() {
        for mode in 0..4 {
            let mut io = Device::consumer();
            let route = read_mode(&mut io, mode).await.unwrap();
            assert_eq!(io.queries.len(), 6);
            assert_eq!(
                io.queries.iter().map(|q| q[10]).collect::<Vec<_>>(),
                vec![0, 20, 40, 60, 80, 100]
            );
            assert!(io.queries.iter().all(|q| q[9] == mode));
            let mut key = projection();
            route.apply(&mut key).unwrap();
            assert_eq!(key.action, Some(Action::Consumer { usage: 0xcf }));
            assert_eq!(key.description.as_deref(), Some("Voice"));
        }
    }
    #[tokio::test]
    async fn bad_slices_rejections_and_changed_crc_never_become_legacy_or_disabled() {
        for damage in [
            "nonce", "mode", "offset", "length", "crc", "changed", "payload", "ack", "rejected",
        ] {
            let mut io = Device::consumer();
            io.damage = damage;
            let code = read_mode(&mut io, 0).await.unwrap_err().0;
            assert_eq!(
                code,
                match damage {
                    "changed" => "CONFIGURATION_CHANGED",
                    "rejected" => "DEVICE_REJECTED",
                    _ => "DEVICE_INVALID_RESPONSE",
                },
                "{damage}"
            );
        }
        let mut io = Device::consumer();
        assert!(read_mode(&mut io, 4).await.is_err());
        assert!(io.queries.is_empty());
    }
    #[test]
    fn route_and_ordinary_projection_must_describe_the_same_fact() {
        let route = Route::consumer(0xcf).unwrap();
        let mut key = projection();
        key.raw_binding[..3].copy_from_slice(&[0x73, 1, 109]);
        assert_eq!(
            route.apply(&mut key).unwrap_err().0,
            "CONFIGURATION_CHANGED"
        );
        let mut bytes = [0; 102];
        bytes[..5].copy_from_slice(&[0, 3, 0x73, 1, 109]);
        let route = Route::parse(&bytes).unwrap();
        assert!(route.apply(&mut key).is_ok());
        key.read_status = Some(2);
        assert!(route.apply(&mut key).is_err());
    }
    #[tokio::test]
    async fn binary_route_replies_survive_notification_fragmentation_and_ignore_stale_selectors() {
        use btleplug::api::{ValueNotification, bleuuid::uuid_from_u16};
        use futures_util::{StreamExt, stream};
        let request = frame(0x9e, &[1, 0x10, 0xaa, 0xbb, 0xcc, 0xdd, 3, 0, 20]);
        let mut io = Device::consumer();
        let reply = io.query(&request).await.unwrap();
        for size in [1, 20] {
            let mut stale = reply.clone();
            stale[11] = 20;
            let bytes = [stale, reply.clone()].concat();
            let values = bytes
                .chunks(size)
                .map(|v| ValueNotification {
                    service_uuid: uuid_from_u16(0x7340),
                    uuid: uuid_from_u16(0x7344),
                    value: v.to_vec(),
                })
                .collect::<Vec<_>>();
            let mut notifications = super::super::super::notifications::Notifications::new(
                Box::pin(stream::iter(values).chain(stream::pending())),
                Box::pin(stream::pending()),
            );
            assert_eq!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(100),
                    notifications.response(&request)
                )
                .await
                .unwrap()
                .unwrap(),
                reply
            );
        }
    }
}

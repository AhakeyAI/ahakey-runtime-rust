use super::*;

struct Device {
    state: u8,
    handled: bool,
    attempt: u32,
    voice: u8,
    queries: Vec<Vec<u8>>,
    records: Vec<Vec<u8>>,
    damaged: bool,
}
impl Device {
    fn new() -> Self {
        Self {
            state: 4,
            handled: false,
            attempt: 0,
            voice: 3,
            queries: vec![],
            records: vec![],
            damaged: false,
        }
    }
}
#[async_trait::async_trait]
impl CommandTransport for Device {
    async fn query(&mut self, q: &[u8]) -> Result<Vec<u8>> {
        self.queries.push(q.to_vec());
        match q[2] {
            0x96 => Ok(frame(0x96, &[0, self.voice])),
            0x87 => Ok(frame(0x87, &[0, q[3], 0, 0x73, 1, 109 + q[3], 0])),
            0x9e => {
                let mut p = vec![0, 1, q[4]];
                p.extend(&q[5..9]);
                match q[4] {
                    0 => p.extend([3, 4]),
                    0x30 => {
                        p[0] = u8::from(!self.handled);
                        p.push(self.state);
                        p.extend(self.attempt.to_le_bytes());
                    }
                    0x10 => {
                        let raw = &self.records[q[9] as usize];
                        let at = q[10] as usize;
                        let n = q[11] as usize;
                        p.extend([q[9], q[10], 102, 0]);
                        p.extend(crate::oled::crc32(raw).to_le_bytes());
                        p.extend(&raw[at..at + n]);
                    }
                    _ => panic!("unexpected {q:?}"),
                }
                if self.damaged {
                    p[3] ^= 1;
                }
                Ok(frame(0x9e, &p))
            }
            _ => panic!("unexpected {q:?}"),
        }
    }
}
#[tokio::test]
async fn prepare_from_native_sources_and_encode_all_modes() {
    for (state, handled, attempt, code) in [
        (0, true, 0, "VOICE_INITIALIZATION_NOT_NEEDED"),
        (3, true, 1, "VOICE_INITIALIZATION_NOT_NEEDED"),
        (1, false, 1, "VOICE_RESTORE_UNFINISHED"),
        (2, false, 1, "VOICE_RESTORE_UNFINISHED"),
        (4, true, 0, "VOICE_RECORD_STATE_UNSAFE"),
        (4, false, 1, "VOICE_RECORD_STATE_UNSAFE"),
        (5, false, 0, "UNSUPPORTED_CAPABILITY"),
    ] {
        let mut d = Device::new();
        d.state = state;
        d.handled = handled;
        d.attempt = attempt;
        assert_eq!(prepare(&mut d).await.unwrap_err().0, code);
        assert_eq!(d.queries.len(), 1);
    }
    for (state, attempt) in [(0, 1), (1, 0), (3, 0), (6, 0)] {
        let mut d = Device::new();
        d.state = state;
        d.attempt = attempt;
        assert_eq!(
            prepare(&mut d).await.unwrap_err().0,
            "DEVICE_INVALID_RESPONSE"
        );
    }
    let mut d = Device::new();
    d.damaged = true;
    assert_eq!(
        prepare(&mut d).await.unwrap_err().0,
        "DEVICE_INVALID_RESPONSE"
    );

    {
        let mut d = Device::new();
        let plan = prepare(&mut d).await.unwrap();
        assert_eq!(
            plan.modes.iter().map(|m| m.record[4]).collect::<Vec<_>>(),
            vec![109, 110, 111, 112]
        );
        d.voice = 2;
        d.queries.clear();
        let global = prepare(&mut d).await.unwrap();
        assert!(
            global
                .modes
                .iter()
                .all(|m| m.action == Action::Consumer { usage: 207 })
        );
        assert!(!d.queries.iter().any(|q| q[2] == 0x87));
        d.records = global.modes.iter().map(|m| m.record.clone()).collect();
        verify(&mut d, &global).await.unwrap();
        d.records[3] = Route::consumer(208).unwrap().serialized().to_vec();
        assert_eq!(
            verify(&mut d, &global).await.unwrap_err().0,
            "VOICE_INITIALIZATION_MISMATCH"
        );
    }

    {
        let plan = prepare(&mut Device::new()).await.unwrap();
        assert_eq!(commands(&plan, 17).unwrap_err().0, "TRANSPORT_LIMIT");
        for limit in [18, 23, 62, 200] {
            let cmds = commands(&plan, limit).unwrap();
            let begin = &cmds[0];
            assert_eq!(begin[5], 0xff);
            assert_eq!(u16::from_le_bytes([begin[6], begin[7]]), 408);
            let mut bytes = vec![];
            for q in &cmds[1..cmds.len() - 1] {
                assert!(q.len() <= limit);
                assert_eq!(q[9], 0xff);
                assert_eq!(u16::from_le_bytes([q[10], q[11]]) as usize, bytes.len());
                bytes.extend(&q[13..q.len() - 2]);
            }
            assert_eq!(
                bytes,
                plan.modes
                    .iter()
                    .flat_map(|m| m.record.iter().copied())
                    .collect::<Vec<_>>()
            );
            assert_eq!(&begin[8..12], crate::oled::crc32(&bytes).to_le_bytes());
            let commit = cmds.last().unwrap();
            assert_eq!(commit[9], 0xff);
            assert_eq!(&commit[5..9], &begin[12..16]);
        }
    }
}

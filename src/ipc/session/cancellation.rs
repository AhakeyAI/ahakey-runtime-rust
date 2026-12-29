use super::*;
use crate::{
    ahakey::{
        controls::Control, device::AhaKey, hardware::Hardware, information::DeviceInformation,
        mock::MockX1, state::HardwareState,
    },
    configuration::Configuration,
    error::Result,
};
use std::future::pending;

struct BlockingReads(MockX1);

#[async_trait::async_trait]
impl Hardware for BlockingReads {
    fn information(&self) -> Option<DeviceInformation> {
        self.0.information()
    }
    fn configuration_commands(&self, config: &Configuration) -> Result<Vec<Vec<u8>>> {
        self.0.configuration_commands(config)
    }
    async fn connect(&mut self) -> Result<HardwareState> {
        self.0.connect().await
    }
    async fn disconnect(&mut self) -> Result<()> {
        self.0.disconnect().await
    }
    async fn refresh(&mut self) -> Result<HardwareState> {
        self.0.refresh().await
    }
    async fn write_confirmed(&mut self, c: &[u8]) -> Result<()> {
        self.0.write_confirmed(c).await
    }
    async fn oled_state(&mut self) -> Result<crate::oled::State> {
        pending().await
    }
    async fn refresh_lever(&mut self) -> Result<crate::ahakey::lever::Reading> {
        pending().await
    }
    async fn control(&mut self, control: &Control) -> Result<Value> {
        match control {
            Control::ReadLights { .. } | Control::ReadStandby {} | Control::ReadRestore {} => {
                pending().await
            }
            _ => self.0.control(control).await,
        }
    }
}

#[tokio::test]
async fn cancelled_and_abandoned_inspector_reads_release_the_keyboard() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::open(dir.path().join("runtime.json"))
        .await
        .unwrap();
    runtime
        .register(
            AhaKey {
                device_id: "x1".into(),
                name: "X1".into(),
                hardware: Box::new(BlockingReads(MockX1::default())),
            },
            None,
            true,
        )
        .await
        .unwrap();
    let (client, server) = tokio::io::duplex(65536);
    let task = tokio::spawn(session(server, runtime.clone(), "fixture".into()));
    let (mut socket, _) = tokio_tungstenite::client_async("ws://localhost/", client)
        .await
        .unwrap();
    macro_rules! send {
        ($id:expr,$method:expr,$params:expr)=>{socket.send(Message::Text(json!({"jsonrpc":"2.0","id":$id,"method":$method,"params":$params}).to_string().into())).await.unwrap()}
    }
    macro_rules! receive {
        () => {
            serde_json::from_str::<Value>(
                tokio::time::timeout(Duration::from_secs(1), socket.next())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap()
                    .to_text()
                    .unwrap(),
            )
            .unwrap()
        };
    }
    send!(
        "hello",
        "runtime.hello",
        json!({"protocol":{"major":1,"minor":0},"client":{"name":"Studio","version":"test","kind":"native"},"token":"fixture"})
    );
    assert!(
        receive!()["result"]["methods"]
            .as_array()
            .unwrap()
            .contains(&json!("configuration.cancelRead"))
    );
    let connection = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let device = runtime.subscribe().await.0["devices"][0].clone();
            if device["connectionState"] == "ready" {
                break device["information"]["connectionId"].clone();
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut baseline = 30;
    for (method, control) in [
        ("oled.get", Value::Null),
        ("lever.get", Value::Null),
        ("device.control", json!({"action":"readLights","mode":1})),
        ("device.control", json!({"action":"readStandby"})),
        ("device.control", json!({"action":"readRestore"})),
    ] {
        let id = if method == "lever.get" {
            "DEADBEEF-0000-4000-8000-000000000001".to_owned()
        } else {
            uuid::Uuid::new_v4().to_string()
        };
        let mut params = json!({"deviceId":"x1","readId":id});
        if !control.is_null() {
            params["connectionId"] = connection.clone();
            params["control"] = control;
        }
        send!("read", method, params);
        send!(
            "cancel",
            "configuration.cancelRead",
            json!({"deviceId":"x1","requestId":id})
        );
        for _ in 0..2 {
            let response = receive!();
            match response["id"].as_str().unwrap() {
                "read" => assert_eq!(
                    response["error"]["data"]["code"], "READ_CANCELLED",
                    "{response}"
                ),
                "cancel" => assert_eq!(response["result"]["cancelled"], true, "{response}"),
                _ => panic!("{response}"),
            }
        }
        let next = if baseline == 30 { 60 } else { 30 };
        send!(
            "write",
            "device.control",
            json!({"deviceId":"x1","connectionId":connection,"control":{"action":"standby","baseline":baseline,"minutes":next}})
        );
        let result = receive!();
        assert_eq!(result["result"]["minutes"], next, "{result}");
        baseline = next;
    }
    // The next response proves the blocking read was admitted before the socket closed.
    send!(
        "orphan",
        "oled.get",
        json!({"deviceId":"x1","readId":uuid::Uuid::new_v4()})
    );
    send!("barrier", "configuration.get", json!({"deviceId":"x1"}));
    assert_eq!(receive!()["id"], "barrier");
    socket.close(None).await.unwrap();
    task.await.unwrap().unwrap();
    let result = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let request = serde_json::from_value(json!({
                "deviceId":"x1", "connectionId":connection,
                "control":{"action":"standby","baseline":baseline,"minutes":30}
            }))
            .unwrap();
            match runtime.device_control(request).await {
                Err(crate::error::Error("BUSY")) => tokio::task::yield_now().await,
                result => break result,
            }
        }
    })
    .await
    .expect("a closed inspector must release the keyboard")
    .unwrap();
    assert_eq!(result["minutes"], 30);
    runtime.shutdown().await;
}

use super::*;
use ahakey_runtime_rust::{
    ahakey::controls::{Control, Request},
    hooks::{Controller, HookEvent, SUPPORTED_TOOLS},
};

#[tokio::test]
async fn smoke_live_controls_and_status_only_adapter_limits() {
    {
        let (_root, runtime) = setup(Box::new(MockX1::default()), true, None).await;
        let connection = runtime.subscribe().await.0["devices"][0]["information"]["connectionId"]
            .as_str()
            .unwrap()
            .to_string();
        let request = |control| Request {
            device_id: "test-x1".into(),
            connection_id: connection.clone(),
            control,
        };
        let mut stale = request(Control::ReadStandby {});
        stale.connection_id = "detached".into();
        assert_eq!(
            runtime.device_control(stale).await.unwrap_err().0,
            "CONNECTION_CHANGED"
        );
        assert_eq!(
            runtime
                .device_control(request(Control::Standby {
                    baseline: 60,
                    minutes: 0
                }))
                .await
                .unwrap_err()
                .0,
            "SETTING_CONFLICT"
        );
        runtime
            .device_control(request(Control::Standby {
                baseline: 30,
                minutes: 60,
            }))
            .await
            .unwrap();
        assert_eq!(
            runtime
                .device_control(request(Control::ReadStandby {}))
                .await
                .unwrap()["minutes"],
            60
        );
        runtime
            .device_control(request(Control::Mode {
                baseline: 0,
                mode: 3,
            }))
            .await
            .unwrap();
        assert_eq!(runtime.subscribe().await.0["devices"][0]["workMode"], 3);
        runtime
            .device_control(request(Control::ReadLights { mode: 3 }))
            .await
            .unwrap();
        let light = || {
            request(Control::Light {
                mode: 3,
                state: 1,
                effect: 16,
                baseline: 0,
            })
        };
        runtime.device_control(light()).await.unwrap();
        let doc = runtime.configuration("test-x1").await.unwrap();
        assert_eq!(
            doc.readback.unwrap().modes[0].lights[1].effect,
            "approvalWait"
        );
        assert_eq!(
            runtime.device_control(light()).await.unwrap_err().0,
            "SETTING_CONFLICT"
        );
        let effects = runtime
            .device_control(request(Control::ReadLights { mode: 3 }))
            .await
            .unwrap();
        assert_eq!(effects["effects"], json!([0, 16, 0, 0, 0, 0, 0, 0, 0]));
    }

    {
        let mut c = Controller::default();
        c.preferences.enabled = true;
        c.learning = Some("approve".into());
        c.learning_until = Some(std::time::Instant::now());
        assert!(c.expire());
        assert_eq!(c.learning, None);
        for tool in SUPPORTED_TOOLS
            .iter()
            .filter(|t| !matches!(**t, "claude" | "codex" | "cursor"))
        {
            let input = HookEvent {
                tool: tool.to_string(),
                event: "PermissionRequest".into(),
                session_id: "local".into(),
                event_id: tool.to_string(),
                cwd: String::new(),
                tool_name: String::new(),
                summary: String::new(),
            };
            assert_eq!(input.light_state(), Some(1));
            assert_eq!(c.receive(input).unwrap()["decision"], "defer");
            assert!(c.approvals.is_empty());
            assert_eq!(c.sessions.front().unwrap().status, "waiting");
        }
    }
}

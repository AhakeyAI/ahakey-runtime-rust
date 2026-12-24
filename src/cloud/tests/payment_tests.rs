use super::*;

fn order_data(id: &str) -> Value {
    json!({"out_trade_no":id,"code_url":"weixin://wxpay/bizpayurl?pr=test-only","amount_fen":270})
}
async fn tick(seconds: u64) {
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(seconds)).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn payment_contract_normalization_and_coupon_entitlement() {
    {
        let order=Order::parse(Plan::Quarterly,&json!({"outTradeNo":"order&next=bad","h5Url":"https://example.com/payment/test","amountFen":"270"})).unwrap();
        assert_eq!(order.amount_fen, Some(270));
        assert!(order.qr_svg.starts_with("<?xml"));
        assert!(
            order
                .query_path()
                .ends_with("outTradeNo=order%26next%3Dbad")
        );
        for raw in ["SUCCESS", "pay-success", "trade_success", "1"] {
            assert_eq!(order::status(&json!({"trade_state":raw})), "paid");
        }
        for raw in ["closed", "pay_error", "2"] {
            assert_eq!(order::status(&json!({"payStatus":raw})), "failed");
        }
        assert_eq!(order::status(&json!({"orderStatus":"unknown"})), "pending");
        for value in [
            json!({"out_trade_no":"id"}),
            json!({"code_url":"https://example.com/test"}),
            json!({"out_trade_no":"id","code_url":"javascript:alert(1)"}),
        ] {
            assert_eq!(
                Order::parse(Plan::Monthly, &value).unwrap_err(),
                Failure::InvalidResponse
            );
        }
        let p = Profile::from_value(
            &json!({"policy":{"recharge_prices_fen":{"monthly":"100","quarterly":250,"yearly":-1,"custom":123}}}),
            "",
        );
        assert_eq!(p.recharge_prices_fen.len(), 2);
        assert_eq!(p.recharge_prices_fen["quarterly"], 250);
        let p = Profile::from_value(
            &json!({"policy":{"rechargePricesFen":{"monthly":123,"yearly":"1000"}}}),
            "",
        );
        assert_eq!(p.recharge_prices_fen["monthly"], 123);
        assert_eq!(p.recharge_prices_fen["yearly"], 1000);
        assert_eq!(
            model::payload(200, &json!({"code":500,"data":"401"})),
            Err(Failure::LoginRequired)
        );
    }

    {
        let schema: Value =
            serde_json::from_str(include_str!("../../../contracts/runtime-v1/schema.json"))
                .unwrap();
        let validator = |name: &str| {
            jsonschema::validator_for(&json!({"$schema":"https://json-schema.org/draft/2020-12/schema","$ref":format!("#/$defs/{name}"),"$defs":schema["$defs"]})).unwrap()
        };
        let views = validator("AhaTypeView");
        let requests = validator("AhaTypeRequest");
        let (_dir, service, fake) = ready();
        for plan in [Plan::Monthly, Plan::Quarterly, Plan::Yearly] {
            fake.push(Ok(order_data("contract")));
            let view = service
                .control(Request::CreateOrder { plan })
                .await
                .unwrap();
            let value = serde_json::to_value(view).unwrap();
            assert!(
                views.validate(&value).is_ok(),
                "{:?}",
                views.validate(&value)
            );
            let mut leaked = value.clone();
            leaked["token"] = json!("should-never-be-public");
            assert!(!views.is_valid(&leaked));
            let mut old = value;
            for key in ["loginPhone", "order", "notice", "features"] {
                old.as_object_mut().unwrap().remove(key);
            }
            old["profile"]
                .as_object_mut()
                .unwrap()
                .remove("rechargePricesFen");
            assert!(views.is_valid(&old));
        }
        service.shutdown();
        for request in [
            Request::Login {
                phone: "test".into(),
                password: "synthetic".into(),
            },
            Request::Register {
                phone: "test".into(),
                password: "synthetic".into(),
            },
            Request::Logout {},
            Request::SwitchAccount {},
            Request::Refresh {},
            Request::SetEnabled { enabled: true },
            Request::RedeemCoupon {
                code: "TEST".into(),
            },
            Request::CreateOrder { plan: Plan::Yearly },
            Request::RefreshOrder {},
            Request::CloseOrder {},
        ] {
            let value = serde_json::to_value(request).unwrap();
            assert!(requests.is_valid(&value), "{value}");
            assert!(serde_json::from_value::<Request>(value).is_ok());
        }
        for value in [
            json!({"action":"createOrder","plan":"invalid"}),
            json!({"action":"redeemCoupon"}),
            json!({"action":"closeOrder","token":"unexpected"}),
        ] {
            assert!(!requests.is_valid(&value));
            assert!(serde_json::from_value::<Request>(value).is_err());
        }
    }

    {
        let (_dir, service, fake) = ready();
        fake.push(Ok(
            json!({"phone":"test-phone","token_valid_until":"2099-02-01T00:00:00Z","limit_daily":500}),
        ));
        let view = service
            .control(Request::RedeemCoupon {
                code: " coupon-test ".into(),
            })
            .await
            .unwrap();
        assert_eq!(view.notice.as_deref(), Some("couponRedeemed"));
        assert_eq!(view.profile.unwrap().limit_daily, 500);
        let call = fake.calls.lock().unwrap()[0].clone();
        assert_eq!(call.0, "api/v1/coupon/redeem");
        assert_eq!(call.1, Some(json!({"code":"coupon-test"})));
        fake.push(Err(Failure::Unavailable));
        assert!(
            service
                .control(Request::RedeemCoupon {
                    code: "used-code".into()
                })
                .await
                .is_err()
        );
        assert!(service.view().await.logged_in);
        service.control(Request::SwitchAccount {}).await.unwrap();
        assert_eq!(service.view().await.login_phone, "test-phone");
        assert!(service.view().await.enabled);
        assert_eq!(
            service
                .control(Request::RedeemCoupon {
                    code: "test".into()
                })
                .await
                .unwrap_err()
                .0,
            "AHATYPE_LOGIN_REQUIRED"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn payment_polling_refresh_retries_and_cancellation() {
    {
        let (dir, service, fake) = ready();
        let runtime =
            crate::runtime::Runtime::open_with_cloud(dir.path().join("runtime.json"), service)
                .await
                .unwrap();
        fake.push(Ok(order_data("background")));
        fake.push(Ok(json!({"status":"paid"})));
        fake.push(Ok(
            json!({"limit_daily":1234,"token_valid_until":"2099-01-01T00:00:00Z"}),
        ));
        runtime
            .control_ahatype(Request::CreateOrder {
                plan: Plan::Monthly,
            })
            .await
            .unwrap();
        let (initial, mut events) = runtime.subscribe().await;
        assert_eq!(initial["ahatype"]["order"]["outTradeNo"], "background");
        tick(2).await;
        let (snapshot, _) = runtime.subscribe().await;
        assert!(snapshot["ahatype"]["order"].is_null());
        assert_eq!(snapshot["ahatype"]["profile"]["limitDaily"], 1234);
        let paid = events.try_recv().unwrap();
        assert_eq!(paid.kind, "ahatype.changed");
        assert_eq!(paid.data["notice"], "paymentPaid");
        assert!(
            events.try_recv().is_err(),
            "observer must not duplicate an account revision"
        );
        tokio::time::timeout(Duration::from_secs(1), runtime.shutdown())
            .await
            .unwrap();
    }

    {
        let (_dir, service, fake) = ready();
        fake.push(Ok(order_data("order-a")));
        fake.push(Ok(json!({"tradeState":"SUCCESS"})));
        fake.push(Ok(json!({"phone":"test-phone","token_valid_until":"2099-12-01T00:00:00Z","limit_monthly":9000})));
        let view = service
            .control(Request::CreateOrder {
                plan: Plan::Quarterly,
            })
            .await
            .unwrap();
        assert_eq!(view.order.unwrap().plan, Plan::Quarterly);
        assert_eq!(
            fake.calls.lock().unwrap()[0].1,
            Some(json!({"plan":"quarterly","description":"包季充值"}))
        );
        tick(2).await;
        let view = service.view().await;
        assert!(view.order.is_none());
        assert_eq!(view.notice.as_deref(), Some("paymentPaid"));
        assert_eq!(view.profile.unwrap().limit_monthly, 9000);
        assert!(
            fake.calls.lock().unwrap()[1]
                .0
                .ends_with("outTradeNo=order-a")
        );
        tick(4).await;
        assert_eq!(fake.calls.lock().unwrap().len(), 3);
    }

    {
        let (_dir, service, fake) = ready();
        fake.push(Ok(order_data("order-timeout")));
        for _ in 0..89 {
            fake.push(Err(Failure::Network));
        }
        service
            .control(Request::CreateOrder {
                plan: Plan::Monthly,
            })
            .await
            .unwrap();
        for _ in 0..90 {
            tick(2).await;
        }
        let view = service.view().await;
        assert!(view.logged_in);
        assert!(!view.order.unwrap().polling);
        assert_eq!(view.notice.as_deref(), Some("paymentTimedOut"));
        assert_eq!(fake.calls.lock().unwrap().len(), 90);
        fake.push(Ok(json!({"status":"pending"})));
        service.control(Request::RefreshOrder {}).await.unwrap();
        assert_eq!(
            service.view().await.notice.as_deref(),
            Some("paymentPending")
        );
        tick(10).await;
        assert_eq!(fake.calls.lock().unwrap().len(), 91);
    }

    {
        let (_dir, service, fake) = ready();
        fake.push(Ok(order_data("order-a")));
        service
            .control(Request::CreateOrder {
                plan: Plan::Monthly,
            })
            .await
            .unwrap();
        let tx = fake.pending();
        let cloned = service.clone();
        let refresh = tokio::spawn(async move { cloned.control(Request::RefreshOrder {}).await });
        tokio::task::yield_now().await;
        service.control(Request::CloseOrder {}).await.unwrap();
        tx.send(Ok(json!({"status":"pending"}))).unwrap();
        assert_eq!(
            refresh.await.unwrap().unwrap_err().0,
            "AHATYPE_ORDER_CHANGED"
        );
        assert!(service.view().await.order.is_none());
        assert!(!service.view().await.busy);
        tick(4).await;
        assert_eq!(fake.calls.lock().unwrap().len(), 2);
        let tx = fake.pending();
        let cloned = service.clone();
        let creating = tokio::spawn(async move {
            cloned
                .control(Request::CreateOrder { plan: Plan::Yearly })
                .await
        });
        tokio::task::yield_now().await;
        service.control(Request::SwitchAccount {}).await.unwrap();
        tx.send(Ok(order_data("late-old-account"))).unwrap();
        assert_eq!(
            creating.await.unwrap().unwrap_err().0,
            "AHATYPE_ACCOUNT_CHANGED"
        );
        assert!(!service.view().await.logged_in);
        assert!(service.view().await.order.is_none());
    }

    {
        let (_dir, service, fake) = ready();
        fake.push(Ok(order_data("failed")));
        fake.push(Ok(json!({"pay_status":"closed"})));
        service
            .control(Request::CreateOrder {
                plan: Plan::Monthly,
            })
            .await
            .unwrap();
        tick(2).await;
        let view = service.view().await;
        assert_eq!(view.order.unwrap().status, "failed");
        assert_eq!(view.notice.as_deref(), Some("paymentFailed"));
        fake.push(Ok(order_data("next")));
        service
            .control(Request::CreateOrder { plan: Plan::Yearly })
            .await
            .unwrap();
        service.shutdown();
        tick(10).await;
        assert_eq!(fake.calls.lock().unwrap().len(), 3);
    }
}

use super::Failure;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Plan {
    Monthly,
    Quarterly,
    Yearly,
}
impl Plan {
    pub fn id(self) -> &'static str {
        match self {
            Self::Monthly => "monthly",
            Self::Quarterly => "quarterly",
            Self::Yearly => "yearly",
        }
    }
    pub fn description(self) -> &'static str {
        match self {
            Self::Monthly => "包月充值",
            Self::Quarterly => "包季充值",
            Self::Yearly => "包年充值",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Order {
    pub plan: Plan,
    pub amount_fen: Option<u64>,
    pub out_trade_no: String,
    pub payment_url: String,
    pub qr_svg: String,
    pub status: String,
    pub polling: bool,
}
pub(super) fn string(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        let raw = match &value[key] {
            Value::String(v) => v.trim().to_owned(),
            Value::Number(n) => n.to_string(),
            _ => return None,
        };
        (!raw.is_empty()).then_some(raw)
    })
}
impl Order {
    pub fn parse(plan: Plan, value: &Value) -> Result<Self, Failure> {
        let id = string(value, &["out_trade_no", "outTradeNo"])
            .filter(|v| v.len() <= 256)
            .ok_or(Failure::InvalidResponse)?;
        let payment_url = string(
            value,
            &[
                "code_url", "codeUrl", "h5_url", "h5Url", "mweb_url", "mwebUrl",
            ],
        )
        .filter(|v| v.len() <= 2048)
        .ok_or(Failure::InvalidResponse)?;
        let url = reqwest::Url::parse(&payment_url).map_err(|_| Failure::InvalidResponse)?;
        if !matches!(url.scheme(), "https" | "weixin")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(Failure::InvalidResponse);
        }
        let qr_svg = qrcode::QrCode::new(payment_url.as_bytes())
            .map_err(|_| Failure::InvalidResponse)?
            .render::<qrcode::render::svg::Color>()
            .min_dimensions(264, 264)
            .build();
        let amount_fen = string(value, &["amount_fen", "amountFen"]).and_then(|v| v.parse().ok());
        Ok(Self {
            plan,
            amount_fen,
            out_trade_no: id,
            payment_url,
            qr_svg,
            status: "pending".into(),
            polling: true,
        })
    }
    pub fn query_path(&self) -> String {
        let mut url = reqwest::Url::parse("https://localhost/").unwrap();
        url.query_pairs_mut()
            .append_pair("outTradeNo", &self.out_trade_no);
        format!(
            "api/v1/payment/wechat/order-status?{}",
            url.query().unwrap()
        )
    }
}
pub(super) fn status(data: &Value) -> &'static str {
    let raw = string(
        data,
        &[
            "status",
            "tradeState",
            "trade_state",
            "payStatus",
            "pay_status",
            "orderStatus",
            "order_status",
        ],
    )
    .unwrap_or_default()
    .to_lowercase()
    .replace('-', "_");
    match raw.as_str() {
        "paid" | "success" | "succeeded" | "complete" | "completed" | "pay_success"
        | "trade_success" | "wechat_success" | "finished" | "done" | "1" => "paid",
        "failed" | "failure" | "fail" | "closed" | "cancelled" | "canceled" | "expired"
        | "timeout" | "trade_closed" | "pay_error" | "2" => "failed",
        _ => "pending",
    }
}

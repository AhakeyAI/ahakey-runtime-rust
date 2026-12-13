use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub phone: String,
    pub valid_until: Option<String>,
    pub used_daily: u64,
    pub limit_daily: u64,
    pub used_weekly: u64,
    pub limit_weekly: u64,
    pub used_monthly: u64,
    pub limit_monthly: u64,
    #[serde(default)]
    pub recharge_prices_fen: std::collections::BTreeMap<String, u64>,
}
impl Profile {
    pub fn from_value(value: &Value, phone: &str) -> Self {
        let field = |snake: &str, camel: &str| {
            value
                .get(snake)
                .or_else(|| value.get(camel))
                .unwrap_or(&Value::Null)
        };
        let number = |snake, camel| {
            field(snake, camel)
                .as_u64()
                .or_else(|| field(snake, camel).as_str()?.parse().ok())
                .unwrap_or(0)
        };
        Self {
            phone: value["phone"].as_str().unwrap_or(phone).into(),
            valid_until: field("token_valid_until", "tokenValidUntil")
                .as_str()
                .map(str::to_owned),
            used_daily: number("used_daily", "usedDaily"),
            limit_daily: number("limit_daily", "limitDaily"),
            used_weekly: number("used_weekly", "usedWeekly"),
            limit_weekly: number("limit_weekly", "limitWeekly"),
            used_monthly: number("used_monthly", "usedMonthly"),
            limit_monthly: number("limit_monthly", "limitMonthly"),
            recharge_prices_fen: ["monthly", "quarterly", "yearly"]
                .into_iter()
                .filter_map(|plan| {
                    let policy = &value["policy"];
                    let prices = policy
                        .get("recharge_prices_fen")
                        .or_else(|| policy.get("rechargePricesFen"))
                        .unwrap_or(&Value::Null);
                    let price = &prices[plan];
                    price
                        .as_u64()
                        .or_else(|| price.as_str()?.parse().ok())
                        .filter(|v| *v > 0)
                        .map(|v| (plan.into(), v))
                })
                .collect(),
        }
    }
    pub fn membership(&self) -> &'static str {
        let Some(raw) = self.valid_until.as_deref().filter(|v| !v.trim().is_empty()) else {
            return "unknown";
        };
        let raw = raw.trim();
        let parsed = DateTime::parse_from_rfc3339(raw)
            .map(|v| v.with_timezone(&Utc))
            .ok()
            .or_else(|| {
                ["%Y-%m-%d %H:%M:%S", "%Y-%m-%dT%H:%M:%S"]
                    .iter()
                    .find_map(|format| {
                        NaiveDateTime::parse_from_str(raw, format)
                            .ok()
                            .map(|v| v.and_utc())
                    })
            });
        match parsed {
            Some(date) if Utc::now() < date => "valid",
            Some(_) => "expired",
            None => "unreadable",
        }
    }
    pub fn merge_quota(&mut self, quota: &Value) {
        // Missing fields are not permission to reset already observed quota.
        for (snake, camel, field) in [
            ("used_daily", "usedDaily", &mut self.used_daily),
            ("limit_daily", "limitDaily", &mut self.limit_daily),
            ("used_weekly", "usedWeekly", &mut self.used_weekly),
            ("limit_weekly", "limitWeekly", &mut self.limit_weekly),
            ("used_monthly", "usedMonthly", &mut self.used_monthly),
            ("limit_monthly", "limitMonthly", &mut self.limit_monthly),
        ] {
            if let Some(value) = quota.get(snake).or_else(|| quota.get(camel))
                && let Some(number) = value.as_u64().or_else(|| value.as_str()?.parse().ok())
            {
                *field = number;
            }
        }
        if let Some(value) = quota
            .get("token_valid_until")
            .or_else(|| quota.get("tokenValidUntil"))
        {
            self.valid_until = value.as_str().map(str::to_owned);
        }
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub revision: u64,
    pub enabled: bool,
    pub logged_in: bool,
    pub busy: bool,
    pub profile: Option<Profile>,
    pub membership: String,
    pub error: Option<String>,
    #[serde(default)]
    pub login_phone: String,
    #[serde(default)]
    pub order: Option<super::Order>,
    #[serde(default)]
    pub notice: Option<String>,
    #[serde(default)]
    pub features: Vec<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    Login { phone: String, password: String },
    Register { phone: String, password: String },
    Logout {},
    SwitchAccount {},
    Refresh {},
    SetEnabled { enabled: bool },
    RedeemCoupon { code: String },
    CreateOrder { plan: super::Plan },
    RefreshOrder {},
    CloseOrder {},
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    LoginRequired,
    MembershipExpired,
    MembershipUnknown,
    Quota,
    Timeout,
    Network,
    Unavailable,
    InvalidResponse,
    AccountChanged,
    Storage,
}
impl Failure {
    pub fn code(self) -> &'static str {
        match self {
            Self::LoginRequired => "AHATYPE_LOGIN_REQUIRED",
            Self::MembershipExpired => "AHATYPE_MEMBERSHIP_EXPIRED",
            Self::MembershipUnknown => "AHATYPE_MEMBERSHIP_UNKNOWN",
            Self::Quota => "AHATYPE_QUOTA_EXCEEDED",
            Self::Timeout => "AHATYPE_TIMEOUT",
            Self::Network => "AHATYPE_NETWORK_ERROR",
            Self::Unavailable => "AHATYPE_UNAVAILABLE",
            Self::InvalidResponse => "AHATYPE_INVALID_RESPONSE",
            Self::AccountChanged => "AHATYPE_ACCOUNT_CHANGED",
            Self::Storage => "STORAGE_ERROR",
        }
    }
}
pub fn payload(status: u16, object: &Value) -> Result<Value, Failure> {
    let code = object["code"]
        .as_i64()
        .or_else(|| object["code"].as_str()?.parse().ok())
        .unwrap_or(0);
    let message = object["msg"]
        .as_str()
        .or_else(|| object["message"].as_str())
        .unwrap_or("")
        .to_lowercase()
        .split_whitespace()
        .collect::<String>();
    let authentication = [
        "未登录",
        "尚未登录",
        "登录已过期",
        "登录过期",
        "登录失效",
        "登录已失效",
        "请重新登录",
        "token无效",
        "无效的token",
        "tokenisinvalid",
        "token已失效",
        "token失效",
        "token过期",
        "token已过期",
        "invalidtoken",
        "tokeninvalid",
        "tokenexpired",
        "expiredtoken",
        "jwtexpired",
        "unauthorized",
    ];
    let data_code = object["data"]
        .as_i64()
        .or_else(|| object["data"].as_str()?.trim().parse().ok());
    if status == 401
        || code == 401
        || data_code == Some(401)
        || authentication.iter().any(|v| message.contains(v))
    {
        return Err(Failure::LoginRequired);
    }
    if status != 200 || ![0, 200].contains(&code) {
        if [
            "订阅已过期",
            "会员到期",
            "服务已到期",
            "subscriptionexpired",
        ]
        .iter()
        .any(|v| message.contains(v))
        {
            return Err(Failure::MembershipExpired);
        }
        if ["额度", "配额", "quota", "limitexceeded"]
            .iter()
            .any(|v| message.contains(v))
        {
            return Err(Failure::Quota);
        }
        return Err(Failure::Unavailable);
    }
    object
        .get("data")
        .filter(|v| v.is_object())
        .cloned()
        .ok_or(Failure::InvalidResponse)
}

use super::{Failure, Gateway};
use async_trait::async_trait;
use reqwest::{
    Client, Url,
    header::{AUTHORIZATION, HeaderValue},
};
use serde_json::Value;
use std::time::Duration;

pub struct HttpGateway {
    client: Client,
    base: String,
}
impl HttpGateway {
    pub fn new(base: &str) -> crate::error::Result<Self> {
        let url = Url::parse(base).map_err(|_| crate::error::Error("AHATYPE_INVALID_ENDPOINT"))?;
        let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        if (url.scheme() != "https" && !(url.scheme() == "http" && local))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(crate::error::Error("AHATYPE_INVALID_ENDPOINT"));
        }
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(8))
            .user_agent("AhaKey-Runtime/0.1")
            .build()
            .map_err(|_| crate::error::Error("AHATYPE_UNAVAILABLE"))?;
        Ok(Self {
            client,
            base: base.trim_end_matches('/').into(),
        })
    }
}
#[async_trait]
impl Gateway for HttpGateway {
    async fn request(
        &self,
        path: &str,
        body: Option<Value>,
        token: Option<&str>,
    ) -> Result<Value, Failure> {
        let url = format!("{}/{}", self.base, path);
        let mut request = if let Some(body) = body {
            self.client.post(url).json(&body)
        } else {
            self.client.get(url)
        };
        if let Some(token) = token {
            let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| Failure::InvalidResponse)?;
            value.set_sensitive(true);
            request = request.header(AUTHORIZATION, value);
        }
        let map_error = |error: reqwest::Error| {
            if error.is_timeout() {
                Failure::Timeout
            } else {
                Failure::Network
            }
        };
        let mut response = request.send().await.map_err(map_error)?;
        let status = response.status().as_u16();
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(map_error)? {
            if bytes.len() + chunk.len() > 1_048_576 {
                return Err(Failure::InvalidResponse);
            }
            bytes.extend_from_slice(&chunk);
        }
        let object = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        super::model::payload(status, &object)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    #[tokio::test]
    async fn actual_http_uses_native_path_text_body_and_bearer_without_following_redirects() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/prod-api", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for redirect in [false, true] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 1024];
                loop {
                    let count = socket.read(&mut buffer).await.unwrap();
                    assert!(count > 0);
                    bytes.extend_from_slice(&buffer[..count]);
                    let text = String::from_utf8_lossy(&bytes);
                    if let Some((header, body)) = text.split_once("\r\n\r\n") {
                        let length = header
                            .lines()
                            .find_map(|line| {
                                line.to_lowercase()
                                    .strip_prefix("content-length: ")
                                    .and_then(|v| v.parse::<usize>().ok())
                            })
                            .unwrap();
                        if body.len() < length {
                            continue;
                        }
                        assert!(
                            header.starts_with("POST /prod-api/api/v1/typeless/process HTTP/1.1")
                        );
                        assert!(
                            header
                                .to_lowercase()
                                .contains("authorization: bearer synthetic-token")
                        );
                        assert_eq!(
                            serde_json::from_str::<Value>(body).unwrap(),
                            serde_json::json!({"text":"本地原文"})
                        );
                        break;
                    }
                }
                let response = if redirect {
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/unexpected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                } else {
                    let body = r#"{"code":200,"data":{"text":"processed"}}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let client = HttpGateway::new(&endpoint).unwrap();
        let call = || {
            client.request(
                "api/v1/typeless/process",
                Some(serde_json::json!({"text":"本地原文"})),
                Some("synthetic-token"),
            )
        };
        assert_eq!(call().await.unwrap()["text"], "processed");
        assert_eq!(call().await, Err(Failure::Unavailable));
        server.await.unwrap();
    }
}
